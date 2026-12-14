/// LLM (P5/P6): any endpoint compatible with the OpenAI API (the
/// local qwen3:8b kernel via Ollama).
///
/// Phase 1 (RAG plan): per-call telemetry. Each call writes one line
/// to data/nous_llm_calls.jsonl (stage, prompt hash, tokens, latency,
/// success, error class) and updates the per-operation tracker
/// (kernel health). NEVER the prompt text in the log — only the hash
/// (the RAG principle: local log, clean graph, and the hash lets you
/// diagnose which templates make the 8B wobble).
///
/// Phase 5 (RAG plan): bounded calls — per-attempt timeout
/// (~30s), 1 retry with jitter only for connect/timeout (never 4xx),
/// and a per-operation circuit breaker (5 consecutive failures ->
/// open 30s -> 1 probe). Ollama's silent hang becomes a counted
/// event, not a mystery.
use anyhow::{anyhow, Result};
use rand::Rng;
use reqwest::blocking::Client;
use serde_json::{json, Value as J};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::config::GuardrailsConfig;
use crate::guardrails::{CircuitBreaker, DoomLoop};
use crate::telemetry::{now_ms, CallLog, CallRecord, OpTracker};

/// Call result: the text + the tokens (Ollama returns them in
/// `usage`, for free) — the raw material of the telemetry.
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
/// Tolerant with the arguments (object or JSON string; the 8B
/// sometimes returns the string).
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

#[derive(Clone)]
pub struct Llm {
    client: Client,
    base_url: String,
    model: String,
    api_key: String,
    context_length: u32,
    max_tokens: u32,
    /// 5.1: circuit breaker per operation (shared across the threads
    /// that clone this Llm — the HTTP port, the sleep and the eval
    /// see the same state)
    breaker: Arc<CircuitBreaker>,
    /// 5.3: doom-loop window per process (the identical call 3x in
    /// 5 — including from one sleep to the next, when a cap
    /// interrupts the run and the same chunk/claim pair comes back)
    doom: Arc<DoomLoop>,
    log: Option<Arc<CallLog>>,
    ops: Option<Arc<OpTracker>>,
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

impl Llm {
    pub fn new(
        base_url: &str,
        model: &str,
        api_key: &str,
        context_length: u32,
        max_tokens: u32,
        guard: &GuardrailsConfig,
    ) -> Result<Self> {
        // 5.2: bounded calls — per-attempt timeout (config;
        // 90s locally: the 8B with an ~8k-token prompt needs
        // 35-45s on long answers), never the old 300s that
        // left the daemon silent, gripping a dead dependency
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(guard.llm_timeout_secs.max(1)))
            .build()?;
        Ok(Self {
            client,
            base_url: base_url.trim_end_matches('/').to_string(),
            model: model.to_string(),
            api_key: api_key.to_string(),
            context_length,
            max_tokens,
            breaker: Arc::new(CircuitBreaker::new(
                guard.breaker_threshold,
                guard.breaker_cooldown_secs,
            )),
            doom: Arc::new(DoomLoop::new()),
            log: None,
            ops: None,
        })
    }

    /// 5.1: the breaker (for /health, /v1/stats and deferring the sleep)
    pub fn breaker(&self) -> &CircuitBreaker {
        &self.breaker
    }

    /// 5.3: the doom-loop window (shared, like the breaker)
    pub fn doom(&self) -> &DoomLoop {
        &self.doom
    }

    /// Phase 1: attach telemetry (the daemon does this once at startup).
    /// Without telemetry (CLI outside the house), the calls simply
    /// don't record anything.
    pub fn attach_telemetry(&mut self, log: Arc<CallLog>, ops: Arc<OpTracker>) {
        self.log = Some(log);
        self.ops = Some(ops);
    }

