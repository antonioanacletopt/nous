/// BUILD 5.7: MCP (Model Context Protocol) client — stdio
/// transport (JSON-RPC 2.0 over the process stdin/stdout, one
/// message per line). BUILD 5.16: + streamable HTTP transport
/// (spec 2025-03-26): JSON-RPC over POST, the response is
/// application/json or text/event-stream, the bearer token
/// comes from a FILE (token_file, re-read per request — OAuth
/// tokens expire; the value never goes in the config). BUILD
/// 5.16c: the daemon can mint the access token ITSELF (OAuth
/// refresh grant: client_id + refresh_file; the refresh token
/// lasts indefinitely, the access token is re-fetched when the
/// cached one is near expiry, and a 401 forces one refresh +
/// retry).
///
/// The user connects their own MCP servers in the config
/// ([[mcp.server]]): a server with a url speaks streamable
/// HTTP; a server with a command is launched by the daemon
/// (stdio). The daemon lists the tools (tools/list) and
/// exposes them to the kernel alongside the builtins (the 5.7
/// tool loop runs them via tools/call). Inspired by the
/// opencode client (same transport, same handshake sequence).
///
/// Fail-soft (the house never falls because a server dies):
/// - a server that fails to start or fails the handshake is
///   logged and left without tools (the daemon continues)
/// - a server that dies mid-way is marked dead (the next
///   call fails cleanly; the response comes back to the model
///   as text)
/// - one in-flight request per server (lock per attempt):
///   simple and robust; the 5.6.2 per-request threads isolate
///   the wait
use crate::tools::ToolDef;
use serde_json::{json, Value as J};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// the MCP servers declared in the config ([[mcp.server]]). The
/// TOML key is `server` (the config format, singular); the Rust
/// field is `servers` — the rename keeps the two in sync (without
/// it the daemon silently loads ZERO servers: serde(default))
#[derive(Debug, Clone, serde::Deserialize)]
pub struct McpConfig {
    #[serde(default, rename = "server")]
    pub servers: Vec<McpServerCfg>,
    /// 5.62 (furo 2) / 5.64 (default-deny): when true (the default),
    /// the model's door asks the user for EVERY MCP call without
    /// positive read-only evidence (mcp_needs_approval: the server's
    /// readOnlyHint, or an un-annotated name with a read verb);
    /// false = the pre-5.62 behavior (trust the server to pause —
    /// the EMERGENCY off-switch, not a recommended setting). The
    /// daemon's own code paths (the weekly email) never go through
    /// this gate — it is only the model's door
    #[serde(default = "default_ask_writes")]
    pub ask_writes: bool,
}

/// the default of [mcp] ask_writes: TRUE (the 5.62 gate). Both the
/// deserializer (field absent) and Default::default() agree: a config
/// that never mentions it still gets the gate
fn default_ask_writes() -> bool {
    true
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            servers: Vec::new(),
            ask_writes: true,
        }
    }
}

/// an MCP server. Two transports, by which field is present:
/// `url` = streamable HTTP (5.16, the official hosted servers —
/// Google Workspace, GitHub, ...); `command` = stdio (the
/// daemon launches the process)
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct McpServerCfg {
    /// short name (logs and the /v1/tools listing)
    pub name: String,
    /// the executable to launch (stdio transport)
    #[serde(default)]
    pub command: String,
    /// the process arguments (stdio transport)
    #[serde(default)]
    pub args: Vec<String>,
    /// the server's URL (streamable HTTP transport, 5.16)
    #[serde(default)]
    pub url: String,
    /// path of the FILE with the bearer token (HTTP transport):
    /// the daemon re-reads it on every request (OAuth tokens
    /// expire in ~1h; the file can be refreshed without a
    /// restart). The token itself NEVER goes in the config
    #[serde(default)]
    pub token_file: String,
    /// environment of the process (stdio transport): how the
    /// local servers receive a STATIC token (e.g.: the notion
    /// integration key in NOTION_TOKEN). The value is not
    /// secret-refreshed like the HTTP token_file
    #[serde(default)]
    pub env: std::collections::BTreeMap<String, String>,
    /// the OAuth client id (5.16c, HTTP transport): identifies
    /// the app in the token exchange; it is NOT a secret, so it
    /// may live in the config. Empty = no auto-refresh (the
    /// plain token_file behavior of 5.16)
    #[serde(default)]
    pub client_id: String,
    /// path of the FILE with the REFRESH token (5.16c, HTTP
    /// transport): the daemon exchanges it for a fresh access
    /// token (cached, re-fetched near expiry) and mirrors the
    /// live access token into the token_file. The value never
    /// goes in the config, like the token_file
    #[serde(default)]
    pub refresh_file: String,
    /// the token endpoint of the OAuth provider (5.16c). Empty =
    /// the google one (the catalog's OAuth servers); the field
    /// exists so the refresh works for any provider (and the
    /// tests point it at a local mock)
    #[serde(default)]
    pub token_url: String,
    /// path of the FILE with the client secret (5.16c, HTTP
    /// transport): some clients (the google ones with a
    /// registered secret) make the provider REQUIRE it in every
    /// grant (code exchange and refresh). Empty = public client
    /// (no secret sent). The value never goes in the config
    #[serde(default)]
    pub client_secret_file: String,
    /// 5.16f: extra STATIC headers sent on every request (HTTP
    /// transport). The values are not secrets (a tool-name
    /// prefix, a toolset filter). The gitlab catalog entry uses
    /// the official X-Gitlab-Mcp-Server-Tool-Name-Prefix so its
    /// tools are gitlab_* and never collide with another
    /// provider's tools of the same name (github's list_commits)
    #[serde(default)]
    pub headers: std::collections::BTreeMap<String, String>,
    /// 5.16j: the words the USER uses for this system, besides its
    /// name (the question "verifica os meus emails" points at the
    /// gmail server through its alias "emails"). The mapping
    /// word -> system is the user's knowledge: it lives in the
    /// config, never in the code (no vocabulary hardcoded —
    /// rename the server or the aliases and the trigger follows)
    #[serde(default)]
    pub aliases: Vec<String>,
    /// 5.55 (A/B, 2026-12-21): EXACT trigger — the server is
    /// mentioned only by its exact word (the name or an alias,
    /// casefold + accent-normalized): NO singular/plural folding
    /// (the trailing-'s' trim of question_mentions). For servers
    /// whose name is a COMMON WORD (the 'tasks' server: the generic
    /// EN word "task" in a coding instruction must not point at it).
    /// The config decides, not the code (the house's rule). Default
    /// (absent) = the current folding behavior. MEASURED: the A/B's
    /// "complete the task" false-triggered the 'tasks' server
    /// through the fold; with exact, the user's PT phrasings still
    /// match through the exact aliases ("verifica as tarefas",
    /// "verifica a tarefa")
    #[serde(default)]
    pub exact: bool,
    /// 5.16l: the MCP protocol version the server speaks (HTTP
    /// transport). When set, the daemon uses the STATELESS wire of
    /// that version: no initialize/session — the version and the
    /// client's capabilities (the form elicitation) ride in the
    /// headers and in params._meta on EVERY request. The hosted
    /// servers that PAUSE a call for a human approval (the google
    /// workspace ones, 2026-07-28) require it: a client that does
    /// not declare it gets the approval-required results silently
    /// withheld (their DATA_PROTECTION_POLICY). Empty (default) =
    /// the session mode (the initialize handshake)
    #[serde(default)]
    pub protocol_version: Option<String>,
}

/// the protocol version we announce (the oldest stable one and
/// universal: the server responds with the version it supports)
const PROTOCOL_VERSION: &str = "2024-11-05";
/// 5.16: the streamable HTTP transport was introduced in this
/// spec version (the official hosted servers speak it); same
/// rule: we propose, the server confirms
const HTTP_PROTOCOL_VERSION: &str = "2025-03-26";
/// per-request timeout (seconds): a hanging server does not
/// block the ask forever
const REQUEST_TIMEOUT_SECS: u64 = 60;
/// 5.16c: the google token endpoint (the catalog's OAuth
/// servers are the official google ones; the grant is the
/// standard refresh_token one)
const OAUTH_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
/// 5.16c: the cached access token stops being used this many
/// seconds BEFORE the expiry google announced (the margin
/// avoids a 401 in the middle of a call; the 401 retry covers
/// the rest)
const OAUTH_REFRESH_MARGIN_SECS: u64 = 60;

