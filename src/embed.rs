/// 6.6 (RAG plan): embeddings + LRU cache + own breaker.
///
/// 2026-12-20: the local kernel (Ollama) was removed — the embed
/// endpoint is now OPTIONAL in the config ([embed]): any
/// OpenAI-compatible server (Ollama in OpenAI mode, vLLM, a
/// corporate gateway). Absent = no semantic path (the retrieval is
/// purely lexical — the fail-soft design, unchanged).
///
/// - model + base_url + key: the [embed] section of the config
/// - OpenAI-compatible endpoint: POST {base}/embeddings
///   (body {model, input}; response {data: [{embedding, index}]})
/// - cache: sha256(text) -> vector, persisted in data/embeddings.json
///   (the baby's memory changes little; re-embedding everything on
///   every startup wasted CPU for nothing) — LRU cap of EMBED_CACHE_MAX
/// - own BREAKER (independent from the brain): the embed dying does
///   not take down the ask (retrieval falls back to pure lexical +
///   the embed_attempted flag says what the process did)
///
/// [A: embedding_service.py, reranker.py — the RRF and the rerank live
/// in retrieval.rs, where the two rankings meet]
use anyhow::{anyhow, Result};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::guardrails::CircuitBreaker;

/// expected dimension per model (the dimension is a fact of the
/// MODEL, not of the library). 0 = unknown model: no check (cosine
/// with diverging dimensions returns 0 and the hybrid falls back to
/// lexical — failing high is only worth it when the dimension is
/// known).
pub fn expected_dim(model: &str) -> usize {
    match model {
        "nomic-embed-text" => 768,
        "bge-m3" | "bge-m3-cpu" => 1024,
        "text-embedding-3-small" => 1536,
        "text-embedding-3-large" => 3072,
        _ => 0,
    }
}
/// 6.6: cap of the embed cache. The reference uses 10000 for the size
/// of ITS graph — the cap needs to be >= the live population,
/// otherwise the LRU cuts vectors of live claims on every ask.
/// Measured: with 17.7k live claims and cap 10000, ~43% of the graph
/// stays without an embed; in the fuse those claims go with sim=0 and
/// one correct claim with lexical rel 1.5 sinks below the budget (g02
/// was losing the WSL preference because of this).
/// 25k covers the current graph (17.8k) with room for growth.
pub const EMBED_CACHE_MAX: usize = 25_000;
/// 6.6: consecutive failures that open the embed breaker (the reference
/// uses 3 — the embed is opportunistic: it opens faster than the LLM)
pub const EMBED_FAILURE_THRESHOLD: u32 = 3;
/// 6.6: cooldown of the embed breaker (seconds)
pub const EMBED_COOLDOWN_SECS: u64 = 30;
/// 6.6: timeout per call (seconds). The reference uses 10s, but
/// reqwest applies it to each CALL (the whole claims batch in a
/// single call): 60+ texts on local Ollama pass 10s and the lexical
/// fallback would only become active by timeout, not by failure.
/// 60s covers the batch; the breaker protects against a truly
/// broken Ollama.
pub const EMBED_TIMEOUT_SECS: u64 = 60;
/// 7: texts per /api/embed call (chunking — a 10k texts batch in a
/// single call went past the timeout and the whole ask fell back to
/// lexical because of a transient outage)
pub const EMBED_BATCH: usize = 64;
/// 7: cap on claims WITHOUT cache that an ask embeds (bounded): the
/// first ask after the migration does not pay for 10k vectors; the
/// warmup fills the cache at its own pace and the following asks grab
/// everything from disk
pub const EMBED_ASK_TOP: usize = 40;

/// sha256 in hex — the cache key (the same pattern as the doom-loop
/// and the generation fingerprint).
pub fn sha256_hex(s: &str) -> String {
    let mut h = Sha256::new();
    h.update(s.as_bytes());
    let d = h.finalize();
    d.iter().map(|b| format!("{b:02x}")).collect()
}

/// 6.6: cosine similarity (0 dimensions or null norms -> 0).
pub fn cosine(a: &[f64], b: &[f64]) -> f64 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let (mut dot, mut na, mut nb) = (0.0f64, 0.0f64, 0.0f64);
    for i in 0..a.len() {
        dot += a[i] * b[i];
        na += a[i] * a[i];
        nb += b[i] * b[i];
    }
    if na <= 0.0 || nb <= 0.0 {
        return 0.0;
    }
    dot / (na.sqrt() * nb.sqrt())
}

