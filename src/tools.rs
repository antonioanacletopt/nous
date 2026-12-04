/// BUILD 5.7: real kernel tools — the model acts, not just
/// responds.
///
/// MEASURED (direct call to Ollama, nous-qwen3-8b): the native
/// /api/chat endpoint returns `tool_calls` when the request has
/// `tools` (JSON Schema). The response loop (ask_once) runs the
/// calls and returns the result to the model, bounded by
/// MAX_TOOL_ROUNDS.
///
/// Design (simple and robust):
/// - builtin tools are pure functions where possible
///   (the fetch has HTTP, but the contract is tested in the live smoke;
///   the pure parts stay in the unit test)
/// - the result is capped (TOOL_RESULT_CAP): the tool output
///   enters the next round's prompt and the prompt is not a dump
/// - unknown tool = error in TEXT for the model (the loop
///   continues; the model can fix the call)
use serde_json::{json, Value as J};
use sha2::{Digest, Sha256};
use std::sync::OnceLock;
use std::time::Duration;

/// 5.7: maximum tool rounds per question (the loop is
/// bounded: the model can go back and forth, but the kernel is not
/// a while).
pub const MAX_TOOL_ROUNDS: usize = 3;
/// 5.7: character cap of a tool result (enters the
/// next round's prompt).
pub const TOOL_RESULT_CAP: usize = 4000;
/// 5.7: character cap of a page's text in web_fetch (the
/// same order as /v1/web; the final result is still capped by
/// TOOL_RESULT_CAP).
pub const WEB_FETCH_CAP: usize = 12_000;
/// 5.7: byte cap of the downloaded page (same as /v1/web).
pub const WEB_FETCH_MAX_BYTES: usize = 5 * 1024 * 1024;
/// 5.9: character cap of the canvas tool's SVG (the page is light;
/// the model's output is bounded like everything else).
pub const CANVAS_SVG_MAX: usize = 20_000;

/// A tool (name + description + JSON Schema of parameters) —
/// the form the Ollama API and the prompt use.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    /// JSON Schema of parameters (Ollama: "parameters")
    #[serde(default)]
    pub parameters: J,
}

