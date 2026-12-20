/// Shared types, tolerant parsing and telemetry primitives of the
/// LLM calls.
///
/// 2026-12-20: the `Llm` struct (the local Ollama kernel client) was
/// REMOVED — the local kernel is gone (unstable; the user prefers no
/// answer over a wrong one) and the daemon uses the upstream (the
/// API) exclusively. The brain's client is now `daemon::Upstream`
/// itself (chat / chat_tools / chat_json over the providers), and
/// this module keeps only what is shared:
///
/// - the call result types (ChatOut / ChatOutTools / ToolCall)
/// - the tolerant parsers (the model answers with code fences or
///   stringified JSON — the parsing must survive)
/// - the telemetry primitives (the per-call record, the prompt hash,
///   the error class) that Upstream's `record` uses
///
/// Phase 1 (RAG plan): per-call telemetry. Each call writes one line
/// to data/nous_llm_calls.jsonl (stage, prompt hash, tokens, latency,
/// success, error class) and updates the per-operation tracker
/// (brain health). NEVER the prompt text in the log — only the hash
/// (the hash lets you diagnose which templates make the model
/// wobble).
use anyhow::Result;
use serde_json::Value as J;
use sha2::{Digest, Sha256};

/// Call result: the text + the tokens (the provider returns them in
/// `usage`) — the raw material of the telemetry.
#[derive(Debug, Clone)]
pub struct ChatOut {
    pub text: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

/// 5.7: a tool call requested by the model (the Ollama and OpenAI
/// `message.tool_calls` format is the same).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// the already-parsed arguments (tolerant: direct object;
    /// string via parse_json; garbage = {})
    pub arguments: serde_json::Value,
}

/// 5.7: the result of chat_tools: the text and/or the tool calls
/// (empty + empty never arrives: becomes an error, like chat).
#[derive(Debug, Clone)]
pub struct ChatOutTools {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

/// 5.7 (pure function, testable): `message.tool_calls` (the Ollama
/// native and OpenAI-compatible format) -> Vec<ToolCall>.
/// Tolerant with the arguments (object or JSON string; a weak
/// model sometimes returns the string).
pub fn parse_tool_calls(msg: &serde_json::Value) -> Vec<ToolCall> {
    msg.get("tool_calls")
        .and_then(|t| t.as_array())
        .map(|arr| {
            arr.iter()
                .map(|tc| {
                    let fn_ = tc.get("function").cloned().unwrap_or(serde_json::Value::Null);
                    let arguments = match fn_.get("arguments").cloned() {
                        Some(serde_json::Value::Object(_)) => fn_
                            .get("arguments")
                            .cloned()
                            .unwrap_or(serde_json::json!({})),
                        Some(serde_json::Value::String(s)) => {
                            parse_json(&s).unwrap_or_else(|_| serde_json::json!({}))
                        }
                        _ => serde_json::json!({}),
                    };
                    ToolCall {
                        id: tc.get("id").and_then(|i| i.as_str()).unwrap_or("").to_string(),
                        name: fn_.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string(),
                        arguments,
                    }
                })
                .filter(|c| !c.name.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// The record's parameters (5.40c: the struct replaces the 10 args)
pub struct RecordParams {
    pub stage: String,
    pub request_id: String,
    pub hash: String,
    pub user_chars: u64,
    pub latency_ms: u64,
    pub success: bool,
    pub pt: u64,
    pub ct: u64,
    pub error: Option<String>,
}

/// 5.7: the content chars of the messages (the `user_chars`
/// telemetry field on tool calls; the same measure as chat: only
/// the text, never the tool schema).
pub(crate) fn messages_chars(messages: &[serde_json::Value]) -> u64 {
    messages
        .iter()
        .filter_map(|m| m.get("content").and_then(|c| c.as_str()).map(|s| s.len() as u64))
        .sum()
}

/// sha256 of the system prompt, first 8 hex — groups calls by
/// template without recording sensitive content.
pub(crate) fn hash8(s: &str) -> String {
    let mut h = Sha256::new();
    h.update(s.as_bytes());
    let d = h.finalize();
    format!("{:02x}{:02x}{:02x}{:02x}", d[0], d[1], d[2], d[3])
}

/// Error class (for the tracker and the log): timeout | connect |
/// http | other — with the message (200 chars) for forensics.
pub(crate) fn error_class(e: &anyhow::Error) -> String {
    let m = e.to_string();
    let low = m.to_lowercase();
    let c = if m.contains("timeout") || low.contains("timed out") {
        "timeout"
    } else if low.contains("connect") || low.contains("dns") {
        "connect"
    } else if m.contains("status") || low.contains("http") {
        "http"
    } else {
        "other"
    };
    format!("{c} ({})", m.chars().take(200).collect::<String>())
}

pub fn parse_json(text: &str) -> Result<J> {
    let t = text.trim();
    if let Ok(v) = serde_json::from_str::<J>(t) {
        return Ok(v);
    }
    for (open, close) in [('{', '}'), ('[', ']')] {
        if let (Some(a), Some(b)) = (t.find(open), t.rfind(close)) {
            if b > a {
                if let Ok(v) = serde_json::from_str::<J>(&t[a..=b]) {
                    return Ok(v);
                }
            }
        }
    }
    let preview: String = t.chars().take(200).collect();
    anyhow::bail!("LLM: resposta nao e JSON valido: {preview}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash8_stable_and_short() {
        let a = hash8("ola mundo");
        let b = hash8("ola mundo");
        let c = hash8("ola mundo!");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.len(), 8);
    }

    #[test]
    fn parse_json_tolerant() {
        let v = parse_json("{\"a\": 1}").unwrap();
        assert_eq!(v["a"], 1);
        let v = parse_json("```json\n{\"a\": 2}\n```").unwrap();
        assert_eq!(v["a"], 2);
        assert!(parse_json("nada de json").is_err());
    }

    #[test]
    fn parse_tool_calls_object_and_string() {
        // native format (arguments = object)
        let v = serde_json::json!({
            "tool_calls": [
                {"id": "c1", "function": {"name": "web_fetch", "arguments": {"url": "https://x"}}}
            ]
        });
        let ts = parse_tool_calls(&v);
        assert_eq!(ts.len(), 1);
        assert_eq!(ts[0].name, "web_fetch");
        assert_eq!(ts[0].arguments["url"], "https://x");

        // arguments as a JSON string (a weak model does this)
        let v2 = serde_json::json!({
            "tool_calls": [
                {"id": "c2", "function": {"name": "memory_search", "arguments": "{\"query\": \"oi\"}"}}
            ]
        });
        let ts2 = parse_tool_calls(&v2);
        assert_eq!(ts2[0].arguments["query"], "oi");
    }

    #[test]
    fn parse_tool_calls_tolerant_with_garbage() {
        // no tool_calls
        assert!(parse_tool_calls(&serde_json::json!({"content": "oi"})).is_empty());
        // garbage arguments -> {}
        let v = serde_json::json!({
            "tool_calls": [
                {"function": {"name": "x", "arguments": "nao-e-json"}},
                {"function": {}},
                {"function": {"name": "y"}}
            ]
        });
        let ts = parse_tool_calls(&v);
        // "x" and "y" stay (valid name); the middle one (no name)
        // drops out
        assert_eq!(ts.len(), 2);
        assert_eq!(ts[0].name, "x");
        assert_eq!(ts[0].arguments, serde_json::json!({}));
        assert_eq!(ts[1].name, "y");
        assert_eq!(ts[1].arguments, serde_json::json!({}));
    }
}
