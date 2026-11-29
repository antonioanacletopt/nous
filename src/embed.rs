/// 6.6 (plano RAG): embeddings locais + cache LRU + breaker proprio.
///
/// - modelo: configuravel no config ([guardrails] embed_model) via
///   Ollama (local, sem nuvem). 7: bge-m3 (multilingue PT-EN — o
///   nomic era centrado em ingles e a distancia semantica PT pergunta
///   vs EN claim ficava baixa, medido 0.40-0.70)
/// - endpoint nativo do Ollama: POST {root}/api/embed
///   (a raiz e o base_url do LLM sem o sufixo /v1)
/// - cache: sha256(texto) -> vetor, persistida em data/embeddings.json
///   (a memoria do bebe muda pouco; re-embedar tudo em cada arranque
///   gastava o CPU a tolo) — teto LRU de EMBED_CACHE_MAX
/// - breaker PROPRIo (independente do Llm): o embed morre sem derrubar
///   o ask (o retrieval faz fallback lexical puro + a flag
///   embed_attempted diz o que o processo fez)
/// - timeout 10s por chamada (a referencia usa 10s; o embed e rapido)
///
/// [A: embedding_service.py, reranker.py — o RRF e o rerank ficam no
/// retrieval.rs, onde os dois rankings se encontram]
use anyhow::{anyhow, Result};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::guardrails::CircuitBreaker;

/// 6.6: dimensao do nomic-embed-text
/// 7: dimensao esperada por modelo (a troca para bge-m3 tornou a
/// dimensao um facto do MODELO, nao da biblioteca). 0 = modelo
/// desconhecido: sem check (o cosine com dimensoes a divergir devolve
/// 0 e o hibrido cai para o lexical — o fail alto so vale quando a
/// dimensao e conhecida).
pub fn expected_dim(model: &str) -> usize {
    match model {
        "nomic-embed-text" => 768,
        "bge-m3" | "bge-m3-cpu" => 1024,
        _ => 0,
    }
}
/// 6.6: teto da cache de embeds. A referencia usa 10000 para o tamanho
/// do SEU grafo — o teto precisa de ser >= a populacao viva, senao o
/// LRU corta vetores de claims vivas a cada ask. Medido: com 17.7k
/// claims vivas e teto 10000, ~43% do grafo fica sem embed; no fuse
/// essas claims vao com sim=0 e uma claim certa com rel lexical 1.5
/// afunda abaixo do orcamento (o g02 perdia a preferencia WSL por isto).
/// 25k cobre o grafo atual (17.8k) com margem de crescimento.
pub const EMBED_CACHE_MAX: usize = 25_000;
/// 6.6: falhas seguidas que abrem o breaker do embed (a referencia usa 3 —
/// o embed e oportunistico: abre mais depressa que o LLM)
pub const EMBED_FAILURE_THRESHOLD: u32 = 3;
/// 6.6: cooldown do breaker do embed (segundos)
pub const EMBED_COOLDOWN_SECS: u64 = 30;
/// 6.6: timeout por chamada (segundos). A referencia usa 10s, mas o
/// reqwest aplica-o a cada CHAMADA (o batch inteiro de claims numa
/// unica chamada): 60+ textos no Ollama local passam dos 10s e o
/// fallback lexical so ficaria ativo por timeout, nao por falha.
/// 60s cobre o batch; o breaker protege contra um Ollama de verdade
/// avariado.
pub const EMBED_TIMEOUT_SECS: u64 = 60;
/// 7: textos por chamada /api/embed (chunking — um batch de 10k texts
/// numa chamada unica passava do timeout e o ask inteiro caia para o
/// lexical por causa de uma avaria transitória)
pub const EMBED_BATCH: usize = 64;
/// 7: teto de claims SEM cache que um ask embute (bounded): o primeiro
/// ask depois da migracao nao paga 10k vetores; o warmup enche a cache
/// sem pressa e os asks seguintes apanham tudo do disco
pub const EMBED_ASK_TOP: usize = 40;