    /// Simple conversation with a system prompt.
    ///
    /// `stage`: the pipeline operation (extract / classify / answer /
    /// conversation) — lets you diagnose WHERE the 8B is unstable.
    /// `request_id`: the request that triggered the call (to link
    /// the call log to the request trace).
    /// `no_think` (build 5.2, MEASURED): reasoning off via
    /// `think: false` on the NATIVE Ollama endpoint (/api/chat).
    /// MEASURED (direct kernel test, 2026-11-29): the /no_think
    /// marker in the prompt text did NOT turn off reasoning on this
    /// qwen3 (thinking 1729 chars, empty content, whole budget
    /// spent); `think: false` turns it off (thinking absent,
    /// content 362 chars, 120 tokens vs 400). The options on the
    /// OpenAI endpoint are IGNORED (the same lesson as num_ctx), so
    /// the no_think call goes through the native endpoint — the same
    /// one keep_warm uses. If the native endpoint fails with an HTTP
    /// error (non-Ollama provider, old Ollama without the option),
    /// it degrades to the plain OpenAI route.
    pub fn chat(
        &self,
        stage: &str,
        request_id: &str,
        system: &str,
        user: &str,
        no_think: bool,
    ) -> Result<ChatOut> {
        self.chat_once(stage, request_id, system, user, no_think)
    }

    /// 7: keep-warm — a 1-token ping on the NATIVE Ollama endpoint
    /// (keep_alive only works there; the OpenAI route ignores
    /// options, the same lesson as num_ctx). The daemon runs it
    /// every 4 min: without this, Ollama evicts the model after 5min
    /// of inactivity, the first ask of the period pays the reload
    /// (30-90s, and GPU discovery can time out mid-way) and dies
    /// inside the retry window ("error sending request" with no
    /// apparent reason).
    pub fn keep_warm(&self) -> Result<()> {
        let base = self.base_url.trim_end_matches('/');
        let base = base.strip_suffix("/v1").unwrap_or(base);
        let body = json!({
            "model": self.model,
            "messages": [{"role": "user", "content": "."}],
            "stream": false,
            "keep_alive": 14400,
            // the SAME ctx as the real asks: a different ctx
            // risked a runner restart on every ping
            "options": {"num_ctx": self.context_length, "num_predict": 1}
        });
        let r = self
            .client
            .post(format!("{base}/api/chat"))
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()?;
        if !r.status().is_success() {
            anyhow::bail!("keep-warm: HTTP {}", r.status().as_u16());
        }
        Ok(())
    }

    /// 5.1 + 5.2: the bounded call. Before going out: the circuit
    /// breaker (open -> fail fast, the call never goes out). After
    /// the end: success or failure goes to the breaker's counter
    /// (empty responses count — and that's how Ollama silently
    /// hangs). 1 retry with jitter only for connect/timeout (NEVER
    /// 4xx — a request error is not repeated).
    fn chat_once(
        &self,
        stage: &str,
        request_id: &str,
        system: &str,
        user: &str,
        no_think: bool,
    ) -> Result<ChatOut> {
        if !self.breaker.allow(stage) {
            return Err(anyhow!(
                "circuit breaker aberto ({stage}): a dependencia esta \
em cooldown (5.1); a resposta degrada para o grafo"
            ));
        }
        match self.chat_attempt(stage, request_id, system, user, no_think) {
            Ok(o) => {
                self.breaker.on_success(stage);
                Ok(o)
            }
            Err(e) => {
                let cls = error_class(&e);
                if cls.starts_with("timeout") || cls.starts_with("connect") {
                    // 0.5-1.5s jitter: don't hammer in bursts a
                    // dependency that just failed
                    let jitter_ms = 500u64 + rand::thread_rng().gen_range(0..1000);
                    std::thread::sleep(Duration::from_millis(jitter_ms));
                    match self.chat_attempt(stage, request_id, system, user, no_think) {
                        Ok(o) => {
                            self.breaker.on_success(stage);
                            Ok(o)
                        }
                        Err(e2) => {
                            self.breaker.on_failure(stage);
                            Err(e2)
                        }
                    }
                } else {
                    self.breaker.on_failure(stage);
                    Err(e)
                }
            }
        }
    }

