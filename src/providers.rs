//! 5.37: the model PROVIDERS are configuration, never code.
//!
//! Every provider speaks the OpenAI-compatible HTTP contract
//! (`POST {base_url}/chat/completions`, `GET {base_url}/models`):
//! the local Ollama, the Siemens gateway, the GitHub Copilot bridge
//! and any future one are rows of `[[provider]]` in the config.
//!
//! A model reference is `<provider>/<model>`. A bare id belongs to
//! the DEFAULT provider (the one serving `[upstream].model`), so the
//! configs written before 5.37 keep working unchanged. A model id
//! that itself contains '/' is only split when its prefix is a known
//! provider name.
//!
//! Two kinds of provider: `openai` (the default; any server with the
//! OpenAI-compatible contract) and `copilot` (the GitHub Copilot plan,
//! through the official SDK — see copilot.rs). A provider can declare
//! its catalog (`models = [...]`) when it has no `/models` listing.
//!
//! The observed token usage is kept per provider and per month
//! (data/provider_usage.json). A provider with `monthly_token_limit`
//! that reached it is skipped by the router until the next month
//! (the plans with a monthly allowance, e.g. the Copilot one). The
//! count only covers the responses that reported usage: the rest is
//! counted as "missing", never as zero.
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// `[[provider]]` in the config
#[derive(Debug, Clone, Deserialize)]
pub struct ProviderConfig {
    /// the name used as the model prefix (`siemens/qwen-3.8-27b`)
    pub name: String,
    /// "openai" (default) or "copilot"
    #[serde(default = "default_kind")]
    pub kind: String,
    /// the OpenAI-compatible base URL (`.../v1`); unused by "copilot"
    #[serde(default)]
    pub base_url: String,
    /// the declared catalog (model ids without the prefix); empty =
    /// the provider's own listing
    #[serde(default)]
    pub models: Vec<String>,
    /// the environment variable with the key; empty = no key (a
    /// local server). The key itself never goes in the config
    #[serde(default)]
    pub api_key_env: String,
    /// observed tokens (input + output) allowed per calendar month;
    /// absent = no limit
    #[serde(default)]
    pub monthly_token_limit: Option<u64>,
    /// false = configured but not used (kept for later)
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// true = every call spends a paid allowance (the Copilot plan's
    /// premium requests). The router prefers the free providers and
    /// stops using a paid one the moment its allowance runs out
    #[serde(default)]
    pub paid: bool,
    /// a paid plan is treated as exhausted when its reported
    /// remaining percentage drops to this value (0 = use it all)
    #[serde(default)]
    pub quota_reserve_pct: f64,
}

fn default_true() -> bool {
    true
}

fn default_kind() -> String {
    "openai".to_string()
}

/// The daemon's tool execution (copilot.rs's door): the tool's name +
/// arguments -> the result text (the daemon's run_tool + the
/// approval's resolution, as the chat's loop). The closure borrows
/// nothing: the daemon re-borrows its own state through the Arc that
/// captures it
pub type ToolExec = std::sync::Arc<dyn Fn(String, serde_json::Value) -> String + Send + Sync>;

/// the Provider's Debug (the tool_exec closure has no Debug): the
/// presence of the execution is shown, never the closure
impl std::fmt::Debug for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Provider")
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("base_url", &self.base_url)
            .field("models", &self.models)
            .field("api_key", &"<redacted>")
            .field("monthly_token_limit", &self.monthly_token_limit)
            .field("paid", &self.paid)
            .field("quota_reserve_pct", &self.quota_reserve_pct)
            .field("tool_exec", &self.tool_exec.is_some())
            .finish()
    }
}

/// the Provider (the tool_exec closure has no Debug: the manual Debug
/// above shows its presence, never the closure)
pub struct Provider {
    pub name: String,
    pub kind: String,
    pub base_url: String,
    pub models: Vec<String>,
    pub api_key: String,
    pub monthly_token_limit: Option<u64>,
    pub paid: bool,
    pub quota_reserve_pct: f64,
    /// 5.39d: the door to the tool execution (the daemon's run_tool,
    /// captured as a closure). Only the "copilot" kind has one (the
    /// SDK session needs it to service the request's tools); the
    /// OpenAI kinds execute the tools in the caller's own loop
    pub tool_exec: Option<ToolExec>,
}