/// Parse of the OpenAI-compatible /embeddings response — validated
/// (the "silent failure" is only caught by validation, lesson from
/// phase 5). Envelope: { "data": [{ "embedding": [...], "index": i }] }
/// (ordered by index: the provider does not guarantee the input
/// order in the response).
pub fn parse_embed_response(
    v: &serde_json::Value,
    n: usize,
    dim: usize,
) -> Result<Vec<Vec<f64>>> {
    let data = v
        .get("data")
        .and_then(|x| x.as_array())
        .ok_or_else(|| anyhow!("embed: sem 'data' na resposta"))?;
    if data.len() != n {
        anyhow::bail!("embed: {} vetores para {} textos", data.len(), n);
    }
    // order by index (input order is the contract of the caller)
    let mut indexed: Vec<(usize, &serde_json::Value)> = data
        .iter()
        .map(|d| {
            (
                d.get("index").and_then(|i| i.as_u64()).unwrap_or(u64::MAX) as usize,
                d,
            )
        })
        .collect();
    indexed.sort_by_key(|(i, _)| *i);
    let mut out = Vec::with_capacity(n);
    for (_i, d) in indexed {
        let arr = d
            .get("embedding")
            .and_then(|e| e.as_array())
            .ok_or_else(|| anyhow!("embed: vetor nao e array"))?;
        let v: Vec<f64> = arr
            .iter()
            .map(|x| {
                x.as_f64()
                    .ok_or_else(|| anyhow!("embed: componente nao e numero"))
            })
            .collect::<Result<_>>()?;
        // wrong dimension = wrong model: failing high is more useful
        // than a cosine with diverging dimensions (only if the model
        // dimension is known — expected_dim != 0)
        if dim != 0 && !v.is_empty() && v.len() != dim {
            anyhow::bail!("embed: dimensao {} (esperado {dim})", v.len());
        }
        out.push(v);
    }
    Ok(out)
}

/// 6.6: the embeds client (the daemon has ONE, shared ask/eval/sleep).
/// 2026-12-20: OPTIONAL — it only exists when the config has the
/// [embed] section (the local kernel was removed).
pub struct EmbedClient {
    client: Client,
    /// OpenAI-compatible root (e.g. http://localhost:11434/v1)
    base: String,
    pub model: String,
    /// the bearer key (None = the endpoint does not require it)
    api_key: Option<String>,
    /// 7: expected dimension of the vectors (expected_dim of the model)
    dim: usize,
    breaker: CircuitBreaker,
    /// the embed_attempted flag: the process ATTEMPTED at least one
    /// embed (success or failure) — /v1/stats shows whether the
    /// semantic path is really active
    attempted: AtomicBool,
}

impl EmbedClient {
    pub fn new(base_url: &str, model: &str, api_key: Option<String>) -> Result<Self> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(EMBED_TIMEOUT_SECS))
            .build()?;
        Ok(Self {
            client,
            base: base_url.trim_end_matches('/').to_string(),
            model: model.to_string(),
            api_key,
            dim: expected_dim(model),
            breaker: CircuitBreaker::new(EMBED_FAILURE_THRESHOLD, EMBED_COOLDOWN_SECS),
            attempted: AtomicBool::new(false),
        })
    }

    pub fn breaker(&self) -> &CircuitBreaker {
        &self.breaker
    }

    /// the embed_attempted flag (/v1/stats)
    pub fn attempted(&self) -> bool {
        self.attempted.load(Ordering::Relaxed)
    }

    /// 6.6: embed a list of texts. 7: in CHUNKS of EMBED_BATCH
    /// (a failure midway does not drag down the whole batch: the
    /// caller decides whether it tolerates the partial — the warmup
    /// tolerates it, the question ask does not).
    /// The breaker is its own: open -> fail fast without spending the timeout.
    pub fn embed(&self, texts: &[&str]) -> Result<Vec<Vec<f64>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        self.attempted.store(true, Ordering::Relaxed);
        if !self.breaker.allow("embed") {
            anyhow::bail!("breaker 'embed' aberto (cooldown)");
        }
        let mut out: Vec<Vec<f64>> = Vec::with_capacity(texts.len());
        for chunk in texts.chunks(EMBED_BATCH) {
            let body = serde_json::json!({"model": self.model, "input": chunk});
            let mut req = self
                .client
                .post(format!("{}/embeddings", self.base))
                .json(&body);
            if let Some(k) = &self.api_key {
                req = req.bearer_auth(k);
            }
            let resp = req.send();
            match resp {
                Ok(r) if r.status().is_success() => {
                    let v: serde_json::Value = r.json()?;
                    out.extend(parse_embed_response(&v, chunk.len(), self.dim)?);
                }
                Ok(r) => {
                    let code = r.status().as_u16();
                    self.breaker.on_failure("embed");
                    anyhow::bail!("embed: HTTP {code}")
                }
                Err(e) => {
                    self.breaker.on_failure("embed");
                    Err(anyhow!("embed: {e}"))?
                }
            }
        }
        self.breaker.on_success("embed");
        Ok(out)
    }
}

