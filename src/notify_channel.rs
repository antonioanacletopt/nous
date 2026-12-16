/// 5.41: the notification channel — a generic webhook that the
/// daemon calls when something important happens (tuning
/// adjustments, quota warnings, errors, the weekly report). The
/// user configures the endpoint in the config (config.toml
/// [notify] section): a Telegram Bot API URL, a WhatsApp webhook,
/// or any HTTP endpoint. The daemon POSTs the channel's format:
/// the default JSON {ts, kind, mensagem}, or the [notify] payload
/// template (5.47: {mensagem} {kind} {ts} placeholders — Telegram
/// and WhatsApp want their own bodies).
///
/// 5.47: the NAMED channels ([notify.target]) — the assistant
/// sends a message to a contact on the user's request (the notify
/// tool's `para`: "envia X para Y").
///
/// 5.48: the recipient on demand (the contact the user asked
/// for: "envia X para fulano"). 5.49: the channel's secret lives
/// in the VAULT (id `notify:<name>` / `notify:default`) — the
/// config only holds the token_file path (the migration imports
/// and deletes it); the send substitutes `{secret}` (in the url,
/// the header, the payload) with the vault's value.
///
/// The channel is fail-soft: a failure to send never blocks
/// the daemon. The message is logged either way.
use crate::config::{NotifyConfig, NotifyTarget};
use serde::Serialize;

/// The vault id of the DEFAULT channel's secret
pub const DEFAULT_SECRET_ID: &str = "notify:default";

/// The vault id of a named target's secret
fn target_secret_id(name: &str) -> String {
    format!("notify:{}", name.trim())
}

/// 5.49: the channel's secret: the vault first, the file as the
/// fallback (and the migration's source). None = no secret file
/// configured (the channel needs no token)
fn resolve_secret(
    vault: Option<&crate::secrets::SecretStore>,
    token_file: &str,
    id: &str,
) -> Option<String> {
    if token_file.trim().is_empty() {
        return None;
    }
    if let Some(v) = vault {
        if let Ok(Some(t)) = v.retrieve(id) {
            let t = t.trim().to_string();
            if !t.is_empty() {
                return Some(t);
            }
        }
    }
    // the file fallback (pre-migration, or a house without the vault)
    let t = std::fs::read_to_string(token_file.trim()).ok()?;
    let t = t.trim().to_string();
    if t.is_empty() {
        None
    } else {
        Some(t)
    }
}

/// 5.49: `{secret}` in the url / the header / the payload — the
/// token goes where the user put the placeholder (the Telegram
/// token rides in the URL; the WhatsApp Meta one in the header)
fn with_secret(s: &str, secret: Option<&str>) -> String {
    match secret {
        Some(t) => s.replace("{secret}", t),
        None => s.to_string(),
    }
}

/// The notification's payload (the default webhook's body).
#[derive(Serialize)]
pub struct Notification {
    pub ts: i64,
    pub kind: String,
    pub mensagem: String,
}

/// 5.47: the text inside a template, JSON-escaped (the value
/// without the surrounding quotes — the template provides them).
/// A quote, a newline or a backslash in the message would break
/// the channel's JSON body without this
fn json_escaped(s: &str) -> String {
    let v = serde_json::Value::String(s.to_string());
    let raw = v.to_string();
    if raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2 {
        raw[1..raw.len() - 1].to_string()
    } else {
        raw
    }
}

/// 5.47: the webhook's body: the config's template with the
/// placeholders replaced, or the house's default JSON (the
/// Notification struct) when the template is empty. The {ts} is
/// the raw number (no quotes); the text placeholders are
/// JSON-escaped (the template stays valid JSON). 5.48: {destino}
/// = the recipient's address on demand (a chat_id, a phone
/// number, ... — the contact the user asked for)
pub fn render(tpl: &str, kind: &str, msg: &str, destino: &str) -> String {
    let ts = crate::raw::now_ts();
    if tpl.trim().is_empty() {
        let n = Notification {
            ts,
            kind: kind.to_string(),
            mensagem: msg.to_string(),
        };
        return serde_json::to_string(&n).unwrap_or_else(|_| "{}".to_string());
    }
    tpl.replace("{mensagem}", &json_escaped(msg))
        .replace("{kind}", &json_escaped(kind))
        .replace("{destino}", &json_escaped(destino))
        .replace("{ts}", &ts.to_string())
}