/// the Arc's clone: the tool execution (the daemon's run_tool) is
/// shared by reference — the Provider is cloned all over the daemon
/// (route_body's result, the catalog), and the closure is the door
/// that must not be duplicated
impl Clone for Provider {
    fn clone(&self) -> Self {
        Self {
            name: self.name.clone(),
            kind: self.kind.clone(),
            base_url: self.base_url.clone(),
            models: self.models.clone(),
            api_key: self.api_key.clone(),
            monthly_token_limit: self.monthly_token_limit,
            paid: self.paid,
            quota_reserve_pct: self.quota_reserve_pct,
            tool_exec: self.tool_exec.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
pub struct MonthUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    /// responses that reported usage
    pub observed: u64,
    /// responses without usage (unknown, never zero)
    pub missing: u64,
}

/// The plan's allowance as last reported by the provider (Copilot's
/// quota snapshot: the real numbers from GitHub)
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Quota {
    pub remaining_pct: f64,
    /// the provider still serves past the allowance (overage)
    pub allowed_when_exhausted: bool,
    /// ISO date of the allowance's reset
    pub reset: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct UsageFile {
    /// provider -> month (YYYY-MM) -> usage
    #[serde(default)]
    providers: BTreeMap<String, BTreeMap<String, MonthUsage>>,
    /// provider -> the last reported quota
    #[serde(default)]
    quota: BTreeMap<String, Quota>,
    /// provider -> blocked until (RFC 3339): a call failed for lack
    /// of allowance, so the provider is skipped until then
    #[serde(default)]
    blocked: BTreeMap<String, String>,
}

/// the price rank of a model of a paid provider when its catalog does
/// not tell (Copilot's "auto", a declared model)
const UNKNOWN_PRICE: u8 = 2;
/// how long a provider is skipped after a quota error with no reset
/// date to wait for
const QUOTA_BLOCK_SECS: i64 = 3600;

/// The call failed because the plan's allowance ran out (not a fault
/// of the model): the whole provider is skipped, not just the model.
/// A model outside the plan (402 gold_only) is a per-model fact and
/// stays with the router
pub fn is_quota_error(reason: &str) -> bool {
    let r = reason.to_lowercase();
    if r.contains("gold_only") {
        return false;
    }
    ["quota", "insufficient_quota", "exceeded your", "premium requests", "out of credits", "billing"]
        .iter()
        .any(|k| r.contains(k))
}

/// a reset/blocked date still ahead (empty = no date: treated as
/// ahead, the allowance stays exhausted until a new report)
fn in_future(ts: &str) -> bool {
    if ts.is_empty() {
        return true;
    }
    match chrono::DateTime::parse_from_rfc3339(ts) {
        Ok(t) => t > chrono::Utc::now(),
        Err(_) => ts > chrono::Utc::now().to_rfc3339().as_str(),
    }
}

/// Copilot's price category of a model as a rank (1 = cheapest)
pub fn price_rank(category: &str) -> u8 {
    match category.to_ascii_lowercase().as_str() {
        "low" => 1,
        "medium" => 2,
        "high" => 3,
        "veryhigh" | "very_high" | "very-high" => 4,
        _ => UNKNOWN_PRICE,
    }
}

pub struct Providers {
    list: Vec<Provider>,
    default: String,
    data_dir: PathBuf,
    usage: Mutex<UsageFile>,
    usage_path: PathBuf,
    /// model reference -> price rank (paid providers, from their
    /// catalog; refreshed with it)
    prices: Mutex<BTreeMap<String, u8>>,
    /// 5.39d: the daemon's tool execution per provider (the list is
    /// immutable after from_config; the exec is installed at the
    /// daemon's startup, one door)
    exec_slots: Mutex<BTreeMap<String, ToolExec>>,
}

impl Providers {
    /// The providers of the config. The default provider is the one
    /// whose base URL serves `[upstream]`; with no matching row the
    /// `[upstream]` itself becomes the implicit provider "upstream".
    /// A provider whose key variable is not set is skipped (logged by
    /// the caller through the returned notes) — fail-soft.
    pub fn from_config(
        cfgs: &[ProviderConfig],
        upstream: Option<(&str, &str)>,
        data_dir: &Path,
    ) -> (Self, Vec<String>) {
        let mut notes = Vec::new();
        let mut list: Vec<Provider> = Vec::new();
        for c in cfgs.iter().filter(|c| c.enabled) {
            if c.name.is_empty() || c.name.contains('/') {
                notes.push(format!("provider ignored: invalid name '{}'", c.name));
                continue;
            }
            if c.kind != "openai" && c.kind != "copilot" {
                notes.push(format!("provider ignored: '{}' has unknown kind '{}'", c.name, c.kind));
                continue;
            }
            if c.kind == "openai" && c.base_url.trim().is_empty() {
                notes.push(format!("provider ignored: '{}' has no base_url", c.name));
                continue;
            }
            if list.iter().any(|p| p.name == c.name) {
                notes.push(format!("provider ignored: duplicate name '{}'", c.name));
                continue;
            }
            let api_key = if c.api_key_env.is_empty() {
                String::new()
            } else {
                match std::env::var(&c.api_key_env) {
                    Ok(k) => k,
                    Err(_) => {
                        notes.push(format!(
                            "provider '{}' skipped: environment variable {} not set",
                            c.name, c.api_key_env
                        ));
                        continue;
                    }
                }
            };
            list.push(Provider {
                name: c.name.clone(),
                kind: c.kind.clone(),
                base_url: c.base_url.trim_end_matches('/').to_string(),
                models: c.models.clone(),
                api_key,
                monthly_token_limit: c.monthly_token_limit,
                paid: c.paid,
                quota_reserve_pct: c.quota_reserve_pct,
                tool_exec: None,
            });
        }
        let mut default = String::new();
        if let Some((base, key_env)) = upstream {
            let base = base.trim_end_matches('/');
            match list.iter().find(|p| p.base_url == base) {
                Some(p) => default = p.name.clone(),
                None => match std::env::var(key_env) {
                    Ok(api_key) => {
                        list.push(Provider {
                            name: "upstream".to_string(),
                            kind: "openai".to_string(),
                            base_url: base.to_string(),
                            models: Vec::new(),
                            api_key,
                            monthly_token_limit: None,
                            paid: false,
                            quota_reserve_pct: 0.0,
                            tool_exec: None,
                        });
                        default = "upstream".to_string();
                    }
                    Err(_) => notes.push(format!(
                        "provider 'upstream' skipped: environment variable {key_env} not set"
                    )),
                },
            }
        }
        if default.is_empty() {
            default = list.first().map(|p| p.name.clone()).unwrap_or_default();
        }
        let usage_path = data_dir.join("provider_usage.json");
        let usage = std::fs::read_to_string(&usage_path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        (
            Self {
                list,
                default,
                data_dir: data_dir.to_path_buf(),
                usage: Mutex::new(usage),
                usage_path,
                prices: Mutex::new(BTreeMap::new()),
                exec_slots: Mutex::new(BTreeMap::new()),
            },
            notes,
        )
    }

    /// One provider (the tests' single-endpoint router)
    #[cfg(test)]
    pub fn single(name: &str, base_url: &str, api_key: &str, data_dir: &Path) -> Self {
        Self {
            list: vec![Provider {
                name: name.to_string(),
                kind: "openai".to_string(),
                base_url: base_url.trim_end_matches('/').to_string(),
                models: Vec::new(),
                api_key: api_key.to_string(),
                monthly_token_limit: None,
                paid: false,
                quota_reserve_pct: 0.0,
                tool_exec: None,
            }],
            default: name.to_string(),
            data_dir: data_dir.to_path_buf(),
            usage: Mutex::new(UsageFile::default()),
            usage_path: data_dir.join("provider_usage.json"),
            prices: Mutex::new(BTreeMap::new()),
            exec_slots: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn list(&self) -> &[Provider] {
        &self.list
    }

    pub fn default_name(&self) -> &str {
        &self.default
    }

    /// One chat completion on a provider (the body's model is
    /// already the provider's id — see route_body). "openai" is the
    /// caller's HTTP path; this is the "copilot" one
    pub fn copilot_chat(
        &self,
        p: &Provider,
        body: &serde_json::Value,
        timeout: std::time::Duration,
    ) -> Result<serde_json::Value> {
        let exec = p
            .tool_exec
            .clone()
            .or_else(|| self.tool_exec(&p.name));
        crate::copilot::chat(p, &self.data_dir, body, timeout, exec)
    }

    /// The catalog of a provider that has no HTTP listing ("copilot",
    /// or a declared `models`). Copilot's listing also brings each
    /// model's price category (kept for cost_tier)
    pub fn declared_or_sdk_models(&self, p: &Provider) -> Result<Vec<String>> {
        if p.kind == "copilot" {
            let list = crate::copilot::models(p, &self.data_dir)?;
            let mut prices = self.prices.lock().unwrap_or_else(|e| e.into_inner());
            for (id, price) in &list {
                if let Some(rank) = price {
                    prices.insert(self.model_ref(&p.name, id), *rank);
                }
            }
            Ok(list.into_iter().map(|(id, _)| id).collect())
        } else {
            Ok(p.models.clone())
        }
    }

    /// What a call to the model costs, as a rank: 0 = free (a provider
    /// that is not `paid`), then 1 (cheapest) .. 4 (the dearest
    /// models of a paid plan)
    pub fn cost_tier(&self, model_ref: &str) -> u8 {
        let Some((p, _)) = self.resolve(model_ref) else {
            return 0;
        };
        if !p.paid {
            return 0;
        }
        self.prices
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(model_ref)
            .copied()
            .unwrap_or(UNKNOWN_PRICE)
    }

    /// A call to the model failed for lack of allowance: its provider
    /// is skipped for QUOTA_BLOCK_SECS (a real exhaustion is also in
    /// the reported quota, which holds it until the reset; a passing
    /// error heals by itself)
    pub fn mark_exhausted(&self, model_ref: &str) {
        let Some(name) = self.provider_of(model_ref) else {
            return;
        };
        let until = (chrono::Utc::now() + chrono::Duration::seconds(QUOTA_BLOCK_SECS)).to_rfc3339();
        let mut f = self.usage.lock().unwrap_or_else(|e| e.into_inner());
        f.blocked.insert(name, until);
        if let Ok(t) = serde_json::to_string_pretty(&*f) {
            let _ = crate::fstools::write_atomic(&self.usage_path, t);
        }
    }

    /// 5.39d: the daemon's tool execution for a provider (the "copilot"
    /// kind's SDK session needs it to service the request's tools).
    /// The closure borrows nothing: the daemon re-borrows its own
    /// state through the Arc that captures it (the Daemon is behind
    /// an Arc<>)
    pub fn set_tool_exec(&self, name: &str, exec: ToolExec) {
        // the list is immutable after from_config (the daemon is
        // long-lived); the exec is installed through a Mutex on the
        // Provider's own slot (interior mutability, one door)
        self.exec_slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(name.to_string(), exec);
    }

    /// the tool execution installed for a provider (None = the
    /// OpenAI kinds: the caller's loop executes the tools)
    pub fn tool_exec(&self, name: &str) -> Option<ToolExec> {
        self.exec_slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
            .cloned()
    }

    fn blocked_until(&self, provider: &str) -> Option<String> {
        let f = self.usage.lock().unwrap_or_else(|e| e.into_inner());
        let until = f.blocked.get(provider)?;
        in_future(until).then(|| until.clone())
    }

    /// `<provider>/<model>` -> (the provider, the model id it
    /// expects). A bare id (or an unknown prefix) is the default
    /// provider's
    pub fn resolve(&self, model_ref: &str) -> Option<(&Provider, String)> {
        if let Some((prefix, rest)) = model_ref.split_once('/') {
            if let Some(p) = self.list.iter().find(|p| p.name == prefix) {
                return Some((p, rest.to_string()));
            }
        }
        self.list
            .iter()
            .find(|p| p.name == self.default)
            .map(|p| (p, model_ref.to_string()))
    }

    /// The reference a catalog id is known by: bare for the default
    /// provider (the pre-5.37 names stay valid), prefixed otherwise
    pub fn model_ref(&self, provider: &str, id: &str) -> String {
        if provider == self.default {
            id.to_string()
        } else {
            format!("{provider}/{id}")
        }
    }

    /// The provider's name of a model reference
    pub fn provider_of(&self, model_ref: &str) -> Option<String> {
        self.resolve(model_ref).map(|(p, _)| p.name.clone())
    }

    /// Record a response's usage (the month is the local one)
    pub fn record_usage(&self, model_ref: &str, response: &serde_json::Value) {
        let Some(name) = self.provider_of(model_ref) else {
            return;
        };
        let month = chrono::Local::now().format("%Y-%m").to_string();
        let usage = response.get("usage");
        let input = usage.and_then(|u| u.get("prompt_tokens")).and_then(|v| v.as_u64());
        let output = usage
            .and_then(|u| u.get("completion_tokens"))
            .and_then(|v| v.as_u64());
        let mut f = self.usage.lock().unwrap_or_else(|e| e.into_inner());
        let m = f.providers.entry(name).or_default().entry(month).or_default();
        match (input, output) {
            (Some(i), Some(o)) => {
                m.observed = m.observed.saturating_add(1);
                m.prompt_tokens = m.prompt_tokens.saturating_add(i);
                m.completion_tokens = m.completion_tokens.saturating_add(o);
            }
            _ => m.missing = m.missing.saturating_add(1),
        }
        // the plan's real allowance, when the provider reports it
        // (Copilot: the "chat" quota snapshot, and the premium
        // requests every model call spends)
        let pname = self.provider_of(model_ref).unwrap_or_default();
        for (snapshot, key) in [("chat", pname.clone()), ("premium_interactions", format!("{pname}:premium"))] {
            let q = response.pointer(&format!("/x_copilot/quota/{snapshot}"));
            if let Some(q) = q.filter(|q| q.is_object()) {
                // the premium allowance ignores the overage (billed
                // apart): only an unlimited entitlement passes it
                let overage = snapshot == "chat"
                    && q["usageAllowedWithExhaustedQuota"].as_bool().unwrap_or(false);
                f.quota.insert(
                    key,
                    Quota {
                        remaining_pct: q["remainingPercentage"].as_f64().unwrap_or(100.0),
                        allowed_when_exhausted: overage
                            || q["isUnlimitedEntitlement"].as_bool().unwrap_or(false),
                        reset: q["resetDate"].as_str().unwrap_or_default().to_string(),
                    },
                );
            }
        }
        if let Ok(t) = serde_json::to_string_pretty(&*f) {
            let _ = crate::fstools::write_atomic(&self.usage_path, t);
        }
    }

    /// The last reported quota of a provider
    pub fn quota(&self, provider: &str) -> Option<Quota> {
        let f = self.usage.lock().unwrap_or_else(|e| e.into_inner());
        f.quota.get(provider).cloned()
    }

    /// This month's observed usage of a provider
    pub fn month_usage(&self, provider: &str, month: &str) -> MonthUsage {
        let f = self.usage.lock().unwrap_or_else(|e| e.into_inner());
        f.providers
            .get(provider)
            .and_then(|m| m.get(month))
            .copied()
            .unwrap_or_default()
    }

    /// Did the model's provider reach its monthly limit?
    pub fn over_limit(&self, model_ref: &str) -> bool {
        let Some((p, _)) = self.resolve(model_ref) else {
            return false;
        };
        // a quota error stopped the provider (until its reset)
        if self.blocked_until(&p.name).is_some() {
            return true;
        }
        // the plan's reported allowance first (the real one): exhausted
        // and not served past it = skipped until the reset date
        if let Some(q) = self.quota(&p.name) {
            if q.remaining_pct <= 0.0 && !q.allowed_when_exhausted && in_future(&q.reset) {
                return true;
            }
        }
        // a paid plan's premium allowance: at the reserve it stops,
        // even when GitHub would serve past it (the overage is billed;
        // the free providers keep the house working)
        if p.paid {
            if let Some(q) = self.quota(&format!("{}:premium", p.name)) {
                if !q.allowed_when_exhausted
                    && q.remaining_pct <= p.quota_reserve_pct
                    && in_future(&q.reset)
                {
                    return true;
                }
            }
        }
        let Some(limit) = p.monthly_token_limit else {
            return false;
        };
        let month = chrono::Local::now().format("%Y-%m").to_string();
        let u = self.month_usage(&p.name, &month);
        u.prompt_tokens.saturating_add(u.completion_tokens) >= limit
    }

    /// The state for /v1/stats: each provider, its limit and this
    /// month's usage (the key is never exposed)
    pub fn json(&self) -> serde_json::Value {
        let month = chrono::Local::now().format("%Y-%m").to_string();
        let list: Vec<serde_json::Value> = self
            .list
            .iter()
            .map(|p| {
                let u = self.month_usage(&p.name, &month);
                let q = self.quota(&p.name);
                let premium = self.quota(&format!("{}:premium", p.name));
                serde_json::json!({
                    "name": p.name,
                    "kind": p.kind,
                    "base_url": p.base_url,
                    "paid": p.paid,
                    "quota_remaining_pct": q.as_ref().map(|q| q.remaining_pct),
                    "quota_reset": q.as_ref().map(|q| q.reset.clone()),
                    "premium_remaining_pct": premium.as_ref().map(|q| q.remaining_pct),
                    "premium_reset": premium.as_ref().map(|q| q.reset.clone()),
                    "quota_reserve_pct": p.quota_reserve_pct,
                    "blocked_until": self.blocked_until(&p.name),
                    "default": p.name == self.default,
                    "monthly_token_limit": p.monthly_token_limit,
                    "month": month,
                    "prompt_tokens": u.prompt_tokens,
                    "completion_tokens": u.completion_tokens,
                    "responses_with_usage": u.observed,
                    "responses_without_usage": u.missing,
                    "over_limit": self.over_limit(&self.model_ref(&p.name, "_")),
                })
            })
            .collect();
        serde_json::json!({"default": self.default, "providers": list})
    }

    /// The (provider, body) of a call: the body's model becomes the
    /// id the provider expects
    pub fn route_body(&self, body: &serde_json::Value) -> Result<(Provider, serde_json::Value)> {
        let model_ref = body
            .get("model")
            .and_then(|m| m.as_str())
            .unwrap_or_default()
            .to_string();
        let (p, id) = self
            .resolve(&model_ref)
            .ok_or_else(|| anyhow!("no provider for model '{model_ref}'"))?;
        let mut b = body.clone();
        b["model"] = serde_json::json!(id);
        Ok((p.clone(), b))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(n: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("nous-prov-{n}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn cfg(name: &str, base: &str, limit: Option<u64>) -> ProviderConfig {
        ProviderConfig {
            name: name.into(),
            kind: "openai".into(),
            base_url: base.into(),
            models: Vec::new(),
            api_key_env: String::new(),
            monthly_token_limit: limit,
            enabled: true,
            paid: false,
            quota_reserve_pct: 0.0,
        }
    }

    #[test]
    fn resolve_prefix_bare_and_ids_with_slashes() {
        let d = dir("resolve");
        let (p, notes) = Providers::from_config(
            &[
                cfg("ollama", "http://localhost:11434/v1", None),
                cfg("siemens", "https://s/v1/", None),
            ],
            Some(("https://s/v1", "NOUS_TEST_UNSET_KEY")),
            &d,
        );
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(p.default_name(), "siemens", "the upstream's base URL");
        let (pr, id) = p.resolve("ollama/nous-qwen3-8b").unwrap();
        assert_eq!((pr.name.as_str(), id.as_str()), ("ollama", "nous-qwen3-8b"));
        let (pr, id) = p.resolve("qwen-3.8-27b").unwrap();
        assert_eq!((pr.name.as_str(), id.as_str()), ("siemens", "qwen-3.8-27b"));
        let (pr, id) = p.resolve("meta/llama-4").unwrap();
        assert_eq!((pr.name.as_str(), id.as_str()), ("siemens", "meta/llama-4"));
        assert_eq!(p.model_ref("siemens", "x"), "x");
        assert_eq!(p.model_ref("ollama", "x"), "ollama/x");
        let (prov, body) = p
            .route_body(&serde_json::json!({"model": "ollama/m", "messages": []}))
            .unwrap();
        assert_eq!(prov.name, "ollama");
        assert_eq!(body["model"], "m");
    }

    #[test]
    fn the_pre_537_config_is_an_implicit_provider() {
        let d = dir("implicit");
        std::env::set_var("NOUS_TEST_IMPLICIT_KEY", "k");
        let (p, _) = Providers::from_config(&[], Some(("https://u/v1", "NOUS_TEST_IMPLICIT_KEY")), &d);
        assert_eq!(p.default_name(), "upstream");
        assert_eq!(p.resolve("qwen").unwrap().0.base_url, "https://u/v1");
        let (none, notes) = Providers::from_config(&[], Some(("https://u/v1", "NOUS_TEST_UNSET_KEY")), &d);
        assert!(none.resolve("qwen").is_none(), "no key, no provider");
        assert_eq!(notes.len(), 1);
    }

    #[test]
    fn invalid_duplicate_and_keyless_providers_are_skipped() {
        let d = dir("skip");
        let mut needs_key = cfg("copilot", "http://127.0.0.1:1/v1", None);
        needs_key.api_key_env = "NOUS_TEST_UNSET_KEY_XYZ".into();
        let mut off = cfg("off", "http://x/v1", None);
        off.enabled = false;
        let (p, notes) = Providers::from_config(
            &[cfg("a/b", "http://x", None), cfg("a", "http://1", None), cfg("a", "http://2", None), needs_key, off],
            None,
            &d,
        );
        assert_eq!(p.list().len(), 1);
        assert_eq!(notes.len(), 3, "{notes:?}");
        assert_eq!(p.default_name(), "a");
    }

    #[test]
    fn copilot_needs_no_url_and_unknown_kinds_are_skipped() {
        let d = dir("kinds");
        let mut cp = cfg("copilot", "", None);
        cp.kind = "copilot".into();
        cp.models = vec!["gpt-6-luna".into()];
        let mut bad = cfg("x", "http://x/v1", None);
        bad.kind = "grpc".into();
        let (p, notes) = Providers::from_config(&[cp, bad, cfg("nourl", "", None)], None, &d);
        assert_eq!(p.list().len(), 1, "{notes:?}");
        assert_eq!(notes.len(), 2);
        assert_eq!(p.declared_or_sdk_models(&p.list()[0]).unwrap(), vec!["gpt-6-luna"]);
    }

    #[test]
    fn an_exhausted_plan_is_over_limit_until_its_reset() {
        let d = dir("quota");
        let (p, _) = Providers::from_config(&[cfg("copilot", "http://c/v1", None)], None, &d);
        let snap = |pct: f64, overage: bool, reset: &str| serde_json::json!({
            "x_copilot": {"quota": {"chat": {
                "remainingPercentage": pct,
                "usageAllowedWithExhaustedQuota": overage,
                "isUnlimitedEntitlement": false,
                "resetDate": reset
            }}}
        });
        p.record_usage("copilot/m", &snap(40.0, false, "2999-01-01T00:00:00Z"));
        assert!(!p.over_limit("copilot/m"));
        p.record_usage("copilot/m", &snap(0.0, true, "2999-01-01T00:00:00Z"));
        assert!(!p.over_limit("copilot/m"), "overage allowed");
        p.record_usage("copilot/m", &snap(0.0, false, "2999-01-01T00:00:00Z"));
        assert!(p.over_limit("copilot/m"), "exhausted until the reset");
        p.record_usage("copilot/m", &snap(0.0, false, "2000-01-01T00:00:00Z"));
        assert!(!p.over_limit("copilot/m"), "the reset date passed");
        assert_eq!(p.json()["providers"][0]["quota_remaining_pct"], 0.0);
    }

    #[test]
    fn quota_errors_stop_the_provider_but_an_out_of_plan_model_does_not() {
        assert!(is_quota_error("HTTP 402: You have exceeded your premium requests quota"));
        assert!(is_quota_error("insufficient_quota"));
        assert!(!is_quota_error("HTTP 402 Payment Required: gold_only (quota)"), "a per-model fact");
        assert!(!is_quota_error("timeout"));
        let d = dir("block");
        let (p, _) = Providers::from_config(
            &[cfg("copilot", "http://c/v1", None), cfg("siemens", "http://s/v1", None)],
            Some(("http://s/v1", "NOUS_TEST_UNSET_KEY")),
            &d,
        );
        assert!(!p.over_limit("copilot/m"));
        p.mark_exhausted("copilot/m");
        assert!(p.over_limit("copilot/m") && p.over_limit("copilot/other"), "the whole provider");
        assert!(!p.over_limit("qwen"), "the free one keeps working");
        assert!(p.json()["providers"][0]["blocked_until"].is_string());
        let (again, _) = Providers::from_config(&[cfg("copilot", "http://c/v1", None)], None, &d);
        assert!(again.over_limit("copilot/m"), "persisted across a restart");
    }

    #[test]
    fn a_paid_plan_stops_at_its_premium_reserve_and_the_overage_is_not_used() {
        let d = dir("premium");
        let mut paid = cfg("copilot", "http://c/v1", None);
        paid.paid = true;
        paid.quota_reserve_pct = 5.0;
        let (p, _) = Providers::from_config(&[paid, cfg("free", "http://f/v1", None)], None, &d);
        let snap = |pct: f64, overage: bool, unlimited: bool| serde_json::json!({
            "x_copilot": {"quota": {"premium_interactions": {
                "remainingPercentage": pct,
                "usageAllowedWithExhaustedQuota": overage,
                "isUnlimitedEntitlement": unlimited,
                "resetDate": "2999-01-01T00:00:00Z"
            }}}
        });
        p.record_usage("copilot/m", &snap(42.0, true, false));
        assert!(!p.over_limit("copilot/m"));
        p.record_usage("copilot/m", &snap(5.0, true, false));
        assert!(p.over_limit("copilot/m"), "at the reserve, overage or not");
        p.record_usage("copilot/m", &snap(0.0, false, true));
        assert!(!p.over_limit("copilot/m"), "an unlimited entitlement passes");
        p.record_usage("free/m", &snap(0.0, false, false));
        assert!(!p.over_limit("free/m"), "a free provider ignores premium snapshots");
        assert_eq!(p.json()["providers"][0]["premium_remaining_pct"], 0.0);
    }

    #[test]
    fn the_cost_tier_is_zero_for_free_providers_and_the_price_rank_for_paid() {
        let d = dir("cost");
        let mut paid = cfg("copilot", "http://c/v1", None);
        paid.paid = true;
        let (p, _) = Providers::from_config(&[cfg("siemens", "http://s/v1", None), paid], None, &d);
        assert_eq!(p.cost_tier("siemens/x"), 0);
        assert_eq!(p.cost_tier("copilot/auto"), UNKNOWN_PRICE);
        p.prices.lock().unwrap().insert("copilot/haiku".into(), price_rank("low"));
        p.prices.lock().unwrap().insert("copilot/fable".into(), price_rank("very_high"));
        assert_eq!((p.cost_tier("copilot/haiku"), p.cost_tier("copilot/fable")), (1, 4));
    }

    #[test]
    fn usage_is_monthly_per_provider_and_the_limit_applies() {
        let d = dir("usage");
        let (p, _) = Providers::from_config(
            &[cfg("copilot", "http://c/v1", Some(100)), cfg("siemens", "http://s/v1", None)],
            Some(("http://s/v1", "NOUS_TEST_UNSET_KEY")),
            &d,
        );
        let month = chrono::Local::now().format("%Y-%m").to_string();
        p.record_usage("copilot/m", &serde_json::json!({"usage": {"prompt_tokens": 60, "completion_tokens": 30}}));
        assert!(!p.over_limit("copilot/m"));
        p.record_usage("copilot/m", &serde_json::json!({}));
        assert_eq!(p.month_usage("copilot", &month).missing, 1);
        p.record_usage("copilot/m", &serde_json::json!({"usage": {"prompt_tokens": 5, "completion_tokens": 5}}));
        assert!(p.over_limit("copilot/m"), "100 tokens reached");
        assert!(!p.over_limit("qwen"), "no limit on siemens");
        let (again, _) = Providers::from_config(
            &[cfg("copilot", "http://c/v1", Some(100))],
            None,
            &d,
        );
        assert_eq!(again.month_usage("copilot", &month).prompt_tokens, 65, "persisted");
        let j = again.json();
        assert_eq!(j["providers"][0]["over_limit"], true);
    }
}
