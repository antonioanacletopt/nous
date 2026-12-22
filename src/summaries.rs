/// 6.1 (RAG plan): domain summaries + panoramic answers via
/// map-reduce.
///
/// The pattern comes from the RAG communities (community_service +
/// community_summarizer + global_search_service), adapted: the
/// baby's "community" is the DOMAIN of the claims (6.3: canonical).
///
/// Domain summaries (sleep worker):
/// - data/domain_summaries.json: domain -> summary
/// - cap 500 chars; 7-day TTL; refresh at every >=5 new claims or
///   when the domain's generation changes (any claim change)
/// - minimum 2 claims (summarizing 1 claim is just copying it)
/// - fail-soft: LLM failure keeps the old summary
///
/// Panoramic answer (ask with panorama intent, 6.5):
/// - MAP: top 4 domains by relevance against the question; each one
///   in its own call (stage "panorama"), max 150 words,
///   literal sentinel "no relation"
/// - REDUCE: 1 call, max 400 words, grounding prefix
///   "Com base na minha memoria:"
/// - total bounded: <=5 kernel calls
///
/// [A: community_service, community_summarizer, global_search_service]
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

use crate::entities::{resolve, Entity};
use crate::graph::{claim_line, Claim};
use crate::daemon::Upstream;
use crate::retrieval::score_question;
use crate::secrets::SecretStore;

/// 6.1: summary cap (chars) — the reference truncated at 500.
pub const SUMMARY_MAX_CHARS: usize = 500;
/// 6.1: TTL of the cached summary (7 days, like the reference).
pub const SUMMARY_TTL_SECS: i64 = 604_800;
/// 6.1: refresh every N new claims in the domain.
pub const SUMMARY_REFRESH_DELTA: u32 = 5;
/// 6.1: minimum number of claims for a domain to deserve a summary.
pub const SUMMARY_MIN_CLAIMS: usize = 2;
/// 6.1: max domains per panoramic answer (the reference uses 4).
pub const PANORAMA_MAX_DOMAINS: usize = 4;
/// 6.1: literal sentinel of the map — the reduce never sees it.
pub const PANORAMA_SENTINEL: &str = "no relation";
/// 6.1: claim lines per map (the 8B context is 4096 tokens;
/// the map must fit with room to spare to think + answer).
pub const PANORAMA_CLAIM_LINES: usize = 12;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct DomainSummary {
    /// 6.3: the canonical domain
    pub domain: String,
    pub summary: String,
    /// how many claims the domain had when the summary was generated
    pub claims_count: u32,
    /// fingerprint of the domain's claims (reuses the one from 6.4)
    pub gen: String,
    pub ts: i64,
}

/// The summaries file (sleep is the only writer, like the core).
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

/// 6.1: the living claims (same rules as retrieval: no gates,
/// no learned routes — 5.16r (1), no page requirements — 5.22,
/// no false/superseded/deprecated).
pub fn alive_claims(claims: &[Claim]) -> Vec<Claim> {
    claims
        .iter()
        .filter(|c| {
            c.kind != "gate"
                && c.kind != crate::graph::ROUTE_KIND
                && c.kind != crate::graph::REQUISITO_KIND
                // 5.58: the topic's control record never summarizes;
                // 5.68: the works' registry neither
                && c.kind != crate::graph::TOPICO_KIND
                && c.kind != crate::graph::TRABALHO_KIND
                && c.status != "false"
                && c.status != "superseded"
                && c.status != "deprecated"
        })
        .cloned()
        .collect()
}

/// 6.1: group the living claims by canonical domain (6.3).
pub fn by_domain(claims: &[Claim], ents: &[Entity]) -> BTreeMap<String, Vec<Claim>> {
    let mut map: BTreeMap<String, Vec<Claim>> = BTreeMap::new();
    for c in alive_claims(claims) {
        let d = resolve(ents, &c.domain);
        map.entry(d).or_default().push(c);
    }
    map
}

/// 6.1: does the summary need a refresh?
/// - no summary -> yes (with >=2 claims)
/// - TTL expired (7 days) -> yes
/// - different generation (any claim change in the domain) -> yes
/// - >=5 new claims since the last summary -> yes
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

