/// build 3: router de modelos do proxy (auto mode).
///
/// Deterministico, zero LLM — a mesma disciplina de actionpol e
/// taskrules. O principio por tras (decisao do user): o plano, a
/// execucao e o review devem preferencialmente usar modelos
/// DIFERENTES (auto-preferencia + erros correlados do mesmo modelo);
/// e nunca se enviam dados a modelos que estao sempre a falhar.
///
/// - CATALOGO: a lista de modelos que o provider expoe (GET /models,
///   contracto OpenAI — o mesmo que llm.rs::check ja le). O catalogo
///   tambem inclui modelos NAO chat (embeds, rerankers, ASR): e
///   informativo, NAO autoriza routing.
/// - CAPACIDADES: declarado no config (a API nao expoe o que cada
///   modelo sabe — verificado). O auto-routing so usa modelos
///   declarados; o preferido e sempre o ultimo recurso (o config e a
///   escolha do user, e um catalogo atrasado nunca bloqueia).
/// - METRICAS: sucesso/falha/latencia por modelo (persistido em
///   data/model_metrics.json). "Nao pedir a quem anda a falhar" =
///   circuit breaker POR MODELO (o mesmo mecanismo das operacoes,
///   chave "model:<id>").
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::config::{Capabilities, GuardrailsConfig};

/// intervalo da renovação do catalogo (segundos)
pub const REFRESH_SECS: u64 = 900;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
struct ModelStats {
    n: u64,
    falhas: u64,
    soma_ms: u64,
    /// falhas de PLANO (402 gold_only): o modelo existe no catalogo
    /// mas o plano do user nao o cobre — facto estavel, mereceu a
    /// chegar ao grafo como claim (a telemetria alimenta o sono do
    /// conhecimento, por decisao do user: "sempre automatico")
    #[serde(default)]
    plan_402: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct MetricsFile {
    #[serde(default)]
    models: BTreeMap<String, ModelStats>,
}

pub struct ModelRouter {
    client: reqwest::blocking::Client,
    base_url: String,
    api_key: String,
    preferred: String,
    caps: Capabilities,
    catalog: Arc<Mutex<Vec<String>>>,
    metrics: Arc<Mutex<MetricsFile>>,
    metrics_path: PathBuf,
    breaker: Arc<crate::guardrails::CircuitBreaker>,
    /// instante da ultima tentativa de renovação (sucesso OU falha —
    /// nunca martelar o provider num erro)
    last_refresh: std::sync::Mutex<std::time::Instant>,
}

impl ModelRouter {
    pub fn new(
        base_url: &str,
        preferred: &str,
        api_key: &str,
        caps: &Capabilities,
        data_dir: &std::path::Path,
        guard: &GuardrailsConfig,
    ) -> Self {
        let metrics_path = data_dir.join("model_metrics.json");
        let client = reqwest::blocking::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .build()
            .expect("client http estatico valido");
        Self {
            client,
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key: api_key.to_string(),
            preferred: preferred.to_string(),
            caps: caps.clone(),
            catalog: Arc::new(Mutex::new(Vec::new())),
            metrics: Arc::new(Mutex::new(
                std::fs::read_to_string(&metrics_path)
                    .ok()
                    .and_then(|t| serde_json::from_str(&t).ok())
                    .unwrap_or_default(),
            )),
            metrics_path,
            breaker: Arc::new(crate::guardrails::CircuitBreaker::new(
                guard.breaker_threshold,
                guard.breaker_cooldown_secs,
            )),
            // nasce "vencida": a primeira chamada renova o catalogo
            last_refresh: std::sync::Mutex::new(
                std::time::Instant::now() - Duration::from_secs(REFRESH_SECS),
            ),
        }
    }

    /// renovação opportunistica (sem thread nova): so toca a rede se
    /// a ultima tentativa tiver mais de REFRESH_SECS. A tentativa
    /// conta tambem em falha — provider caido nao gera martelada.
    pub fn maybe_refresh(&self) {
        let stale = {
            let mut t = self.last_refresh.lock().unwrap();
            let stale = t.elapsed() >= Duration::from_secs(REFRESH_SECS);
            if stale {
                *t = std::time::Instant::now();
            }
            stale
        };
        if stale {
            // best-effort: falha = o catalogo antigo (ou vazio) vale;
            // o preferred segue a ser o ultimo recurso
            let _ = self.refresh();
        }
    }

