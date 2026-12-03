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

/// build 5.4: descoberta empirica de visao. O GET /models nao expoe
/// capacidades (medido: so id e nome), por isso a lista de modelos
/// que aceitam imagens e MEDIDA: uma sonda de imagem minima por
/// modelo. Bounded (PROBE_LIMIT por rodada) e com cooldown — o
/// catalogo nao muda de dia para dia. O resultado persiste em
/// model_vision.json (sobrevive ao restart; o config visao=[] = auto,
/// visao nao vazio = override do user, como acordado)
pub const VISION_COOLDOWN_SECS: i64 = 6 * 3600;
/// sem nenhum modelo encontrado a janela e mais curta (o catalogo
/// pode ter novos modelos; 1h e a paciencia maxima)
pub const VISION_EMPTY_SECS: i64 = 3600;
/// teto de sondas por rodada de descoberta
pub const PROBE_LIMIT: usize = 8;
/// a sonda: um PNG de 1x1 pixel (o minimo que e imagem)
const PROBE_PNG_B64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VisionCache {
    /// modelos MEDIDOS por aceitarem a sonda de imagem
    #[serde(default)]
    pub visao: Vec<String>,
    /// ts da ultima rodada de descoberta (0 = nunca)
    #[serde(default)]
    pub last_probe: i64,
}