impl ToolDef {
    /// the form the Ollama API expects ("type": "function")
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

/// the builtin tools (always active; do not depend on config).
/// The description goes to the model: it must say WHEN to use (memory
/// comes first, the tool is the complement).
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
        ToolDef {
            name: "canvas_desenhar".to_string(),
            description: "Abre o canvas do Nous no browser do user com um \
desenho SVG (a superficie visual do agente). Usa quando o user \
pede para VER algo: um desenho, uma imagem, uma figura, uma flor, \
um diagrama. Escreve o elemento <svg> completo no parametro 'svg' \
(somente formas: circle, rect, line, path, polygon, polyline, \
text; sem scripts, sem fontes, sem links externos). NUNCA coloques \
HTML ou SVG na resposta em texto: o browser abre por esta \
ferramenta, e a tua resposta so e 1 frase a confirmar.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "svg": {
                        "type": "string",
                        "description": "o elemento <svg> completo com o desenho"
                    },
                    "msg": {
                        "type": "string",
                        "description": "legenda curta por baixo do desenho (opcional)"
                    }
                },
                "required": ["svg"]
            }),
        },
        // 5.10 (A2): the coding agent — the user works in code and
        // the agent must see and change their files. Relative
        // paths resolve against the user's CWD (the daemon knows it)
        ToolDef {
            name: "ficheiro_ler".to_string(),
            description: "Le um ficheiro de texto e devolve as linhas \
com numero ('N: '). Usa ANTES de editar ou quando nao sabes o conteudo \
exato. 'offset' e a linha inicial (1-based), 'limit' quantas linhas \
(0 = ate o teto). Ficheiros grandes: usa ficheiro_procurar para \
localizar o conteudo e le janelas amplas (evita fatias pequenas). O \
prefixo 'N: ' nao faz parte do conteudo: nunca o incluas em \
ficheiro_editar."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "o caminho do ficheiro (relativo ao CWD do user ou absoluto; absoluto le fora do projeto, sem autorizacao)"
                    },
                    "offset": {
                        "type": "integer",
                        "description": "a linha inicial (1-based; defeito 1)"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "quantas linhas (0 = ate o teto; defeito 0)"
                    }
                },
                "required": ["path"]
            }),
        },
        ToolDef {
            name: "ficheiro_escrever".to_string(),
            description: "Cria ou REESCREVE um ficheiro de texto por \
inteiro (cria os diretores que faltarem). So para ficheiros novos que \
o user pediu (NUNCA documentos/README por iniciativa propria) ou \
reescrever um ficheiro existente (le-o antes com ficheiro_ler). Para \
mudar um pedaco, prefere ficheiro_editar."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "o caminho do ficheiro"
                    },
                    "content": {
                        "type": "string",
                        "description": "o conteudo completo do ficheiro"
                    }
                },
                "required": ["path", "content"]
            }),
        },
        ToolDef {
            name: "ficheiro_editar".to_string(),
            description: "Troca um trecho EXATO de um ficheiro (old_string \
-> new_string). old_string tem de bater 1 vez no ficheiro (com a \
indentacao certa); se aparecer varias vezes, da mais contexto nas linhas \
de volta ou usa replace_all=true. Le o ficheiro antes (ficheiro_ler) \
para ter o texto exato. Nunca incluas o prefixo de linha 'N: ' do \
ficheiro_ler no old_string/new_string."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "o caminho do ficheiro"
                    },
                    "old_string": {
                        "type": "string",
                        "description": "o texto exato a substituir"
                    },
                    "new_string": {
                        "type": "string",
                        "description": "o texto que entra no lugar"
                    },
                    "replace_all": {
                        "type": "boolean",
                        "description": "true = trocar TODAS as ocorrencias (defeito false)"
                    }
                },
                "required": ["path", "old_string", "new_string"]
            }),
        },
        ToolDef {
            name: "ficheiro_procurar".to_string(),
            description: "Procura um texto (substring, sem distincao de \
caixa) num ficheiro ou em todos os de um diretorio e devolve \
'caminho:linha: texto'. 'path' vazio = o CWD do user. Usa para achar \
onde algo esta definido/usado."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": {
                        "type": "string",
                        "description": "o texto a procurar"
                    },
                    "path": {
                        "type": "string",
                        "description": "o ficheiro ou diretorio (vazio = CWD do user)"
                    }
                },
                "required": ["pattern"]
            }),
        },
        ToolDef {
            name: "ficheiro_glob".to_string(),
            description: "Lista os caminhos que batem com um padrao \
glob (* = qualquer sequecia, ** = qualquer diretorio, ? = um char) \
relativo ao CWD do user. Ex.: 'src/**/*.rs'. Usa para descobrir quais \
ficheiros existem antes de ler."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": {
                        "type": "string",
                        "description": "o padrao glob (ex.: 'src/**/*.rs')"
                    }
                },
                "required": ["pattern"]
            }),
        },
        // 5.10 (A3): the shell as a tool — the agent executes
        // commands (git, cargo, ...) in the user's CWD. Authorization
        // is the policy: allowlisted commands run; the rest ASKS
        // the user (yes/no/always) before running
        ToolDef {
            name: "executar".to_string(),
            description: "Executa um comando no shell do user (no CWD \
dele) e devolve a saida (head+tail). Usa para git, cargo, builds, \
testes, e qualquer comando de terminal. Comandos fora da allowlist \
pedem autorizacao ao user antes de correr; se o user recusar, adapta a \
estrategia (nao insistes no mesmo comando). Usa comandos NAO \
interactivos (flags explicitas como -m ou -y): um comando que pede \
confirmacao fica bloqueado e e cortado aos 120s. git: evita comandos \
que rebaseiam/abrem editor; o user pode ter mudancas nao commitadas \
— nunca faças git reset --hard / git checkout -- sem pedido \
explicito. background=true para comandos longos (builds, testes \
completos): o comando fica a correr em segundo plano e tu podes \
continuar; consulta com consultar_processo e para com \
matar_processo."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "cmd": {
                        "type": "string",
                        "description": "a linha de comando completa"
                    },
                    "background": {
                        "type": "boolean",
                        "description": "true = lancar em segundo plano \
(comandos longos: builds, testes) e continuar; sem id de retorno, \
consulta depois com consultar_processo (defeito false)"
                    }
                },
                "required": ["cmd"]
            }),
        },
        // 5.12 (P1.1): background processes (launched by
        // executar with background=true) — query the state/output
        // and kill
        ToolDef {
            name: "consultar_processo".to_string(),
            description: "Consulta os processos que lancastes em \
segundo plano (executar com background=true). Sem 'id' devolve a \
tabela (id, estado, pid, comando); com 'id' devolve o estado e a \
saida retida (vai chegando ao vivo: um build a meio ja mostra o que \
ja produziu). Usa para acompanhar builds/testes longos sem \
bloqueares."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "o id do processo (ex.: 'proc-1'); \
omitir = a tabela de todos"
                    }
                }
            }),
        },
        ToolDef {
            name: "matar_processo".to_string(),
            description: "Mata um processo em segundo plano pelo id \
(consultar_processo sem id para ver os ids). Usa quando o build/teste \
travou ou o user pediu para parar."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "o id do processo (ex.: 'proc-1')"
                    }
                },
                "required": ["id"]
            }),
        },
        // 5.12 (P1.2): the conversation plan (visible to the user in
        // a block on screen; the model creates/updates it)
        ToolDef {
            name: "todo".to_string(),
            description: "O plano de trabalho da conversa (o user ve \
num bloco no ecran). Tarefas com mais de 3 passos: cria o plano \
ANTES de comecar (todos 'pendente') e vais atualizando: 1 passo \
'em_curso' por vez; 'concluido' so depois de verificado com \
ferramenta (build/teste/reler). Envia sempre a lista COMPLETA (a \
chamada substitui a anterior); lista vazia = limpar o plano."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "tarefas": {
                        "type": "array",
                        "description": "a lista COMPLETA do plano (substitui a anterior); vazia = limpar",
                        "items": {
                            "type": "object",
                            "properties": {
                                "texto": {
                                    "type": "string",
                                    "description": "o passo (curto: o que fazer)"
                                },
                                "estado": {
                                    "type": "string",
                                    "enum": ["pendente", "em_curso", "concluido"],
                                    "description": "o estado do passo"
                                }
                            },
                            "required": ["texto", "estado"]
                        }
                    }
                },
                "required": ["tarefas"]
            }),
        },
        // 5.12 (P1.4): the sub-agent (opencode's task tool) —
        // the isolated work comes back as a small summary; the main
        // conversation's context stays clean
        ToolDef {
            name: "tarefa".to_string(),
            description: "Lanca um sub-agente: uma conversa FILHA, \
isolada da conversa principal, que executa o pedido e devolve \
um resumo conciso. Usa quando a tarefa gastaria muito contexto \
(explorar um repo grande, mapear/procurar em varios \
ficheiros/modulos) ou quando a sub-tarefa e isolada (testar uma \
coisa, resumir um modulo). Tipos: 'explore' (so leitura: \
ficheiro_ler, ficheiro_procurar, ficheiro_glob, web_fetch; \
rapido) e 'geral' (coding: ler, escrever, editar, executar so \
os comandos permitidos, web, memoria). Ate 2 em paralelo. O \
pedido tem de ser AUTONOMO: o sub-agente NAO ve a conversa \
principal — da-lhe tudo o que precisa (caminhos, contexto, o que \
devolver).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pedido": {
                        "type": "string",
                        "description": "o pedido completo e autonomo (o sub-agente nao ve a conversa)"
                    },
                    "tipo": {
                        "type": "string",
                        "enum": ["explore", "geral"],
                        "description": "explore = so leitura (busca/mapear); geral = coding (ler/editar/executar o permitido)"
                    }
                },
                "required": ["pedido", "tipo"]
            }),
        },
    ]
}