    /// One attempt (per-attempt telemetry: each one lands in the
    /// call log, with its error class). no_think -> native endpoint
    /// with think:false (build 5.2); HTTP error from the native
    /// endpoint -> fallback to the OpenAI route (timeouts/connection
    /// errors do NOT fall back: chat_once already handles the retry
    /// with jitter).
    fn chat_attempt(
        &self,
        stage: &str,
        request_id: &str,
        system: &str,
        user: &str,
        no_think: bool,
    ) -> Result<ChatOut> {
        if no_think {
            match self.chat_native(stage, request_id, system, user) {
                Ok(o) => return Ok(o),
                Err(e) => {
                    let cls = error_class(&e);
                    if !cls.starts_with("timeout") && !cls.starts_with("connect") {
                        self.record(&RecordParams { stage: stage.to_string(), request_id: request_id.to_string(), hash: hash8(system).to_string(), user_chars: user.len() as u64, latency_ms: 0, success: false, pt: 0, ct: 0, error: Some(format!("nativo indisponivel -> openai: {cls}")) });
                        return self.chat_openai(stage, request_id, system, user);
                    }
                    return Err(e);
                }
            }
        }
        self.chat_openai(stage, request_id, system, user)
    }

    /// build 5.2: reasoning off on the native Ollama endpoint
    /// (`think: false`; the options only apply here — the OpenAI
    /// endpoint ignores them, the same lesson as num_ctx). Native
    /// response: message.content + prompt_eval_count + eval_count.
    fn chat_native(
        &self,
        stage: &str,
        request_id: &str,
        system: &str,
        user: &str,
    ) -> Result<ChatOut> {
        let base = self.base_url.trim_end_matches('/');
        let base = base.strip_suffix("/v1").unwrap_or(base);
        let body = json!({
            "model": self.model,
            "messages": [
                { "role": "system", "content": system },
                { "role": "user", "content": user }
            ],
            "stream": false,
            "think": false,
            "options": {
                "temperature": 0.0,
                "num_ctx": self.context_length,
                "num_predict": self.max_tokens
            }
        });
        let t0 = Instant::now();
        let hash = hash8(system);
        let url = format!("{base}/api/chat");
        let res: Result<J> = self
            .client
            .post(&url)
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .map_err(|e| anyhow!("{e}"))
            .and_then(|r| r.error_for_status().map_err(|e| anyhow!("{e}")))
            .and_then(|r| r.json::<J>().map_err(|e| anyhow!("{e}")));
        let latency_ms = t0.elapsed().as_millis() as u64;
        match res {
            Ok(v) => {
                let text = v["message"]["content"].as_str().map(|s| s.to_string());
                match text {
                    Some(t) => {
                        let out = ChatOut {
                            text: t,
                            prompt_tokens: v["prompt_eval_count"].as_u64().unwrap_or(0),
                            completion_tokens: v["eval_count"].as_u64().unwrap_or(0),
                        };
                        self.record(&RecordParams { stage: stage.to_string(), request_id: request_id.to_string(), hash: hash.to_string(), user_chars: user.len() as u64, latency_ms, success: true, pt: out.prompt_tokens, ct: out.completion_tokens, error: None });
                        Ok(out)
                    }
                    None => {
                        self.record(&RecordParams { stage: stage.to_string(), request_id: request_id.to_string(), hash: hash.to_string(), user_chars: user.len() as u64, latency_ms, success: false, pt: 0, ct: 0, error: Some("nativo: sem conteudo na resposta (200)".to_string()) });
                        Err(anyhow!("LLM: sem conteudo na resposta (nativo)"))
                    }
                }
            }
            Err(e) => {
                let cls = error_class(&e);
                self.record(&RecordParams { stage: stage.to_string(), request_id: request_id.to_string(), hash: hash.to_string(), user_chars: user.len() as u64, latency_ms, success: false, pt: 0, ct: 0, error: Some(format!("nativo: {cls}")) });
                Err(e)
            }
        }
    }

