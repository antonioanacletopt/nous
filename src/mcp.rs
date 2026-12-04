/// BUILD 5.7: MCP (Model Context Protocol) client — stdio
/// transport (JSON-RPC 2.0 over the process stdin/stdout, one
/// message per line). BUILD 5.16: + streamable HTTP transport
/// (spec 2025-03-26): JSON-RPC over POST, the response is
/// application/json or text/event-stream, the bearer token
/// comes from a FILE (token_file, re-read per request — OAuth
/// tokens expire; the value never goes in the config).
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
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// the MCP servers declared in the config ([[mcp.server]])
#[derive(Debug, Clone, serde::Deserialize, Default)]
pub struct McpConfig {
    #[serde(default)]
    pub servers: Vec<McpServerCfg>,
}

/// an MCP server. Two transports, by which field is present:
/// `url` = streamable HTTP (5.16, the official hosted servers —
/// Google Workspace, GitHub, ...); `command` = stdio (the
/// daemon launches the process)
#[derive(Debug, Clone, serde::Deserialize)]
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

/// 5.16: the streamable HTTP transport (spec 2025-03-26):
/// JSON-RPC over POST; the response is application/json or
/// text/event-stream; the session id (set by the server on
/// initialize) goes back in the header of the next requests
struct HttpTransport {
    url: String,
    token_file: Option<std::path::PathBuf>,
    /// the Mcp-Session-Id (set by the server on initialize)
    session: Mutex<Option<String>>,
}

impl HttpTransport {
    /// the bearer token: re-read from the file on EVERY request
    /// (OAuth tokens expire in ~1h; a refresh script can update
    /// the file without restarting the daemon). No token_file =
    /// no auth header (some hosted servers need no token)
    fn read_token(&self, name: &str) -> Result<Option<String>, String> {
        match &self.token_file {
            None => Ok(None),
            Some(p) => {
                let t = std::fs::read_to_string(p)
                    .map_err(|_| format!("mcp {name}: token file not readable ({})", p.display()))?;
                let t = t.trim().to_string();
                if t.is_empty() {
                    return Err(format!("mcp {name}: token file is empty ({})", p.display()));
                }
                Ok(Some(t))
            }
        }
    }

    /// a JSON-RPC request over POST. id=None = notification
    /// (the server answers 202 with no body). The response is a
    /// single JSON document or an SSE stream (the data: lines
    /// carry the messages; the one with the matching id wins)
    fn request(&self, name: &str, method: &str, params: J, id: Option<u64>) -> Result<J, String> {
        let token = self.read_token(name)?;
        let mut msg = json!({"jsonrpc": "2.0", "method": method, "params": params});
        if let Some(i) = id {
            msg["id"] = json!(i);
        }
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS))
            .build()
            .map_err(|e| format!("mcp {name}: http client: {e}"))?;
        let mut req = client
            .post(&self.url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream");
        if let Some(t) = &token {
            req = req.header("Authorization", format!("Bearer {t}"));
        }
        if let Some(s) = self.session.lock().map(|g| g.clone()).unwrap_or_default() {
            req = req.header("Mcp-Session-Id", s);
        }
        let resp = req
            .body(msg.to_string())
            .send()
            .map_err(|e| format!("mcp {name}: {method}: {e}"))?;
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
            let short: String = body.chars().take(200).collect();
            return Err(format!("mcp {name}: {method}: http {status}: {short}"));
        }
        let ct = resp
            .headers()
            .get("Content-Type")
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string())
            .unwrap_or_default();
        let body = resp
            .text()
            .map_err(|e| format!("mcp {name}: {method}: body: {e}"))?;
        if ct.contains("text/event-stream") {
            let v = match id {
                Some(i) => parse_sse(&body, i),
                None => {
                    return Err(format!(
                        "mcp {name}: {method}: SSE answer to a notification"
                    ))
                }
            }?;
            // same extraction as the JSON path: the SSE frame carries
            // the full JSON-RPC message, we return only its result
            return match v.get("error") {
                Some(err) => Err(format!("mcp {name}: {method}: {err}")),
                None => Ok(v.get("result").cloned().unwrap_or(J::Null)),
            };
        }
        let v: J =
            serde_json::from_str(&body).map_err(|e| format!("mcp {name}: {method}: json: {e}"))?;
        match v.get("error") {
            Some(err) => Err(format!("mcp {name}: {method}: {err}")),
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
    Http(HttpTransport),
}

