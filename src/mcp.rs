/// BUILD 5.7: MCP (Model Context Protocol) client — stdio
/// transport (JSON-RPC 2.0 over the process stdin/stdout, one
/// message per line).
///
/// The user connects their own MCP servers in the config
/// ([[mcp.server]]): the daemon launches them, lists the tools
/// (tools/list) and exposes them to the kernel alongside the
/// builtins (the 5.7 tool loop runs them via tools/call).
/// Inspired by the opencode client (same transport, same
/// handshake sequence).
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

/// an MCP server (stdio transport: the daemon launches the process)
#[derive(Debug, Clone, serde::Deserialize)]
pub struct McpServerCfg {
    /// short name (logs and the /v1/tools listing)
    pub name: String,
    /// the executable to launch
    pub command: String,
    /// the process arguments
    #[serde(default)]
    pub args: Vec<String>,
}

/// the protocol version we announce (the oldest stable one and
/// universal: the server responds with the version it supports)
const PROTOCOL_VERSION: &str = "2024-11-05";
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

struct McpServer {
    cfg: McpServerCfg,
    /// the process (stdout was already handed to the reading
    /// thread; the handle stays here for the kill in Drop)
    child: Mutex<Option<Child>>,
    stdin: Mutex<Option<Box<dyn Write + Send>>>,
    /// the lines the server writes (the reading thread
    /// sends them here). Mutex: the Receiver is not Sync and the
    /// registry is read from several threads (concurrent requests
    /// 5.6.2)
    rx: Mutex<mpsc::Receiver<String>>,
    dead: Arc<AtomicBool>,
    next_id: AtomicU64,
    /// one in-flight request per server
    call_lock: Mutex<()>,
}

impl McpServer {
    /// launches the process + the reading thread (the handshake
    /// is left to the registry: only there it is known if the
    /// server speaks MCP)
    fn start(cfg: McpServerCfg) -> Result<Self, String> {
        let mut child = Command::new(&cfg.command)
            .args(&cfg.args)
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
        Ok(Self {
            cfg,
            child: Mutex::new(Some(child)),
            stdin: Mutex::new(Some(Box::new(stdin))),
            rx: Mutex::new(rx),
            dead: Arc::new(AtomicBool::new(false)),
            next_id: AtomicU64::new(1),
            call_lock: Mutex::new(()),
        })
    }

    /// MCP handshake: initialize -> notifications/initialized ->
    /// tools/list. Returns the tools (may be empty: the
    /// server may serve only prompts/resources).
    fn handshake(&self) -> Result<Vec<ToolDef>, String> {
        let res = self.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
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
    fn write_line(&self, line: &str) -> Result<(), String> {
        let mut st = self
            .stdin
            .lock()
            .map_err(|_| format!("mcp {}: stdin bloqueada", self.cfg.name))?;
        let st = st
            .as_mut()
            .ok_or_else(|| format!("mcp {}: stdin fechada", self.cfg.name))?;
        st.write_all(line.as_bytes())
            .and_then(|_| st.write_all(b"\n"))
            .and_then(|_| st.flush())
            .map_err(|e| format!("mcp {}: escrever no stdin: {e}", self.cfg.name))
    }

    fn notify(&self, method: &str) -> Result<(), String> {
        let msg = json!({"jsonrpc": "2.0", "method": method});
        self.write_line(&msg.to_string())
    }

    /// a JSON-RPC request (unique id; waits for the response with
    /// the matching id, with timeout). Only one in flight per
    /// server: try_lock (busy = clean error for the model).
    fn request(&self, method: &str, params: J) -> Result<J, String> {
        if self.dead.load(Ordering::Relaxed) {
            return Err(format!("mcp {}: servidor inativo", self.cfg.name));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.write_line(&msg.to_string())?;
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
            let rx = match self.rx.lock() {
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
}

impl Drop for McpServer {
    fn drop(&mut self) {
        if let Ok(mut g) = self.child.lock() {
            if let Some(c) = g.as_mut() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }
}

/// the set of live MCP servers + the tools they exposed (the
/// daemon creates it at start; Drop kills the processes)
pub struct McpRegistry {
    servers: Vec<(McpServer, Vec<ToolDef>)>,
}

impl McpRegistry {
    /// launches the servers from the config (fail-soft: a dead
    /// server is logged and left without tools; the daemon continues)
    pub fn start(cfgs: &[McpServerCfg], log: &dyn Fn(&str)) -> Self {
        let mut servers = Vec::new();
        for c in cfgs {
            let res: Result<(McpServer, Vec<ToolDef>), String> =
                McpServer::start(c.clone()).and_then(|s| {
                    let tools = s.handshake()?;
                    Ok((s, tools))
                });
            match res {
                Ok((s, tools)) => {
                    log(&format!(
                        "mcp {}: {} ferramenta(s) pronta(s)",
                        c.name,
                        tools.len()
                    ));
                    servers.push((s, tools));
                }
                Err(e) => log(&format!("mcp: {e} (sem ferramentas deste servidor)")),
            }
        }
        Self { servers }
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

    /// the state per server (/v1/tools and the user logs)
    pub fn server_status(&self) -> Vec<J> {
        self.servers
            .iter()
            .map(|(s, ts)| {
                json!({
                    "nome": s.cfg.name,
                    "ferramentas": ts.len(),
                    "ativo": !s.dead(),
                })
            })
            .collect()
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
}
