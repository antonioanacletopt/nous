//! 5.54: the CONFIGURABLE sub-agents. The two fixed ones (explore,
//! general) live in the core (daemon.rs); these are the USER's, in
//! `data/subagents/<name>.toml` — the same spirit as the plugins: the
//! capability lives outside the core, in a file the user (or the Nous
//! itself, via the subagent_* tools) edits. A file corrupt or missing
//! is skipped (fail-soft, like the plugins — the house never falls).
//!
//! A sub-agent's definition:
//! - name: the file's name (the `type` arg the `task` tool uses)
//! - description: what it does (the model reads it to choose)
//! - model: optional, a known model id (the router picks when absent)
//! - tools: the builtin tool names it may use
//! - system: the system prompt (the fixed ones use sub_system)
//! - max_rounds: the round cap (default 8)
//!
//! The core merges the fixed + the configurable into one registry
//! (SubagentRegistry) that the dispatch, the tool, and the panel all
//! read from.

use std::path::Path;
use std::sync::{Arc, Mutex};

/// one sub-agent's definition (fixed or configurable)
#[derive(Debug, Clone)]
pub struct SubagentDef {
    /// the unique name (the `type` arg of the `task` tool)
    pub name: String,
    /// what it does (the model reads it to choose; the panel shows it)
    pub description: String,
    /// the builtin tool names it may use
    pub tools: Vec<String>,
    /// the system prompt (the fixed ones have a static one)
    pub system: String,
    /// the round cap (how many tool rounds it may run)
    pub max_rounds: usize,
    /// optional: a known model id (the router picks when empty)
    pub model: Option<String>,
    /// the router task (TASK_SUB_EXPLORE / TASK_SUB_GENERAL / a new one)
    pub task: &'static str,
    /// true when this is one of the two fixed (explore, general)
    pub fixed: bool,
}

/// the registry: the fixed + the configurable sub-agents. The daemon
/// reads it to resolve a `task` call's `type`; the panel lists it.
/// Behind a Mutex: the subagent_reload tool rebuilds it
#[derive(Default)]
pub struct SubagentRegistry {
    pub defs: Vec<SubagentDef>,
}

impl SubagentRegistry {
    /// find a sub-agent by name (the `task` tool's `type` arg). The
    /// fixed names (explore, general/geral) resolve to the fixed defs
    pub fn find(&self, name: &str) -> Option<&SubagentDef> {
        let key = name.trim().to_lowercase();
        self.defs.iter().find(|d| {
            d.name.eq_ignore_ascii_case(&key)
                || (d.fixed && d.name == "general" && key == "geral")
        })
    }

    /// all the defs (the panel + the tool's description list them)
    pub fn all(&self) -> &[SubagentDef] {
        &self.defs
    }

    /// the names (the `task` tool's enum + the panel)
    pub fn names(&self) -> Vec<String> {
        self.defs.iter().map(|d| d.name.clone()).collect()
    }

    /// replace all the defs (the reload). `fixed` are always present
    /// (the caller re-adds them)
    pub fn set_all(&mut self, defs: Vec<SubagentDef>) {
        self.defs = defs;
    }
}

/// the fixed defs (explore + general) — the same as the core's
/// sub_toolset / sub_system / the round caps
pub fn fixed_defs() -> Vec<SubagentDef> {
    vec![
        SubagentDef {
            name: "explore".into(),
            description: "read-only: search/map the repo without polluting the main conversation".into(),
            tools: vec![
                "file_read".into(),
                "file_search".into(),
                "file_glob".into(),
                "web_fetch".into(),
            ],
            system: "You ARE an exploration sub-agent: you do the requested search and return a concise summary (file paths + line numbers + the conclusion in a few sentences). You have read-only access: do NOT change anything. You do NOT see the main conversation: the request is autonomous — execute the search and answer directly, no questions.".into(),
            max_rounds: 4,
            model: None,
            task: crate::modelrouter::TASK_SUB_EXPLORE,
            fixed: true,
        },
        SubagentDef {
            name: "general".into(),
            description: "the coding tools of the chat (bounded): do a sub-task autonomously".into(),
            tools: vec![
                "file_read".into(),
                "file_search".into(),
                "file_glob".into(),
                "file_write".into(),
                "file_edit".into(),
                "run".into(),
                "web_fetch".into(),
                "memory_search".into(),
            ],
            system: "You ARE a work sub-agent: you execute the requested sub-task with the coding tools and return a concise summary: what you did (file/line), how you verified (build/test/re-read) and what is left to do. You do NOT see the main conversation: the request is autonomous. You do NOT talk to the user: the final summary is what reaches them. Shell: only the allowed programs run (the others fail — do not promise them).".into(),
            max_rounds: 8,
            model: None,
            task: crate::modelrouter::TASK_SUB_GENERAL,
            fixed: true,
        },
    ]
}