/// sha256 em hex — a chave da cache (o mesmo padrao do doom-loop e do
/// fingerprint de geracao).
pub fn sha256_hex(s: &str) -> String {
    let mut h = Sha256::new();
    h.update(s.as_bytes());
    let d = h.finalize();
    d.iter().map(|b| format!("{b:02x}")).collect()
}

/// 6.6: similaridade cosine (0 dimensoes ou normas nulas -> 0).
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

/// 6.6: parse da resposta do /api/embed — validado (o Ollama devolve
/// envelopes diferentes por versao; o "travamento silencioso" so se
/// apanha com validacao, liçao da fase 5).
pub fn parse_embed_response(
    v: &serde_json::Value,
    n: usize,
    dim: usize,
) -> Result<Vec<Vec<f64>>> {
    let emb = v
        .get("embeddings")
        .and_then(|x| x.as_array())
        .ok_or_else(|| anyhow!("embed: sem 'embeddings' na resposta"))?;
    if emb.len() != n {
        anyhow::bail!("embed: {} vetores para {} textos", emb.len(), n);
    }
    let mut out = Vec::with_capacity(n);
    for e in emb {
        let arr = e
            .as_array()
            .ok_or_else(|| anyhow!("embed: vetor nao e array"))?;
        let v: Vec<f64> = arr
            .iter()
            .map(|x| {
                x.as_f64()
                    .ok_or_else(|| anyhow!("embed: componente nao e numero"))
            })
            .collect::<Result<_>>()?;
        // dimensao errada = modelo errado: falhar alto e mais util do
        // que um cosine com dimensoes a divergir (so se a dimensao do
        // modelo e conhecida — expected_dim != 0)
        if dim != 0 && !v.is_empty() && v.len() != dim {
            anyhow::bail!("embed: dimensao {} (esperado {dim})", v.len());
        }
        out.push(v);
    }
    Ok(out)
}

/// 6.6: o cliente de embeds (o daemon tem UM, partilhado ask/eval/sono).
pub struct EmbedClient {
    client: Client,
    /// raiz do Ollama (sem /v1)
    base: String,
    pub model: String,
    /// 7: dimensao esperada dos vetores (expected_dim do modelo)
    dim: usize,
    breaker: CircuitBreaker,
    /// a flag embed_attempted: o processo TENTOU pelo menos um embed
    /// (sucesso ou falha) — o /v1/stats mostra se a via semantica
    /// esta realmente ativa
    attempted: AtomicBool,
}

impl EmbedClient {
    pub fn new(ollama_root: &str, model: &str) -> Result<Self> {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(EMBED_TIMEOUT_SECS))
            .build()?;
        Ok(Self {
            client,
            base: ollama_root.trim_end_matches('/').to_string(),
            model: model.to_string(),
            dim: expected_dim(model),
            breaker: CircuitBreaker::new(EMBED_FAILURE_THRESHOLD, EMBED_COOLDOWN_SECS),
            attempted: AtomicBool::new(false),
        })
    }

    pub fn breaker(&self) -> &CircuitBreaker {
        &self.breaker
    }

    /// a flag embed_attempted (o /v1/stats)
    pub fn attempted(&self) -> bool {
        self.attempted.load(Ordering::Relaxed)
    }

    /// 6.6: embedar uma lista de textos. 7: em CHUNKS de EMBED_BATCH
    /// (uma falha no meio nao arrasta o lote inteiro: o caller decide
    /// se tolera o parcial — o warmup tolera, o ask da pergunta nao).
    /// O breaker e proprio: aberto -> fail fast sem gastar o timeout.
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
            let resp = self
                .client
                .post(format!("{}/api/embed", self.base))
                .json(&body)
                .send();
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

/// 6.6: a cache persistida (sha256 -> vetor). O daemon e o unico
/// escritor; o formato e uma lista [hash, vetor] em ordem de insercao
/// (a evicao LRU corta pela frente).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct EmbedCache {
    #[serde(default)]
    pub entries: Vec<(String, Vec<f64>)>,
}