/// the result of tools/list (pure function, testable): the
/// JSON-RPC result -> the list of ToolDef (the schema goes in
/// "inputSchema").
pub fn parse_tool_list(result: &J) -> Vec<ToolDef> {
    result
        .get("tools")
        .and_then(|t| t.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    Some(ToolDef {
                        name: t.get("name")?.as_str()?.to_string(),
                        description: t
                            .get("description")
                            .and_then(|d| d.as_str())
                            .unwrap_or("")
                            .to_string(),
                        parameters: t.get("inputSchema").cloned().unwrap_or_else(|| {
                            json!({"type": "object", "properties": {}})
                        }),
                        // 5.16r (3): the SERVER'S own declaration
                        // (the protocol's annotation). Data from the
                        // server, the code never guesses: absent =
                        // unknown (the call stays sequential)
                        read_only_hint: t
                            .get("annotations")
                            .and_then(|a| a.get("readOnlyHint"))
                            .and_then(|h| h.as_bool()),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// the result of tools/call (pure function, testable): the
/// content[] parts -> one text (the textual parts, in order).
pub fn join_content(result: &J) -> Result<String, String> {
    let parts = result
        .get("content")
        .and_then(|c| c.as_array())
        .ok_or_else(|| "mcp: tools/call sem content".to_string())?;
    let mut out = String::new();
    for p in parts {
        if let Some(t) = p.get("text").and_then(|t| t.as_str()) {
            out.push_str(t);
        }
    }
    if out.trim().is_empty() {
        return Err("mcp: tools/call devolveu content vazio".to_string());
    }
    Ok(out)
}

/// 5.16l: the server's PAUSE of a tool call (the form elicitation,
/// spec 2026-07-28): before running, the server asks a HUMAN for
/// the decision. All the fields are the server's own (the action
/// preview, the question, the choices) — the daemon renders them
/// to the user and echoes the user's choice back; nothing here is
/// invented or hardcoded (the labels arrive already localized)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpApproval {
    /// the opaque state (echoed UNCHANGED on the retry; it binds
    /// the decision to the exact arguments of the initial call —
    /// changing anything invalidates the approval)
    pub request_state: String,
    /// the server's preview of the action (markdown)
    pub message: String,
    /// the server's confirmation question
    pub title: String,
    /// the choices, in the server's order: (the value to send
    /// back, the human label)
    pub choices: Vec<(String, String)>,
}

/// the result of a tools/call: the final text, or the pause for a
/// human approval (5.16l)
#[derive(Debug, Clone)]
pub enum McpCallResult {
    Text(String),
    Approval(McpApproval),
}

/// 5.16l: the input_required result (pure function, testable) ->
/// the approval the user has to decide. None = not an approval
/// pause (the result is final, whatever it says — errors included)
pub fn parse_approval(result: &J) -> Option<McpApproval> {
    if result.get("resultType").and_then(|v| v.as_str()) != Some("input_required") {
        return None;
    }
    let params = result
        .get("inputRequests")?
        .get("approval_choice")?
        .get("params")?;
    let message = params
        .get("message")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .to_string();
    let choice = params
        .get("requestedSchema")?
        .get("properties")?
        .get("approval_choice")?;
    let values = choice.get("enum")?.as_array()?.clone();
    let names = choice
        .get("enumNames")
        .and_then(|e| e.as_array())
        .cloned()
        .unwrap_or_default();
    let choices: Vec<(String, String)> = values
        .iter()
        .enumerate()
        .filter_map(|(i, v)| {
            Some((
                v.as_str()?.to_string(),
                names
                    .get(i)
                    .and_then(|n| n.as_str())
                    .unwrap_or("")
                    .to_string(),
            ))
        })
        .collect();
    if choices.is_empty() {
        return None;
    }
    let title = choice
        .get("title")
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .to_string();
    let request_state = result.get("requestState")?.as_str()?.to_string();
    Some(McpApproval {
        request_state,
        message,
        title,
        choices,
    })
}

/// 5.16: the streamable HTTP transport (spec 2025-03-26):
/// JSON-RPC over POST; the response is application/json or
/// text/event-stream; the session id (set by the server on
/// initialize) goes back in the header of the next requests
struct HttpTransport {
    url: String,
    token_file: Option<std::path::PathBuf>,
    /// 5.16c: OAuth auto-refresh (empty refresh_file = off)
    client_id: String,
    refresh_file: Option<std::path::PathBuf>,
    token_url: String,
    /// the client secret file (None = public client)
    client_secret_file: Option<std::path::PathBuf>,
    /// 5.48: the vault (the user's standard: everything in
    /// secrets). Some = the tokens are read from it first (the id
    /// is the config's path: `mcp:<path>`) and the plaintext
    /// files are never written again. None = the legacy files
    /// (the tests; a house without the vault)
    vault: Option<Arc<crate::secrets::SecretStore>>,
    /// 5.16c: the access token minted by the refresh grant
    token_cache: Mutex<Option<CachedToken>>,
    /// the Mcp-Session-Id (set by the server on initialize)
    session: Mutex<Option<String>>,
    /// 5.16f: the static extra headers (from the config)
    headers: std::collections::BTreeMap<String, String>,
    /// 5.16l: the user-configured protocol version (Some = the
    /// stateless wire: the version header + the _meta capabilities
    /// on every request, no initialize/session)
    protocol_version: Option<String>,
    /// 5.16l: the Accept-Language the daemon sends (the server
    /// localizes its messages — e.g. the approval prompts — in the
    /// user's language). Empty = not sent (the server's default)
    accept_language: String,
}

/// 5.16c: the cached result of an OAuth refresh grant
#[derive(Clone)]
struct CachedToken {
    access: String,
    /// the moment the token stops being used (the expiry minus
    /// the margin)
    valid_until: std::time::SystemTime,
}

/// 5.16c: the answer of a POST before the status/transport
/// handling: the status + body, or a transport-level failure
/// (the 401 retry needs the STATUS, not the formatted error)
enum Raw {
    /// status + body (any status)
    Http(u16, String),
    /// transport-level failure (dns, connect, timeout, ...)
    Fail(String),
}

impl HttpTransport {
    /// 5.48: one secret value: the vault first (the id is the
    /// config's path, so the shared files — the google refresh —
    /// resolve to one entry), the file as the fallback (and the
    /// migration's source)
    fn secret_value(&self, p: &Path, name: &str, what: &str) -> Result<String, String> {
        let id = format!("mcp:{}", p.to_string_lossy().trim());
        if let Some(v) = self.vault.as_ref() {
            if let Ok(Some(t)) = v.retrieve(&id) {
                let t = t.trim().to_string();
                if !t.is_empty() {
                    return Ok(t);
                }
            }
        }
        let t = std::fs::read_to_string(p).map_err(|_| {
            format!(
                "mcp {name}: {what} not available (the vault missed and the file is unreadable: {})",
                p.display()
            )
        })?;
        let t = t.trim().to_string();
        if t.is_empty() {
            return Err(format!(
                "mcp {name}: {what} not available (the vault missed and the file is empty: {})",
                p.display()
            ));
        }
        Ok(t)
    }

    /// the bearer token without auto-refresh (5.16): re-read from
    /// the vault (5.48) or the file on EVERY request (OAuth
    /// tokens expire in ~1h; a refresh script can update the file
    /// without restarting the daemon). No token_file = no auth
    /// header (some hosted servers need no token)
    fn read_token(&self, name: &str) -> Result<Option<String>, String> {
        match &self.token_file {
            None => Ok(None),
            Some(p) => Ok(Some(self.secret_value(p, name, "token file")?)),
        }
    }

    /// 5.16c: the bearer for the request. With auto-refresh the
    /// daemon mints the access token from the refresh grant
    /// (cached until near expiry); without, the 5.16 behavior
    /// (the token_file, re-read per request)
    fn bearer(&self, name: &str) -> Result<Option<String>, String> {
        let Some(rf) = &self.refresh_file else {
            return self.read_token(name);
        };
        let now = std::time::SystemTime::now();
        if let Some(c) = self.token_cache.lock().ok().and_then(|g| (*g).clone()) {
            if now < c.valid_until {
                return Ok(Some(c.access));
            }
        }
        let rt = self.secret_value(rf, name, "refresh token file")?;
        // the grant form: the client secret goes in when the
        // client is confidential (a file with the registered
        // secret — the provider requires it in EVERY grant)
        let mut form = vec![
            ("grant_type".to_string(), "refresh_token".to_string()),
            ("refresh_token".to_string(), rt),
            ("client_id".to_string(), self.client_id.clone()),
        ];
        if let Some(sf) = &self.client_secret_file {
            let s = self.secret_value(sf, name, "client secret file")?;
            form.push(("client_secret".to_string(), s));
        }
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS))
            .build()
            .map_err(|e| format!("mcp {name}: http client: {e}"))?;
        let resp = client
            .post(&self.token_url)
            .form(&form)
            .send()
            .map_err(|e| format!("mcp {name}: oauth refresh: {e}"))?;
        let status = resp.status().as_u16();
        let body = resp.text().unwrap_or_default();
        if !(200..300).contains(&status) {
            let short: String = body.chars().take(200).collect();
            return Err(format!("mcp {name}: oauth refresh: http {status}: {short}"));
        }
        let v: J = serde_json::from_str(&body)
            .map_err(|e| format!("mcp {name}: oauth refresh: json: {e}"))?;
        let access = v
            .get("access_token")
            .and_then(|t| t.as_str())
            .ok_or_else(|| format!("mcp {name}: oauth refresh: no access_token in the answer"))?
            .to_string();
        let expires_in = v.get("expires_in").and_then(|t| t.as_u64()).unwrap_or(3600);
        let secs = expires_in.saturating_sub(OAUTH_REFRESH_MARGIN_SECS.min(expires_in));
        let valid_until = std::time::SystemTime::now() + Duration::from_secs(secs);
        if let Ok(mut g) = self.token_cache.lock() {
            *g = Some(CachedToken {
                access: access.clone(),
                valid_until,
            });
        }
        // 5.48: the vault is the store — the RT rotation goes to
        // the vault (id = the config's path) and the plaintext
        // files are NEVER written again (the access-token mirror
        // would recreate them hourly). Without the vault, the
        // legacy files keep the 5.16 behavior
        match self.vault.as_ref() {
            Some(store) => {
                let rt_id = format!("mcp:{}", rf.to_string_lossy().trim());
                if let Some(nrt) = v.get("refresh_token").and_then(|t| t.as_str()) {
                    if !nrt.trim().is_empty() {
                        let _ = store.store_scoped(&rt_id, "", nrt.trim());
                    }
                }
            }
            None => {
                // the token_file mirrors the live token (the file the
                // user sees always holds a working token; best effort)
                if let Some(tf) = &self.token_file {
                    let _ = std::fs::write(tf, access.as_bytes());
                }
                // refresh token rotation (google's single-use RTs: a
                // grant returns the NEW one and the old one dies — the
                // file must hold the live one, or the next refresh fails
                // with invalid_grant)
                if let Some(nrt) = v.get("refresh_token").and_then(|t| t.as_str()) {
                    if !nrt.trim().is_empty() {
                        let _ = std::fs::write(rf, nrt.trim());
                    }
                }
            }
        }
        Ok(Some(access))
    }

    /// a JSON-RPC request over POST. id=None = notification
    /// (the server answers 202 with no body). 5.16c: a 401 with
    /// auto-refresh forces one fresh token + one retry
    fn request(&self, name: &str, method: &str, params: J, id: Option<u64>) -> Result<J, String> {
        let mut retried = false;
        loop {
            let token = self.bearer(name)?;
            match self.send(name, method, params.clone(), id, token.as_deref()) {
                Ok(r) => return Ok(r),
                Err(Raw::Fail(e)) => return Err(e),
                Err(Raw::Http(401, _))
                    if !retried && self.refresh_file.is_some() =>
                {
                    // the token died in flight (google revoked
                    // it, or the clock slipped): one fresh token,
                    // one retry
                    if let Ok(mut g) = self.token_cache.lock() {
                        *g = None;
                    }
                    retried = true;
                }
                Err(Raw::Http(code, body)) => {
                    let short: String = body.chars().take(200).collect();
                    return Err(format!("mcp {name}: {method}: http {code}: {short}"));
                }
            }
        }
    }

    /// the one attempt: POST the message, apply the status and
    /// transport (json or SSE) rules, extract the result
    fn send(
        &self,
        name: &str,
        method: &str,
        params: J,
        id: Option<u64>,
        token: Option<&str>,
    ) -> Result<J, Raw> {
        let mut params = params;
        // 5.16l: the stateless wire — no initialize to declare the
        // client once: the version + the client's capabilities
        // (the form elicitation) ride in params._meta on EVERY
        // request (notifications carry no params, they skip it)
        if let Some(pv) = &self.protocol_version {
            if id.is_some() {
                params["_meta"] = json!({
                    "io.modelcontextprotocol/protocolVersion": pv,
                    "io.modelcontextprotocol/clientInfo": {"name": "nous", "version": "5.16"},
                    "io.modelcontextprotocol/clientCapabilities": {
                        "elicitation": {"form": {}}
                    }
                });
            }
        }
        let mut msg = json!({"jsonrpc": "2.0", "method": method, "params": params});
        if let Some(i) = id {
            msg["id"] = json!(i);
        }
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS))
            .build()
            .map_err(|e| Raw::Fail(format!("mcp {name}: http client: {e}")))?;
        let mut req = client
            .post(&self.url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        // 5.16f: the static extra headers (the gitlab tool-name
        // prefix, ...) — the config's, on every request
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        // 5.16l: the stateless wire headers (the version on every
        // request; the method; the tool name on the calls)
        if let Some(pv) = &self.protocol_version {
            req = req.header("MCP-Protocol-Version", pv.as_str());
            req = req.header("Mcp-Method", method);
            if let Some(n) = params.get("name").and_then(|n| n.as_str()) {
                req = req.header("Mcp-Name", n);
            }
        }
        // 5.16l: the user's language (the server localizes its
        // messages — e.g. the approval prompts — in it)
        if !self.accept_language.is_empty() {
            req = req.header("Accept-Language", self.accept_language.as_str());
        }
        if let Some(t) = token {
            req = req.header("Authorization", format!("Bearer {t}"));
        }
        if let Some(s) = self.session.lock().map(|g| g.clone()).unwrap_or_default() {
            req = req.header("Mcp-Session-Id", s);
        }
        let resp = req
            .body(msg.to_string())
            .send()
            .map_err(|e| Raw::Fail(format!("mcp {name}: {method}: {e}")))?;
        let status = resp.status().as_u16();
        // the server may set the session on initialize: keep it
        if let Some(s) = resp.headers().get("Mcp-Session-Id").and_then(|v| v.to_str().ok()) {
            if !s.is_empty() {
                if let Ok(mut g) = self.session.lock() {
                    *g = Some(s.to_string());
                }
            }
        }
        if status == 202 {
            return Ok(J::Null); // notification accepted
        }
        if !(200..300).contains(&status) {
            let body = resp.text().unwrap_or_default();
            // some gateways (the official google MCP one) answer a
            // non-2xx STATUS next to a VALID json-rpc document
            // (403 with the full tools list). The json-rpc layer is
            // the source of truth: a body carrying the matching id
            // is a real answer; without it, the status rules
            if let Some(i) = id {
                if let Ok(v) = serde_json::from_str::<J>(&body) {
                    if v.get("id").and_then(|x| x.as_u64()) == Some(i)
                        && (v.get("result").is_some() || v.get("error").is_some())
                    {
                        return match v.get("error") {
                            Some(err) => {
                                Err(Raw::Fail(format!("mcp {name}: {method}: {err}")))
                            }
                            None => Ok(v.get("result").cloned().unwrap_or(J::Null)),
                        };
                    }
                }
            }
            return Err(Raw::Http(status, body));
        }
        let ct = resp
            .headers()
            .get("Content-Type")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string())
            .unwrap_or_default();
        let body = resp
            .text()
            .map_err(|e| Raw::Fail(format!("mcp {name}: {method}: body: {e}")))?;
        if ct.contains("text/event-stream") {
            let v = match id {
                Some(i) => parse_sse(&body, i),
                None => {
                    return Err(Raw::Fail(format!(
                        "mcp {name}: {method}: SSE answer to a notification"
                    )))
                }
            }
            .map_err(Raw::Fail)?;
            // same extraction as the JSON path: the SSE frame carries
            // the full JSON-RPC message, we return only its result
            return match v.get("error") {
                Some(err) => Err(Raw::Fail(format!("mcp {name}: {method}: {err}"))),
                None => Ok(v.get("result").cloned().unwrap_or(J::Null)),
            };
        }
        let v: J = serde_json::from_str(&body)
            .map_err(|e| Raw::Fail(format!("mcp {name}: {method}: json: {e}")))?;
        match v.get("error") {
            Some(err) => Err(Raw::Fail(format!("mcp {name}: {method}: {err}"))),
            None => Ok(v.get("result").cloned().unwrap_or(J::Null)),
        }
    }
}

/// 5.16: the data: lines of an SSE body carry the JSON-RPC
/// messages (pure function, testable): return the one with the
/// matching id
pub fn parse_sse(body: &str, id: u64) -> Result<J, String> {
    for line in body.lines() {
        let l = line.trim();
        let Some(payload) = l.strip_prefix("data:") else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<J>(payload.trim()) else {
            continue;
        };
        if v.get("id").and_then(|i| i.as_u64()) == Some(id) {
            return Ok(v);
        }
    }
    Err(format!("mcp: no response for id {id} in the SSE stream"))
}

/// the transport of a server (5.16: stdio is the original,
/// streamable HTTP is the one for the official hosted servers)
///
/// the Http variant is boxed: it is far larger than the Stdio one
/// (the url, the OAuth fields, the token cache, the headers, the
/// session), and an inline variant would bloat the whole enum (the
/// clippy large_enum_variant lint fails the CI on Linux). The Box
/// keeps the enum small (a pointer) and the auto-deref makes every
/// `match &transport { Transport::Http(http) => ... }` unchanged.
enum Transport {
    Stdio {
        /// the process (stdout was already handed to the reading
        /// thread; the handle stays here for the kill in Drop)
        child: Mutex<Option<Child>>,
        stdin: Mutex<Option<Box<dyn Write + Send>>>,
        /// the lines the server writes (the reading thread
        /// sends them here). Mutex: the Receiver is not Sync and
        /// the registry is read from several threads (concurrent
        /// requests 5.6.2)
        rx: Mutex<mpsc::Receiver<String>>,
    },
    Http(Box<HttpTransport>),
}

pub struct McpServer {
    cfg: McpServerCfg,
    transport: Transport,
    dead: Arc<AtomicBool>,
    next_id: AtomicU64,
    /// one in-flight request per server
    call_lock: Mutex<()>,
    /// 5.16: the last request error (the /mcps state shows WHY a
    /// server is down — e.g.: the token expired; empty = none)
    last_err: Mutex<Option<String>>,
}

impl McpServer {
    /// stdio: launches the process + the reading thread. 5.16:
    /// a server with a url starts as streamable HTTP (no
    /// process). The handshake is left to the registry: only
    /// there it is known if the server speaks MCP
    /// 5.16l: `accept_language` is the daemon's UI language as a
    /// BCP-47 list (the server localizes its messages in it)
    fn start(
        cfg: McpServerCfg,
        accept_language: &str,
        vault: Option<Arc<crate::secrets::SecretStore>>,
    ) -> Result<Self, String> {
        let transport = if !cfg.url.is_empty() {
            let token_file = if cfg.token_file.is_empty() {
                None
            } else {
                Some(std::path::PathBuf::from(&cfg.token_file))
            };
            let refresh_file = if cfg.refresh_file.is_empty() {
                None
            } else {
                Some(std::path::PathBuf::from(&cfg.refresh_file))
            };
            Transport::Http(Box::new(HttpTransport {
                url: cfg.url.clone(),
                token_file,
                client_id: cfg.client_id.clone(),
                refresh_file,
                token_url: if cfg.token_url.is_empty() {
                    OAUTH_TOKEN_URL.to_string()
                } else {
                    cfg.token_url.clone()
                },
                client_secret_file: if cfg.client_secret_file.is_empty() {
                    None
                } else {
                    Some(std::path::PathBuf::from(&cfg.client_secret_file))
                },
                vault,
                token_cache: Mutex::new(None),
                session: Mutex::new(None),
                headers: cfg.headers.clone(),
                protocol_version: cfg.protocol_version.clone(),
                accept_language: accept_language.to_string(),
            }))
        } else {
            
            Self::start_stdio(&cfg)?
        };
        Ok(Self {
            cfg,
            transport,
            dead: Arc::new(AtomicBool::new(false)),
            next_id: AtomicU64::new(1),
            call_lock: Mutex::new(()),
            last_err: Mutex::new(None),
        })
    }

