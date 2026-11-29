/// 6.1 (plano RAG): resumos de dominio + respostas panoramicas por
/// map-reduce.
///
/// O padrao vem das comunidades do RAG (community_service +
/// community_summarizer + global_search_service), adaptado: a
/// "comunidade" do bebe e o DOMINIO das claims (6.3: canonico).
///
/// Resumos de dominio (worker no sono):
/// - data/domain_summaries.json: dominio -> resumo
/// - cap 500 chars; TTL 7 dias; refresh a cada >=5 claims novas ou
///   quando a geracao do dominio muda (qualquer alteracao de claim)
/// - minimo 2 claims (resumir 1 claim e copiar a claim)
/// - fail-soft: falha do LLM guarda o resumo antigo
///
/// Resposta panoramica (ask com intencao panorama, 6.5):
/// - MAP: top 4 dominios por relevancia contra a pergunta; cada um
///   numa chamada propria (stage "panorama"), no maximo 150 palavras,
///   sentinela literal "sem relacao"
/// - REDUCE: 1 chamada, no maximo 400 palavras, prefixo de grounding
///   "Com base na minha memoria:"
/// - total bounded: <=5 chamadas do kernel
///
/// [A: community_service, community_summarizer, global_search_service]
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

use crate::entities::{resolve, Entity};
use crate::graph::{claim_line, Claim};
use crate::llm::Llm;
use crate::retrieval::score_question;
use crate::secrets::SecretStore;

/// 6.1: teto do resumo (chars) — a referencia truncava a 500.
pub const SUMMARY_MAX_CHARS: usize = 500;
/// 6.1: TTL do resumo em cache (7 dias, como a referencia).
pub const SUMMARY_TTL_SECS: i64 = 604_800;
/// 6.1: refresh a cada N claims novas no dominio.
pub const SUMMARY_REFRESH_DELTA: u32 = 5;
/// 6.1: minimo de claims para o dominio merecer resumo.
pub const SUMMARY_MIN_CLAIMS: usize = 2;
/// 6.1: maximo de dominios por resposta panoramica (a referencia usa 4).
pub const PANORAMA_MAX_DOMAINS: usize = 4;
/// 6.1: sentinela literal do map — o reduce nao a ve.
pub const PANORAMA_SENTINEL: &str = "sem relacao";
/// 6.1: linhas de claims por map (o contexto do 8B e 4096 tokens;
/// o map tem de caber com folga para pensar + responder).
pub const PANORAMA_CLAIM_LINES: usize = 12;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct DomainSummary {
    /// 6.3: o dominio canonico
    pub domain: String,
    pub summary: String,
    /// quantas claims tinha o dominio quando o resumo foi gerado
    pub claims_count: u32,
    /// fingerprint das claims do dominio (reaproveita a do 6.4)
    pub gen: String,
    pub ts: i64,
}

/// O ficheiro dos resumos (o sono e o unico escritor, como o core).
pub struct SummaryStore {
    path: std::path::PathBuf,
}

impl SummaryStore {
    pub fn open(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join("domain_summaries.json"),
        }
    }

    pub fn load(&self) -> Result<Vec<DomainSummary>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let text = std::fs::read_to_string(&self.path)?;
        Ok(serde_json::from_str(&text).unwrap_or_default())
    }

    pub fn save(&self, list: &[DomainSummary]) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&self.path, serde_json::to_string_pretty(list)?)?;
        Ok(())
    }
}

