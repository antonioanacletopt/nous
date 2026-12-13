//! 5.37: the GitHub Copilot provider, through the official SDK
//! (`copilot-sdk`).
//!
//! The SDK drives the Copilot agent runtime; Nous uses it as a model
//! provider only. Each request is one short session in
//! `ClientMode::Empty` with NO tools and every permission denied: the
//! Copilot runtime only generates text, and the tools stay the
//! daemon's (the daemon decides, executes and audits them). A request
//! that carries tools or images is refused with a clear error, so the
//! router's fallback takes over (declare a Copilot model in
//! `capabilities.tools` only when this adapter grows tool calls).
//!
//! The runtime runs as a CHILD PROCESS (stdio): a crash of the
//! Copilot runtime never takes the daemon down. Its state lives in
//! `<data>/copilot` (isolated from any other Copilot install).
//! Authentication: the provider's `api_key_env` token when set, else
//! the GitHub account already signed in on the machine (e.g. `gh`).
//!
//! The response is OpenAI-shaped (the rest of the daemon is unchanged)
//! plus `x_copilot`: the reported cost and the plan's quota snapshots
//! (the REAL allowance from GitHub, used to stop routing to an
//! exhausted plan).
use crate::providers::Provider;
use anyhow::{anyhow, Result};
use serde_json::{json, Value as J};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

fn runtime() -> Result<&'static tokio::runtime::Runtime> {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    if let Some(rt) = RT.get() {
        return Ok(rt);
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("nous-copilot")
        .build()
        .map_err(|e| anyhow!("copilot: async runtime: {e}"))?;
    Ok(RT.get_or_init(|| rt))
}

/// one SDK client per provider (started on first use, reused)
fn client(p: &Provider, data_dir: &Path) -> Result<copilot_sdk::Client> {
    static CLIENTS: OnceLock<Mutex<HashMap<String, copilot_sdk::Client>>> = OnceLock::new();
    let map = CLIENTS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(c) = map.lock().unwrap_or_else(|e| e.into_inner()).get(&p.name) {
        return Ok(c.clone());
    }
    let home = data_dir.join("copilot").join(&p.name);
    std::fs::create_dir_all(&home).map_err(|e| anyhow!("copilot: state dir: {e}"))?;
    let runtime_conn = copilot_sdk::RuntimeConnection::SpawnedStdio(
        copilot_sdk::SpawnedProcessOptions::new().with_owned(|o| o.with_base_directory(home)),
    );
    let token = p.api_key.clone();
    let opts = copilot_sdk::ClientOptions::new(copilot_sdk::ClientMode::Empty)
        .with_runtime(runtime_conn)
        .with_github(|g| {
            if token.is_empty() {
                g.with_use_logged_in_user(true)
            } else {
                g.with_token(token).with_use_logged_in_user(false)
            }
        });
    let c = runtime()?
        .block_on(copilot_sdk::Client::start(opts))
        .map_err(|e| anyhow!("copilot: start: {e}"))?;
    map.lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(p.name.clone(), c.clone());
    Ok(c)
}

/// The text of one OpenAI message's content (a string, or the text
/// parts of an array). An image part is an error (not supported here)
fn content_text(content: &J) -> Result<String> {
    match content {
        J::String(s) => Ok(s.clone()),
        J::Array(parts) => {
            let mut out = Vec::new();
            for part in parts {
                if part.get("type").and_then(|t| t.as_str()) == Some("image_url")
                    || part.get("image_url").is_some()
                {
                    return Err(anyhow!("copilot provider: images are not supported by this adapter"));
                }
                if let Some(t) = part.get("text").and_then(|t| t.as_str()) {
                    out.push(t.to_string());
                }
            }
            Ok(out.join("\n"))
        }
        J::Null => Ok(String::new()),
        other => Ok(other.to_string()),
    }
}

/// The (system message, prompt) of an OpenAI chat body. One user
/// message = the prompt as-is; a conversation = a labeled transcript
/// whose last user turn is the one to answer
pub fn prompt_of(body: &J) -> Result<(String, String)> {
    if body
        .get("tools")
        .and_then(|t| t.as_array())
        .is_some_and(|t| !t.is_empty())
    {
        return Err(anyhow!("copilot provider: tool calls are not supported by this adapter"));
    }
    let msgs = body
        .get("messages")
        .and_then(|m| m.as_array())
        .ok_or_else(|| anyhow!("copilot provider: no messages"))?;
    let mut system = Vec::new();
    let mut turns: Vec<(String, String)> = Vec::new();
    for m in msgs {
        let role = m.get("role").and_then(|r| r.as_str()).unwrap_or("user");
        let text = content_text(m.get("content").unwrap_or(&J::Null))?;
        if role == "system" {
            system.push(text);
        } else if !text.trim().is_empty() {
            turns.push((role.to_string(), text));
        }
    }
    let prompt = match turns.as_slice() {
        [] => return Err(anyhow!("copilot provider: empty conversation")),
        [(_, only)] => only.clone(),
        _ => {
            let mut t = String::from("Conversation so far:\n");
            for (role, text) in &turns {
                t.push_str(&format!("[{role}]\n{text}\n\n"));
            }
            t.push_str("Answer the last [user] message.");
            t
        }
    };
    Ok((system.join("\n\n"), prompt))
}

