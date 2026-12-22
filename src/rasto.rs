//! 5.70: the rasto — the trail of the agent's actions. Every tool
//! call that passes through the daemon (the main conversation AND
//! the sub-agents: the same finish_tool_call) is recorded here
//! (name, target, state, output summary, the diff of the file
//! edits). The TUI's /rasto and the web's /v1/rasto read it: the
//! user SEES what the agent did — which files it edited, which
//! commands it ran, what they returned (the OpenCode's "show me
//! what you did").
//! The FULL output stays in the daemon.log; the model receives the
//! truncate_result's 4000 — this ring is the USER's view, with
//! small caps (the page and the terminal stay light).

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::Mutex;

/// the output the entry keeps (the head: the beginning of the
/// output is what the user wants to read; the 4000 of the model
/// is already cut)
pub const SAIDA_CAP: usize = 1500;
/// the diff preview the entry keeps (the review_preview's shape:
/// the changed lines + the count)
pub const DIFF_CAP: usize = 3000;
/// the ring's entries (the tool calls, the sub-agents included)
pub const RASTO_KEEP: usize = 400;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct TraceEntry {
    /// unix seconds (the daemon's now_ts)
    pub ts: i64,
    /// the conversation (the sub-agents: <rid>-sub)
    pub rid: String,
    /// the tool's name
    pub ferramenta: String,
    /// the target (the file, the command) — the FULL one (no cap:
    /// the user must read what was executed — the 5.69 lesson)
    pub alvo: String,
    /// "ok" | "erro" | "repetida" | "recusada" (the edit review's
    /// refusal: the change that did NOT happen, with its diff)
    pub estado: String,
    /// the result (cut at SAIDA_CAP)
    pub saida: String,
    /// file_write/file_edit: the change's preview (the diff)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
    /// the call's duration
    pub dur_ms: u64,
}

impl TraceEntry {
    pub fn new(
        rid: &str,
        ferramenta: &str,
        alvo: &str,
        estado: &str,
        saida: &str,
        dur_ms: u64,
    ) -> Self {
        Self {
            ts: crate::raw::now_ts(),
            rid: rid.to_string(),
            ferramenta: ferramenta.to_string(),
            alvo: alvo.to_string(),
            estado: estado.to_string(),
            saida: cut_head(saida, SAIDA_CAP),
            diff: None,
            dur_ms,
        }
    }

    /// the diff's preview (the file tools) — capped at DIFF_CAP
    pub fn com_diff(mut self, d: Option<String>) -> Self {
        self.diff = d.map(|x| cut_head(&x, DIFF_CAP));
        self
    }
}

/// the head cut (a line that crosses the cap ends with the marker;
/// the cap is in CHARS, the code is cross-platform and the UI
/// wraps)
fn cut_head(s: &str, cap: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= cap {
        return s.to_string();
    }
    let t: String = chars[..cap].iter().collect();
    format!("{t} ... ({} chars)", chars.len())
}

/// the rasto's ring — the recent tool calls, newest at the end
/// (the same shape as the telemetry's TraceRing: in memory, the
/// daemon restart clears it — the permanent record is the
/// daemon.log)
pub struct RastoRing {
    inner: Mutex<VecDeque<TraceEntry>>,
}

impl Default for RastoRing {
    fn default() -> Self {
        Self::new()
    }
}

impl RastoRing {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(VecDeque::new()),
        }
    }

    pub fn push(&self, e: TraceEntry) {
        let mut q = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        q.push_back(e);
        while q.len() > RASTO_KEEP {
            q.pop_front();
        }
    }

    /// most recent first (the UI flips it to a chronological
    /// timeline); n above the ring's size = the whole window
    pub fn recent(&self, n: usize) -> Vec<TraceEntry> {
        let q = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        q.iter().rev().take(n).cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_caps_and_recent_order() {
        let r = RastoRing::new();
        for i in 0..(RASTO_KEEP + 5) {
            r.push(TraceEntry::new("c1", "run", &format!("cmd{i}"), "ok", "x", 1));
        }
        // the oldest fell (the cap): the window has exactly
        // RASTO_KEEP entries, the 5 oldest gone
        let rc = r.recent(RASTO_KEEP + 10);
        assert_eq!(rc.len(), RASTO_KEEP);
        // recent: most recent first
        assert_eq!(rc[0].alvo, format!("cmd{}", RASTO_KEEP + 4));
        assert_eq!(rc[1].alvo, format!("cmd{}", RASTO_KEEP + 3));
        // the oldest of the window is the 6th pushed (0-based 5)
        assert_eq!(rc[rc.len() - 1].alvo, "cmd5");
        // a small n: just the head
        let head = r.recent(2);
        assert_eq!(head.len(), 2);
        assert_eq!(head[1].alvo, format!("cmd{}", RASTO_KEEP + 3));
    }

    #[test]
    fn entry_cuts_the_saida_at_the_cap() {
        // 300 lines: 2500 chars (above the cap of 1500)
        let long = (0..300).map(|i| format!("linha{i}\n")).collect::<String>();
        let total = long.chars().count();
        let e = TraceEntry::new("c1", "run", "cmd", "ok", &long, 12);
        let suf = format!(" ... ({} chars)", total);
        assert_eq!(e.saida.chars().count(), SAIDA_CAP + suf.chars().count());
        assert!(e.saida.starts_with("linha0"));
        assert!(e.saida.ends_with(&suf));
        // short: untouched
        let e2 = TraceEntry::new("c1", "run", "cmd", "ok", "curta", 0);
        assert_eq!(e2.saida, "curta");
    }

    #[test]
    fn diff_is_capped_and_serialized_only_when_present() {
        let e = TraceEntry::new("c1", "file_edit", "src/a.rs", "ok", "ok", 3);
        assert!(e.diff.is_none());
        let json = serde_json::to_string(&e).unwrap();
        assert!(!json.contains("\"diff\""), "None is not serialized");
        let long_diff = "x".repeat(DIFF_CAP + 500);
        let total = long_diff.chars().count();
        let e2 = e.com_diff(Some(long_diff));
        assert!(e2.diff.is_some());
        let d = e2.diff.as_ref().unwrap();
        let suf = format!(" ... ({} chars)", total);
        assert_eq!(d.chars().count(), DIFF_CAP + suf.chars().count());
        let json2 = serde_json::to_string(&e2).unwrap();
        assert!(json2.contains("\"diff\""));
    }

    #[test]
    fn states_are_the_closed_set() {
        for s in ["ok", "erro", "repetida", "recusada"] {
            let e = TraceEntry::new("c1", "run", "cmd", s, "x", 0);
            assert_eq!(e.estado, s);
        }
    }
}