/// 5.48: does the channel's payload need a `destino` the caller
/// did not give? (the template addresses the recipient: without
/// it the send would go nowhere)
pub fn needs_destino(tpl: &str) -> bool {
    tpl.contains("{destino}")
}

/// 5.47: one POST to a channel (the endpoint + the optional auth
/// header + the rendered body). The outcome back (the tool and
/// the ticks log it; fail-soft is the caller's call)
fn post(url: &str, header_name: &str, header_value: &str, body: &str) -> Result<(), String> {
    let result = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .and_then(|client| {
            // 5.51: the body is always the house's JSON (the default
            // or the template) — Telegram REQUIRES the header (a
            // body without it is read as form data: "message text
            // is empty", 400); the param-in-url channels (CallMeBot)
            // ignore the body, the header is harmless there
            let mut req = client
                .post(url)
                .header("Content-Type", "application/json")
                .body(body.to_string());
            if !header_name.is_empty() && !header_value.is_empty() {
                req = req.header(header_name, header_value);
            }
            req.send()
        })
        .and_then(|r| r.error_for_status());
    result.map(|_| ()).map_err(|e| format!("send failed: {e}"))
}

/// Send a notification through the configured channel.
/// `cfg` is the [notify] section of the config (None = no
/// channel configured; the notification is logged only).
/// `kind` is the category ("tuning", "quota", "error", ...).
/// `msg` is the human-readable text.
pub fn send(
    cfg: Option<&NotifyConfig>,
    vault: Option<&crate::secrets::SecretStore>,
    kind: &str,
    msg: &str,
    log: &dyn Fn(&str),
) {
    let Some(c) = cfg else {
        // no channel configured: log only (the panel's alerts
        // already carry the message)
        log(&format!("notify ({kind}): {msg}"));
        return;
    };
    if c.url.trim().is_empty() {
        log(&format!("notify ({kind}): {msg}"));
        return;
    }
    let secret = resolve_secret(vault, &c.token_file, DEFAULT_SECRET_ID);
    let url = with_secret(&c.url, secret.as_deref());
    let hv = with_secret(&c.header_value, secret.as_deref());
    let body = render(&with_secret(&c.payload, secret.as_deref()), kind, msg, "");
    match post(&url, &c.header_name, &hv, &body) {
        Ok(()) => log(&format!("notify ({kind}): sent to channel")),
        Err(e) => log(&format!(
            "notify ({kind}): send failed ({e}) — the message is in the log and the panel"
        )),
    }
}

/// 5.47: the named channels' names (the notify tool lists them on
/// a wrong name; never the URLs — they carry tokens). 5.49: the
/// house's own channel ([notify]) is offered as "default" — the
/// user's own telegram is reachable without a target copy
pub fn target_names(cfg: Option<&NotifyConfig>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if cfg.map(|c| !c.url.trim().is_empty()).unwrap_or(false) {
        out.push("default".to_string());
    }
    if let Some(c) = cfg {
        for t in &c.targets {
            out.push(t.name.clone());
        }
    }
    out
}

