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
/// The channel is fail-soft: a failure to send never blocks
/// the daemon. The message is logged either way.
use crate::config::{NotifyConfig, NotifyTarget};
use serde::Serialize;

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
            let mut req = client.post(url).body(body.to_string());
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
    let body = render(&c.payload, kind, msg, "");
    match post(&c.url, &c.header_name, &c.header_value, &body) {
        Ok(()) => log(&format!("notify ({kind}): sent to channel")),
        Err(e) => log(&format!(
            "notify ({kind}): send failed ({e}) — the message is in the log and the panel"
        )),
    }
}

/// 5.47: the named channels' names (the notify tool lists them on
/// a wrong name; never the URLs — they carry tokens)
pub fn target_names(cfg: Option<&NotifyConfig>) -> Vec<String> {
    cfg.map(|c| c.targets.iter().map(|t| t.name.clone()).collect())
        .unwrap_or_default()
}

/// 5.47: send a message through a NAMED channel (the assistant's
/// send on the user's request). The name is matched
/// case-insensitively (the user says "Telegram", the config says
/// "antonio_telegram" — partial match also accepted when unique).
/// The outcome comes back for the tool's answer
pub fn send_to(
    cfg: Option<&NotifyConfig>,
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
    let body = render(&t.payload, kind, msg, destino);
    match post(&t.url, &t.header_name, &t.header_value, &body) {
        Ok(()) => Ok(format!("the message went to the channel '{}'", t.name.trim())),
        Err(e) => Err(format!(
            "error: the channel '{}' refused the message ({e})",
            t.name.trim()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            }],
            ..Default::default()
        };
        // the resolution happens before any HTTP: a wrong name is
        // refused with the configured names in the message
        let e = send_to(Some(&cfg), "antonio_telegram_xyz", "k", "m", "").unwrap_err();
        assert!(e.contains("unknown channel") && e.contains("Antonio_Telegram"), "{e}");
        // an empty channel list reads the same way
        let empty = NotifyConfig::default();
        let e = send_to(Some(&empty), "x", "k", "m", "").unwrap_err();
        assert!(e.contains("no channels configured"), "{e}");
        // no config at all: the same door
        let e = send_to(None, "x", "k", "m", "").unwrap_err();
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
        let e = send_to(Some(&cfg), "vazio", "k", "m", "").unwrap_err();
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
        let e = send_to(Some(&cfg), "meta_whatsapp", "k", "m", "").unwrap_err();
        assert!(e.contains("needs a 'destino'"), "{e}");
    }
}