/// 6.1: as claims vivas (as mesmas regras do retrieval: sem gates,
/// sem false/superseded/deprecated).
pub fn alive_claims(claims: &[Claim]) -> Vec<Claim> {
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

/// 6.1: agrupar as claims vivas pelo dominio canonico (6.3).
pub fn by_domain(claims: &[Claim], ents: &[Entity]) -> BTreeMap<String, Vec<Claim>> {
    let mut map: BTreeMap<String, Vec<Claim>> = BTreeMap::new();
    for c in alive_claims(claims) {
        let d = resolve(ents, &c.domain);
        map.entry(d).or_default().push(c);
    }
    map
}

/// 6.1: o resumo precisa de atualizacao?
/// - sem resumo -> sim (com >=2 claims)
/// - TTL vencido (7 dias) -> sim
/// - geracao diferente (qualquer alteracao de claim no dominio) -> sim
/// - >=5 claims novas desde o ultimo resumo -> sim
pub fn needs_refresh(
    cur: Option<&DomainSummary>,
    count: usize,
    gen: &str,
    now: i64,
) -> bool {
    if count < SUMMARY_MIN_CLAIMS {
        return false;
    }
    match cur {
        None => true,
        Some(s) => {
            now.saturating_sub(s.ts) > SUMMARY_TTL_SECS
                || s.gen != gen
                || (count as u32).saturating_sub(s.claims_count) >= SUMMARY_REFRESH_DELTA
        }
    }
}

/// 6.1: gerar (ou regenerar) o resumo de UM dominio (1 chamada do
/// kernel, contract no-thinking — e uma chamada pequena).
fn summarize_one(
    llm: &Llm,
    domain: &str,
    lines: &[String],
    rid: &str,
) -> Result<String> {
    let system = "Tu es o bebe do user. Escreve em portugues (pt-PT), \
uma unica frase ou duas, sem listas, sem introducao.";
    let user = format!(
        "Resumir em maximo {} caracteres, a partir APENAS destas \
claims, o que se sabe sobre o dominio '{}':\n{}",
        SUMMARY_MAX_CHARS,
        domain,
        lines.join("\n")
    );
    let out = llm.chat("summary", rid, system, &user, true)?;
    let text: String = out.text.chars().take(SUMMARY_MAX_CHARS).collect();
    if text.trim().is_empty() {
        anyhow::bail!("resumo vazio");
    }
    Ok(text)
}

/// 6.1: worker do sono — percorre os dominios e atualiza os resumos
/// que precisam. Fail-soft por dominio: uma falha guarda o antigo e
/// segue. Devolve o numero de resumos atualizados.
pub fn refresh_summaries(
    llm: &Llm,
    store: &SummaryStore,
    claims: &[Claim],
    ents: &[Entity],
    rid: &str,
    pace: &mut crate::guardrails::Pace,
    log: &dyn Fn(&str),
) -> Result<usize> {
    let mut list = store.load()?;
    let mut updated = 0usize;
    for (domain, dclaims) in by_domain(claims, ents) {
        // os resumos nao passam pela via semantica: namespace fixo
        // (o modelo de embed nao invalida um resumo); o template e o
        // marcador do proprio prompt de resumo (mudar o prompt do
        // resumo invalida os resumos antigos)
        let gen = crate::anscache::fingerprint(&dclaims, "sumarios", "panorama-v1", "");
        let cur = list.iter().find(|s| s.domain == domain);
        if !needs_refresh(cur, dclaims.len(), &gen, crate::raw::now_ts()) {
            continue;
        }
        let lines: Vec<String> = dclaims.iter().map(|c| claim_line(c)).collect();
        // 5.4: o ritmo minimo entre chamadas vale tambem aqui
        pace.wait();
        match summarize_one(llm, &domain, &lines, rid) {
            Ok(summary) => {
                list.retain(|s| s.domain != domain);
                list.push(DomainSummary {
                    domain: domain.clone(),
                    summary,
                    claims_count: dclaims.len() as u32,
                    gen,
                    ts: crate::raw::now_ts(),
                });
                updated += 1;
            }
            Err(e) => log(&format!(
                "{rid}: resumo do dominio '{domain}' falhou (guarda \
o antigo): {e}"
            )),
        }
    }
    if updated > 0 {
        store.save(&list)?;
    }
    Ok(updated)
}

/// 6.1: resposta panoramica (intencao panorama, 6.5).
///
/// MAP (<=4 dominios): a pergunta contra as claims de cada dominio;
/// o que nao tem relacao responde a sentinela "sem relacao" e e
/// descartado. REDUCE (1 chamada): as notas relacionadas viram a
/// resposta, com o prefixo de grounding. Devolve (resposta,
/// claim_ids, prompt_chars, status).
pub fn panorama(
    llm: &Llm,
    secrets: &SecretStore,
    user_text: &str,
    claims: &[Claim],
    ents: &[Entity],
    rid: &str,
    log: &dyn Fn(&str),
) -> (String, Vec<String>, u64, String) {
    let groups = by_domain(claims, ents);
    // ranking dos dominios: a relacao maxima das claims do dominio
    // contra a pergunta (o mesmo scoring do retrieval)
    let mut scored: Vec<(f64, String, Vec<Claim>)> = Vec::new();
    for (domain, dclaims) in groups {
        let rel = score_question(user_text, &dclaims, ents)
            .iter()
            .map(|s| s.rel)
            .fold(0.0f64, f64::max);
        if rel > 0.0 {
            scored.push((rel, domain, dclaims));
        }
    }
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    scored.truncate(PANORAMA_MAX_DOMAINS);
    if scored.is_empty() {
        return (
            "Nao sei (nao tenho memoria sobre essa area).".to_string(),
            vec![],
            0,
            "panorama_empty".to_string(),
        );
    }
    let map_system = "Tu es o bebe do user. Responde em portugues \
(pt-PT), de forma concisa (maximo 150 palavras), a partir APENAS \
das claims fornecidas. Se a memoria deste dominio NAO tiver \
relacao com a pergunta, responde exactamente: sem relacao";
    let mut notes: Vec<(String, String)> = Vec::new();
    let mut claim_ids: Vec<String> = Vec::new();
    let mut prompt_chars: u64 = 0;
    for (_rel, domain, dclaims) in &scored {
        let lines: Vec<String> = dclaims
            .iter()
            .take(PANORAMA_CLAIM_LINES)
            .map(|c| claim_line(c))
            .collect();
        let user = format!(
            "Pergunta: {user_text}\nDominio: {domain}\nClaims:\n{}",
            lines.join("\n")
        );
        // invariavel dos segredos: o map tem o mesmo redact do ask
        // principal (o valor do segredo nunca entra no contexto)
        let user_r = match secrets.redact(&user) {
            Ok(r) => r,
            Err(e) => {
                log(&format!(
                    "{rid}: panorama: redact falhou no dominio '{domain}' (omito): {e}"
                ));
                continue;
            }
        };
        prompt_chars += map_system.len() as u64 + user_r.len() as u64;
        match llm.chat("panorama", rid, map_system, &user_r, true) {
            Ok(out) => {
                let t = out.text.trim();
                if t.to_lowercase().contains(PANORAMA_SENTINEL) {
                    continue; // a sentinela descarta o dominio
                }
                if !t.is_empty() {
                    for c in dclaims {
                        claim_ids.push(c.id.clone());
                    }
                    notes.push((domain.clone(), t.to_string()));
                }
            }
            Err(e) => log(&format!(
                "{rid}: panorama: map do dominio '{domain}' falhou \
(omito): {e}"
            )),
        }
    }
    if notes.is_empty() {
        return (
            "Nao sei (as areas da memoria mais proximas nao tem \
relacao com a pergunta).".to_string(),
            claim_ids,
            prompt_chars,
            "panorama_empty".to_string(),
        );
    }
    // REDUCE: as notas viram a resposta (1 chamada, <=400 palavras)
    let reduce_system = "Tu es o bebe do user. Responde em \
portugues (pt-PT), de forma concisa (maximo 400 palavras), a \
partir APENAS das notas fornecidas. Comeca a resposta por: Com \
base na minha memoria:";
    let reduce_user = format!(
        "Pergunta: {user_text}\nNotas:\n{}",
        notes
            .iter()
            .map(|(d, n)| format!("[{d}] {n}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    prompt_chars += reduce_system.len() as u64 + reduce_user.len() as u64;
    match llm.chat("panorama", rid, reduce_system, &reduce_user, true) {
        Ok(out) => {
            let mut text = out.text.trim().to_string();
            // prefixo de grounding garantido (o 8B nem sempre obedece)
            let low = text.to_lowercase();
            if !low.starts_with("com base na minha memoria") {
                text = format!("Com base na minha memoria: {text}");
            }
            (text, claim_ids, prompt_chars, "panorama".to_string())
        }
        Err(e) => {
            // o reduce morreu: devolve as notas cruas (melhor do que
            // nada; as chamadas de mapa ja gastaram o kernel)
            let text = format!(
                "Com base na minha memoria: {}",
                notes
                    .iter()
                    .map(|(d, n)| format!("[{d}] {n}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            log(&format!("{rid}: panorama: reduce falhou (notas crua): {e}"));
            (text, claim_ids, prompt_chars, "panorama".to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim(id: &str, text: &str, domain: &str, status: &str, updated: i64) -> Claim {
        Claim {
            id: id.to_string(),
            text: text.to_string(),
            status: status.to_string(),
            score: 0.5,
            source: "user".to_string(),
            created: 1,
            updated,
            domain: domain.to_string(),
            kind: "fact".to_string(),
            sensitivity: "personal".to_string(),
            attrs: "{}".to_string(),
            event_time: 0,
        }
    }

    #[test]
    fn by_domain_usa_o_canonico_6_3() {
        let ents = vec![Entity {
            canonical: "canario azul".into(),
            aliases: vec!["canario".into()],
            ts: 1,
        }];
        let claims = vec![
            claim("c1", "O projeto chama-se Canario", "canario", "verified", 1),
            claim("c2", "O Canario tem 42 commits", "canario azul", "verified", 2),
            claim("c3", "Fato antigo", "canario azul", "false", 3),
            claim("c4", "Gate de trabalho", "trabalho", "verified", 4),
        ];
        let map = by_domain(&claims, &ents);
        // c3 (false) e c4 (dominio trabalho, kind fact — entra)
        assert_eq!(map.get("canario azul").map(|v| v.len()), Some(2));
        assert_eq!(map.get("trabalho").map(|v| v.len()), Some(1));
        assert!(!map.contains_key("canario")); // alias fundiu no canonico
    }

    #[test]
    fn needs_refresh_segue_as_regras() {
        let now = 1_000_000;
        let cur = DomainSummary {
            domain: "x".into(),
            summary: "s".into(),
            claims_count: 10,
            gen: "gen1".into(),
            ts: now - 1000,
        };
        // 1 claim: nunca merece resumo
        assert!(!needs_refresh(Some(&cur), 1, "gen1", now));
        // sem resumo: sim
        assert!(needs_refresh(None, 2, "gen1", now));
        // tudo igual: nao
        assert!(!needs_refresh(Some(&cur), 10, "gen1", now));
        // TTL vencido: sim
        assert!(needs_refresh(Some(&cur), 10, "gen1", now + SUMMARY_TTL_SECS + 1));
        // geracao mudou: sim
        assert!(needs_refresh(Some(&cur), 10, "gen2", now));
        // >=5 novas: sim; 4 novas: nao
        assert!(needs_refresh(Some(&cur), 15, "gen1", now));
        assert!(!needs_refresh(Some(&cur), 14, "gen1", now));
    }

    #[test]
    fn store_roundtrip() {
        let d = std::env::temp_dir().join(format!("summaries-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).ok();
        let s = SummaryStore::open(&d);
        assert!(s.load().unwrap().is_empty());
        s.save(&[DomainSummary {
            domain: "netflix".into(),
            summary: "r".into(),
            claims_count: 2,
            gen: "g".into(),
            ts: 1,
        }])
        .unwrap();
        let back = s.load().unwrap();
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].domain, "netflix");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn panorama_sem_memoria_e_abstincao() {
        // sem LLM: o grupo vazio -> abstincao antes de qualquer chamada
        let claims = vec![claim(
            "c1",
            "O user mora em Lisboa",
            "pessoal",
            "verified",
            1,
        )];
        let guard = crate::config::GuardrailsConfig::default();
        let llm = Llm::new("http://127.0.0.1:1/v1", "modelo", "k", 4096, 512, &guard)
            .unwrap();
        let d = std::env::temp_dir().join(format!("panorama-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).ok();
        let secrets = SecretStore::open(&d).unwrap();
        let (ans, ids, _pc, status) =
            panorama(&llm, &secrets, "futebol", &claims, &[], "t", &|_| {});
        assert!(ans.starts_with("Nao sei"));
        assert!(ids.is_empty());
        assert_eq!(status, "panorama_empty");
    }
}