/// 5.47: send a message through a NAMED channel (the assistant's
/// send on the user's request). The name is matched
/// case-insensitively (the user says "Telegram", the config says
/// "antonio_telegram" — partial match also accepted when unique).
/// The outcome comes back for the tool's answer
pub fn send_to(
    cfg: Option<&NotifyConfig>,
    vault: Option<&crate::secrets::SecretStore>,
    name: &str,
    kind: &str,
    msg: &str,
    destino: &str,
) -> Result<String, String> {
    let want = name.trim().to_lowercase();
    if want.is_empty() {
        return Err("error: missing 'para' (the channel's name)".to_string());
    }
    let Some(c) = cfg else {
        return Err(
            "error: no channels configured ([notify.target] in the config; docs/notify.md)"
                .to_string(),
        );
    };
    // 5.49: the house's own channel ([notify]) — reachable as
    // "default" (the user's own telegram: the report's door, now
    // also the tool's)
    if want == "default" && !c.url.trim().is_empty() {
        let secret = resolve_secret(vault, &c.token_file, DEFAULT_SECRET_ID);
        if (c.url.contains("{secret}")
            || c.header_value.contains("{secret}")
            || c.payload.contains("{secret}"))
            && secret.is_none()
        {
            return Err(format!(
                "error: the default channel has no secret yet (the token goes in the file '{}' and is migrated to the vault at the restart)",
                c.token_file.trim()
            ));
        }
        if needs_destino(&c.payload) && destino.trim().is_empty() {
            return Err(
                "error: the default channel needs a 'destino' (the payload template has {destino})"
                    .to_string(),
            );
        }
        let sd = secret.as_deref();
        let url = with_secret(&c.url, sd);
        let hv = with_secret(&c.header_value, sd);
        let body = render(&with_secret(&c.payload, sd), kind, msg, destino);
        return match post(&url, &c.header_name, &hv, &body) {
            Ok(()) => Ok(
                "the message went to the default channel (the [notify] webhook)"
                    .to_string(),
            ),
            Err(e) => Err(format!(
                "error: the default channel refused the message ({e})"
            )),
        };
    }
    let mut exact: Vec<&NotifyTarget> = c
        .targets
        .iter()
        .filter(|t| t.name.trim().to_lowercase() == want)
        .collect();
    // partial match when the exact name does not exist (one hit
    // only: two partials = ambiguous, the exact name wins anyway)
    if exact.is_empty() {
        let partial: Vec<&NotifyTarget> = c
            .targets
            .iter()
            .filter(|t| t.name.trim().to_lowercase().contains(&want))
            .collect();
        if partial.len() == 1 {
            exact.push(partial[0]);
        }
    }
    if exact.len() != 1 {
        let names = target_names(cfg).join(", ");
        if names.is_empty() {
            return Err("error: no channels configured ([notify.target] in the config; docs/notify.md)".to_string());
        }
        return Err(format!(
            "error: unknown channel '{}' (the configured ones: {names})",
            name.trim()
        ));
    }
    let t = exact.remove(0);
    if t.url.trim().is_empty() {
        return Err(format!("error: the channel '{}' has no url", t.name.trim()));
    }
    // 5.48: the template addresses the recipient: no destino = no
    // place to send (the tool asks the model for the address)
    if needs_destino(&t.payload) && destino.trim().is_empty() {
        return Err(format!(
            "error: the channel '{}' needs a 'destino' (the payload template has {{destino}}: a chat_id, a phone number in international format, ...)",
            t.name.trim()
        ));
    }
    // 5.49: the channel's secret (the vault first; the file is the
    // pre-migration fallback). A target WITHOUT its own token_file
    // inherits the DEFAULT channel's secret (the same bot: the
    // house's telegram token is one vault entry, the contacts'
    // targets share it instead of duplicating it). A template with
    // {secret} and no secret = a clean refusal (the token was
    // never given)
    let own_id = target_secret_id(&t.name);
    let (token_file, secret_id): (&str, &str) = if t.token_file.trim().is_empty() {
        // the inheritance: the default channel's secret file
        // decides (the vault id is the default's)
        (c.token_file.as_str(), DEFAULT_SECRET_ID)
    } else {
        (t.token_file.as_str(), own_id.as_str())
    };
    let secret = resolve_secret(vault, token_file, secret_id);
    if needs_secret(t) && secret.is_none() {
        return Err(format!(
            "error: the channel '{}' has no secret yet (the url/payload/header has {{secret}}; the token goes in the file '{}' and is migrated to the vault at the restart, or the user gives it and it is stored)",
            t.name.trim(),
            token_file.trim()
        ));
    }
    let secret_d = secret.as_deref();
    let url = with_secret(&t.url, secret_d);
    let hv = with_secret(&t.header_value, secret_d);
    let body = render(&with_secret(&t.payload, secret_d), kind, msg, destino);
    match post(&url, &t.header_name, &hv, &body) {
        Ok(()) => Ok(format!("the message went to the channel '{}'", t.name.trim())),
        Err(e) => Err(format!(
            "error: the channel '{}' refused the message ({e})",
            t.name.trim()
        )),
    }
}

