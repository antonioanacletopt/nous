/// 5.12 (P2.4): agentes personalizados — os agent files do
/// opencode, na casa do Nounz. Ficheiros .md com frontmatter
/// opcional (modelo, tools) + o CORPO = as instrucoes do agente.
/// A casa e %LOCALAPPDATA%\Nous\agents\*.md; o projeto e
/// <cwd>\.nous\agents\*.md (o projeto tem precedencia — o mesmo
/// criterio dos comandos e dos AGENTS.md).
///
/// Formato do ficheiro:
///   ---
///   modelo: gpt-4o-mini
///   tools: ficheiro_ler, ficheiro_procurar, ficheiro_glob
///   ---
///   Instrucoes do agente (o corpo vai no system no lugar do
///   CODING_AGENT; o resto do system nao muda)
///
/// Sem frontmatter = so instrucoes (o router escolhe o modelo, as
/// tools sao o conjunto completo). Chaves desconhecidas no
/// frontmatter sao ignoradas (fail-soft: um typo nao mata o agente)
use std::path::{Path, PathBuf};

/// a definicao de um agente (parseada, pronta a usar)
pub struct AgenteDef {
    pub nome: String,
    /// frontmatter "modelo:" (None = o router decide, como o padrao)
    pub modelo: Option<String>,
    /// frontmatter "tools:" (vazio = o conjunto completo)
    pub tools: Vec<String>,
    /// o corpo (as instrucoes que vao no system)
    pub instrucoes: String,
    /// onde foi encontrado: "projeto" | "casa"
    pub origem: String,
}

/// o nome do ficheiro e o nome do agente (mesmas regras do
/// comando: 1..=32 chars de [a-z0-9_-])
pub fn nome_valido(n: &str) -> bool {
    (1..=32).contains(&n.chars().count())
        && n
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// o diretorio "casa" dos agentes (%LOCALAPPDATA%\Nous\agents)
pub fn casa_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|d| PathBuf::from(d).join("Nous").join("agents"))
}

/// parse do ficheiro (puro, testavel): frontmatter opcional entre
/// linhas "---" (modelo:, tools:) + o corpo = instrucoes. Sem
/// corpo = None (um agente sem instrucoes nao serve)
pub fn parse(nome: &str, texto: &str, origem: &str) -> Option<AgenteDef> {
    let mut modelo: Option<String> = None;
    let mut tools: Vec<String> = Vec::new();
    let mut corpo = texto.to_string();
    let linhas: Vec<&str> = texto.lines().collect();
    if linhas.first().is_some_and(|l| l.trim() == "---") && linhas.len() >= 3 {
        if let Some(fim) = linhas[1..].iter().position(|l| l.trim() == "---") {
            for l in &linhas[1..=fim] {
                if let Some((k, v)) = l.split_once(':') {
                    match k.trim().to_lowercase().as_str() {
                        "modelo" => {
                            let m = v.trim();
                            if !m.is_empty() {
                                modelo = Some(m.to_string());
                            }
                        }
                        "tools" => {
                            tools = v
                                .split(',')
                                .map(|t| t.trim().to_string())
                                .filter(|t| !t.is_empty())
                                .collect();
                        }
                        _ => {} // chave desconhecida: ignorar (fail-soft)
                    }
                }
            }
            // a linha de fecho "---" esta no indice original fim+1
            // (fim e relativo a linhas[1..]): o corpo vem depois dela
            corpo = linhas[fim + 2..].join("\n");
        }
    }
    let instrucoes = corpo.trim().to_string();
    if instrucoes.is_empty() {
        return None;
    }
    Some(AgenteDef {
        nome: nome.to_string(),
        modelo,
        tools,
        instrucoes,
        origem: origem.to_string(),
    })
}

/// achar um agente pelo nome (o nome e o nome do ficheiro sem o
/// .md). O projeto tem precedencia sobre a casa; sem instrucoes =
/// nao existe. Puro (testavel: a casa e passada)
pub fn achar_em(cwd: &Path, casa: Option<&Path>, nome: &str) -> Option<AgenteDef> {
    if !nome_valido(nome) {
        return None;
    }
    let dirs = [Some(cwd.join(".nous").join("agents")), casa.map(PathBuf::from)];
    let origens = ["projeto", "casa"];
    for (i, d) in dirs
        .into_iter()
        .enumerate()
        .filter_map(|(i, d)| d.map(|d| (i, d)))
    {
        let p = d.join(format!("{nome}.md"));
        if let Ok(t) = std::fs::read_to_string(&p) {
            if let Some(a) = parse(nome, &t, origens[i]) {
                return Some(a);
            }
        }
    }
    None
}

/// a versao com a casa real do ambiente
pub fn achar(cwd: &Path, nome: &str) -> Option<AgenteDef> {
    achar_em(cwd, casa_dir().as_deref(), nome)
}

/// a lista de agentes disponiveis (para o /agente sem nome):
/// projeto + casa, sem duplicados (o projeto vence na colisao)
pub fn listar(cwd: &Path) -> Vec<AgenteDef> {
    let mut out: Vec<AgenteDef> = Vec::new();
    for (d, origem) in [
        (Some(cwd.join(".nous").join("agents")), "projeto"),
        (casa_dir(), "casa"),
    ]
    .into_iter()
    .filter_map(|(d, o)| d.map(|d| (d, o)))
    {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("md") {
                continue;
            }
            let nome = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_lowercase();
            if !nome_valido(&nome) || out.iter().any(|a| a.nome == nome) {
                continue;
            }
            if let Ok(t) = std::fs::read_to_string(&p) {
                if let Some(a) = parse(&nome, &t, origem) {
                    out.push(a);
                }
            }
        }
    }
    out
}

