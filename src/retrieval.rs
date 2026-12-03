/// Fase 2 (plano RAG): retrieval deterministico + caminho da resposta.
/// Zero LLM novo: matching de tokens contra o grafo.
///
/// - 2.1 Scorer de keywords: token da pergunta vs claim — texto 2.0,
///   dominio 1.5, kind 3.0. Score ausente (0) = "nunca cortado por
///   piso": ausencia de evidencia != irrelevancia, por isso o item
///   fraco continua a ser considerado ate ao gate.
/// - 2.2 Injecao orcamentada por kind + ranking (score, entao
///   recencia em event_time, entao id para determinismo).
/// - 2.3 Shrinker: piso de relevancia rel=0.25 (corta acima, nunca
///   abaixo; NUNCA esvazia a lista — o item fraco chega ao gate para
///   produzir "Nao sei" honesto).
/// - 2.4 Guarda de status: o primary exclui superseded/false;
///   superseded so entra como contexto historico via 2.5.
/// - 2.5 Expansao tipada ancorada nas claims recuperadas: max 5
///   ligadas, max 2 por ancora, cada linha com a relacao vista da
///   ancora e a marca [historical]. A regra temporal "supersede =
///   antigo mas verdadeiro" deixa de depender de inferencia do 8B.
///   (decisao: false NAO entra na expansao — a regra 4 do prompt
///   cobre-a; e protege do modelo citar o valor proibido)
/// - 2.6 Gate de confianca deterministico: evidencia zero ou fraca
///   (top_rel < 0.30) -> bloco "cobertura BAIXA" com a pergunta
///   citada e o numero, SEM gastar o LLM. (a iscao de conhecimento
///   geral do RAG fica desligada no bebe: a identidade e "memoria
///   so" — regra 2 do prompt epistemico; o ambiente hibrido P3
///   reintroduzi-la-ia)
/// - 2.7 Protocolo de abstincao: mensagem fixa "o que preciso em
///   seguida" + as 12 claims mais proximas (zero LLM) + marker
///   [MATCH NA MEMORIA] quando a cobertura e alta.
/// - 2.8 Check de grounding zero-LLM no output: sobreposicao de
///   termos entre a resposta e as claims injetadas; abaixo do
///   limiar (0.25) -> forcar 2.7.
use crate::embed::{cosine, HybridData};
use crate::entities::{resolve, Entity};
use crate::graph::Claim;
use crate::raw::fmt_ts;
use crate::text::{norm_pt, tokenize};
use std::collections::{HashMap, HashSet};

pub const WEIGHT_TEXT: f64 = 2.0;
pub const WEIGHT_DOMAIN: f64 = 1.5;
pub const WEIGHT_KIND: f64 = 3.0;
/// 2.3: piso de relevancia (rel = score / n_tokens_da_pergunta)
pub const FLOOR: f64 = 0.25;
/// 2.6: cobertura abaixo disto = "Nao sei" sem gastar o LLM
pub const GATE_LOW: f64 = 0.30;
/// 2.7: cobertura a partir disto = marker [MATCH NA MEMORIA]
pub const GATE_HIGH: f64 = 0.75;
/// 10: gate de cobertura do tema (estilo RAG confidence_gate, no
/// retrieval e nao na resposta). O grafo tem cobertura da pergunta se
/// (a) a fracao de tokens de conteudo da pergunta com raiz em alguma
/// claim viva e >= GATE_COV (o grafo tem o TEMAS das palavras da
/// pergunta) OU (b) ha uma claim semanticamente proxima (max_sim >=
/// GATE_SEMANTIC — a parafase: a pergunta usa outras palavras mas o vetor
/// bate). Abaixo dos dois = o grafo nao tem o tema -> "Nao sei" sem
/// gastar o LLM. Calibrado no golden: g15 (tema ausente) cov 0.5 /
/// sim 0.515; os 15 que respondem cov 1.0 (margem 0.5, contra 0.015
/// do sim puro).
pub const GATE_COV: f64 = 0.75;
pub const GATE_SEMANTIC: f64 = 0.58;
/// 2.8: fracao de termos da resposta que tem de aparecer na
/// pergunta + claims injetadas
pub const GROUND_MIN: f64 = 0.25;
/// 2.2: teto total do primary (cap 14 do RAG)
/// 7: escala pos-migracao (8.5k claims, quase todas verified) — o teto
/// antigo (8 verified) deixava o bebe a ver 8 claims em 8.5k; 12/16
/// mantem o prompt bounded e da margem ao rerank
pub const CAP_PRIMARY: usize = 20;
const VERIFIED_BUDGET: usize = 16;
const DEFAULT_KIND_BUDGET: usize = 3;
/// 2.5: limites da expansao
pub const MAX_EXPANDED: usize = 5;
const MAX_PER_ANCHOR: usize = 2;
const MAX_ANCHORS: usize = 3;

/// Claim com o score do 2.1 (rel = score normalizado pelos tokens
/// da pergunta; pode ultrapassar 1.0 quando o kind bate).
#[derive(Debug, Clone)]
pub struct Scored {
    pub claim: Claim,
    pub score: f64,
    pub rel: f64,
    /// 2.5: a relacao vista da ancora (so nos expandidos)
    pub label: Option<String>,
}

/// Resultado do retrieval para um ask.
#[derive(Debug, Clone)]
pub struct Selection {
    /// gates (kind="gate") — entram sempre no prompt
    pub gates: Vec<Claim>,
    /// ranking completo (score desc, recencia, id) — o "antes" do
    /// orcamento; alimenta o anexo do 2.7
    pub ranked: Vec<Scored>,
    /// 2.2+2.3: o que entra na seccao Claims (ordenado por ranking)
    pub primary: Vec<Scored>,
    /// 2.5: contexto relacionado/historico (fora do orcamento)
    pub expanded: Vec<Scored>,
    /// 2.4b: claims REJEITADAS (false) que a pergunta toca — o bebe
    /// ve-as para contradizer diretamente (regra 10), nunca como base
    pub rejected: Vec<Scored>,
    /// relevancia maximo do ranking (0 se vazio) — sinal do gate
    pub top_rel: f64,
    /// 10: fracao dos tokens de conteudo da pergunta com raiz em
    /// alguma claim viva (sinal lexical do gate de cobertura)
    pub coverage: f64,
    /// 10: maior similaridade semantica da pergunta com as claims
    /// vivas embeddadas (0.0 sem embeds; sinal semantico do gate)
    pub max_sim: f64,
}

/// Sinónimos do scorer: a pergunta usa um termo, a claim outro.
/// Pequeno e explícito (sem LLM): cada entrada e "token da
/// pergunta -> outros termos a procurar na claim".
const SYNONYMS: &[(&str, &[&str])] = &[
    ("trabalho", &["trabalha"]),
    ("moro", &["mora", "morada", "lives"]),
    ("morar", &["morada", "lives"]),
    ("morada", &["mora"]),
    ("preco", &["custo", "precos"]),
    ("mensalidade", &["custo", "mensal"]),
    ("custos", &["custo"]),
    ("senha", &["password"]),
    ("password", &["senha"]),
];

/// Triggers de kind (2.1): token da pergunta -> kind da claim.
/// ATENCAO: o filtro de stopwords (text.rs) deixa passar todos
/// estes tokens de proposito.
const KIND_TRIGGERS: &[(&str, &str)] = &[
    ("password", "secret"),
    ("senha", "secret"),
    ("segredo", "secret"),
    ("cartao", "secret"),
    ("preco", "cost"),
    ("custo", "cost"),
    ("custos", "cost"),
    ("mensalidade", "cost"),
    ("prazo", "deadline"),
    ("deadline", "deadline"),
    ("preferencia", "preference"),
    ("prefere", "preference"),
];

fn probes(t: &str) -> Vec<&str> {
    let mut v = vec![t];
    if let Some((_, alts)) = SYNONYMS.iter().find(|(k, _)| *k == t) {
        v.extend_from_slice(alts);
    }
    v
}

fn probes_match(t: &str, hay: &str) -> bool {
    probes(t).iter().any(|p| hay.contains(p))
}

/// Texto pesquisavel de uma claim: texto + dominio (+ os alias da
/// entidade, 6.3) + atributos + ano do event_time ("em 2025" ancora
/// a claim certa). Tudo em norm_pt — a mesma normalizacao dos evals.
/// Com a tabela vazia (6.3) o dominio entra como a propria canonica:
/// para nomes ja limpos e identico ao de antes.
pub fn claim_hay(c: &Claim, ents: &[Entity]) -> String {
    claim_hay_capped(c, ents, usize::MAX)
}