/// One chat completion through Copilot (blocking: the daemon's
/// request threads are plain threads; the SDK's async work runs on
/// this module's runtime)
pub fn chat(p: &Provider, data_dir: &Path, body: &J, timeout: Duration) -> Result<J> {
    let (system, prompt) = prompt_of(body)?;
    let model = body
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or_default()
        .to_string();
    let c = client(p, data_dir)?;
    runtime()?.block_on(async move {
        let mut opts = copilot_sdk::CreateSessionOptions::default()
            .with_tools(|t| t.with_available_tools(Vec::<String>::new()))
            .with_permissions(|g| g.deny_all_permissions());
        if !model.is_empty() && model != "auto" {
            opts = opts.with_model(model.clone());
        }
        if !system.is_empty() {
            opts = opts.with_system_message(
                copilot_sdk::SystemMessageConfig::new().with_content(system),
            );
        }
        let session = c
            .create_session(opts)
            .await
            .map_err(|e| anyhow!("copilot: session: {e}"))?;
        let mut sub = session.subscribe();
        let reply = session
            .send_and_wait(copilot_sdk::MessageOptions::from(prompt).with_wait_timeout(timeout))
            .await;
        let mut input = 0i64;
        let mut output = 0i64;
        let mut seen_usage = false;
        let mut cost = 0f64;
        let mut quota = J::Null;
        let mut response_model = J::Null;
        while let Ok(Ok(ev)) =
            tokio::time::timeout(Duration::from_millis(300), sub.recv()).await
        {
            if ev.event_type == "assistant.usage" {
                seen_usage = true;
                input += ev.data["inputTokens"].as_i64().unwrap_or(0);
                output += ev.data["outputTokens"].as_i64().unwrap_or(0);
                cost += ev.data["cost"].as_f64().unwrap_or(0.0);
                if !ev.data["quotaSnapshots"].is_null() {
                    quota = ev.data["quotaSnapshots"].clone();
                }
                response_model = ev.data["responseModel"].clone();
            }
        }
        let _ = session.disconnect().await;
        let reply = reply.map_err(|e| anyhow!("copilot: {e}"))?;
        let content = reply
            .as_ref()
            .and_then(|e| e.data.get("content"))
            .and_then(|c| c.as_str())
            .unwrap_or_default()
            .to_string();
        let mut out = json!({
            "model": if model.is_empty() { response_model.clone() } else { json!(model) },
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": content},
                "finish_reason": "stop"
            }],
            "x_copilot": {"cost": cost, "quota": quota, "response_model": response_model}
        });
        if seen_usage {
            out["usage"] = json!({
                "prompt_tokens": input,
                "completion_tokens": output,
                "total_tokens": input + output
            });
        }
        Ok(out)
    })
}

/// The catalog: the provider's declared models, else the SDK's list,
/// each with its price rank when the plan tells it (the "auto" entry
/// and the declared models have none)
pub fn models(p: &Provider, data_dir: &Path) -> Result<Vec<(String, Option<u8>)>> {
    if !p.models.is_empty() {
        return Ok(p.models.iter().map(|m| (m.clone(), None)).collect());
    }
    let c = client(p, data_dir)?;
    let list = runtime()?
        .block_on(c.list_models())
        .map_err(|e| anyhow!("copilot: models: {e}"))?;
    Ok(list
        .into_iter()
        .map(|m| {
            // the category's wire name ("low", "veryHigh"), never Debug
            let price = m
                .model_picker_price_category
                .as_ref()
                .and_then(|c| serde_json::to_value(c).ok())
                .and_then(|v| v.as_str().map(crate::providers::price_rank));
            (m.id, price)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_message_is_the_prompt_and_the_system_is_separate() {
        let (s, p) = prompt_of(&json!({"messages": [
            {"role": "system", "content": "be brief"},
            {"role": "user", "content": "hi"}
        ]}))
        .unwrap();
        assert_eq!((s.as_str(), p.as_str()), ("be brief", "hi"));
    }

    #[test]
    fn a_conversation_becomes_a_labeled_transcript() {
        let (_, p) = prompt_of(&json!({"messages": [
            {"role": "user", "content": "a"},
            {"role": "assistant", "content": [{"type": "text", "text": "b"}]},
            {"role": "user", "content": "c"}
        ]}))
        .unwrap();
        assert!(p.contains("[user]\na") && p.contains("[assistant]\nb") && p.ends_with("Answer the last [user] message."));
    }

    #[test]
    fn tools_and_images_are_refused() {
        assert!(prompt_of(&json!({"tools": [{"type": "function"}], "messages": [{"role": "user", "content": "x"}]})).is_err());
        assert!(prompt_of(&json!({"tools": [], "messages": [{"role": "user", "content": "x"}]})).is_ok());
        assert!(prompt_of(&json!({"messages": [{"role": "user", "content": [{"type": "image_url", "image_url": {"url": "data:"}}]}]})).is_err());
        assert!(prompt_of(&json!({"messages": []})).is_err());
    }
}
