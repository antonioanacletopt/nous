/// build 3: model router for the proxy (auto mode).
///
/// Deterministic, zero LLM — the same discipline as actionpol and
/// taskrules. The principle behind it (the user's decision): the
/// plan, the execution and the review should preferably use
/// DIFFERENT models (self-preference + correlated errors from the
/// same model); and never send data to models that are always
/// failing.
///
/// - CATALOG: the list of models the provider exposes (GET /models,
///   OpenAI contract — the same one llm.rs::check already reads).
///   The catalog also includes NON-chat models (embeds, rerankers,
///   ASR): it is informational and does NOT authorize routing.
/// - CAPABILITIES: declared in the config (the API does not expose
///   what each model knows — verified). Auto-routing only uses
///   declared models; the preferred is always the last resort (the
///   config is the user's choice, and a stale catalog never
///   blocks).
/// - METRICS: success/failure/latency per model (persisted in
///   data/model_metrics.json). "Don't ask who is always failing" =
///   per-model circuit breaker (the same mechanism as for
///   operations, key "model:<id>").
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::config::{Capabilities, GuardrailsConfig};

/// catalog refresh interval (seconds)
pub const REFRESH_SECS: u64 = 900;

/// build 5.4: empirical discovery of vision. GET /models does not
/// expose capabilities (measured: only id and name), so the list of
/// models that accept images is MEASURED: a minimal image probe per
/// model. Bounded (PROBE_LIMIT per round) and with a cooldown — the
/// catalog does not change day to day. The result persists in
/// model_vision.json (survives restart; config vision=[] = auto,
/// vision non-empty = user's override, as agreed)
pub const VISION_COOLDOWN_SECS: i64 = 6 * 3600;
/// with no model found the window is shorter (the catalog may have
/// new models; 1h is the maximum patience)
pub const VISION_EMPTY_SECS: i64 = 3600;
/// ceiling of probes per discovery round
pub const PROBE_LIMIT: usize = 8;
/// the probe: a 1x1 pixel PNG (the minimum that is an image)
const PROBE_PNG_B64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VisionCache {
    /// models MEASURED to accept the image probe
    #[serde(default, alias = "visao")]
    pub vision: Vec<String>,
    /// ts of the last discovery round (0 = never)
    #[serde(default)]
    pub last_probe: i64,
}

