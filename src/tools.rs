/// BUILD 5.7: ferramentas reais do kernel — o modelo age, nao so
/// responde.
///
/// MEDIDO (chamada direta ao Ollama, nous-qwen3-8b): o endpoint
/// nativo /api/chat devolve `tool_calls` quando o pedido tem
/// `tools` (JSON Schema). O loop da resposta (ask_once) executa as
/// chamadas e devolve o resultado ao modelo, bounded a
/// MAX_TOOL_ROUNDS.
///
/// Design (simples e robusto):
/// - as ferramentas builtin sao functions puras no possivel
///   (o fetch tem HTTP, mas o contrato e testado no smoke ao vivo;
///   as partes puras ficam no unit)
/// - o resultado e capped (TOOL_RESULT_CAP): a saida da ferramenta
///   entra no prompt da ronda seguinte e o prompt nao e um dump
/// - ferramenta desconhecida = erro em TEXTO para o modelo (o loop
///   continua; o modelo pode corrigir a chamada)
use serde_json::{json, Value as J};
use sha2::{Digest, Sha256};
use std::sync::OnceLock;
use std::time::Duration;

/// 5.7: rondas de ferramentas maximo por pergunta (o loop e
/// bounded: o modelo pode idar e voltar, mas o kernel nao e um
/// while).
pub const MAX_TOOL_ROUNDS: usize = 3;
/// 5.7: teto de chars de um resultado de ferramenta (entra no
/// prompt da ronda seguinte).
pub const TOOL_RESULT_CAP: usize = 4000;
/// 5.7: teto de chars do texto de uma pagina no web_fetch (a
/// mesma ordem do /v1/web; o resultado final e ainda capped por
/// TOOL_RESULT_CAP).
pub const WEB_FETCH_CAP: usize = 12_000;
/// 5.7: teto em bytes da pagina descarregada (igual ao /v1/web).
pub const WEB_FETCH_MAX_BYTES: usize = 5 * 1024 * 1024;

/// Uma ferramenta (nome + descricao + JSON Schema dos parametros) —
/// a forma que a API do Ollama e o prompt usam.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    /// JSON Schema dos parametros (Ollama: "parameters")
    #[serde(default)]
    pub parameters: J,
}

impl ToolDef {
    /// a forma que a API do Ollama espera ("type": "function")
    pub fn to_ollama(&self) -> J {
        json!({
            "type": "function",
            "function": {
                "name": self.name,
                "description": self.description,
                "parameters": self.parameters,
            }
        })
    }
}

/// as ferramentas builtin (sempre ativas; nao dependem do config).
/// A descricao vai para o modelo: tem de dizer QUANDO usar (a
/// memoria entra primeiro, a ferramenta e o complemento).
pub fn builtin_defs() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "web_fetch".to_string(),
            description: "Busca o conteudo de uma pagina web e devolve \
o texto extraido (sem HTML). Usa quando a memoria nao tem o \
facto pedido e ha uma URL (ou sabes qual URL pode ter o facto)."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": {
                        "type": "string",
                        "description": "a URL completa (https://...)"
                    }
                },
                "required": ["url"]
            }),
        },
        ToolDef {
            name: "memoria_procurar".to_string(),
            description: "Procura a memoria do user (o grafo) com uma \
consulta livre e devolve as memorias mais relevantes. Usa quando \
as claims do prompt nao chegam e a pergunta toca a memoria."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "consulta": {
                        "type": "string",
                        "description": "a consulta em texto livre"
                    }
                },
                "required": ["consulta"]
            }),
        },
    ]
}

/// 5.7: o fingerprint da lista de ferramentas ATIVAS (entra no
/// fingerprint da cache anscache: o conjunto de ferramentas muda
/// sem as claims mudarem — a mesma licao das pontes do prompt:
/// tudo o que e parte da geracao do prompt tem de invalidar a
/// cache).
pub fn tool_list_hash(defs: &[J]) -> String {
    let mut names: Vec<String> = defs
        .iter()
        .filter_map(|d| {
            d.get("function")
                .and_then(|f| f.get("name"))
                .and_then(|n| n.as_str())
                .map(|s| s.to_string())
        })
        .collect();
    names.sort();
    let mut h = Sha256::new();
    h.update(names.join("\n").as_bytes());
    let d = h.finalize();
    format!("{:02x}{:02x}{:02x}{:02x}", d[0], d[1], d[2], d[3])
}