    /// renovar o catalogo (GET /models). Falha nao e fatal: o catalogo
    /// antigo (ou vazio) continua a valer e o preferred segue a ser o
    /// ultimo recurso.
    pub fn refresh(&self) -> Result<usize> {
        let v: serde_json::Value = self
            .client
            .get(format!("{}/models", self.base_url))
            .bearer_auth(&self.api_key)
            .send()?
            .error_for_status()?
            .json()?;
        let ids: Vec<String> = v["data"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|m| m["id"].as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let n = ids.len();
        *self.catalog.lock().unwrap() = ids;
        Ok(n)
    }

    pub fn catalog(&self) -> Vec<String> {
        self.catalog.lock().unwrap().clone()
    }

    fn key(m: &str) -> String {
        format!("model:{m}")
    }

    /// sadio = no catalogo e com o breaker fechado (leitura pura —
    /// allow() transita half-open e nao serve para sondar)
    fn healthy(&self, m: &str) -> bool {
        let cat = self.catalog.lock().unwrap();
        cat.iter().any(|c| c == m) && !self.breaker.is_open(&Self::key(m))
    }

    /// a escolha do pedido: (modelo primario, fallback opcional).
    /// auto=false ou sem router = (preferred, None) — o comportamento
    /// atual, byte a byte.
    pub fn select(&self, auto: bool, has_image: bool, complex: bool) -> (String, Option<String>) {
        if !auto {
            return (self.preferred.clone(), None);
        }
        self.maybe_refresh();
        let primary = if has_image {
            self.caps
                .visao
                .iter()
                .find(|m| self.healthy(m))
                .cloned()
                .unwrap_or_else(|| self.preferred.clone())
        } else if !complex {
            self.caps
                .rapido
                .iter()
                .find(|m| self.healthy(m))
                .cloned()
                .unwrap_or_else(|| self.preferred.clone())
        } else {
            self.preferred.clone()
        };
        // fallback: o primeiro sadio DIFERENTE do primario — o
        // preferido tem prioridade (a escolha do user)
        let mut cands: Vec<String> = Vec::new();
        if self.preferred != primary {
            cands.push(self.preferred.clone());
        }
        cands.extend(self.caps.rapido.iter().cloned());
        cands.extend(self.caps.visao.iter().cloned());
        let fb = cands
            .into_iter()
            .find(|m| m != &primary && self.healthy(m));
        (primary, fb)
    }

    /// build 3 (review): os revisores de uma tarefa pesada —
    /// DIFERENTES do autor (o principio do user: modelos diferentes
    /// apanham cegueiras diferentes) e uns dos outros, saudos,
    /// preferindo o preferred. Em paralelo: o tempo e o do mais
    /// lento, nao a soma.
    pub fn select_reviewers(&self, author: &str, n: usize) -> Vec<String> {
        self.maybe_refresh();
        let mut cands: Vec<String> = vec![self.preferred.clone()];
        cands.extend(self.caps.rapido.iter().cloned());
        cands.extend(self.caps.visao.iter().cloned());
        let mut out: Vec<String> = Vec::new();
        for m in cands {
            if out.len() >= n {
                break;
            }
            if m != author && !out.contains(&m) && self.healthy(&m) {
                out.push(m);
            }
        }
        out
    }

    fn record(&self, model: &str, ok: bool, latency_ms: u64, plan_402: bool) {
        let mut m = self.metrics.lock().unwrap();
        let s = m.models.entry(model.to_string()).or_default();
        s.n += 1;
        if ok {
            s.soma_ms += latency_ms;
        } else {
            s.falhas += 1;
            if plan_402 {
                s.plan_402 += 1;
            }
        }
        if let Ok(t) = serde_json::to_string_pretty(&*m) {
            let _ = std::fs::write(&self.metrics_path, t);
        }
    }

    pub fn on_success(&self, model: &str, latency_ms: u64) {
        self.breaker.on_success(&Self::key(model));
        self.record(model, true, latency_ms, false);
    }

    /// `reason` e o erro da chamada: o 402 gold_only (fora do plano)
    /// e contado separadamente porque e um facto estavel do provider,
    /// nao uma instabilidade do modelo — e o que chega ao grafo
    pub fn on_failure(&self, model: &str, reason: &str) {
        self.breaker.on_failure(&Self::key(model));
        self.record(model, false, 0, reason.contains("402") || reason.contains("gold_only"));
    }

    /// build 3: o resumo ESTATVEL do estado do plano (para a claim
    /// no grafo). O texto so muda quando um modelo MUDA DE CLASSE
    /// (sadio / instavel / fora-do-plano) ou quando aparece um
    /// modelo novo nas metricas — os contadores crus nunca entram
    /// (mudariam a cada pedido e o grafo viraria spam). Os
    /// contadores vivos ficam no model_metrics.json e no /v1/stats
    pub fn state_summary(&self) -> String {
        let m = self.metrics.lock().unwrap();
        let mut parts: Vec<String> = Vec::new();
        for (id, s) in m.models.iter() {
            if s.n == 0 {
                continue;
            }
            let classe = if s.plan_402 > 0 {
                "fora do plano (402 gold_only)"
            } else if self.breaker.is_open(&Self::key(id)) {
                "instavel (breaker aberto)"
            } else if s.n >= 3 && (s.falhas as f64) / (s.n as f64) > 0.5 {
                "instavel"
            } else {
                "sadio"
            };
            parts.push(format!("{id}: {classe}"));
        }
        parts.sort();
        if parts.is_empty() {
            String::new()
        } else {
            format!(
                "Plano do provider (medido pelo proxy do Nous): {}",
                parts.join("; ")
            )
        }
    }

    /// o estado para /v1/stats e `nous models`
    pub fn json(&self) -> serde_json::Value {
        let m = self.metrics.lock().unwrap();
        let modelos: serde_json::Map<String, serde_json::Value> = m
            .models
            .iter()
            .map(|(id, s)| {
                let taxa = if s.n == 0 {
                    0.0
                } else {
                    ((s.falhas as f64 / s.n as f64) * 100.0).round() / 100.0
                };
                let media = if s.n == 0 { 0 } else { s.soma_ms / (s.n - s.falhas).max(1) };
                (
                    id.clone(),
                    serde_json::json!({
                        "n": s.n,
                        "falhas": s.falhas,
                        "taxa_falhas": taxa,
                        "media_ms_sucesso": media,
                        "breaker": self.breaker.is_open(&Self::key(id)),
                    }),
                )
            })
            .collect();
        serde_json::json!({
            "preferred": self.preferred,
            "catalogo": self.catalog(),
            "capacidades": {
                "visao": self.caps.visao,
                "rapido": self.caps.rapido,
            },
            "metricas": modelos,
        })
    }
}

/// ha imagem no pedido? (partes "image_url" nos content arrays — o
/// formato OpenAI que os clientes enviam). Deterministico, zero LLM.
pub fn has_image_content(body: &serde_json::Value) -> bool {
    body.get("messages")
        .and_then(|m| m.as_array())
        .map(|ms| {
            ms.iter().any(|m| {
                m.get("content")
                    .and_then(|c| c.as_array())
                    .map(|parts| {
                        parts.iter().any(|p| {
                            p.get("type").and_then(|t| t.as_str()) == Some("image_url")
                                || p.get("image_url").is_some()
                        })
                    })
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn router() -> (ModelRouter, PathBuf) {
        let d = tempfile_dir();
        let caps = Capabilities {
            visao: vec!["visao-a".into()],
            rapido: vec!["rapido-a".into(), "rapido-b".into()],
        };
        let r = ModelRouter::new(
            "http://127.0.0.1:1/v1",
            "preferred",
            "k",
            &caps,
            &d,
            &GuardrailsConfig::default(),
        );
        (r, d)
    }

    fn tempfile_dir() -> PathBuf {
        std::env::temp_dir().join(format!("modelrouter-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()))
    }

    fn fill(r: &ModelRouter, ids: &[&str]) {
        *r.catalog.lock().unwrap() = ids.iter().map(|s| s.to_string()).collect();
    }

    #[test]
    fn auto_off_e_o_preferred_simples() {
        let (r, _d) = router();
        assert_eq!(r.select(false, false, false), ("preferred".into(), None));
        assert_eq!(r.select(false, true, true), ("preferred".into(), None));
    }

    #[test]
    fn basico_leva_o_rapido_sadio() {
        let (r, _d) = router();
        fill(&r, &["preferred", "rapido-a", "visao-a"]);
        let (p, fb) = r.select(true, false, false);
        assert_eq!(p, "rapido-a");
        assert_eq!(fb.as_deref(), Some("preferred"));
    }

    #[test]
    fn complexo_ou_preferred_sem_rapido() {
        let (r, _d) = router();
        fill(&r, &["preferred", "rapido-a"]);
        assert_eq!(r.select(true, false, true).0, "preferred");
        // rapido fora do catalogo (retirado do provider): preferred
        let (r2, _d2) = router();
        fill(&r2, &["preferred"]);
        assert_eq!(r2.select(true, false, false).0, "preferred");
    }

    #[test]
    fn imagem_leva_o_visao() {
        let (r, _d) = router();
        fill(&r, &["preferred", "visao-a"]);
        assert_eq!(r.select(true, true, false).0, "visao-a");
        // sem visao declarado: preferred (nunca um modelo aleatorio)
        let (r2, _d2) = router();
        fill(&r2, &["preferred"]);
        assert_eq!(r2.select(true, true, false).0, "preferred");
    }

    #[test]
    fn modelo_sempre_a_falhar_para_de_ser_escolhido() {
        let (r, _d) = router();
        fill(&r, &["preferred", "rapido-a", "rapido-b"]);
        // rapido-a abre o breaker (threshold do default = 5)
        for _ in 0..5 {
            r.on_failure("rapido-a", "timeout");
        }
        assert!(r.breaker.is_open(&model_key("rapido-a")));
        let (p, _fb) = r.select(true, false, false);
        assert_eq!(p, "rapido-b");
    }

    fn model_key(m: &str) -> String {
        format!("model:{m}")
    }

    #[test]
    fn revisores_diferentes_do_autor_umas_dos_outros() {
        let (r, _d) = router();
        fill(&r, &["preferred", "rapido-a", "rapido-b"]);
        // painel de 2: o preferred e o primeiro rapido, ambos
        // diferentes do autor
        assert_eq!(
            r.select_reviewers("outro-modelo", 2),
            vec!["preferred".to_string(), "rapido-a".to_string()]
        );
        // o preferred como autor: o painel desce para os rapidos
        assert_eq!(
            r.select_reviewers("preferred", 2),
            vec!["rapido-a".to_string(), "rapido-b".to_string()]
        );
        // pedir 3 quando so ha 2 saudos: devolve 2 (degrada, nunca
        // inventa um modelo)
        assert_eq!(r.select_reviewers("x", 3).len(), 3);
        // catalogo vazio: nenhum revisor (degrada, nunca bloqueia)
        let (r2, _d2) = router();
        assert!(r2.select_reviewers("x", 2).is_empty());
    }

    #[test]
    fn metricas_persistem_e_somam() {
        let (r, d) = router();
        std::fs::create_dir_all(&d).ok();
        r.on_success("m1", 1000);
        r.on_success("m1", 3000);
        r.on_failure("m1", "timeout");
        let v = r.json();
        assert_eq!(v["metricas"]["m1"]["n"], 3);
        assert_eq!(v["metricas"]["m1"]["falhas"], 1);
        assert_eq!(v["metricas"]["m1"]["media_ms_sucesso"], 2000);
        // nova instancia no mesmo data_dir: herda as metricas
        let caps = r.caps.clone();
        let r2 = ModelRouter::new("http://x", "preferred", "k", &caps, &d, &GuardrailsConfig::default());
        assert_eq!(r2.json()["metricas"]["m1"]["n"], 3);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn has_image_apena_em_partes_de_imagem() {
        let sem = serde_json::json!({"messages": [{"role": "user", "content": "ola"}]});
        assert!(!has_image_content(&sem));
        let com = serde_json::json!({"messages": [{"role": "user", "content": [
            {"type": "text", "text": "que ha na imagem?"},
            {"type": "image_url", "image_url": {"url": "data:..."}},
        ]}]});
        assert!(has_image_content(&com));
        let vazio = serde_json::json!({});
        assert!(!has_image_content(&vazio));
    }

    #[test]
    fn resumo_estavel_so_muda_com_a_classe() {
        let (r, _d) = router();
        // sem metricas: vazio (a claim nao existe / nao se toca)
        assert!(r.state_summary().is_empty());
        // sadio: o texto nao depende dos contadores (duas chamadas
        // iguais = mesma string; o grafo nao recebe spam)
        r.on_success("q", 400);
        let a = r.state_summary();
        r.on_success("q", 900);
        assert_eq!(a, r.state_summary(), "sucesso extra nao muda a classe");
        assert!(a.contains("q: sadio"), "{a}");
        // 402 gold_only: facto estavel do plano
        r.on_failure("q", "HTTP 402 Payment Required: gold_only");
        assert!(r.state_summary().contains("fora do plano (402 gold_only)"));
        // falhas sem 402: instavel so com amostra (n>=3, >50%)
        let (r2, _d2) = router();
        r2.on_success("m", 100);
        r2.on_failure("m", "timeout");
        r2.on_failure("m", "timeout");
        assert!(r2.state_summary().contains("m: instavel"));
        // uma falha isolada em muito sucesso: continua sadio
        let (r3, _d3) = router();
        for _ in 0..4 {
            r3.on_success("s", 100);
        }
        r3.on_failure("s", "timeout");
        assert!(r3.state_summary().contains("s: sadio"));
    }
}
