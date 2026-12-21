/// 6.4 (RAG plan): semantic answer cache with a claims generation counter.
///
/// The baby's memory grows (ingestion during sleep, feedback, resolution of
/// contradictions): an answer that was right yesterday may stop being right today.
/// And the gap that the python RAG has (a cache with no generation) is why the
/// Nous carries this block:
/// - generation = fingerprint of the claims (id|status|updated sorted,
///   sha256): ANY change in memory invalidates everything, without having
///   to touch the write points
/// - only real asks use the cache; the eval does BYPASS (measures the system
///   for real, never the shortcut)
/// - the matcher is deterministic (norm_pt + Jaccard >= HIT_JACCARD):
///   "semantic" in the current state of the system; 6.6 moves to cosine
/// - only ok answers are stored (the version WITH THE TOKEN [[SEGREDO:cID]];
///   the value never touches the disk — the secrets invariant)
///
/// File: data/answer_cache.json (outside the graph: it's derived,
/// regenerable at any time with a clear).
use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::Path;

use crate::graph::Claim;
use crate::text::{norm_pt, question_tokens};

/// 6.4: minimum Jaccard for a hit (identical question in norm_pt = 1.0;
/// a small paraphrase sharing vocabulary reaches ~0.85).
pub const HIT_JACCARD: f64 = 0.85;
/// 6.4: LRU cap of the cache (evicts the least used).
pub const MAX_ENTRIES: usize = 200;

/// A cached answer: the version WITH THE TOKEN (the secrets invariant) +
/// the context that produced it.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CacheEntry {
    /// the question as it was asked (for human reading)
    pub question: String,
    /// norm_pt(question) — the matcher compares here
    pub question_norm: String,
    /// tokenize(question_norm) — the Jaccard uses it
    pub tokens: Vec<String>,
    /// raw model answer (tokens [[SEGREDO:cID]] included)
    pub answer: String,
    /// the claims that produced it (the ask log stores the same ones)
    pub claim_ids: Vec<String>,
    pub ts: i64,
    pub hits: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct CacheFile {
    /// 6.4: the generation (fingerprint) that produced `entries`
    #[serde(default)]
    pub gen: String,
    #[serde(default)]
    pub entries: Vec<CacheEntry>,
}

