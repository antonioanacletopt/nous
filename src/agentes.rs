/// 5.12 (P2.4): custom agents — the opencode agent files,
/// in the Nous home. .md files with optional frontmatter
/// (modelo, tools) + the BODY = the agent's instructions.
/// Home is %LOCALAPPDATA%\Nous\agents\*.md; the project is
/// <cwd>\.nous\agents\*.md (the project wins — the same
/// criterion as commands and AGENTS.md).
///
/// File format:
///   ---
///   modelo: gpt-4o-mini
///   tools: ficheiro_ler, ficheiro_procurar, ficheiro_glob
///   ---
///   Agent instructions (the body goes in the system in place of
///   CODING_AGENT; the rest of the system is unchanged)
///
/// No frontmatter = instructions only (the router picks the model,
/// tools are the full set). Unknown keys in the frontmatter are
/// ignored (fail-soft: a typo doesn't kill the agent)
use std::path::{Path, PathBuf};

/// an agent definition (parsed, ready to use)
pub struct AgentDef {
    pub name: String,
    /// frontmatter "modelo:" (None = the router decides, like the default)
    pub model: Option<String>,
    /// frontmatter "tools:" (empty = the full set)
    pub tools: Vec<String>,
    /// the body (the instructions that go in the system)
    pub instructions: String,
    /// where it was found: "projeto" | "casa"
    pub origin: String,
}

/// the file name is the agent name (same rules as commands:
/// 1..=32 chars of [a-z0-9_-])
pub fn valid_name(n: &str) -> bool {
    (1..=32).contains(&n.chars().count())
        && n
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// the agents' "home" directory (%LOCALAPPDATA%\Nous\agents)
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|d| PathBuf::from(d).join("Nous").join("agents"))
}

/// file parsing (pure, testable): optional frontmatter between
/// "---" lines (modelo:, tools:) + body = instructions. No
/// body = None (an agent without instructions is useless)
pub fn parse(name: &str, text: &str, origin: &str) -> Option<AgentDef> {
    let mut model: Option<String> = None;
    let mut tools: Vec<String> = Vec::new();
    let mut body = text.to_string();
    let lines: Vec<&str> = text.lines().collect();
    if lines.first().is_some_and(|l| l.trim() == "---") && lines.len() >= 3 {
        if let Some(end) = lines[1..].iter().position(|l| l.trim() == "---") {
            for l in &lines[1..=end] {
                if let Some((k, v)) = l.split_once(':') {
                    match k.trim().to_lowercase().as_str() {
                        "modelo" => {
                            let m = v.trim();
                            if !m.is_empty() {
                                model = Some(m.to_string());
                            }
                        }
                        "tools" => {
                            tools = v
                                .split(',')
                                .map(|t| t.trim().to_string())
                                .filter(|t| !t.is_empty())
                                .collect();
                        }
                        _ => {} // unknown key: ignore (fail-soft)
                    }
                }
            }
            // the closing "---" line is at original index end+1
            // (end is relative to lines[1..]): the body comes after it
            body = lines[end + 2..].join("\n");
        }
    }
    let instructions = body.trim().to_string();
    if instructions.is_empty() {
        return None;
    }
    Some(AgentDef {
        name: name.to_string(),
        model,
        tools,
        instructions,
        origin: origin.to_string(),
    })
}

/// find an agent by name (the name is the file name without the
/// .md). The project takes precedence over the home; no
/// instructions = not found. Pure (testable: home is passed in)
pub fn find_in(cwd: &Path, home: Option<&Path>, name: &str) -> Option<AgentDef> {
    if !valid_name(name) {
        return None;
    }
    let dirs = [Some(cwd.join(".nous").join("agents")), home.map(PathBuf::from)];
    let origins = ["projeto", "casa"];
    for (i, d) in dirs
        .into_iter()
        .enumerate()
        .filter_map(|(i, d)| d.map(|d| (i, d)))
    {
        let p = d.join(format!("{name}.md"));
        if let Ok(t) = std::fs::read_to_string(&p) {
            if let Some(a) = parse(name, &t, origins[i]) {
                return Some(a);
            }
        }
    }
    None
}

/// the version with the real environment home
pub fn find(cwd: &Path, name: &str) -> Option<AgentDef> {
    find_in(cwd, home_dir().as_deref(), name)
}

/// the list of available agents (for the nameless /agente):
/// project + home, no duplicates (the project wins on collision)
pub fn list(cwd: &Path) -> Vec<AgentDef> {
    let mut out: Vec<AgentDef> = Vec::new();
    for (d, origin) in [
        (Some(cwd.join(".nous").join("agents")), "projeto"),
        (home_dir(), "casa"),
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
            let name = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_lowercase();
            if !valid_name(&name) || out.iter().any(|a| a.name == name) {
                continue;
            }
            if let Ok(t) = std::fs::read_to_string(&p) {
                if let Some(a) = parse(&name, &t, origin) {
                    out.push(a);
                }
            }
        }
    }
    out
}

