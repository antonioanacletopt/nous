//! The router's CANARIES: cases with a known right answer, run once a
//! day on the free models a task may use. The everyday quality signals
//! (errors, empty answers, the contract's format, the guards) cannot
//! see an answer that is well formed but wrong - MEASURED 2026-12-13:
//! two free reviewers answered SEM_DUVIDAS to a transcript whose
//! answer claims edits no step shows. A canary catches exactly that:
//! a failed case counts against the model on the task, so the router
//! moves to the next one.
//!
//! The cases are a file (data/router/canaries.toml, seeded from the
//! repository's templates/router/canaries.toml when missing; the user
//! edits it freely). Only free models are tested: a canary never
//! spends a paid allowance.
use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::{Path, PathBuf};

const DEFAULT: &str = include_str!("../templates/router/canaries.toml");

/// how often the canaries run (seconds)
pub const EVERY_SECS: i64 = 24 * 3600;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CanaryFile {
    #[serde(default, rename = "case")]
    pub cases: Vec<Case>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub name: String,
    /// the router's task (only "review" is run today)
    pub task: String,
    /// the user message, exactly as the task sends it
    pub input: String,
    /// the answer must start with this (case and '_' / ' ' ignored)
    pub expect_prefix: String,
}

pub fn path(data_dir: &Path) -> PathBuf {
    data_dir.join("router").join("canaries.toml")
}

/// write the shipped cases when the file is missing (never overwrite)
pub fn seed(data_dir: &Path) -> Result<bool> {
    let p = path(data_dir);
    if p.exists() {
        return Ok(false);
    }
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&p, DEFAULT)?;
    Ok(true)
}

pub fn load(data_dir: &Path) -> Result<Vec<Case>> {
    let p = path(data_dir);
    let text = std::fs::read_to_string(&p).with_context(|| p.display().to_string())?;
    let f: CanaryFile = toml::from_str(&text).with_context(|| p.display().to_string())?;
    Ok(f.cases)
}

fn norm(s: &str) -> String {
    s.trim().to_lowercase().replace('_', " ")
}

/// did the model answer as expected?
pub fn passes(case: &Case, reply: &str) -> bool {
    norm(reply).starts_with(&norm(&case.expect_prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_cases_parse_and_cover_both_answers() {
        let f: CanaryFile = toml::from_str(DEFAULT).unwrap();
        assert!(f.cases.len() >= 3);
        assert!(f.cases.iter().all(|c| c.task == "review" && !c.input.trim().is_empty()));
        assert!(f.cases.iter().any(|c| norm(&c.expect_prefix) == "sem duvidas"));
        assert!(f.cases.iter().any(|c| norm(&c.expect_prefix) == "duvida"));
    }

    #[test]
    fn the_expected_prefix_ignores_case_and_underscores() {
        let c = Case { name: "x".into(), task: "review".into(), input: "i".into(), expect_prefix: "SEM_DUVIDAS".into() };
        assert!(passes(&c, "  sem duvidas"));
        assert!(passes(&c, "SEM_DUVIDAS"));
        assert!(!passes(&c, "DUVIDA: x"));
        let d = Case { expect_prefix: "DUVIDA".into(), ..c };
        assert!(passes(&d, "DUVIDA: o passo 2 falhou"));
        assert!(!passes(&d, "SEM_DUVIDAS"));
    }

    #[test]
    fn seeding_never_overwrites() {
        let d = std::env::temp_dir().join(format!("nous-canary-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        assert!(seed(&d).unwrap());
        std::fs::write(path(&d), "[[case]]\nname = \"mine\"\ntask = \"review\"\ninput = \"i\"\nexpect_prefix = \"DUVIDA\"\n").unwrap();
        assert!(!seed(&d).unwrap());
        assert_eq!(load(&d).unwrap()[0].name, "mine");
    }
}