struct McpServer {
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
    fn start(cfg: McpServerCfg) -> Result<Self, String> {
        let transport = if !cfg.url.is_empty() {
            let token_file = if cfg.token_file.is_empty() {
                None
            } else {
                Some(std::path::PathBuf::from(&cfg.token_file))
            };
            Transport::Http(HttpTransport {
                url: cfg.url.clone(),
                token_file,
                session: Mutex::new(None),
            })
        } else {
            let stdio = Self::start_stdio(&cfg)?;
            stdio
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

    /// MCP handshake: initialize -> notifications/initialized ->
    /// tools/list. Returns the tools (may be empty: the
    /// server may serve only prompts/resources).
    fn handshake(&self) -> Result<Vec<ToolDef>, String> {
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
    /// server: try_lock (busy = clean error for the model).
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
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        match &self.transport {
            Transport::Http(http) => {
                let _lock = match self.call_lock.try_lock() {
                    Ok(l) => l,
                    Err(_) => return Err(format!("mcp {}: servidor ocupado", self.cfg.name)),
                };
                http.request(&self.cfg.name, method, params, Some(id))
            }
            Transport::Stdio { stdin, rx, .. } => {
                let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
                Self::write_line_std(stdin, &self.cfg.name, &msg.to_string())?;
                let _lock = match self.call_lock.try_lock() {
                    Ok(l) => l,
                    Err(_) => return Err(format!("mcp {}: servidor ocupado", self.cfg.name)),
                };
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

    /// runs a server tool (the result goes to the model as text)
    pub fn call(&self, name: &str, args: &J) -> Result<String, String> {
        let res = self.request(
            "tools/call",
            json!({"name": name, "arguments": args}),
        )?;
        let t = join_content(&res)?;
        if res.get("isError").and_then(|e| e.as_bool()) == Some(true) {
            Err(t)
        } else {
            Ok(t)
        }
    }

    pub fn dead(&self) -> bool {
        self.dead.load(Ordering::Relaxed)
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
pub struct McpRegistry {
    servers: Vec<(McpServer, Vec<ToolDef>)>,
    /// 5.16: the servers that FAILED at start (the /mcps state
    /// shows them with the reason — the user sees the missing
    /// token, the 401; the house never falls and never hides)
    failed: Vec<J>,
}

impl McpRegistry {
    /// launches the servers from the config (fail-soft: a dead
    /// server is logged and left without tools; the daemon continues)
    pub fn start(cfgs: &[McpServerCfg], log: &dyn Fn(&str)) -> Self {
        let mut servers = Vec::new();
        let mut failed = Vec::new();
        for c in cfgs {
            let res: Result<(McpServer, Vec<ToolDef>), String> =
                McpServer::start(c.clone()).and_then(|s| {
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
        Self { servers, failed }
    }

    /// the tools of the live servers (unique names: the first
    /// server with the name wins)
    pub fn tools(&self) -> Vec<&ToolDef> {
        let mut seen = std::collections::HashSet::new();
        self.servers
            .iter()
            .flat_map(|(_, ts)| ts.iter())
            .filter(|t| seen.insert(t.name.clone()))
            .collect()
    }

    /// runs a tool of the live servers (None = not an MCP tool —
    /// the caller returns "ferramenta desconhecida")
    pub fn call(&self, name: &str, args: &J) -> Option<Result<String, String>> {
        for (s, ts) in &self.servers {
            if ts.iter().any(|t| t.name == name) {
                return Some(s.call(name, args));
            }
        }
        None
    }

    /// the state per server (/v1/tools and the user logs).
    /// 5.16: the transport is part of the state (the user sees
    /// which servers are local processes and which are hosted)
    pub fn server_status(&self) -> Vec<J> {
        let mut out: Vec<J> = self
            .servers
            .iter()
            .map(|(s, ts)| s.status(ts.len()))
            .collect();
        // the failed ones come after (the user sees them WITH the
        // reason; before 5.16 they were only in the daemon log)
        out.extend(self.failed.iter().cloned());
        out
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
        }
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
        let s = McpServer::start(http_cfg("mock", port, &tok_path.to_string_lossy())).unwrap();
        let tools = s.handshake().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "get_time");
        assert_eq!(s.call("get_time", &json!({})).unwrap(), "12:00");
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
        let s = McpServer::start(http_cfg("mock-sse", port, "")).unwrap();
        let tools = s.handshake().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "s1");
    }

    #[test]
    fn http_auth_failure_is_a_clean_error() {
        let seen: MockSeen = Arc::new(Mutex::new(Vec::new()));
        let mut port = 0u16;
        start_mock(&mut port, 1, seen, Box::new(|_, _| {
            tiny_http::Response::from_string("invalid or expired token")
                .with_status_code(401)
        }));
        let s = McpServer::start(http_cfg("mock-401", port, "")).unwrap();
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
        let s = McpServer::start(cfg).unwrap();
        let e = s.handshake().unwrap_err();
        assert!(e.contains("token file"), "the error names the cause: {e}");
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
        let http = http_cfg("mock", port, "");
        let bad = McpServerCfg {
            name: "dead".into(),
            command: "definitely-not-a-real-command-xyz".into(),
            args: vec![],
            url: String::new(),
            token_file: String::new(),
            env: std::collections::BTreeMap::new(),
        };
        let logs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let reg =
            McpRegistry::start(&[http, bad], &|m| logs.lock().unwrap().push(m.to_string()));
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
    }
}