/// 7: teto do texto que vai para o EMBED (chars do claim_hay).
/// Claims longas (resumos de sessao de 1-1.4k chars) diluiam o
/// coseno: a claim certa perdia para claims curtas com similaridade
/// media (medido: resumo de 1405 chars em 0.54-0.72 dependendo do
/// modelo, quando o cabecalho sozinho jancara bem). O cabecalho e
/// onde mora o assunto da claim. O scoring lexical (claim_hay)
/// continua com o texto COMPLETO — so o vetor e truncado.
pub const EMBED_TEXT_MAX: usize = 600;

/// 7: o texto que o daemon embute por claim: o TEXTO truncado a
/// EMBED_TEXT_MAX + a metadados COMPLETA (dominio, alias, attrs e
/// data). Truncar o hay inteiro (a versao inicial) cortava os
/// metadados das claims longas — e neles que moram os sinais que
/// distinguem claims do mesmo dominio ("demo-rag", "2026-10-23").
/// O warmup e o ask tem de usar a mesma funcao (a cache e o sha256
/// do texto). O scoring lexical (claim_hay) continua com tudo.
pub fn claim_hay_embed(c: &Claim, ents: &[Entity]) -> String {
    claim_hay_capped(c, ents, EMBED_TEXT_MAX)
}

fn claim_hay_capped(c: &Claim, ents: &[Entity], text_max: usize) -> String {
    // a data COMPLETA do event_time, nao so o ano — a pergunta
    // "na sessao de 23 de outubro de 2026" tem de ancorar
    // lexicalmente a claim com event_time 2026-10-23 (os tokens
    // "23" + "2026" sobrevivem ao tokenize; so o ano nao distinguia
    // sessoes do mesmo mes)
    let mut hay: String = norm_pt(&c.text).chars().take(text_max).collect();
    hay.push(' ');
    let dom_canon = resolve(ents, &c.domain);
    hay.push_str(&dom_canon);
    if let Some(e) = ents.iter().find(|e| e.canonical == dom_canon) {
        for a in &e.aliases {
            hay.push(' ');
            hay.push_str(a);
        }
    }
    hay.push(' ');
    hay.push_str(&norm_pt(&c.attrs));
    if c.event_time > 0 {
        hay.push(' ');
        hay.push_str(&fmt_ts(c.event_time));
    }
    hay
}

/// 2.1: score de cada claim da lista (gates ja fora) contra a
/// pergunta. `ents`: a tabela de alias do 6.3 (vazia = scoring
/// identico ao de antes — o golden set depende disso). Devolve o
/// ranking completo (score > 0).
pub fn score_question(question: &str, claims: &[Claim], ents: &[Entity]) -> Vec<Scored> {
    let qtok = tokenize(question);
    let mut out: Vec<Scored> = Vec::new();
    for c in claims.iter().filter(|c| c.kind != "gate") {
        let hay = claim_hay(c, ents);
        let dom = resolve(ents, &c.domain);
        let mut score = 0.0;
        for t in &qtok {
            if probes_match(t, &hay) {
                score += WEIGHT_TEXT;
            }
            if let Some((_, kind)) = KIND_TRIGGERS.iter().find(|(k, _)| *k == t) {
                if c.kind == *kind {
                    score += WEIGHT_KIND;
                }
            }
        }
        // o dominio e UM sinal (um rotulo curto): bate no maximo
        // uma vez — por token contaria o mesmo rotulo 2-3x
        if !dom.is_empty() && qtok.iter().any(|t| dom.contains(t)) {
            score += WEIGHT_DOMAIN;
        }
        if score > 0.0 {
            let rel = score / qtok.len().max(1) as f64;
            out.push(Scored { claim: c.clone(), score, rel, label: None });
        }
    }
    out.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.claim.event_time.cmp(&a.claim.event_time))
            .then(a.claim.id.cmp(&b.claim.id))
    });
    out
}

/// 10: cobertura de conteudo da pergunta: que fracao dos tokens de
/// conteudo (tokenize, ja sem stopwords) tem raiz em alguma claim
/// VIVA (o MESMO matching do scoring: probes_match sobre claim_hay,
/// com sinonimos). E a metade lexical do retrieval hibrido a responder
/// "o grafo tem o tema desta pergunta?". Zero LLM.
///
/// Sem tokens de conteudo (pergunta so com stopwords) = 1.0: nada a
/// cobrir, o gate lexical nao deve abster (a decissao vai para o
/// semantico/LLM). Uma fracao alta = o grafo tem as palavras do tema;
/// uma baixa = o tema especifico nao existe (o caso "equipa de
/// futebol" com futebol/favorita ausentes).
pub fn content_coverage(question: &str, alive: &[Claim], ents: &[Entity]) -> f64 {
    let qtok = tokenize(question);
    if qtok.is_empty() {
        return 1.0;
    }
    let covered = qtok
        .iter()
        .filter(|t| alive.iter().any(|c| probes_match(t, &claim_hay(c, ents))))
        .count();
    covered as f64 / qtok.len() as f64
}

/// 10: o gate de cobertura (ver GATE_COV/GATE_SEMANTIC): o grafo tem
/// cobertura da pergunta? `max_sim`: a maior similaridade semantica
/// da pergunta com as claims vivas embeddadas (0.0 sem embeds).
/// Abstincao e `!coverage_ok`.
pub fn coverage_ok(coverage: f64, max_sim: f64) -> bool {
    coverage >= GATE_COV || max_sim >= GATE_SEMANTIC
}

/// 6.6: a constante classica do reciprocal rank fusion
pub const RRF_K: f64 = 60.0;
/// 6.6: pesos do rerank. 7 (escala pos-migracao): o sim puro (0.65)
/// soterrava claims com evidencia lexical forte — claims longas
/// (resumos de sessao de 1000 chars) diluem o coseno e perdiam para
/// claims curtas recentes com sim medio. O min(rel,1) entra no score:
/// a evidencia lexical e agora componente do ranking, nao so
/// tie-breaker (o rel continua a alimentar os gates 2.6/MATCH, como
/// antes).
const RERANK_SIM: f64 = 0.5;
const RERANK_KW: f64 = 0.3;
const RERANK_REC: f64 = 0.1;
const RERANK_IMP: f64 = 0.1;
/// 7: a pergunta ANCORADA numa data exata ("na sessao de 23 de
/// outubro de 2026") tem a data como o sinal mais forte — mas o
/// coseno de uma resumo longo anda em 0.48-0.52 e a claim certa
/// perdia para claims do MESMO dominio de outros meses por 0.007-0.02
/// no score composto (medido no golden: c5338 em 14o com rel maximo;
/// c2810 em 35o). Claims com event_time na data da pergunta ganham
/// este bonus: 0.15 sobe a ancorada para o topo sem soterrar a
/// evidencia do resto (o sim puro vale ate 0.5).
pub const DATE_BONUS: f64 = 0.15;

/// Meses PT (apos norm_pt; a comparacao e sempre minuscula sem
/// acentos) — o parser de data da pergunta.
const MESES: [&str; 12] = [
    "janeiro", "fevereiro", "marco", "abril", "maio", "junho", "julho",
    "agosto", "setembro", "outubro", "novembro", "dezembro",
];

/// 7: a data ancorada na pergunta: (dia, mes, ano); 0 = ausente.
/// So uma data COM DIA ancora ("em 2026" sozinha = centenas de
/// claims; dia ausente = sem bonus). Padroes (tokens apos tokenize,
/// numeros e nomes de mes sobrevivem; "de" e stopword):
/// - "23 de outubro de 2026" -> (23, 10, 2026)
/// - "22 10 2026" (data numerica) -> (22, 10, 2026)
/// - "de 23 de 2026" (mes omisso) -> (23, 0, 2026)
/// Pub para a rota /v1/debug/select recomputar a mesma ancora.
pub fn question_date(qtok: &[String]) -> (u32, u32, u32) {
    let mut year = 0u32;
    let mut month = 0u32;
    let mut shorts: Vec<u32> = Vec::new();
    for t in qtok {
        if let Ok(v) = t.parse::<u32>() {
            if (1900..=2100).contains(&v) {
                year = v;
            } else if (1..=31).contains(&v) {
                shorts.push(v);
            }
        }
        if let Some(m) = MESES.iter().position(|m| *m == t.as_str()) {
            month = (m + 1) as u32;
        }
    }
    if year == 0 {
        return (0, 0, 0);
    }
    let day = if month > 0 {
        shorts.first().copied().unwrap_or(0)
    } else if shorts.len() >= 2 {
        if (1..=12).contains(&shorts[1]) {
            month = shorts[1];
        }
        shorts[0]
    } else {
        shorts.first().copied().unwrap_or(0)
    };
    if day == 0 {
        (0, 0, 0)
    } else {
        (day, month, year)
    }
}