/// the <name>.toml's parsed form. A missing field = a default
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default)]
struct SubagentToml {
    name: String,
    description: String,
    model: Option<String>,
    tools: Vec<String>,
    system: String,
    max_rounds: usize,
}

/// read ONE sub-agent's toml. A corrupt file = an Err (the caller
/// records the failure); a missing `name` = the file's name wins
fn read_one(path: &Path) -> Result<SubagentDef, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("not readable: {e}"))?;
    let t: SubagentToml = toml::from_str(&text)
        .map_err(|e| format!("not valid TOML: {e}"))?;
    let name = if t.name.trim().is_empty() {
        path.file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("subagent")
            .to_string()
    } else {
        t.name.trim().to_lowercase()
    };
    if t.tools.is_empty() {
        return Err("the 'tools' list is empty (the sub-agent would have no tools)".into());
    }
    if t.system.trim().is_empty() {
        return Err("the 'system' prompt is empty".into());
    }
    Ok(SubagentDef {
        name,
        description: t.description.trim().to_string(),
        tools: t.tools,
        system: t.system.trim().to_string(),
        max_rounds: if t.max_rounds == 0 { 8 } else { t.max_rounds },
        model: t.model.filter(|m| !m.trim().is_empty()),
        task: crate::modelrouter::TASK_SUB_GENERAL,
        fixed: false,
    })
}

/// the subagents' dir (data/subagents)
pub fn subagents_dir(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join("subagents")
}

/// discover + read ALL the configurable sub-agents in the dir. The
/// fixed defs are always prepended (the two the core has). A failed
/// file is skipped (fail-soft). Returns the full registry
pub fn load_all(data_dir: &Path, log: &dyn Fn(&str)) -> SubagentRegistry {
    let mut defs = fixed_defs();
    let dir = subagents_dir(data_dir);
    if dir.exists() {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) != Some("toml") {
                    continue;
                }
                let file_name = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("subagent")
                    .to_string();
                match read_one(&p) {
                    Ok(def) => {
                        // a configurable may NOT shadow a fixed name
                        if defs.iter().any(|d| d.name == def.name && d.fixed) {
                            log(&format!(
                                "subagent: '{file_name}' is refused (the name '{}' is a fixed sub-agent)",
                                def.name
                            ));
                            continue;
                        }
                        defs.push(def);
                    }
                    Err(e) => log(&format!("subagent: '{file_name}' failed to load: {e}")),
                }
            }
        }
    }
    SubagentRegistry { defs }
}

/// the daemon's handle (the registry behind the mutex + the data dir,
/// so a reload re-reads the files)
pub struct Subagents {
    reg: Mutex<SubagentRegistry>,
    data_dir: std::path::PathBuf,
}

impl Subagents {
    pub fn new(data_dir: &Path, log: &dyn Fn(&str)) -> Arc<Self> {
        Arc::new(Self {
            reg: Mutex::new(load_all(data_dir, log)),
            data_dir: data_dir.to_path_buf(),
        })
    }