    /// OpenAI-compatible route (reasoning active; for calls with
    /// no_think=false). keep_alive does NOT go here — Ollama ignores
    /// options on the OpenAI endpoint (the same lesson as num_ctx);
    /// it lives in the Modelfile of the nous-qwen3-8b variant (4h)
    /// and in the native keep_warm.
    fn chat_openai(
        &self,
        stage: &str,
        request_id: &str,
        system: &str,
        user: &str,
    ) -> Result<ChatOut> {
        let body = json!({
            "model": self.model,
            "messages": [
                { "role": "system", "content": system },
                { "role": "user", "content": user }
            ],
            "temperature": 0.0,
            "options": {
                "num_ctx": self.context_length,
                "num_predict": self.max_tokens
            }
        });
        let t0 = Instant::now();
        let hash = hash8(system);
        let url = format!("{}/chat/completions", self.base_url);
        let res: Result<J> = self
            .client
            .post(&url)
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .map_err(|e| anyhow!("{e}"))
            .and_then(|r| r.error_for_status().map_err(|e| anyhow!("{e}")))
            .and_then(|r| r.json::<J>().map_err(|e| anyhow!("{e}")));
        let latency_ms = t0.elapsed().as_millis() as u64;
        match res {
            Ok(v) => {
                // A 200 with a malformed envelope (no
                // choices[0].message.content) also lands in the log:
                // it's exactly the "silent hang" the telemetry exists
                // to catch
                let text = v["choices"][0]["message"]["content"]
                    .as_str()
                    .map(|s| s.to_string());
                match text {
                    Some(t) => {
                        let out = ChatOut {
                            text: t,
                            prompt_tokens: v["usage"]["prompt_tokens"].as_u64().unwrap_or(0),
                            completion_tokens: v["usage"]["completion_tokens"].as_u64().unwrap_or(0),
                        };
                        self.record(&RecordParams { stage: stage.to_string(), request_id: request_id.to_string(), hash: hash.to_string(), user_chars: user.len() as u64, latency_ms, success: true, pt: out.prompt_tokens, ct: out.completion_tokens, error: None });
                        Ok(out)
                    }
                    None => {
                        self.record(&RecordParams { stage: stage.to_string(), request_id: request_id.to_string(), hash: hash.to_string(), user_chars: user.len() as u64, latency_ms, success: false, pt: 0, ct: 0, error: Some("sem conteudo na resposta (200)".to_string()) });
                        Err(anyhow!("LLM: sem conteudo na resposta"))
                    }
                }
            }
            Err(e) => {
                let cls = error_class(&e);
                self.record(&RecordParams { stage: stage.to_string(), request_id: request_id.to_string(), hash: hash.to_string(), user_chars: user.len() as u64, latency_ms, success: false, pt: 0, ct: 0, error: Some(cls) });
                Err(e)
            }
        }
    }

    /// 5.7: the call WITH TOOLS (the ask's tool loop).
    /// MEASURED (direct call, nous-qwen3-8b): the native Ollama
    /// endpoint returns `tool_calls` with `think: false`. The options
    /// only apply on the native endpoint (the same lesson as
    /// num_ctx), so the main path is the native one; HTTP error
    /// (non-Ollama provider) degrades to the OpenAI route (Ollama
    /// accepts tools there too). Empty `tools` degrades to the
    /// normal chat (robustness guard; the caller should not do it).
    pub fn chat_tools(
        &self,
        stage: &str,
        request_id: &str,
        messages: &[serde_json::Value],
        tools: &[serde_json::Value],
    ) -> Result<ChatOutTools> {
        if !self.breaker.allow(stage) {
            return Err(anyhow!(
                "circuit breaker aberto ({stage}): a dependencia esta \
em cooldown (5.1); a resposta degrada para o grafo"
            ));
        }
        let res = self.chat_tools_attempt(stage, request_id, messages, tools);
        let res = match res {
            Ok(o) => Ok(o),
            Err(e) => {
                let cls = error_class(&e);
                if cls.starts_with("timeout") || cls.starts_with("connect") {
                    // the same retry with jitter as chat (never 4xx)
                    let jitter_ms = 500u64 + rand::thread_rng().gen_range(0..1000);
                    std::thread::sleep(Duration::from_millis(jitter_ms));
                    self.chat_tools_attempt(stage, request_id, messages, tools)
                } else {
                    Err(e)
                }
            }
        };
        if res.is_ok() {
            self.breaker.on_success(stage);
        } else {
            self.breaker.on_failure(stage);
        }
        res
    }