/// build 5.4: deve rodar a descoberta? (funcao pura — o relogio
/// entra por parametro, testavel sem tempo real)
pub fn needs_discovery(agora: i64, cache: &VisionCache) -> bool {
    if cache.last_probe == 0 {
        return true;
    }
    let janela = if cache.visao.is_empty() {
        VISION_EMPTY_SECS
    } else {
        VISION_COOLDOWN_SECS
    };
    agora.saturating_sub(cache.last_probe) >= janela
}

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
    /// build 5.4: capacidades MEDIDAS (descoberta empirica de visao)
    vision: Arc<Mutex<VisionCache>>,
    vision_path: PathBuf,
    breaker: Arc<crate::guardrails::CircuitBreaker>,
    /// instante da ultima tentativa de renovação (sucesso OU falha —
    /// nunca martelar o provider num erro)
    /// 5.11 (C7): None = ainda nao refreshou ("nasce vencido").
    /// NAO fazer `Instant::now() - REFRESH_SECS` para isso: no
    /// Windows o epoch do Instant e o boot do sistema, e um
    /// reboot recente (uptime < REFRESH_SECS) daria overflow
    /// (panico no arranque do daemon — MEDIDO no reboot de
    /// 2026-12-02)
    last_refresh: std::sync::Mutex<Option<std::time::Instant>>,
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
        let vision_path = data_dir.join("model_vision.json");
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
            vision: Arc::new(Mutex::new(
                std::fs::read_to_string(&vision_path)
                    .ok()
                    .and_then(|t| serde_json::from_str(&t).ok())
                    .unwrap_or_default(),
            )),
            vision_path,
            breaker: Arc::new(crate::guardrails::CircuitBreaker::new(
                guard.breaker_threshold,
                guard.breaker_cooldown_secs,
            )),
            // nasce "vencida" (None): a primeira chamada renova o
            // catalogo (o C7 do 5.11: sem o overflow do reboot)
            last_refresh: std::sync::Mutex::new(None),
        }
    }

    /// renovação opportunistica (sem thread nova): so toca a rede se
    /// a ultima tentativa tiver mais de REFRESH_SECS. A tentativa
    /// conta tambem em falha — provider caido nao gera martelada.
    pub fn maybe_refresh(&self) {
        let stale = {
            let mut t = self.last_refresh.lock().unwrap();
            // None (ainda nao refreshou) = vencido
            let stale = match *t {
                None => true,
                Some(i) => i.elapsed() >= Duration::from_secs(REFRESH_SECS),
            };
            if stale {
                *t = Some(std::time::Instant::now());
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

    /// build 5.4: a leitura da cache empirica (para o /v1/stats e a
    /// claim de telemetria)
    pub fn vision_cache(&self) -> VisionCache {
        self.vision.lock().unwrap().clone()
    }

    /// so para os testes de outros modulos (a escrita real e so da
    /// descoberta)
    #[cfg(test)]
    pub fn set_vision(&self, v: Vec<String>) {
        self.vision.lock().unwrap().visao = v;
    }

    fn call(&self, body: &serde_json::Value) -> Result<serde_json::Value> {
        let resp = self
            .client
            .post(format!("{}/chat/completions", self.base_url))
            .bearer_auth(&self.api_key)
            .json(body)
            .send()?;
        let status = resp.status();
        let text = resp.text()?;
        if !status.is_success() {
            anyhow::bail!(
                "HTTP {status}: {}",
                text.chars().take(200).collect::<String>()
            );
        }
        serde_json::from_str(&text)
            .map_err(|e| anyhow::anyhow!("JSON invalido: {e}"))
    }

    /// build 5.4: a sonda de visao — uma imagem minima (1x1) para o
    /// modelo. Aceitou = facto MEDIDO (o catalogo nao diz). Telemetria
    /// justa: sucesso conta como qualquer chamada; falha de visao NAO
    /// e falha do modelo (o "nao suporta imagem" e o comportamento
    /// correto de um modelo de texto) — so o 402 conta, como facto
    /// estavel do plano
    pub fn probe_model(&self, model: &str) -> (bool, String) {
        let body = serde_json::json!({
            "model": model,
            "stream": false,
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": "ok"},
                    {"type": "image_url", "image_url": {
                        "url": format!("data:image/png;base64,{PROBE_PNG_B64}")
                    }}
                ]
            }]
        });
        let t0 = std::time::Instant::now();
        match self.call(&body) {
            Ok(_) => {
                self.on_success(model, t0.elapsed().as_millis() as u64);
                (true, String::new())
            }
            Err(e) => {
                let msg = e.to_string();
                if msg.contains("402") || msg.contains("gold_only") {
                    self.record(model, false, 0, true);
                }
                (false, msg.chars().take(120).collect())
            }
        }
    }

    /// build 5.4: a descoberta empirica (design do user, aprovado):
    /// o preferred rejeitou a imagem -> sonda o catalogo, bounded,
    /// na ordem do provider. Nunca sonda o preferred (se estamos
    /// aqui, ele acabou de rejeitar) nem modelos ja provados. O
    /// resultado junta-se aos conhecidos e persiste; a rodada inteira
    /// fica com o carimbo no cooldown
    pub fn discover_vision(&self) -> (Vec<String>, bool) {
        let agora = crate::raw::now_ts();
        let cache = self.vision.lock().unwrap().clone();
        if !needs_discovery(agora, &cache) {
            return (cache.visao, false);
        }
        let _ = self.refresh();
        let cat = self.catalog();
        let conhecidos: std::collections::BTreeSet<&str> =
            cache.visao.iter().map(String::as_str).collect();
        // os declarados no config ja sao a escolha do user: nao
        // gastam uma sonda
        let declarados: std::collections::BTreeSet<&str> =
            self.caps.visao.iter().map(String::as_str).collect();
        let candidatos: Vec<String> = cat
            .into_iter()
            .filter(|m| m != &self.preferred)
            .filter(|m| !conhecidos.contains(m.as_str()))
            .filter(|m| !declarados.contains(m.as_str()))
            .take(PROBE_LIMIT)
            .collect();
        // as falhas de sonda por modelo ficam nas metricas (402
        // contado; o resto nao e falha do modelo — ver probe_model);
        // o daemon da o log da rodada inteira
        let mut achados: Vec<String> = Vec::new();
        for m in &candidatos {
            let (ok, _det) = self.probe_model(m);
            if ok {
                achados.push(m.clone());
            }
        }
        let mut visao = cache.visao;
        for a in &achados {
            if !visao.contains(a) {
                visao.push(a.clone());
            }
        }
        let novo = VisionCache {
            visao: visao.clone(),
            last_probe: agora,
        };
        if let Ok(t) = serde_json::to_string_pretty(&novo) {
            let _ = std::fs::create_dir_all(
                self.vision_path.parent().unwrap_or(std::path::Path::new(".")),
            );
            let _ = std::fs::write(&self.vision_path, t);
        }
        *self.vision.lock().unwrap() = novo;
        (visao, true)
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

    /// build 5.4: quem entende imagens — os declarados no config
    /// primeiro (a escolha do user manda), depois os MEDIDOS (a
    /// descoberta empirica; sem config = o preferred decide, por
    /// experiencia do user com o modelo diario)
    pub fn vision_candidates(&self, preferred: &str) -> Vec<String> {
        if !self.caps.visao.is_empty() {
            return self.caps.visao.clone();
        }
        let mut out = vec![preferred.to_string()];
        for m in self.vision.lock().unwrap().visao.iter() {
            if !out.contains(m) {
                out.push(m.clone());
            }
        }
        out
    }

    /// build 5.8: quem sabe tool calling — os declarados no config
    /// primeiro (a escolha do user manda); vazio = so o preferred
    /// (o mesmo criterio do visao: sem declaracao, o modelo diario
    /// decide). MEDIDO no 5.8: o Mistral-Small-24B (vLLM) devolve
    /// 400 a "auto" tool choice (sem --enable-auto-tool-choice) —
    /// enviar tools a quem nao suporta gasta a chamada e abre o
    /// fallback a cada saudacao
    pub fn tools_capable(&self, model: &str) -> bool {
        if self.caps.tools.is_empty() {
            return model == &self.preferred;
        }
        self.caps.tools.iter().any(|t| t == model)
    }

    /// build 5.8: o primeiro modelo SAUDIO com a capacidade
    /// "tools" (declarados primeiro, depois o preferred). None se
    /// nenhum sadio a tem (fail-soft: a rota segue sem tools e o
    /// modelo responde sem o loop de agem)
    pub fn first_tools_healthy(&self) -> Option<String> {
        let decl = self.caps.tools.iter().find(|m| self.healthy(m));
        if let Some(m) = decl {
            return Some(m.to_string());
        }
        if self.healthy(&self.preferred) {
            Some(self.preferred.clone())
        } else {
            None
        }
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
            self.vision_candidates(&self.preferred)
                .into_iter()
                .find(|m| self.healthy(m))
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
        cands.extend(self.vision.lock().unwrap().visao.iter().cloned());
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
        let vc = self.vision_cache();
        serde_json::json!({
            "preferred": self.preferred,
            "catalogo": self.catalog(),
            "capacidades": {
                "visao": self.caps.visao,
                // build 5.4: as duas fontes lado a lado (o user ve
                // o que e declaracao e o que e medicao)
                "visao_empirica": vc.visao,
                "ultima_sonda": vc.last_probe,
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
            tools: vec![],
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

    // 5.11 (C7): regresso do bug do reboot MEDIDO em 2026-12-02 —
    // o "nasce vencido" era `Instant::now() - REFRESH_SECS`: no
    // Windows o epoch do Instant e o boot do sistema, entao com
    // uptime < REFRESH_SECS o constructor panicoava (overflow) e o
    // daemon morria antes de logar (o auto-arranque no logon
    // parecia "nao funcionar"). Com Option, None = vencido: o
    // constructor nunca subtrai e a primeira maybe_refresh vai a
    // rede (endpoint morto do helper = best-effort, nao fatal)
    #[test]
    fn nasce_vencido_sem_overflow_do_uptime() {
        let (r, _d) = router();
        assert!(
            r.last_refresh.lock().unwrap().is_none(),
            "nasce vencido (None), nunca uma subtracao de Instant"
        );
        r.maybe_refresh();
        assert!(
            r.last_refresh.lock().unwrap().is_some(),
            "a primeira refresh marca o instante (e nao falha em \
ponto morto do endpoint)"
        );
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

    // ===== build 5.4: visao (descoberta empirica) =====

    /// router com config vazio (visao=[]): o modo auto do user
    fn router_auto() -> (ModelRouter, PathBuf) {
        let d = tempfile_dir();
        let caps = Capabilities::default();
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

    #[test]
    fn deve_descobrir_respeita_o_cooldown() {
        // nunca sondou: sim
        assert!(needs_discovery(1_000_000, &VisionCache::default()));
        // rodou ha pouco e achou: nao
        let c = VisionCache {
            visao: vec!["a".into()],
            last_probe: 1_000_000,
        };
        assert!(!needs_discovery(1_000_000 + 100, &c));
        assert!(!needs_discovery(1_000_000 + VISION_COOLDOWN_SECS - 1, &c));
        // passou o cooldown: sim
        assert!(needs_discovery(1_000_000 + VISION_COOLDOWN_SECS, &c));
        // sem resultados a janela e mais curta
        let vazio = VisionCache {
            visao: vec![],
            last_probe: 1_000_000,
        };
        assert!(!needs_discovery(1_000_000 + 100, &vazio));
        assert!(needs_discovery(1_000_000 + VISION_EMPTY_SECS, &vazio));
        // relatorio antes da primeira sonda: nunca (sem panics)
        assert!(!needs_discovery(0, &VisionCache {
            visao: vec![],
            last_probe: 1_000_000
        }));
    }

    #[test]
    fn visao_candidados_preferred_primeiro_sem_config() {
        let (r, _d) = router_auto();
        // config vazio: preferred primeiro, depois os medidos
        r.vision.lock().unwrap().visao = vec!["medido-1".into(), "medido-2".into()];
        assert_eq!(
            r.vision_candidates("preferred"),
            vec!["preferred".to_string(), "medido-1".to_string(), "medido-2".to_string()]
        );
        // sem cache: so o preferred
        let (r2, _d2) = router_auto();
        assert_eq!(r2.vision_candidates("preferred"), vec!["preferred".to_string()]);
    }

    #[test]
    fn visao_candidados_config_e_o_override() {
        let (r, _d) = router();
        // config declarado: manda (nem o preferred entra)
        assert_eq!(r.vision_candidates("preferred"), vec!["visao-a".to_string()]);
    }

    // ===== build 5.8: capacidade "tools" (loop de agem do chat) =====

    #[test]
    fn tools_capable_sem_config_so_o_preferred() {
        // vazio = o criterio do visao: sem declaracao, o modelo
        // diario decide (os rapidos nao recebem tools)
        let (r, _d) = router_auto();
        assert!(r.tools_capable("preferred"));
        assert!(!r.tools_capable("rapido-a"));
    }

    #[test]
    fn tools_capable_config_manda() {
        // declarado: so os declarados (o preferred pode ficar de
        // fora se o user assim o quiser)
        let d = tempfile_dir();
        let mut caps = Capabilities::default();
        caps.tools = vec!["modelo-tools".to_string()];
        let r = ModelRouter::new(
            "http://127.0.0.1:1/v1",
            "preferred",
            "k",
            &caps,
            &d,
            &GuardrailsConfig::default(),
        );
        assert!(r.tools_capable("modelo-tools"));
        assert!(!r.tools_capable("preferred"));
        assert!(!r.tools_capable("outro"));
    }

    #[test]
    fn first_tools_healthy_sobrepoe_o_catalogo() {
        // vazio (criterio do visao): so o preferred, se sadio
        let (r, _d) = router_auto();
        assert!(r.first_tools_healthy().is_none(), "sem catalogo, nenhum sadio");
        fill(&r, &["preferred"]);
        assert_eq!(r.first_tools_healthy().as_deref(), Some("preferred"));
        // declarado: o primeiro sadio da lista (nem o preferred)
        let d = tempfile_dir();
        let mut caps = Capabilities::default();
        caps.tools = vec!["t-a".to_string(), "t-b".to_string()];
        let r2 = ModelRouter::new(
            "http://127.0.0.1:1/v1",
            "preferred",
            "k",
            &caps,
            &d,
            &GuardrailsConfig::default(),
        );
        fill(&r2, &["t-b", "preferred"]);
        assert_eq!(r2.first_tools_healthy().as_deref(), Some("t-b"));
        // nenhum sadio: None (fail-soft; a rota segue sem tools)
        let d3 = tempfile_dir();
        let r3 = ModelRouter::new(
            "http://127.0.0.1:1/v1",
            "preferred",
            "k",
            &caps,
            &d3,
            &GuardrailsConfig::default(),
        );
        assert!(r3.first_tools_healthy().is_none(), "sem catalogo, nenhum sadio");
    }

    #[test]
    fn select_de_imagem_usa_a_cache_empirica() {
        // config vazio: o preferred manda enquanto estiver sadio
        let (r2, _d2) = router_auto();
        fill(&r2, &["preferred", "medido-1"]);
        r2.vision.lock().unwrap().visao = vec!["medido-1".into()];
        assert_eq!(r2.select(true, true, false).0, "preferred".to_string());
        // o preferred fora do catalogo: o medido sadio entra
        let (r3, _d3) = router_auto();
        fill(&r3, &["medido-1"]);
        r3.vision.lock().unwrap().visao = vec!["medido-1".into()];
        assert_eq!(r3.select(true, true, false).0, "medido-1".to_string());
        // sem nada (config vazio, cache vazia): preferred, sempre
        let (r, _d) = router_auto();
        fill(&r, &["preferred"]);
        assert_eq!(r.select(true, true, false).0, "preferred".to_string());
    }

    #[test]
    fn a_cache_empirica_persiste_e_herda() {
        let (_r, d) = router_auto();
        std::fs::create_dir_all(&d).ok();
        // o mesmo formato que discover_vision escreve
        let t = serde_json::to_string_pretty(&VisionCache {
            visao: vec!["medido-1".into()],
            last_probe: 42,
        })
        .unwrap();
        std::fs::write(d.join("model_vision.json"), t).unwrap();
        // nova instancia: herda (a descoberta nao se repete)
        let r2 = ModelRouter::new(
            "http://x",
            "preferred",
            "k",
            &Capabilities::default(),
            &d,
            &GuardrailsConfig::default(),
        );
        assert_eq!(r2.vision_cache().visao, vec!["medido-1".to_string()]);
        assert_eq!(r2.vision_cache().last_probe, 42);
        assert_eq!(r2.json()["capacidades"]["visao_empirica"][0], "medido-1");
        std::fs::remove_dir_all(&d).ok();
    }
}