    /// the registry's guard (the dispatch + the panel take it)
    pub fn lock(&self) -> std::sync::MutexGuard<'_, SubagentRegistry> {
        self.reg.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// reload the configurable defs (the subagent_reload tool). The
    /// fixed ones are always re-added by load_all. Returns the total
    /// number of sub-agents now loaded (fixed + configurable)
    pub fn reload(&self, log: &dyn Fn(&str)) -> usize {
        let new = load_all(&self.data_dir, log);
        let total = new.defs.len();
        self.reg
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_all(new.defs);
        total
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn tmp(dir_name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("nous_sub_{dir_name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_fixed_defs_are_explore_and_general() {
        let defs = fixed_defs();
        assert_eq!(defs.len(), 2);
        assert!(defs.iter().any(|d| d.name == "explore" && d.fixed));
        assert!(defs.iter().any(|d| d.name == "general" && d.fixed));
        // the fixed ones have tools + a system
        assert!(!defs[0].tools.is_empty());
        assert!(!defs[0].system.is_empty());
    }

    #[test]
    fn the_registry_finds_fixed_by_name() {
        let reg = SubagentRegistry { defs: fixed_defs() };
        assert!(reg.find("explore").is_some());
        assert!(reg.find("general").is_some());
        // "geral" (the old name) resolves to general
        assert!(reg.find("geral").is_some());
        assert!(reg.find("nao_existe").is_none());
    }

    #[test]
    fn a_configurable_is_loaded_from_toml() {
        let d = tmp("cfg");
        let sdir = d.join("subagents");
        std::fs::create_dir_all(&sdir).unwrap();
        let mut f = std::fs::File::create(sdir.join("websearch.toml")).unwrap();
        let _ = f.write_all(
            b"name = \"websearch\"\ndescription = \"search the web\"\n\ntools = [\"web_fetch\", \"file_read\"]\nsystem = \"You search the web.\"\nmax_rounds = 6\n",
        );
        let reg = load_all(&d, &|_: &str| {});
        let names = reg.names();
        assert!(names.contains(&"explore".to_string()));
        assert!(names.contains(&"general".to_string()));
        assert!(names.contains(&"websearch".to_string()), "names: {names:?}");
        let ws = reg.find("websearch").unwrap();
        assert_eq!(ws.tools, vec!["web_fetch", "file_read"]);
        assert_eq!(ws.max_rounds, 6);
        assert!(!ws.fixed);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_configurable_cannot_shadow_a_fixed_name() {
        let d = tmp("shadow");
        let sdir = d.join("subagents");
        std::fs::create_dir_all(&sdir).unwrap();
        let mut f = std::fs::File::create(sdir.join("explore.toml")).unwrap();
        let _ = f.write_all(
            b"name = \"explore\"\ndescription = \"x\"\ntools = [\"web_fetch\"]\nsystem = \"x\"\n",
        );
        let reg = load_all(&d, &|_: &str| {});
        // the fixed explore wins; the configurable is refused
        let e = reg.find("explore").unwrap();
        assert!(e.fixed, "the fixed explore must win");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_corrupt_toml_is_skipped_fail_soft() {
        let d = tmp("corrupt");
        let sdir = d.join("subagents");
        std::fs::create_dir_all(&sdir).unwrap();
        let mut f = std::fs::File::create(sdir.join("bad.toml")).unwrap();
        let _ = f.write_all(b"this is = = not valid toml ]]");
        // + a good one (the house keeps running)
        let mut g = std::fs::File::create(sdir.join("good.toml")).unwrap();
        let _ = g.write_all(
            b"name = \"good\"\ndescription = \"ok\"\ntools = [\"web_fetch\"]\nsystem = \"ok\"\n",
        );
        let reg = load_all(&d, &|_: &str| {});
        assert!(reg.find("good").is_some(), "the good one loads");
        assert!(reg.find("bad").is_none(), "the corrupt one is skipped");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn an_empty_tools_list_is_refused() {
        let d = tmp("emptytools");
        let sdir = d.join("subagents");
        std::fs::create_dir_all(&sdir).unwrap();
        let mut f = std::fs::File::create(sdir.join("notools.toml")).unwrap();
        let _ = f.write_all(b"name = \"notools\"\ntools = []\nsystem = \"x\"\n");
        let reg = load_all(&d, &|_: &str| {});
        assert!(reg.find("notools").is_none());
        let _ = std::fs::remove_dir_all(&d);
    }
}