/// 7: o event_time da claim bate na data ancorada (ano + dia; o mes
/// tambem, se a pergunta o diz). Pub para o hint [DATA] do ask usar a
/// MESMA semantica do dbonus (retrieval 7) — uma so regra de data.
pub fn claim_matches_date(event_time: i64, day: u32, month: u32, year: u32) -> bool {
    if event_time <= 0 {
        return false;
    }
    let (y, m, d) = crate::raw::ts_civil(event_time);
    y as u32 == year && d as u32 == day && (month == 0 || m as u32 == month)
}

/// 7 (calibracao): os componentes do rerank por candidato. A rota
/// /v1/debug/select devolve isto: num grafo de 8.5k claims uma claim
/// sai do pool por margens de 0.01 no score composto e "nao esta no
/// pool" nao e diagnostico. `hybrid_fuse` e a projecao disto em
/// Scored (a mesma ordem, os mesmos valores).
pub struct FuseItem {
    pub id: String,
    pub kind: String,
    pub status: String,
    /// rel LEXICAL bruto (o componente do score usa min(rel, 1))
    pub rel: f64,
    pub sim: f64,
    pub rec: f64,
    pub imp: f64,
    /// 7: bonus de data ancorada (DATE_BONUS ou 0)
    pub dbonus: f64,
    /// RRF — o tie-breaker da ordem hibrida
    pub rrf: f64,
    /// score final do rerank
    pub score: f64,
}

/// 6.6: hibridar o ranking lexical (BM25-like) com o coseno
/// (embeddings locais). RRF k=60 define o pool de candidatos (a uniao
/// dos dois rankings — uma claim que o lexical nunca ve entra aqui se
/// a semantica a puxa); o rerank (0.5 similaridade + 0.3 evidencia
/// lexical + 0.1 recencia + 0.1 importancia, 7) define a ordem final.
/// `rel` fica o rel LEXICAL de cada claim: os gates 2.6 e [MATCH]
/// veem a mesma evidencia de antes (o golden set depende desta
/// estabilidade).
fn hybrid_fuse(
    ranked_kw: &[Scored],
    alive: &[Claim],
    h: &HybridData,
    qdate: (u32, u32, u32),
) -> Vec<Scored> {
    hybrid_detail(ranked_kw, alive, h, qdate)
        .into_iter()
        .map(|d| {
            let c = alive.iter().find(|c| c.id == d.id).unwrap().clone();
            Scored {
                claim: c,
                score: d.score,
                rel: d.rel,
                label: None,
            }
        })
        .collect()
}

/// 7 (calibracao): o fuse hibrido com os componentes por candidato
/// (FuseItem). `qdate`: a data ancorada na pergunta ((dia, mes, ano);
/// 0 = sem ancora) — claims com event_time nessa data ganham
/// DATE_BONUS (ver a constante). Ordem final: score desc, RRF desc,
/// id asc.
pub fn hybrid_detail(
    ranked_kw: &[Scored],
    alive: &[Claim],
    h: &HybridData,
    qdate: (u32, u32, u32),
) -> Vec<FuseItem> {
    let mut kw_rank: HashMap<&str, usize> = HashMap::new();
    for (r, s) in ranked_kw.iter().enumerate() {
        kw_rank.insert(s.claim.id.as_str(), r + 1);
    }
    let mut cos_ranked: Vec<(usize, f64)> = Vec::new();
    for (i, c) in alive.iter().enumerate() {
        if let Some(v) = h.cemb.get(&c.id) {
            cos_ranked.push((i, cosine(&h.qemb, v)));
        }
    }
    cos_ranked.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(alive[a.0].id.cmp(&alive[b.0].id))
    });
    let mut cos_rank: HashMap<&str, usize> = HashMap::new();
    for (r, (i, _)) in cos_ranked.iter().enumerate() {
        cos_rank.insert(alive[*i].id.as_str(), r + 1);
    }
    let kw_rel: HashMap<&str, f64> = ranked_kw
        .iter()
        .map(|s| (s.claim.id.as_str(), s.rel))
        .collect();
    #[derive(Clone, Copy)]
    struct Cand {
        idx: usize,
        rrf: f64,
        score: f64,
        sim: f64,
        rec: f64,
        imp: f64,
        rel: f64,
        dbonus: f64,
    }
    let mut cands: Vec<Cand> = Vec::new();
    for (i, c) in alive.iter().enumerate() {
        let in_kw = kw_rank.get(c.id.as_str()).copied();
        let in_cos = cos_rank.get(c.id.as_str()).copied();
        if in_kw.is_none() && in_cos.is_none() {
            continue; // nem o lexical nem a semantica a veem
        }
        let rrf = in_kw
            .map(|r| 1.0 / (RRF_K + r as f64))
            .unwrap_or(0.0)
            + in_cos
                .map(|r| 1.0 / (RRF_K + r as f64))
                .unwrap_or(0.0);
        let sim = h
            .cemb
            .get(&c.id)
            .map(|v| cosine(&h.qemb, v))
            .unwrap_or(0.0);
        let age_days = h.now.saturating_sub(c.updated) as f64 / 86_400.0;
        let rec = 1.0 / (1.0 + age_days / 30.0);
        let imp = c.score.clamp(0.0, 1.0);
        let rel = kw_rel.get(c.id.as_str()).copied().unwrap_or(0.0);
        let (qd, qm, qy) = qdate;
        let dbonus = if qy > 0 && qd > 0 && claim_matches_date(c.event_time, qd, qm, qy) {
            DATE_BONUS
        } else {
            0.0
        };
        let score = RERANK_SIM * sim
            + RERANK_KW * rel.min(1.0)
            + RERANK_REC * rec
            + RERANK_IMP * imp
            + dbonus;
        cands.push(Cand {
            idx: i,
            rrf,
            score,
            sim,
            rec,
            imp,
            rel,
            dbonus,
        });
    }
    cands.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.rrf.partial_cmp(&a.rrf).unwrap_or(std::cmp::Ordering::Equal))
            .then(alive[a.idx].id.cmp(&alive[b.idx].id))
    });
    cands
        .into_iter()
        .map(|c| {
            let cl = &alive[c.idx];
            FuseItem {
                id: cl.id.clone(),
                kind: cl.kind.clone(),
                status: cl.status.clone(),
                rel: c.rel,
                sim: c.sim,
                rec: c.rec,
                imp: c.imp,
                dbonus: c.dbonus,
                rrf: c.rrf,
                score: c.score,
            }
        })
        .collect()
}

fn kind_budget(kind: &str) -> usize {
    match kind {
        "preference" => 3,
        "deadline" => 3,
        "event" => 5,
        // 7: escala pos-migracao — no grafo do RAG 77% das claims sao
        // facts (6.6k/8.5k); o orcamento de 8 cortava a claim certa
        // (resumo de sessao com rel maximo) em 9o-10o lugar por pura
        // contagem, nao por merito
        "fact" => 12,
        _ => DEFAULT_KIND_BUDGET,
    }
}

/// 10: janela do MMR (acima disto a ordem ja e pouco relevante para o
/// orcamento — o custo e O(n^2) cosines na janela)
const MMR_WINDOW: usize = 40;
/// 10: acima deste cosine a claim e near-duplicate de uma ja mantida
const MMR_SIM: f64 = 0.80;

/// 10: MMR (o RAG tem o mesmo no reranker.py): near-duplicates de uma
/// claim mantida afundam para o fim da janela; o resto mantem a ordem
/// do ranking. Deterministico. Sem embeds de uma claim = nunca
/// duplicate (e mantida) — o caminho lexical nunca chega aqui.
fn mmr_diversify(ranked: &[Scored], h: &HybridData) -> Vec<Scored> {
    let n = ranked.len().min(MMR_WINDOW);
    let mut kept: Vec<Scored> = Vec::with_capacity(n);
    let mut sunk: Vec<Scored> = Vec::new();
    for s in ranked.iter().take(n) {
        let dup = kept.iter().any(|k| {
            matches!(
                (h.cemb.get(&k.claim.id), h.cemb.get(&s.claim.id)),
                (Some(a), Some(b)) if cosine(a, b) > MMR_SIM
            )
        });
        if dup {
            sunk.push(s.clone());
        } else {
            kept.push(s.clone());
        }
    }
    kept.extend(sunk);
    let mut out = kept;
    out.extend(ranked.iter().skip(n).cloned());
    out
}

/// 10f: anchor dedup — ha dominancia forte (rel da #1 > 1.5x a da
/// #2) e as claims do contexto estao no MESMO topico da anchor no
/// espaco de embeds (cos > ANCHOR_SIM): as narratives concorrentes
/// da mesma familia sobrepõem-se a anchor na resposta do 8B (g09:
/// a claim certa era #1 com rel 1.94 e o 8B respondia com outro
/// incidente 520 real da memoria; g04: a claim certa era #1 com a
/// dica [DOMINANCIA] e o 8B respondia com 13 claims da familia
/// SonarQube). O MMR (0.80) so as afunda; aqui saem do prompt.
/// Calibrado contra o grafo real (varredura das 16 amostras do
/// golden, /v1/debug/cosine): nas 4 amostras com dominancia, as
/// primas do mesmo topico medem 0.47-0.65 da anchor e as anchors
/// contem sozinhas a resposta esperada; 0.45 fica abaixo do
/// sequestrador mais baixo (0.467) e remove a narrativa irmao
/// inteira, mantendo so o topico distante (cos <= 0.45) como
/// contexto. Nas 12 amostras sem dominancia a funcao e no-op.
/// Sem embed da anchor: no-op transparente (o caminho lexical puro
/// nao chega aqui).
const ANCHOR_SIM: f64 = 0.45;