/// 5.49: does the channel need a secret? (a {secret} in the url,
/// the header value or the payload)
fn needs_secret(t: &NotifyTarget) -> bool {
    t.url.contains("{secret}")
        || t.header_value.contains("{secret}")
        || t.payload.contains("{secret}")
}

/// 5.49: the migration of the notify channels' secrets — the same
/// rule as the MCP tokens: the file's value goes to the vault (the
/// id: `notify:<name>` for a target, `notify:default` for the
/// [notify] section) and the plaintext file is removed. Idempotent:
/// a vault that already holds the id still removes the file (the
/// plaintext is redundant); a missing/empty file = nothing to do
pub fn migrate_notify_to_vault(
    cfg: Option<&NotifyConfig>,
    vault: &crate::secrets::SecretStore,
    log: &dyn Fn(&str),
) {
    let Some(c) = cfg else {
        return;
    };
    let import = |token_file: &str, id: &str, name: &str| {
        if token_file.trim().is_empty() {
            return;
        }
        let path = std::path::PathBuf::from(token_file.trim());
        if !path.is_file() {
            return;
        }
        let in_vault = vault.retrieve(id).ok().flatten().is_some();
        if in_vault {
            let _ = std::fs::remove_file(&path);
            log(&format!("vault: the channel '{name}' is already in the vault; the plaintext file removed"));
            return;
        }
        let Ok(value) = std::fs::read_to_string(&path) else {
            return;
        };
        let value = value.trim().to_string();
        if value.is_empty() {
            return;
        }
        if vault.store_scoped(id, "", &value).is_ok() {
            let _ = std::fs::remove_file(&path);
            log(&format!("vault: the channel '{name}' imported and the plaintext file removed"));
        } else {
            log(&format!("vault: the import of the channel '{name}' failed (the file stays)"));
        }
    };
    import(&c.token_file, DEFAULT_SECRET_ID, "[notify]");
    for t in &c.targets {
        let id = target_secret_id(&t.name);
        import(&t.token_file, &id, t.name.trim());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn the_default_payload_is_the_json_of_the_three_fields() {
        let body = render("", "tuning", "ola mundo", "");
        let v: serde_json::Value = serde_json::from_str(&body).expect("valid json");
        assert_eq!(v["kind"], "tuning");
        assert_eq!(v["mensagem"], "ola mundo");
        assert!(v["ts"].is_i64());
    }

    #[test]
    fn the_template_uses_the_placeholders_and_stays_valid_json() {
        let tpl = r#"{"chat_id": 42, "text": "[{kind}] {mensagem}"}"#;
        let body = render(tpl, "tuning", "linha 1\nlinha \"2\"", "");
        let v: serde_json::Value =
            serde_json::from_str(&body).expect("the escaped body is valid json");
        assert_eq!(v["chat_id"], 42);
        assert_eq!(v["text"], "[tuning] linha 1\nlinha \"2\"");
    }

    #[test]
    fn the_destino_placeholder_carries_the_contact() {
        // 5.48: the recipient on demand (the contact the user asked
        // for: "envia X para fulano") — the channel's payload is
        // addressed at send time
        let tpl = r#"{"messaging_product":"whatsapp","to":"{destino}","type":"text","text":{"body":"{mensagem}"}}"#;
        assert!(needs_destino(tpl), "the template declares the need");
        let body = render(tpl, "mensagem", "ola fulano", "+351912345678");
        let v: serde_json::Value =
            serde_json::from_str(&body).expect("valid json");
        assert_eq!(v["to"], "+351912345678");
        assert_eq!(v["text"]["body"], "ola fulano");
        let fixed = r#"{"chat_id": 42, "text": "{mensagem}"}"#;
        assert!(!needs_destino(fixed), "a fixed-contact channel does not");
    }

    #[test]
    fn the_ts_placeholder_is_the_raw_number() {
        let body = render("ts={ts}", "k", "m", "");
        assert!(body.starts_with("ts="));
        let n: i64 = body[3..].parse().expect("the raw unix ts");
        assert!(n > 1_700_000_000);
    }

    #[test]
    fn send_to_matches_the_name_case_insensitively() {
        let cfg = NotifyConfig {
            targets: vec![NotifyTarget {
                name: "Antonio_Telegram".to_string(),
                url: "https://example.invalid/post".to_string(),
                header_name: String::new(),
                header_value: String::new(),
                payload: String::new(),
                token_file: String::new(),
            }],
            ..Default::default()
        };
        // the resolution happens before any HTTP: a wrong name is
        // refused with the configured names in the message
        let e = send_to(Some(&cfg), None, "antonio_telegram_xyz", "k", "m", "").unwrap_err();
        assert!(e.contains("unknown channel") && e.contains("Antonio_Telegram"), "{e}");
        // an empty channel list reads the same way
        let empty = NotifyConfig::default();
        let e = send_to(Some(&empty), None, "x", "k", "m", "").unwrap_err();
        assert!(e.contains("no channels configured"), "{e}");
        // no config at all: the same door
        let e = send_to(None, None, "x", "k", "m", "").unwrap_err();
        assert!(e.contains("no channels configured"), "{e}");
    }

    #[test]
    fn a_channel_without_url_is_refused_cleanly() {
        let cfg = NotifyConfig {
            targets: vec![NotifyTarget {
                name: "vazio".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let e = send_to(Some(&cfg), None, "vazio", "k", "m", "").unwrap_err();
        assert!(e.contains("has no url"), "{e}");
    }

    #[test]
    fn a_destino_channel_refuses_the_send_without_the_address() {
        // 5.48: the template addresses the recipient; no destino =
        // a clean refusal BEFORE any HTTP (the model then asks for
        // the address or looks it up in the taught contacts)
        let cfg = NotifyConfig {
            targets: vec![NotifyTarget {
                name: "meta_whatsapp".to_string(),
                url: "https://graph.facebook.com/v21.0/x/messages".to_string(),
                payload: r#"{"messaging_product":"whatsapp","to":"{destino}","type":"text","text":{"body":"{mensagem}"}}"#.to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let e = send_to(Some(&cfg), None, "meta_whatsapp", "k", "m", "").unwrap_err();
        assert!(e.contains("needs a 'destino'"), "{e}");
    }

    // 5.49: the channels' secrets live in the vault — the migration
    // imports the token file (id notify:<name>) and deletes the
    // plaintext; idempotent
    #[test]
    fn the_migration_moves_the_channel_secrets_to_the_vault() {
        let dir =
            std::env::temp_dir().join(format!("nous-notify-vaultmig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let vault = crate::secrets::SecretStore::open(&dir).unwrap();
        let tok_default = dir.join("telegram_default.txt");
        let tok_target = dir.join("telegram_target.txt");
        std::fs::write(&tok_default, "BOT-TOKEN-1").unwrap();
        std::fs::write(&tok_target, "BOT-TOKEN-2").unwrap();
        let cfg = NotifyConfig {
            url: "https://api.telegram.org/bot{secret}/sendMessage".to_string(),
            token_file: tok_default.to_string_lossy().to_string(),
            targets: vec![NotifyTarget {
                name: "antonio_telegram".to_string(),
                url: "https://api.telegram.org/bot{secret}/sendMessage".to_string(),
                payload: r#"{"chat_id": 42, "text": "{mensagem}"}"#.to_string(),
                token_file: tok_target.to_string_lossy().to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let logs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        {
            let l = logs.clone();
            migrate_notify_to_vault(Some(&cfg), &vault, &move |m| {
                l.lock().unwrap().push(m.to_string())
            });
        }
        // the values are IN the vault...
        assert_eq!(
            vault.retrieve(DEFAULT_SECRET_ID).unwrap().as_deref(),
            Some("BOT-TOKEN-1")
        );
        assert_eq!(
            vault.retrieve("notify:antonio_telegram").unwrap().as_deref(),
            Some("BOT-TOKEN-2")
        );
        // ...and NO plaintext survives
        assert!(!tok_default.exists() && !tok_target.exists());
        // idempotent: a second run finds the vault holding everything
        {
            let l = logs.clone();
            migrate_notify_to_vault(Some(&cfg), &vault, &move |m| {
                l.lock().unwrap().push(m.to_string())
            });
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 5.49: the {secret} resolution — the vault first, the file as
    // the pre-migration fallback; a {secret} channel with no token
    // anywhere refuses cleanly BEFORE any HTTP
    #[test]
    fn the_secret_resolves_from_the_vault_and_the_refusal_is_clean() {
        let dir =
            std::env::temp_dir().join(format!("nous-notify-secret-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let vault = crate::secrets::SecretStore::open(&dir).unwrap();
        let tok = dir.join("bot.txt");
        // the vault is empty: the file fallback answers
        std::fs::write(&tok, "BOT-TOKEN-FILE").unwrap();
        let got = resolve_secret(
            Some(&vault),
            tok.to_string_lossy().as_ref(),
            "notify:antonio_telegram",
        );
        assert_eq!(got.as_deref(), Some("BOT-TOKEN-FILE"));
        // the vault value wins over the file once migrated
        vault
            .store_scoped("notify:antonio_telegram", "", "BOT-TOKEN-VAULT")
            .unwrap();
        let got = resolve_secret(
            Some(&vault),
            tok.to_string_lossy().as_ref(),
            "notify:antonio_telegram",
        );
        assert_eq!(got.as_deref(), Some("BOT-TOKEN-VAULT"));
        // the substitution in the url (the Telegram token rides in it)
        let url = with_secret("https://api.telegram.org/bot{secret}/sendMessage", got.as_deref());
        assert_eq!(
            url,
            "https://api.telegram.org/botBOT-TOKEN-VAULT/sendMessage"
        );
        // a {secret} channel with NO secret anywhere: the clean
        // refusal (before any HTTP). A DIFFERENT target (its vault
        // id untouched, the token file missing) — the one above has
        // the value in the vault and would send for real
        let cfg = NotifyConfig {
            targets: vec![NotifyTarget {
                name: "sem_token".to_string(),
                url: "https://example.invalid/bot{secret}/sendMessage".to_string(),
                payload: r#"{"chat_id": 42, "text": "{mensagem}"}"#.to_string(),
                token_file: dir.join("nao-existe.txt").to_string_lossy().to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let e = send_to(Some(&cfg), Some(&vault), "sem_token", "k", "m", "").unwrap_err();
        assert!(e.contains("has no secret yet"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 5.49: the house's own channel ([notify]) is reachable as
    // "default" — the user's telegram via the tool ("envia X para
    // o meu telegram"), no target copy of the token needed
    #[test]
    fn the_default_channel_is_reachable_as_default() {
        let dir =
            std::env::temp_dir().join(format!("nous-notify-defch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let vault = crate::secrets::SecretStore::open(&dir).unwrap();
        // no file, no vault entry: the refusal BEFORE any HTTP
        let cfg = NotifyConfig {
            url: "https://example.invalid/bot{secret}/sendMessage".to_string(),
            payload: r#"{"chat_id": 42, "text": "{mensagem}"}"#.to_string(),
            token_file: dir.join("telegram.txt").to_string_lossy().to_string(),
            ..Default::default()
        };
        // the names offered include default (never the urls)
        let names = target_names(Some(&cfg));
        assert!(names.contains(&"default".to_string()), "{names:?}");
        let e = send_to(Some(&cfg), Some(&vault), "default", "k", "m", "").unwrap_err();
        assert!(e.contains("has no secret yet"), "{e}");
        // the vault resolves it (the migrated state); the url gets
        // the value — the post goes to example.invalid (fails
        // cleanly offline: the refusal is the SEND error, not the
        // secret error)
        vault.store_scoped(DEFAULT_SECRET_ID, "", "BOT-TOKEN").unwrap();
        let r = send_to(Some(&cfg), Some(&vault), "default", "k", "m", "");
        let Err(e) = r else {
            panic!("example.invalid must fail (offline-safe)");
        };
        assert!(!e.contains("has no secret yet"), "the secret resolved: {e}");
        // no config at all: default is not reachable
        let e = send_to(None, None, "default", "k", "m", "").unwrap_err();
        assert!(e.contains("no channels configured"), "{e}");
        // a config with an EMPTY url: nothing usable — the same
        // clean door (default is not offered with no url)
        let empty = NotifyConfig::default();
        let e = send_to(Some(&empty), None, "default", "k", "m", "").unwrap_err();
        assert!(e.contains("no channels configured"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 5.49b: a target WITHOUT its own token_file inherits the
    // DEFAULT channel's secret (the house's bot: one vault entry,
    // the contacts' targets share it instead of duplicating)
    #[test]
    fn a_target_without_own_token_inherits_the_default_secret() {
        let dir =
            std::env::temp_dir().join(format!("nous-notify-inherit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let vault = crate::secrets::SecretStore::open(&dir).unwrap();
        // FIRST the refusal (the vault is empty: nothing to inherit)
        let cfg2 = NotifyConfig {
            url: "https://example.invalid/bot{secret}/sendMessage".to_string(),
            token_file: dir.join("nao-existe.txt").to_string_lossy().to_string(),
            targets: vec![NotifyTarget {
                name: "sem_token".to_string(),
                url: "https://example.invalid/bot{secret}/sendMessage".to_string(),
                payload: r#"{"chat_id": 1, "text": "{mensagem}"}"#.to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let e = send_to(Some(&cfg2), Some(&vault), "sem_token", "k", "m", "").unwrap_err();
        assert!(e.contains("has no secret yet"), "{e}");
        // THEN the inheritance: the default secret stored, the
        // target without its own token resolves it (the failure is
        // the SEND — the offline host — never the secret)
        vault.store_scoped(DEFAULT_SECRET_ID, "", "SHARED-TOKEN").unwrap();
        let cfg = NotifyConfig {
            url: "https://example.invalid/bot{secret}/sendMessage".to_string(),
            payload: r#"{"chat_id": 1, "text": "{mensagem}"}"#.to_string(),
            token_file: dir.join("telegram.txt").to_string_lossy().to_string(),
            targets: vec![NotifyTarget {
                name: "fulano_telegram".to_string(),
                url: "https://example.invalid/bot{secret}/sendMessage".to_string(),
                payload: r#"{"chat_id": 99, "text": "{mensagem}"}"#.to_string(),
                // no token_file: inherits the default's
                ..Default::default()
            }],
            ..Default::default()
        };
        let e = send_to(Some(&cfg), Some(&vault), "fulano_telegram", "k", "m", "").unwrap_err();
        assert!(
            !e.contains("has no secret yet"),
            "the inherited token resolved: {e}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