/// 6.6: the persisted cache (sha256 -> vector). The daemon is the only
/// writer; the format is a list of [hash, vector] in insertion order
/// (LRU eviction cuts from the front).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct EmbedCache {
    #[serde(default)]
    pub entries: Vec<(String, Vec<f64>)>,
}

/// The cache file (the daemon is the only writer, like core and
/// entities — the serialized struct does not store the path)
#[derive(Clone)]
pub struct EmbedCacheStore {
    path: std::path::PathBuf,
}

impl EmbedCacheStore {
    pub fn open(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join("embeddings.json"),
        }
    }

    pub fn load(&self) -> Result<EmbedCache> {
        if !self.path.exists() {
            return Ok(EmbedCache::default());
        }
        let text = std::fs::read_to_string(&self.path)?;
        Ok(serde_json::from_str(&text).unwrap_or_default())
    }

    pub fn save(&self, c: &EmbedCache) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // 5.60: ATOMIC (tmp + rename): embeddings.json is large and is
        // rewritten whole on each save; a kill mid-write used to leave a
        // corrupt file the reader dropped (a silent full re-embed on
        // next boot). The rename swaps the whole file in one step
        crate::fstools::write_atomic(
            &self.path,
            serde_json::to_string(c).map_err(|e| anyhow!("embeddings.json: {e}"))?,
        )?;
        Ok(())
    }
}

/// 6.6: the hybrid retrieval data: the question embed + the claims'
/// embeds (id -> vector). Without this data the retrieval is pure
/// lexical.
#[derive(Clone)]
pub struct HybridData {
    pub qemb: Vec<f64>,
    pub cemb: HashMap<String, Vec<f64>>,
    pub now: i64,
}

/// 6.6: build the HybridData: cache first, the endpoint only for
/// what is missing (batch). Failure -> Err (the caller does the lexical
/// fallback; the cache stays as it was). `texts`: (claim_id, text) —
/// the caller decides the text (the same haystack as the lexical
/// scoring: the comparison is coherent).
pub fn build_hybrid(
    client: &EmbedClient,
    store: &EmbedCacheStore,
    question: &str,
    texts: &[(String, String)],
) -> Result<HybridData> {
    let mut cache = store.load()?;
    // OWNED keys (String): the map has to survive the extend/drain
    // of the cache without holding borrows of it
    let mut by_hash: HashMap<String, Vec<f64>> =
        HashMap::with_capacity(cache.entries.len());
    for (h, v) in &cache.entries {
        by_hash.insert(h.clone(), v.clone());
    }
    let mut new_entries: Vec<(String, Vec<f64>)> = Vec::new();
    // the question (1 text)
    let qhash = sha256_hex(question);
    let qemb = match by_hash.get(&qhash) {
        Some(v) => v.clone(),
        None => {
            let out = client.embed(&[question])?;
            let v = out
                .into_iter()
                .next()
                .ok_or_else(|| anyhow!("embed: vetor da pergunta vazio"))?;
            by_hash.insert(qhash.clone(), v.clone());
            new_entries.push((qhash, v.clone()));
            v
        }
    };
    // the claims (everything missing, BOUNDED 7): an ask never embeds
    // more than EMBED_ASK_TOP claims without cache — with the 10k
    // claims of the migration, the first ask cannot depend on the
    // embed server being free for minutes. What is missing from the cache is the
    // most recent (the order of texts is the one of list_claims:
    // event_time DESC); the warmup fills the rest.
    // Fail-soft: a failing chunk does NOT take down the hybrid — what
    // already went up stays in the cache and the semantic ranking
    // covers the embedded ones.
    let mut missing: Vec<(String, &str)> = Vec::new();
    for (_id, text) in texts {
        let h = sha256_hex(text);
        if !by_hash.contains_key(&h) {
            missing.push((h, text.as_str()));
        }
    }
    missing.truncate(EMBED_ASK_TOP);
    for chunk in missing.chunks(EMBED_BATCH) {
        let refs: Vec<&str> = chunk.iter().map(|(_, t)| *t).collect();
        let out = match client.embed(&refs) {
            Ok(o) => o,
            Err(_) => break,
        };
        for (i, (h, _)) in chunk.iter().enumerate() {
            by_hash.insert(h.clone(), out[i].clone());
            new_entries.push((h.clone(), out[i].clone()));
        }
    }
    if !new_entries.is_empty() {
        cache.entries.extend(new_entries);
        // LRU: cut from the front (the oldest ones)
        if cache.entries.len() > EMBED_CACHE_MAX {
            let drop = cache.entries.len() - EMBED_CACHE_MAX;
            cache.entries.drain(0..drop);
        }
        store.save(&cache)?;
    }
    let cemb: HashMap<String, Vec<f64>> = texts
        .iter()
        .filter_map(|(id, text)| {
            by_hash
                .get(&sha256_hex(text))
                .map(|v| (id.clone(), v.clone()))
        })
        .collect();
    Ok(HybridData {
        qemb,
        cemb,
        now: crate::raw::now_ts(),
    })
}