/// the agent's tools over the full set (pure, testable): empty
/// subset = all; names that don't exist are ignored (fail-soft: a
/// typo on a tool doesn't kill the agent, it just doesn't have it)
pub fn filter_tools(subset: &[String], defs: &Vec<serde_json::Value>) -> Vec<serde_json::Value> {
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
    fn parse_frontmatter_and_body() {
        let txt = "---\nmodelo: gpt-4o-mini\ntools: ficheiro_ler, ficheiro_glob\noutra: x\n---\nSeja um revisor: so leitura, sem mudar nada.\n";
        let a = parse("revisor", txt, "casa").unwrap();
        assert_eq!(a.model.as_deref(), Some("gpt-4o-mini"));
        assert_eq!(a.tools, vec!["ficheiro_ler", "ficheiro_glob"]);
        assert_eq!(a.instructions, "Seja um revisor: so leitura, sem mudar nada.");
        assert_eq!(a.origin, "casa");
        // unknown key ignored (fail-soft)
        assert!(a.name == "revisor");
    }

    #[test]
    fn parse_no_frontmatter_only_instructions() {
        let a = parse("x", "apenas instrucoes\nna mais nada", "projeto").unwrap();
        assert_eq!(a.model, None);
        assert!(a.tools.is_empty());
        assert_eq!(a.instructions, "apenas instrucoes\nna mais nada");
    }

    #[test]
    fn parse_no_body_is_none() {
        // frontmatter only, no body = agent without instructions
        assert!(parse("x", "---\nmodelo: m\n---\n", "casa").is_none());
        // empty file
        assert!(parse("x", "", "casa").is_none());
        // "---" on the 1st line but unclosed = body only (no
        // recognized frontmatter) and the body is what's left after
        // the trim — the whole content minus the "---" line? NO:
        // without the closing, the entire text is the body; the trim
        // doesn't cut anything relevant (the leading "---" line would
        // be part of the body)
        let a = parse("x", "---\nmodelo: m\nso texto", "casa").unwrap();
        assert!(a.model.is_none());
        assert!(a.instructions.contains("so texto"));
    }

    #[test]
    fn valid_name_like_commands() {
        assert!(valid_name("revisor"));
        assert!(valid_name("a-b_c"));
        assert!(!valid_name(""));
        assert!(!valid_name("Revisor"));
        assert!(!valid_name("com espaco"));
    }

    #[test]
    fn find_in_project_takes_precedence() {
        let proj = dir();
        let home = dir();
        let _ = std::fs::create_dir_all(proj.join(".nous").join("agents"));
        let _ = std::fs::create_dir_all(&home);
        std::fs::write(home.join("revisor.md"), "da CASA\n").unwrap();
        let a = find_in(&proj, Some(&home), "revisor").unwrap();
        assert_eq!(a.origin, "casa");
        std::fs::write(
            proj.join(".nous").join("agents").join("revisor.md"),
            "---\ntools: ficheiro_ler\n---\ndo PROJETO\n",
        )
        .unwrap();
        let a = find_in(&proj, Some(&home), "revisor").unwrap();
        assert_eq!(a.origin, "projeto");
        assert_eq!(a.tools, vec!["ficheiro_ler"]);
        assert_eq!(a.instructions, "do PROJETO");
        // nonexistent
        assert!(find_in(&proj, Some(&home), "nada").is_none());
        // invalid name
        assert!(find_in(&proj, Some(&home), "Nada").is_none());
        let _ = std::fs::remove_dir_all(&proj);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn tools_filter_by_name() {
        let defs = vec![
            json!({"function": {"name": "a"}}),
            json!({"function": {"name": "b"}}),
            json!({"function": {"name": "c"}}),
        ];
        // empty subset = all
        assert_eq!(filter_tools(&[], &defs).len(), 3);
        // subset filters
        let f = filter_tools(&["b".to_string(), "a".to_string()], &defs);
        let names: Vec<&str> = f
            .iter()
            .map(|d| d["function"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["a", "b"]);
        // typo ignored (the existing one stays)
        let f = filter_tools(&["b".to_string(), "zzz".to_string()], &defs);
        assert_eq!(f.len(), 1);
        // all typo = empty (the agent is left without tools, text only)
        assert!(filter_tools(&["zzz".to_string()], &defs).is_empty());
    }
}