    /// one attempt with tools: native (Ollama) -> HTTP error
    /// degrades to the OpenAI route (timeouts/connection do NOT
    /// degrade: the wrapper already does the retry with jitter)
    fn chat_tools_attempt(
        &self,
        stage: &str,
        request_id: &str,
        messages: &[serde_json::Value],
        tools: &[serde_json::Value],
    ) -> Result<ChatOutTools> {
        match self.chat_tools_native(stage, request_id, messages, tools) {
            Ok(o) => Ok(o),
            Err(e) => {
                let cls = error_class(&e);
                if cls.starts_with("timeout") || cls.starts_with("connect") {
                    Err(e)
                } else {
                    self.chat_tools_openai(stage, request_id, messages, tools)
                }
            }
        }
    }

    /// Ollama's native endpoint (/api/chat) with tools + think:false
    fn chat_tools_native(
        &self,
        stage: &str,
        request_id: &str,
        messages: &[serde_json::Value],
        tools: &[serde_json::Value],
    ) -> Result<ChatOutTools> {
        let base = self.base_url.trim_end_matches('/');
        let base = base.strip_suffix("/v1").unwrap_or(base);
        let body = json!({
            "model": self.model,
            "messages": messages,
            "tools": tools,
            "stream": false,
            "think": false,
            "options": {
                "temperature": 0.0,
                "num_ctx": self.context_length,
                "num_predict": self.max_tokens
            }
        });
        let t0 = Instant::now();
        let hash = hash8(&body.to_string());
        let chars = messages_chars(messages);
        let res: Result<J> = self
            .client
            .post(format!("{base}/api/chat"))
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .map_err(|e| anyhow!("{e}"))
            .and_then(|r| r.error_for_status().map_err(|e| anyhow!("{e}")))
            .and_then(|r| r.json::<J>().map_err(|e| anyhow!("{e}")));
        let latency_ms = t0.elapsed().as_millis() as u64;
        match res {
            Ok(v) => {
                let msg = &v["message"];
                let text = msg["content"]
                    .as_str()
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                let tool_calls = parse_tool_calls(msg);
                if tool_calls.is_empty() && text.trim().is_empty() {
                    self.record(&RecordParams { stage: stage.to_string(), request_id: request_id.to_string(), hash: hash.to_string(), user_chars: chars, latency_ms, success: false, pt: 0, ct: 0, error: Some("nativo tools: vazio".to_string()) });
                    Err(anyhow!("LLM tools: resposta vazia (nativo)"))
                } else {
                    let out = ChatOutTools {
                        prompt_tokens: v["prompt_eval_count"].as_u64().unwrap_or(0),
                        completion_tokens: v["eval_count"].as_u64().unwrap_or(0),
                        text,
                        tool_calls,
                    };
                    self.record(&RecordParams { stage: stage.to_string(), request_id: request_id.to_string(), hash: hash.to_string(), user_chars: chars, latency_ms, success: true, pt: out.prompt_tokens, ct: out.completion_tokens, error: None });
                    Ok(out)
                }
            }
            Err(e) => {
                let cls = error_class(&e);
                self.record(&RecordParams { stage: stage.to_string(), request_id: request_id.to_string(), hash: hash.to_string(), user_chars: chars, latency_ms, success: false, pt: 0, ct: 0, error: Some(format!("nativo tools: {cls}")) });
                Err(e)
            }
        }
    }