/// um resultado de ferramenta capped: os primeiros N chars + um
/// marker explicito (o modelo sabe que o conteudo foi truncado e
/// pode pedir o resto com web <url> na TUI, que guarda na memoria)
pub fn truncate_result(s: &str) -> String {
    let total = s.chars().count();
    if total <= TOOL_RESULT_CAP {
        return s.to_string();
    }
    let mut out: String = s.chars().take(TOOL_RESULT_CAP).collect();
    out.push_str(" [resultado truncado]");
    out
}

/// o cliente HTTP do web_fetch (um por processo; timeout 30s; o
/// user_agent e o mesmo do /v1/web — a memoria pessoal, declarada)
fn http() -> &'static reqwest::blocking::Client {
    static CLIENT: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent("Mozilla/5.0 (compatible; nous; memoria pessoal)")
            .build()
            .expect("web_fetch: criar cliente HTTP")
    })
}

/// busca uma pagina e devolve o texto extraido (o mesmo extrator
/// do /v1/web — um so caminho para "web para memoria"). O erro e
/// um String: o loop devolve-o ao modelo em texto (o modelo pode
/// tentar outra URL).
pub fn web_fetch(url: &str) -> Result<String, String> {
    let url = url.trim();
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return Err(format!(
            "url invalida (tem de comecar por http:// ou https://): {url}"
        ));
    }
    let resp = http()
        .get(url)
        .send()
        .map_err(|e| format!("fetch: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("http: status {} no servidor", resp.status().as_u16()));
    }
    if let Some(cl) = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok())
    {
        if cl > WEB_FETCH_MAX_BYTES {
            return Err("pagina acima do teto (5 MB)".to_string());
        }
    }
    let bytes = resp.bytes().map_err(|e| format!("fetch: {e}"))?;
    if bytes.len() > WEB_FETCH_MAX_BYTES {
        return Err("pagina acima do teto (5 MB)".to_string());
    }
    let texto = crate::daemon::extrair_texto_html(&String::from_utf8_lossy(&bytes));
    let texto: String = texto.chars().take(WEB_FETCH_CAP).collect();
    if texto.trim().is_empty() {
        return Err("sem texto extraiivel na pagina (so JS?)".to_string());
    }
    Ok(texto)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_defs_tem_as_dois_e_forma_valida() {
        let defs = builtin_defs();
        assert_eq!(defs.len(), 2);
        let v = defs[0].to_ollama();
        assert_eq!(v["type"], "function");
        assert_eq!(v["function"]["name"], "web_fetch");
        assert!(v["function"]["parameters"].is_object());
    }

    #[test]
    fn tool_list_hash_estavel_e_sensivel() {
        let a = vec![json!({"function": {"name": "b"}}), json!({"function": {"name": "a"}})];
        let b = vec![json!({"function": {"name": "a"}}), json!({"function": {"name": "b"}})];
        assert_eq!(tool_list_hash(&a), tool_list_hash(&b)); // a ordem nao conta
        let c = vec![json!({"function": {"name": "a"}})];
        assert_ne!(tool_list_hash(&a), tool_list_hash(&c));
        assert_eq!(tool_list_hash(&a).len(), 8);
        assert_eq!(tool_list_hash(&[]), tool_list_hash(&[]));
    }

    #[test]
    fn truncate_result_capita_com_marker() {
        assert_eq!(truncate_result("curto"), "curto");
        let longo: String = std::iter::repeat('x').take(TOOL_RESULT_CAP + 100).collect();
        let t = truncate_result(&longo);
        assert!(t.ends_with("[resultado truncado]"));
        // cap + o marker (" [resultado truncado]" = 21 chars)
        assert_eq!(t.chars().count(), TOOL_RESULT_CAP + 21);
    }

    #[test]
    fn web_fetch_rejeita_url_invalida_sem_rede() {
        assert!(web_fetch("ftp://x").is_err());
        assert!(web_fetch("nao-uma-url").is_err());
    }
}