fn anchor_dedup(primary: &mut Vec<Scored>, expanded: &mut Vec<Scored>, h: &HybridData) {
    if primary.len() < 2 || primary[0].rel <= 1.5 * primary[1].rel {
        return;
    }
    let Some(a) = h.cemb.get(&primary[0].claim.id) else {
        return;
    };
    let anchor_id = primary[0].claim.id.clone();
    let near = |s: &Scored| {
        h.cemb
            .get(&s.claim.id)
            .is_some_and(|b| cosine(a, b) > ANCHOR_SIM)
    };
    primary.retain(|s| s.claim.id == anchor_id || !near(s));
    expanded.retain(|s| !near(s));
}

/// 10g: poda por data ancorada (g13: a pergunta ancora "22 de
/// outubro de 2026" e a memoria tem a resposta nesse dia, mas uma
/// familia inteira concorrente com OUTRAS datas — o "catalogo de
/// modelos" (c2342/c1623/c948/c15085) puxava o 8B para a historia
/// da disponibilidade e ele ainda fabricava detalhes). A lição do
/// 10f vale aqui: a dica [DATA] (10b) nao vence as narratives;
/// remover as narratives concorrentes e que vence. Deterministica,
/// sem embeds (o caminho lexical puro tambem se beneficia) e
/// conservadora: so poda quando a memoria tem DATE_MIN_OU_MES claims
/// na data ancorada (um dia com 1-2 claims nao e sinal — a resposta
/// pode ser um facto persistente de outra data). Sem data na
/// pergunta: no-op. Seguranca nas 16 amostras: so g13 dispara
/// (g16 tem todas as claims no mesmo dia -> nada sai).
const DATE_MIN_OU_MES: usize = 3;

fn date_prune(primary: &mut Vec<Scored>, expanded: &mut Vec<Scored>, qdate: (u32, u32, u32)) {
    let (day, month, year) = qdate;
    if day == 0 || year == 0 {
        return;
    }
    let matches = |s: &Scored| {
        claim_matches_date(s.claim.event_time, day, month, year)
    };
    if primary.iter().filter(|s| matches(s)).count() < DATE_MIN_OU_MES {
        return;
    }
    primary.retain(|s| matches(s));
    expanded.retain(|s| matches(s));
}

/// 2.2: orçamentos por kind + teto de verified + cap total.
fn budgeted(ranked: &[Scored]) -> Vec<Scored> {
    let mut out: Vec<Scored> = Vec::new();
    let mut per_kind: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    let mut verified = 0usize;
    for s in ranked {
        if out.len() >= CAP_PRIMARY {
            break;
        }
        let used = per_kind.get(&s.claim.kind).copied().unwrap_or(0);
        if used >= kind_budget(&s.claim.kind) {
            continue;
        }
        if s.claim.status == "verified" {
            if verified >= VERIFIED_BUDGET {
                continue;
            }
            verified += 1;
        }
        *per_kind.entry(s.claim.kind.clone()).or_insert(0) += 1;
        out.push(s.clone());
    }
    out
}

/// 2.5: expansão tipada. 7: SUPERSEDES corre em QUALQUER winner do
/// primary (a pergunta sobre o passado — "qual era antes?" — precisa
/// da versao antiga sempre que a nova esta no prompt, nao so quando
/// esta no top 3; o top 3 de antes deixava a historica fora porque o
/// winner so entrava no orcamento, em 11o lugar); as demais relacoes
/// continuam ancoradas nas MAX_ANCHORS primeiras (menos relevantes).
/// `relations` devolve as arestas de um id (ambos os sentidos).
fn expand(
    question_claims: &[Claim],
    primary: &[Scored],
    selected: &HashSet<String>,
    relations: &dyn Fn(&str) -> Vec<(String, String, String)>,
    // 9: o grafo (para a expansao multi-hop)
    graph: &crate::graph::Graph,
) -> Vec<Scored> {
    let by_id: std::collections::HashMap<&str, &Claim> = question_claims
        .iter()
        .map(|c| (c.id.as_str(), c))
        .collect();
    let mut out: Vec<Scored> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    'outer: for (pos, a) in primary.iter().enumerate() {
        let mut per_anchor = 0usize;
        for (other, kind, _reason) in relations(&a.claim.id) {
            if kind != "SUPERSEDES" && pos >= MAX_ANCHORS {
                continue;
            }
            if out.len() >= MAX_EXPANDED {
                break 'outer;
            }
            if per_anchor >= MAX_PER_ANCHOR {
                break;
            }
            if !seen.insert(other.clone()) {
                continue;
            }
            if selected.contains(&other) {
                continue;
            }
            let Some(c) = by_id.get(other.as_str()) else {
                continue;
            };
            // false e deprecated (3.6: deadline vencido) nao entram
            // na expansao — so o superseded entra, como historico
            if c.kind == "gate" || c.status == "false" || c.status == "deprecated" {
                continue;
            }
            // a aresta SUPERSEDES liga a nova a antiga; sem
            // direccao no grafo, o status desambigua: o lado
            // superseded e o antigo
            let label = match kind.as_str() {
                "SUPERSEDES" => {
                    if c.status == "superseded" {
                        let t = if c.event_time > 0 {
                            fmt_ts(c.event_time)
                        } else {
                            fmt_ts(c.updated.max(1))
                        };
                        format!("substituiu {other} ({t}) [historical]")
                    } else {
                        format!("substituida por {other}")
                    }
                }
                "RELATED_TO" => format!("relacionada com {other}"),
                "CONTRADICTS" => format!(
                    "conflito com {other} (CONFLITO: verifica as claims relacionadas)"
                ),
                "SUPPORTS" => format!("apoia {other}"),
                "REFINES" => format!("refina {other}"),
                "DUPLICATES" => format!("duplica {other}"),
                k => format!("{k} {other}"),
            };
            per_anchor += 1;
            out.push(Scored {
                claim: (*c).clone(),
                score: 0.0,
                rel: 0.0,
                label: Some(label),
            });
        }
    }
    // 9: expansao multi-hop (1-2 arestas) — o RAG usa _MAX_DEPTH = 2.
    // So se ha espaco no orcamento (MAX_EXPANDED) e se a expansao
    // multi-hop encontrar claims novas (fora do selected e do seen).
    if out.len() < MAX_EXPANDED {
        let seen: HashSet<String> = out.iter().map(|s| s.claim.id.clone()).collect();
        let anchors: Vec<Claim> = primary.iter().map(|s| s.claim.clone()).collect();
        for (claim, kind, reason) in crate::graph_edges::multi_hop_expand(graph, &anchors, &seen) {
            if out.len() >= MAX_EXPANDED {
                break;
            }
            if claim.kind == "gate" || claim.status == "false" || claim.status == "deprecated" {
                continue;
            }
            let label = match kind.as_str() {
                "SUPERSEDES" => format!("historica ({})", reason),
                "CONTRADICTS" => format!("conflito ({})", reason),
                "SUPPORTS" => format!("apoio ({})", reason),
                "REFINES" => format!("refinamento ({})", reason),
                "DUPLICATES" => format!("duplicado ({})", reason),
                "RELATED_TO" => format!("relacionada ({})", reason),
                _ => format!("{kind} ({reason})"),
            };
            out.push(Scored {
                claim,
                score: 0.0,
                rel: 0.0,
                label: Some(label),
            });
        }
    }
    out
}

/// Retrieval completo de um ask (2.1-2.5). Deterministico: a mesma
/// pergunta + o mesmo grafo dao a mesma seleccao.
/// 2.4: as claims VIVAS — so estas entram no prompt, no pool
/// hibrido e no debug select (gates, false, superseded e
/// deprecated ficam fora; 3.6: deprecated = deadline vencido).
pub fn alive(claims: &[Claim]) -> Vec<Claim> {
    claims
        .iter()
        .filter(|c| {
            c.kind != "gate"
                && c.status != "false"
                && c.status != "superseded"
                && c.status != "deprecated"
        })
        .cloned()
        .collect()
}

