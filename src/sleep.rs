/// O "sono" (v6): filtra o RAW do dia, extrai claims, classifica contra o
/// grafo, atribui scores pelas fontes e guarda o falso como registo.
///
/// Regras P5 (simplices e explicitas; vao ser apertadas nas proximas versoes):
/// - claim nova: score = reliability da fonte; "verified" se >= threshold
/// - duplicate:  reforco +0.10 na claim existente
/// - supports:   reforco +0.05 na claim existente
/// - contradicts com claim existente forte (verified ou >= threshold):
///   a nova e guardada como FALSA (memoria negativa, v3)
/// - contradicts com existente fraca: as duas ficam "disputed"
///
/// Fase 3 (plano RAG) — hardening:
/// - 3.1 pre-filtro deterministico + dedupe ANTES de qualquer chamada;
///   caps por corrida (chamadas LLM, merges, invalidacoes); o cursor
///   so avanca pelo prefixo de entradas totalmente processadas
/// - 3.2 sanity checks sobre os veredictos do 8B (sobreposicao minima,
///   sem SUPERSEDE mais recente, sem SUPPORTS numa false, segredos
///   nunca por texto; baixa confianca -> re-ask estrito; desacordo
///   -> disputed, nao chute)
/// - 3.3 never-lose: classes de padrao com cotas correm sobre o RAW e
///   juntam-se a extracao do 8B (o 8B parafraseia prosa, nunca e dono
///   dos numeros)
/// - 3.5/3.6: lint do grafo + decaimento reversivel no fim do sono
///
/// Fase 5 (plano RAG) — guardrails mecanicos:
/// - 5.1 breaker aberto em 'extract' -> sono adiado (dependencia
///   morta nao se bate; as entradas ficam pendentes)
/// - 5.3 doom-loop (janela 5, limiar 3, hash do input completo):
///   mesma chamada identica 3x -> abortar + entrada no error log
/// - 5.4 ritmo minimo entre chamadas dentro da corrida
use crate::config::Config;
use crate::feedback::{self, ErrorEntry};
use crate::gates::{self, Gates};
use crate::guardrails::{call_signature, Pace};
use crate::graph::{Claim, ClaimDraft, Graph};
use crate::llm::Llm;
use crate::metrics::Metrics;
use crate::raw::{now_ts, parse_date, RawEntry, RawLog};
use crate::secrets::SecretStore;
use crate::text::{norm_pt, tokenize};
use anyhow::Result;
use serde::Deserialize;
use std::collections::HashSet;
use std::path::Path;

#[derive(Default, Debug, serde::Serialize, Clone)]
pub struct Report {
    pub entries: u64,
    pub claims_extracted: u64,
    pub created: u64,
    pub duplicates: u64,
    pub supports: u64,
    pub contradictions: u64,
    pub marked_false: u64,
    /// v8: segredos guardados encriptados
    pub secrets: u64,
    /// passo 3: ligacoes RELATED_TO criadas
    pub related: u64,
    /// passo 5: claims substituidas (superseded)
    pub superseded: u64,
    // ----- fase 3 (plano RAG) -----
    /// 3.1: entradas cortadas pelo pre-filtro (zero LLM)
    pub filtered: u64,
    /// 3.1: entradas cortadas pelo dedupe por texto normalizado
    pub deduped: u64,
    /// 3.1: chamadas LLM gastas nesta corrida (contadas pelos caps)
    pub llm_calls: u64,
    /// 3.1: caps atingidos (o sono parou antes do fim do prefixo)
    pub caps: Vec<&'static str>,
    /// 3.5: issues abertas no lint do fim do sono
    pub lint_issues: u64,
    /// 3.5: contradicoes abertas ("qual manda?" — arbitragem 4.4)
    pub open_contradictions: u64,
    /// 3.6: claims rebaixadas pelo decaimento reversivel
    pub demoted: u64,
    // ----- fase 5 (plano RAG) -----
    /// 5.3: chamadas abortadas por doom-loop (mesma chamada identica
    /// 3x na janela de 5)
    pub doom_loops: u64,
}

#[derive(Deserialize, Default, Clone, Debug)]
struct Verdict {
    #[serde(default)]
    action: String,
    #[serde(default)]
    ref_id: Option<String>,
    #[serde(default)]
    reason: String,
    /// 3.2: desacordo do classificador entre duas leituras — a claim
    /// nasce "disputed" ligada, sem chute de estado
    #[serde(default)]
    conflict: bool,
}

/// v8: uma claim extraida com a categorizacao dinamica.
/// (pub: o never-lose 3.3 produz os mesmos objetos)
#[derive(Deserialize, Default, Clone, Debug)]
pub struct Extracted {
    #[serde(default)]
    pub text: String,
    /// fact | decision | event | secret | preference | account | cost | deadline
    #[serde(default)]
    pub kind: String,
    /// projeto, pessoal, familia, trabalho, nome de pessoa, geral
    #[serde(default)]
    pub domain: String,
    /// public | personal | secret
    #[serde(default)]
    pub sensitivity: String,
    #[serde(default)]
    pub attributes: serde_json::Value,
    /// "YYYY-MM-DD" ou "YYYY-MM-DD HH:MM" (quando aconteceu / se decidiu)
    #[serde(default)]
    pub event_time: Option<String>,
    /// apenas se kind=secret: o valor (jamais no campo text)
    #[serde(default)]
    pub secret_value: Option<String>,
}

