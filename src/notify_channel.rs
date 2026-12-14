/// 5.41: the notification channel — a generic webhook that the
/// daemon calls when something important happens (tuning
/// adjustments, quota warnings, errors). The user configures
/// the endpoint in the config (config.toml [notify] section):
/// a Telegram Bot API URL, a WhatsApp webhook, or any HTTP
/// endpoint. The daemon POSTs a JSON body with the message.
///
/// The channel is fail-soft: a failure to send never blocks
/// the daemon. The message is logged either way.
use crate::config::NotifyConfig;
use serde::Serialize;

/// The notification's payload (the webhook's body).
#[derive(Serialize)]
pub struct Notification {
    pub ts: i64,
    pub kind: String,
    pub mensagem: String,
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
    let n = Notification {
        ts: crate::raw::now_ts(),
        kind: kind.to_string(),
        mensagem: msg.to_string(),
    };
    let body = match serde_json::to_string(&n) {
        Ok(b) => b,
        Err(e) => {
            log(&format!("notify: serialize failed: {e}"));
            return;
        }
    };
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
    // send the POST (blocking; the sleep's thread can afford it)
    let result = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .and_then(|client| {
            let mut req = client.post(&c.url).body(body);
            if !c.header_name.is_empty() && !c.header_value.is_empty() {
                req = req.header(&c.header_name, &c.header_value);
            }
            req.send()
        })
        .and_then(|r| r.error_for_status());
    match result {
        Ok(_) => log(&format!("notify ({kind}): sent to channel")),
        Err(e) => log(&format!(
            "notify ({kind}): send failed ({e}) — the message is in the log and the panel"
        )),
    }
}