pub fn select(
    question: &str,
    claims: &[Claim],
    relations: &dyn Fn(&str) -> Vec<(String, String, String)>,
    ents: &[Entity],
    // 6.6: o dado hibrido (embeds da pergunta + das claims). None =
    // retrieval lexical puro (o caminho que o golden set protege).
    hybrid: Option<&HybridData>,
    // 9: o grafo (para a expansao multi-hop)
    graph: &crate::graph::Graph,
) -> Selection {
    // 4.5 (plano RAG): so os gates ATIVOS (verified) entram no
    // prompt — os proposed (doxa) e os mortos ficam de fora
    let gates: Vec<Claim> = claims
        .iter()
        .filter(|c| c.kind == "gate" && c.status == "verified")
        .cloned()
        .collect();
    let alive = alive(claims);
    let ranked_kw = score_question(question, &alive, ents);
    // 7: a data ancorada na pergunta (para o DATE_BONUS do rerank)
    let qdate = question_date(&tokenize(question));
    // 6.6: sem embeds (breaker aberto, primeira chamada a falhar) o
    // ranking lexical puro segue — o fallback e o comportamento de
    // antes do 6.6, identico byte a byte.
    let ranked = match hybrid {
        Some(h) => {
            let fused = hybrid_fuse(&ranked_kw, &alive, h, qdate);
            // 10: MMR — near-duplicates afundam no fim da janela; o
            // orcamento (2.2) deixa de gastar 5 linhas em 5 claims
            // quase identicas (o RAG tem o mesmo no reranker.py)
            mmr_diversify(&fused, h)
        }
        None => ranked_kw,
    };
    // 2.6: top_rel = o MAXIMO rel do ranking. No lexical puro e o
    // primeiro (o ranking ja vai por rel); no hibrido o RRF/rerank
    // reordena, e o gate tem de ver a melhor evidencia, nao a primeira
    let top_rel = ranked.iter().map(|s| s.rel).fold(0.0f64, f64::max);
    // 10: os sinais do gate de cobertura — lexical (fracao de tokens
    // de conteudo com raiz) + semantico (max_sim; 0.0 sem embeds, e o
    // gate cai so para o lexical nesse caso)
    let coverage = content_coverage(question, &alive, ents);
    let max_sim = hybrid.map(|h| {
        alive
            .iter()
            .filter_map(|c| h.cemb.get(&c.id).map(|v| cosine(&h.qemb, v)))
            .fold(0.0f64, f64::max)
    }).unwrap_or(0.0);
    let mut primary = budgeted(&ranked);
    // 2.3: piso de relevancia — corta acima, nunca esvazia
    primary.retain(|s| s.rel >= FLOOR);
    if primary.is_empty() {
        if let Some(t) = ranked.first() {
            primary.push(t.clone());
        }
    }
    let selected: HashSet<String> = primary
        .iter()
        .map(|s| s.claim.id.clone())
        .collect();
    let mut expanded = expand(claims, &primary, &selected, relations, graph);
    // 10f: dominancia forte -> as narratives da mesma familia (near-
    // duplicate da anchor) saem do contexto; a anchor fica
    if let Some(h) = hybrid {
        anchor_dedup(&mut primary, &mut expanded, h);
    }
    // 10g: data ancorada na pergunta -> as claims de outras datas
    // saem do contexto (g13); sem data ou sem sinal (menos de
    // DATE_MIN_OU_MES claims no dia): no-op
    date_prune(&mut primary, &mut expanded, qdate);
    // 2.4b: as false que a pergunta toca (sem orcamento: o maximo
    // que o daemon mostra e 3 linhas)
    let rejected_claims: Vec<Claim> = claims
        .iter()
        .filter(|c| c.kind != "gate" && c.status == "false")
        .cloned()
        .collect();
    let rejected = score_question(question, &rejected_claims, ents);
    Selection { gates, ranked, primary, expanded, rejected, top_rel, coverage, max_sim }
}

/// 2.8: a resposta tem de ter raiz nas claims injetadas (ou na
/// propria pergunta). Termos da resposta que nao aparecem em
/// nenhum lado = o modelo inventou. Zero LLM.
/// build 5.7: `extra` — material de contexto ALÉM das claims que
/// conta como base: os intercambios da sessao (a conversa e
/// contexto, como a propria pergunta; o follow-up responde ao que
/// se disse). Vazia = o comportamento exato de antes (o golden set
/// passa "" — byte a byte a invariavel).
pub fn grounded(answer: &str, question: &str, primary: &[Scored], extra: &str) -> bool {
    // 6.7: os tokens [[SEGREDO:cID]] sao referencias que o proprio
    // prompt injetou (o modelo so conhece os ids das claims
    // mostradas): uma resposta que e SO o token tem de passar aqui,
    // nao cair no "o modelo inventou". Removem-se antes do
    // tokenizing.
    let atoks = tokenize(&strip_secret_tokens(answer));
    if atoks.is_empty() {
        return true;
    }
    let mut hay = norm_pt(question);
    for s in primary {
        hay.push(' ');
        hay.push_str(&norm_pt(&s.claim.text));
        hay.push(' ');
        hay.push_str(&norm_pt(&s.claim.domain));
        hay.push(' ');
        hay.push_str(&norm_pt(&s.claim.attrs));
    }
    // build 5.7: o contexto extra (a sessao) tambem e base valida
    if !extra.is_empty() {
        hay.push(' ');
        hay.push_str(&norm_pt(extra));
    }
    let hit = atoks.iter().filter(|t| hay_term(t.as_str(), &hay)).count();
    hit as f64 / atoks.len() as f64 >= GROUND_MIN
}

/// 2.8: o termo tem raiz se aparece nas claims/pergunta OU (em
/// tokens longos) se o seu STEM aparece — a claim pode estar noutro
/// idioma ("User lives in Lisbon") e a resposta certa em pt-PT
/// traduz o facto ("Lisboa"); traduccao nao e invencao. O stem
/// (token sem os 2 ultimos chars) so se aplica a tokens >= 6:
/// "lisboa" -> "lisbo" bate em "lisbon"; os tokens curtos continuam
/// estritos (e la que as invencoes curtas se escondem). Os tokens do
/// tokenizer sao ASCII alfanumericos, o slice e seguro.
fn hay_term(t: &str, hay: &str) -> bool {
    if hay.contains(t) {
        return true;
    }
    t.len() >= 6 && hay.contains(&t[..t.len() - 2])
}