/// O ficheiro da cache (o daemon e o unico escritor, como o core e a
/// entities — o struct serializado nao guarda o path)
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
        std::fs::write(
            &self.path,
            serde_json::to_string(c).map_err(|e| anyhow!("embeddings.json: {e}"))?,
        )?;
        Ok(())
    }
}

/// 6.6: o dado do retrieval hibrido: a embed da pergunta + as embeds
/// das claims (id -> vetor). Sem este dado o retrieval e lexical puro.
#[derive(Clone)]
pub struct HybridData {
    pub qemb: Vec<f64>,
    pub cemb: HashMap<String, Vec<f64>>,
    pub now: i64,
}

/// 6.6: construir o HybridData: cache primeiro, Ollama so no que falta
/// (batch). Falha -> Err (o caller faz fallback lexical; a cache fica
/// como estava). `texts`: (claim_id, texto) — quem chama decide o
/// texto (o mesmo hay do scoring lexical: a comparacao e coerente).
pub fn build_hybrid(
    client: &EmbedClient,
    store: &EmbedCacheStore,
    question: &str,
    texts: &[(String, String)],
) -> Result<HybridData> {
    let mut cache = store.load()?;
    // chaves OWNED (String): o mapa tem de sobreviver ao extend/drain
    // do cache sem manter emprestimos dele
    let mut by_hash: HashMap<String, Vec<f64>> =
        HashMap::with_capacity(cache.entries.len());
    for (h, v) in &cache.entries {
        by_hash.insert(h.clone(), v.clone());
    }
    let mut new_entries: Vec<(String, Vec<f64>)> = Vec::new();
    // a pergunta (1 texto)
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
    // as claims (tudo o que falta, BOUNDED 7): um ask nunca embute
    // mais de EMBED_ASK_TOP claims sem cache — com as 10k claims da
    // migracao, o primeiro ask nao pode depender do Ollama estar livre
    // minutos. O que falta a cache e o mais recente (a ordem de texts
    // e a do list_claims: event_time DESC); o warmup enche o resto.
    // Fail-soft: um chunk a falhar NAO derruba o hibrido — o que ja
    // subiu fica na cache e o ranking semantico cobre o embutido.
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
        // LRU: cortar pela frente (as mais antigas)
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

/// 7: encher a cache com os embeds do grafo (warmup a fundo). Corre
/// em fio proprio no daemon (POST /v1/embed-warm) e caminha os textos
/// por ordens de EMBED_BATCH: o que ja esta na cache salta (retomada
/// deterministica — re-correr nao re-embute), o que falta embute em
/// chunks com pausa curta entre eles (o Ollama partilha a maquina com
/// o kernel 8B). Fail-soft: uma falha para o passeio e devolve o que
/// ja subiu; a cache no disco fica como estava no ultimo save.
/// Devolve (embutidos, pendentes).
pub fn warmup(
    client: &EmbedClient,
    store: &EmbedCacheStore,
    texts: &[(String, String)],
) -> (usize, usize) {
    let mut cache = match store.load() {
        Ok(c) => c,
        Err(_) => EmbedCache::default(),
    };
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
        // teto LRU + save periodico (8 chunks): o ficheiro chega aos
        // ~25MB com 10k vetores — reescreve-lo a cada batch era I/O
        // para nada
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
    fn sha256_hex_e_estavel() {
        assert_eq!(sha256_hex("a").len(), 64);
        assert_eq!(sha256_hex("a"), sha256_hex("a"));
        assert_ne!(sha256_hex("a"), sha256_hex("b"));
    }

    #[test]
    fn cosine_casos_base() {
        assert!((cosine(&[1.0, 0.0], &[1.0, 0.0]) - 1.0).abs() < 1e-9);
        assert!(cosine(&[1.0, 0.0], &[0.0, 1.0]).abs() < 1e-9);
        assert!((cosine(&[1.0, 0.0], &[-1.0, 0.0]) + 1.0).abs() < 1e-9);
        // dimensoes diferentes ou vazias -> 0 (nunca panics)
        assert_eq!(cosine(&[], &[]), 0.0);
        assert_eq!(cosine(&[1.0], &[1.0, 2.0]), 0.0);
        assert_eq!(cosine(&[0.0, 0.0], &[1.0, 1.0]), 0.0);
    }

    #[test]
    fn parse_valida_o_envelope() {
        // vetores na dimensao declarada (8) para passar na validacao
        let a: Vec<f64> = (0..8).map(|i| i as f64 * 0.001).collect();
        let b: Vec<f64> = (0..8).map(|i| 1.0 + i as f64 * 0.001).collect();
        let ok = serde_json::json!({"embeddings": [a.clone(), b.clone()]});
        let v = parse_embed_response(&ok, 2, 8).unwrap();
        assert_eq!(v.len(), 2);
        assert_eq!(v[1], b);
        // numero de vetores != numero de textos -> erro
        assert!(parse_embed_response(&ok, 3, 8).is_err());
        // sem 'embeddings' -> erro (o envelope malformado da fase 5)
        assert!(parse_embed_response(&serde_json::json!({}), 1, 8).is_err());
        // componente nao numerico -> erro
        let mut bad: Vec<serde_json::Value> = a.iter().map(|x| serde_json::json!(x)).collect();
        bad.push(serde_json::json!("x"));
        assert!(parse_embed_response(&serde_json::json!({"embeddings": [bad]}), 1, 8).is_err());
        // dimensao errada = modelo errado -> erro
        let wrong = serde_json::json!({"embeddings": [[1.0, 2.0]]});
        assert!(parse_embed_response(&wrong, 1, 8).is_err());
        // dimensao desconhecida (0) -> sem check de dimensao
        let unknown = serde_json::json!({"embeddings": [[1.0, 2.0]]});
        assert!(parse_embed_response(&unknown, 1, 0).is_ok());
    }

    #[test]
    fn expected_dim_por_modelo() {
        assert_eq!(expected_dim("nomic-embed-text"), 768);
        assert_eq!(expected_dim("bge-m3"), 1024);
        assert_eq!(expected_dim("modelo-qualquer"), 0);
    }

    #[test]
    fn cache_roundtrip_e_lru() {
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
        // evicao: alem do teto corta pela frente
        let mut big = EmbedCache::default();
        for i in 0..=EMBED_CACHE_MAX {
            big.entries.push((format!("h{i}"), vec![0.0]));
        }
        big.entries.drain(0..big.entries.len() - EMBED_CACHE_MAX);
        assert_eq!(big.entries.len(), EMBED_CACHE_MAX);
        assert_eq!(big.entries[0].0, "h1"); // o h0 foi evicado
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn warmup_fail_soft_e_retomavel() {
        let d = std::env::temp_dir().join(format!("warmup-{}", std::process::id()));
        std::fs::create_dir_all(&d).ok();
        let store = EmbedCacheStore::open(&d);
        let client = EmbedClient::new("http://127.0.0.1:1", "nomic-embed-text").unwrap();
        let texts: Vec<(String, String)> =
            (0..10).map(|i| (format!("c{i}"), format!("texto {i}"))).collect();
        // endpoint morto: zero embutidos, nada pendurado, cache intacta
        let (done, left) = warmup(&client, &store, &texts);
        assert_eq!(done, 0);
        assert_eq!(left, 10);
        assert!(store.load().unwrap().entries.is_empty());
        // a cache ja tem um vetor -> a retomada nao o re-embute
        let mut c = EmbedCache::default();
        c.entries.push((sha256_hex("texto 0"), vec![0.0; 8]));
        store.save(&c).unwrap();
        let (done, left) = warmup(&client, &store, &texts);
        assert_eq!(done, 0);
        assert_eq!(left, 9); // o "texto 0" saltou
        assert_eq!(store.load().unwrap().entries.len(), 1);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn embed_vazio_nao_chama() {
        let client = EmbedClient::new("http://127.0.0.1:1", "nomic-embed-text").unwrap();
        assert!(client.embed(&[]).is_ok());
        assert!(!client.attempted()); // vazio nem conta como tentativa
        // com o endpoint morto: falha limpa + a flag fica marcada
        assert!(client.embed(&["x"]).is_err());
        assert!(client.attempted());
    }
}
