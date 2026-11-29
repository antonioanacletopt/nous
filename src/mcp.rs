/// BUILD 5.7: cliente MCP (Model Context Protocol) — transporte
/// stdio (JSON-RPC 2.0 nas stdin/stdout do processo, uma
/// mensagem por linha).
///
/// O user liga os SEUS servidores MCP no config ([[mcp.server]]):
/// o daemon arranca-os, lista as ferramentas (tools/list) e expoe
/// as ao kernel junto das builtin (o loop de ferramentas do 5.7
/// executa-as via tools/call). Inspirado no cliente do opencode
/// (mesmo transporte, mesma sequencia de handshake).
///
/// Fail-soft (a casa nunca cai porque um servidor morre):
/// - um servidor que nao arranca ou falha no handshake e logado e
///   fica sem ferramentas (o daemon continua)
/// - um servidor que morre a meio fica marcado dead (a proxima
///   chamada falha limpo; a resposta volta ao modelo em texto)
/// - uma requisicao em voo por servidor (lock por tentativa):
///   simples e robusto; as threads por pedido do 5.6.2 isolam a
///   espera
use crate::tools::ToolDef;
use serde_json::{json, Value as J};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// os servidores MCP declarados no config ([[mcp.server]])
#[derive(Debug, Clone, serde::Deserialize, Default)]
pub struct McpConfig {
    #[serde(default)]
    pub servers: Vec<McpServerCfg>,
}

/// um servidor MCP (transporte stdio: o daemon arranca o processo)
#[derive(Debug, Clone, serde::Deserialize)]
pub struct McpServerCfg {
    /// nome curto (logs e a listagem do /v1/tools)
    pub name: String,
    /// o executavel a arrancar
    pub command: String,
    /// argumentos do processo
    #[serde(default)]
    pub args: Vec<String>,
}

/// a versao do protocol que anunciamos (a mais antiga estavel e
/// universal: o servidor responde com a versao que suporta)
const PROTOCOL_VERSION: &str = "2024-11-05";
/// timeout por requisicao (segundos): um servidor a pender nao
/// prende o ask para sempre
const REQUEST_TIMEOUT_SECS: u64 = 60;

/// o resultado de tools/list (funcao pura, testavel): o result
/// JSON-RPC -> a lista de ToolDef (o schema vai em "inputSchema").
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

/// o resultado de tools/call (funcao pura, testavel): as partes
/// content[] -> um texto (as partes textuais, na ordem).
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
    /// o processo (a stdout ja foi entregue a thread de leitura; a
    /// handle fica aqui para o kill no Drop)
    child: Mutex<Option<Child>>,
    stdin: Mutex<Option<Box<dyn Write + Send>>>,
    /// as linhas que o servidor escreve (a thread de leitura
    /// manda-as para aqui). Mutex: o Receiver nao e Sync e o
    /// registry e lido de varias threads (pedidos concorrentes 5.6.2)
    rx: Mutex<mpsc::Receiver<String>>,
    dead: Arc<AtomicBool>,
    next_id: AtomicU64,
    /// uma requisicao em voo por servidor
    call_lock: Mutex<()>,
}

impl McpServer {
    /// arranca o processo + a thread de leitura (o handshake fica
    /// para o registry: so ai se sabe se o servidor fala MCP)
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
                        Ok(0) => break, // EOF: o servidor terminou
                        Ok(_) => {
                            let l = line.trim().to_string();
                            if l.is_empty() {
                                continue;
                            }
                            if tx.send(l).is_err() {
                                break; // o reader ja saiu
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

    /// handshake MCP: initialize -> notifications/initialized ->
    /// tools/list. Devolve as ferramentas (pode ser vazio: o
    /// servidor serve so prompts/recursos).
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

    /// escreve uma linha no stdin (a proteccao e o mutex da stdin)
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

    /// uma requisicao JSON-RPC (id unico; espera a resposta com o
    /// id correspondente, com timeout). So uma em voo por
    /// servidor: try_lock (ocupado = erro limpo para o modelo).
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
                    // notificacao ou linha sem id: continua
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

    /// executa uma ferramenta do servidor (o resultado vai para o
    /// modelo em texto)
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

/// o conjunto de servidores MCP vivos + as ferramentas que
/// expuseram (o daemon cria no arranque; o Drop mata os processos)
pub struct McpRegistry {
    servers: Vec<(McpServer, Vec<ToolDef>)>,
}

impl McpRegistry {
    /// arranca os servidores do config (fail-soft: um servidor
    /// caido e logado e fica sem ferramentas; o daemon continua)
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

    /// as ferramentas dos servidores vivos (nomes unicos: o
    /// primeiro servidor com o nome vence)
    pub fn tools(&self) -> Vec<&ToolDef> {
        let mut seen = std::collections::HashSet::new();
        self.servers
            .iter()
            .flat_map(|(_, ts)| ts.iter())
            .filter(|t| seen.insert(t.name.clone()))
            .collect()
    }

    /// executa uma ferramenta dos servidores vivos (None = nao e
    /// ferramenta MCP — o caller devolve "ferramenta desconhecida")
    pub fn call(&self, name: &str, args: &J) -> Option<Result<String, String>> {
        for (s, ts) in &self.servers {
            if ts.iter().any(|t| t.name == name) {
                return Some(s.call(name, args));
            }
        }
        None
    }

    /// o estado por servidor (/v1/tools e os logs do user)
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
    fn parse_tool_list_mapa_o_formato_mcp() {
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
        assert_eq!(ts[1].parameters["type"], "object"); // o default
    }

    #[test]
    fn parse_tool_list_vazio_ou_lixo() {
        assert!(parse_tool_list(&json!({})).is_empty());
        assert!(parse_tool_list(&json!({"tools": null})).is_empty());
        assert!(parse_tool_list(&J::String("x".into())).is_empty());
    }

    #[test]
    fn join_content_junta_as_partes_textuais() {
        let v = json!({"content": [
            {"type": "text", "text": "a "},
            {"type": "text", "text": "b"}
        ]});
        assert_eq!(join_content(&v).unwrap(), "a b");
        // partes nao textuais ignoram-se (image, resource...)
        let v2 = json!({"content": [
            {"type": "image", "data": "xx"},
            {"type": "text", "text": "ok"}
        ]});
        assert_eq!(join_content(&v2).unwrap(), "ok");
    }

    #[test]
    fn join_content_erro_nos_vazios() {
        assert!(join_content(&json!({})).is_err());
        assert!(join_content(&json!({"content": []})).is_err());
        assert!(join_content(&json!({"content": [{"type": "image"}]})).is_err());
    }
}