    /// OpenAI-compatible route with tools (the tool_calls format is
    /// the same: id + function.name + function.arguments)
    fn chat_tools_openai(
        &self,
        stage: &str,
        request_id: &str,
        messages: &[serde_json::Value],
        tools: &[serde_json::Value],
    ) -> Result<ChatOutTools> {
        let body = json!({
            "model": self.model,
            "messages": messages,
            "tools": tools,
            "temperature": 0.0,
            "options": {
                "num_ctx": self.context_length,
                "num_predict": self.max_tokens
            }
        });
        let t0 = Instant::now();
        let hash = hash8(&body.to_string());
        let chars = messages_chars(messages);
        let res: Result<J> = self
            .client
            .post(format!("{}/chat/completions", self.base_url))
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .map_err(|e| anyhow!("{e}"))
            .and_then(|r| r.error_for_status().map_err(|e| anyhow!("{e}")))
            .and_then(|r| r.json::<J>().map_err(|e| anyhow!("{e}")));
        let latency_ms = t0.elapsed().as_millis() as u64;
        match res {
            Ok(v) => {
                let msg = &v["choices"][0]["message"];
                let text = msg["content"]
                    .as_str()
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                let tool_calls = parse_tool_calls(msg);
                if tool_calls.is_empty() && text.trim().is_empty() {
                    self.record(&RecordParams { stage: stage.to_string(), request_id: request_id.to_string(), hash: hash.to_string(), user_chars: chars, latency_ms, success: false, pt: 0, ct: 0, error: Some("openai tools: vazio".to_string()) });
                    Err(anyhow!("LLM tools: resposta vazia (openai)"))
                } else {
                    let out = ChatOutTools {
                        prompt_tokens: v["usage"]["prompt_tokens"].as_u64().unwrap_or(0),
                        completion_tokens: v["usage"]["completion_tokens"].as_u64().unwrap_or(0),
                        text,
                        tool_calls,
                    };
                    self.record(&RecordParams { stage: stage.to_string(), request_id: request_id.to_string(), hash: hash.to_string(), user_chars: chars, latency_ms, success: true, pt: out.prompt_tokens, ct: out.completion_tokens, error: None });
                    Ok(out)
                }
            }
            Err(e) => {
                let cls = error_class(&e);
                self.record(&RecordParams { stage: stage.to_string(), request_id: request_id.to_string(), hash: hash.to_string(), user_chars: chars, latency_ms, success: false, pt: 0, ct: 0, error: Some(format!("openai tools: {cls}")) });
                Err(e)
            }
        }
    }

    /// Conversation that expects JSON in the response; tolerant parse
    /// (the kernel may answer with code fences). The parse failure is
    /// also recorded (class "parse"): that's where the 8B shows its
    /// inconsistency.
    pub fn chat_json(
        &self,
        stage: &str,
        request_id: &str,
        system: &str,
        user: &str,
        no_think: bool,
    ) -> Result<J> {
        let out = self.chat(stage, request_id, system, user, no_think)?;
        match parse_json(&out.text) {
            Ok(v) => Ok(v),
            Err(e) => {
                if let Some(log) = &self.log {
                    log.record(&CallRecord {
                        ts: now_ms(),
                        request_id: request_id.to_string(),
                        stage: format!("{stage}-parse"),
                        prompt_hash: String::new(),
                        user_chars: user.len() as u64,
                        latency_ms: 0,
                        success: false,
                        prompt_tokens: 0,
                        completion_tokens: 0,
                        error: Some("parse".to_string()),
                    });
                }
                Err(e)
            }
        }
    }

    fn record(&self, p: &RecordParams) {
        if let (Some(log), Some(ops)) = (&self.log, &self.ops) {
            log.record(&CallRecord {
                ts: now_ms(),
                request_id: p.request_id.clone(),
                stage: p.stage.clone(),
                prompt_hash: p.hash.clone(),
                user_chars: p.user_chars,
                latency_ms: p.latency_ms,
                success: p.success,
                prompt_tokens: p.pt,
                completion_tokens: p.ct,
                error: p.error.clone(),
            });
            ops.record(&p.stage, p.success, p.latency_ms);
        }
    }
}