/// as tools do agente sobre o conjunto (puro, testavel): subset
/// vazio = tudo; nomes que nao existem sao ignorados (fail-soft: o
/// typo num tool nao mata o agente, so nao o tem)
pub fn tools_filtrar(subset: &[String], defs: &Vec<serde_json::Value>) -> Vec<serde_json::Value> {
    if subset.is_empty() {
        return defs.clone();
    }
    defs.iter()
        .filter(|d| {
            subset.iter().any(|n| {
                d.get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|n2| n2.as_str())
                    == Some(n.as_str())
            })
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dir() -> PathBuf {
        static N: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let d = std::env::temp_dir().join(format!(
            "nous-agentes-{}-{}",
            std::process::id(),
            n
        ));
        let _ = std::fs::create_dir_all(&d);
        d
    }

    #[test]
    fn parse_faz_o_frontmatter_e_o_corpo() {
        let txt = "---\nmodelo: gpt-4o-mini\ntools: ficheiro_ler, ficheiro_glob\noutra: x\n---\nSeja um revisor: so leitura, sem mudar nada.\n";
        let a = parse("revisor", txt, "casa").unwrap();
        assert_eq!(a.modelo.as_deref(), Some("gpt-4o-mini"));
        assert_eq!(a.tools, vec!["ficheiro_ler", "ficheiro_glob"]);
        assert_eq!(a.instrucoes, "Seja um revisor: so leitura, sem mudar nada.");
        assert_eq!(a.origem, "casa");
        // chave desconhecida ignorada (fail-soft)
        assert!(a.nome == "revisor");
    }

    #[test]
    fn parse_sem_frontmatter_e_so_instrucoes() {
        let a = parse("x", "apenas instrucoes\nna mais nada", "projeto").unwrap();
        assert_eq!(a.modelo, None);
        assert!(a.tools.is_empty());
        assert_eq!(a.instrucoes, "apenas instrucoes\nna mais nada");
    }

    #[test]
    fn parse_sem_corpo_e_nulo() {
        // so frontmatter, sem corpo = agente sem instrucoes
        assert!(parse("x", "---\nmodelo: m\n---\n", "casa").is_none());
        // ficheiro vazio
        assert!(parse("x", "", "casa").is_none());
        // "---" na 1a linha mas sem fechar = so corpo (sem
        // frontmatter reconhecido) e o corpo e o que fica depois do
        // trim — o conteudo todo menos a linha "---"? NAO: sem o
        // fecho, o texto inteiro e corpo; o trim nao corta nada de
        // relevante (a linha "---" no inicio faria parte do corpo)
        let a = parse("x", "---\nmodelo: m\nso texto", "casa").unwrap();
        assert!(a.modelo.is_none());
        assert!(a.instrucoes.contains("so texto"));
    }

    #[test]
    fn nome_valido_como_os_comandos() {
        assert!(nome_valido("revisor"));
        assert!(nome_valido("a-b_c"));
        assert!(!nome_valido(""));
        assert!(!nome_valido("Revisor"));
        assert!(!nome_valido("com espaco"));
    }

    #[test]
    fn achar_em_o_projeto_tem_precendencia() {
        let proj = dir();
        let casa = dir();
        let _ = std::fs::create_dir_all(proj.join(".nous").join("agents"));
        let _ = std::fs::create_dir_all(&casa);
        std::fs::write(casa.join("revisor.md"), "da CASA\n").unwrap();
        let a = achar_em(&proj, Some(&casa), "revisor").unwrap();
        assert_eq!(a.origem, "casa");
        std::fs::write(
            proj.join(".nous").join("agents").join("revisor.md"),
            "---\ntools: ficheiro_ler\n---\ndo PROJETO\n",
        )
        .unwrap();
        let a = achar_em(&proj, Some(&casa), "revisor").unwrap();
        assert_eq!(a.origem, "projeto");
        assert_eq!(a.tools, vec!["ficheiro_ler"]);
        assert_eq!(a.instrucoes, "do PROJETO");
        // inexistente
        assert!(achar_em(&proj, Some(&casa), "nada").is_none());
        // nome invalido
        assert!(achar_em(&proj, Some(&casa), "Nada").is_none());
        let _ = std::fs::remove_dir_all(&proj);
        let _ = std::fs::remove_dir_all(&casa);
    }

    #[test]
    fn tools_filtrar_por_nome() {
        let defs = vec![
            json!({"function": {"name": "a"}}),
            json!({"function": {"name": "b"}}),
            json!({"function": {"name": "c"}}),
        ];
        // subset vazio = tudo
        assert_eq!(tools_filtrar(&[], &defs).len(), 3);
        // subset filtra
        let f = tools_filtrar(&["b".to_string(), "a".to_string()], &defs);
        let nomes: Vec<&str> = f
            .iter()
            .map(|d| d["function"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(nomes, vec!["a", "b"]);
        // typo ignorado (o existente fica)
        let f = tools_filtrar(&["b".to_string(), "zzz".to_string()], &defs);
        assert_eq!(f.len(), 1);
        // tudo typo = vazio (o agente fica sem tools, so texto)
        assert!(tools_filtrar(&["zzz".to_string()], &defs).is_empty());
    }
}