/// 5.9: sanitize the SVG the model sends to the canvas (pure,
/// testable). REJECTS (does not try to "repair") anything that can do
/// more than draw: scripts, event handlers (on*=), URLs
/// javascript:, and external references (http/https in a drawing
/// is not legitimate art). Rejected = error in text for the model
/// (the loop continues; the model can send a clean SVG).
pub fn sanitize_svg(svg: &str) -> Result<String, String> {
    let s = svg.trim();
    if s.is_empty() {
        return Err("svg vazio: escreve o elemento <svg> completo".to_string());
    }
    if s.chars().count() > CANVAS_SVG_MAX {
        return Err(format!(
            "svg acima do teto ({CANVAS_SVG_MAX} chars) — simplifica o desenho"
        ));
    }
    let low = s.to_lowercase();
    const BANNED: &[&str] = &[
        "<script",
        "javascript:",
        "vbscript:",
        "<iframe",
        "<object",
        "<embed",
        "<form",
        "<link",
        "<meta",
        "<import",
        "http://",
        "https://",
    ];
    for b in BANNED {
        if low.contains(b) {
            return Err(format!("conteudo nao permitido no svg: {b}"));
        }
    }
    if has_on_handler(&low) {
        return Err("event handler (on*=) nao permitido no svg".to_string());
    }
    Ok(s.to_string())
}