/// 3.8 (RAG plan): kernel liveness at startup — verify that the
/// expected model is actually running and fail LOUD with the
/// expected name if it's missing (a daemon without a kernel just
/// answers "Nao sei" forever, and the user has to know that right
/// away). Ollama: GET {root}/api/tags; fallback (any OpenAI
/// endpoint): GET {base}/models.
pub fn check(base_url: &str, model: &str, api_key: &str) -> Result<()> {
    let client = Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;
    let base = base_url.trim_end_matches('/');
    let root = base.strip_suffix("/v1").unwrap_or(base);
    // 1. Ollama (native): the name list is what the user sees in
    //    `ollama list`
    if let Ok(r) = client.get(format!("{root}/api/tags")).send() {
        if r.status().is_success() {
            if let Ok(v) = r.json::<J>() {
                let names: Vec<String> = v["models"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|m| m["name"].as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default();
                // Ollama lists "name:tag" (e.g.: nous-qwen3-8b:latest);
                // the config has the base name — compare the base
                let found = names.iter().any(|n| {
                    let base = n.split(':').next().unwrap_or(n);
                    base == model || n == model || n.ends_with(&format!("/{model}"))
                });
                if found {
                    return Ok(());
                }
                anyhow::bail!(
                    "kernel nao encontrado: esperado '{model}' no Ollama \
({root}); disponiveis: {}",
                    names.join(", ").chars().take(300).collect::<String>()
                );
            }
        }
    }
    // 2. Fallback: model list from the OpenAI endpoint
    let r: Result<J> = client
        .get(format!("{base}/models"))
        .bearer_auth(api_key)
        .send()
        .map_err(|e| anyhow!("{e}"))
        .and_then(|r| r.error_for_status().map_err(|e| anyhow!("{e}")))
        .and_then(|r| r.json::<J>().map_err(|e| anyhow!("{e}")));
    match r {
        Ok(v) => {
            let ids: Vec<String> = v["data"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|m| m["id"].as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let found = ids.iter().any(|n| {
                let base = n.split(':').next().unwrap_or(n);
                base == model || n == model
            });
            if found {
                return Ok(());
            }
            anyhow::bail!(
                "kernel nao encontrado: esperado '{model}' em {base}; \
disponiveis: {}",
                ids.join(", ").chars().take(300).collect::<String>()
            );
        }
        Err(e) => anyhow::bail!("kernel inacessivel em {base}: {e}"),
    }
}

/// 5.7: the content chars of the messages (the `user_chars`
/// telemetry field on tool calls; the same measure as chat: only
/// the text, never the tool schema).
fn messages_chars(messages: &[serde_json::Value]) -> u64 {
    messages
        .iter()
        .filter_map(|m| m.get("content").and_then(|c| c.as_str()).map(|s| s.len() as u64))
        .sum()
}

/// sha256 of the system prompt, first 8 hex — groups calls by
/// template without recording sensitive content.
fn hash8(s: &str) -> String {
    let mut h = Sha256::new();
    h.update(s.as_bytes());
    let d = h.finalize();
    format!("{:02x}{:02x}{:02x}{:02x}", d[0], d[1], d[2], d[3])
}

/// Error class (for the tracker and the log): timeout | connect |
/// http | other — with the message (200 chars) for forensics.
fn error_class(e: &anyhow::Error) -> String {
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
        // Ollama native format (arguments = object)
        let v = serde_json::json!({
            "tool_calls": [
                {"id": "c1", "function": {"name": "web_fetch", "arguments": {"url": "https://x"}}}
            ]
        });
        let ts = parse_tool_calls(&v);
        assert_eq!(ts.len(), 1);
        assert_eq!(ts[0].name, "web_fetch");
        assert_eq!(ts[0].arguments["url"], "https://x");

        // arguments as a JSON string (the 8B does this sometimes)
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