/// 6.1: generate (or regenerate) the summary of ONE domain (1 kernel
/// call, contract no-thinking — it is a small call).
fn summarize_one(
    upstream: &Upstream,
    domain: &str,
    lines: &[String],
    rid: &str,
) -> Result<String> {
    let system = "You are the user's baby. Write in Portuguese (pt-PT), one or two sentences, no lists, no introduction.";
    let user = format!(
        "Summarize in at most {} characters, from ONLY these claims, what is known about the domain '{}':\n{}",
        SUMMARY_MAX_CHARS,
        domain,
        lines.join("\n")
    );
    let out = upstream.chat("summary", rid, system, &user)?;
    let text: String = out.text.chars().take(SUMMARY_MAX_CHARS).collect();
    if text.trim().is_empty() {
        anyhow::bail!("resumo vazio");
    }
    Ok(text)
}

/// 6.1: sleep worker — walks the domains and refreshes the summaries
/// that need it. Fail-soft per domain: one failure keeps the old one
/// and goes on. Returns the number of summaries refreshed.
pub fn refresh_summaries(
    upstream: &Upstream,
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
        // summaries do not go through the semantic path: fixed
        // namespace (the embed model does not invalidate a summary);
        // the template is the marker of the summary prompt itself
        // (changing the summary prompt invalidates the old summaries)
        let gen = crate::anscache::fingerprint(&dclaims, "sumarios", "panorama-v1", "");
        let cur = list.iter().find(|s| s.domain == domain);
        if !needs_refresh(cur, dclaims.len(), &gen, crate::raw::now_ts()) {
            continue;
        }
        let lines: Vec<String> = dclaims.iter().map(claim_line).collect();
        // 5.4: the minimum pace between calls applies here too
        pace.wait();
        match summarize_one(upstream, &domain, &lines, rid) {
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
                "{rid}: domain summary '{domain}' failed (keeping \
the old one): {e}"
            )),
        }
    }
    if updated > 0 {
        store.save(&list)?;
    }
    Ok(updated)
}