/// 6.7: retirar os tokens [[SEGREDO:cID]] (o grounding corre sobre a
/// resposta BRUTA, com o token, antes da resolucao local; o resto do
/// texto e natural — fica).
fn strip_secret_tokens(s: &str) -> String {
    use crate::secrets::{TOKEN_CLOSE, TOKEN_OPEN};
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find(TOKEN_OPEN) {
        out.push_str(&rest[..start]);
        let after = &rest[start + TOKEN_OPEN.len()..];
        match after.find(TOKEN_CLOSE) {
            Some(end) => rest = &after[end + TOKEN_CLOSE.len()..],
            None => {
                // token malformado: deixa como esta
                out.push_str(&rest[start..]);
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// 2.7: a mensagem de abstincao (comeca por "Nao sei" — a mesma
/// forma que o scoring dos evals mede). Nao ha pedido de desculpas
/// vazio: diz o que falta e mostra as memorias mais proximas.
/// build 5.1: a lista e um APONTADOR compacto para o user (id,
/// status, fonte, texto com tecto) — nao a claim_line do prompt
/// (essa tem metadados internos: dominio, tipo, quando e o JSON
/// dos attrs, que nao e conversa). O id deixa a auditoria aberta
/// (`nous claim cXXXX` mostra o todo).
pub fn abstention_message(question: &str, coverage: f64, ranked: &[Scored]) -> String {
    let n = ranked.len().min(5);
    let mut out = format!(
        "Nao sei (cobertura da memoria: BAIXA, {:.2}). \
Sobre a pergunta \"{question}\": o que preciso em seguida e um \
termo ou contexto que me faca encontra-lo na memoria.\n\
Memorias mais proximas ({n}):",
        coverage
    );
    if n == 0 {
        out.push_str(" (nenhuma)");
    }
    for s in ranked.iter().take(n) {
        out.push('\n');
        out.push_str(&apontador_claim(&s.claim));
    }
    out
}

/// a linha de apontador da lista de abstincao (cara do user,
/// magra; o JSON dos attrs e o dominio/tipo ficam na auditoria)
fn apontador_claim(c: &Claim) -> String {
    const TECTO: usize = 80;
    let total = c.text.chars().count();
    let texto: String = c.text.chars().take(TECTO).collect();
    let corte = if total > TECTO { texto + "..." } else { texto };
    format!(
        "[{}] [{}] [fonte: {}] {}",
        c.id, c.status, c.source, corte
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim(id: &str, text: &str, kind: &str, status: &str, et: i64) -> Claim {
        Claim {
            id: id.to_string(),
            text: text.to_string(),
            status: status.to_string(),
            score: 0.5,
            source: "user".to_string(),
            created: 1,
            updated: 1,
            domain: "pessoal".to_string(),
            kind: kind.to_string(),
            sensitivity: "personal".to_string(),
            attrs: "{}".to_string(),
            event_time: et,
        }
    }

    #[test]
    fn ranking_coloca_a_certas_antes() {
        let claims = vec![
            claim("c1", "O user trabalha na Acme", "fact", "verified", 0),
            claim("c2", "User tem um gato chamado Mimoso", "fact", "verified", 0),
            claim("c3", "Custo mensal da Netflix e 15,99 EUR", "cost", "verified", 1767225600),
        ];
        let r = score_question("Onde e que eu trabalho?", &claims, &[]);
        assert_eq!(r[0].claim.id, "c1");
        assert!(r[0].rel >= GATE_HIGH);
    }

    fn scored(c: Claim) -> Scored {
        Scored { claim: c, score: 1.0, rel: 1.0, label: None }
    }

    #[test]
    fn grounding_tolera_traducao_e_rejeita_invencao() {
        // claim em ingles, resposta certa em pt-PT: a traduccao do
        // facto nao e invencao (lisboa -> stem lisbo bate em lisbon)
        let p = vec![scored(claim("c59", "User lives in Lisbon", "fact", "verified", 0))];
        assert!(grounded("Vivo em Lisboa.", "Onde e que eu moro?", &p, ""));
        // as palavras da claim tambem continuam a passar
        assert!(grounded("User lives in Lisbon.", "Onde e que eu moro?", &p, ""));
        // a invencao curta continua rejeitada (tokens curtos estritos)
        assert!(!grounded("Vivo em Paris.", "Onde e que eu moro?", &p, ""));
    }

    #[test]
    fn sinominho_liga_pergunta_e_claim() {
        let claims = vec![claim("c59", "User lives in Lisbon", "fact", "verified", 0)];
        let r = score_question("Onde e que eu moro?", &claims, &[]);
        assert!(!r.is_empty());
        assert_eq!(r[0].claim.id, "c59");
    }

    #[test]
    fn trigger_de_kind_bate() {
        let claims = vec![claim("c61", "Nova password da Netflix", "secret", "verified", 0)];
        let r = score_question("Qual e a password da Netflix?", &claims, &[]);
        assert!(!r.is_empty());
        assert!(r[0].score >= WEIGHT_KIND);
    }

    #[test]
    fn select_exclui_false_e_superseded_do_primary() {
        let claims = vec![
            claim("c1", "Custo mensal de 13,99 EUR desde 2025", "cost", "superseded", 1736899200),
            claim("c2", "O anncio foi cancelado", "fact", "false", 0),
            claim("c3", "Custo mensal da Netflix e 15,99 EUR", "cost", "verified", 1767225600),
        ];
        let g = crate::graph::Graph::open(":memory:").unwrap();
        let sel = select("Qual e o custo da Netflix?", &claims, &|_| vec![], &[], None, &g);
        assert_eq!(sel.primary.len(), 1);
        assert_eq!(sel.primary[0].claim.id, "c3");
    }

    #[test]
    fn expansao_traz_o_superseded_como_historico() {
        let claims = vec![
            claim("c1", "Custo mensal da Netflix e 15,99 EUR", "cost", "verified", 1767225600),
            claim("c0", "Custo mensal da Netflix era 13,99 EUR", "cost", "superseded", 1736899200),
        ];
        let g = crate::graph::Graph::open(":memory:").unwrap();
        let sel = select(
            "Qual e o custo da Netflix?",
            &claims,
            &|id| {
                if id == "c1" {
                    vec![("c0".to_string(), "SUPERSEDES".to_string(), String::new())]
                } else {
                    vec![]
                }
            },
            &[],
            None,
            &g,
        );
        assert_eq!(sel.primary[0].claim.id, "c1");
        assert_eq!(sel.expanded.len(), 1);
        assert_eq!(sel.expanded[0].claim.id, "c0");
        let label = sel.expanded[0].label.clone().unwrap();
        assert!(label.contains("[historical]"), "label: {label}");
    }

    #[test]
    fn supersede_entra_do_winner_fora_do_top3() {
        // 7: c1..c3 empatam e ocupam os MAX_ANCHORS; c4 (winner de
        // c5) fica em 4o lugar — antes do fix a historica c5 ficava
        // fora, porque so o top 3 ancorava a expansao
        let claims = vec![
            claim("c1", "Netflix quota anual 15", "fact", "verified", 0),
            claim("c2", "Netflix quota anual promocao", "fact", "verified", 0),
            claim("c3", "Netflix quota anual desconto", "fact", "verified", 0),
            claim("c4", "quota anual Netflix 129", "fact", "verified", 0),
            claim("c5", "quota anual Netflix era 99", "fact", "superseded", 0),
        ];
        let g = crate::graph::Graph::open(":memory:").unwrap();
        let sel = select(
            "Qual e a quota anual da Netflix?",
            &claims,
            &|id| {
                if id == "c4" {
                    vec![("c5".to_string(), "SUPERSEDES".to_string(), String::new())]
                } else {
                    vec![]
                }
            },
            &[],
            None,
            &g,
        );
        let pos = sel
            .primary
            .iter()
            .position(|s| s.claim.id == "c4")
            .expect("c4 tem de estar no primary");
        assert!(pos >= MAX_ANCHORS, "c4 em {pos}: o teste exige posicao >= {MAX_ANCHORS}");
        assert!(
            sel.expanded.iter().any(|s| s.claim.id == "c5"),
            "winner fora do top 3 continua a trazer a versao antiga"
        );
    }

    #[test]
    fn claim_hay_embed_trunca_texto_e_mantem_metadados() {
        // 7: texto longo -> o embed ve os primeiros EMBED_TEXT_MAX do
        // texto, mas o dominio/attrs/data continuam inteiros (e neles
        // que moram os sinais que distinguem claims do mesmo dominio)
        let et = 1761305400i64;
        let mut c = claim("c1", "abc", "fact", "verified", et);
        let mut long = String::new();
        for i in 0..200 {
            long.push_str(&format!("palavra{i} "));
        }
        c.text = long.clone();
        let full = claim_hay(&c, &[]);
        let emb = claim_hay_embed(&c, &[]);
        assert!(full.chars().count() > emb.chars().count());
        let text_cut: String = long.chars().take(EMBED_TEXT_MAX).collect();
        let expected = format!("{text_cut} pessoal {{}} {}", fmt_ts(et));
        assert_eq!(emb, expected);
        // texto curto -> nada cortado, identico ao hay completo
        let s = claim("c2", "curto", "fact", "verified", 0);
        assert_eq!(claim_hay_embed(&s, &[]), claim_hay(&s, &[]));
    }

    #[test]
    fn piso_nunca_esvazia_a_lista() {
        let claims = vec![claim("c1", "X", "fact", "doxa", 0)];
        let g = crate::graph::Graph::open(":memory:").unwrap();
        // pergunta sem qualquer sobreposicao: ranked vazio
        let sel = select("banana", &claims, &|_| vec![], &[], None, &g);
        assert!(sel.primary.is_empty());
        assert!(sel.top_rel < GATE_LOW);
    }

    #[test]
    fn token_de_segredo_e_raiz_nao_invencao() {
        let claims =
            vec![claim("c61", "Nova password da Netflix", "secret", "verified", 1000)];
        let scored =
            score_question("Qual e a minha password actual da Netflix?", &claims, &[]);
        // a resposta que e SO o token: tem de passar (o id so existe
        // nas claims mostradas pelo proprio prompt)
        assert!(grounded(
            "[[SEGREDO:c61]]",
            "Qual e a minha password actual da Netflix?",
            &scored,
            ""
        ));
        // resposta curta com o token + termos da pergunta
        let ans = "A tua password actual da Netflix e [[SEGREDO:c61]].";
        assert!(grounded(
            ans,
            "Qual e a minha password actual da Netflix?",
            &scored,
            ""
        ));
        // uma invencao continua a falhar
        let bad = "O valor esta em outro lugar.";
        assert!(!grounded(bad, "Qual e a minha password actual da Netflix?", &scored, ""));
    }

    #[test]
    fn hibrido_6_6_promove_a_semantica_e_mantem_o_rel_lexical() {
        let mut c1 = claim("c1", "Acme", "fact", "verified", 1000);
        c1.domain = "acme".to_string();
        let mut c2 = claim("c2", "A empresa do user e a Acme", "fact", "verified", 1000);
        c2.score = 0.5;
        // lexical: c1 ganha (texto + dominio); semantica: c2 (cos 1.0
        // vs 0.0) — o hibrido tem de promover a c2
        let claims = vec![c1.clone(), c2.clone()];
        let h = HybridData {
            qemb: vec![1.0, 0.0],
            cemb: {
                let mut m = std::collections::HashMap::new();
                m.insert("c1".to_string(), vec![0.0, 1.0]);
                m.insert("c2".to_string(), vec![1.0, 0.0]);
                m
            },
            now: 2000,
        };
        let g = crate::graph::Graph::open(":memory:").unwrap();
        let sel0 = select("acme", &claims, &|_| vec![], &[], None, &g);
        assert_eq!(sel0.primary[0].claim.id, "c1");
        let sel1 = select("acme", &claims, &|_| vec![], &[], Some(&h), &g);
        assert_eq!(sel1.primary[0].claim.id, "c2");
        // o rel continua a ser o LEXICAL (o gate 2.6 nao muda)
        let rel1: f64 = sel1.ranked.iter().map(|s| s.rel).fold(0.0, f64::max);
        let rel0: f64 = sel0.ranked.iter().map(|s| s.rel).fold(0.0, f64::max);
        assert!((rel1 - rel0).abs() < 1e-9);
    }

    #[test]
    fn mmr_afunda_near_duplicate_e_mantem_o_resto() {
        // 10: c1 e c2 tem o mesmo vetor (cos 1.0 > 0.8); c3 e distinto.
        // c2 afunda para o fim da janela; c3 sobe para 2o lugar.
        let claims = vec![
            claim("c1", "A", "fact", "verified", 0),
            claim("c2", "A", "fact", "verified", 0),
            claim("c3", "B", "fact", "verified", 0),
        ];
        let h = HybridData {
            qemb: vec![1.0, 0.0],
            cemb: {
                let mut m = std::collections::HashMap::new();
                m.insert("c1".to_string(), vec![1.0, 0.0]);
                m.insert("c2".to_string(), vec![1.0, 0.0]);
                m.insert("c3".to_string(), vec![0.0, 1.0]);
                m
            },
            now: 1000,
        };
        let ranked = claims
            .iter()
            .map(|c| Scored {
                claim: c.clone(),
                score: 0.0,
                rel: 1.0,
                label: None,
            })
            .collect::<Vec<_>>();
        let out = mmr_diversify(&ranked, &h);
        assert_eq!(out[0].claim.id, "c1");
        assert_eq!(out[1].claim.id, "c3");
        assert_eq!(out[2].claim.id, "c2");
    }

    fn scored_rel(c: Claim, rel: f64) -> Scored {
        Scored { claim: c, score: 0.0, rel, label: None }
    }

    #[test]
    fn anchor_dedup_remove_a_familia_competitiva_sob_dominancia() {
        // 10f (g09): c1 domina (1.9 vs 1.0); c2 e near-duplicate da
        // anchor (cos 1.0) -> sai do primary e do expanded; c3 e
        // distinta (cos 0) -> fica de contexto
        let claims = vec![
            claim("c1", "A", "fact", "verified", 0),
            claim("c2", "A", "fact", "verified", 0),
            claim("c3", "B", "fact", "verified", 0),
        ];
        let h = HybridData {
            qemb: vec![1.0, 0.0],
            cemb: {
                let mut m = std::collections::HashMap::new();
                m.insert("c1".to_string(), vec![1.0, 0.0]);
                m.insert("c2".to_string(), vec![1.0, 0.0]);
                m.insert("c3".to_string(), vec![0.0, 1.0]);
                m
            },
            now: 1000,
        };
        let mut primary = vec![
            scored_rel(claims[0].clone(), 1.9),
            scored_rel(claims[1].clone(), 1.0),
            scored_rel(claims[2].clone(), 1.0),
        ];
        let mut expanded = vec![
            scored_rel(claims[1].clone(), 1.0),
            scored_rel(claims[2].clone(), 1.0),
        ];
        anchor_dedup(&mut primary, &mut expanded, &h);
        assert_eq!(
            primary.iter().map(|s| s.claim.id.as_str()).collect::<Vec<_>>(),
            vec!["c1", "c3"]
        );
        assert_eq!(expanded.len(), 1);
        assert_eq!(expanded[0].claim.id, "c3");
    }

    #[test]
    fn anchor_dedup_piso_045_remove_o_topico_irmao_e_mantem_o_distante() {
        // 10f (g04, varredura das 16): a banda medida das primas do
        // MESMO topico no grafo real e 0.47-0.65 da anchor — a de
        // cos 0.5 (dentro da banda) sai do primary e do expanded; a
        // de outro topico (cos 0.4) fica de contexto
        let claims = vec![
            claim("c1", "A", "fact", "verified", 0),
            claim("c2", "A", "fact", "verified", 0),
            claim("c3", "B", "fact", "verified", 0),
        ];
        let h = HybridData {
            qemb: vec![1.0, 0.0],
            cemb: {
                let mut m = std::collections::HashMap::new();
                m.insert("c1".to_string(), vec![1.0, 0.0]);
                // cos(c1, c2) = 0.5 (norma 1)
                m.insert("c2".to_string(), vec![0.5, 0.8660254037844387]);
                // cos(c1, c3) = 0.4 (norma 1)
                m.insert("c3".to_string(), vec![0.4, 0.916515138991168]);
                m
            },
            now: 1000,
        };
        let mut primary = vec![
            scored_rel(claims[0].clone(), 1.9),
            scored_rel(claims[1].clone(), 1.0),
            scored_rel(claims[2].clone(), 1.0),
        ];
        let mut expanded = vec![scored_rel(claims[1].clone(), 1.0)];
        anchor_dedup(&mut primary, &mut expanded, &h);
        assert_eq!(
            primary.iter().map(|s| s.claim.id.as_str()).collect::<Vec<_>>(),
            vec!["c1", "c3"]
        );
        assert_eq!(expanded.len(), 0);
    }

    #[test]
    fn anchor_dedup_inativo_sem_dominancia() {
        // sem dominancia (1.2 vs 1.0 < 1.5x): nada sai — o contexto
        // fica identico ao de antes
        let claims = vec![
            claim("c1", "A", "fact", "verified", 0),
            claim("c2", "A", "fact", "verified", 0),
        ];
        let h = HybridData {
            qemb: vec![1.0, 0.0],
            cemb: {
                let mut m = std::collections::HashMap::new();
                m.insert("c1".to_string(), vec![1.0, 0.0]);
                m.insert("c2".to_string(), vec![1.0, 0.0]);
                m
            },
            now: 1000,
        };
        let mut primary = vec![
            scored_rel(claims[0].clone(), 1.2),
            scored_rel(claims[1].clone(), 1.0),
        ];
        let mut expanded = vec![scored_rel(claims[1].clone(), 1.0)];
        anchor_dedup(&mut primary, &mut expanded, &h);
        assert_eq!(primary.len(), 2);
        assert_eq!(expanded.len(), 1);
    }

    #[test]
    fn anchor_dedup_inativo_sem_embed_da_anchor() {
        // a anchor sem vetor: no-op transparente (fallback lexical)
        let claims = vec![
            claim("c1", "A", "fact", "verified", 0),
            claim("c2", "A", "fact", "verified", 0),
        ];
        let h = HybridData {
            qemb: vec![1.0],
            cemb: {
                let mut m = std::collections::HashMap::new();
                m.insert("c2".to_string(), vec![1.0]);
                m
            },
            now: 1000,
        };
        let mut primary = vec![
            scored_rel(claims[0].clone(), 1.9),
            scored_rel(claims[1].clone(), 1.0),
        ];
        let mut expanded = vec![scored_rel(claims[1].clone(), 1.0)];
        anchor_dedup(&mut primary, &mut expanded, &h);
        assert_eq!(primary.len(), 2);
        assert_eq!(expanded.len(), 1);
    }

    // datas fixas (UTC, Hinnant via raw::ts_civil):
    // 2026-10-22 12:00 e 2026-11-02 12:00; a terceira e qualquer
    // outra data (2025-09-11 12:00)
    const D_22OUT: i64 = 1792669200;
    const D_2NOV: i64 = 1793620800;
    const D_OUTRO: i64 = 1757592000;

    #[test]
    fn date_prune_remove_as_outras_datas_sob_ancora_forte() {
        // 10g (g13): a pergunta ancora 2026-10-22; ha 3 claims nesse
        // dia (sinal) + a familia concorrente em outras datas ->
        // as outras datas saem do primary e do expanded
        let mut primary = vec![
            scored_rel(claim("c16286", "A", "fact", "verified", D_22OUT), 1.5),
            scored_rel(claim("c2810", "B", "fact", "verified", D_22OUT), 1.3),
            scored_rel(claim("c521", "C", "fact", "verified", D_22OUT), 1.2),
            scored_rel(claim("c2342", "D", "fact", "verified", D_2NOV), 1.1),
            scored_rel(claim("c15085", "E", "fact", "verified", D_OUTRO), 1.0),
        ];
        let mut expanded =
            vec![scored_rel(claim("c5800", "F", "fact", "verified", D_OUTRO), 1.0)];
        date_prune(&mut primary, &mut expanded, (22, 10, 2026));
        assert_eq!(
            primary.iter().map(|s| s.claim.id.as_str()).collect::<Vec<_>>(),
            vec!["c16286", "c2810", "c521"]
        );
        assert!(expanded.is_empty());
    }

    #[test]
    fn date_prune_inativo_sem_data_na_pergunta() {
        // sem ancora (0,0,0): no-op, o contexto fica identico
        let mut primary = vec![
            scored_rel(claim("c1", "A", "fact", "verified", D_22OUT), 1.5),
            scored_rel(claim("c2", "B", "fact", "verified", D_2NOV), 1.2),
        ];
        let mut expanded = vec![];
        date_prune(&mut primary, &mut expanded, (0, 0, 0));
        assert_eq!(primary.len(), 2);
    }

    #[test]
    fn date_prune_inativo_sem_sinal_no_dia() {
        // so 2 claims na data ancorada (< DATE_MIN_OU_MES): nao e
        // sinal — a resposta pode ser um facto persistente de outra
        // data; no-op
        let mut primary = vec![
            scored_rel(claim("c1", "A", "fact", "verified", D_22OUT), 1.5),
            scored_rel(claim("c2", "B", "fact", "verified", D_22OUT), 1.3),
            scored_rel(claim("c3", "C", "fact", "verified", D_2NOV), 1.2),
            scored_rel(claim("c4", "D", "fact", "verified", D_OUTRO), 1.1),
        ];
        let mut expanded = vec![];
        date_prune(&mut primary, &mut expanded, (22, 10, 2026));
        assert_eq!(primary.len(), 4);
    }

    #[test]
    fn mmr_sem_embed_nao_muda_a_ordem() {
        // 10: claim sem embed no cemb nunca e near-duplicate — o
        // ranking entra e sai identico (e o caso das claims sem
        // vetor: o fallback tem de ser transparente)
        let claims = vec![
            claim("c1", "A", "fact", "verified", 0),
            claim("c2", "B", "fact", "verified", 0),
        ];
        let h = HybridData {
            qemb: vec![1.0],
            cemb: {
                let mut m = std::collections::HashMap::new();
                m.insert("c1".to_string(), vec![1.0]);
                m // c2 sem embed
            },
            now: 1000,
        };
        let ranked = claims
            .iter()
            .map(|c| Scored {
                claim: c.clone(),
                score: 0.0,
                rel: 1.0,
                label: None,
            })
            .collect::<Vec<_>>();
        let out = mmr_diversify(&ranked, &h);
        assert_eq!(out[0].claim.id, "c1");
        assert_eq!(out[1].claim.id, "c2");
    }

    #[test]
    fn dominio_bate_no_maximo_uma_vez() {
        let mut c = claim("c44", "Estamos no projeto RAG", "account", "doxa", 0);
        c.domain = "projeto demo-rag".to_string();
        let r = score_question(
            "Em que tecnologias esta feito o meu projeto RAG?",
            &[c],
            &[],
        );
        // texto: projeto + rag = 4.0; dominio: 1.5 UMA vez (nao por token)
        assert!(!r.is_empty());
        assert!((r[0].score - (2.0 * 2.0 + 1.5)).abs() < 1e-9);
    }

    #[test]
    fn orcamento_por_kind() {
        let mut claims = Vec::new();
        for i in 0..10 {
            claims.push(claim(
                &format!("c{i}"),
                "netflix netflix netflix",
                "preference",
                "doxa",
                0,
            ));
        }
        let r = score_question("netflix", &claims, &[]);
        let b = budgeted(&r);
        assert_eq!(b.len(), 3);
    }

    #[test]
    fn alias_da_tabela_liga_pergunta_e_claim_6_3() {
        use crate::entities::{self, Entity};
        let mut c = claim("c1", "O projeto interno chama-se Canario", "fact", "verified", 0);
        c.domain = "canario azul".to_string();
        // sem tabela: a pergunta "canario" ja bate no texto, mas o
        // dominio "canario azul" nao entra como canonica de "canario"
        let r0 = score_question("O que e o canario?", &[c.clone()], &[]);
        assert!(!r0.is_empty());
        // com tabela: o alias "canario" resolve para o dominio
        // canonico e o dominio tambem bate
        let ents = vec![Entity {
            canonical: "canario azul".into(),
            aliases: vec!["canario".into()],
            ts: 1,
        }];
        let r1 = score_question("O que e o canario?", &[c], &ents);
        assert!(!r1.is_empty());
        // o dominio resolvido aparece no texto pesquisavel
        assert!(entities::resolve(&ents, "Canário Azul") == "canario azul");
        assert!(r1[0].score >= r0[0].score);
    }

    #[test]
    fn grounding_aceita_resposta_enraizada() {
        let c = claim("c1", "Custo mensal da Netflix e 15,99 EUR", "cost", "verified", 0);
        let scored = Scored { claim: c, score: 5.0, rel: 1.0, label: None };
        assert!(grounded(
            "O custo mensal e 15,99 EUR.",
            "Qual e o custo mensal da Netflix?",
            &[scored],
            ""
        ));
    }

    #[test]
    fn grounding_rejeita_resposta_inventada() {
        let c = claim("c1", "Custo mensal da Netflix e 15,99 EUR", "cost", "verified", 0);
        let scored = Scored { claim: c, score: 5.0, rel: 1.0, label: None };
        assert!(!grounded(
            "O meu avo morava num castelo na Transilvania.",
            "Qual e o custo mensal da Netflix?",
            &[scored],
            ""
        ));
    }

    #[test]
    fn abstincao_comeca_por_nao_sei() {
        let m = abstention_message("Qual e a minha password do banco?", 0.1, &[]);
        assert!(m.starts_with("Nao sei"));
        assert!(m.contains("password do banco"));
        assert!(m.contains("(nenhuma)"));
    }

    #[test]
    fn ts_civil_roundtrip_como_parse_date() {
        use crate::raw::parse_date;
        let ts = parse_date("2026-10-23 21:10").unwrap();
        assert_eq!(crate::raw::ts_civil(ts), (2026, 10, 23));
    }

    #[test]
    fn question_date_extrai_data_ancorada() {
        assert_eq!(
            question_date(&tokenize(
                "Na sessao de 23 de outubro de 2026, qual era o baseline?"
            )),
            (23, 10, 2026)
        );
        assert_eq!(
            question_date(&tokenize(
                "Antes da mudanca de 22 de outubro de 2026, qual era o problema?"
            )),
            (22, 10, 2026)
        );
        // mes omisso: "23 de 2026" -> dia + ano, mes 0
        assert_eq!(question_date(&tokenize("Na sessao de 23 de 2026?")), (23, 0, 2026));
        // so o ano = sem ancora (centenas de claims)
        assert_eq!(question_date(&tokenize("O que aconteceu em 2026?")), (0, 0, 0));
        // sem data
        assert_eq!(question_date(&tokenize("Onde eu trabalho?")), (0, 0, 0));
    }

    #[test]
    fn data_ancorada_sobe_a_claim_certa() {
        use crate::raw::parse_date;
        // duas claims IGUAIS (mesmo texto, dominio, vetor): a unica
        // diferenca e o event_time — c1 bate na data da pergunta
        let c1 = claim(
            "c1",
            "baseline pytest 872 demo-rag",
            "fact",
            "verified",
            parse_date("2026-10-23 21:10").unwrap(),
        );
        let c2 = claim(
            "c2",
            "baseline pytest 872 demo-rag",
            "fact",
            "verified",
            parse_date("2026-08-15 12:00").unwrap(),
        );
        let claims = vec![c1, c2];
        let h = HybridData {
            qemb: vec![1.0, 0.0],
            cemb: {
                let mut m = std::collections::HashMap::new();
                m.insert("c1".to_string(), vec![1.0, 0.0]);
                m.insert("c2".to_string(), vec![1.0, 0.0]);
                m
            },
            now: parse_date("2026-11-26 00:00").unwrap(),
        };
        let q = "Na sessao de 23 de outubro de 2026, qual era o baseline de pytest?";
        let kw = score_question(q, &claims, &[]);
        let qdate = question_date(&tokenize(q));
        assert_eq!(qdate, (23, 10, 2026));
        let det = hybrid_detail(&kw, &claims, &h, qdate);
        let pos1 = det.iter().position(|d| d.id == "c1").unwrap();
        let pos2 = det.iter().position(|d| d.id == "c2").unwrap();
        assert!(pos1 < pos2, "c1 em {pos1}, c2 em {pos2}");
        let d1 = det.iter().find(|d| d.id == "c1").unwrap();
        let d2 = det.iter().find(|d| d.id == "c2").unwrap();
        assert_eq!(d1.dbonus, DATE_BONUS);
        assert_eq!(d2.dbonus, 0.0);
    }
}