/// scans for event handlers (onerror=, onclick =,
/// ...): "on" preceded by a separator (space or <) and followed by
/// lowercase letters and '='. A false positive (text with "on =")
/// is rejected on the safe side: the canvas only draws
fn has_on_handler(s: &str) -> bool {
    let ch: Vec<char> = s.chars().collect();
    let n = ch.len();
    let mut i = 0;
    while i + 2 < n {
        if ch[i] == 'o'
            && ch[i + 1] == 'n'
            && (i == 0 || ch[i - 1] == ' ' || ch[i - 1] == '<')
        {
            let mut j = i + 2;
            while j < n && ch[j].is_ascii_lowercase() {
                j += 1;
            }
            if j > i + 2 {
                let mut k = j;
                while k < n && ch[k] == ' ' {
                    k += 1;
                }
                if k < n && ch[k] == '=' {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

/// 5.7: the fingerprint of the ACTIVE tools list (enters the
/// anscache fingerprint: the set of tools changes
/// without the claims changing — the same lesson as the prompt bridges:
/// everything that is part of prompt generation must invalidate the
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

/// a capped tool result. 5.10 (learning from codex):
/// truncate the MIDDLE, not the tail — the head (70%) keeps the start
/// (context: headers, the first part of the file) and the tail
/// (30%) keeps the end (the conclusion, the error, the last result).
/// The marker is explicit: the model knows there is omitted material
/// and can ask for the rest (read with offset/limit, web <url>)
pub fn truncate_result(s: &str) -> String {
    let total = s.chars().count();
    if total <= TOOL_RESULT_CAP {
        return s.to_string();
    }
    let ch: Vec<char> = s.chars().collect();
    let head = (TOOL_RESULT_CAP * 7) / 10;
    let tail = TOOL_RESULT_CAP - head;
    let omitted = total - head - tail;
    let mut out: String = ch[..head].iter().collect();
    out.push_str(&format!("\n[{} chars omitidos no meio]\n", omitted));
    out.extend(ch[total - tail..].iter());
    out
}

/// the HTTP client of web_fetch (one per process; 30s timeout; the
/// user_agent is the same as /v1/web — the personal memory, declared)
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

/// fetches a page and returns the extracted text (the same extractor
/// as /v1/web — one single path for "web to memory"). The error is
/// a String: the loop returns it to the model in text (the model can
/// try another URL).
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
    let text = crate::daemon::extract_html_text(&String::from_utf8_lossy(&bytes));
    let text: String = text.chars().take(WEB_FETCH_CAP).collect();
    if text.trim().is_empty() {
        // 5.12 (P2.6): no text = orientation (the next step, not
        // the end of the line)
        return Err(
            "sem texto extraiivel na pagina (so JS?). Tenta outra URL \
(ou a versao www) ou procura o facto na memoria (memoria_procurar)"
                .to_string(),
        );
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_defs_has_all_and_valid_shape() {
        let defs = builtin_defs();
        // web_fetch + memoria_procurar + canvas_desenhar + the 5
        // file tools (ler/escrever/editar/procurar/glob) + executar +
        // consultar_processo + matar_processo + todo + tarefa
        assert_eq!(defs.len(), 13);
        let v = defs[0].to_ollama();
        assert_eq!(v["type"], "function");
        assert_eq!(v["function"]["name"], "web_fetch");
        assert!(v["function"]["parameters"].is_object());
        let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
        for n in [
            "memoria_procurar",
            "canvas_desenhar",
            "ficheiro_ler",
            "ficheiro_escrever",
            "ficheiro_editar",
            "ficheiro_procurar",
            "ficheiro_glob",
            "executar",
            "consultar_processo",
            "matar_processo",
            "todo",
            "tarefa",
        ] {
            assert!(names.contains(&n), "falta a tool {n}");
        }
    }

    #[test]
    fn sanitize_svg_accepts_clean_drawing() {
        let svg = "<svg width=\"100\" height=\"100\"><circle cx=\"50\" \
cy=\"50\" r=\"40\" fill=\"red\"/><path d=\"M10 80 Q50 95 90 80\" \
stroke=\"blue\" fill=\"none\"/></svg>";
        assert_eq!(sanitize_svg(svg).unwrap(), svg);
        // trim applies (outer whitespace does not count)
        assert_eq!(sanitize_svg(&format!("  {svg}  ")).unwrap(), svg);
    }

    #[test]
    fn sanitize_svg_rejects_dangerous_content() {
        assert!(sanitize_svg("").is_err());
        assert!(sanitize_svg("<svg onload='x'></svg>").is_err());
        assert!(sanitize_svg("<svg><script>x</script></svg>").is_err());
        assert!(sanitize_svg("<svg><a href=\"javascript:alert(1)\">a</a></svg>").is_err());
        assert!(sanitize_svg("<svg><image href=\"http://x/y.png\"/></svg>").is_err());
        assert!(sanitize_svg("<svg><iframe src=\"z\"></iframe></svg>").is_err());
        // the handler only counts with the separator (font-family passes)
        let ok = "<svg font-family=\"sans\"><text>on de verde</text></svg>";
        assert!(sanitize_svg(ok).is_ok());
    }

    #[test]
    fn sanitize_svg_caps_the_size() {
        let long = format!("<svg><circle r=\"1\"/>{}</svg>", "x".repeat(CANVAS_SVG_MAX));
        assert!(sanitize_svg(&long).is_err());
    }

    #[test]
    fn tool_list_hash_stable_and_sensitive() {
        let a = vec![json!({"function": {"name": "b"}}), json!({"function": {"name": "a"}})];
        let b = vec![json!({"function": {"name": "a"}}), json!({"function": {"name": "b"}})];
        assert_eq!(tool_list_hash(&a), tool_list_hash(&b)); // order does not matter
        let c = vec![json!({"function": {"name": "a"}})];
        assert_ne!(tool_list_hash(&a), tool_list_hash(&c));
        assert_eq!(tool_list_hash(&a).len(), 8);
        assert_eq!(tool_list_hash(&[]), tool_list_hash(&[]));
    }

    #[test]
    fn truncate_result_cuts_the_middle_with_head_and_tail() {
        assert_eq!(truncate_result("curto"), "curto");
        // distinct lines: the head has the first, the tail the
        // last, the middle stays in the marker
        let mut s = String::new();
        let n = TOOL_RESULT_CAP / 3 + 50;
        for i in 0..n {
            s.push_str(&format!("linha{:04}\n", i));
        }
        let t = truncate_result(&s);
        assert!(t.starts_with("linha0000"));
        assert!(t.contains("chars omitidos no meio"));
        assert!(t.ends_with(&format!("linha{:04}\n", n - 1)));
        assert!(t.chars().count() < s.chars().count());
        // the cap covers head+tail (the marker is the remainder)
        let marker = t.chars().count() - TOOL_RESULT_CAP;
        assert!(marker < 60);
    }

    #[test]
    fn web_fetch_rejects_invalid_url_without_network() {
        assert!(web_fetch("ftp://x").is_err());
        assert!(web_fetch("nao-uma-url").is_err());
    }
}