    /// the stdio transport: the process + the reading thread
    fn start_stdio(cfg: &McpServerCfg) -> Result<Transport, String> {
        let mut child = Command::new(&cfg.command)
            .args(&cfg.args)
            .envs(&cfg.env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("mcp {}: falha ao arrancar '{}': {e}", cfg.name, cfg.command))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| format!("mcp {}: sem stdout do processo", cfg.name))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| format!("mcp {}: sem stdin do processo", cfg.name))?;
        let (tx, rx) = mpsc::channel::<String>();
        std::thread::Builder::new()
            .name(format!("mcp-{}", cfg.name))
            .spawn(move || {
                let mut r = BufReader::new(stdout);
                let mut line = String::new();
                loop {
                    line.clear();
                    match r.read_line(&mut line) {
                        Ok(0) => break, // EOF: the server ended
                        Ok(_) => {
                            let l = line.trim().to_string();
                            if l.is_empty() {
                                continue;
                            }
                            if tx.send(l).is_err() {
                                break; // the reader already left
                            }
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|e| format!("mcp {}: falha na thread de leitura: {e}", cfg.name))?;
        Ok(Transport::Stdio {
            child: Mutex::new(Some(child)),
            stdin: Mutex::new(Some(Box::new(stdin))),
            rx: Mutex::new(rx),
        })
    }

    /// 5.16l: the stateless wire (HTTP + the user-configured
    /// protocol version): no initialize/session — the capabilities
    /// ride per request
    fn stateless(&self) -> bool {
        matches!(&self.transport, Transport::Http(h) if h.protocol_version.is_some())
    }

    /// MCP handshake: initialize -> notifications/initialized ->
    /// tools/list. Returns the tools (may be empty: the
    /// server may serve only prompts/resources). 5.16l: the
    /// stateless servers have no initialize — tools/list is the
    /// whole handshake
    fn handshake(&self) -> Result<Vec<ToolDef>, String> {
        if self.stateless() {
            let res = self.request("tools/list", json!({}))?;
            return Ok(parse_tool_list(&res));
        }
        // 5.16: the streamable HTTP transport arrived in spec
        // 2025-03-26; stdio keeps the universal older one
        let version = match &self.transport {
            Transport::Http(_) => HTTP_PROTOCOL_VERSION,
            Transport::Stdio { .. } => PROTOCOL_VERSION,
        };
        let res = self.request(
            "initialize",
            json!({
                "protocolVersion": version,
                "capabilities": {},
                "clientInfo": {"name": "nous", "version": "5.7"}
            }),
        )?;
        if res.get("serverInfo").is_none() {
            return Err(format!(
                "mcp {}: handshake sem serverInfo (nao e um servidor MCP?)",
                self.cfg.name
            ));
        }
        self.notify("notifications/initialized")?;
        let res = self.request("tools/list", json!({}))?;
        Ok(parse_tool_list(&res))
    }

    /// writes a line to stdin (the protection is the stdin mutex)
    fn write_line_std(
        stdin: &Mutex<Option<Box<dyn Write + Send>>>,
        name: &str,
        line: &str,
    ) -> Result<(), String> {
        let mut st = stdin
            .lock()
            .map_err(|_| format!("mcp {name}: stdin bloqueada"))?;
        let st = st
            .as_mut()
            .ok_or_else(|| format!("mcp {name}: stdin fechada"))?;
        st.write_all(line.as_bytes())
            .and_then(|_| st.write_all(b"\n"))
            .and_then(|_| st.flush())
            .map_err(|e| format!("mcp {name}: escrever no stdin: {e}"))
    }

    fn notify(&self, method: &str) -> Result<(), String> {
        let msg = json!({"jsonrpc": "2.0", "method": method});
        match &self.transport {
            Transport::Stdio { stdin, .. } => {
                Self::write_line_std(stdin, &self.cfg.name, &msg.to_string())
            }
            Transport::Http(http) => {
                http.request(&self.cfg.name, method, J::Null, None).map(|_| ())
            }
        }
    }

    /// a JSON-RPC request (unique id; waits for the response with
    /// the matching id, with timeout). Only one in flight per
    /// server: a BLOCKING lock (the wait is the fix, 5.17.7) — the
    /// lock is per server, so different servers stay parallel.
    /// 5.16: stdio waits on the reading thread's channel; HTTP
    /// does the POST (the reqwest timeout plays the deadline).
    /// The outcome is kept in last_err (the /mcps state).
    fn request(&self, method: &str, params: J) -> Result<J, String> {
        let r = self.request_inner(method, params);
        if let Ok(mut g) = self.last_err.lock() {
            match &r {
                Ok(_) => *g = None,
                Err(e) => *g = Some(e.clone()),
            }
        }
        r
    }

    fn request_inner(&self, method: &str, params: J) -> Result<J, String> {
        if self.dead.load(Ordering::Relaxed) {
            return Err(format!("mcp {}: servidor inativo", self.cfg.name));
        }
        // 5.17.7 (fix, MEASURED in the daemon's log: two parallel
        // get_thread/search_threads to gmail failed in 0ms with
        // "servidor ocupado" on every parallel round): the 5.16r(3)
        // parallel batch sends the model's consecutive read-only
        // calls at the SAME server, and the old try_lock killed the
        // second one instantly. Worse, in stdio the line was ALREADY
        // WRITTEN to stdin before the try_lock: the first call's read
        // loop could then consume the second's response (the id did
        // not match: discarded) and the second request was lost for
        // good. Now the lock is acquired FIRST (covering the write
        // and the wait) and it BLOCKS: the second call simply waits
        // for the first to finish. The wait is one request per
        // server; servers never queue behind each other
        let _lock = self
            .call_lock
            .lock()
            .map_err(|_| format!("mcp {}: lock bloqueada", self.cfg.name))?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        match &self.transport {
            Transport::Http(http) => {
                http.request(&self.cfg.name, method, params, Some(id))
            }
            Transport::Stdio { stdin, rx, .. } => {
                let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
                Self::write_line_std(stdin, &self.cfg.name, &msg.to_string())?;
                let deadline = Instant::now() + Duration::from_secs(REQUEST_TIMEOUT_SECS);
                loop {
                    let rest = deadline.saturating_duration_since(Instant::now());
                    if rest.is_zero() {
                        return Err(format!("mcp {}: timeout em {method}", self.cfg.name));
                    }
                    let rx = match rx.lock() {
                        Ok(r) => r,
                        Err(_) => {
                            return Err(format!("mcp {}: canal bloqueado", self.cfg.name));
                        }
                    };
                    match rx.recv_timeout(rest) {
                        Ok(l) => {
                            if let Ok(v) = serde_json::from_str::<J>(&l) {
                                if v.get("id").and_then(|i| i.as_u64()) == Some(id) {
                                    return match v.get("error") {
                                        Some(err) => Err(format!(
                                            "mcp {}: {method}: {err}",
                                            self.cfg.name
                                        )),
                                        None => Ok(v.get("result").cloned().unwrap_or(J::Null)),
                                    };
                                }
                            }
                            // notification or line without id: continue
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            return Err(format!("mcp {}: timeout em {method}", self.cfg.name));
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            self.dead.store(true, Ordering::Relaxed);
                            return Err(format!("mcp {}: o servidor terminou", self.cfg.name));
                        }
                    }
                }
            }
        }
    }

    /// runs a server tool (the result goes to the model as text —
    /// or the call pauses for a human approval, 5.16l)
    pub fn call(&self, name: &str, args: &J) -> Result<McpCallResult, String> {
        self.call_inner(name, args, None, None)
    }

    /// 5.16l: the retry AFTER the user decided (the SAME name and
    /// arguments — the requestState binds the decision to them;
    /// the server refuses a retry with changed arguments)
    pub fn call_approved(
        &self,
        name: &str,
        args: &J,
        request_state: &str,
        choice: &str,
    ) -> Result<McpCallResult, String> {
        self.call_inner(name, args, Some(request_state), Some(choice))
    }

    fn call_inner(
        &self,
        name: &str,
        args: &J,
        request_state: Option<&str>,
        choice: Option<&str>,
    ) -> Result<McpCallResult, String> {
        let mut params = json!({"name": name, "arguments": args});
        if let Some(rs) = request_state {
            // the decision rides at the TOP of params (not inside
            // _meta) — the server's documented shape
            params["requestState"] = json!(rs);
            params["inputResponses"] = json!({
                "approval_choice": {
                    "action": "accept",
                    "content": {"approval_choice": choice.unwrap_or("")}
                }
            });
        }
        let res = self.request("tools/call", params)?;
        // 5.16l: the server paused the call and asked a HUMAN —
        // the decision is not here, the daemon asks the user
        if let Some(a) = parse_approval(&res) {
            return Ok(McpCallResult::Approval(a));
        }
        let t = join_content(&res)?;
        if res.get("isError").and_then(|e| e.as_bool()) == Some(true) {
            Err(t)
        } else {
            Ok(McpCallResult::Text(t))
        }
    }

    pub fn dead(&self) -> bool {
        self.dead.load(Ordering::Relaxed)
    }

    /// 5.17.7: the server's LIVE bearer (the house's own tools talk
    /// to the provider's REST API with the SAME OAuth the server
    /// uses — the mail_download tool, the gmail API). Http = the
    /// transport's bearer (the auto-refresh included: the file is
    /// re-read, the token is minted near expiry, rotated). Stdio =
    /// no bearer (the process carries its own auth)
    pub fn bearer_token(&self) -> Result<Option<String>, String> {
        match &self.transport {
            Transport::Http(http) => http.bearer(&self.cfg.name),
            Transport::Stdio { .. } => {
                Err(format!("mcp {}: o stdio nao tem bearer", self.cfg.name))
            }
        }
    }

    /// 5.16: the state of this server (the registry maps it for
    /// /v1/tools and the user logs)
    pub(crate) fn status(&self, tools: usize) -> J {
        let err = self
            .last_err
            .lock()
            .map(|g| g.clone())
            .ok()
            .flatten()
            .unwrap_or_default();
        json!({
            "nome": self.cfg.name,
            "aliases": self.cfg.aliases,
            "transporte": match &self.transport {
                Transport::Http(_) => "http",
                Transport::Stdio { .. } => "stdio",
            },
            "ferramentas": tools,
            "ativo": !self.dead(),
            "erro": err,
        })
    }
}

impl Drop for McpServer {
    fn drop(&mut self) {
        // only the stdio transport owns a process; HTTP has
        // nothing to kill (the session ends with the process)
        if let Transport::Stdio { child, .. } = &self.transport {
            if let Ok(mut g) = child.lock() {
                if let Some(c) = g.as_mut() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
            }
        }
    }
}

/// the set of live MCP servers + the tools they exposed (the
/// daemon creates it at start; Drop kills the processes)
/// 5.16j: does the question mention any of the words? Whole-word
/// match (casefold; the trailing 's' is optional in both
/// directions: the server "task" matches "tasks" and vice versa).
/// No vocabulary anywhere: the caller decides the words (the
/// daemon passes the name the USER gave the server in the config
/// — rename the server and the trigger follows). Pure, testable.
/// 5.16n: accents do not break the trigger (MEASURED: "calendário"
/// split in "calend" + "rio" and the alias "calendario" never
/// matched) — norm_pt folds the diacritics (the system's shared
/// normalization: lowercase + no accents), on the question AND on
/// the words (an accented alias matches too)
pub fn question_mentions(words: &[String], question: &str) -> bool {
    let q = crate::text::norm_pt(question);
    let tokens: Vec<String> = q
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect();
    for w in words {
        let wn = crate::text::norm_pt(w);
        let w2 = wn.trim_end_matches('s').to_string();
        for t in &tokens {
            let t2 = t.trim_end_matches('s');
            if *t == wn || (!w2.is_empty() && (*t == w2 || t2 == w2)) {
                return true;
            }
        }
    }
    false
}

/// 5.55 (A/B, 2026-12-21): the EXACT mention (the server's `exact`
/// flag): the whole word equals the name or an alias (casefold +
/// accent-normalized, like the folding version) — but NO
/// singular/plural folding. MEASURED: the generic EN word "task"
/// must not point at the 'tasks' server, while the user's PT
/// phrasings still match through the exact aliases. Pure
/// (testable); the same shape as question_mentions
pub fn question_mentions_exact(words: &[String], question: &str) -> bool {
    let q = crate::text::norm_pt(question);
    let tokens: Vec<&str> = q
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|t| !t.is_empty())
        .collect();
    for w in words {
        let wn = crate::text::norm_pt(w);
        if tokens.iter().any(|t| *t == wn) {
            return true;
        }
    }
    false
}

/// 5.64 (the user's decision: "put it the right way"): the approval
/// policy for a model-driven MCP call is DEFAULT-DENY. A tool runs
/// free only with POSITIVE evidence it is read-only:
/// 1. the server's own protocol annotation (readOnlyHint = true —
///    data from the server, not a guess: parse_tool_list);
/// 2. an UN-ANNOTATED tool (None): the name's first 3 tokens carry a
///    known READ verb (list/get/search/...). This list only ever
///    LOOSENS, and only for servers that declare nothing.
///
/// Everything else asks the user: readOnlyHint = false, an
/// un-annotated name without a read verb (a future merge_/approve_/
/// set_...), or no tool definition at all.
///
/// The 5.62 write-verb allowlist is gone: it could not see verbs it
/// did not know (a future merge_ ran free) — the inverse (a read
/// allowlist, unknown = ask) fails in the safe direction
pub fn mcp_needs_approval(def: Option<&ToolDef>) -> bool {
    match def.and_then(|d| d.read_only_hint) {
        Some(true) => false,
        Some(false) => true,
        None => !is_read_tool_name(def.map(|d| d.name.as_str()).unwrap_or("")),
    }
}

/// the READ-verb allowlist (5.64): only used for tools whose server
/// gave NO annotation. MEASURED on the live set (114 MCP tools, the
/// read class used exactly these verbs): the list is the measured
/// set plus the obvious margin (analyze/view/find/query/describe)
pub fn is_read_tool_name(name: &str) -> bool {
    const READ: &[&str] = &[
        "list", "get", "search", "read", "suggest", "view", "show",
        "check", "download", "fetch", "find", "query", "describe",
        "analyze",
    ];
    let tokens: Vec<String> = name
        .split(['-', '_', '.'])
        .map(|t| t.to_ascii_lowercase())
        .take(3)
        .collect();
    tokens.iter().any(|t| READ.contains(&t.as_str()))
}

pub struct McpRegistry {
    servers: Vec<(McpServer, Vec<ToolDef>)>,
    /// 5.16: the servers that FAILED at start (the /mcps state
    /// shows them with the reason — the user sees the missing
    /// token, the 401; the house never falls and never hides)
    failed: Vec<J>,
    /// 5.19c: the servers paused at RUNTIME (the web's
    /// /mcp off <name>). Ephemeral: the config is the source of
    /// truth at the next start (a pause is a switch, not an edit)
    paused: Mutex<std::collections::HashSet<String>>,
    /// 5.62 (furo 2, MEASURED live): when true, a model-driven call to a
    /// WRITE-class tool asks the user FIRST (the daemon's own gate — the
    /// pre-5.62 behavior trusted the remote server to pause the call;
    /// MEASURED: a read tool ran with zero asks, and the write class
    /// (send_message, save_*, share_file...) rides the same path).
    /// Set from the config's [mcp] ask_writes (default true); the
    /// registry constructs with false and the daemon assigns it, so the
    /// existing tests (which build the registry directly) keep the
    /// silent behavior
    pub ask_writes: bool,
}

impl McpRegistry {
    /// launches the servers from the config (fail-soft: a dead
    /// server is logged and left without tools; the daemon continues)
    /// 5.16l: `accept_language` (the daemon's UI language, BCP-47)
    /// goes on every request (the servers localize their messages
    /// in it)
    pub fn start(
        cfgs: &[McpServerCfg],
        accept_language: &str,
        vault: Option<Arc<crate::secrets::SecretStore>>,
        log: &dyn Fn(&str),
    ) -> Self {
        let mut servers = Vec::new();
        let mut failed = Vec::new();
        for c in cfgs {
            let res: Result<(McpServer, Vec<ToolDef>), String> =
                McpServer::start(c.clone(), accept_language, vault.clone()).and_then(|s| {
                    let tools = s.handshake()?;
                    Ok((s, tools))
                });
            match res {
                Ok((s, tools)) => {
                    log(&format!(
                        "mcp {}: {} tool(s) ready",
                        c.name,
                        tools.len()
                    ));
                    servers.push((s, tools));
                }
                Err(e) => {
                    log(&format!("mcp: {e} (no tools from this server)"));
                    failed.push(json!({
                        "nome": c.name,
                        "transporte": if c.url.is_empty() { "stdio" } else { "http" },
                        "ferramentas": 0,
                        "ativo": false,
                        "erro": e,
                    }));
                }
            }
        }
        Self {
            servers,
            failed,
            paused: Mutex::new(std::collections::HashSet::new()),
            ask_writes: false,
        }
    }

    /// 5.19c: the runtime pause (the web's /mcp off|on). Ephemeral
    /// (the config wins at the next start). false = unknown server
    /// (the failed ones are off for good: no process to pause)
    pub fn set_paused(&self, name: &str, on: bool) -> bool {
        let live = self
            .servers
            .iter()
            .any(|(s, _)| s.cfg.name == name);
        if !live {
            return false;
        }
        let mut p = self.paused.lock().unwrap_or_else(|e| e.into_inner());
        if on {
            p.insert(name.to_string());
        } else {
            p.remove(name);
        }
        true
    }

    pub fn is_paused(&self, name: &str) -> bool {
        self.paused.lock().unwrap_or_else(|e| e.into_inner()).contains(name)
    }

    /// the tools of the live servers (unique names: the first
    /// server with the name wins; the paused are out — 5.19c)
    pub fn tools(&self) -> Vec<&ToolDef> {
        let mut seen = std::collections::HashSet::new();
        self.servers
            .iter()
            .filter(|(s, _)| !self.is_paused(&s.cfg.name))
            .flat_map(|(_, ts)| ts.iter())
            .filter(|t| seen.insert(t.name.clone()))
            .collect()
    }

    /// runs a tool of the live servers (None = not an MCP tool —
    /// the caller returns "ferramenta desconhecida"). The first
    /// element of the answer is the SERVER that ran it (the
    /// approval prompt shows it to the user — 5.16l)
    pub fn call(
        &self,
        name: &str,
        args: &J,
    ) -> Option<(String, Result<McpCallResult, String>)> {
        for (s, ts) in &self.servers {
            // 5.19c: the paused server is off (its tools are not
            // exposed, and its calls are not run either)
            if self.is_paused(&s.cfg.name) {
                continue;
            }
            if ts.iter().any(|t| t.name == name) {
                return Some((s.cfg.name.clone(), s.call(name, args)));
            }
        }
        None
    }

    /// 5.47: runs a tool on a NAMED server (the weekly report's
    /// email: the first-match of call() could run another server's
    /// same-named tool — here the server is explicit). None = the
    /// server is not live, or it has no tool with that name (the
    /// caller logs which of the two: check tools_for first)
    pub fn call_on(
        &self,
        server: &str,
        name: &str,
        args: &J,
    ) -> Option<Result<McpCallResult, String>> {
        for (s, ts) in &self.servers {
            if self.is_paused(&s.cfg.name) {
                continue;
            }
            if s.cfg.name == server {
                if ts.iter().any(|t| t.name == name) {
                    return Some(s.call(name, args));
                }
                return None;
            }
        }
        None
    }

    /// 5.16l: the retry with the user's decision (on the named
    /// server)
    pub fn call_approved(
        &self,
        server: &str,
        name: &str,
        args: &J,
        request_state: &str,
        choice: &str,
    ) -> Result<McpCallResult, String> {
        for (s, _) in &self.servers {
            if s.cfg.name == server {
                return s.call_approved(name, args, request_state, choice);
            }
        }
        Err(format!("mcp: o server '{server}' nao esta ativo"))
    }

    /// 5.16l: is there a live server on the stateless wire (the
    /// one that can pause a call for a human approval)? The agent's
    /// prompt gets the approval instructions only then
    pub fn has_elicitation(&self) -> bool {
        self.servers
            .iter()
            .any(|(s, _)| !self.is_paused(&s.cfg.name) && s.stateless())
    }

    /// the state per server (/v1/tools and the user logs).
    /// 5.16: the transport is part of the state (the user sees
    /// which servers are local processes and which are hosted)
    pub fn server_status(&self) -> Vec<J> {
        let mut out: Vec<J> = self
            .servers
            .iter()
            .map(|(s, ts)| {
                let mut j = s.status(ts.len());
                // 5.19c: the pause is a state of its own (the
                // server is alive; the switch is off)
                if self.is_paused(&s.cfg.name) {
                    j["ativo"] = json!(false);
                    j["pausado"] = json!(true);
                }
                j
            })
            .collect();
        // the failed ones come after (the user sees them WITH the
        // reason; before 5.16 they were only in the daemon log)
        out.extend(self.failed.iter().cloned());
        out
    }

    /// 5.16j: the live servers the question mentions ((server
    /// name, its tool names)) — the mechanical layer of the
    /// mandatory tool call (when the question names the system,
    /// the daemon demands the tool; the model no longer decides)
    pub fn mentioned_servers(&self, question: &str) -> Vec<(String, Vec<String>)> {
        let mut out = Vec::new();
        for (s, ts) in &self.servers {
            if self.is_paused(&s.cfg.name) {
                continue;
            }
            // the trigger words are the user's own: the server's
            // name + the aliases the user configured for it
            let mut words = vec![s.cfg.name.to_lowercase()];
            words.extend(
                s.cfg
                    .aliases
                    .iter()
                    .map(|a| a.to_lowercase()),
            );
            // 5.55: the server's exact flag (the config decides,
            // not the code): a common-word name like 'tasks'
            // matches only the exact word, no singular/plural
            // folding
            let mentioned = if s.cfg.exact {
                question_mentions_exact(&words, question)
            } else {
                question_mentions(&words, question)
            };
            if mentioned {
                let names: Vec<String> = ts.iter().map(|t| t.name.clone()).collect();
                out.push((s.cfg.name.clone(), names));
            }
        }
        out
    }

    /// 5.16q: the MCP tools of one server (the live list, the same
    /// data as tools()). The CHAT request keeps only the builtins +
    /// the servers the conversation touched (the 120+ definitions
    /// sent on every ask costed prefill in each LLM round —
    /// measured 20-60s per question)
    pub fn tools_for(&self, server: &str) -> Vec<ToolDef> {
        if self.is_paused(server) {
            return Vec::new();
        }
        self.servers
            .iter()
            .find(|(s, _)| s.cfg.name == server)
            .map(|(_, ts)| ts.clone())
            .unwrap_or_default()
    }

    /// 5.17.7: the live server by the WORD THE USER USES (its name
    /// or one of its aliases, casefolded, accents folded) — the
    /// same mapping as the trigger (the config's vocabulary, zero
    /// words in the code: rename the server or the aliases and the
    /// lookup follows). Used by the house's own tools that need a
    /// server's OAuth (mail_download)
    pub fn find_server(&self, word: &str) -> Option<&McpServer> {
        let w = crate::text::norm_pt(word);
        for (s, _) in &self.servers {
            if self.is_paused(&s.cfg.name) {
                continue;
            }
            let hit = crate::text::norm_pt(&s.cfg.name) == w
                || s
                    .cfg
                    .aliases
                    .iter()
                    .any(|a| crate::text::norm_pt(a) == w);
            if hit {
                return Some(s);
            }
        }
        None
    }

    /// 5.16q: the exposed servers of a conversation — the union of
    /// mentioned_servers over the user's messages (the current
    /// question + the session). The follow-up keeps its tools
    /// ("look at my schedule" ... "what about tomorrow?"). The
    /// trigger words are the user's own (name + aliases from the
    /// config — zero vocabulary in the code)
    pub fn exposed_servers(&self, user_msgs: &[&str]) -> Vec<(String, Vec<String>)> {
        let mut out: Vec<(String, Vec<String>)> = Vec::new();
        for q in user_msgs {
            for (n, ts) in self.mentioned_servers(q) {
                if !out.iter().any(|(s, _)| s.as_str() == n) {
                    out.push((n, ts));
                }
            }
        }
        out
    }
}

/// 5.48: the tokens live in the vault (the user's standard:
/// everything in secrets, the plaintext never on disk). One
/// import per unique path: the file's value goes to the vault id
/// `mcp:<path>` and the file is removed. The access-token
/// mirrors of the auto-refresh servers are NOT stored (they
/// expire in ~1h; the vault's refresh token regenerates them) —
/// only the durable credentials (the no-refresh servers' token,
/// the refresh token, the client secret). A vault that already
/// holds the id = the value is safe: the file is still removed.
/// The id is the path as the config writes it (trimmed): the
/// same path shared by several servers (the google refresh) =
/// one id, one value — the rotation cannot split the copies
pub fn migrate_tokens_to_vault(
    cfgs: &[McpServerCfg],
    vault: &crate::secrets::SecretStore,
    log: &dyn Fn(&str),
) {
    let mut seen: std::collections::HashSet<String> = Default::default();
    let mut import = |p: &str, durable: bool, log: &dyn Fn(&str)| -> bool {
        let p = p.trim();
        if p.is_empty() || !seen.insert(p.to_string()) {
            return true; // already handled (or nothing to do): not a failure
        }
        let path = std::path::PathBuf::from(p);
        if !path.is_file() {
            return vault.retrieve(&format!("mcp:{p}")).ok().flatten().is_some();
        }
        let id = format!("mcp:{p}");
        if durable && vault.retrieve(&id).ok().flatten().is_some() {
            let _ = std::fs::remove_file(&path);
            log(&format!("vault: {p} already in the vault; the plaintext file removed"));
            return true;
        }
        let Ok(value) = std::fs::read_to_string(&path) else {
            return false;
        };
        let value = value.trim().to_string();
        if value.is_empty() {
            return false;
        }
        if durable {
            if vault.store_scoped(&id, "", &value).is_ok() {
                let _ = std::fs::remove_file(&path);
                log(&format!("vault: imported {p} and removed the plaintext file"));
                true
            } else {
                log(&format!("vault: the import of {p} failed (the file stays)"));
                false
            }
        } else {
            // the access-token mirror: it expires in ~1h and the
            // vault's refresh token regenerates it; only the
            // plaintext goes away
            let _ = std::fs::remove_file(&path);
            log(&format!(
                "vault: the token mirror {p} removed (the vault's refresh token regenerates it)"
            ));
            true
        }
    };
    for c in cfgs {
        if !c.refresh_file.trim().is_empty() {
            // auto-refresh: the access token is a mirror (worthless
            // in ~1h); the mirror only goes away when the vault
            // HOLDS the refresh token (or already did)
            let rt_ok = import(&c.refresh_file, true, log);
            import(&c.client_secret_file, true, log);
            if rt_ok && !c.token_file.trim().is_empty() {
                import(&c.token_file, false, log);
            }
        } else if !c.token_file.trim().is_empty() {
            // no auto-refresh: the file IS the credential
            import(&c.token_file, true, log);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_tool_list_maps_the_mcp_format() {
        let v = json!({
            "tools": [
                {
                    "name": "busca",
                    "description": "busca coisas",
                    "inputSchema": {"type": "object", "properties": {"q": {"type": "string"}}}
                },
                {"name": "sem-descricao"}
            ]
        });
        let ts = parse_tool_list(&v);
        assert_eq!(ts.len(), 2);
        assert_eq!(ts[0].name, "busca");
        assert_eq!(ts[0].description, "busca coisas");
        assert_eq!(ts[0].parameters["properties"]["q"]["type"], "string");
        assert_eq!(ts[1].name, "sem-descricao");
        assert_eq!(ts[1].parameters["type"], "object"); // the default
    }

    // 5.16j: the question match (whole word; the trailing 's' in
    // both directions; no vocabulary in the code — the caller
    // passes the name the user gave the server). Motivating case
    // (measured in the daemon log): "show my google tasks"
    // answered from memory, list_tasks never called
    #[test]
    fn question_mentions_16j() {
        let tw = vec!["tasks".to_string()];
        // the motivating case: the PT question with the name of
        // the server (the user's own word for the system)
        assert!(question_mentions(
            &tw,
            "verifica as minhas tarefas do google tasks por favor"
        ));
        // whole word: "tasking" does not match "task"
        assert!(!question_mentions(&tw, "o que e tasking em software"));
        // the trailing 's' in both directions
        assert!(question_mentions(
            &["task".to_string()],
            "quais tasks estao abertas"
        ));
        assert!(question_mentions(
            &["tasks".to_string()],
            "quais task estao abertas"
        ));
        // casefold: the question may write the name capitalized
        assert!(question_mentions(
            &["gitlab".to_string()],
            "o merge request 42 no GitLab ja foi mergeado?"
        ));
        // no false positive: a different word
        assert!(!question_mentions(&["rss".to_string()], "mostra o feed da casa"));
        assert!(question_mentions(
            &["rss".to_string()],
            "qual e o rss da casa"
        ));
    }

    // 5.55 (A/B, 2026-12-21): the EXACT mention (the server's
    // `exact` flag) — the same casefold/accents as the folding
    // version, but NO singular/plural folding. MEASURED: the A/B's
    // coding task ("complete the task exactly as it describes")
    // false-triggered the 'tasks' server through the fold (the
    // generic EN word "task"); with the exact flag the user's PT
    // phrasings still match through the exact name/aliases
    #[test]
    fn question_mentions_exact_555() {
        // the user's real 'tasks' server: name + aliases
        let tw = vec![
            "tasks".to_string(),
            "tarefas".to_string(),
            "tarefa".to_string(),
        ];
        // the user's PT phrasings: the exact name/alias still matches
        assert!(question_mentions_exact(
            &tw,
            "verifica as minhas tarefas do google tasks por favor"
        ));
        assert!(question_mentions_exact(&tw, "quais tarefas estao abertas"));
        assert!(question_mentions_exact(&tw, "verifica a tarefa de amanha"));
        // casefold: like the folding's version
        assert!(question_mentions_exact(
            &["gitlab".to_string()],
            "o merge request 42 no GitLab ja foi mergeado?"
        ));
        // the A/B's false positive: the generic EN word "task" does
        // NOT point at the 'tasks' server anymore
        assert!(!question_mentions_exact(
            &tw,
            "read TASK.md in that directory and complete the task exactly as it describes"
        ));
        // no partial word, like the folding's version
        assert!(!question_mentions_exact(&tw, "o que e tasking em software"));
    }

    // 5.16n: the accents (MEASURED in the daemon log: the question
    // "tenho algo marcado hoje" with the accented "calendário"
    // never triggered the alias "calendario" — the tokenizer split
    // on the accented letter and the model invented the answer)
    #[test]
    fn question_mentions_16n_accents() {
        // the motivating case: accented question, unaccented alias
        assert!(question_mentions(
            &["calendar".to_string(), "agenda".to_string(), "calendario".to_string()],
            "tenho algo marcado hoje no calendário?"
        ));
        // accented question, exact accented alias
        assert!(question_mentions(
            &["Calendário".to_string()],
            "verifica o meu calendario"
        ));
        // unaccented question still matches the accented alias
        assert!(question_mentions(
            &["Calendário".to_string()],
            "verifica o meu calendário"
        ));
        // a different accented word does not false-positive
        assert!(!question_mentions(
            &["agenda".to_string()],
            "tenho algo marcado hoje no calendário?"
        ));
        // ASCII is unchanged (the 16j behavior)
        assert!(question_mentions(
            &["tasks".to_string()],
            "show my google tasks"
        ));
    }

    // 5.16r (3): the protocol's read-only annotation — the SERVER's
    // own declaration (the data, not the code's guess). Absent = None
    // (the daemon keeps the call sequential — conservative)
    #[test]
    fn parse_tool_list_reads_the_read_only_annotation() {
        let v = json!({
            "tools": [
                {
                    "name": "list_x",
                    "inputSchema": {"type": "object", "properties": {}},
                    "annotations": {"readOnlyHint": true}
                },
                {
                    "name": "make_x",
                    "inputSchema": {"type": "object", "properties": {}},
                    "annotations": {"readOnlyHint": false}
                },
                {
                    "name": "unknown_x",
                    "inputSchema": {"type": "object", "properties": {}}
                }
            ]
        });
        let ts = parse_tool_list(&v);
        assert_eq!(ts[0].read_only_hint, Some(true));
        assert_eq!(ts[1].read_only_hint, Some(false));
        assert_eq!(ts[2].read_only_hint, None);
    }

    #[test]
    fn parse_tool_list_empty_or_garbage() {
        assert!(parse_tool_list(&json!({})).is_empty());
        assert!(parse_tool_list(&json!({"tools": null})).is_empty());
        assert!(parse_tool_list(&J::String("x".into())).is_empty());
    }

    #[test]
    fn join_content_joins_the_text_parts() {
        let v = json!({"content": [
            {"type": "text", "text": "a "},
            {"type": "text", "text": "b"}
        ]});
        assert_eq!(join_content(&v).unwrap(), "a b");
        // non-textual parts are ignored (image, resource...)
        let v2 = json!({"content": [
            {"type": "image", "data": "xx"},
            {"type": "text", "text": "ok"}
        ]});
        assert_eq!(join_content(&v2).unwrap(), "ok");
    }

    #[test]
    fn join_content_errors_on_empty() {
        assert!(join_content(&json!({})).is_err());
        assert!(join_content(&json!({"content": []})).is_err());
        assert!(join_content(&json!({"content": [{"type": "image"}]})).is_err());
    }

    // 5.16: the streamable HTTP transport — a mock server on
    // 127.0.0.1 (tiny_http, the same crate the daemon uses)
    // answers the scripted requests and records the headers it
    // saw (the test thread asserts on them: a panic on the mock
    // thread would not fail the test)
    /// per request: the method + the FULL header list the wire
    /// delivered (the assertions look them up case-insensitively,
    /// like real HTTP; a failure dumps the whole record)
    type MockSeen = Arc<Mutex<Vec<(String, Vec<(String, String)>)>>>;
    // from_string returns this concrete type (tiny_http 0.12)
    type MockResp = tiny_http::Response<std::io::Cursor<Vec<u8>>>;

    fn hdr(
        rec: &[(String, Vec<(String, String)>)],
        i: usize,
        name: &str,
    ) -> Option<String> {
        rec[i]
            .1
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    }

    /// the header of the full record (5.16l: the stateless tests)
    fn hdr_full(
        rec: &[(String, Vec<(String, String)>, J)],
        i: usize,
        name: &str,
    ) -> Option<String> {
        rec[i]
            .1
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    }

    fn start_mock(
        port: &mut u16,
        n: usize,
        seen: MockSeen,
        handler: Box<dyn Fn(&str, J) -> MockResp + Send>,
    ) {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        *port = server.server_addr().to_ip().unwrap().port();
        std::thread::spawn(move || {
            for _ in 0..n {
                let Ok(mut req) = server.recv() else {
                    break;
                };
                let mut body = String::new();
                req.as_reader().read_to_string(&mut body).unwrap();
                let msg: J = serde_json::from_str(&body).unwrap_or_else(|_| json!({}));
                let method = msg["method"].as_str().unwrap_or("").to_string();
                let id = msg.get("id").cloned().unwrap_or(J::Null);
                let headers = req
                    .headers()
                    .iter()
                    .map(|h| (h.field.as_str().to_string(), h.value.as_str().to_string()))
                    .collect();
                seen.lock().unwrap().push((method.clone(), headers));
                let resp = handler(&method, id);
                req.respond(resp).ok();
            }
        });
    }

    /// the mock's record WITH the request body (5.16l: the stateless
    /// tests need to inspect params._meta and the retry's
    /// requestState, not just the method/headers)
    type MockFull = Arc<Mutex<Vec<(String, Vec<(String, String)>, J)>>>;

    fn start_mock_full(
        port: &mut u16,
        n: usize,
        seen: MockFull,
        handler: Box<dyn Fn(&str, J, J) -> MockResp + Send>,
    ) {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        *port = server.server_addr().to_ip().unwrap().port();
        std::thread::spawn(move || {
            for _ in 0..n {
                let Ok(mut req) = server.recv() else {
                    break;
                };
                let mut body = String::new();
                req.as_reader().read_to_string(&mut body).unwrap();
                let msg: J = serde_json::from_str(&body).unwrap_or_else(|_| json!({}));
                let method = msg["method"].as_str().unwrap_or("").to_string();
                let id = msg.get("id").cloned().unwrap_or(J::Null);
                let headers = req
                    .headers()
                    .iter()
                    .map(|h| (h.field.as_str().to_string(), h.value.as_str().to_string()))
                    .collect();
                seen.lock().unwrap().push((method.clone(), headers, msg.clone()));
                let resp = handler(&method, id, msg);
                req.respond(resp).ok();
            }
        });
    }

    fn json_resp(id: &J, result: J) -> MockResp {
        tiny_http::Response::from_string(
            json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string(),
        )
    }

    fn http_cfg(name: &str, port: u16, token_file: &str) -> McpServerCfg {
        McpServerCfg {
            name: name.into(),
            command: String::new(),
            args: vec![],
            url: format!("http://127.0.0.1:{port}/mcp"),
            token_file: token_file.into(),
            env: std::collections::BTreeMap::new(),
            client_id: String::new(),
            refresh_file: String::new(),
            token_url: String::new(),
            client_secret_file: String::new(),
            headers: std::collections::BTreeMap::new(),
            aliases: Vec::new(),
            exact: false,
            protocol_version: None,
        }
    }

    /// the tests' server (no UI language: the daemon always passes
    /// one; the tests care about the wire)
    fn start_test(cfg: McpServerCfg) -> McpServer {
        McpServer::start(cfg, "", None).unwrap()
    }

    #[test]
    fn parse_sse_finds_the_matching_id() {
        let body = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{\"a\":1}}\n\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":8,\"result\":{\"b\":2}}\n";
        let v = parse_sse(body, 8).unwrap();
        assert_eq!(v["result"]["b"], 2);
        let v7 = parse_sse(body, 7).unwrap();
        assert_eq!(v7["result"]["a"], 1);
    }

    #[test]
    fn parse_sse_no_match_or_garbage_errors() {
        assert!(parse_sse("event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":7}\n", 9).is_err());
        assert!(parse_sse("", 1).is_err());
        assert!(parse_sse("data: not-json\n", 1).is_err());
    }

    #[test]
    fn http_handshake_and_call_over_json() {
        let tok_path =
            std::env::temp_dir().join(format!("nous-mcp-test-{}-tok", std::process::id()));
        // with spaces/newlines: read_token trims (a refresh script
        // may print the token with the trailing newline)
        std::fs::write(&tok_path, " tok-123 \n").unwrap();
        let seen: MockSeen = Arc::new(Mutex::new(Vec::new()));
        let mut port = 0u16;
        start_mock(&mut port, 4, seen.clone(), Box::new(|method, id| match method {
            "initialize" => json_resp(
                &id,
                json!({"protocolVersion": "2025-03-26", "capabilities": {}, "serverInfo": {"name": "mock", "version": "1"}}),
            )
            .with_header(
                tiny_http::Header::from_bytes(&b"Mcp-Session-Id"[..], &b"sess-1"[..]).unwrap(),
            ),
            "notifications/initialized" => {
                tiny_http::Response::from_string("").with_status_code(202)
            }
            "tools/list" => json_resp(
                &id,
                json!({"tools": [{"name": "get_time", "description": "the time"}]}),
            ),
            "tools/call" => json_resp(
                &id,
                json!({"content": [{"type": "text", "text": "12:00"}]}),
            ),
            _ => tiny_http::Response::from_string("").with_status_code(500),
        }));
        let s = start_test(http_cfg("mock", port, &tok_path.to_string_lossy()));
        let tools = s.handshake().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "get_time");
        match s.call("get_time", &json!({})).unwrap() {
            McpCallResult::Text(t) => assert_eq!(t, "12:00"),
            other => panic!("unexpected: {other:?}"),
        }
        let st = s.status(tools.len());
        assert_eq!(st["transporte"], "http");
        assert_eq!(st["ferramentas"], 1);
        // the headers the mock saw: the bearer (trimmed) on every
        // request; the session only AFTER initialize set it
        let rec = seen.lock().unwrap().clone();
        assert_eq!(rec.len(), 4, "requests: {rec:?}");
        assert_eq!(rec[0].0, "initialize");
        assert_eq!(
            hdr(&rec, 0, "Authorization"),
            Some("Bearer tok-123".into()),
            "headers: {rec:?}"
        );
        assert_eq!(hdr(&rec, 0, "Mcp-Session-Id"), None, "headers: {rec:?}");
        assert_eq!(rec[1].0, "notifications/initialized");
        assert_eq!(
            hdr(&rec, 1, "Authorization"),
            Some("Bearer tok-123".into()),
            "headers: {rec:?}"
        );
        assert_eq!(
            hdr(&rec, 1, "Mcp-Session-Id"),
            Some("sess-1".into()),
            "headers: {rec:?}"
        );
        assert_eq!(rec[2].0, "tools/list");
        assert_eq!(
            hdr(&rec, 2, "Mcp-Session-Id"),
            Some("sess-1".into()),
            "headers: {rec:?}"
        );
        assert_eq!(rec[3].0, "tools/call");
        assert_eq!(
            hdr(&rec, 3, "Mcp-Session-Id"),
            Some("sess-1".into()),
            "headers: {rec:?}"
        );
        let _ = std::fs::remove_file(&tok_path);
    }

    // 5.17.7: the MEASURED failure — the 5.16r(3) parallel batch
    // sends consecutive read-only calls at the SAME server (two
    // get_thread in the same round). With the old try_lock the
    // second died in 0ms with "servidor ocupado" (the daemon's log
    // and the model's own words: "o servidor Gmail recusou por
    // 'servidor ocupado'"). Now the lock blocks: both finish
    #[test]
    fn two_parallel_calls_to_the_same_server_both_succeed() {
        let tok_path = std::env::temp_dir()
            .join(format!("nous-mcp-test-{}-par-tok", std::process::id()));
        std::fs::write(&tok_path, "tok-123").unwrap();
        let seen: MockSeen = Arc::new(Mutex::new(Vec::new()));
        let mut port = 0u16;
        start_mock(&mut port, 5, seen.clone(), Box::new(|method, id| match method {
            "initialize" => json_resp(
                &id,
                json!({"protocolVersion": "2025-03-26", "capabilities": {}, "serverInfo": {"name": "mock", "version": "1"}}),
            ),
            "notifications/initialized" => {
                tiny_http::Response::from_string("").with_status_code(202)
            }
            "tools/list" => json_resp(&id, json!({"tools": []})),
            // the delay FORCES the overlap: both requests are in
            // flight at the same time (without it the race could
            // not happen and the test would pass by luck)
            "tools/call" => {
                std::thread::sleep(std::time::Duration::from_millis(200));
                json_resp(&id, json!({"content": [{"type": "text", "text": "ok"}]}))
            }
            _ => tiny_http::Response::from_string("").with_status_code(500),
        }));
        let s = start_test(http_cfg("mock", port, &tok_path.to_string_lossy()));
        s.handshake().unwrap();
        // the parallel batch's shape: two threads, the same server
        let s_arc = Arc::new(s);
        let s1 = Arc::clone(&s_arc);
        let s2 = Arc::clone(&s_arc);
        let h1 = std::thread::spawn(move || s1.call("get_a", &json!({})));
        let h2 = std::thread::spawn(move || s2.call("get_b", &json!({})));
        let r1 = h1.join().unwrap();
        let r2 = h2.join().unwrap();
        match (r1, r2) {
            (Ok(McpCallResult::Text(a)), Ok(McpCallResult::Text(b))) => {
                assert_eq!(a, "ok");
                assert_eq!(b, "ok");
            }
            other => panic!("a chamada paralela morreu: {other:?}"),
        }
        let rec = seen.lock().unwrap().clone();
        assert_eq!(rec.len(), 5, "requests: {rec:?}");
        let _ = std::fs::remove_file(&tok_path);
    }

    // 5.17.7: the server by the word the USER uses (the name or
    // an alias from the config, casefolded) — the house's own
    // tools need a server's OAuth without any word hardcoded
    #[test]
    fn find_server_by_the_word_of_the_user() {
        let mut cfg = http_cfg("gmail", 1, "");
        cfg.aliases = vec!["emails".to_string(), "correio".to_string()];
        let s = start_test(cfg);
        let reg = McpRegistry {
            servers: vec![(s, vec![])],
            failed: vec![],
            paused: Mutex::new(std::collections::HashSet::new()),
            ask_writes: false,
        };
        assert!(reg.find_server("gmail").is_some(), "the name");
        assert!(reg.find_server("GMAIL").is_some(), "casefold");
        assert!(reg.find_server("correio").is_some(), "the alias");
        assert!(reg.find_server("emails").is_some(), "the other alias");
        assert!(reg.find_server("banco").is_none(), "another word");
        // 5.19c: the pause = the server is off (the word finds
        // nothing; the state says "paused", not just "down")
        assert!(reg.set_paused("gmail", true), "the pause");
        assert!(reg.is_paused("gmail"));
        assert!(reg.find_server("gmail").is_none(), "the paused is out of the word's map");
        let st = reg.server_status();
        assert_eq!(st.len(), 1);
        assert_eq!(st[0]["ativo"], false, "the state is off");
        assert_eq!(st[0]["pausado"], true, "the pause is a state of its own");
        assert!(reg.set_paused("gmail", false), "the un-pause");
        assert!(reg.find_server("gmail").is_some(), "back");
        let st2 = reg.server_status();
        assert!(st2[0].get("pausado").is_none(), "the flag leaves with the pause");
        // unknown server (a failed one): the switch does nothing
        assert!(!reg.set_paused("nao-existe", true), "unknown = false");
        assert!(!reg.set_paused("nao-existe", false), "unknown = false (off)");
    }

    // 5.16f: the static config headers go on EVERY request (the
    // gitlab tool-name prefix: the tools never collide with
    // another provider's tools of the same name)
    #[test]
    fn http_config_headers_go_on_every_request() {
        let seen: MockSeen = Arc::new(Mutex::new(Vec::new()));
        let mut port = 0u16;
        start_mock(&mut port, 3, seen.clone(), Box::new(|method, id| match method {
            "initialize" => json_resp(
                &id,
                json!({"protocolVersion": "2025-03-26", "capabilities": {}, "serverInfo": {"name": "mock", "version": "1"}}),
            ),
            "notifications/initialized" => {
                tiny_http::Response::from_string("").with_status_code(202)
            }
            "tools/list" => json_resp(&id, json!({"tools": []})),
            _ => tiny_http::Response::from_string("").with_status_code(500),
        }));
        let mut cfg = http_cfg("mock-hdr", port, "");
        cfg.headers
            .insert("X-Gitlab-Mcp-Server-Tool-Name-Prefix".into(), "gitlab_".into());
        cfg.headers.insert("X-Another".into(), "v1".into());
        let s = start_test(cfg);
        let tools = s.handshake().unwrap();
        assert!(tools.is_empty());
        // the static headers rode on every request (initialize,
        // the notification, tools/list)
        let rec = seen.lock().unwrap().clone();
        assert_eq!(rec.len(), 3, "requests: {rec:?}");
        for i in 0..3 {
            assert_eq!(
                hdr(&rec, i, "X-Gitlab-Mcp-Server-Tool-Name-Prefix"),
                Some("gitlab_".into()),
                "request {i}: {rec:?}"
            );
            assert_eq!(hdr(&rec, i, "X-Another"), Some("v1".into()), "request {i}: {rec:?}");
        }
    }

    #[test]
    fn http_sse_response_is_parsed() {
        let seen: MockSeen = Arc::new(Mutex::new(Vec::new()));
        let mut port = 0u16;
        start_mock(&mut port, 3, seen, Box::new(|method, id| match method {
            "initialize" => json_resp(
                &id,
                json!({"protocolVersion": "2025-03-26", "capabilities": {}, "serverInfo": {"name": "mock", "version": "1"}}),
            ),
            "notifications/initialized" => {
                tiny_http::Response::from_string("").with_status_code(202)
            }
            "tools/list" => tiny_http::Response::from_string(format!(
                "event: message\r\ndata: {}\r\n\r\n",
                json!({"jsonrpc": "2.0", "id": id, "result": {"tools": [{"name": "s1", "description": "d"}]}})
            ))
            .with_header(
                tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"text/event-stream"[..])
                    .unwrap(),
            ),
            _ => tiny_http::Response::from_string("").with_status_code(500),
        }));
        let s = start_test(http_cfg("mock-sse", port, ""));
        let tools = s.handshake().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "s1");
    }

    /// the official google MCP gateway answers a 403 STATUS next to
    /// a valid json-rpc document: the handshake must go through
    #[test]
    fn http_403_with_a_valid_jsonrpc_body_is_accepted() {
        let seen: MockSeen = Arc::new(Mutex::new(Vec::new()));
        let mut port = 0u16;
        start_mock(&mut port, 3, seen, Box::new(|method, id| match method {
            "initialize" => json_resp(
                &id,
                json!({"protocolVersion": "2025-03-26", "capabilities": {}, "serverInfo": {"name": "mock", "version": "1"}}),
            )
            .with_status_code(403),
            "notifications/initialized" => {
                tiny_http::Response::from_string("").with_status_code(202)
            }
            "tools/list" => json_resp(
                &id,
                json!({"tools": [{"name": "g1", "description": "d"}]}),
            )
            .with_status_code(403),
            _ => tiny_http::Response::from_string("").with_status_code(500),
        }));
        let s = start_test(http_cfg("mock-gw403", port, ""));
        // the json-rpc layer (a matching id with a result) wins over
        // the transport status: the server comes up with its tools
        let tools = s.handshake().unwrap();
        assert_eq!(tools.len(), 1, "the 403 carried a real answer");
        assert_eq!(tools[0].name, "g1");
    }

    #[test]
    fn http_auth_failure_is_a_clean_error() {
        let seen: MockSeen = Arc::new(Mutex::new(Vec::new()));
        let mut port = 0u16;
        start_mock(&mut port, 1, seen, Box::new(|_, _| {
            tiny_http::Response::from_string("invalid or expired token")
                .with_status_code(401)
        }));
        let s = start_test(http_cfg("mock-401", port, ""));
        let e = s.handshake().unwrap_err();
        assert!(e.contains("401"), "the error keeps the status: {e}");
        assert!(e.contains("invalid or expired token"), "the body: {e}");
    }

    #[test]
    fn http_missing_token_file_is_a_clean_error() {
        let seen: MockSeen = Arc::new(Mutex::new(Vec::new()));
        let mut port = 0u16;
        // n=0: the failure is local (no request is sent)
        start_mock(&mut port, 0, seen, Box::new(|_, _| {
            tiny_http::Response::from_string("")
        }));
        let cfg = http_cfg("mock-notok", port, "C:/definitely/missing/token");
        let s = start_test(cfg);
        let e = s.handshake().unwrap_err();
        assert!(e.contains("token file"), "the error names the cause: {e}");
    }

    /// 5.16c: a config with the OAuth auto-refresh on (the token
    /// endpoint points at the local mock)
    fn oauth_cfg(
        name: &str,
        port: u16,
        token_port: u16,
        token_file: &str,
        refresh: &str,
    ) -> McpServerCfg {
        let mut c = http_cfg(name, port, token_file);
        c.client_id = "cid-1".into();
        c.refresh_file = refresh.into();
        c.token_url = format!("http://127.0.0.1:{token_port}/token");
        c
    }

    #[test]
    fn oauth_refresh_mints_caches_and_mirrors() {
        let dir = std::env::temp_dir().join(format!("nous-mcp-oauth-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tok_path = dir.join("tok.txt");
        let rtf_path = dir.join("refresh.txt");
        std::fs::write(&rtf_path, " rt-1 \n").unwrap();
        let token_seen: MockSeen = Arc::new(Mutex::new(Vec::new()));
        let mut tport = 0u16;
        {
            let tokens = Arc::new(Mutex::new(vec!["AT1".to_string()]));
            start_mock(
                &mut tport,
                3,
                token_seen.clone(),
                Box::new(move |method, _id| {
                    assert!(method.is_empty());
                    let t = tokens.lock().unwrap().first().cloned().unwrap_or_default();
                    tiny_http::Response::from_string(
                        json!({"access_token": t, "expires_in": 3600}).to_string(),
                    )
                }),
            );
        }
        let seen: MockSeen = Arc::new(Mutex::new(Vec::new()));
        let mut port = 0u16;
        start_mock(&mut port, 4, seen.clone(), Box::new(|method, id| match method {
            "initialize" => json_resp(
                &id,
                json!({"protocolVersion": "2025-03-26", "capabilities": {}, "serverInfo": {"name": "mock", "version": "1"}}),
            ),
            "notifications/initialized" => {
                tiny_http::Response::from_string("").with_status_code(202)
            }
            "tools/list" => json_resp(
                &id,
                json!({"tools": [{"name": "t1", "description": "d"}]}),
            ),
            "tools/call" => json_resp(
                &id,
                json!({"content": [{"type": "text", "text": "ok"}]}),
            ),
            _ => tiny_http::Response::from_string("").with_status_code(500),
        }));
        let s = start_test(oauth_cfg(
            "mock-oauth",
            port,
            tport,
            &tok_path.to_string_lossy(),
            &rtf_path.to_string_lossy(),
        ));
        let tools = s.handshake().unwrap();
        assert_eq!(tools.len(), 1);
        match s.call("t1", &json!({})).unwrap() {
            McpCallResult::Text(t) => assert_eq!(t, "ok"),
            other => panic!("unexpected: {other:?}"),
        }
        // the 4 mcp requests all carry the minted bearer
        let rec = seen.lock().unwrap().clone();
        assert_eq!(rec.len(), 4, "requests: {rec:?}");
        for (i, _) in rec.iter().enumerate() {
            assert_eq!(
                hdr(&rec, i, "Authorization"),
                Some("Bearer AT1".into()),
                "request {i}: {rec:?}"
            );
        }
        // the refresh happened ONCE (the cache covered the 4
        // requests) and the token_file mirrors the live token
        let tseen = token_seen.lock().unwrap().clone();
        assert_eq!(tseen.len(), 1, "token requests: {tseen:?}");
        assert_eq!(std::fs::read_to_string(&tok_path).unwrap(), "AT1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn oauth_401_forces_a_fresh_token_and_one_retry() {
        let dir = std::env::temp_dir().join(format!("nous-mcp-oauth401-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tok_path = dir.join("tok.txt");
        let rtf_path = dir.join("refresh.txt");
        std::fs::write(&rtf_path, "rt-1").unwrap();
        // the token endpoint: AT1 first, AT2 on the second grant
        let mut tport = 0u16;
        let token_calls: MockSeen = Arc::new(Mutex::new(Vec::new()));
        {
            let n = Arc::new(std::sync::atomic::AtomicU32::new(0));
            start_mock(
                &mut tport,
                2,
                token_calls.clone(),
                Box::new(move |_method, _id| {
                    let i = n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let t = if i == 0 { "AT1" } else { "AT2" }.to_string();
                    tiny_http::Response::from_string(
                        json!({"access_token": t, "expires_in": 3600}).to_string(),
                    )
                }),
            );
        }
        // the mcp server: refuses AT1 (401), accepts AT2; it
        // records the bearer of EVERY request (the handler sees
        // the current request's headers directly)
        let rec2: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = server.server_addr().to_ip().unwrap().port();
        {
            let rec2 = rec2.clone();
            std::thread::spawn(move || {
                for _ in 0..5 {
                    let Ok(mut req) = server.recv() else {
                        break;
                    };
                    let mut body = String::new();
                    req.as_reader().read_to_string(&mut body).unwrap();
                    let bearer = req
                        .headers()
                        .iter()
                        .find(|h| {
                            h.field
                                .as_str()
                                .to_string()
                                .eq_ignore_ascii_case("authorization")
                        })
                        .map(|h| h.value.as_str().to_string())
                        .unwrap_or_default();
                    rec2.lock().unwrap().push(bearer.clone());
                    let msg: J = serde_json::from_str(&body).unwrap_or_else(|_| json!({}));
                    let method = msg["method"].as_str().unwrap_or("").to_string();
                    let id = msg.get("id").cloned().unwrap_or(J::Null);
                    let resp = if bearer == "Bearer AT1" && method == "initialize" {
                        tiny_http::Response::from_string("expired")
                            .with_status_code(401)
                    } else {
                        match method.as_str() {
                            "initialize" => json_resp(
                                &id,
                                json!({"protocolVersion": "2025-03-26", "capabilities": {}, "serverInfo": {"name": "mock", "version": "1"}}),
                            ),
                            "notifications/initialized" => {
                                tiny_http::Response::from_string("").with_status_code(202)
                            }
                            "tools/list" => json_resp(
                                &id,
                                json!({"tools": [{"name": "t1", "description": "d"}]}),
                            ),
                            "tools/call" => json_resp(
                                &id,
                                json!({"content": [{"type": "text", "text": "ok"}]}),
                            ),
                            _ => tiny_http::Response::from_string("").with_status_code(500),
                        }
                    };
                    req.respond(resp).ok();
                }
            });
        }
        let s = start_test(oauth_cfg(
            "mock-oauth401",
            port,
            tport,
            &tok_path.to_string_lossy(),
            &rtf_path.to_string_lossy(),
        ));
        let tools = s.handshake().unwrap();
        assert_eq!(tools.len(), 1);
        match s.call("t1", &json!({})).unwrap() {
            McpCallResult::Text(t) => assert_eq!(t, "ok"),
            other => panic!("unexpected: {other:?}"),
        }
        // the sequence: the 1st initialize went out with AT1 and
        // got the 401; the RETRY used the fresh AT2; the rest of
        // the session rides on AT2
        let b = rec2.lock().unwrap().clone();
        let expected: Vec<String> = vec![
            "Bearer AT1".into(),
            "Bearer AT2".into(),
            "Bearer AT2".into(),
            "Bearer AT2".into(),
            "Bearer AT2".into(),
        ];
        assert_eq!(b, expected, "bearers: {b:?}");
        // the token_file mirrors the LATEST token
        assert_eq!(std::fs::read_to_string(&tok_path).unwrap(), "AT2");
        // exactly two refresh grants (the mint + the forced one)
        let tcalls = token_calls.lock().unwrap().clone();
        assert_eq!(tcalls.len(), 2, "token grants: {tcalls:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn oauth_rotation_updates_the_refresh_file() {
        let dir =
            std::env::temp_dir().join(format!("nous-mcp-oauthrot-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tok_path = dir.join("tok.txt");
        let rtf_path = dir.join("google.refresh");
        std::fs::write(&rtf_path, "RT1").unwrap();
        // the token endpoint: records the grant body and answers
        // with a ROTATED refresh token (RT2) next to the access
        // token (google's single-use RTs: the old one is dead)
        let bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let tport = server.server_addr().to_ip().unwrap().port();
        {
            let bodies = bodies.clone();
            std::thread::spawn(move || {
                for _ in 0..1 {
                    let Ok(mut req) = server.recv() else {
                        break;
                    };
                    let mut body = String::new();
                    req.as_reader().read_to_string(&mut body).unwrap();
                    bodies.lock().unwrap().push(body);
                    req.respond(tiny_http::Response::from_string(
                        json!({"access_token": "AT1", "expires_in": 3600, "refresh_token": "RT2"}).to_string(),
                    ))
                    .ok();
                }
            });
        }
        let seen: MockSeen = Arc::new(Mutex::new(Vec::new()));
        let mut port = 0u16;
        start_mock(&mut port, 3, seen, Box::new(|method, id| match method {
            "initialize" => json_resp(
                &id,
                json!({"protocolVersion": "2025-03-26", "capabilities": {}, "serverInfo": {"name": "mock", "version": "1"}}),
            ),
            "notifications/initialized" => {
                tiny_http::Response::from_string("").with_status_code(202)
            }
            "tools/list" => json_resp(&id, json!({"tools": []})),
            _ => tiny_http::Response::from_string("").with_status_code(500),
        }));
        let s = start_test(oauth_cfg(
            "mock-rot",
            port,
            tport,
            &tok_path.to_string_lossy(),
            &rtf_path.to_string_lossy(),
        ));
        s.handshake().unwrap();
        // the grant went out with RT1 (the live one at the time)...
        let b = bodies.lock().unwrap().clone();
        assert_eq!(b.len(), 1, "grants: {b:?}");
        assert!(b[0].contains("refresh_token=RT1"), "{b:?}");
        // ...and the file now holds the ROTATED RT2 (without this,
        // the next refresh — ours or a sibling server's — would
        // send a dead RT and die with invalid_grant)
        assert_eq!(std::fs::read_to_string(&rtf_path).unwrap(), "RT2");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn oauth_secret_is_sent_in_the_grant() {
        let dir =
            std::env::temp_dir().join(format!("nous-mcp-oauthsec-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let rtf_path = dir.join("google.refresh");
        let sec_path = dir.join("google.client_secret");
        std::fs::write(&rtf_path, "RT1").unwrap();
        std::fs::write(&sec_path, " SEC-1 \n").unwrap();
        // the token endpoint: records the grant body
        let bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let tport = server.server_addr().to_ip().unwrap().port();
        {
            let bodies = bodies.clone();
            std::thread::spawn(move || {
                for _ in 0..1 {
                    let Ok(mut req) = server.recv() else {
                        break;
                    };
                    let mut body = String::new();
                    req.as_reader().read_to_string(&mut body).unwrap();
                    bodies.lock().unwrap().push(body);
                    req.respond(tiny_http::Response::from_string(
                        json!({"access_token": "AT1", "expires_in": 3600}).to_string(),
                    ))
                    .ok();
                }
            });
        }
        let seen: MockSeen = Arc::new(Mutex::new(Vec::new()));
        let mut port = 0u16;
        start_mock(&mut port, 3, seen, Box::new(|method, id| match method {
            "initialize" => json_resp(
                &id,
                json!({"protocolVersion": "2025-03-26", "capabilities": {}, "serverInfo": {"name": "mock", "version": "1"}}),
            ),
            "notifications/initialized" => {
                tiny_http::Response::from_string("").with_status_code(202)
            }
            "tools/list" => json_resp(&id, json!({"tools": []})),
            _ => tiny_http::Response::from_string("").with_status_code(500),
        }));
        let mut cfg = oauth_cfg(
            "mock-sec",
            port,
            tport,
            "",
            &rtf_path.to_string_lossy(),
        );
        cfg.client_secret_file = sec_path.to_string_lossy().to_string();
        let s = start_test(cfg);
        s.handshake().unwrap();
        // the grant carried the trimmed secret (confidential
        // clients: the provider requires it in every grant)
        let b = bodies.lock().unwrap().clone();
        assert_eq!(b.len(), 1, "grants: {b:?}");
        assert!(b[0].contains("client_secret=SEC-1"), "{b:?}");
        assert!(b[0].contains("client_id=cid-1"), "{b:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn oauth_secret_file_missing_is_a_clean_error() {
        let seen: MockSeen = Arc::new(Mutex::new(Vec::new()));
        let mut port = 0u16;
        // n=0: the failure is local (no request is sent anywhere)
        start_mock(&mut port, 0, seen, Box::new(|_, _| tiny_http::Response::from_string("")));
        let mut cfg = oauth_cfg(
            "mock-sec-missing",
            port,
            port,
            "",
            "C:/definitely/missing/refresh",
        );
        cfg.client_secret_file = "C:/definitely/missing/secret".into();
        // the refresh file is present (the secret check comes
        // after it in bearer)
        let dir = std::env::temp_dir().join(format!("nous-mcp-secmiss-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let rtf = dir.join("r.txt");
        std::fs::write(&rtf, "RT1").unwrap();
        cfg.refresh_file = rtf.to_string_lossy().to_string();
        let s = start_test(cfg);
        let e = s.handshake().unwrap_err();
        assert!(
            e.contains("client secret file"),
            "the error names the cause: {e}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn oauth_refresh_file_missing_is_a_clean_error() {
        let seen: MockSeen = Arc::new(Mutex::new(Vec::new()));
        let mut port = 0u16;
        // n=0: the failure is local (no request is sent anywhere)
        start_mock(&mut port, 0, seen, Box::new(|_, _| tiny_http::Response::from_string("")));
        let cfg = oauth_cfg(
            "mock-oauth-missing",
            port,
            port,
            "",
            "C:/definitely/missing/refresh",
        );
        let s = start_test(cfg);
        let e = s.handshake().unwrap_err();
        assert!(
            e.contains("refresh token file"),
            "the error names the cause: {e}"
        );
    }

    #[test]
    fn registry_mixed_http_and_dead_stdio_is_fail_soft() {
        let seen: MockSeen = Arc::new(Mutex::new(Vec::new()));
        let mut port = 0u16;
        start_mock(&mut port, 3, seen, Box::new(|method, id| match method {
            "initialize" => json_resp(
                &id,
                json!({"protocolVersion": "2025-03-26", "capabilities": {}, "serverInfo": {"name": "mock", "version": "1"}}),
            ),
            "notifications/initialized" => {
                tiny_http::Response::from_string("").with_status_code(202)
            }
            "tools/list" => json_resp(
                &id,
                json!({"tools": [{"name": "h1", "description": "d"}]}),
            ),
            _ => tiny_http::Response::from_string("").with_status_code(500),
        }));
        let mut http = http_cfg("mock", port, "");
        // 5.16j: the user's words for the system (config data —
        // the trigger of the mandatory tool call)
        http.aliases = vec!["coisas".to_string()];
        let bad = McpServerCfg {
            name: "dead".into(),
            command: "definitely-not-a-real-command-xyz".into(),
            args: vec![],
            url: String::new(),
            token_file: String::new(),
            env: std::collections::BTreeMap::new(),
            client_id: String::new(),
            refresh_file: String::new(),
            token_url: String::new(),
            client_secret_file: String::new(),
            headers: std::collections::BTreeMap::new(),
            aliases: Vec::new(),
            exact: false,
            protocol_version: None,
        };
        let logs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let reg =
            McpRegistry::start(&[http, bad], "", None, &|m| logs.lock().unwrap().push(m.to_string()));
        // the live server kept its tools; the dead one is logged
        // and left without tools (the house never falls)
        let tools = reg.tools();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "h1");
        let st = reg.server_status();
        // the dead one is in the state too (the /mcps shows it
        // WITH the reason; before 5.16 it was only in the log)
        assert_eq!(st.len(), 2);
        assert_eq!(st[0]["transporte"], "http");
        assert_eq!(st[0]["ativo"], true);
        assert_eq!(st[1]["nome"], "dead");
        assert_eq!(st[1]["ativo"], false);
        assert!(
            !st[1]["erro"].as_str().unwrap_or("").is_empty(),
            "the reason is kept: {st:?}"
        );
        assert!(logs
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("definitely-not-a-real-command-xyz")));
        // 5.16j: the question mentions the server (the name or
        // an alias from the config) => the daemon demands the
        // tool before the answer
        let m = reg.mentioned_servers("verifica as minhas coisas por favor");
        assert_eq!(m.len(), 1, "{m:?}");
        assert_eq!(m[0].0, "mock");
        assert_eq!(m[0].1, vec!["h1".to_string()]);
        assert_eq!(
            reg.mentioned_servers("o que tem no mock?").len(),
            1
        );
        assert!(reg.mentioned_servers("pergunta normal").is_empty());
        // 5.16q: the exposed servers are the UNION over the
        // conversation (the follow-up keeps its tools), deduped
        let e = reg.exposed_servers(&[
            "verifica as minhas coisas por favor",
            "e amanha?",
            "o que tem no mock?",
        ]);
        assert_eq!(e.len(), 1, "{e:?}");
        assert_eq!(e[0].0, "mock");
        assert!(reg
            .exposed_servers(&["pergunta normal", "e amanha?"])
            .is_empty());
        // tools_for: the live tools of one server
        let mock_tools = reg.tools_for("mock");
        let tf: Vec<&str> = mock_tools
            .iter()
            .map(|t| t.name.as_str())
            .collect();
        assert_eq!(tf, vec!["h1"]);
        assert!(reg.tools_for("dead").is_empty());
    }

    // 5.16l: the input_required result -> the approval the user
    // decides (the fields are the server's own)
    #[test]
    fn parse_approval_maps_the_input_required_result() {
        let v = json!({
            "resultType": "input_required",
            "inputRequests": {
                "approval_choice": {
                    "method": "elicitation/create",
                    "params": {
                        "mode": "form",
                        "message": "**acao**\ndetalhe",
                        "requestedSchema": {
                            "type": "object",
                            "required": ["approval_choice"],
                            "properties": {
                                "approval_choice": {
                                    "type": "string",
                                    "title": "Permitir?",
                                    "enum": ["ALLOW_ONCE", "ALLOW_TOOL_ALWAYS", "DENY_ONCE"],
                                    "enumNames": ["Permitir uma vez", "Permitir sempre", "Nao permitir"]
                                }
                            }
                        }
                    }
                }
            },
            "requestState": "{\"elicitationId\":\"x\"}"
        });
        let a = parse_approval(&v).unwrap();
        assert_eq!(a.request_state, "{\"elicitationId\":\"x\"}");
        assert_eq!(a.message, "**acao**\ndetalhe");
        assert_eq!(a.title, "Permitir?");
        assert_eq!(
            a.choices,
            vec![
                ("ALLOW_ONCE".into(), "Permitir uma vez".into()),
                ("ALLOW_TOOL_ALWAYS".into(), "Permitir sempre".into()),
                ("DENY_ONCE".into(), "Nao permitir".into()),
            ]
        );
    }

    #[test]
    fn parse_approval_none_on_final_or_broken_results() {
        // a final result (complete) is not a pause
        assert!(parse_approval(&json!({"resultType": "complete", "content": []})).is_none());
        // a pause without the request shape is unusable (no choices)
        assert!(parse_approval(&json!({
            "resultType": "input_required",
            "inputRequests": {"approval_choice": {"params": {"requestedSchema": {}}}},
            "requestState": "x"
        }))
        .is_none());
        // no resultType at all (the session-mode results)
        assert!(parse_approval(&json!({"content": [{"type": "text", "text": "ok"}]})).is_none());
    }

    // 5.16l: the stateless wire end to end (the mock plays a
    // 2026-07-28 server): no initialize, the version/capabilities
    // ride per request, the input_required pause is returned to the
    // caller, the retry carries the user's decision
    #[test]
    fn stateless_handshake_and_elicitation_flow() {
        // a const (not a local &str): the mock thread's closure is
        // 'static, it cannot borrow the test's stack
        const STATE: &str = "{\"elicitationId\":\"el-1\",\"requestBinding\":\"rb-1\"}";
        let seen: MockFull = Arc::new(Mutex::new(Vec::new()));
        let mut port = 0u16;
        start_mock_full(&mut port, 3, seen.clone(), Box::new(|method, id, msg| match method {
            "tools/list" => json_resp(
                &id,
                json!({"resultType": "complete", "tools": [{"name": "le_search", "description": "busca"}]}),
            ),
            "tools/call" => {
                // the retry (the user decided) is recognized by the
                // requestState riding in params
                if msg["params"].get("requestState").is_some() {
                    json_resp(&id, json!({"resultType": "complete", "content": [{"type": "text", "text": "dados-reais"}]}))
                } else {
                    json_resp(
                        &id,
                        json!({
                            "resultType": "input_required",
                            "inputRequests": {"approval_choice": {"method": "elicitation/create", "params": {
                                "mode": "form",
                                "message": "ler **5 itens**",
                                "requestedSchema": {"properties": {"approval_choice": {
                                    "title": "Permitir?",
                                    "enum": ["ALLOW_ONCE", "DENY_ONCE"],
                                    "enumNames": ["Permitir uma vez", "Nao permitir"]
                                }}}
                            }}},
                            "requestState": STATE
                        }),
                    )
                }
            }
            _ => tiny_http::Response::from_string("").with_status_code(500),
        }));
        let mut cfg = http_cfg("mock-st", port, "");
        cfg.protocol_version = Some("2026-07-28".into());
        let s = McpServer::start(cfg, "pt-PT, pt;q=0.9", None).unwrap();
        // the handshake is ONE request (no initialize, no
        // notifications/initialized)
        let tools = s.handshake().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "le_search");
        // the call pauses for the human (the daemon asks the user)
        match s.call("le_search", &json!({"q": "x"})).unwrap() {
            McpCallResult::Approval(a) => {
                assert_eq!(a.request_state, STATE);
                assert_eq!(a.title, "Permitir?");
                assert_eq!(a.choices.len(), 2);
            }
            other => panic!("unexpected: {other:?}"),
        }
        // the user picked the 1st choice: the retry is the SAME
        // call + the decision
        match s
            .call_approved("le_search", &json!({"q": "x"}), STATE, "ALLOW_ONCE")
            .unwrap()
        {
            McpCallResult::Text(t) => assert_eq!(t, "dados-reais"),
            other => panic!("unexpected: {other:?}"),
        }
        let rec = seen.lock().unwrap().clone();
        assert_eq!(rec.len(), 3, "requests: {rec:?}");
        // 1) tools/list: no initialize anywhere; the stateless
        // headers + the _meta capabilities on the request
        assert_eq!(rec[0].0, "tools/list");
        assert_eq!(hdr_full(&rec, 0, "MCP-Protocol-Version"), Some("2026-07-28".into()));
        assert_eq!(hdr_full(&rec, 0, "Mcp-Method"), Some("tools/list".into()));
        assert_eq!(hdr_full(&rec, 0, "Mcp-Name"), None);
        assert_eq!(hdr_full(&rec, 0, "Accept-Language"), Some("pt-PT, pt;q=0.9".into()));
        let meta = &rec[0].2["params"]["_meta"];
        assert_eq!(meta["io.modelcontextprotocol/protocolVersion"], "2026-07-28");
        assert_eq!(
            meta["io.modelcontextprotocol/clientCapabilities"]["elicitation"]["form"],
            json!({})
        );
        // 2) tools/call: the tool name goes on its own header
        assert_eq!(rec[1].0, "tools/call");
        assert_eq!(hdr_full(&rec, 1, "Mcp-Name"), Some("le_search".into()));
        assert!(rec[1].2["params"].get("requestState").is_none());
        // 3) the retry: the state + the decision at the TOP of
        // params (not inside _meta), the same _meta
        assert_eq!(rec[2].0, "tools/call");
        assert_eq!(rec[2].2["params"]["requestState"], STATE);
        assert_eq!(
            rec[2].2["params"]["inputResponses"]["approval_choice"]["content"]["approval_choice"],
            "ALLOW_ONCE"
        );
        assert_eq!(
            rec[2].2["params"]["_meta"]["io.modelcontextprotocol/clientCapabilities"]["elicitation"]["form"],
            json!({})
        );
        // the arguments are identical between the call and the
        // retry (the state binds them)
        assert_eq!(rec[1].2["params"]["arguments"], rec[2].2["params"]["arguments"]);
    }

    // 5.16l: the registry hands the approval to the caller WITH the
    // server's name (the prompt shows it), and the retry reaches
    // the same server
    #[test]
    fn registry_call_returns_the_server_and_retries_the_approval() {
        // a const (not a local &str): the mock thread's closure is
        // 'static, it cannot borrow the test's stack
        const STATE: &str = "{\"elicitationId\":\"el-2\"}";
        let seen: MockFull = Arc::new(Mutex::new(Vec::new()));
        let mut port = 0u16;
        // 3 requests: the tools/list handshake + the call + the
        // retry with the decision
        start_mock_full(&mut port, 3, seen.clone(), Box::new(|method, id, msg| match method {
            "tools/list" => json_resp(&id, json!({"tools": [{"name": "t1"}]})),
            "tools/call" => {
                if msg["params"].get("requestState").is_some() {
                    json_resp(&id, json!({"resultType": "complete", "content": [{"type": "text", "text": "ok2"}]}))
                } else {
                    json_resp(
                        &id,
                        json!({
                            "resultType": "input_required",
                            "inputRequests": {"approval_choice": {"params": {
                                "requestedSchema": {"properties": {"approval_choice": {
                                    "enum": ["ALLOW_ONCE"], "enumNames": ["Permitir"]
                                }}}
                            }}},
                            "requestState": STATE
                        }),
                    )
                }
            }
            _ => tiny_http::Response::from_string("").with_status_code(500),
        }));
        let mut cfg = http_cfg("mock-reg", port, "");
        cfg.protocol_version = Some("2026-07-28".into());
        let reg = McpRegistry::start(&[cfg], "en-US", None, &|_| {});
        assert!(reg.has_elicitation(), "the stateless server counts");
        match reg.call("t1", &json!({})) {
            Some((server, Ok(McpCallResult::Approval(a)))) => {
                assert_eq!(server, "mock-reg");
                assert_eq!(a.request_state, STATE);
            }
            other => panic!("unexpected: {other:?}"),
        }
        match reg.call_approved("mock-reg", "t1", &json!({}), STATE, "ALLOW_ONCE") {
            Ok(McpCallResult::Text(t)) => assert_eq!(t, "ok2"),
            other => panic!("unexpected: {other:?}"),
        }
        // a call of a dead/absent server is a clean error
        assert!(reg.call_approved("inexistente", "t1", &json!({}), STATE, "ALLOW_ONCE").is_err());
    }

/// 5.48: the vault-backed start (the transports read the
    /// vault first)
    fn start_test_vault(cfg: McpServerCfg, vault: Arc<crate::secrets::SecretStore>) -> McpServer {
        McpServer::start(cfg, "", Some(vault)).unwrap()
    }

    // 5.48: the migration — the plaintext token files go to the
    // vault and are removed. The durable credentials (the no-refresh
    // server's token, the shared google refresh + client secret)
    // are imported; the access-token mirrors are only deleted
    // (worthless in ~1h) and only when the vault HOLDS the refresh
    #[test]
    fn the_migration_moves_the_tokens_to_the_vault() {
        let dir =
            std::env::temp_dir().join(format!("nous-mcp-vaultmig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let vault = crate::secrets::SecretStore::open(&dir).unwrap();
        // the gitlab shape: no auto-refresh, the file IS the
        // credential
        let tok = dir.join("gitlab.txt");
        std::fs::write(&tok, "GLTOK").unwrap();
        // the google shape: the SHARED refresh + client secret (two
        // servers pointing at the same files) and two worthless
        // access-token mirrors
        let rf = dir.join("google.refresh");
        let cs = dir.join("google.client_secret");
        let t1 = dir.join("gmail.txt");
        let t2 = dir.join("drive.txt");
        std::fs::write(&rf, "RT1").unwrap();
        std::fs::write(&cs, "SEC1").unwrap();
        std::fs::write(&t1, "AT-old").unwrap();
        std::fs::write(&t2, "AT-old").unwrap();
        let cfgs = vec![
            McpServerCfg {
                name: "gitlab".into(),
                token_file: tok.to_string_lossy().to_string(),
                command: String::new(),
                args: vec![],
                url: "http://127.0.0.1:1/mcp".into(),
                env: Default::default(),
                client_id: String::new(),
                refresh_file: String::new(),
                token_url: String::new(),
                client_secret_file: String::new(),
                headers: Default::default(),
                aliases: vec![],
                exact: false,
                protocol_version: None,
            },
            McpServerCfg {
                name: "gmail".into(),
                token_file: t1.to_string_lossy().to_string(),
                refresh_file: rf.to_string_lossy().to_string(),
                client_secret_file: cs.to_string_lossy().to_string(),
                ..Default::default()
            },
            McpServerCfg {
                name: "drive".into(),
                token_file: t2.to_string_lossy().to_string(),
                refresh_file: rf.to_string_lossy().to_string(),
                client_secret_file: cs.to_string_lossy().to_string(),
                ..Default::default()
            },
        ];
        let logs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        {
            let l = logs.clone();
            migrate_tokens_to_vault(&cfgs, &vault, &move |m| {
                l.lock().unwrap().push(m.to_string())
            });
        }
        // the durable values are IN the vault...
        assert_eq!(
            vault
                .retrieve(&format!("mcp:{}", tok.to_string_lossy()))
                .unwrap()
                .as_deref(),
            Some("GLTOK")
        );
        // ...the SHARED files resolve to ONE vault entry (the two
        // servers' paths are the same string: one id, one value —
        // the rotation cannot split the copies)
        assert_eq!(
            vault
                .retrieve(&format!("mcp:{}", rf.to_string_lossy()))
                .unwrap()
                .as_deref(),
            Some("RT1")
        );
        assert_eq!(
            vault
                .retrieve(&format!("mcp:{}", cs.to_string_lossy()))
                .unwrap()
                .as_deref(),
            Some("SEC1")
        );
        // ...and NO plaintext survives on disk
        assert!(!tok.exists() && !rf.exists() && !cs.exists());
        assert!(!t1.exists() && !t2.exists(), "the mirrors are gone too");
        // the mirrors' id never entered the vault (worthless)
        assert!(
            vault
                .retrieve(&format!("mcp:{}", t1.to_string_lossy()))
                .unwrap()
                .is_none()
        );
        // the migration is IDEMPOTENT: a second run finds the vault
        // holding everything and does not fail
        {
            let l = logs.clone();
            migrate_tokens_to_vault(&cfgs, &vault, &move |m| {
                l.lock().unwrap().push(m.to_string())
            });
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 5.48: the transport reads the token from the VAULT first —
    // the file can be missing (the migration removed it) and the
    // handshake still succeeds
    #[test]
    fn the_transport_reads_the_token_from_the_vault() {
        let dir =
            std::env::temp_dir().join(format!("nous-mcp-vaultread-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let vault = Arc::new(crate::secrets::SecretStore::open(&dir).unwrap());
        // the file is missing (the migration removed it): the vault
        // holds the value at the config path's id
        vault
            .store_scoped("mcp:C:/definitely/missing/token", "", "VLTOK")
            .unwrap();
        let seen: MockSeen = Arc::new(Mutex::new(Vec::new()));
        let mut port = 0u16;
        start_mock(&mut port, 3, seen, Box::new(|method, id| match method {
            "initialize" => json_resp(
                &id,
                json!({"protocolVersion": "2025-03-26", "capabilities": {}, "serverInfo": {"name": "mock", "version": "1"}}),
            ),
            "notifications/initialized" => {
                tiny_http::Response::from_string("").with_status_code(202)
            }
            "tools/list" => json_resp(&id, json!({"tools": []})),
            _ => tiny_http::Response::from_string("").with_status_code(500),
        }));
        let cfg = http_cfg("mock-vault", port, "C:/definitely/missing/token");
        let s = start_test_vault(cfg, vault);
        s.handshake().expect("the vault carried the token");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 5.48: with the vault, the rotation writes the NEW refresh
    // token to the VAULT (the id = the config's path) and NO
    // plaintext file appears
    #[test]
    fn oauth_rotation_updates_the_vault_not_the_file() {
        let dir =
            std::env::temp_dir().join(format!("nous-mcp-oauthrotv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let vault = Arc::new(crate::secrets::SecretStore::open(&dir).unwrap());
        let tok_path = dir.join("tok.txt");
        let rtf_path = dir.join("google.refresh");
        // no files: the RT lives in the vault (the migrated state)
        vault
            .store_scoped(
                &format!("mcp:{}", rtf_path.to_string_lossy()),
                "",
                "RT1",
            )
            .unwrap();
        let bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let tport = server.server_addr().to_ip().unwrap().port();
        {
            let bodies = bodies.clone();
            std::thread::spawn(move || {
                for _ in 0..1 {
                    let Ok(mut req) = server.recv() else {
                        break;
                    };
                    let mut body = String::new();
                    req.as_reader().read_to_string(&mut body).unwrap();
                    bodies.lock().unwrap().push(body);
                    req.respond(tiny_http::Response::from_string(
                        json!({"access_token": "AT1", "expires_in": 3600, "refresh_token": "RT2"}).to_string(),
                    ))
                    .ok();
                }
            });
        }
        let seen: MockSeen = Arc::new(Mutex::new(Vec::new()));
        let mut port = 0u16;
        start_mock(&mut port, 3, seen, Box::new(|method, id| match method {
            "initialize" => json_resp(
                &id,
                json!({"protocolVersion": "2025-03-26", "capabilities": {}, "serverInfo": {"name": "mock", "version": "1"}}),
            ),
            "notifications/initialized" => {
                tiny_http::Response::from_string("").with_status_code(202)
            }
            "tools/list" => json_resp(&id, json!({"tools": []})),
            _ => tiny_http::Response::from_string("").with_status_code(500),
        }));
        let s = start_test_vault(
            oauth_cfg(
                "mock-rotv",
                port,
                tport,
                &tok_path.to_string_lossy(),
                &rtf_path.to_string_lossy(),
            ),
            vault.clone(),
        );
        s.handshake().unwrap();
        // the grant went out with the vault's RT1...
        let b = bodies.lock().unwrap().clone();
        assert_eq!(b.len(), 1, "grants: {b:?}");
        assert!(b[0].contains("refresh_token=RT1"), "{b:?}");
        // ...and the vault holds the ROTATED RT2 (the next refresh
        // — ours or a sibling server's — finds it)
        assert_eq!(
            vault
                .retrieve(&format!("mcp:{}", rtf_path.to_string_lossy()))
                .unwrap()
                .as_deref(),
            Some("RT2")
        );
        // no plaintext came back (neither the token mirror nor the
        // refresh file)
        assert!(!tok_path.exists() && !rtf_path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