/// 6.4: fingerprint of what produces an answer: the set of
/// claims + the embed model + the TEMPLATE of the prompt. Any
/// change to any claim (status or updated) produces a different
/// generation; 7: swapping the embed model too (the semantic path
/// changes); MEASURED: the template also has to go in — the cache kept
/// serving answers from before two prompt changes (the bridge
/// [AGORA], the session header) until the claims changed, as if the
/// prompt had not changed. Sorted by id: the same set always gives
/// the same fingerprint, regardless of the list order.
/// 5.7: the EXTRA (the set of active TOOLS) also goes in:
/// it changes without the claims changing — the same lesson as the
/// prompt bridges (anything that is part of the prompt generation has to
/// invalidate the cache).
pub fn fingerprint(claims: &[Claim], embed_model: &str, template: &str, extra: &str) -> String {
    let mut items: Vec<(String, String, i64)> = claims
        .iter()
        .map(|c| (c.id.clone(), c.status.clone(), c.updated))
        .collect();
    items.sort();
    let mut h = Sha256::new();
    h.update(embed_model.as_bytes());
    h.update(b"\n");
    h.update(template.as_bytes());
    h.update(b"\n");
    h.update(extra.as_bytes());
    h.update(b"\n");
    for (id, st, up) in &items {
        h.update(id.as_bytes());
        h.update(b"|");
        h.update(st.as_bytes());
        h.update(b"|");
        h.update(up.to_string().as_bytes());
        h.update(b"\n");
    }
    let d = h.finalize();
    d.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// 5.16r (2): fingerprint of an arbitrary text — the chat cache's
/// generation is the EXACT prompt that produced the answer (tens of
/// k). Full sha256 in hex: with that length the 16-char prefix of
/// `fingerprint` would be too narrow a collision surface.
pub fn sha_text(text: &str) -> String {
    let d = Sha256::digest(text.as_bytes());
    d.iter().map(|b| format!("{b:02x}")).collect()
}

/// 6.4: Jaccard of two sets of tokens (0 if either is empty).
pub fn jaccard(a: &[String], b: &[String]) -> f64 {
    let sa: HashSet<&str> = a.iter().map(|s| s.as_str()).collect();
    let sb: HashSet<&str> = b.iter().map(|s| s.as_str()).collect();
    if sa.is_empty() || sb.is_empty() {
        return 0.0;
    }
    let inter = sa.intersection(&sb).count();
    let union = sa.union(&sb).count();
    inter as f64 / union as f64
}

/// 6.4: matcher — three paths, from the strongest to the loosest:
/// 1. question equal in norm_pt (same question, different capitals)
/// 2. pure addition: ALL of one's tokens are in the other (without
///    swapping a single word — swapping "netflix" for "disney" is
///    a different question, no matter how long the rest is). MEASURED: the
///    addition has to be of the SAME aspect — if the difference brings
///    a new interrogative ("como", "que") or a personal pronoun
///    ("me", "te"), it is a different question: "em que projeto estamos" is NOT
///    "como me chamo e em que projeto estamos".
/// 3. Jaccard >= HIT_JACCARD (paraphrase with nearly identical vocabulary)
///
///   Tokens that mark a new aspect in the difference (interrogatives +
///   personal pronouns):
const ASPECT_MARKERS: &[&str] = &[
    "que", "qual", "quais", "quem", "quando", "onde", "quanto", "como",
    "me", "te", "eu", "tu", "vos", "lhes", "ele", "ela",
];

pub fn match_entry(entry: &CacheEntry, question: &str) -> bool {
    let qn = norm_pt(question);
    if !entry.question_norm.is_empty() && entry.question_norm == qn {
        return true;
    }
    let qtokens = question_tokens(&qn);
    let et: HashSet<&str> = entry.tokens.iter().map(|s| s.as_str()).collect();
    let qt: HashSet<&str> = qtokens.iter().map(|s| s.as_str()).collect();
    if et.is_empty() || qt.is_empty() {
        return false;
    }
    let (small, big) = if et.len() <= qt.len() { (&et, &qt) } else { (&qt, &et) };
    // the short side has to have substance (>=3 tokens): "netflix"
    // alone does not inherit the answer of "qual e o custo da netflix"
    if small.len() >= 3 && small.is_subset(big) {
        // the addition cannot bring a new interrogative/pronoun
        let has_new_aspect = big
            .difference(small)
            .any(|t| ASPECT_MARKERS.contains(t));
        if !has_new_aspect {
            return true;
        }
    }
    jaccard(&entry.tokens, &qtokens) >= HIT_JACCARD
}

/// The cache file (the daemon is the only writer, like the core).
pub struct CacheStore {
    path: std::path::PathBuf,
}

impl CacheStore {
    /// 6.4: the brain's answer cache (the default file).
    pub fn open(data_dir: &Path) -> Self {
        Self::open_named(data_dir, "answer_cache.json")
    }

    /// 5.16r (2): a cache with its OWN file (the chat path has its own
    /// generation — its puts must never kill the brain's entries).
    pub fn open_named(data_dir: &Path, name: &str) -> Self {
        Self {
            path: data_dir.join(name),
        }
    }

    pub fn load(&self) -> Result<CacheFile> {
        if !self.path.exists() {
            return Ok(CacheFile::default());
        }
        let text = std::fs::read_to_string(&self.path)?;
        Ok(serde_json::from_str(&text).unwrap_or_default())
    }

    pub fn save(&self, cf: &CacheFile) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // 5.60: ATOMIC (tmp + rename): a kill mid-write used to leave a
        // half-written cache file; a reader saw it as corrupt and
        // dropped the whole cache (a silent cold start)
        crate::fstools::write_atomic(&self.path, serde_json::to_string_pretty(cf)?)?;
        Ok(())
    }

    /// 6.4: look up an answer. Only a hit if the generation matches (the
    /// memory has not changed) and the matcher passes.
    pub fn get(&self, question: &str, gen: &str) -> Option<CacheEntry> {
        let mut cf = self.load().ok()?;
        if cf.gen != gen || gen.is_empty() {
            return None;
        }
        let idx = cf.entries.iter().position(|e| match_entry(e, question))?;
        cf.entries[idx].hits += 1;
        self.save(&cf).ok();
        cf.entries.get(idx).cloned()
    }

    /// 6.4: empty the cache (deletes the file; regenerated on put).
    pub fn clear(&self) {
        std::fs::remove_file(&self.path).ok();
    }

    /// 6.4: store an answer. New generation = old entries
    /// die (the memory changed; the old answers are left without a root).
    /// Equivalent question already stored = update in place.
    pub fn put(
        &self,
        question: &str,
        answer: &str,
        claim_ids: &[String],
        gen: &str,
        ts: i64,
    ) -> Result<()> {
        let qn = norm_pt(question);
        let mut cf = self.load()?;
        if cf.gen != gen {
            cf = CacheFile {
                gen: gen.to_string(),
                entries: Vec::new(),
            };
        }
        if let Some(e) = cf.entries.iter_mut().find(|e| match_entry(e, &qn)) {
            e.question = question.to_string();
            e.answer = answer.to_string();
            e.claim_ids = claim_ids.to_vec();
            e.ts = ts;
            e.hits += 1;
        } else {
            let tokens = question_tokens(&qn);
            cf.entries.push(CacheEntry {
                question: question.to_string(),
                question_norm: qn,
                tokens,
                answer: answer.to_string(),
                claim_ids: claim_ids.to_vec(),
                ts,
                hits: 1,
            });
        }
        // LRU by recency of use: evicts the oldest
        cf.entries.sort_by_key(|e| (e.ts, e.hits));
        while cf.entries.len() > MAX_ENTRIES {
            cf.entries.remove(0);
        }
        self.save(&cf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::Claim;

    fn claim(id: &str, status: &str, updated: i64) -> Claim {
        Claim {
            id: id.to_string(),
            text: "x".to_string(),
            status: status.to_string(),
            score: 0.5,
            source: "user".to_string(),
            created: 1,
            updated,
            domain: "pessoal".to_string(),
            kind: "fact".to_string(),
            sensitivity: "personal".to_string(),
            attrs: "{}".to_string(),
            event_time: 0,
        }
    }

    #[test]
    fn fingerprint_ignores_list_order() {
        let a = vec![claim("c1", "verified", 1), claim("c2", "verified", 2)];
        let b = vec![claim("c2", "verified", 2), claim("c1", "verified", 1)];
        assert_eq!(fingerprint(&a, "m", "t", ""), fingerprint(&b, "m", "t", ""));
    }

    #[test]
    fn fingerprint_changes_with_any_modification() {
        let base = vec![claim("c1", "verified", 1)];
        let mutated_status = vec![claim("c1", "false", 1)];
        let mutated_ts = vec![claim("c1", "verified", 2)];
        let extra = vec![claim("c1", "verified", 1), claim("c2", "verified", 3)];
        let f = fingerprint(&base, "m", "t", "");
        assert_ne!(f, fingerprint(&mutated_status, "m", "t", ""));
        assert_ne!(f, fingerprint(&mutated_ts, "m", "t", ""));
        assert_ne!(f, fingerprint(&extra, "m", "t", ""));
        // 7: swapping the embed model invalidates the generation
        assert_ne!(f, fingerprint(&base, "outro-modelo", "t", ""));
        // the prompt template also invalidates (measured: the cache
        // was serving obsolete answers after prompt changes)
        assert_ne!(f, fingerprint(&base, "m", "outro-template", ""));
        // 5.7: the set of tools also invalidates (changes without
        // the claims changing)
        assert_ne!(f, fingerprint(&base, "m", "t", "hash-das-tools"));
        assert_eq!(f.len(), 16); // 8 bytes in hex
    }

    #[test]
    fn jaccard_is_basic() {
        let a = vec!["netflix".into(), "custo".into()];
        let b = vec!["netflix".into(), "custo".into()];
        assert!((jaccard(&a, &b) - 1.0).abs() < 1e-9);
        let c = vec!["netflix".into(), "cancelar".into()];
        assert!(jaccard(&a, &c) < HIT_JACCARD);
        assert_eq!(jaccard(&[], &a), 0.0);
    }

    #[test]
    fn matcher_equal_in_norm_pt_and_paraphrase() {
        let e = CacheEntry {
            question: "Qual e o custo da Netflix?".into(),
            question_norm: norm_pt("Qual e o custo da Netflix?"),
            tokens: question_tokens("Qual e o custo da Netflix?"),
            answer: "15,99 EUR.".into(),
            claim_ids: vec!["c3".into()],
            ts: 1,
            hits: 1,
        };
        // identical (accented capitals don't matter)
        assert!(match_entry(&e, "QUAL É O CUSTO DA NETFLIX?"));
        // paraphrase by pure addition (one extra word, none
        // swapped)
        assert!(match_entry(&e, "qual e o custo mensal da netflix"));
        // SWAP of a word = different question (the dangerous case:
        // the rest of the sentence is equal)
        assert!(!match_entry(&e, "qual e o custo da disney"));
        // different question does not match
        assert!(!match_entry(&e, "onde e que eu trabalho"));
        // a lone token does not inherit the answer of a long question
        assert!(!match_entry(&e, "netflix"));
    }

    #[test]
    fn matcher_addition_with_new_aspect_is_not_the_same_question() {
        // MEASURED live: "Em que projeto estamos?" inherited the answer
        // of "Como me chamo e em que projeto estamos?" (a subset of
        // tokens) — but the addition brings another interrogative +
        // pronoun ("como me chamo"): it is a different question
        let e = CacheEntry {
            question: "Como me chamo e em que projeto estamos?".into(),
            question_norm: norm_pt("Como me chamo e em que projeto estamos?"),
            tokens: question_tokens("Como me chamo e em que projeto estamos?"),
            answer: "Anacleto, projeto nous.".into(),
            claim_ids: vec![],
            ts: 1,
            hits: 1,
        };
        assert!(!match_entry(&e, "Em que projeto estamos?"));
        // addition of the same aspect (no new interrogative/pronoun)
        // still matches
        assert!(match_entry(&e, "como me chamo e em que projeto estamos exatamente"));
        // a new pronoun in the addition is also another aspect
        assert!(!match_entry(&e, "como me chamas a ti e em que projeto estamos"));
    }

    #[test]
    fn get_only_with_the_same_generation() {
        let d = std::env::temp_dir().join(format!("anscache-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).ok();
        let s = CacheStore::open(&d);
        s.put("Qual e o custo da Netflix?", "15,99 EUR.", &["c3".into()], "gen1", 1)
            .unwrap();
        assert!(s.get("qual e o custo da netflix", "gen1").is_some());
        // new generation (memory changed) = cache invalidated
        assert!(s.get("qual e o custo da netflix", "gen2").is_none());
        // storing with the new generation clears the old entries
        s.put("onde e que eu moro?", "Lisboa.", &["c59".into()], "gen2", 2).unwrap();
        let cf = s.load().unwrap();
        assert_eq!(cf.gen, "gen2");
        assert_eq!(cf.entries.len(), 1);
        assert!(s.get("qual e o custo da netflix", "gen2").is_none());
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn put_updates_equivalent_question_and_limits_lru() {
        let d = std::env::temp_dir().join(format!("anscache-lru-{}", std::process::id()));
        std::fs::create_dir_all(&d).ok();
        let s = CacheStore::open(&d);
        s.put("pergunta um?", "r1", &[], "g", 1).unwrap();
        // equivalent (norm_pt equal) -> update, does not duplicate
        s.put("PERGUNTA UM?", "r1b", &[], "g", 2).unwrap();
        let cf = s.load().unwrap();
        assert_eq!(cf.entries.len(), 1);
        assert_eq!(cf.entries[0].answer, "r1b");
        // filling past the cap -> evicts the oldest
        for k in 0..MAX_ENTRIES {
            let q = format!("pergunta numero {k} diferente");
            s.put(&q, "r", &[], "g", 100 + k as i64).unwrap();
        }
        let cf = s.load().unwrap();
        assert!(cf.entries.len() <= MAX_ENTRIES);
        assert!(cf.entries.iter().all(|e| e.question != "pergunta um?"));
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn sha_text_is_stable_and_sensitive() {
        let a = sha_text("o prompt exato");
        assert_eq!(a, sha_text("o prompt exato"));
        // any change in the prompt (one byte) = another generation
        assert_ne!(a, sha_text("o prompt exato "));
        assert_ne!(a, sha_text("o prompt exato\n"));
        assert_eq!(a.len(), 64); // full sha256 in hex
    }

    #[test]
    fn open_named_uses_its_own_file() {
        // 5.16r (2): the chat cache must never touch the brain's
        // entries (separate files, separate generations)
        let d = std::env::temp_dir().join(format!("anscache-named-{}", std::process::id()));
        std::fs::create_dir_all(&d).ok();
        let brain = CacheStore::open(&d);
        let chat = CacheStore::open_named(&d, "answer_cache_chat.json");
        chat.put("pergunta x", "resposta x", &[], "genX", 1).unwrap();
        assert!(brain.load().unwrap().entries.is_empty(), "brain intact");
        assert_eq!(chat.load().unwrap().entries.len(), 1);
        std::fs::remove_dir_all(&d).ok();
    }
}
