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
/// 5.9: teto em chars do SVG da tool do canvas (a pagina e leve;
/// o output do modelo e bounded como tudo o resto).
pub const CANVAS_SVG_MAX: usize = 20_000;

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
        // 5.10 (A2): o coding agent — o user trabalha em codigo e o
        // agente tem de ver e mudar os ficheiros dele. Os caminhos
        // relativos resolvem contra o CWD do user (o daemon sabe-o)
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
        // 5.10 (A3): o shell como ferramenta — o agente executa
        // comandos (git, cargo, ...) no CWD do user. A autorizacao
        // e a politica: comandos na allowlist correm; o resto PERGUNTA
        // ao user (s/n/sempre) antes de correr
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
        // 5.12 (P1.1): os processos em segundo plano (lancados pelo
        // executar com background=true) — consultar o estado/saida
        // e matar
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
        // 5.12 (P1.2): o plano da conversa (visivel ao user num
        // bloco no ecran; o modelo cria/atualiza)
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
        // 5.12 (P1.4): o sub-agente (a task tool do opencode) — o
        // trabalho isolado volta como resumo pequeno; o contexto da
        // conversa principal fica limpo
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

/// 5.9: sanear o SVG que o modelo envia para o canvas (puro,
/// testavel). REJEITA (nao tenta "reparar") tudo o que pode fazer
/// mais do que desenhar: scripts, handlers de eventos (on*=), URLs
/// javascript:, e referencias externas (http/https num desenho
/// nao e arte legítima). Rejeitado = erro em texto para o modelo
/// (o loop continua; o modelo pode enviar um SVG limpo).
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
    const BANIDOS: &[&str] = &[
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
    for b in BANIDOS {
        if low.contains(b) {
            return Err(format!("conteudo nao permitido no svg: {b}"));
        }
    }
    if tem_handler_on(&low) {
        return Err("event handler (on*=) nao permitido no svg".to_string());
    }
    Ok(s.to_string())
}

/// varre a procura de handlers de eventos (onerror=, onclick =,
/// ...): "on" precedido de separador (espaco ou <) e seguido de
/// letras minusculas e '='. Falso positivo (texto com "on =")
/// rejeita no lado seguro: o canvas so desenha
fn tem_handler_on(s: &str) -> bool {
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

/// um resultado de ferramenta capped. 5.10 (learning do codex):
/// truncar o MEIO, nao a cauda — a cabeca (70%) guarda o comeco
/// (contexto: cabecalhos, a primeira parte do ficheiro) e a cauda
/// (30%) guarda o fim (a conclusao, o erro, o ultimo resultado).
/// O marcador e explicito: o modelo sabe que ha material omitido
/// e pode pedir o resto (read com offset/limit, web <url>)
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
    let texto = crate::daemon::extract_html_text(&String::from_utf8_lossy(&bytes));
    let texto: String = texto.chars().take(WEB_FETCH_CAP).collect();
    if texto.trim().is_empty() {
        // 5.12 (P2.6): sem texto e orientacao (o proximo passo, nao
        // o fim da linha)
        return Err(
            "sem texto extraiivel na pagina (so JS?). Tenta outra URL \
(ou a versao www) ou procura o facto na memoria (memoria_procurar)"
                .to_string(),
        );
    }
    Ok(texto)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_defs_tem_todas_e_forma_valida() {
        let defs = builtin_defs();
        // web_fetch + memoria_procurar + canvas_desenhar + as 5 de
        // ficheiro (ler/escrever/editar/procurar/glob) + executar +
        // consultar_processo + matar_processo + todo + tarefa
        assert_eq!(defs.len(), 13);
        let v = defs[0].to_ollama();
        assert_eq!(v["type"], "function");
        assert_eq!(v["function"]["name"], "web_fetch");
        assert!(v["function"]["parameters"].is_object());
        let nomes: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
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
            assert!(nomes.contains(&n), "falta a tool {n}");
        }
    }

    #[test]
    fn sanear_svg_aceita_desenho_limpo() {
        let svg = "<svg width=\"100\" height=\"100\"><circle cx=\"50\" \
cy=\"50\" r=\"40\" fill=\"red\"/><path d=\"M10 80 Q50 95 90 80\" \
stroke=\"blue\" fill=\"none\"/></svg>";
        assert_eq!(sanitize_svg(svg).unwrap(), svg);
        // o trim aplica-se (whitespace de fora nao conta)
        assert_eq!(sanitize_svg(&format!("  {svg}  ")).unwrap(), svg);
    }

    #[test]
    fn sanear_svg_rejeita_conteudo_perigoso() {
        assert!(sanitize_svg("").is_err());
        assert!(sanitize_svg("<svg onload='x'></svg>").is_err());
        assert!(sanitize_svg("<svg><script>x</script></svg>").is_err());
        assert!(sanitize_svg("<svg><a href=\"javascript:alert(1)\">a</a></svg>").is_err());
        assert!(sanitize_svg("<svg><image href=\"http://x/y.png\"/></svg>").is_err());
        assert!(sanitize_svg("<svg><iframe src=\"z\"></iframe></svg>").is_err());
        // o handler so conta com o separador (font-family passa)
        let ok = "<svg font-family=\"sans\"><text>on de verde</text></svg>";
        assert!(sanitize_svg(ok).is_ok());
    }

    #[test]
    fn sanear_svg_capita_o_tamanho() {
        let longo = format!("<svg><circle r=\"1\"/>{}</svg>", "x".repeat(CANVAS_SVG_MAX));
        assert!(sanitize_svg(&longo).is_err());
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
    fn truncate_result_corta_o_meio_com_cabeca_e_cauda() {
        assert_eq!(truncate_result("curto"), "curto");
        // linhas distintas: a cabeca tem as primeiras, a cauda as
        // ultimas, o meio fica no marcador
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
        // o teto cobre cabeca+cauda (o marcador e a sobra)
        let marker = t.chars().count() - TOOL_RESULT_CAP;
        assert!(marker < 60);
    }

    #[test]
    fn web_fetch_rejeita_url_invalida_sem_rede() {
        assert!(web_fetch("ftp://x").is_err());
        assert!(web_fetch("nao-uma-url").is_err());
    }
}
