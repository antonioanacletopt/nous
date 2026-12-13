//! 5.37: the GitHub Copilot provider, through the official SDK
//! (`copilot-sdk`).
//!
//! The SDK drives the Copilot agent runtime; Nous uses it as a model
//! provider only. Each request is one short session in
//! `ClientMode::Empty` with every permission denied: the Copilot
//! runtime never acts on its own. Since 5.39d the session receives the
//! request's tools as EXTERNAL definitions (the runtime's built-ins are
//! blocked by name) and the daemon services them: the tools stay the
//! daemon's (the daemon decides, executes and audits them — the shell's
//! authorization, the edit review, the approvals, the sub-agents; the
//! runtime has none of that). The round-trips (tool calls + results)
//! happen INSIDE the session: a `copilot_chat` call is one complete
//! conversation turn, and the response is the final text
//! (OpenAI-shaped). The `task` tool (sub-agent) is never offered to
//! this provider (the sub-agent's loop re-enters the daemon; the
//! SDK's handler model would run it in the child process — refused).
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
use crate::providers::{Provider, ToolExec};
use anyhow::{anyhow, Result};
use serde_json::{json, Value as J};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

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
/// whose last user turn is the one to answer. A request that carries
/// tools without an execution (the provider's door without the
/// daemon's) is refused: the model would call tools that nobody
/// services
pub fn prompt_of(body: &J, has_tools: bool) -> Result<(String, String)> {
    let tools = body
        .get("tools")
        .and_then(|t| t.as_array())
        .is_some_and(|t| !t.is_empty());
    if tools && !has_tools {
        return Err(anyhow!(
            "copilot provider: the request has tools but no execution (the provider's door)"
        ));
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

/// The OpenAI tool definitions -> the SDK's external tool definitions.
/// The request's tools are the daemon's: a name that collides with a
/// runtime BUILT-IN overrides it (the daemon is the one that executes
/// it). The `task` tool (sub-agent) is DROPPED: the sub-agent's loop
/// re-enters the daemon and the SDK's handler model would run it in
/// the child process (refused — the daemon stays the only executor)
pub fn to_sdk_tools(tools: &[J]) -> Vec<copilot_sdk::Tool> {
    let builtins: std::collections::HashSet<String> =
        crate::tools::builtin_defs().into_iter().map(|d| d.name).collect();
    let mut out: Vec<copilot_sdk::Tool> = Vec::new();
    for t in tools {
        let f = t.get("function").cloned().unwrap_or_else(|| json!({}));
        let name = f.get("name").and_then(|n| n.as_str()).unwrap_or_default();
        if name.is_empty() || name == "task" {
            continue;
        }
        let description = f
            .get("description")
            .and_then(|d| d.as_str())
            .unwrap_or_default()
            .to_string();
        let params = f
            .get("parameters")
            .cloned()
            .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
        let mut tool = copilot_sdk::Tool::new(name)
            .with_description(description)
            .with_parameters(params);
        if builtins.contains(name) {
            // the request's definition REPLACES the runtime's
            // built-in of the same name (the daemon executes it)
            tool = tool.with_overrides_built_in_tool(true);
        }
        out.push(tool);
    }
    out
}

/// The built-in tool names (blocked for the session: the request's
/// tools are the daemon's — the runtime's own would run without the
/// daemon's policy)
fn builtin_names() -> Vec<String> {
    crate::tools::builtin_defs().into_iter().map(|d| d.name).collect()
}

/// The SDK handler for the session's external tools: the daemon's
/// `ToolExec` (its run_tool + the approval's resolution). `Err` never
/// happens: the daemon's execution already returns the error as text
/// (the model reads it and adapts, as in the chat's loop)
struct ExecHandler {
    exec: ToolExec,
}

#[async_trait::async_trait]
impl copilot_sdk::tool::ToolHandler for ExecHandler {
    async fn call(&self, inv: copilot_sdk::types::ToolInvocation) -> Result<copilot_sdk::types::ToolResult, copilot_sdk::Error> {
        let name = inv.tool_name.clone();
        let args = inv.arguments.clone();
        let f = self.exec.clone();
        let out = tokio::task::spawn_blocking(move || f(name, args))
            .await
            .unwrap_or_else(|e| format!("error: the tool's thread failed ({e})"));
        Ok(copilot_sdk::types::ToolResult::Text(out))
    }
}

/// The OpenAI tool definitions -> the SDK's tools with the daemon's
/// handler attached (the `external_tool.requested` events go straight
/// to it — no subscription of the adapter, the SDK settles them)
fn sdk_tools(tools: &[J], exec: &ToolExec) -> Vec<copilot_sdk::Tool> {
    to_sdk_tools(tools)
        .into_iter()
        .map(|t| t.with_handler(Arc::new(ExecHandler { exec: exec.clone() })))
        .collect()
}

/// One chat completion through Copilot (blocking: the daemon's
/// request threads are plain threads; the SDK's async work runs on
/// this module's runtime). `exec` = the tool execution (the daemon's
/// run_tool), Some when the request carries tools; None = a text-only
/// call (the provider's door)
pub fn chat(
    p: &Provider,
    data_dir: &Path,
    body: &J,
    timeout: Duration,
    exec: Option<ToolExec>,
) -> Result<J> {
    let has_tools = body
        .get("tools")
        .and_then(|t| t.as_array())
        .is_some_and(|t| !t.is_empty());
    let (system, prompt) = prompt_of(body, has_tools)?;
    let model = body
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or_default()
        .to_string();
    let cwd = body
        .get("cwd")
        .and_then(|c| c.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from);
    let defs: Vec<copilot_sdk::Tool> = if has_tools {
        match &exec {
            Some(f) => sdk_tools(
                body.get("tools").and_then(|t| t.as_array()).unwrap_or(&Vec::new()),
                f,
            ),
            None => Vec::new(),
        }
    } else {
        Vec::new()
    };
    let c = client(p, data_dir)?;
    runtime()?.block_on(async move {
        let mut opts = copilot_sdk::CreateSessionOptions::default()
            .with_tools(|t| {
                let mut t = t.with_available_tools(Vec::<String>::new());
                // block the runtime's built-ins by name (the request's
                // tools are the daemon's — overrides_built_in_tool
                // replaces the ones the model sees)
                t = t.with_excluded_tools(builtin_names());
                if !defs.is_empty() {
                    t = t.with_definitions(defs);
                }
                t
            })
            .with_permissions(|g| g.deny_all_permissions());
        if !model.is_empty() && model != "auto" {
            opts = opts.with_model(model.clone());
        }
        if !system.is_empty() {
            opts = opts.with_system_message(
                copilot_sdk::SystemMessageConfig::new().with_content(system),
            );
        }
        if let Some(d) = &cwd {
            opts.working_directory = Some(d.clone());
        }
        let session = c
            .create_session(opts)
            .await
            .map_err(|e| anyhow!("copilot: session: {e}"))?;
        let mut sub = session.subscribe();
        let mo = copilot_sdk::MessageOptions::from(prompt).with_wait_timeout(timeout);
        let t0 = Instant::now();
        let reply = session
            .send_and_wait(mo)
            .await
            .map_err(|e| anyhow!("copilot: {e} (turn {:.1}s)", t0.elapsed().as_secs_f64()))?;
        let mut input = 0i64;
        let mut output = 0i64;
        let mut seen_usage = false;
        let mut cost = 0f64;
        let mut quota = J::Null;
        let mut response_model = J::Null;
        let mut tool_calls = 0u32;
        while let Ok(Ok(ev)) =
            tokio::time::timeout(Duration::from_millis(200), sub.recv()).await
        {
            match ev.event_type.as_str() {
                "assistant.usage" => {
                    seen_usage = true;
                    input += ev.data["inputTokens"].as_i64().unwrap_or(0);
                    output += ev.data["outputTokens"].as_i64().unwrap_or(0);
                    cost += ev.data["cost"].as_f64().unwrap_or(0.0);
                    if !ev.data["quotaSnapshots"].is_null() {
                        quota = ev.data["quotaSnapshots"].clone();
                    }
                    response_model = ev.data["responseModel"].clone();
                }
                "tool.execution_start" => tool_calls += 1,
                _ => {}
            }
        }
        let _ = session.disconnect().await;
        let content = match reply {
            Some(e) => e.data.get("content").and_then(|c| c.as_str()).unwrap_or_default().to_string(),
            None => String::new(),
        };
        let mut out = json!({
            "model": if model.is_empty() { response_model.clone() } else { json!(model) },
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": content},
                "finish_reason": "stop"
            }],
            "x_copilot": {"cost": cost, "quota": quota, "response_model": response_model, "tool_calls": tool_calls}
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

    fn openai_tool(name: &str) -> J {
        json!({
            "type": "function",
            "function": {
                "name": name,
                "description": "a test tool",
                "parameters": {
                    "type": "object",
                    "properties": {"x": {"type": "string"}},
                    "required": ["x"]
                }
            }
        })
    }

    #[test]
    fn one_message_is_the_prompt_and_the_system_is_separate() {
        let (s, p) = prompt_of(
            &json!({"messages": [
                {"role": "system", "content": "be brief"},
                {"role": "user", "content": "hi"}
            ]}),
            false,
        )
        .unwrap();
        assert_eq!((s.as_str(), p.as_str()), ("be brief", "hi"));
    }

    #[test]
    fn a_conversation_becomes_a_labeled_transcript() {
        let (_, p) = prompt_of(
            &json!({"messages": [
                {"role": "user", "content": "a"},
                {"role": "assistant", "content": [{"type": "text", "text": "b"}]},
                {"role": "user", "content": "c"}
            ]}),
            false,
        )
        .unwrap();
        assert!(p.contains("[user]\na") && p.contains("[assistant]\nb") && p.ends_with("Answer the last [user] message."));
    }

    #[test]
    fn tools_without_an_execution_are_refused_and_with_one_pass() {
        let b = json!({"tools": [openai_tool("web_fetch")], "messages": [{"role": "user", "content": "x"}]});
        assert!(prompt_of(&b, false).is_err(), "no execution: refused");
        assert!(prompt_of(&b, true).is_ok(), "with the daemon's execution: ok");
    }

    #[test]
    fn the_sdk_tools_replace_the_builtins_and_drop_task() {
        let t = openai_tool("web_fetch");
        let task = openai_tool("task");
        let mcp = openai_tool("some_mcp_tool");
        let sdk = to_sdk_tools(&[t, task, mcp]);
        let names: Vec<&str> = sdk.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["web_fetch", "some_mcp_tool"], "task is dropped");
        assert!(sdk[0].overrides_built_in_tool, "web_fetch is a builtin: it overrides");
        assert!(!sdk[1].overrides_built_in_tool, "a non-builtin does not override");
    }

    #[test]
    fn images_are_refused_and_empty_conversations_too() {
        let b1 = json!({"messages": [{"role": "user", "content": [{"type": "image_url", "image_url": {"url": "data:"}}]}]});
        assert!(prompt_of(&b1, false).is_err());
        assert!(prompt_of(&json!({"messages": []}), false).is_err());
    }

    #[tokio::test]
    async fn the_handler_runs_the_daemon_execution_out_of_band() {
        let exec: ToolExec = Arc::new(|name, args| {
            format!("executed {name} with {}", args.get("x").and_then(|x| x.as_str()).unwrap_or("?"))
        });
        let h = ExecHandler { exec };
        // the SDK builds the ToolInvocation from the session event's
        // data (ExternalToolRequestedData); the test deserializes the
        // SAME wire shape (the struct is non-exhaustive: it cannot be
        // built by literal outside the SDK)
        let inv: copilot_sdk::types::ToolInvocation = serde_json::from_value(json!({
            "toolCallId": "c1",
            "toolName": "web_fetch",
            "arguments": {"x": "abc"},
            "sessionId": "s1"
        }))
        .unwrap();
        let r = copilot_sdk::tool::ToolHandler::call(&h, inv).await.unwrap();
        match r {
            copilot_sdk::types::ToolResult::Text(t) => assert_eq!(t, "executed web_fetch with abc"),
            _ => panic!("expected a text result"),
        }
    }
}
