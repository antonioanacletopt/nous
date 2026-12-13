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
}

fn default_true() -> bool {
    true
}

fn default_kind() -> String {
    "openai".to_string()
}

#[derive(Debug, Clone)]
pub struct Provider {
    pub name: String,
    pub kind: String,
    pub base_url: String,
    pub models: Vec<String>,
    pub api_key: String,
    pub monthly_token_limit: Option<u64>,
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
}

pub struct Providers {
    list: Vec<Provider>,
    default: String,
    data_dir: PathBuf,
    usage: Mutex<UsageFile>,
    usage_path: PathBuf,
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
            }],
            default: name.to_string(),
            data_dir: data_dir.to_path_buf(),
            usage: Mutex::new(UsageFile::default()),
            usage_path: data_dir.join("provider_usage.json"),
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
        crate::copilot::chat(p, &self.data_dir, body, timeout)
    }

    /// The catalog of a provider that has no HTTP listing ("copilot",
    /// or a declared `models`)
    pub fn declared_or_sdk_models(&self, p: &Provider) -> Result<Vec<String>> {
        if p.kind == "copilot" {
            crate::copilot::models(p, &self.data_dir)
        } else {
            Ok(p.models.clone())
        }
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
        // (Copilot: the "chat" quota snapshot)
        let chat = response.pointer("/x_copilot/quota/chat");
        if let Some(q) = chat.filter(|q| q.is_object()) {
            let pname = self.provider_of(model_ref).unwrap_or_default();
            f.quota.insert(
                pname,
                Quota {
                    remaining_pct: q["remainingPercentage"].as_f64().unwrap_or(100.0),
                    allowed_when_exhausted: q["usageAllowedWithExhaustedQuota"]
                        .as_bool()
                        .unwrap_or(false)
                        || q["isUnlimitedEntitlement"].as_bool().unwrap_or(false),
                    reset: q["resetDate"].as_str().unwrap_or_default().to_string(),
                },
            );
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
        // the plan's reported allowance first (the real one): exhausted
        // and not served past it = skipped until the reset date
        if let Some(q) = self.quota(&p.name) {
            let now = chrono::Utc::now().to_rfc3339();
            if q.remaining_pct <= 0.0 && !q.allowed_when_exhausted && (q.reset.is_empty() || q.reset > now) {
                return true;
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
                serde_json::json!({
                    "name": p.name,
                    "kind": p.kind,
                    "base_url": p.base_url,
                    "quota_remaining_pct": q.as_ref().map(|q| q.remaining_pct),
                    "quota_reset": q.as_ref().map(|q| q.reset.clone()),
                    "default": p.name == self.default,
                    "monthly_token_limit": p.monthly_token_limit,
                    "month": month,
                    "prompt_tokens": u.prompt_tokens,
                    "completion_tokens": u.completion_tokens,
                    "responses_with_usage": u.observed,
                    "responses_without_usage": u.missing,
                    "over_limit": p.monthly_token_limit.is_some_and(|l| {
                        u.prompt_tokens.saturating_add(u.completion_tokens) >= l
                    }),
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
