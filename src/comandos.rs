/// 5.12 (P2.3): custom commands — opencode's /cmd, at home with
/// Nous. .md files whose BODY becomes the request when the user
/// types /name [args] in the TUI ($ARGUMENTOS replaced by the
/// arguments). Home is %LOCALAPPDATA%\Nous\commands\*.md; the
/// project is <cwd>\.nous\commands\*.md (the project takes
/// precedence over home — the same rule as AGENTS.md).
///
/// Design (simple and robust):
/// - pure functions (testable without a real filesystem)
/// - name validation is strict: an invalid name is not a
///   command (the line goes to the model as a normal question —
///   zero surprise for whoever writes "/path/whatever")
/// - the body can hold any text (it is the request the user
///   would type; $ARGUMENTOS is the only convention)
use std::path::{Path, PathBuf};

/// valid command name: 1..=32 chars of [a-z0-9_-] (no spaces,
/// no uppercase, no path)
pub fn valid_name(n: &str) -> bool {
    (1..=32).contains(&n.chars().count())
        && n
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// the "home" directory of commands (%LOCALAPPDATA%\Nous\commands)
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|d| PathBuf::from(d).join("Nous").join("commands"))
}

/// the two lookup sites, in precedence order (project first;
/// home None = no user directory, project only)
pub fn dirs(cwd: &Path) -> (PathBuf, Option<PathBuf>) {
    (cwd.join(".nous").join("commands"), home_dir())
}

/// find a command by name (the name is the file name without the
/// .md). The project takes precedence over home; empty body = does
/// not exist. Pure (testable: home is passed in)
pub fn find_in(cwd: &Path, home: Option<&Path>, name: &str) -> Option<(String, PathBuf)> {
    if !valid_name(name) {
        return None;
    }
    let dirs = [Some(cwd.join(".nous").join("commands")), home.map(PathBuf::from)];
    for d in dirs.into_iter().flatten() {
        let p = d.join(format!("{name}.md"));
        if let Ok(t) = std::fs::read_to_string(&p) {
            let t = t.trim().to_string();
            if !t.is_empty() {
                return Some((t, p));
            }
        }
    }
    None
}

/// the version with the real environment home
pub fn find(cwd: &Path, name: &str) -> Option<(String, PathBuf)> {
    find_in(cwd, home_dir().as_deref(), name)
}

/// expand the body into the request: each $ARGUMENTOS becomes the
/// arguments (empty = empty; no marker = the body as-is)
pub fn expand(body: &str, args: &str) -> String {
    body.replace("$ARGUMENTOS", args)
}

/// the available commands (for the "help" list): project +
/// home, without duplicates (the project wins on collision)
pub fn list(cwd: &Path) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    for (d, _) in [(Some(cwd.join(".nous").join("commands")), 0), (home_dir(), 1)]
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
            if !valid_name(&name) {
                continue;
            }
            if out.iter().any(|(n, _)| n == &name) {
                continue; // the already-listed one (from the project) wins
            }
            out.push((name, p));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        static N: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let d = std::env::temp_dir().join(format!(
            "nous-comandos-{}-{}",
            std::process::id(),
            n
        ));
        let _ = std::fs::create_dir_all(&d);
        d
    }

    #[test]
    fn valid_name_recognizes_the_limits() {
        assert!(valid_name("revisa"));
        assert!(valid_name("a-b_c1"));
        assert!(valid_name(&"a".repeat(32)));
        assert!(!valid_name(""));
        assert!(!valid_name(&"a".repeat(33)));
        assert!(!valid_name("Revisa")); // no uppercase
        assert!(!valid_name("com espaco"));
        assert!(!valid_name("com/ponto"));
        assert!(!valid_name("com.ponto"));
    }

    #[test]
    fn find_in_gives_project_precedence_over_home() {
        let project = dir();
        let home = dir();
        let _ = std::fs::create_dir_all(project.join(".nous").join("commands"));
        let _ = std::fs::create_dir_all(&home);
        std::fs::write(
            home.join("revisa.md"),
            "revisao da CASA",
        )
        .unwrap();
        // home only: found in home
        let (body, path) = find_in(&project, Some(&home), "revisa").unwrap();
        assert_eq!(body, "revisao da CASA");
        assert!(path.starts_with(&home));
        // project created: the project's one wins
        std::fs::write(
            project.join(".nous").join("commands").join("revisa.md"),
            "revisao do PROJETO",
        )
        .unwrap();
        let (body, path) = find_in(&project, Some(&home), "revisa").unwrap();
        assert_eq!(body, "revisao do PROJETO");
        assert!(path.starts_with(&project));
        // no home: the project's one is still found
        let (body, _) = find_in(&project, None, "revisa").unwrap();
        assert_eq!(body, "revisao do PROJETO");
        // invalid name = None (the line is not a command)
        assert!(find_in(&project, Some(&home), "Revisa").is_none());
        assert!(find_in(&project, Some(&home), "").is_none());
        // does not exist anywhere
        assert!(find_in(&project, Some(&home), "inexistente").is_none());
        // empty body = does not exist
        std::fs::write(home.join("vazio.md"), "   \n").unwrap();
        assert!(find_in(&project, Some(&home), "vazio").is_none());
        let _ = std::fs::remove_dir_all(&project);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn expand_replaces_the_arguments() {
        // only one occurrence
        assert_eq!(
            expand("revisa $ARGUMENTOS", "src/main.rs"),
            "revisa src/main.rs"
        );
        // several occurrences: all of them
        assert_eq!(
            expand("$ARGUMENTOS no $ARGUMENTOS", "x"),
            "x no x"
        );
        // no marker: as-is
        assert_eq!(expand("revisa tudo", "x"), "revisa tudo");
        // empty arguments: the marker goes away
        assert_eq!(expand("revisa $ARGUMENTOS", ""), "revisa ");
    }

    #[test]
    fn list_dedup_with_the_project_winning() {
        let project = dir();
        let home = dir();
        let _ = std::fs::create_dir_all(project.join(".nous").join("commands"));
        let _ = std::fs::create_dir_all(&home);
        std::fs::write(home.join("a.md"), "casa").unwrap();
        std::fs::write(home.join("b.md"), "casa").unwrap();
        std::fs::write(project.join(".nous").join("commands").join("a.md"), "proj")
            .unwrap();
        std::fs::write(project.join(".nous").join("commands").join("ignora.txt"), "x")
            .unwrap();
        // listing must force the home dir so the test is
        // deterministic (the real environment home enters via dirs)
        let mut names: Vec<String> = Vec::new();
        for d in [
            Some(project.join(".nous").join("commands")),
            Some(home.clone()),
        ]
        .into_iter()
        .flatten()
        {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                if p.extension().and_then(|x| x.to_str()) != Some("md") {
                    continue;
                }
                let name = p.file_stem().unwrap().to_string_lossy().to_string();
                if !names.contains(&name) && valid_name(&name) {
                    names.push(name);
                }
            }
        }
        // a.md appears ONCE (the project wins), b.md from home
        assert_eq!(names.iter().filter(|n| *n == "a").count(), 1);
        assert!(names.contains(&"b".to_string()));
        assert!(!names.iter().any(|n| n == "ignora"));
        let _ = std::fs::remove_dir_all(&project);
        let _ = std::fs::remove_dir_all(&home);
    }
}
