//! The USER's verdict on the answers: the conversation itself is the
//! strongest evidence of how a model did on a task.
//!
//! Every answer is recorded as a TURN (the context, the task, the
//! models of each stage). The user's next message in the same context
//! is the REACTION to it. A reaction is judged: APPROVED (it worked,
//! thanks, moves on happily), REJECTED (wrong, failed, redo, a
//! correction) or NEUTRAL (a new request, unclear). First by the
//! lexical signals of a file (data/router/signals.toml, seeded from
//! templates/router/signals.toml; the user edits it), then, when the
//! signals do not decide, by a free model. An approved or rejected
//! verdict counts for every model that took part (the plan and the
//! answer), weighted above the automatic signals (capabilities.
//! user_weight).
//!
//! The turns live in data/router/turns.json (the last MAX_TURNS).
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const DEFAULT_SIGNALS: &str = include_str!("../templates/router/signals.toml");
const MAX_TURNS: usize = 300;
/// a message later than this is a new conversation, not a reaction
pub const REACTION_WINDOW_SECS: i64 = 2 * 3600;
const TEXT_MAX: usize = 800;

static FILE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Turn {
    pub ts: i64,
    pub rid: String,
    /// the conversation's context (the same label = the same
    /// conversation)
    pub ctx: String,
    pub question: String,
    pub answer: String,
    /// (model, task) of each stage that produced the answer
    pub models: Vec<(String, String)>,
    #[serde(default)]
    pub reaction: Option<String>,
    #[serde(default)]
    pub verdict: Option<Verdict>,
    /// who judged: "signals", the judge model, "window"
    #[serde(default)]
    pub by: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Approved,
    Rejected,
    Neutral,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct TurnsFile {
    #[serde(default)]
    turns: Vec<Turn>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signals {
    /// phrases that approve, anywhere in a short reaction
    #[serde(default)]
    pub approve: Vec<String>,
    /// a reaction that is exactly one of these approves ("ok")
    #[serde(default)]
    pub approve_exact: Vec<String>,
    /// phrases that reject (they win over the approving ones)
    #[serde(default)]
    pub reject: Vec<String>,
    /// an approving phrase only counts in a reaction up to this size
    /// (a long message is a new request that happens to say "ok")
    #[serde(default = "default_short")]
    pub approve_max_chars: usize,
}

fn default_short() -> usize {
    120
}

fn turns_path(data_dir: &Path) -> PathBuf {
    data_dir.join("router").join("turns.json")
}

pub fn signals_path(data_dir: &Path) -> PathBuf {
    data_dir.join("router").join("signals.toml")
}

fn cut(s: &str) -> String {
    s.chars().take(TEXT_MAX).collect()
}

fn load(data_dir: &Path) -> TurnsFile {
    std::fs::read_to_string(turns_path(data_dir))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// The recorded turns (the raw file, newest last). Used by the
/// retrieval tuner (5.40) to count the period's verdicts.
pub fn turns(data_dir: &Path) -> Vec<Turn> {
    load(data_dir).turns
}

fn save(data_dir: &Path, f: &TurnsFile) -> Result<()> {
    let p = turns_path(data_dir);
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    crate::fstools::write_atomic(&p, serde_json::to_string_pretty(f)?)
        .map_err(|e| anyhow::anyhow!("{e}"))
}

/// Record an answer. The same context's previous turn without a
/// reaction (recent enough) gets this question as its reaction
pub fn record_turn(data_dir: &Path, mut turn: Turn) -> Result<()> {
    let _g = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut f = load(data_dir);
    if let Some(prev) = f
        .turns
        .iter_mut()
        .rev()
        .find(|t| t.ctx == turn.ctx && t.reaction.is_none() && t.verdict.is_none())
    {
        if turn.ts.saturating_sub(prev.ts) <= REACTION_WINDOW_SECS {
            prev.reaction = Some(cut(&turn.question));
        }
    }
    turn.question = cut(&turn.question);
    turn.answer = cut(&turn.answer);
    f.turns.push(turn);
    let excess = f.turns.len().saturating_sub(MAX_TURNS);
    f.turns.drain(..excess);
    save(data_dir, &f)
}

/// The turns waiting for a verdict (a reaction arrived); the turns
/// whose window closed without a reaction are closed as neutral
pub fn pending(data_dir: &Path, now: i64) -> Vec<Turn> {
    let _g = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut f = load(data_dir);
    let mut changed = false;
    for t in f.turns.iter_mut() {
        if t.verdict.is_none() && t.reaction.is_none() && now.saturating_sub(t.ts) > REACTION_WINDOW_SECS {
            t.verdict = Some(Verdict::Neutral);
            t.by = "window".into();
            changed = true;
        }
    }
    if changed {
        let _ = save(data_dir, &f);
    }
    f.turns
        .iter()
        .filter(|t| t.verdict.is_none() && t.reaction.is_some())
        .cloned()
        .collect()
}

pub fn set_verdict(data_dir: &Path, rid: &str, v: Verdict, by: &str) -> Result<()> {
    let _g = FILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut f = load(data_dir);
    if let Some(t) = f.turns.iter_mut().find(|t| t.rid == rid) {
        t.verdict = Some(v);
        t.by = by.to_string();
    }
    save(data_dir, &f)
}

/// write the shipped signals when the file is missing (never overwrite)
pub fn seed(data_dir: &Path) -> Result<bool> {
    let p = signals_path(data_dir);
    if p.exists() {
        return Ok(false);
    }
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(&p, DEFAULT_SIGNALS)?;
    Ok(true)
}

pub fn load_signals(data_dir: &Path) -> Result<Signals> {
    let p = signals_path(data_dir);
    let t = std::fs::read_to_string(&p).with_context(|| p.display().to_string())?;
    toml::from_str(&t).with_context(|| p.display().to_string())
}

/// lowercase, without the Portuguese accents, single spaces
fn norm(s: &str) -> String {
    let mapped: String = s
        .to_lowercase()
        .chars()
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            c if c.is_alphanumeric() || c == ' ' => c,
            _ => ' ',
        })
        .collect();
    mapped.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn has_phrase(text: &str, phrase: &str) -> bool {
    let p = norm(phrase);
    !p.is_empty() && format!(" {text} ").contains(&format!(" {p} "))
}

/// The lexical verdict: Some when the signals decide, None when the
/// reaction needs the judge model
pub fn lexical(reaction: &str, s: &Signals) -> Option<Verdict> {
    let t = norm(reaction);
    if t.is_empty() {
        return None;
    }
    if s.reject.iter().any(|p| has_phrase(&t, p)) {
        return Some(Verdict::Rejected);
    }
    if s.approve_exact.iter().any(|p| norm(p) == t) {
        return Some(Verdict::Approved);
    }
    if reaction.chars().count() <= s.approve_max_chars && s.approve.iter().any(|p| has_phrase(&t, p)) {
        return Some(Verdict::Approved);
    }
    None
}

/// the judge model's instructions (one word back)
pub const JUDGE_SYSTEM: &str = "You judge how a user reacted to an assistant's answer. \
Reply with exactly one word:\n\
APPROVED - the user is satisfied: thanks, confirms it worked, accepts it.\n\
REJECTED - the user says it is wrong, failed, incomplete, asks to redo it, or corrects it.\n\
NEUTRAL - a new or unrelated request, or it is unclear.";

pub fn judge_prompt(t: &Turn) -> String {
    format!(
        "User's request:\n{}\n\nAssistant's answer (excerpt):\n{}\n\nUser's next message:\n{}",
        t.question,
        t.answer,
        t.reaction.as_deref().unwrap_or("")
    )
}

/// the judge model's reply -> a verdict (anything else is neutral)
pub fn parse_judge(reply: &str) -> Verdict {
    let w = reply.trim().trim_start_matches(['*', '"', '\'']).to_uppercase();
    if w.starts_with("APPROVED") {
        Verdict::Approved
    } else if w.starts_with("REJECTED") {
        Verdict::Rejected
    } else {
        Verdict::Neutral
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(n: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("nous-verdict-{n}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn turn(ts: i64, rid: &str, ctx: &str, q: &str) -> Turn {
        Turn {
            ts,
            rid: rid.into(),
            ctx: ctx.into(),
            question: q.into(),
            answer: "a".into(),
            models: vec![("m".into(), "tools".into())],
            ..Default::default()
        }
    }

    #[test]
    fn the_next_message_of_the_same_conversation_is_the_reaction() {
        let d = dir("react");
        record_turn(&d, turn(100, "a1", "web", "faz o relatorio")).unwrap();
        record_turn(&d, turn(110, "b1", "tui", "outra coisa")).unwrap();
        record_turn(&d, turn(200, "a2", "web", "esta errado, o total nao bate")).unwrap();
        let p = pending(&d, 300);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].rid, "a1");
        assert_eq!(p[0].reaction.as_deref(), Some("esta errado, o total nao bate"));
        set_verdict(&d, "a1", Verdict::Rejected, "signals").unwrap();
        assert!(pending(&d, 300).is_empty());
    }

    #[test]
    fn a_late_message_is_not_a_reaction_and_the_window_closes_neutral() {
        let d = dir("late");
        record_turn(&d, turn(100, "a1", "web", "q1")).unwrap();
        record_turn(&d, turn(100 + REACTION_WINDOW_SECS + 1, "a2", "web", "obrigado")).unwrap();
        let f = load(&d);
        assert!(f.turns[0].reaction.is_none());
        assert!(pending(&d, 100 + 2 * REACTION_WINDOW_SECS + 10).is_empty());
        assert_eq!(load(&d).turns[0].verdict, Some(Verdict::Neutral));
    }

    #[test]
    fn the_shipped_signals_judge_the_clear_reactions() {
        let s: Signals = toml::from_str(DEFAULT_SIGNALS).unwrap();
        assert_eq!(lexical("Perfeito, obrigado!", &s), Some(Verdict::Approved));
        assert_eq!(lexical("ok", &s), Some(Verdict::Approved));
        assert_eq!(lexical("Está errado, o saldo não é esse", &s), Some(Verdict::Rejected));
        assert_eq!(lexical("obrigado mas não funcionou", &s), Some(Verdict::Rejected), "reject wins");
        assert_eq!(lexical("Tenta outra vez", &s), Some(Verdict::Rejected));
        assert_eq!(lexical("agora mostra-me as despesas de novembro", &s), None, "the judge decides");
        let long = format!("obrigado, {}", "x ".repeat(100));
        assert_eq!(lexical(&long, &s), None, "a long message is a new request");
    }

    #[test]
    fn the_judge_reply_is_one_word() {
        assert_eq!(parse_judge("APPROVED"), Verdict::Approved);
        assert_eq!(parse_judge(" **Rejected** - wrong total"), Verdict::Rejected);
        assert_eq!(parse_judge("I think the user..."), Verdict::Neutral);
    }
}