/// 6.1: panoramic answer (panorama intent, 6.5).
///
/// MAP (<=4 domains): the question against each domain's claims;
/// what has no relation answers the sentinel "no relation" and is
/// discarded. REDUCE (1 call): the related notes become the
/// answer, with the grounding prefix. Returns (answer,
/// claim_ids, prompt_chars, status).
pub fn panorama(
    upstream: &Upstream,
    secrets: &SecretStore,
    user_text: &str,
    claims: &[Claim],
    ents: &[Entity],
    rid: &str,
    log: &dyn Fn(&str),
) -> (String, Vec<String>, u64, String) {
    let groups = by_domain(claims, ents);
    // domain ranking: the max relation of the domain's claims
    // against the question (the same scoring as retrieval)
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
    let map_system = "You are the user's baby. Respond in Portuguese (pt-PT), concisely (max 150 words), from ONLY the provided claims. If this domain's memory has no relation to the question, answer exactly: no relation";
    let mut notes: Vec<(String, String)> = Vec::new();
    let mut claim_ids: Vec<String> = Vec::new();
    let mut prompt_chars: u64 = 0;
    for (_rel, domain, dclaims) in &scored {
        let lines: Vec<String> = dclaims
            .iter()
            .take(PANORAMA_CLAIM_LINES)
            .map(claim_line)
            .collect();
        let user = format!(
            "Question: {user_text}\nDomain: {domain}\nClaims:\n{}",
            lines.join("\n")
        );
        // secrets invariant: the map has the same redact as the
        // main ask (the secret's value never enters the context)
        let user_r = match secrets.redact(&user) {
            Ok(r) => r,
            Err(e) => {
                log(&format!(
                    "{rid}: panorama: redact failed in domain '{domain}' (omitting): {e}"
                ));
                continue;
            }
        };
        prompt_chars += map_system.len() as u64 + user_r.len() as u64;
        match upstream.chat("panorama", rid, map_system, &user_r) {
            Ok(out) => {
                let t = out.text.trim();
                if t.to_lowercase().contains(PANORAMA_SENTINEL) {
                    continue; // the sentinel discards the domain
                }
                if !t.is_empty() {
                    for c in dclaims {
                        claim_ids.push(c.id.clone());
                    }
                    notes.push((domain.clone(), t.to_string()));
                }
            }
            Err(e) => log(&format!(
                "{rid}: panorama: map of domain '{domain}' failed \
(omitting): {e}"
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
    // REDUCE: the notes become the answer (1 call, <=400 words)
    let reduce_system = "You are the user's baby. Respond in Portuguese (pt-PT), concisely (max 400 words), from ONLY the provided notes. Start the answer with: Com base na minha memoria:";
    let reduce_user = format!(
        "Question: {user_text}\nNotes:\n{}",
        notes
            .iter()
            .map(|(d, n)| format!("[{d}] {n}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    prompt_chars += reduce_system.len() as u64 + reduce_user.len() as u64;
    match upstream.chat("panorama", rid, reduce_system, &reduce_user) {
        Ok(out) => {
            let mut text = out.text.trim().to_string();
            // guaranteed grounding prefix (the 8B does not always comply)
            let low = text.to_lowercase();
            if !low.starts_with("com base na minha memoria") {
                text = format!("Com base na minha memoria: {text}");
            }
            (text, claim_ids, prompt_chars, "panorama".to_string())
        }
        Err(e) => {
            // the reduce died: return the raw notes (better than
            // nothing; the map calls already spent the brain)
            let text = format!(
                "Com base na minha memoria: {}",
                notes
                    .iter()
                    .map(|(d, n)| format!("[{d}] {n}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            log(&format!("{rid}: panorama: reduce failed (raw notes): {e}"));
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
    fn by_domain_uses_canonical_6_3() {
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
        // c3 (false) and c4 (domain trabalho, kind fact — counts in)
        assert_eq!(map.get("canario azul").map(|v| v.len()), Some(2));
        assert_eq!(map.get("trabalho").map(|v| v.len()), Some(1));
        assert!(!map.contains_key("canario")); // alias merged into the canonical
    }

    // 5.16r (1): the learned routes do not open a domain (their
    // data is never summarized)
    #[test]
    fn by_domain_keeps_the_learned_routes_out() {
        let mut r = claim("c1", "pergunta de ontem", "rotas", "verified", 2);
        r.kind = crate::graph::ROUTE_KIND.to_string();
        let claims = vec![
            claim("c2", "facto do user", "pessoal", "verified", 1),
            r,
        ];
        let map = by_domain(&claims, &[]);
        assert_eq!(map.get("pessoal").map(|v| v.len()), Some(1));
        assert!(!map.contains_key("rotas"));
    }

    #[test]
    fn needs_refresh_follows_the_rules() {
        let now = 1_000_000;
        let cur = DomainSummary {
            domain: "x".into(),
            summary: "s".into(),
            claims_count: 10,
            gen: "gen1".into(),
            ts: now - 1000,
        };
        // 1 claim: never deserves a summary
        assert!(!needs_refresh(Some(&cur), 1, "gen1", now));
        // no summary: yes
        assert!(needs_refresh(None, 2, "gen1", now));
        // all the same: no
        assert!(!needs_refresh(Some(&cur), 10, "gen1", now));
        // TTL expired: yes
        assert!(needs_refresh(Some(&cur), 10, "gen1", now + SUMMARY_TTL_SECS + 1));
        // generation changed: yes
        assert!(needs_refresh(Some(&cur), 10, "gen2", now));
        // >=5 new: yes; 4 new: no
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
    fn panorama_no_memory_is_abstention() {
        // no brain call: empty group -> abstention before any call
        // (the upstream is built on a dead port: the path must not
        // reach it)
        let claims = vec![claim(
            "c1",
            "O user mora em Lisboa",
            "pessoal",
            "verified",
            1,
        )];
        std::env::set_var("NOUS_TEST_SUMMARIES_KEY", "k");
        let cfg = crate::config::UpstreamConfig {
            base_url: "http://127.0.0.1:1/v1".to_string(),
            model: "modelo".to_string(),
            api_key_env: "NOUS_TEST_SUMMARIES_KEY".to_string(),
            timeout_secs: 10,
            body: None,
            variants: None,
            auto_variant: false,
            auto_model: false,
            capabilities: Default::default(),
        };
        let (provs, _) = crate::providers::Providers::from_config(
            &[],
            Some(("http://127.0.0.1:1", "NOUS_TEST_SUMMARIES_KEY")),
            &std::env::temp_dir(),
        );
        let up = crate::daemon::Upstream::new(
            &cfg,
            &crate::config::GuardrailsConfig::default(),
            std::sync::Arc::new(provs),
            crate::lang::Idioma::Pt,
        )
        .unwrap();
        let d = std::env::temp_dir().join(format!("panorama-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).ok();
        let secrets = SecretStore::open(&d).unwrap();
        let (ans, ids, _pc, status) =
            panorama(&up, &secrets, "futebol", &claims, &[], "t", &|_| {});
        assert!(ans.starts_with("Nao sei"));
        assert!(ids.is_empty());
        assert_eq!(status, "panorama_empty");
        std::env::remove_var("NOUS_TEST_SUMMARIES_KEY");
    }
}