/// build 5.4: should discovery run? (pure function — the clock
/// comes in by parameter, testable without real time)
pub fn needs_discovery(agora: i64, cache: &VisionCache) -> bool {
    if cache.last_probe == 0 {
        return true;
    }
    let window = if cache.vision.is_empty() {
        VISION_EMPTY_SECS
    } else {
        VISION_COOLDOWN_SECS
    };
    agora.saturating_sub(cache.last_probe) >= window
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ModelStats {
    n: u64,
    // alias: data/model_metrics.json from older builds uses the pt names
    #[serde(default, alias = "falhas")]
    failures: u64,
    #[serde(default, alias = "soma_ms")]
    total_ms: u64,
    /// PLAN failures (402 gold_only): the model exists in the
    /// catalog but the user's plan does not cover it — a stable
    /// fact, it deserved to reach the graph as a claim (telemetry
    /// feeds the knowledge sleep, by the user's decision: "always
    /// automatic")
    #[serde(default)]
    plan_402: u64,
    /// Usage is partial: only upstream responses explicitly observed
    /// by the proxy are counted. Missing fields are never treated as 0.
    #[serde(default)]
    usage_observations: u64,
    #[serde(default)]
    usage_missing: u64,
    #[serde(default)]
    prompt_tokens_observed: u64,
    #[serde(default)]
    completion_tokens_observed: u64,
    /// the same outcome per TASK type (TASK_*): what the router
    /// learns from - a model good at the simple chat may be bad at
    /// the tool loop
    #[serde(default)]
    tasks: BTreeMap<String, TaskStats>,
}

/// One model's record on one task type. 5.45: GRADED (the user's
/// principle: the analysis acts on the greys, not black/white). The
/// binary counters (failures / bad / user_good / user_bad) stay for
/// the /v1/stats display; the SCORING now runs on the graded sums
/// (grade_sum, user_sum, latency_sum) — a 6/10 answer moves the score
/// 6x more than a fail, not the same as a 10/10
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
struct TaskStats {
    /// calls
    n: u64,
    /// calls that failed (error, timeout, empty answer)
    failures: u64,
    /// calls that answered but the house had to step in (a guard
    /// bounced the answer: a mandatory tool skipped, an invented id,
    /// a claimed registration) - the answer's quality, not the
    /// transport
    #[serde(default)]
    bad: u64,
    /// latency of the successful calls
    total_ms: u64,
    /// the USER's verdicts on the answers this model took part in
    /// (the reaction in the conversation: approved, or rejected /
    /// corrected) - the strongest evidence, weighted by
    /// capabilities.user_weight
    #[serde(default)]
    user_good: u64,
    #[serde(default)]
    user_bad: u64,
    /// 5.45: the sum of the automatic grades (1.0 clean, 0.7 one
    /// nudge, 0.3 two or more, 0.0 fail). The average
    /// (grade_sum / n) is the automatic quality on a 0..1 scale
    #[serde(default)]
    grade_sum: f64,
    /// 5.45: the sum of the user's graded verdicts (0.0..1.0) — the
    /// user's reaction is the strongest evidence, and now in DEGREE
    /// (a "it's ok but misses X" counts 0.6, not 0 or 1)
    #[serde(default)]
    user_sum: f64,
    /// 5.45: the number of graded user verdicts (user_sum / user_n =
    /// the user's average grade)
    #[serde(default)]
    user_n: u64,
    /// 5.45: the sum of the RELATIVE latencies (the call's ms over the
    /// task's median ms, floored at 1.0). A model 5x slower on the
    /// same task loses a little (the time cost counts)
    #[serde(default)]
    latency_sum: f64,
}

/// the task types the router learns per model
pub const TASK_SIMPLE: &str = "simple";
pub const TASK_COMPLEX: &str = "complex";
pub const TASK_TOOLS: &str = "tools";
pub const TASK_VISION: &str = "vision";
pub const TASK_REVIEW: &str = "review";
/// judging the user's reaction to an answer (verdict.rs)
pub const TASK_JUDGE: &str = "judge";
pub const TASK_PLAN: &str = "plan";
pub const TASK_SUMMARY: &str = "summary";
/// 5.44: the sub-agent tasks (the router learns a DIFFERENT model per
/// sub-agent type: "explore" = read-only search, usually cheap/fast is
/// enough; "general" = real work, needs the stronger model). Before,
/// the sub-agents inherited the parent's model and polluted the
/// parent's TASK_TOOLS metrics (the sub's rounds counted as the
/// parent's tool work — the router learned the wrong thing)
pub const TASK_SUB_EXPLORE: &str = "sub_explore";
pub const TASK_SUB_GENERAL: &str = "sub_general";

/// calls on a task before its score is trusted over the declared order
const MIN_SAMPLES: u64 = 5;
/// the score of a model with too few calls (optimistic: a new model
/// gets its chance before a measured mediocre one)
const PRIOR_SCORE: f64 = 0.75;
/// below this measured score a model goes to the end of the line
const DEMOTE_BELOW: f64 = 0.5;
/// scores this close count as equal (the declared order decides)
const SCORE_BUCKET: f64 = 0.1;
/// 5.45: the automatic grade of a call, by how clean it was (the
/// greys: a call that needed ONE nudge is not the same as a clean
/// one, and not the same as a fail). The daemon counts the nudges;
/// this maps them to a grade
pub const GRADE_CLEAN: f64 = 1.0;
pub const GRADE_ONE_NUDGE: f64 = 0.7;
pub const GRADE_MULTI_NUDGE: f64 = 0.3;
pub const GRADE_FAIL: f64 = 0.0;
/// the latency factor: a call slower than the task's median loses a
/// little (the time cost counts, but is secondary to quality)
const LATENCY_FACTOR: f64 = 0.05;

impl TaskStats {
    /// 5.45: the GRADED score (the user's principle: the greys, not
    /// black/white). Two independent 0..1 signals, each Laplace-
    /// smoothed, then combined with the user's weight:
    ///   auto = the average automatic grade (1.0 clean, 0.7 one nudge,
    ///          0.3 two or more, 0.0 fail) — the house's mechanical
    ///          signal, with a tiny latency deduction (a model 5x
    ///          slower on the same task loses a little: the time cost)
    ///   user = the average user's graded verdict (0.0..1.0, the
    ///          reaction in DEGREE: a "it's ok but misses X" is 0.6,
    ///          not 0 or 1) — the strongest evidence
    ///   score = (auto + user_weight x user) / (1 + user_weight)
    /// With no data the score is the prior (0.75): a new model gets its
    /// chance. A call that needed a nudge (0.7) moves the automatic
    /// signal 0.7x, not 1.0x like a clean one and not 0.0x like a fail
    /// — the analysis acts on the grey. The user's verdicts weigh
    /// `user_weight` times and are NOT diluted by the call count (each
    /// is a separate Laplace-smoothed signal), so three rejections do
    /// outweigh six clean calls when user_weight > 2
    fn score(&self, user_weight: f64) -> f64 {
        // the automatic signal: the average grade, with a small
        // latency deduction (only when there were no fails — a failed
        // call has no latency to deduct)
        let auto = if self.n == 0 {
            PRIOR_SCORE
        } else {
            let g = self.grade_sum / self.n as f64;
            let lat = self.latency_sum / self.n as f64;
            let deduction = if self.failures < self.n {
                LATENCY_FACTOR * (lat.max(1.0) - 1.0)
            } else {
                0.0
            };
            (g - deduction).clamp(0.0, 1.0)
        };
        // the user's signal: the average graded verdict
        let user = if self.user_n == 0 {
            PRIOR_SCORE
        } else {
            (self.user_sum / self.user_n as f64).clamp(0.0, 1.0)
        };
        // Laplace smoothing: the automatic signal blends toward the
        // prior until it has enough evidence (a model with 1 call is
        // not trusted more than the prior)
        let auto = auto * self.n as f64 / (self.n as f64 + 2.0)
            + PRIOR_SCORE * 2.0 / (self.n as f64 + 2.0);
        // the user's signal: WITHOUT user evidence the score is the
        // automatic signal alone (the pre-5.45 behavior, byte for
        // byte); WITH it, the user's graded verdicts weigh user_weight
        // times and dominate when strong (the user's principle: the
        // reaction is the strongest evidence, and now in degree)
        if self.user_n == 0 {
            auto
        } else {
            let user = user * self.user_n as f64 / (self.user_n as f64 + 2.0)
                + PRIOR_SCORE * 2.0 / (self.user_n as f64 + 2.0);
            (auto + user_weight * user) / (1.0 + user_weight)
        }
    }

    /// enough evidence to trust the score over the declared order
    fn trusted(&self) -> bool {
        self.n + self.user_good + self.user_bad >= MIN_SAMPLES
    }

    /// 5.45: the greys, decomposed (the panel and the weekly report
    /// show the user WHERE the score comes from). Each is 0..1:
    ///   auto  = the average automatic grade (nudges / the house's
    ///           guards), before the latency deduction
    ///   user  = the average user's graded verdict (0 when no data)
    ///   lat   = the average relative latency (1.0 = the median; >1
    ///           = slower)
    ///   score = the combined graded score (what the ranking uses)
    fn graded(&self, user_weight: f64) -> (f64, f64, f64, f64) {
        let auto_raw = if self.n == 0 {
            PRIOR_SCORE
        } else {
            (self.grade_sum / self.n as f64).clamp(0.0, 1.0)
        };
        let user = if self.user_n == 0 {
            0.0
        } else {
            (self.user_sum / self.user_n as f64).clamp(0.0, 1.0)
        };
        let lat = if self.n == 0 {
            1.0
        } else {
            (self.latency_sum / self.n as f64).max(1.0)
        };
        (auto_raw, user, lat, self.score(user_weight))
    }
}

/// the task of a request (the chat path's classes)
pub fn task_of(has_image: bool, tools: bool, complex: bool) -> &'static str {
    if has_image {
        TASK_VISION
    } else if tools {
        TASK_TOOLS
    } else if complex {
        TASK_COMPLEX
    } else {
        TASK_SIMPLE
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct MetricsFile {
    #[serde(default)]
    models: BTreeMap<String, ModelStats>,
}

pub struct ModelRouter {
    client: reqwest::blocking::Client,
    /// 5.37: every provider of the config (the catalog is their union)
    providers: Arc<crate::providers::Providers>,
    preferred: String,
    caps: Capabilities,
    catalog: Arc<Mutex<Vec<String>>>,
    metrics: Arc<Mutex<MetricsFile>>,
    metrics_path: PathBuf,
    /// build 5.4: MEASURED capabilities (empirical vision discovery)
    vision: Arc<Mutex<VisionCache>>,
    vision_path: PathBuf,
    breaker: Arc<crate::guardrails::CircuitBreaker>,
    /// time of the last refresh attempt (success OR failure —
    /// never hammer the provider on an error)
    /// 5.11 (C7): None = has not refreshed yet ("born expired").
    /// Do NOT do `Instant::now() - REFRESH_SECS` for that: on
    /// Windows the Instant epoch is the system boot, and a recent
    /// reboot (uptime < REFRESH_SECS) would overflow
    /// (panic at daemon startup — MEASURED on the 2026-12-02
    /// reboot)
    last_refresh: std::sync::Mutex<Option<std::time::Instant>>,
}

/// 5.46: one row of the weekly report (a (task, model) pair with its
/// greys) — factored out of a 10-field tuple (clippy: very complex
/// type)
struct WeeklyRow {
    task: String,
    model: String,
    score: f64,
    auto: f64,
    user: f64,
    lat: f64,
    n: u64,
    failures: u64,
    nudges: u64,
    cost: u8,
}

impl ModelRouter {
    /// the providers (the daemon installs the tool execution on the
    /// "copilot" kind — 5.39d)
    pub fn providers(&self) -> &Arc<crate::providers::Providers> {
        &self.providers
    }
    /// one endpoint (the tests; the pre-5.37 single upstream)
    #[cfg(test)]
    pub fn new(
        base_url: &str,
        preferred: &str,
        api_key: &str,
        caps: &Capabilities,
        data_dir: &std::path::Path,
        guard: &GuardrailsConfig,
    ) -> Self {
        let providers = Arc::new(crate::providers::Providers::single(
            "upstream", base_url, api_key, data_dir,
        ));
        Self::with_providers(providers, preferred, caps, data_dir, guard)
    }

    /// 5.37: the router across every configured provider
    pub fn with_providers(
        providers: Arc<crate::providers::Providers>,
        preferred: &str,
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
            providers,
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
            // born "expired" (None): the first call refreshes the
            // catalog (the C7 of 5.11: without the reboot overflow)
            last_refresh: std::sync::Mutex::new(None),
        }
    }

    /// opportunistic refresh (no new thread): only touches the net
    /// if the last attempt was more than REFRESH_SECS old. A failed
    /// attempt counts too — a down provider does not generate
    /// hammering.
    pub fn maybe_refresh(&self) {
        let stale = {
            let mut t = self.last_refresh.lock().unwrap_or_else(|e| e.into_inner());
            // None (has not refreshed yet) = expired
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
            // best-effort: failure = the old catalog (or empty)
            // holds; the preferred keeps being the last resort
            let _ = self.refresh();
        }
    }

    /// refresh the catalog (GET /models of EVERY provider; 5.37: the
    /// ids are model references — bare for the default provider,
    /// "<provider>/<id>" for the others). A provider that fails keeps
    /// its previous entries; failure of all is an error (the old
    /// catalog holds and the preferred keeps being the last resort)
    pub fn refresh(&self) -> Result<usize> {
        let old = self.catalog();
        let mut ids: Vec<String> = Vec::new();
        let mut errors: Vec<String> = Vec::new();
        for p in self.providers.list() {
            // a declared catalog (or the Copilot SDK's) wins over
            // the HTTP listing
            let got: Result<Vec<String>> = if p.kind == "copilot" || !p.models.is_empty() {
                self.providers.declared_or_sdk_models(p)
            } else {
                self.client
                    .get(format!("{}/models", p.base_url))
                    .bearer_auth(&p.api_key)
                    .send()
                    .and_then(|r| r.error_for_status())
                    .and_then(|r| r.json::<serde_json::Value>())
                    .map(|v| {
                        v["data"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(|m| m["id"].as_str().map(str::to_string))
                                    .collect()
                            })
                            .unwrap_or_default()
                    })
                    .map_err(|e| anyhow::anyhow!("{e}"))
            };
            match got {
                Ok(list) => {
                    for id in list {
                        ids.push(self.providers.model_ref(&p.name, &id));
                    }
                }
                Err(e) => {
                    errors.push(format!("{}: {e}", p.name));
                    ids.extend(
                        old.iter()
                            .filter(|m| self.providers.provider_of(m).as_deref() == Some(p.name.as_str()))
                            .cloned(),
                    );
                }
            }
        }
        if !errors.is_empty() && errors.len() == self.providers.list().len() {
            anyhow::bail!("catalog: {}", errors.join("; "));
        }
        let n = ids.len();
        *self.catalog.lock().unwrap_or_else(|e| e.into_inner()) = ids;
        Ok(n)
    }

    pub fn catalog(&self) -> Vec<String> {
        self.catalog.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// build 5.4: reading of the empirical cache (for /v1/stats and
    /// the telemetry claim)
    pub fn vision_cache(&self) -> VisionCache {
        self.vision.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// only for other modules' tests (the real write is only from
    /// discovery)
    #[cfg(test)]
    pub fn set_vision(&self, v: Vec<String>) {
        self.vision.lock().unwrap_or_else(|e| e.into_inner()).vision = v;
    }

    fn call(&self, body: &serde_json::Value) -> Result<serde_json::Value> {
        let (p, b) = self.providers.route_body(body)?;
        if p.kind == "copilot" {
            anyhow::bail!("copilot provider: images are not supported by this adapter");
        }
        let resp = self
            .client
            .post(format!("{}/chat/completions", p.base_url))
            .bearer_auth(&p.api_key)
            .json(&b)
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

    /// build 5.4: the vision probe — a minimal image (1x1) to the
    /// model. Accepted = MEASURED fact (the catalog does not say it).
    /// Fair telemetry: success counts like any call; a vision
    /// failure is NOT a model failure ("does not support image" is
    /// the correct behavior of a text model) — only 402 counts, as a
    /// stable fact of the plan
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
                self.on_success(model, TASK_VISION, t0.elapsed().as_millis() as u64);
                (true, String::new())
            }
            Err(e) => {
                let msg = e.to_string();
                if msg.contains("402") || msg.contains("gold_only") {
                    self.record(model, TASK_VISION, GRADE_FAIL, 0, true);
                }
                (false, msg.chars().take(120).collect())
            }
        }
    }

    /// build 5.4: the empirical discovery (user's design, approved):
    /// the preferred rejected the image -> probe the catalog,
    /// bounded, in the provider's order. Never probe the preferred
    /// (if we are here, it just rejected) nor already-proven models.
    /// The result joins the known ones and persists; the whole round
    /// gets the stamp in the cooldown
    pub fn discover_vision(&self) -> (Vec<String>, bool) {
        let now = crate::raw::now_ts();
        let cache = self.vision.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if !needs_discovery(now, &cache) {
            return (cache.vision, false);
        }
        let _ = self.refresh();
        let cat = self.catalog();
        let known: std::collections::BTreeSet<&str> =
            cache.vision.iter().map(String::as_str).collect();
        // the ones declared in the config are already the user's
        // choice: they do not spend a probe
        let declared: std::collections::BTreeSet<&str> =
            self.caps.vision.iter().map(String::as_str).collect();
        let candidates: Vec<String> = cat
            .into_iter()
            .filter(|m| m != &self.preferred)
            .filter(|m| !known.contains(m.as_str()))
            .filter(|m| !declared.contains(m.as_str()))
            .take(PROBE_LIMIT)
            .collect();
        // per-model probe failures stay in the metrics (402
        // counted; the rest is not a model failure — see
        // probe_model); the daemon logs the whole round
        let mut found: Vec<String> = Vec::new();
        for m in &candidates {
            let (ok, _det) = self.probe_model(m);
            if ok {
                found.push(m.clone());
            }
        }
        let mut vision = cache.vision;
        for a in &found {
            if !vision.contains(a) {
                vision.push(a.clone());
            }
        }
        let new_cache = VisionCache {
            vision: vision.clone(),
            last_probe: now,
        };
        if let Ok(t) = serde_json::to_string_pretty(&new_cache) {
            let _ = std::fs::create_dir_all(
                self.vision_path.parent().unwrap_or(std::path::Path::new(".")),
            );
            let _ = crate::fstools::write_atomic(&self.vision_path, t);
        }
        *self.vision.lock().unwrap_or_else(|e| e.into_inner()) = new_cache;
        (vision, true)
    }

    fn key(m: &str) -> String {
        format!("model:{m}")
    }

    /// healthy = in the catalog and with the breaker closed (pure
    /// read — allow() transitions to half-open and is not for
    /// probing)
    fn healthy(&self, m: &str) -> bool {
        let cat = self.catalog.lock().unwrap_or_else(|e| e.into_inner());
        cat.iter().any(|c| c == m)
            && !self.breaker.is_open(&Self::key(m))
            && !self.providers.over_limit(m)
    }

    /// build 5.4: who understands images — the ones declared in the
    /// config first (the user's choice wins), then the MEASURED ones
    /// (empirical discovery; no config = the preferred decides, by
    /// the user's experience with the daily model)
    pub fn vision_candidates(&self, preferred: &str) -> Vec<String> {
        if !self.caps.vision.is_empty() {
            return self.caps.vision.clone();
        }
        let mut out = vec![preferred.to_string()];
        for m in self.vision.lock().unwrap_or_else(|e| e.into_inner()).vision.iter() {
            if !out.contains(m) {
                out.push(m.clone());
            }
        }
        out
    }

    /// build 5.8: who knows tool calling — the ones declared in the
    /// config first (the user's choice wins); empty = only the
    /// preferred (the same criterion as vision: no declaration, the
    /// daily model decides). MEASURED in 5.8: Mistral-Small-24B
    /// (vLLM) returns 400 to "auto" tool choice (without
    /// --enable-auto-tool-choice) — sending tools to a model that
    /// does not support them wastes the call and opens the fallback
    /// on every greeting. 5.39d: the "copilot" kind knows tools too
    /// (the SDK session services them through the daemon's
    /// execution) — declared or not
    pub fn tools_capable(&self, model: &str) -> bool {
        if let Some((p, _)) = self.providers.resolve(model) {
            if p.kind == "copilot" {
                return true;
            }
        }
        if self.caps.tools.is_empty() {
            return model == self.preferred;
        }
        self.caps.tools.iter().any(|t| t == model)
    }

    /// The healthy candidates for a task, best first. Learned, not
    /// fixed:
    /// 1. a model whose measured score on THIS task fell below
    ///    DEMOTE_BELOW, or that is outside the provider's plan, goes
    ///    to the end;
    /// 2. the VALUE: quality / cost = score / (1 + cost_weight x the
    ///    cost tier) when `by_cost` (free = tier 0, so a free model's
    ///    value is its score; a much better paid model can still beat
    ///    a poor free one). Models with little evidence get
    ///    PRIOR_SCORE;
    /// 3. values within SCORE_BUCKET tie: the declared order (the
    ///    user's choice) decides
    pub fn rank(&self, task: &str, cands: &[String], by_cost: bool) -> Vec<String> {
        let mut seen: Vec<String> = Vec::new();
        for c in cands {
            if !seen.contains(c) && self.healthy(c) {
                seen.push(c.clone());
            }
        }
        let m = self.metrics.lock().unwrap_or_else(|e| e.into_inner());
        let mut keyed: Vec<(bool, i64, usize, String)> = seen
            .into_iter()
            .enumerate()
            .map(|(i, id)| {
                let ms = m.models.get(&id);
                let st = ms.and_then(|s| s.tasks.get(task)).copied().unwrap_or_default();
                let (score, trusted) = if st.trusted() {
                    (st.score(self.caps.user_weight), true)
                } else {
                    (PRIOR_SCORE, false)
                };
                // a measured bad score, or a model outside the
                // provider's plan (402 gold_only: it never answers)
                let demoted = (trusted && score < DEMOTE_BELOW) || ms.is_some_and(|s| s.plan_402 > 0);
                let cost = if by_cost { self.providers.cost_tier(&id) as f64 } else { 0.0 };
                let value = score / (1.0 + self.caps.cost_weight * cost);
                let bucket = -((value / SCORE_BUCKET).floor() as i64);
                (demoted, bucket, i, id)
            })
            .collect();
        keyed.sort();
        keyed.into_iter().map(|(_, _, _, id)| id).collect()
    }

    /// the minimum size of a complex question to get a plan
    pub fn plan_min_chars(&self) -> usize {
        self.caps.plan_min_chars
    }

    /// the FREE healthy models a task may use (the canaries test only
    /// these: a canary never spends a paid allowance)
    pub fn canary_models(&self, task: &str) -> Vec<String> {
        let declared = match task {
            TASK_REVIEW => &self.caps.review,
            TASK_PLAN => &self.caps.plan,
            _ => return Vec::new(),
        };
        self.maybe_refresh();
        self.rank(task, declared, true)
            .into_iter()
            .filter(|m| self.providers.cost_tier(m) == 0)
            .collect()
    }

    /// The model that judges the user's reaction to an answer: a FREE
    /// one (a short classification never spends a paid allowance) -
    /// the review panel's free models and the preferred, ranked on
    /// the judge task. None = only the lexical signals judge
    pub fn select_judge(&self) -> Option<String> {
        let mut cands = self.caps.review.clone();
        cands.push(self.preferred.clone());
        self.rank(TASK_JUDGE, &cands, true)
            .into_iter()
            .find(|m| self.providers.cost_tier(m) == 0)
    }

    /// build 5.8: the first HEALTHY model with the "tools"
    /// capability (the declared ones ranked: free first, then the
    /// measured score on the tool loop; then the preferred). None if
    /// no healthy one has it (fail-soft: the route goes on without
    /// tools and the model answers without the agem loop)
    pub fn first_tools_healthy(&self) -> Option<String> {
        if let Some(m) = self.rank(TASK_TOOLS, &self.caps.tools, true).into_iter().next() {
            return Some(m);
        }
        if self.healthy(&self.preferred) {
            Some(self.preferred.clone())
        } else {
            None
        }
    }

    /// The analysis model of a complex request (`capabilities.plan`),
    /// never the executor itself. The same rule as every task: the
    /// free ones first; a model that measures badly on plans goes to
    /// the end, so a paid one is only used when the free ones fail.
    /// None = no planning stage
    pub fn select_planner(&self, executor: &str) -> Option<String> {
        if self.caps.plan.is_empty() {
            return None;
        }
        self.maybe_refresh();
        self.rank(TASK_PLAN, &self.caps.plan, true)
            .into_iter()
            .find(|m| m != executor)
    }

    /// 5.44: the sub-agent's model — DYNAMIC (the user's principle: the
    /// router, never a fixed table). Each sub-agent type has its OWN
    /// task (sub_explore / sub_general), so the metrics accumulate per
    /// type: the router learns "the best model to EXPLORE" and "the best
    /// model to WORK" independently, and a model that measures badly on
    /// one demotes only for that one. The candidates are the tool-
    /// capable models (a sub-agent always runs the tool loop) ranked on
    /// the sub task (free first, measured score, the user's verdicts);
    /// the preferred is the last resort (no router / no tool decl = the
    /// parent's model, byte for byte as before)
    pub fn select_sub(&self, task: &str, fallback: &str) -> String {
        if self.caps.tools.is_empty() {
            return fallback.to_string();
        }
        self.maybe_refresh();
        self.rank(task, &self.caps.tools, true)
            .into_iter()
            .next()
            .unwrap_or_else(|| fallback.to_string())
    }

    /// 5.44: the sub-agent's model when the ORCHESTRATOR names one
    /// (the optional `model` argument of the task tool). The orchestrator
    /// (the main model) may have a clear reason a specific model fits the
    /// sub-task; we honor it when it is a KNOWN model (in the catalog and
    /// healthy). A model the orchestrator invented (not in the catalog)
    /// is rejected and the router picks (the router's learning is the
    /// safety net — a guessed id would just 404). None = no override
    /// (empty argument = the router decides, as when the arg is absent)
    pub fn model_validate(&self, m: &str) -> Option<String> {
        let t = m.trim();
        if t.is_empty() {
            return None;
        }
        self.maybe_refresh();
        if self.healthy(t) {
            Some(t.to_string())
        } else {
            None
        }
    }

    /// the request's choice: (primary model, optional fallback).
    /// auto=false or no router = (preferred, None) — the current
    /// behavior, byte for byte.
    pub fn select(&self, auto: bool, has_image: bool, complex: bool) -> (String, Option<String>) {
        if !auto {
            return (self.preferred.clone(), None);
        }
        self.maybe_refresh();
        let primary = if has_image {
            self.rank(TASK_VISION, &self.vision_candidates(&self.preferred), true)
                .into_iter()
                .next()
                .unwrap_or_else(|| self.preferred.clone())
        } else if !complex {
            self.rank(TASK_SIMPLE, &self.caps.fast, true)
                .into_iter()
                .next()
                .unwrap_or_else(|| self.preferred.clone())
        } else {
            self.preferred.clone()
        };
        // fallback: the best healthy one DIFFERENT from the primary,
        // free first (an exhausted paid plan never leaves the house
        // without an answer) — the preferred leads the declared order
        let mut cands: Vec<String> = vec![self.preferred.clone()];
        cands.extend(self.caps.fast.iter().cloned());
        cands.extend(self.caps.tools.iter().cloned());
        cands.extend(self.caps.vision.iter().cloned());
        cands.extend(self.vision.lock().unwrap_or_else(|e| e.into_inner()).vision.iter().cloned());
        let task = task_of(has_image, false, complex);
        let fb = self
            .rank(task, &cands, true)
            .into_iter()
            .find(|m| m != &primary);
        (primary, fb)
    }

    /// build 3 (review): the reviewers of a heavy task —
    /// DIFFERENT from the author (the user's principle: different
    /// models catch different blind spots) and from each other,
    /// healthy, preferring the preferred. In parallel: the time is
    /// that of the slowest, not the sum.
    pub fn select_reviewers(&self, author: &str, n: usize) -> Vec<String> {
        self.maybe_refresh();
        // 5.37: the declared review panel first (config): free ones
        // first, a reviewer that measures badly goes to the end
        let mut cands: Vec<String> = self.rank(TASK_REVIEW, &self.caps.review, true);
        cands.push(self.preferred.clone());
        cands.extend(self.caps.fast.iter().cloned());
        cands.extend(self.caps.vision.iter().cloned());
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

    fn record(&self, model: &str, task: &str, grade: f64, latency_ms: u64, plan_402: bool) {
        let ok = grade > 0.0;
        let mut m = self.metrics.lock().unwrap_or_else(|e| e.into_inner());
        let s = m.models.entry(model.to_string()).or_default();
        s.n += 1;
        if ok {
            s.total_ms += latency_ms;
        } else {
            s.failures += 1;
            if plan_402 {
                s.plan_402 += 1;
            }
        }
        if !task.is_empty() {
            let t = s.tasks.entry(task.to_string()).or_default();
            t.n += 1;
            // 5.45: the graded signals (the greys). The binary counters
            // stay for the /v1/stats display; the scoring runs on these
            t.grade_sum += grade;
            if ok {
                t.total_ms += latency_ms;
                // the relative latency is computed against the CURRENT
                // median (before this call) — a slower call raises the
                // average a little, a fast one keeps it low
                let median = t.total_ms.max(1) / t.n.saturating_sub(1).max(1);
                let rel = latency_ms as f64 / median as f64;
                t.latency_sum += rel.max(1.0);
            } else {
                t.failures += 1;
            }
        }
        if let Ok(t) = serde_json::to_string_pretty(&*m) {
            let _ = crate::fstools::write_atomic(&self.metrics_path, t);
        }
    }

    pub fn on_success(&self, model: &str, task: &str, latency_ms: u64) {
        self.breaker.on_success(&Self::key(model));
        self.record(model, task, GRADE_CLEAN, latency_ms, false);
    }

    /// 5.45: the automatic grade of a call, by how clean it was (the
    /// greys). `nudges` = how many times the house's guards had to step
    /// in (a mandatory tool skipped, an invented id, ...): 0 = clean
    /// (1.0), 1 = almost (0.7), 2+ = needed help (0.3)
    pub fn on_success_graded(&self, model: &str, task: &str, nudges: u64, latency_ms: u64) {
        self.breaker.on_success(&Self::key(model));
        let grade = match nudges {
            0 => GRADE_CLEAN,
            1 => GRADE_ONE_NUDGE,
            _ => GRADE_MULTI_NUDGE,
        };
        self.record(model, task, grade, latency_ms, false);
    }

    /// The USER's verdict on an answer the model took part in (the
    /// reaction in the conversation, judged by verdict.rs): the
    /// strongest evidence of the task's score. 5.45: GRADED (the
    /// reaction in degree: a "it's ok but misses X" is 0.6, not 0 or 1)
    pub fn user_verdict_graded(&self, model: &str, task: &str, grade: f64) {
        let mut m = self.metrics.lock().unwrap_or_else(|e| e.into_inner());
        let s = m.models.entry(model.to_string()).or_default();
        let t = s.tasks.entry(task.to_string()).or_default();
        t.user_sum += grade;
        t.user_n += 1;
        if grade >= 0.5 {
            t.user_good += 1;
        } else {
            t.user_bad += 1;
        }
        if let Ok(t) = serde_json::to_string_pretty(&*m) {
            let _ = crate::fstools::write_atomic(&self.metrics_path, t);
        }
    }

    /// The answer's quality on a task, judged by the house AFTER a
    /// successful call (a guard had to bounce it = bad). 5.45: the
    /// bounce is the GREY — it decrements the automatic grade by the
    /// nudge penalty (a call that needed a guard is not clean, but not
    /// a fail either). The display `bad` counter stays (the /v1/stats
    /// shows how often the house had to step in); the breaker is about
    /// the transport, not the quality
    pub fn quality(&self, model: &str, task: &str, good: bool) {
        if good {
            return;
        }
        let mut m = self.metrics.lock().unwrap_or_else(|e| e.into_inner());
        let s = m.models.entry(model.to_string()).or_default();
        let t = s.tasks.entry(task.to_string()).or_default();
        t.bad += 1;
        // the grey: one guard bounce deducts 0.8 from the average
        // (a bounced call is 0.2 credit: the house had to step in, a
        // strong quality signal — the model nearly failed the
        // contract). 6 bounces of 6 -> 0.47 average: below the
        // demote line, the model goes to the end. 6 bounces of 10 ->
        // 0.52: just above, a near-tie that keeps the free one by
        // declared order (the cost penalty does the rest)
        t.grade_sum = (t.grade_sum - 0.8).max(0.0);
        if let Ok(t) = serde_json::to_string_pretty(&*m) {
            let _ = crate::fstools::write_atomic(&self.metrics_path, t);
        }
    }

    /// Record reported usage separately from health. This is not a
    /// billing ledger: some model calls and providers omit usage.
    /// (the per-PROVIDER monthly usage is recorded by the Upstream,
    /// the one door every call passes through)
    pub fn observe_usage(&self, model: &str, response: &serde_json::Value) {
        let usage = response.get("usage");
        let input = usage.and_then(|u| u.get("prompt_tokens")).and_then(|v| v.as_u64());
        let output = usage.and_then(|u| u.get("completion_tokens")).and_then(|v| v.as_u64());
        let mut m = self.metrics.lock().unwrap_or_else(|e| e.into_inner());
        let stats = m.models.entry(model.to_string()).or_default();
        match (input, output) {
            (Some(i), Some(o)) => {
                stats.usage_observations = stats.usage_observations.saturating_add(1);
                stats.prompt_tokens_observed = stats.prompt_tokens_observed.saturating_add(i);
                stats.completion_tokens_observed = stats.completion_tokens_observed.saturating_add(o);
            }
            _ => stats.usage_missing = stats.usage_missing.saturating_add(1),
        }
        if let Ok(t) = serde_json::to_string_pretty(&*m) {
            let _ = crate::fstools::write_atomic(&self.metrics_path, t);
        }
    }

    /// `reason` is the call's error: 402 gold_only (out of plan) is
    /// counted separately because it is a stable fact of the
    /// provider, not a model instability — and it is what reaches
    /// the graph. A quota error stops the whole PROVIDER at once (the
    /// next choice already skips it: the free ones take over)
    pub fn on_failure(&self, model: &str, task: &str, reason: &str) {
        self.breaker.on_failure(&Self::key(model));
        let quota = crate::providers::is_quota_error(reason);
        if quota {
            self.providers.mark_exhausted(model);
        }
        // out of the plan = a 402 that is not an allowance running out
        // (Siemens: "requires the gold tier", gold_only)
        let low = reason.to_lowercase();
        let out_of_plan = !quota && (low.contains("402") || low.contains("gold"));
        self.record(model, task, GRADE_FAIL, 0, out_of_plan);
    }

    /// build 3: the STABLE summary of the plan state (for the claim
    /// in the graph). The text only changes when a model CHANGES
    /// CLASS (healthy / unstable / out-of-plan) or when a new model
    /// appears in the metrics — the raw counters never enter (they
    /// would change on every request and the graph would turn into
    /// spam). The live counters stay in model_metrics.json and in
    /// /v1/stats
    pub fn state_summary(&self) -> String {
        let m = self.metrics.lock().unwrap_or_else(|e| e.into_inner());
        let mut parts: Vec<String> = Vec::new();
        for (id, s) in m.models.iter() {
            if s.n == 0 {
                continue;
            }
            let class_ = if s.plan_402 > 0 {
                "fora do plano (402 gold_only)"
            } else if self.breaker.is_open(&Self::key(id)) {
                "instavel (breaker aberto)"
            } else if s.n >= 3 && (s.failures as f64) / (s.n as f64) > 0.5 {
                "instavel"
            } else {
                "sadio"
            };
            parts.push(format!("{id}: {class_}"));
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

    /// the state for /v1/stats and `nous models`
    pub fn json(&self) -> serde_json::Value {
        let m = self.metrics.lock().unwrap_or_else(|e| e.into_inner());
        let models: serde_json::Map<String, serde_json::Value> = m
            .models
            .iter()
            .map(|(id, s)| {
                let rate = if s.n == 0 {
                    0.0
                } else {
                    ((s.failures as f64 / s.n as f64) * 100.0).round() / 100.0
                };
                let avg = if s.n == 0 { 0 } else { s.total_ms / (s.n - s.failures).max(1) };
                let tasks: serde_json::Map<String, serde_json::Value> = s
                    .tasks
                    .iter()
                    .map(|(t, st)| {
                        let score = st.score(self.caps.user_weight);
                        let cost = self.providers.cost_tier(id) as f64;
                        // 5.45: the greys, decomposed (the panel and
                        // the weekly report show WHERE the score comes
                        // from — the automatic grade, the user's grade,
                        // the relative latency)
                        let (auto, user, lat, _) = st.graded(self.caps.user_weight);
                        (
                            t.clone(),
                            serde_json::json!({
                                "n": st.n,
                                "falhas": st.failures,
                                "intervencoes": st.bad,
                                "aprovadas_utilizador": st.user_good,
                                "rejeitadas_utilizador": st.user_bad,
                                "score": (score * 100.0).round() / 100.0,
                                "valor": (score / (1.0 + self.caps.cost_weight * cost) * 100.0).round() / 100.0,
                                "score_automatico": (auto * 100.0).round() / 100.0,
                                "score_utilizador": (user * 100.0).round() / 100.0,
                                "latencia_relativa": (lat * 100.0).round() / 100.0,
                                "media_ms": st.total_ms / st.n.saturating_sub(st.failures).max(1),
                            }),
                        )
                    })
                    .collect();
                (
                    id.clone(),
                    serde_json::json!({
                        "n": s.n,
                        "falhas": s.failures,
                        "taxa_falhas": rate,
                        "media_ms_sucesso": avg,
                        "custo": self.providers.cost_tier(id),
                        "tarefas": tasks,
                        "usage_observations": s.usage_observations,
                        "usage_missing": s.usage_missing,
                        "prompt_tokens_observed": s.prompt_tokens_observed,
                        "completion_tokens_observed": s.completion_tokens_observed,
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
                "visao": self.caps.vision,
                // build 5.4: the two sources side by side (the user
                // sees what is a declaration and what is a
                // measurement)
                "visao_empirica": vc.vision,
                "ultima_sonda": vc.last_probe,
                "rapido": self.caps.fast,
                "ferramentas": self.caps.tools,
                "revisao": self.caps.review,
                "plano": self.caps.plan,
            },
            "metricas": models,
            "providers": self.providers.json(),
        })
    }

    /// 5.46: the WEEKLY report of the model metrics (the user's
    /// principle: the greys in the weekly email). A human-readable
    /// summary, per task, of every model with data: the graded score
    /// (the grey), the user's grade (the reaction in degree), the
    /// nudges (how often the house had to step in), the calls, the
    /// cost tier. Tasks with no data are skipped. The text is what
    /// reaches the notify channel (Telegram/WhatsApp/email endpoint)
    pub fn weekly_summary(&self) -> String {
        let m = self.metrics.lock().unwrap_or_else(|e| e.into_inner());
        if m.models.iter().all(|(_, s)| s.n == 0) {
            return "sem metricas de modelos esta semana (nenhuma call registada)".to_string();
        }
        // one row per (task, model) with data; the score and the greys
        // are computed here (TaskStats is private to the module)
        let mut rows: Vec<WeeklyRow> = Vec::new();
        for (id, s) in m.models.iter() {
            for (t, st) in s.tasks.iter() {
                if st.n == 0 && st.user_n == 0 {
                    continue;
                }
                let (auto, user, lat, score) = st.graded(self.caps.user_weight);
                rows.push(WeeklyRow {
                    task: t.clone(),
                    model: id.clone(),
                    score,
                    auto,
                    user,
                    lat,
                    n: st.n,
                    failures: st.failures,
                    nudges: st.bad,
                    cost: self.providers.cost_tier(id),
                });
            }
        }
        if rows.is_empty() {
            return "sem metricas de modelos esta semana (nenhuma call registada)".to_string();
        }
        // group by task (a task may span several models: the review
        // panel, the sub-agents, ...); the models of a task, best
        // score first
        let mut by_task: std::collections::BTreeMap<String, Vec<usize>> =
            std::collections::BTreeMap::new();
        for (i, row) in rows.iter().enumerate() {
            by_task.entry(row.task.clone()).or_default().push(i);
        }
        let mut out: Vec<String> = Vec::new();
        out.push("RELATORIO SEMANAL - MODELOS (os cinzas)".to_string());
        for (task, idxs) in by_task.iter() {
            let mut order: Vec<usize> = idxs.clone();
            order.sort_by(|&a, &b| {
                rows[b]
                    .score
                    .partial_cmp(&rows[a].score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            out.push(format!("\n[task: {task}]"));
            for i in order.iter() {
                let r = &rows[*i];
                let user_s = if r.user > 0.0 {
                    format!("{:.2}", r.user)
                } else {
                    "-".to_string()
                };
                out.push(format!(
                    "  {}: score {:.2} (auto {:.2}, user {}, lat {:.2}x) | \
calls {} ({} falhas, {} nudges) | custo tier {}",
                    r.model, r.score, r.auto, user_s, r.lat, r.n, r.failures, r.nudges, r.cost
                ));
            }
        }
        out.push(
            "\nlegenda: score = o cinza combinado (0..1); auto = o grau \
automatico (nudges); user = o grau do user (0..1, '-' = sem reaccoes); \
lat = latencia relativa (1x = a mediana); nudges = quantas vezes a casa \
teve de intervir; custo tier 0 = gratis".to_string(),
        );
        out.join("\n")
    }
}

/// is there an image in the request? ("image_url" parts in the
/// content arrays — the OpenAI format that clients send).
/// Deterministic, zero LLM.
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
            vision: vec!["visao-a".into()],
            fast: vec!["rapido-a".into(), "rapido-b".into()],
            tools: vec![],
            review: vec![],
            ..Default::default()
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

    /// a free default provider ("siemens": bare ids) and a paid one
    /// ("copilot/...")
    fn mixed_router(caps: Capabilities) -> ModelRouter {
        let d = tempfile_dir();
        std::fs::create_dir_all(&d).unwrap();
        let mk = |name: &str, base: &str, paid: bool| crate::providers::ProviderConfig {
            name: name.into(),
            kind: "openai".into(),
            base_url: base.into(),
            models: Vec::new(),
            api_key_env: String::new(),
            monthly_token_limit: None,
            enabled: true,
            paid,
            quota_reserve_pct: 0.0,
        };
        let (p, _) = crate::providers::Providers::from_config(
            &[mk("siemens", "http://127.0.0.1:1/v1", false), mk("copilot", "http://127.0.0.1:2/v1", true)],
            Some(("http://127.0.0.1:1/v1", "NOUS_TEST_UNSET_KEY")),
            &d,
        );
        ModelRouter::with_providers(Arc::new(p), "preferred", &caps, &d, &GuardrailsConfig::default())
    }

    #[test]
    fn free_models_come_before_paid_ones_and_learning_reorders() {
        let caps = Capabilities {
            fast: vec!["copilot/fast".into(), "free-a".into(), "free-b".into()],
            ..Default::default()
        };
        let r = mixed_router(caps);
        fill(&r, &["preferred", "copilot/fast", "free-a", "free-b"]);
        assert_eq!(r.select(true, false, false).0, "free-a", "free first, declared order");
        // free-a keeps failing the simple task: it measures below the
        // line and goes to the end; free-b takes its place
        for _ in 0..6 {
            r.on_failure("free-a", TASK_SIMPLE, "timeout");
            r.on_success("free-a", TASK_SIMPLE, 100);
        }
        for _ in 0..3 {
            r.on_failure("free-a", TASK_SIMPLE, "timeout");
        }
        r.breaker.on_success(&ModelRouter::key("free-a"));
        assert_eq!(
            r.rank(TASK_SIMPLE, &r.caps.fast, true),
            vec!["free-b", "copilot/fast", "free-a"],
            "the demoted one is last, even after the paid one"
        );
        // the score is per task: free-a is still fine for another task
        assert_eq!(r.rank(TASK_TOOLS, &["free-a".to_string(), "free-b".to_string()], true)[0], "free-a");
    }

    #[test]
    fn the_guards_count_against_the_model_on_the_task() {
        let caps = Capabilities { tools: vec!["t-a".into(), "t-b".into()], ..Default::default() };
        let r = mixed_router(caps);
        fill(&r, &["preferred", "t-a", "t-b"]);
        assert_eq!(r.first_tools_healthy().as_deref(), Some("t-a"));
        for _ in 0..6 {
            r.on_success("t-a", TASK_TOOLS, 100);
            r.quality("t-a", TASK_TOOLS, false);
        }
        assert_eq!(r.first_tools_healthy().as_deref(), Some("t-b"), "answers that needed the guards");
        assert_eq!(r.json()["metricas"]["t-a"]["tarefas"]["tools"]["intervencoes"], 6);
    }

    #[test]
    fn the_planner_is_the_declared_robust_one_never_the_executor() {
        let r = mixed_router(Capabilities::default());
        fill(&r, &["preferred", "copilot/strong"]);
        assert!(r.select_planner("preferred").is_none(), "no plan list = no planning stage");
        let caps = Capabilities {
            plan: vec!["copilot/strong".into(), "free-strong".into()],
            ..Default::default()
        };
        let r = mixed_router(caps);
        fill(&r, &["preferred", "copilot/strong", "free-strong"]);
        assert_eq!(r.select_planner("preferred").as_deref(), Some("free-strong"), "the free one first");
        assert_eq!(r.select_planner("free-strong").as_deref(), Some("copilot/strong"), "never the executor");
        // the free planner keeps writing bad plans: the paid one takes over
        for _ in 0..6 {
            r.on_success("free-strong", TASK_PLAN, 100);
            r.quality("free-strong", TASK_PLAN, false);
        }
        assert_eq!(r.select_planner("preferred").as_deref(), Some("copilot/strong"));
    }

    // 5.44: the sub-agent's model is DYNAMIC per type (the user's
    // principle: the router learns, never a fixed table)
    #[test]
    fn select_sub_picks_per_type_and_learns_independently() {
        let caps = Capabilities {
            tools: vec!["t-a".into(), "t-b".into()],
            ..Default::default()
        };
        let r = mixed_router(caps);
        fill(&r, &["preferred", "t-a", "t-b"]);
        // no metrics yet: the declared order (t-a first), for both types
        assert_eq!(r.select_sub(TASK_SUB_EXPLORE, "preferred"), "t-a");
        assert_eq!(r.select_sub(TASK_SUB_GENERAL, "preferred"), "t-a");
        // t-a keeps failing ONLY the explore task: it demotes for
        // explore, t-b takes over; general is untouched (per-type)
        for _ in 0..6 {
            r.on_failure("t-a", TASK_SUB_EXPLORE, "timeout");
        }
        r.breaker.on_success(&ModelRouter::key("t-a"));
        assert_eq!(r.select_sub(TASK_SUB_EXPLORE, "preferred"), "t-b", "explore: the bad one is last");
        assert_eq!(r.select_sub(TASK_SUB_GENERAL, "preferred"), "t-a", "general: unaffected");
        // no tools declared = the fallback (the parent's model)
        let r2 = mixed_router(Capabilities::default());
        fill(&r2, &["preferred"]);
        assert_eq!(r2.select_sub(TASK_SUB_EXPLORE, "preferred"), "preferred", "no tools = fallback");
    }

    // 5.44: the orchestrator's explicit model choice (the task tool's
    // `model` arg) is honored only when it is a KNOWN model
    #[test]
    fn model_validate_honors_known_and_rejects_invented() {
        let r = mixed_router(Capabilities::default());
        fill(&r, &["preferred", "copilot/strong", "free-a"]);
        // a known, healthy model = honored
        assert_eq!(r.model_validate("free-a").as_deref(), Some("free-a"));
        assert_eq!(r.model_validate("copilot/strong").as_deref(), Some("copilot/strong"));
        // an INVENTED model (not in the catalog) = rejected (the router
        // picks; a guessed id would just 404)
        assert_eq!(r.model_validate("model-that-does-not-exist"), None);
        // empty / whitespace = no override (the router decides)
        assert_eq!(r.model_validate(""), None);
        assert_eq!(r.model_validate("   "), None);
    }

    // 5.46: the weekly report shows the greys (the user's principle:
    // the metrics in the weekly email, in degree, not black/white)
    #[test]
    fn the_weekly_report_shows_the_greys_per_task() {
        let caps = Capabilities {
            tools: vec!["t-a".into(), "t-b".into()],
            ..Default::default()
        };
        let r = mixed_router(caps);
        fill(&r, &["preferred", "t-a", "t-b"]);
        // no data yet = the "no metrics" message
        assert!(r.weekly_summary().contains("sem metricas"));
        // some data: t-a clean, t-b with a nudge + a user rejection
        for _ in 0..4 {
            r.on_success("t-a", TASK_TOOLS, 100);
        }
        for _ in 0..4 {
            r.on_success("t-b", TASK_TOOLS, 100);
            r.quality("t-b", TASK_TOOLS, false);
        }
        r.user_verdict_graded("t-b", TASK_TOOLS, 0.2);
        let s = r.weekly_summary();
        assert!(s.contains("RELATORIO SEMANAL"), "the title");
        assert!(s.contains("[task: tools]"), "the task group");
        assert!(s.contains("t-a"), "the clean model");
        assert!(s.contains("t-b"), "the bounced model");
        // t-a (clean) must be ranked BEFORE t-b (bounced): the greys
        // order the report best-first
        let pos_a = s.find("t-a").unwrap();
        let pos_b = s.find("t-b").unwrap();
        assert!(pos_a < pos_b, "the cleaner model comes first");
        // the user's grade is shown for t-b (it has a verdict)
        assert!(s.contains("user 0.20"), "the user's graded verdict");
    }

    #[test]
    fn a_quota_error_moves_the_work_to_the_free_models_at_once() {
        let caps = Capabilities {
            plan: vec!["copilot/strong".into(), "copilot/other".into()],
            review: vec!["copilot/rev".into()],
            ..Default::default()
        };
        let r = mixed_router(caps);
        fill(&r, &["preferred", "copilot/strong", "copilot/other", "copilot/rev"]);
        assert_eq!(r.select_planner("preferred").as_deref(), Some("copilot/strong"));
        r.on_failure("copilot/strong", TASK_PLAN, "HTTP 402: quota exceeded for premium requests");
        assert_eq!(r.select_planner("preferred"), None, "the whole paid provider is out");
        assert_eq!(r.select_reviewers("x", 1), vec!["preferred"], "every model of the provider is skipped");
    }

    #[test]
    fn a_model_outside_the_plan_goes_to_the_end_at_once() {
        let caps = Capabilities { review: vec!["gold".into(), "free-rev".into()], ..Default::default() };
        let r = mixed_router(caps);
        fill(&r, &["preferred", "gold", "free-rev"]);
        assert_eq!(r.select_reviewers("x", 1), vec!["gold"]);
        r.on_failure("gold", TASK_REVIEW, "HTTP 402: Model gold requires the gold tier (gold_only)");
        r.breaker.on_success(&ModelRouter::key("gold"));
        assert_eq!(r.select_reviewers("x", 1), vec!["free-rev"]);
    }

    #[test]
    fn the_users_verdicts_weigh_more_than_the_automatic_signals() {
        let caps = Capabilities { tools: vec!["t-a".into(), "t-b".into()], ..Default::default() };
        let r = mixed_router(caps);
        fill(&r, &["preferred", "t-a", "t-b"]);
        for _ in 0..6 {
            r.on_success("t-a", TASK_TOOLS, 100);
        }
        assert_eq!(r.first_tools_healthy().as_deref(), Some("t-a"), "clean calls");
        // the user rejected three of its answers (the graded verdict:
        // a rejection = grade 0.0, weighted by user_weight)
        for _ in 0..3 {
            r.user_verdict_graded("t-a", TASK_TOOLS, 0.0);
        }
        assert_eq!(r.first_tools_healthy().as_deref(), Some("t-b"));
        let j = r.json();
        assert_eq!(j["metricas"]["t-a"]["tarefas"]["tools"]["rejeitadas_utilizador"], 3);
    }

    #[test]
    fn the_ranking_is_quality_over_cost() {
        let caps = Capabilities { fast: vec!["free-meh".into(), "copilot/great".into()], ..Default::default() };
        let r = mixed_router(caps);
        fill(&r, &["preferred", "free-meh", "copilot/great"]);
        // free: 7 good of 10 -> 0.67; paid (tier 2): 20 of 20 -> 0.95,
        // value 0.95 / (1 + 0.25 x 2) = 0.64 - a tie: the free one
        for i in 0..10 {
            r.on_success("free-meh", TASK_SIMPLE, 100);
            if i < 3 {
                r.quality("free-meh", TASK_SIMPLE, false);
            }
        }
        for _ in 0..20 {
            r.on_success("copilot/great", TASK_SIMPLE, 100);
        }
        assert_eq!(r.rank(TASK_SIMPLE, &r.caps.fast, true)[0], "free-meh", "same value bucket: the free one");
        // the free one gets worse (6 bad of 10 -> 0.42 < 0.5): demoted
        for _ in 0..3 {
            r.quality("free-meh", TASK_SIMPLE, false);
        }
        assert_eq!(r.rank(TASK_SIMPLE, &r.caps.fast, true)[0], "copilot/great");
        // without the cost, the paid one wins on quality alone
        let caps = Capabilities {
            fast: vec!["free-ok".into(), "copilot/great".into()],
            cost_weight: 0.0,
            ..Default::default()
        };
        let r2 = mixed_router(caps);
        fill(&r2, &["preferred", "free-ok", "copilot/great"]);
        for i in 0..10 {
            r2.on_success("free-ok", TASK_SIMPLE, 100);
            if i < 2 {
                r2.quality("free-ok", TASK_SIMPLE, false);
            }
            r2.on_success("copilot/great", TASK_SIMPLE, 100);
        }
        assert_eq!(r2.rank(TASK_SIMPLE, &r2.caps.fast, true)[0], "copilot/great");
    }

    // 5.45: the EXTREME situation (the user's principle: even when
    // every model is bad, the system keeps working with the one that
    // behaves BEST). All the models measure below the demote line on
    // the task; the ranking must still pick one (the least bad), not
    // refuse to answer
    #[test]
    fn when_every_model_is_bad_the_least_bad_still_wins() {
        let caps = Capabilities {
            fast: vec!["free-bad".into(), "free-worse".into()],
            ..Default::default()
        };
        let r = mixed_router(caps);
        fill(&r, &["preferred", "free-bad", "free-worse"]);
        // both models measure badly (below the 0.5 demote line), but
        // free-bad is LESS bad than free-worse
        for _ in 0..8 {
            r.on_failure("free-bad", TASK_SIMPLE, "timeout");
        }
        for _ in 0..6 {
            r.on_failure("free-worse", TASK_SIMPLE, "timeout");
        }
        r.breaker.on_success(&ModelRouter::key("free-bad"));
        r.breaker.on_success(&ModelRouter::key("free-worse"));
        // both are demoted (score < 0.5): they go to the end, but the
        // LESS bad one is before the worse one (the ranking never
        // refuses — it always orders every healthy model)
        let ranked = r.rank(TASK_SIMPLE, &r.caps.fast, true);
        assert_eq!(ranked.len(), 2, "both models are still in the line");
        assert!(
            ranked.iter().position(|m| m == "free-bad").unwrap()
                < ranked.iter().position(|m| m == "free-worse").unwrap(),
            "the least bad comes first: the system keeps working"
        );
        // and select still returns a model (the house never answers
        // "I have no model" — it picks the best available)
        let (primary, _) = r.select(true, false, false);
        assert!(!primary.is_empty(), "the router always picks a model");
    }

    #[test]
    fn the_task_of_a_request() {
        assert_eq!(task_of(true, true, true), TASK_VISION);
        assert_eq!(task_of(false, true, true), TASK_TOOLS);
        assert_eq!(task_of(false, false, false), TASK_SIMPLE);
        assert_eq!(task_of(false, false, true), TASK_COMPLEX);
    }

    #[test]
    fn the_declared_review_panel_comes_first() {
        let d = tempfile_dir();
        let caps = Capabilities {
            vision: vec![],
            fast: vec!["rapido-a".into()],
            tools: vec![],
            review: vec!["rev-1".into(), "rev-2".into()],
            ..Default::default()
        };
        let r = ModelRouter::new("http://127.0.0.1:1/v1", "preferred", "k", &caps, &d, &GuardrailsConfig::default());
        fill(&r, &["preferred", "rapido-a", "rev-1", "rev-2"]);
        assert_eq!(r.select_reviewers("8b-local", 2), vec!["rev-1", "rev-2"]);
        fill(&r, &["preferred", "rapido-a", "rev-2"]);
        assert_eq!(r.select_reviewers("8b-local", 2), vec!["rev-2", "preferred"], "an unhealthy one is skipped");
    }

    #[test]
    fn observed_usage_is_partial_and_persists_per_model() {
        let (r, dir) = router();
        std::fs::create_dir_all(&dir).expect("data dir");
        r.observe_usage("one", &serde_json::json!({"usage": {
            "prompt_tokens": 12, "completion_tokens": 3
        }}));
        r.observe_usage("one", &serde_json::json!({}));
        r.observe_usage("two", &serde_json::json!({"usage": {
            "prompt_tokens": 7
        }}));
        let saved: MetricsFile = serde_json::from_str(
            &std::fs::read_to_string(dir.join("model_metrics.json")).unwrap(),
        ).unwrap();
        assert_eq!(saved.models["one"].usage_observations, 1);
        assert_eq!(saved.models["one"].usage_missing, 1);
        assert_eq!(saved.models["one"].prompt_tokens_observed, 12);
        assert_eq!(saved.models["one"].completion_tokens_observed, 3);
        assert_eq!(saved.models["two"].usage_missing, 1);
        assert_eq!(saved.models["two"].usage_observations, 0);
    }

    #[test]
    fn auto_off_is_just_preferred() {
        let (r, _d) = router();
        assert_eq!(r.select(false, false, false), ("preferred".into(), None));
        assert_eq!(r.select(false, true, true), ("preferred".into(), None));
    }

    // 5.11 (C7): regression for the reboot bug MEASURED on
    // 2026-12-02 — the "born expired" was
    // `Instant::now() - REFRESH_SECS`: on Windows the Instant epoch
    // is the system boot, so with uptime < REFRESH_SECS the
    // constructor panicked (overflow) and the daemon died before
    // logging (the autostart at logon seemed to "not work"). With
    // Option, None = expired: the constructor never subtracts and
    // the first maybe_refresh goes to the net (the helper's dead
    // endpoint = best-effort, not fatal)
    #[test]
    fn born_expired_no_uptime_overflow() {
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
    fn basic_picks_healthy_fast() {
        let (r, _d) = router();
        fill(&r, &["preferred", "rapido-a", "visao-a"]);
        let (p, fb) = r.select(true, false, false);
        assert_eq!(p, "rapido-a");
        assert_eq!(fb.as_deref(), Some("preferred"));
    }

    #[test]
    fn complex_or_preferred_without_fast() {
        let (r, _d) = router();
        fill(&r, &["preferred", "rapido-a"]);
        assert_eq!(r.select(true, false, true).0, "preferred");
        // fast model out of the catalog (removed from the provider):
        // preferred
        let (r2, _d2) = router();
        fill(&r2, &["preferred"]);
        assert_eq!(r2.select(true, false, false).0, "preferred");
    }

    #[test]
    fn image_picks_vision() {
        let (r, _d) = router();
        fill(&r, &["preferred", "visao-a"]);
        assert_eq!(r.select(true, true, false).0, "visao-a");
        // no vision declared: preferred (never a random model)
        let (r2, _d2) = router();
        fill(&r2, &["preferred"]);
        assert_eq!(r2.select(true, true, false).0, "preferred");
    }

    #[test]
    fn always_failing_model_not_chosen() {
        let (r, _d) = router();
        fill(&r, &["preferred", "rapido-a", "rapido-b"]);
        // rapido-a opens the breaker (default threshold = 5)
        for _ in 0..5 {
            r.on_failure("rapido-a", "", "timeout");
        }
        assert!(r.breaker.is_open(&model_key("rapido-a")));
        let (p, _fb) = r.select(true, false, false);
        assert_eq!(p, "rapido-b");
    }

    fn model_key(m: &str) -> String {
        format!("model:{m}")
    }

    #[test]
    fn reviewers_differ_from_author_and_each_other() {
        let (r, _d) = router();
        fill(&r, &["preferred", "rapido-a", "rapido-b"]);
        // panel of 2: the preferred and the first fast one, both
        // different from the author
        assert_eq!(
            r.select_reviewers("outro-modelo", 2),
            vec!["preferred".to_string(), "rapido-a".to_string()]
        );
        // the preferred as author: the panel goes down to the fast
        // ones
        assert_eq!(
            r.select_reviewers("preferred", 2),
            vec!["rapido-a".to_string(), "rapido-b".to_string()]
        );
        // asking 3 when only 2 are healthy: returns 2 (degrades,
        // never invents a model)
        assert_eq!(r.select_reviewers("x", 3).len(), 3);
        // empty catalog: no reviewer (degrades, never blocks)
        let (r2, _d2) = router();
        assert!(r2.select_reviewers("x", 2).is_empty());
    }

    #[test]
    fn metrics_persist_and_sum() {
        let (r, d) = router();
        std::fs::create_dir_all(&d).ok();
        r.on_success("m1", "", 1000);
        r.on_success("m1", "", 3000);
        r.on_failure("m1", "", "timeout");
        let v = r.json();
        assert_eq!(v["metricas"]["m1"]["n"], 3);
        assert_eq!(v["metricas"]["m1"]["falhas"], 1);
        assert_eq!(v["metricas"]["m1"]["media_ms_sucesso"], 2000);
        // new instance in the same data_dir: inherits the metrics
        let caps = r.caps.clone();
        let r2 = ModelRouter::new("http://x", "preferred", "k", &caps, &d, &GuardrailsConfig::default());
        assert_eq!(r2.json()["metricas"]["m1"]["n"], 3);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn has_image_only_in_image_parts() {
        let no_image = serde_json::json!({"messages": [{"role": "user", "content": "ola"}]});
        assert!(!has_image_content(&no_image));
        let with_image = serde_json::json!({"messages": [{"role": "user", "content": [
            {"type": "text", "text": "que ha na imagem?"},
            {"type": "image_url", "image_url": {"url": "data:..."}},
        ]}]});
        assert!(has_image_content(&with_image));
        let empty = serde_json::json!({});
        assert!(!has_image_content(&empty));
    }

    #[test]
    fn stable_summary_only_changes_with_class() {
        let (r, _d) = router();
        // no metrics: empty (the claim does not exist / is not
        // touched)
        assert!(r.state_summary().is_empty());
        // healthy: the text does not depend on the counters (two
        // equal calls = same string; the graph does not receive
        // spam)
        r.on_success("q", "", 400);
        let a = r.state_summary();
        r.on_success("q", "", 900);
        assert_eq!(a, r.state_summary(), "sucesso extra nao muda a classe");
        assert!(a.contains("q: sadio"), "{a}");
        // 402 gold_only: stable fact of the plan
        r.on_failure("q", "", "HTTP 402 Payment Required: gold_only");
        assert!(r.state_summary().contains("fora do plano (402 gold_only)"));
        // failures without 402: unstable only with a sample
        // (n>=3, >50%)
        let (r2, _d2) = router();
        r2.on_success("m", "", 100);
        r2.on_failure("m", "", "timeout");
        r2.on_failure("m", "", "timeout");
        assert!(r2.state_summary().contains("m: instavel"));
        // an isolated failure amid many successes: still healthy
        let (r3, _d3) = router();
        for _ in 0..4 {
            r3.on_success("s", "", 100);
        }
        r3.on_failure("s", "", "timeout");
        assert!(r3.state_summary().contains("s: sadio"));
    }

    // ===== build 5.4: vision (empirical discovery) =====

    /// router with empty config (vision=[]): the user's auto mode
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
    fn needs_discovery_respects_cooldown() {
        // never probed: yes
        assert!(needs_discovery(1_000_000, &VisionCache::default()));
        // ran recently and found: no
        let c = VisionCache {
            vision: vec!["a".into()],
            last_probe: 1_000_000,
        };
        assert!(!needs_discovery(1_000_000 + 100, &c));
        assert!(!needs_discovery(1_000_000 + VISION_COOLDOWN_SECS - 1, &c));
        // cooldown passed: yes
        assert!(needs_discovery(1_000_000 + VISION_COOLDOWN_SECS, &c));
        // with no results the window is shorter
        let empty = VisionCache {
            vision: vec![],
            last_probe: 1_000_000,
        };
        assert!(!needs_discovery(1_000_000 + 100, &empty));
        assert!(needs_discovery(1_000_000 + VISION_EMPTY_SECS, &empty));
        // report before the first probe: never (no panics)
        assert!(!needs_discovery(0, &VisionCache {
            vision: vec![],
            last_probe: 1_000_000
        }));
    }

    #[test]
    fn vision_candidates_preferred_first_no_config() {
        let (r, _d) = router_auto();
        // empty config: preferred first, then the measured ones
        r.vision.lock().unwrap().vision = vec!["medido-1".into(), "medido-2".into()];
        assert_eq!(
            r.vision_candidates("preferred"),
            vec!["preferred".to_string(), "medido-1".to_string(), "medido-2".to_string()]
        );
        // no cache: only the preferred
        let (r2, _d2) = router_auto();
        assert_eq!(r2.vision_candidates("preferred"), vec!["preferred".to_string()]);
    }

    #[test]
    fn vision_candidates_config_is_the_override() {
        let (r, _d) = router();
        // declared config: wins (even the preferred does not enter)
        assert_eq!(r.vision_candidates("preferred"), vec!["visao-a".to_string()]);
    }

    // ===== build 5.8: "tools" capability (chat agem loop) =====

    #[test]
    fn tools_capable_no_config_only_preferred() {
        // empty = the vision criterion: no declaration, the daily
        // model decides (the fast ones do not receive tools)
        let (r, _d) = router_auto();
        assert!(r.tools_capable("preferred"));
        assert!(!r.tools_capable("rapido-a"));
    }

    #[test]
    fn tools_capable_config_wins() {
        // declared: only the declared ones (the preferred can stay
        // out if the user wants so)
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
    fn first_tools_healthy_declared_overrides_catalog() {
        // empty (vision criterion): only the preferred, if healthy
        let (r, _d) = router_auto();
        assert!(r.first_tools_healthy().is_none(), "sem catalogo, nenhum sadio");
        fill(&r, &["preferred"]);
        assert_eq!(r.first_tools_healthy().as_deref(), Some("preferred"));
        // declared: the first healthy of the list (not even the
        // preferred)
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
        // no healthy one: None (fail-soft; the route goes on
        // without tools)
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
    fn image_select_uses_empirical_cache() {
        // empty config: the preferred wins while it is healthy
        let (r2, _d2) = router_auto();
        fill(&r2, &["preferred", "medido-1"]);
        r2.vision.lock().unwrap().vision = vec!["medido-1".into()];
        assert_eq!(r2.select(true, true, false).0, "preferred".to_string());
        // the preferred out of the catalog: the healthy measured
        // one enters
        let (r3, _d3) = router_auto();
        fill(&r3, &["medido-1"]);
        r3.vision.lock().unwrap().vision = vec!["medido-1".into()];
        assert_eq!(r3.select(true, true, false).0, "medido-1".to_string());
        // nothing (empty config, empty cache): preferred, always
        let (r, _d) = router_auto();
        fill(&r, &["preferred"]);
        assert_eq!(r.select(true, true, false).0, "preferred".to_string());
    }

    #[test]
    fn empirical_cache_persists_and_inherits() {
        let (_r, d) = router_auto();
        std::fs::create_dir_all(&d).ok();
        // the same format discover_vision writes
        let t = serde_json::to_string_pretty(&VisionCache {
            vision: vec!["medido-1".into()],
            last_probe: 42,
        })
        .unwrap();
        std::fs::write(d.join("model_vision.json"), t).unwrap();
        // new instance: inherits (discovery does not repeat)
        let r2 = ModelRouter::new(
            "http://x",
            "preferred",
            "k",
            &Capabilities::default(),
            &d,
            &GuardrailsConfig::default(),
        );
        assert_eq!(r2.vision_cache().vision, vec!["medido-1".to_string()]);
        assert_eq!(r2.vision_cache().last_probe, 42);
        assert_eq!(r2.json()["capacidades"]["visao_empirica"][0], "medido-1");
        std::fs::remove_dir_all(&d).ok();
    }
}