fn norm_key(t: &str) -> String {
    norm_pt(t).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `max_entries`: limite de entradas por sono (o daemon usa o valor do
/// config; a CLI usa None = todas). `ops`: tracker de saude do kernel
/// (fase 1) — se a operacao "extract" estiver instavel, o sono adia-se
/// sem gastar o kernel (as entradas ficam pendentes).
/// `lint_path`: data/lint.jsonl (3.5/3.6: o sono termina com lint a
/// zero LLM + decaimento reversivel).
/// passo 2: teto da resposta que entra no extrator — a chamada tem
/// de caber no contexto do kernel (o Ollama trava sem erro se
/// estourar) e a parte essencial de um resumo aparece cedo.
const EXTRACT_ANSWER_CAP: usize = 4000;

/// passo 2: o que vai para o extrator. A pergunta (text) vai SEMPRE;
/// a resposta so quando e de OUTRO modelo (status "upstream" —
/// fonte externa). A resposta do proprio bebe e circular (derivada
/// das claims do grafo; re-extra-la incha o grafo com ruido e ate
/// cria "segredos" fantasmas) e nunca entra. Por codigo, nao por
/// pedido no prompt (o kernel 8B segue regras assim a meio). O
/// formato "Pergunta:/Resposta:" e o contrato do prompt do extrator.
fn extract_base(e: &RawEntry) -> String {
    if e.status.as_deref() == Some("upstream") {
        if let Some(a) = e.answer.as_deref().filter(|a| !a.trim().is_empty()) {
            let a: String = a.chars().take(EXTRACT_ANSWER_CAP).collect();
            return format!("Pergunta: {}\nResposta: {}", e.text, a);
        }
    }
    e.text.clone()
}

/// passo 2 (medido no 1o sono com resposta upstream): o 8B copiou os
/// marcadores estruturais da entrada ("Pergunta:", "Resposta:") e a
/// linha de contexto para o texto da claim. Guarda dura em codigo —
/// o mesmo principio do extract_base (o kernel 8B segue regras de
/// prompt a meio).
fn is_marker_junk(text: &str) -> bool {
    text.contains("Pergunta:")
        || text.contains("Resposta:")
        || text.contains("[Contexto do chamador")
}

pub fn run(
    cfg: &Config,
    g: &Graph,
    raw: &RawLog,
    llm: &Llm,
    m: &mut Metrics,
    max_entries: Option<usize>,
    secrets: &SecretStore,
    gates: &Gates,
    ops: &crate::telemetry::OpTracker,
    lint_path: &Path,
) -> Result<Report> {
    let cursor = g.meta_value("raw_cursor")? as u64;
    let mut entries = raw.pending(cursor)?;
    if let Some(max) = max_entries {
        entries.truncate(max);
    }
    let mut rep = Report {
        entries: entries.len() as u64,
        ..Default::default()
    };
    if entries.is_empty() {
        return Ok(rep);
    }
    // fase 1.4: kernel instavel em 'extract' (>=5 amostras e >=50% de
    // falhas na janela de 600s) -> nao gastar o kernel: as entradas
    // ficam pendentes (o cursor NAO avanca) e o proximo sono retenta.
    if ops.is_unhealthy("extract") {
        eprintln!(
            "sono adiado: kernel instavel em 'extract' (janela 600s); \
as {} entradas ficam pendentes",
            entries.len()
        );
        return Ok(rep);
    }
    // 5.1: breaker aberto em 'extract' (falhas seguidas contadas no
    // Llm) -> adiar como o kernel instavel: a dependencia morta nao
    // se bate, e o sono nao e o sitio certo para esperar 30s por um
    // probe que o ask vai fazer
    if llm.breaker().is_open("extract") {
        eprintln!(
            "sono adiado: circuit breaker aberto em 'extract' (5.1); \
as {} entradas ficam pendentes",
            entries.len()
        );
        return Ok(rep);
    }
    // 5.4: ritmo minimo entre chamadas desta corrida (token bucket
    // simplificado — intervalo minimo; so acorda em rajadas anormais)
    let mut pace = Pace::new(cfg.guardrails.sleep_llm_min_interval_secs);
    // 5.3: o error log e onde o doom-loop deixa o rasto ("NAO
    // REPETIR" — o mesmo mecanismo da fase 4.2)
    let err_log = feedback::ErrorLog::open(
        lint_path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("data"))
            .join("error_log.jsonl"),
    );

    // 3.1: o grafo antes do sono — alimenta o dedupe (texto
    // normalizado) e o classificador. Claims criadas DENTRO deste
    // sono ficam para a classificacao do proximo sono (documentado:
    // dentro de uma corrida o classificador compara contra o estado
    // que existia no comeco).
    // 7: dedupe contra TODO o grafo pos-migracao (10k claims) — o
    // norm_key em 100k textos custa milissegundos, a falha de dedupe
    // custa duplicados permanentes
    let existing: Vec<Claim> = g.list_claims(100_000)?;
    let graph_texts: HashSet<String> =
        existing.iter().map(|c| norm_key(&c.text)).collect();

    let max_calls = cfg.idle.max_llm_calls as u64;
    let max_merges = cfg.idle.max_merges as u64;
    let max_inval = cfg.idle.max_invalidations as u64;
    let mut llm_calls = 0u64;
    let mut merges = 0u64;
    let mut invalidations = 0u64;
    let mut stopped = false;

    // ===== FASE A: pre-filtro + dedupe (zero LLM) =====
    let n = entries.len();
    // pre_done: decidida NA FASE A (filtrada/dedupada) — nunca vai
    // para o kernel. NAO e usada para marcar entradas extraidas:
    // essas ficam marcadas em extract_out (Some, ainda que vazia).
    let mut pre_done = vec![false; n];
    let mut base_text: Vec<Option<String>> = vec![None; n];
    let mut batch_seen: HashSet<String> = HashSet::new();
    for (i, e) in entries.iter().enumerate() {
        // 3.1: small-talk/fragmento/conselho nao chega ao kernel —
        // a decisao e sobre o que o USER DISSE (o text); a resposta
        // (quando ha) entra no extrator sem filtro proprio.
        if !crate::filter::keep(&e.text) {
            pre_done[i] = true;
            rep.filtered += 1;
            continue;
        }
        // passo 2: intercambio estruturado — so a resposta de outro
        // modelo ("upstream") e fonte de factos (extract_base)
        let base = extract_base(e);
        // 3.1: dedupe por texto normalizado ANTES de qualquer
        // chamada — repetida no lote ou ja no grafo = nada novo
        let key = norm_key(&base);
        if graph_texts.contains(&key) || batch_seen.contains(&key) {
            batch_seen.insert(key);
            pre_done[i] = true;
            rep.deduped += 1;
            continue;
        }
        batch_seen.insert(key);
        base_text[i] = Some(base);
    }

    // ===== FASE B: extracao (1 chamada LLM por entrada) + never-lose =====
    let mut extract_out: Vec<Option<Vec<Extracted>>> = vec![None; n];
    let sleep_ts = now_ts();
    let system = "Extrai claims atomicas do texto fornecido. \
Responde APENAS um array JSON: \
[{\"text\": \"...\", \"kind\": \"...\", \"domain\": \"...\", \
\"sensitivity\": \"...\", \"attributes\": {}, \
\"event_time\": \"YYYY-MM-DD HH:MM\" ou null, \
\"secret_value\": \"apenas se kind=secret\"}].\n\
Regras:
- \"text\": proposicao curta, concreta e testavel. Se kind=secret, o \
text APENAS descreve o segredo (ex.: \"Password da Netflix\") e NUNCA \
inclui o valor; o valor vai em \"secret_value\".
- \"kind\": fact | decision | event | secret | preference | account | \
cost | deadline
- \"domain\": o contexto — nome do projeto, ou \"pessoal\", \"familia\", \
\"trabalho\", ou o nome de uma pessoa, ou \"geral\". Se a entrada tiver \
[Contexto do chamador] e a claim se referir a esse contexto, usa-o.
- \"sensitivity\": public | personal | secret
- \"attributes\": pares chave/valor concretos (ex.: \
{\"servico\": \"Netflix\", \"custo_mensal\": \"13,99 EUR\"}); {} se nao ha
- \"event_time\": quando o facto aconteceu ou a decisao foi tomada, \
se o texto o disser; null se nao se sabe
- Se o texto for uma conversa (tem \"Pergunta:\" e \"Resposta:\"), \
a Resposta e de OUTRO modelo (fonte externa, nao do proprio bebe): \
extrai das DUAS partes, so FACTOS sobre o estado do mundo — o que o \
user disse, decidiu, pediu; o que foi feito, criado, descoberto. \
NAO extrai o que o modelo diz SOBRE a conversa em si (exemplos que \
NUNCA vira claim: \"Registei a decisao: ...\", \"Nota uma coisinha \
para alinhar: ...\", \"fica registado como decisao de user\", \
\"aplico-a a partir de ja\", \"Nada mais a fazer sem pedido\"): isso \
e fala sobre a conversa, nao facto. O texto da claim NUNCA inclui os \
marcadores \"Pergunta:\"/\"Resposta:\" nem a linha \"[Contexto do \
chamador: ...]\".
- Uma pergunta NAO e um facto: uma pergunta sim/nao (ex.: \"O fabrico \
foi cancelado?\") NUNCA vira claim. De uma pergunta, so extrai a parte \
declarativa, se houver (ex.: de \"Qual era o preco da Netflix em 2025?\" \
-> \"O user pagava a Netflix a partir de 2025\"); de \"Quem e o \
fundador da Microsoft?\" -> nada.
- Nao extraias claims que apenas confirmam o contexto do chamador \
(ex.: \"Estamos no projeto X\"): o contexto ja fica guardado na entrada.
Se nao ha claims no texto, responde [].";
    for (i, e) in entries.iter().enumerate() {
        let Some(base) = base_text[i].as_deref() else { continue; };
        // 3.1: cap de chamadas — o restante fica pendente (o cursor
        // avanca so ate ao prefixo processado)
        if llm_calls >= max_calls {
            stopped = true;
            break;
        }
        let mut user = base.to_string();
        if let Some(ctx) = &e.context {
            user.push_str(&format!("\n\n[Contexto do chamador: {ctx}]"));
        }
        // Gates nivel 1 (v5): o valor de um segredo NUNCA entra no
        // contexto do LLM. Valores conhecidos viram tokens; se
        // algum sobrar, a entrada segue sem claims + log
        // (tripwire = bug de codigo).
        let user = match gates::prompt_gated(gates, secrets, &user) {
            Ok(u) => u,
            Err(e) => {
                eprintln!("{e}");
                // processada sem claims (a fase C marca como feita)
                extract_out[i] = Some(Vec::new());
                continue;
            }
        };
        let rid = format!("s{sleep_ts}-x{i}");
        // 5.3: doom loop — hash do INPUT COMPLETO (stage+system+user);
        // a chamada identica 3x na janela de 5 aborta (o 8B em loop,
        // ou a entrada pathologica a voltar sono tras de sono apos
        // caps). Entrada segue sem claims, como o lixo.
        let sig = call_signature("extract", &system, &user);
        if llm.doom().record(&sig) {
            rep.doom_loops += 1;
            eprintln!("extract {rid}: doom-loop (3 chamadas identicas em 5) - aborta");
            doom_error_log(&err_log, &sig, "extract");
            extract_out[i] = Some(Vec::new());
            continue;
        }
        // 5.4: ritmo minimo entre chamadas
        pace.wait();
        llm_calls += 1;
        let v = match llm.chat_json("extract", &rid, &system, &user, true) {
            Ok(v) => v,
            Err(e) => {
                let msg = format!("{e}");
                if msg.contains("resposta nao e JSON valido")
                    || msg.contains("sem conteudo na resposta")
                {
                    // o modelo devolveu lixo (ou vazio): extracao e
                    // best-effort - a entrada segue sem claims. O sono
                    // NAO pode ficar bloqueado para sempre numa
                    // entrada problematica.
                    eprintln!("extracao falhou nesta entrada (segue sem claims): {msg}");
                    extract_out[i] = Some(Vec::new());
                    continue;
                }
                // LLM inacessivel (timeout, rede): aborta - as
                // entradas ficam pendentes para o proximo sono
                return Err(e);
            }
        };
        gates::response_gated(gates, secrets, "extracao", &v.to_string());
        let mut claims: Vec<Extracted> = Vec::new();
        let arr = v.as_array().cloned().unwrap_or_default();
        for item in arr {
            let mut ex = Extracted {
                text: item.get("text").and_then(|x| x.as_str()).unwrap_or_default().trim().to_string(),
                kind: item.get("kind").and_then(|x| x.as_str()).unwrap_or_default().trim().to_lowercase(),
                domain: item.get("domain").and_then(|x| x.as_str()).unwrap_or_default().trim().to_string(),
                sensitivity: item.get("sensitivity").and_then(|x| x.as_str()).unwrap_or_default().trim().to_lowercase(),
                attributes: item.get("attributes").cloned().unwrap_or(serde_json::Value::Object(Default::default())),
                event_time: item.get("event_time").and_then(|x| x.as_str()).map(|s| s.to_string()),
                secret_value: item.get("secret_value").and_then(|x| x.as_str()).map(|s| s.to_string()),
            };
            // Invariavel do pipeline de segredos: o valor tem de
            // existir LITERALMENTE no texto de origem. O modelo
            // transcreve, nao cria - uma PERGUNTA sobre uma password
            // nao tem valor, e o kernel 8B de vez em quando
            // "completa" com algo inventado (segredo fantasma).
            // Um token [[SEGREDO:cID]] nao e valor: e uma referencia
            // a um segredo existente (apos a redacao do gate, o
            // modelo so ve tokens para valores ja conhecidos).
            // Sem valor no texto, a claim baixa para fact.
            if ex.kind == "secret" {
                let ok = ex
                    .secret_value
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.starts_with("[[SEGREDO:"))
                    .map(|v| user.contains(v))
                    .unwrap_or(false);
                if !ok {
                    ex.kind = "fact".to_string();
                    ex.secret_value = None;
                    ex.sensitivity = "personal".to_string();
                }
            }
            // passo 2: a claim tem de ser uma proposicao do mundo —
            // nao um marcador estrutural da entrada copiado (guarda
            // dura; o prompt pede o mesmo mas o 8B segue a meio)
            if !ex.text.is_empty() && !is_marker_junk(&ex.text) {
                claims.push(ex);
            }
        }
        // 3.3: never-lose — as classes de padrao juntam-se a
        // extracao do 8B; se o 8B ja apanhou a frase (mesmo texto
        // normalizado), ganha o 8B (os atributos dele sao mais
        // ricos).
        // passo 2 (medido): corre so sobre o que o USER DISSE
        // (e.text, ja redactado) — os gatilhos (decidi, vou,
        // caminhos) estao calibrados para a fala do user. Sobre a
        // resposta do agente disparavam classes a torto (medido:
        // "Registo a decisao e vou deixa-la..." virou claim de
        // decision; a linha de contexto, com caminho, virou claim
        // de facto). A resposta tem dono: o 8B, com o prompt
        // calibrado para ela.
        let have: HashSet<String> = claims.iter().map(|c| norm_key(&c.text)).collect();
        let nl_base = match secrets.redact(&e.text) {
            Ok(t) => t,
            Err(_) => e.text.clone(),
        };
        for ex in crate::neverlose::extract(&nl_base) {
            if !have.contains(&norm_key(&ex.text)) && !is_marker_junk(&ex.text) {
                claims.push(ex);
            }
        }
        // Some (ainda que vazia) = processada: a fase C classifica as
        // claims (zero claims = nada a classificar) e marca a entrada
        // como feita. NAO usar pre_done: esse e so da fase A.
        extract_out[i] = Some(claims);
    }
    rep.claims_extracted = extract_out
        .iter()
        .filter_map(|v| v.as_ref())
        .map(|v| v.len())
        .sum::<usize>() as u64;

    // ===== FASE C: classificacao (chamadas LLM) + apply (com caps) =====
    let existing: Vec<Claim> =
        existing.into_iter().filter(|c| c.kind != "gate").collect();
    let mut entry_done = vec![false; n];
    'outer: for i in 0..n {
        let claims = match extract_out[i].as_ref() {
            Some(c) => c,
            // None = a fase A ja decidiu (filtrada/dedupada) OU a
            // extracao nao chegou ate aqui (cap). No primeiro caso a
            // entrada esta feita; no segundo, fica pendente (a
            // watermark para antes dela).
            None => {
                if pre_done[i] {
                    entry_done[i] = true;
                }
                continue;
            }
        };
        for claim in claims {
            if llm_calls >= max_calls {
                stopped = true;
                break 'outer;
            }
            // 3.2: o veredicto passa pela sanity (e o re-ask estrito
            // pode gastar 1 chamada extra — contada)
            let v = classify(
                g,
                &existing,
                llm,
                gates,
                secrets,
                claim,
                &entries[i].source,
                sleep_ts,
                &mut llm_calls,
                max_calls,
                &mut pace,
                &err_log,
            )?;
            // caps: merges (duplicates com alvo valido) e
            // invalidacoes (supersedes / contradicts)
            let ref_ok = v.ref_id.as_deref().and_then(|r| g.claim(r).ok().flatten()).is_some();
            if v.action == "duplicate" && ref_ok && merges >= max_merges {
                stopped = true;
                break 'outer;
            }
            if (v.action == "supersedes" || v.action == "contradicts") && ref_ok && invalidations >= max_inval {
                stopped = true;
                break 'outer;
            }
            if v.action == "duplicate" && ref_ok {
                merges += 1;
            }
            if (v.action == "supersedes" || v.action == "contradicts") && ref_ok {
                invalidations += 1;
            }
            apply(cfg, g, &v, claim, &entries[i].source, secrets, m, &mut rep)?;
        }
        entry_done[i] = true;
    }

    // ===== FASE D: watermark — o cursor avanca so pelo prefixo
    // ===== de entradas TOTALMENTE processadas (3.7). O restante
    // fica pendente para o proximo sono.
    let mut advanced = 0usize;
    for i in 0..n {
        if entry_done[i] {
            advanced = i + 1;
        } else {
            break;
        }
    }
    if advanced == 0 {
        eprintln!(
            "sono adiado: caps atingidos antes de processar qualquer \
entrada completa; {} entradas ficam pendentes",
            entries.len()
        );
        rep.llm_calls = llm_calls;
        return Ok(rep);
    }
    if stopped {
        rep.caps.push("chamadas");
        if merges >= max_merges {
            rep.caps.push("merges");
        }
        if invalidations >= max_inval {
            rep.caps.push("invalidacoes");
        }
        eprintln!(
            "sono parou por caps: {} ({} de {} entradas completadas); \
o resto fica pendente",
            rep.caps.join(", "),
            advanced,
            entries.len()
        );
    }

    // passo 7 (retencao do RAW, Q17): o buffer e um log de append -
    // o pendente esta no FIM do ficheiro, apos o cursor. Apos o
    // sono, tudo ate ao novo cursor esta processado e move para
    // raw-archive.jsonl (local; historico completo para revisao); o
    // que resta (so se o sono truncou) e o pendente - o cursor volta
    // a 0
    let new_cursor = cursor + advanced as u64;
    if cfg.idle.archive_raw {
        raw.archive_processed(new_cursor as usize)?;
        g.set_meta("raw_cursor", 0)?;
    } else {
        g.set_meta("raw_cursor", new_cursor as i64)?;
    }
    g.set_meta("last_sleep_ts", crate::raw::now_ts())?;
    m.sleep_runs += 1;
    rep.llm_calls = llm_calls;

    // 3.5/3.6: o sono termina com lint a zero LLM + decaimento
    // reversivel; o relatorio fica em data/lint.jsonl (guarda os
    // ultimos 20) e as contradicoes abertas viram a pergunta
    // "«A» contradiz «B» — qual manda?" (arbitragem 4.4)
    match crate::lint::run(g) {
        Ok(lr) => {
            rep.lint_issues = lr.issues.iter().map(|i| i.count).sum();
            rep.open_contradictions = lr.open_contradictions.len() as u64;
            rep.demoted = lr.demoted;
            if let Err(e) = crate::lint::store(lint_path, &lr) {
                eprintln!("lint: falha ao guardar o relatorio: {e}");
            }
            for q in &lr.open_contradictions {
                eprintln!("contradicao aberta: {q} — qual manda?");
            }
        }
        Err(e) => eprintln!("lint do sono falhou (segue): {e}"),
    }

    // 6.2: reabastecimento do bloco de memoria core — so quando
    // VAZIO (o sono nunca reescreve o texto que o user escolheu);
    // as claims verified de score mais alto viram a semente
    let core = crate::coremem::CoreStore::open(
        lint_path.parent().unwrap_or_else(|| Path::new("data")),
    );
    // 6.3: a tabela de alias cresce com o vocabulario real do user
    // (os dominios das claims — texto livre do 8B). Idempotente: no
    // sono seguinte a mesma semente nao cria nada.
    // 7: o vocabulario da semente (dominios + core) vem de TODO o
    // grafo, nao das 400 primeiras
    match g.list_claims(100_000) {
        Ok(all) => {
            if let Ok(Some(m)) = core.replenish_from_claims(&all, now_ts()) {
                eprintln!(
                    "core memory: reabastecida ({} chars, v{})",
                    m.text.chars().count(),
                    m.version
                );
            }
            let ents_table = crate::entities::EntityTable::open(
                lint_path.parent().unwrap_or_else(|| Path::new("data")),
            );
            if let Ok(mut ents) = ents_table.load() {
                let domains: Vec<String> =
                    all.iter().map(|c| c.domain.clone()).collect();
                let n = crate::entities::seed(&mut ents, &domains, now_ts());
                if n > 0 {
                    match ents_table.save(&ents) {
                        Ok(()) => eprintln!(
                            "entities: +{} entidades novas ({})",
                            n,
                            ents.len()
                        ),
                        Err(e) => eprintln!(
                            "entities: falha ao guardar: {e}"
                        ),
                    }
                }
            }
            // 6.1: resumos de dominio (worker do sono: TTL 7 dias,
            // refresh a cada >=5 claims novas ou geracao diferente).
            // Fail-soft: uma falha guarda o resumo antigo.
            let data_dir = lint_path.parent().unwrap_or_else(|| Path::new("data"));
            let summaries_store = crate::summaries::SummaryStore::open(data_dir);
            let ents2 = crate::entities::EntityTable::open(data_dir)
                .load()
                .unwrap_or_default();
            match crate::summaries::refresh_summaries(
                llm,
                &summaries_store,
                &all,
                &ents2,
                "sleep",
                &mut pace,
                &|m| eprintln!("{m}"),
            ) {
                Ok(n) if n > 0 => eprintln!("resumos de dominio: {n} actualizados"),
                Ok(_) => {}
                Err(e) => eprintln!("resumos de dominio: falha (segue): {e}"),
            }
        }
        Err(e) => eprintln!("core memory: listar claims falhou: {e}"),
    }
    Ok(rep)
}

/// Quantas claims existentes por chamada de classificacao: o prompt tem
/// de caber no contexto do kernel (4096 tokens, e o qwen3 "pensar" conta
/// contra isso - um prompt cheio + raciocinio faz o Ollama TRAVAR).
/// Listas em fatias: cada chamada cabe folgado e escala para sempre.
const CLASSIFY_CHUNK: usize = 25;

/// MEDIDO: o classificador ja varria TODAS as fatias do grafo — num
/// grafo de 11k claims, uma unica classificacao gastava 458 chamadas
/// (~1 hora no 8B) e o cap de chamadas, checado so entre claims, nunca
/// a via. A decisao move para o retrieval deterministico (o principio
/// do gate 10 do ask: a decisao esta no retrieval, nao na frase): as
/// fatias sao ranqueadas por sobreposicao de tokens com a claim nova
/// (zero LLM) e so as TOP_K com >= MIN_OVERLAP termos (o minimo que
/// um veredicto de ligacao pede pela sanity) chegam ao classificador.
/// Zero candidatos = veredicto "new" com zero chamadas.
const CLASSIFY_TOP_K: usize = 3;
const CLASSIFY_MIN_OVERLAP: usize = 2;

/// Puro: as indices das fatias (na ordem de `existing.chunks(
/// CLASSIFY_CHUNK)`) com >= CLASSIFY_MIN_OVERLAP tokens de conteudo
/// partilhados com a claim nova, top K por score. Empate: a fatia mais
/// antiga ganha. Zero LLM — a varria de 11k textos custa
/// milissegundos.
fn rank_chunks(existing: &[Claim], new_text: &str) -> Vec<usize> {
    let nt: HashSet<String> = tokenize(new_text).into_iter().collect();
    if nt.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(usize, usize)> = Vec::new();
    for (ci, chunk) in existing.chunks(CLASSIFY_CHUNK).enumerate() {
        let mut ct: HashSet<String> = HashSet::new();
        for c in chunk {
            ct.extend(tokenize(&c.text));
        }
        let shared = nt.intersection(&ct).count();
        if shared >= CLASSIFY_MIN_OVERLAP {
            scored.push((ci, shared));
        }
    }
    scored.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    scored.truncate(CLASSIFY_TOP_K);
    scored.into_iter().map(|(i, _)| i).collect()
}

/// Classificar uma nova claim contra as existentes (uma chamada do LLM
/// por fatia candidata: o kernel 8B perde a ordem em arrays longos e o
/// prompt fica muito mais fiable com um unico objeto de resposta; as
/// candidatas vao por `rank_chunks` — MEDIDO acima). A lista de
/// existentes usa linhas REDUZIDAS (sem attrs/when: o JSON de
/// atributos e ruido para a decisao de ligacao).
/// Se varias fatias encontrarem ligacoes, ganha a de prioridade:
/// contradicts > supersedes > duplicate > supports > related.
/// No fim: 3.2 sanity checks (e o re-ask estrito, se preciso).
fn classify(
    g: &Graph,
    existing: &[Claim],
    llm: &Llm,
    gates: &Gates,
    secrets: &SecretStore,
    new: &Extracted,
    new_source: &str,
    sleep_ts: i64,
    llm_calls: &mut u64,
    max_calls: u64,
    pace: &mut Pace,
    err_log: &feedback::ErrorLog,
) -> Result<Verdict> {
    let mut best: Option<Verdict> = None;
    let mut best_chunk: &[Claim] = &[];
    // so as fatias ranqueadas; o cap vale DENTRO da varria tambem
    // (antes o cap era so entre claims: uma classificacao so podia
    // passa-lo)
    let all: Vec<&[Claim]> = existing.chunks(CLASSIFY_CHUNK).collect();
    for ci in rank_chunks(existing, &new.text) {
        if *llm_calls >= max_calls {
            break;
        }
        let chunk = all[ci];
        let chunk_tag = chunk.first().map(|c| c.id.as_str()).unwrap_or("?");
        let rid = format!("s{sleep_ts}-c{ci}-{chunk_tag}");
        // 5.3: o mesmo par chunk/claim re-classificado (o sono
        // interrompido por caps retoma na corrida seguinte): o hash e
        // do input COMPLETO da chamada; 3 repeticoes na janela de 5 ->
        // parar a re-classificacao (o veredicto cai em 'new': seguro,
        // nao liga por chute) + rasto no error log
        let chunk_sig: String = chunk
            .iter()
            .map(|c| format!("{}|{}", c.id, c.text))
            .collect::<Vec<_>>()
            .join("\n");
        let sig = call_signature("classify", &new.text, &chunk_sig);
        if llm.doom().record(&sig) {
            eprintln!(
                "classify {rid}: doom-loop (mesmo chunk re-classificado \
3x em 5) - para; o veredicto cai em 'new'"
            );
            doom_error_log(err_log, &sig, "classify");
            return Ok(Verdict {
                action: "new".to_string(),
                ref_id: None,
                reason: "doom-loop: mesmo chunk re-classificado (5.3)".to_string(),
                conflict: false,
            });
        }
        // 5.4: ritmo minimo entre chamadas
        pace.wait();
        *llm_calls += 1;
        let v = classify_one(gates, secrets, llm, chunk, &new.text, new_source, &rid)?;
        if v.action != "new" {
            let better = match &best {
                Some(b) if rank(&b.action) <= rank(&v.action) => false,
                _ => true,
            };
            if better {
                best = Some(v);
                best_chunk = chunk;
            }
        }
    }
    let v = best.unwrap_or_default();
    sanity(g, llm, gates, secrets, best_chunk, new, &v, llm_calls)
}

/// 3.2: sanity checks sobre o veredicto do 8B (zero LLM, so o
/// re-ask estrito gasta uma chamada). O classificador e o elo fraco
/// da cadeia: estas regras impedem que ele faça o que nao pode.
fn sanity(
    g: &Graph,
    llm: &Llm,
    gates: &Gates,
    secrets: &SecretStore,
    chunk: &[Claim],
    new: &Extracted,
    v: &Verdict,
    llm_calls: &mut u64,
) -> Result<Verdict> {
    let mut out = v.clone();
    if out.action == "new" {
        return Ok(out);
    }
    // ref_id tem de apontar para uma claim real (o writer valida:
    // o 8B so escolhe de ids enumerados, mas pode inventar um)
    let Some(target) = out
        .ref_id
        .clone()
        .and_then(|r| g.claim(&r).ok().flatten())
    else {
        eprintln!("sanity: ref_id inventado ({:?}) — veredicto cai em new", v.ref_id);
        return Ok(Verdict {
            action: "new".to_string(),
            ref_id: None,
            reason: "ref_id inexistente (sanity)".to_string(),
            conflict: false,
        });
    };
    let linked = matches!(
        out.action.as_str(),
        "duplicate" | "supersedes" | "supports" | "contradicts" | "related"
    );
    if linked {
        // segredos NUNCA comparados por texto: o texto de um segredo
        // e metadada ("Password da Netflix") e e IDENTICO por
        // desenho — a ligacao vem do dominio/servico, nao do texto
        if new.kind == "secret" || target.kind == "secret" {
            let same_domain = norm_pt(&new.domain) == norm_pt(&target.domain);
            let new_svc = new
                .attributes
                .get("servico")
                .and_then(|s| s.as_str())
                .map(|s| s.to_string());
            let tgt_svc: Option<String> = serde_json::from_str::<serde_json::Value>(&target.attrs)
                .ok()
                .and_then(|a| a.get("servico").and_then(|s| s.as_str()).map(|s| s.to_string()));
            let same_service = match (new_svc, tgt_svc) {
                (Some(a), Some(b)) => norm_pt(&a) == norm_pt(&b),
                _ => false,
            };
            if !same_domain && !same_service {
                eprintln!("sanity: segredo sem dominio/servico comum — cai em new");
                out.action = "new".to_string();
                out.ref_id = None;
                out.reason = "segredo sem dominio/servico comum (sanity)".to_string();
                return Ok(out);
            }
        } else {
            // sobreposicao minima de termos com o candidato: um
            // veredicto sem partilha de palavras nao e ligacao, e
            // chute. related pede 1 (e o nome do tema); as acoes de
            // estado pedem 2
            let need = if out.action == "related" { 1 } else { 2 };
            let nt: HashSet<String> = tokenize(&new.text).into_iter().collect();
            let tt: HashSet<String> = tokenize(&target.text).into_iter().collect();
            let shared = nt.intersection(&tt).count();
            if shared < need {
                eprintln!(
                    "sanity: {} sem sobreposicao minima com {} (0<{}) — cai em new",
                    out.action, target.id, need
                );
                out.action = "new".to_string();
                out.ref_id = None;
                out.reason = format!("sem sobreposicao minima (sanity)");
                return Ok(out);
            }
        }
        // nao pode SUPERSEDE uma event_time mais recente: o facto
        // novo e ANTERIOR ao existente, nao o substitui
        if out.action == "supersedes" {
            let new_et = new
                .event_time
                .as_deref()
                .and_then(parse_date)
                .unwrap_or(0);
            if new_et > 0 && target.event_time > 0 && target.event_time > new_et {
                eprintln!(
                    "sanity: supersedes de facto mais antigo ({} > {}) — cai em new",
                    target.event_time, new_et
                );
                out.action = "new".to_string();
                out.ref_id = None;
                out.reason = "nao pode supersedes um facto mais recente (sanity)".to_string();
                return Ok(out);
            }
        }
        // nao pode SUPPORTS (nem consolidar) uma false: a memoria
        // negativa nao se reforce; a ligacao fica (related), sem bump
        if (out.action == "supports" || out.action == "duplicate") && target.status == "false" {
            eprintln!(
                "sanity: {} sobre uma claim false ({}) — vira related",
                out.action, target.id
            );
            out.action = "related".to_string();
            out.reason = format!("{} rebaixado por sanity (alvo false)", out.reason);
        }
    }
    // baixa confianca: ligacao com razao vazia/curta -> re-ask UMA
    // vez com prompt estrito diferente. Desacordo -> disputed, nao
    // chute (3.2).
    if out.action != "new" && out.ref_id.is_some() && out.reason.trim().len() < 4 {
        *llm_calls += 1;
        let strict = match classify_one_strict(gates, secrets, llm, chunk, &new.text, v, "reask") {
            Ok(s) => s,
            Err(e) => {
                // o re-ask falhou (LLM): mantém o veredicto original
                // — best-effort, o sono nao bloqueia
                eprintln!("sanity: re-ask estrito falhou (segue o original): {e}");
                return Ok(out);
            }
        };
        if strict.action == out.action && strict.ref_id == out.ref_id {
            out.reason = format!("{} (confirmado no re-ask)", out.reason);
        } else if strict.action == "new" {
            // o classificador desistiu da ligacao: respeita-se
            eprintln!("sanity: re-ask desfez a ligacao ({} -> new)", out.action);
            out = Verdict {
                action: "new".to_string(),
                ref_id: None,
                reason: "desfeita no re-ask estrito (sanity)".to_string(),
                conflict: false,
            };
        } else {
            // desacordo entre as duas leituras: nao se chuta — a claim
            // nasce "disputed" ligada, com a aresta RELATED_TO
            eprintln!(
                "sanity: desacordo do classificador ({} vs {}) — disputed",
                out.action, strict.action
            );
            out.action = "related".to_string();
            out.conflict = true;
            out.reason = format!(
                "desacordo do classificador: {} vs {}",
                out.action, strict.action
            );
        }
    }
    Ok(out)
}

fn rank(action: &str) -> u8 {
    match action {
        "contradicts" => 0,
        "supersedes" => 1,
        "duplicate" => 2,
        "supports" => 3,
        _ => 4,
    }
}

fn classify_one(
    gates: &Gates,
    secrets: &SecretStore,
    llm: &Llm,
    existing: &[Claim],
    new_text: &str,
    new_source: &str,
    rid: &str,
) -> Result<Verdict> {
    let mut list = String::new();
    for c in existing {
        list.push_str(&format!(
            "[{}] [{}] [{:.2}] [dominio: {}] [tipo: {}] {}\n",
            c.id, c.status, c.score, c.domain, c.kind, c.text
        ));
    }
    let system = "Es um classificador de claims de um sistema de memoria pessoal. \
Só liga claims que de facto falem do mesmo facto ou do mesmo entidade/tema. \
Quando em duvida, escolhe \"new\".";
    let body = format!(
        "Novo facto (fonte: {new_source}): {new_text}\n\n\
Claims existentes (id | estado | score | dominio | tipo | texto):\n\
{list}\n\
Decide UMA acao para o novo facto:
- \"new\": nada nas existentes e equivalente nem relacionado
- \"duplicate\": repete o facto de uma existente (mesma informacao, \
mesmas palavras ou nao) - dai o ref_id
- \"supports\": confirma ou reforca uma existente (dai o ref_id)
- \"contradicts\": contradiz uma existente (dai o ref_id)
- \"related\": e um facto DIFERENTE mas claramente sobre o mesmo \
entidade/tema de uma existente (ex.: o cartao de pagamento de um \
servico ja registado, ou outro facto sobre a mesma pessoa) - dai o \
ref_id; cria uma ligacao, nao reforga
- \"supersedes\": o novo facto SUBSTITUI ou ATUALIZA uma existente \
(porque o valor/estado mudou: password nova, preco novo, mudou de \
trabalho, ja nao paga o servico) - dai o ref_id; a existente fica \
marcada como versao antiga (superseded); NAO e contradicao: a antiga \
era verdadeira, so ficou desatualizada
- NOTA: se o novo facto fala de um credential (password, pin, chave, \
cartao) e ja ha uma existente [tipo: secret] do mesmo servico, o novo \
valor SUBSTITUI o antigo: supersedes, NUNCA duplicate (o texto pode \
ser igual, mas o valor mudou)
Exemplos:
- novo \"A password da Netflix agora e X\" + existente \"Password da Netflix\" => \
{{\"action\": \"supersedes\", \"ref_id\": \"cX\", \"reason\": \"password mudou\"}}
- novo \"O custo mensal da Netflix e 15,99 EUR\" + existente \"Custo mensal de 13,99 EUR\" => \
{{\"action\": \"supersedes\", \"ref_id\": \"cX\", \"reason\": \"preco novo substitui o antigo\"}}
- novo \"O user trabalha na Acme\" + existente \"O usuário trabalha na Acme.\" => \
{{\"action\": \"duplicate\", \"ref_id\": \"cX\", \"reason\": \"mesmo facto\"}}
- novo \"O cartao da Netflix e a Visa terminada em 4242\" + existente \"Password da Netflix\" => \
{{\"action\": \"related\", \"ref_id\": \"cX\", \"reason\": \"mesmo servico: Netflix\"}}
- novo \"O user vive no Porto\" + existentes sem mencao => \
{{\"action\": \"new\", \"ref_id\": null, \"reason\": \"sem equivalente\"}}
responde APENAS um objeto JSON: \
{{\"action\": \"...\", \"ref_id\": \"cX\" ou null, \"reason\": \"...\"}}",
    );
    parse_verdict(gates, secrets, llm, system, &body, rid)
}

/// 3.2: o re-ask estrito — prompt DIFERENTE (o mesmo prompt so
/// reproduz o mesmo erro do 8B), sem exemplos, com a duvida explicita.
fn classify_one_strict(
    gates: &Gates,
    secrets: &SecretStore,
    llm: &Llm,
    existing: &[Claim],
    new_text: &str,
    v: &Verdict,
    tag: &str,
) -> Result<Verdict> {
    let mut list = String::new();
    for c in existing {
        list.push_str(&format!(
            "[{}] [{}] [{:.2}] [dominio: {}] [tipo: {}] {}\n",
            c.id, c.status, c.score, c.domain, c.kind, c.text
        ));
    }
    let system = "Es um auditor de claims. A outra leitura propoe: \
\"{action}\" para ref_id {ref}. Confirma APENAS se tiveres certeza \
absoluta; caso contrario responde \"new\". Responde em pt, curto.";
    let system = system.replace("{action}", &v.action).replace("{ref}", v.ref_id.as_deref().unwrap_or("?"));
    let body = format!(
        "Novo facto: {new_text}\n\nClaims existentes:\n{list}\n\
responde APENAS um objeto JSON: \
{{\"action\": \"...\", \"ref_id\": \"cX\" ou null, \"reason\": \"...\"}}"
    );
    parse_verdict(gates, secrets, llm, &system, &body, tag)
}

/// chamada do classificador + parse tolerante (compartilhado pelo
/// veredicto normal e pelo re-ask estrito).
fn parse_verdict(
    gates: &Gates,
    secrets: &SecretStore,
    llm: &Llm,
    system: &str,
    body: &str,
    rid: &str,
) -> Result<Verdict> {
    // gates nivel 1 (v5): os valores de segredos nunca entram no
    // contexto do LLM (o texto do novo facto pode conter um)
    let system = gates::prompt_gated(gates, secrets, &system)?;
    let body = gates::prompt_gated(gates, secrets, &body)?;
    let v = match llm.chat_json("classify", rid, &system, &body, true) {
        Ok(v) => v,
        Err(e) => {
            let msg = format!("{e}");
            if msg.contains("resposta nao e JSON valido")
                || msg.contains("sem conteudo na resposta")
            {
                // lixo/vazio: default seguro e "new" (claim nova sem
                // ligacao) - a classificacao e best-effort e o sono
                // nao pode bloquear por uma chamada caprichosa. As
                // outras fatias continuam a poder achar ligacoes.
                eprintln!("classificacao sem resposta valida nesta fatia (default: new): {msg}");
                return Ok(Verdict {
                    action: "new".to_string(),
                    ref_id: None,
                    reason: "classificador sem resposta valida".to_string(),
                    conflict: false,
                });
            }
            // LLM inacessivel: aborta (as entradas ficam pendentes)
            return Err(e);
        }
    };
    gates::response_gated(gates, secrets, "classificador", &v.to_string());
    Ok(Verdict {
        action: v
            .get("action")
            .and_then(|a| a.as_str())
            .unwrap_or("new")
            .to_lowercase(),
        ref_id: v
            .get("ref_id")
            .and_then(|r| r.as_str())
            .map(|s2| s2.to_string()),
        reason: v
            .get("reason")
            .and_then(|r| r.as_str())
            .unwrap_or_default()
            .to_string(),
        conflict: false,
    })
}

fn apply(
    cfg: &Config,
    g: &Graph,
    v: &Verdict,
    claim: &Extracted,
    source: &str,
    secrets: &SecretStore,
    m: &mut Metrics,
    rep: &mut Report,
) -> Result<()> {
    let threshold = cfg.policy.verify_threshold;
    let reliability = g.source_reliability(source).unwrap_or(0.5);

    // ref_id tem de apontar para uma claim real; se nao, trata-se como nova
    let ref_id: Option<String> = v
        .ref_id
        .clone()
        .filter(|r| g.claim(r).ok().flatten().is_some());

    // 3.2: desacordo do classificador — a claim nasce "disputed"
    // ligada (RELATED_TO), sem chute de estado e sem bump
    if v.conflict {
        if let Some(r) = ref_id {
            let id = g.next_claim_id()?;
            let draft = draft_of(claim, source, "disputed", reliability);
            g.create_claim(&id, &draft)?;
            if draft.kind == "secret" {
                if let Some(val) = claim.secret_value.as_deref().filter(|s| !s.trim().is_empty()) {
                    // 6.7: escopo por dominio (a claim traz o dominio;
                    // "geral" = global, o default)
                    secrets.store_scoped(&id, &claim.domain, val)?;
                    m.secrets += 1;
                    rep.secrets += 1;
                }
            }
            g.add_edge(&id, &r, "RELATED_TO", &v.reason)?;
            m.claims_new += 1;
            rep.created += 1;
            rep.related += 1;
            m.related += 1;
            return Ok(());
        }
        // sem alvo valido: cai em "nova" abaixo
    }

    // Passo 5: um segredo novo sobre o mesmo facto NUNCA e consolidacao
    // - o valor novo nao pode ser descartado. O classifier so ve o
    // texto (que e identico ao da existente; o valor fica invisivel a
    // ele por design), por isso o fallback vive no codigo: se o alvo
    // e tambem um segredo com valor, reencena como supersedes.
    if v.action == "duplicate" && claim.kind == "secret" {
        let has_val = claim
            .secret_value
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some();
        if has_val {
            if let Some(r) = &ref_id {
                if let Ok(Some(ex)) = g.claim(r) {
                    if ex.kind == "secret" {
                        let v2 = Verdict {
                            action: "supersedes".to_string(),
                            ref_id: Some(r.clone()),
                            reason: "novo valor substitui o segredo anterior".to_string(),
                            conflict: false,
                        };
                        return apply(cfg, g, &v2, claim, source, secrets, m, rep);
                    }
                }
            }
        }
    }

    // Passo 4: duplicate = CONSOLIDACAO. O facto ja existe: reforga a
    // existente e nao cria um novo no (o bebe para de inchar a cada
    // re-extracao do mesmo facto).
    if v.action == "duplicate" {
        if let Some(r) = ref_id {
            rep.duplicates += 1;
            m.duplicates += 1;
            bump(g, &r, 0.10, threshold);
            return Ok(());
        }
        // ref_id invalido: cai em "nova" abaixo
    }

    let is_edge = matches!(
        v.action.as_str(),
        "supports" | "contradicts" | "related" | "supersedes"
    ) && ref_id.is_some();

    // estado de criacao
    let mut status = if reliability >= threshold { "verified" } else { "doxa" };
    if is_edge && v.action == "contradicts" {
        if let Some(ex) = g.claim(ref_id.as_ref().unwrap())? {
            if ex.status == "verified" || ex.score >= threshold {
                status = "false"; // memoria negativa: o falso e guardado, nao apagado
            } else {
                status = "disputed";
            }
        }
    }

    let id = g.next_claim_id()?;
    let draft = draft_of(claim, source, status, reliability);
    g.create_claim(&id, &draft)?;
    // v8: segredos - o valor encripta e fica fora do grafo (e do LLM).
    // 6.7: o escopo segue o dominio da claim ("geral" = global)
    if draft.kind == "secret" {
        if let Some(val) = claim.secret_value.as_deref().filter(|s| !s.trim().is_empty()) {
            secrets.store_scoped(&id, &claim.domain, val)?;
            m.secrets += 1;
            rep.secrets += 1;
        }
    }
    m.claims_new += 1;
    rep.created += 1;

    if is_edge {
        let r = ref_id.unwrap();
        // Passo 3: ligacoes retroativas - um facto novo sobre o mesmo
        // entidade/tema liga-se ao existente (RELATED_TO)
        let kind = match v.action.as_str() {
            "contradicts" => "CONTRADICTS",
            "related" => "RELATED_TO",
            "supersedes" => "SUPERSEDES",
            _ => "SUPPORTS",
        };
        g.add_edge(&id, &r, kind, &v.reason)?;
        match v.action.as_str() {
            "supports" => {
                rep.supports += 1;
                m.supports += 1;
                bump(g, &r, 0.05, threshold);
            }
            "related" => {
                rep.related += 1;
                m.related += 1;
            }
            "supersedes" => {
                // passo 5: a antiga NAO e falsa - era verdadeira e
                // ficou desatualizada. Fica marcada e a ligacao
                // SUPERSEDES liga a nova a antiga.
                rep.superseded += 1;
                m.superseded += 1;
                if let Some(ex) = g.claim(&r)? {
                    if ex.status == "verified" || ex.status == "doxa" {
                        g.update_claim(&r, Some("superseded"), None)?;
                    }
                }
            }
            "contradicts" => {
                rep.contradictions += 1;
                m.contradictions += 1;
                if status == "false" {
                    m.marked_false += 1;
                    rep.marked_false += 1;
                } else if let Some(ex) = g.claim(&r)? {
                    // a existente deixa de estar confirmada: passa a disputada
                    if ex.status == "verified" {
                        g.update_claim(&r, Some("disputed"), None)?;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn draft_of(claim: &Extracted, source: &str, status: &str, reliability: f64) -> ClaimDraft {
    // v8: categorizacao dinamica com valores por defeito sensatos
    let kind = if claim.kind.is_empty() { "fact" } else { claim.kind.as_str() };
    let domain = if claim.domain.is_empty() { "geral" } else { claim.domain.as_str() };
    let sensitivity = if claim.sensitivity.is_empty() {
        if kind == "secret" { "secret" } else { "personal" }
    } else {
        claim.sensitivity.as_str()
    };
    let attrs = if claim.attributes.is_object() && !claim.attributes.as_object().unwrap().is_empty() {
        claim.attributes.to_string()
    } else {
        "{}".to_string()
    };
    let event_time = claim
        .event_time
        .as_deref()
        .and_then(parse_date)
        .unwrap_or(0);
    ClaimDraft {
        text: claim.text.clone(),
        status: status.to_string(),
        score: reliability,
        source: source.to_string(),
        domain: domain.to_string(),
        kind: kind.to_string(),
        sensitivity: sensitivity.to_string(),
        attrs,
        event_time,
    }
}

/// Reforco na claim existente; promove a "verified" ao passar o threshold.
/// 3.6: se a claim tinha sido rebaixada pelo decaimento (auto_demoted
/// nos attrs), a reafirmacao retira a marca — o decaimento e reversivel.
/// 5.3: o rasto do doom-loop no error log (idempotente por assinatura:
/// a mesma chamada abortada 10x so aparece uma vez). As palavras aqui
/// sao do sistema, nao do user: a injecao 4.2 so as mostra se a
/// pergunta do user bater com os termos — e nesse caso "nao repetir a
/// mesma chamada" e exatamente a mensagem certa.
fn doom_error_log(err_log: &feedback::ErrorLog, sig: &str, stage: &str) {
    let e = ErrorEntry {
        key: format!("dl-{stage}-{sig}"),
        ts: now_ts(),
        question: format!("doom-loop: chamada LLM '{stage}' repetida (assinatura {sig})"),
        correction:
            "nao repetir a mesma chamada identica 3 vezes; variar o prompt \
ou o contexto antes de tentar de novo"
                .to_string(),
    };
    if let Err(e) = err_log.append(&e) {
        eprintln!("doom-loop: error log falhou: {e}");
    }
}

fn bump(g: &Graph, id: &str, delta: f64, threshold: f64) {
    if let Ok(Some(ex)) = g.claim(id) {
        let ns = (ex.score + delta).min(1.0);
        let st = if ns >= threshold { "verified" } else { ex.status.as_str() };
        let _ = g.update_claim(id, Some(st), Some(ns));
        let a: serde_json::Value =
            serde_json::from_str(&ex.attrs).unwrap_or(serde_json::json!({}));
        if a.get("auto_demoted").and_then(|v| v.as_bool()).unwrap_or(false) {
            let mut a = if a.is_object() { a } else { serde_json::json!({}) };
            a.as_object_mut().unwrap().remove("auto_demoted");
            a.as_object_mut().unwrap().remove("prev_score");
            let _ = g.set_claim_attrs(id, &a.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim(id: &str, text: &str) -> Claim {
        Claim {
            id: id.to_string(),
            text: text.to_string(),
            status: "verified".to_string(),
            score: 0.5,
            source: "user".to_string(),
            created: 1,
            updated: 1,
            domain: "pessoal".to_string(),
            kind: "fact".to_string(),
            sensitivity: "personal".to_string(),
            attrs: "{}".to_string(),
            event_time: 0,
        }
    }

    fn entry(text: &str, answer: Option<&str>, status: Option<&str>) -> RawEntry {
        RawEntry {
            ts: 1,
            source: "opencode".into(),
            text: text.to_string(),
            context: None,
            answer: answer.map(str::to_string),
            status: status.map(str::to_string),
        }
    }

    #[test]
    fn extract_base_upstream_inclui_a_resposta() {
        let e = entry(
            "o que decidimos no deploy?",
            Some("decidimos usar Neo4j para o grafo"),
            Some("upstream"),
        );
        assert_eq!(
            extract_base(&e),
            "Pergunta: o que decidimos no deploy?\n\
             Resposta: decidimos usar Neo4j para o grafo"
        );
    }

    #[test]
    fn extract_base_resposta_propria_nao_entra() {
        // resposta do proprio bebe (cli/api) ou do 8B em modo
        // degradado = circular: so a pergunta vai ao extrator
        let e = entry("qual e o projeto?", Some("o projeto e o nous"), Some("ok"));
        assert_eq!(extract_base(&e), "qual e o projeto?");
        let d = entry(
            "qual e o projeto?",
            Some("o projeto e o nous"),
            Some("degraded"),
        );
        assert_eq!(extract_base(&d), "qual e o projeto?");
    }

    #[test]
    fn extract_base_upstream_sem_resposta_so_a_pergunta() {
        // tool_call puro (sem conteudo) ou resposta vazia: pergunta
        let e = entry("pergunta longa", None, Some("upstream"));
        assert_eq!(extract_base(&e), "pergunta longa");
        let e2 = entry("pergunta longa", Some("   "), Some("upstream"));
        assert_eq!(extract_base(&e2), "pergunta longa");
    }

    #[test]
    fn extract_base_entrada_sem_estruturar_so_o_texto() {
        // ingest direta (sem resposta/status): o texto como esta
        let e = entry("fragmento de conhecimento", None, None);
        assert_eq!(extract_base(&e), "fragmento de conhecimento");
    }

    #[test]
    fn extract_base_trunca_a_resposta_longa() {
        let longa = "x".repeat(EXTRACT_ANSWER_CAP + 500);
        let e = entry("pergunta", Some(&longa), Some("upstream"));
        let b = extract_base(&e);
        assert!(b.len() <= "Pergunta: pergunta\nResposta: ".len() + EXTRACT_ANSWER_CAP);
        assert!(!b.contains(&"x".repeat(EXTRACT_ANSWER_CAP + 1)));
        assert!(b.contains(&"x".repeat(EXTRACT_ANSWER_CAP)));
    }

    #[test]
    fn marker_junk_apana_os_marcadores_copiados() {
        // medido no 1o sono com resposta upstream: o 8B copiou os
        // marcadores para o texto da claim
        assert!(is_marker_junk("Resposta: Registei a decisao sobre os commits"));
        assert!(is_marker_junk("Pergunta: qual e o projeto?"));
        assert!(is_marker_junk(
            "[Contexto do chamador: projeto 'AI - Studies' (directoria C:\\...)]"
        ));
        // proposicao limpa passa
        assert!(!is_marker_junk(
            "O padrao de commits passa a ser feat: X para funcionalidades"
        ));
    }

    #[test]
    fn pre_ranking_elege_a_fatia_com_sobreposicao() {
        // 4 fatias de filler + 1 fatia que partilha termos de
        // conteudo com a claim nova: so essa e candidata
        let mut existing: Vec<Claim> = Vec::new();
        for i in 0..(CLASSIFY_CHUNK * 4) {
            existing.push(claim(
                &format!("f{i}"),
                &format!("texto de preenchimento numero {i} sobre futebol"),
            ));
        }
        existing.push(claim(
            "cach",
            "o fingerprint da cache inclui o template do prompt",
        ));
        let ranked = rank_chunks(
            &existing,
            "a cache de respostas usa o template do prompt no fingerprint",
        );
        assert_eq!(ranked.len(), 1, "so a fatia com sobreposicao");
        let chunk = &existing[ranked[0] * CLASSIFY_CHUNK..];
        assert!(chunk.iter().any(|c| c.id == "cach"));
    }

    #[test]
    fn pre_ranking_sem_sobreposicao_dao_zero_chamadas() {
        // sem >= 2 termos de conteudo partilhados: zero candidatos
        // (o veredicto cai em "new" sem gastar o kernel — o principio
        // do gate 10)
        let existing: Vec<Claim> = (0..CLASSIFY_CHUNK)
            .map(|i| claim(&format!("f{i}"), &format!("futebol basquete {i}")))
            .collect();
        assert!(rank_chunks(&existing, "o tempo de resposta do daemon").is_empty());
        // texto sem tokens de conteudo tambem: zero
        assert!(rank_chunks(&existing, "que e a").is_empty());
    }

    #[test]
    fn pre_ranking_limita_a_top_k_por_score() {
        // 6 fatias com sobreposicao: so as 3 com mais termos
        let mut existing: Vec<Claim> = Vec::new();
        for chunk_i in 0..6 {
            let termos = match chunk_i {
                0 => "fingerprint template prompt cache resposta",
                1 => "fingerprint template cache",
                2 => "fingerprint prompt cache",
                3 => "fingerprint cache",
                4 => "fingerprint cache",
                _ => "cache",
            };
            for _ in 0..CLASSIFY_CHUNK {
                existing.push(claim(&format!("t{}", existing.len()), termos));
            }
        }
        let ranked = rank_chunks(
            &existing,
            "o fingerprint da cache inclui o template do prompt de resposta",
        );
        assert_eq!(ranked.len(), CLASSIFY_TOP_K);
        // a mais rica (5 termos) e a primeira
        assert_eq!(ranked[0], 0);
    }
}