/// 7: fill the cache with the graph's embeds (deep warmup). Runs on
/// its own thread in the daemon (POST /v1/embed-warm) and walks the
/// texts in batches of EMBED_BATCH: what is already in the cache is
/// skipped (deterministic resumption — re-running does not
/// re-embed), what is missing is embedded in chunks with a short
/// pause between them (the endpoint is shared with other consumers).
/// Fail-soft: a failure stops the walk and returns what already went
/// up; the cache on disk stays as it was at the last save.
/// Returns (embedded, pending).
pub fn warmup(
    client: &EmbedClient,
    store: &EmbedCacheStore,
    texts: &[(String, String)],
) -> (usize, usize) {
    let mut cache = store.load().unwrap_or_default();
    let mut in_cache: HashMap<String, ()> = HashMap::with_capacity(cache.entries.len());
    for (h, _) in &cache.entries {
        in_cache.insert(h.clone(), ());
    }
    let mut missing: Vec<(String, &str)> = Vec::new();
    for (_id, text) in texts {
        let h = sha256_hex(text);
        if !in_cache.contains_key(&h) {
            missing.push((h, text.as_str()));
        }
    }
    let mut done = 0usize;
    for (i, chunk) in missing.chunks(EMBED_BATCH).enumerate() {
        let refs: Vec<&str> = chunk.iter().map(|(_, t)| *t).collect();
        let out = match client.embed(&refs) {
            Ok(o) => o,
            Err(_) => break,
        };
        for (j, (h, _)) in chunk.iter().enumerate() {
            in_cache.insert(h.clone(), ());
            cache.entries.push((h.clone(), out[j].clone()));
            done += 1;
        }
        // LRU cap + periodic save (8 chunks): the file reaches
        // ~25MB with 10k vectors — rewriting it on every batch was
        // I/O for nothing
        if cache.entries.len() > EMBED_CACHE_MAX {
            let drop = cache.entries.len() - EMBED_CACHE_MAX;
            cache.entries.drain(0..drop);
        }
        if (i + 1) % 8 == 0 {
            store.save(&cache).ok();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if done > 0 {
        store.save(&cache).ok();
    }
    (done, missing.len().saturating_sub(done))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_hex_is_stable() {
        assert_eq!(sha256_hex("a").len(), 64);
        assert_eq!(sha256_hex("a"), sha256_hex("a"));
        assert_ne!(sha256_hex("a"), sha256_hex("b"));
    }

    #[test]
    fn cosine_base_cases() {
        assert!((cosine(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-9);
        assert!(cosine(&[1.0, 0.0], &[0.0, 1.0]).abs() < 1e-9);
        assert!((cosine(&[1.0, 0.0], &[-1.0, 0.0]) + 1.0).abs() < 1e-9);
        // different or empty dimensions -> 0 (never panics)
        assert_eq!(cosine(&[], &[]), 0.0);
        assert_eq!(cosine(&[1.0], &[1.0, 2.0]), 0.0);
        assert_eq!(cosine(&[0.0, 0.0], &[1.0, 1.0]), 0.0);
    }

    #[test]
    fn parse_validates_the_envelope() {
        // vectors in the declared dimension (8) to pass validation
        let a: Vec<f64> = (0..8).map(|i| i as f64 * 0.001).collect();
        let b: Vec<f64> = (0..8).map(|i| 1.0 + i as f64 * 0.001).collect();
        // the OpenAI envelope (index order: b first, a second — the
        // parse must reorder by index)
        let ok = serde_json::json!({
            "data": [
                {"embedding": b.clone(), "index": 1},
                {"embedding": a.clone(), "index": 0}
            ]
        });
        let v = parse_embed_response(&ok, 2, 8).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(v[0], a);
        assert_eq!(v[1], b);
        // number of vectors != number of texts -> error
        assert!(parse_embed_response(&ok, 3, 8).is_err());
        // no 'data' -> error (the malformed envelope from phase 5)
        assert!(parse_embed_response(&serde_json::json!({}), 1, 8).is_err());
        // non-numeric component -> error
        let mut bad: Vec<serde_json::Value> = a.iter().map(|x| serde_json::json!(x)).collect();
        bad.push(serde_json::json!("x"));
        assert!(parse_embed_response(
            &serde_json::json!({"data": [{"embedding": bad, "index": 0}]}),
            1,
            8
        )
        .is_err());
        // wrong dimension = wrong model -> error
        let wrong = serde_json::json!({"data": [{"embedding": [1.0, 2.0], "index": 0}]});
        assert!(parse_embed_response(&wrong, 1, 8).is_err());
        // unknown dimension (0) -> no dimension check
        let unknown = serde_json::json!({"data": [{"embedding": [1.0, 2.0], "index": 0}]});
        assert!(parse_embed_response(&unknown, 1, 0).is_ok());
    }

    #[test]
    fn expected_dim_per_model() {
        assert_eq!(expected_dim("nomic-embed-text"), 768);
        assert_eq!(expected_dim("bge-m3"), 1024);
        assert_eq!(expected_dim("modelo-qualquer"), 0);
    }

    #[test]
    fn cache_roundtrip_and_lru() {
        let d = std::env::temp_dir().join(format!("embedcache-{}", std::process::id()));
        std::fs::create_dir_all(&d).ok();
        let store = EmbedCacheStore::open(&d);
        assert!(store.load().unwrap().entries.is_empty());
        let mut c = EmbedCache::default();
        c.entries.push((sha256_hex("um"), vec![1.0, 2.0]));
        c.entries.push((sha256_hex("dois"), vec![3.0, 4.0]));
        store.save(&c).unwrap();
        let back = store.load().unwrap();
        assert_eq!(back.entries.len(), 2);
        assert_eq!(back.entries[1].1, vec![3.0, 4.0]);
        // eviction: beyond the cap, cut from the front
        let mut big = EmbedCache::default();
        for i in 0..=EMBED_CACHE_MAX {
            big.entries.push((format!("h{i}"), vec![0.0]));
        }
        big.entries.drain(0..big.entries.len() - EMBED_CACHE_MAX);
        assert_eq!(big.entries.len(), EMBED_CACHE_MAX);
        assert_eq!(big.entries[0].0, "h1"); // h0 was evicted
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn warmup_fail_soft_and_resumable() {
        let d = std::env::temp_dir().join(format!("warmup-{}", std::process::id()));
        std::fs::create_dir_all(&d).ok();
        let store = EmbedCacheStore::open(&d);
        let client = EmbedClient::new("http://127.0.0.1:1", "nomic-embed-text", None).unwrap();
        let texts: Vec<(String, String)> =
            (0..10).map(|i| (format!("c{i}"), format!("texto {i}"))).collect();
        // dead endpoint: zero embedded, nothing pending, cache intact
        let (done, left) = warmup(&client, &store, &texts);
        assert_eq!(done, 0);
        assert_eq!(left, 10);
        assert!(store.load().unwrap().entries.is_empty());
        // the cache already has one vector -> the resumption does not re-embed it
        let mut c = EmbedCache::default();
        c.entries.push((sha256_hex("texto 0"), vec![0.0; 8]));
        store.save(&c).unwrap();
        let (done, left) = warmup(&client, &store, &texts);
        assert_eq!(done, 0);
        assert_eq!(left, 9); // "texto 0" was skipped
        assert_eq!(store.load().unwrap().entries.len(), 1);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn embed_empty_does_not_call() {
        let client = EmbedClient::new("http://127.0.0.1:1", "nomic-embed-text", None).unwrap();
        assert!(client.embed(&[]).is_ok());
        assert!(!client.attempted()); // empty does not even count as an attempt
        // with the dead endpoint: clean failure + the flag gets marked
        assert!(client.embed(&["x"]).is_err());
        assert!(client.attempted());
    }
}
