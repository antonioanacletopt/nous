//! 5.42: the session's pure functions — extracted from daemon.rs
//! for the modularization (docs/daemon-modularization.md, step 2:
//! sessions.rs). Zero Daemon state: every function is pure (the
//! same input gives the same output, always). The callers in
//! daemon.rs re-export these (the behavior is byte-for-byte
//! identical; the tests protect it).
use serde_json::json;
type J = serde_json::Value;
use crate::secrets::SecretStore;
use super::prompt::{cwd_from_context, cwd_norm, language_few_shot};

/// 5.18d: the WEB's /novo — the web has no project (the global
/// session: the ask carries no cwd). The web sends this sentinel as
/// the cwd; the daemon stores the marker under its own key
/// (sessao_inicio_global) and the session's reads (cwd None) honor
/// it
pub const SESSION_GLOBAL: &str = "__global__";

// build 5.7: the header holds for BOTH paths — on the no-tools path
// the turns go on in the CURRENT SESSION block (below); on the tools path
// they are REAL MESSAGES of the conversation (the loop). So the
// reference is the "conversa" in general, not "these turns".
pub const SESSION_HEADER: &str = "\nCURRENT SESSION (the ongoing conversation, not yet consolidated by sleep). What was said in the conversation is a fact ABOUT THE CONVERSATION: if the question is about what was said or asked in this session, or a short answer to a question you asked, the conversation is your material — do not abstain because of low memory coverage.\n";

/// build 5.6.1: the capability bridge — the system HAS access to
/// the internet (the daemon fetches pages; the kernel answers from memory).
/// MEASURED: the 8B's trained prior said "nao tenho acesso a
/// internet" even with rule 14 in the middle of the prompt; and what
/// triggers the denial ("mostra um poema") does NOT touch the internet
/// lexicon, so the bridge is unconditional and goes at the END of the
/// prompt (the end is what the 8B follows — the lesson of the identity
/// bridges). Static (changes only with the code): so it enters
/// prompt_template() and the 6.4 cache's fingerprint (without this the
/// cache served the obsolete answer to a prompt that already had the bridge).
pub const TAIL_INTERNET: &str = "\nThe system you are in HAS internet access: you have the web_fetch tool (fetches the content of a web page) and the TUI's web <url> command saves the content to memory. NEVER say you have no internet access — that access exists and you can use it.\n";

/// trail B (h): how many recent turns of the session enter the
/// prompt (cap: the prompt cannot grow without limit).
pub const SESSION_RECENT_LIMIT: usize = 8;

/// trail B (h): the conversation in progress for the prompt — the NOT
/// processed tail of the RAW (what the sleep hasn't consolidated yet; when the
/// sleep moves the cursor, these pairs leave the block and stay only in
/// the claims they generated). Pure (testable). Only entries WITH an answer
/// (turns); the parts truncate (400 chars) for the block to have
/// bounded size. The system's secret blocking applies after
/// (the drafting runs on top of the whole system).
pub fn session_recent_block(entries: &[crate::raw::RawEntry], limit: usize) -> String {
    let mut with_answer: Vec<&crate::raw::RawEntry> =
        entries.iter().filter(|e| e.answer.is_some()).collect();
    if with_answer.len() > limit {
        with_answer.drain(0..with_answer.len() - limit);
    }
    if with_answer.is_empty() {
        return String::new();
    }
    // MEASURED: without declaring the epistemic status, the 8B abstained on
    // the meta-question even with the conversation in the prompt (the EPISTEMIC_API
    // rule "the only things you know are in the claims"
    // wins: the session has to say that it IS the material of this kind of
    // question). And the transcript is plain text: the bold/emoji of
    // old answers echoes in the 8B's style (measured on Q1 of a
    // run — it imitated the formatting of the previous pair).
    let mut out = String::from(SESSION_HEADER);
    for e in &with_answer {
        out.push_str(&format!(
            "- [{} {}] user: {}\n  nous: {}\n",
            e.source,
            crate::raw::fmt_ts(e.ts),
            plain_truncate(&e.text, 400, false),
            plain_truncate(e.answer.as_deref().unwrap_or(""), 400, false)
        ));
    }
    out
}

/// step 2: the sections shared between oracle and proxy — the
/// conversation in progress (session block) + the language (pt-PT). The
/// two doors generate from the SAME builder: one rule, two doors
/// (the oracle answers the questions; the proxy carries memory and
/// language to the upstream's coding). The order is the same as the
/// ask prompt's: session, then language at the END (measured on the 8B,
/// the instruction only at the top is ignored; the few-shot in sentences — never
/// answer structures — is the mechanism that holds the pt-PT).
pub fn shared_tail_sections(
    lang: crate::lang::Idioma,
    session: Option<&[crate::raw::RawEntry]>,
) -> String {
    let mut s = String::new();
    if let Some(es) = session {
        s.push_str(&session_recent_block(es, SESSION_RECENT_LIMIT));
    }
    s.push_str(language_few_shot(lang));
    s
}

// 5.42: cwd_from_context, cwd_norm, ctx_with_cwd are now in
// daemon/prompt.rs (re-exported at the top of this file)

/// transcript of the session as plain text (no markdown: the style of
/// old answers cannot leak into the new ones) + truncation. Local
/// copy for the session's functions (the daemon's plain_truncate is
/// a method on the Daemon's scope; this is the same pure function).
/// `keep_lines`: the CONVERSATION (session_messages, the upstream's
/// real messages) keeps the newlines — a table answer must stay a
/// table, not collapse to one line (MEASURED: the model imitated the
/// flattened version and re-emitted the 20-row table on a single
/// line). The oracle's TEXT BLOCK (session_recent_block) flattens to
/// spaces: each turn stays on its clean "user:/nous:" lines for the 8B
fn plain_truncate(s: &str, max: usize, keep_lines: bool) -> String {
    let sep = if keep_lines { "\n" } else { " " };
    let flat: String = s
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(sep)
        .replace("**", "")
        .replace('`', "");
    truncate_chars(&flat, max)
}

fn truncate_chars(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max).collect();
        format!("{cut}...")
    }
}

/// 5.12 (P2.1): does the turn belong to this project conversation?
/// `cwd` None/empty = no filter (the oracle, the eval and the external
/// agents keep the global tail, byte for byte). Turn without context
/// (or context without a recognized CWD) = OUTSIDE the filtered session
/// (the agreement: old turns without context don't pollute the new
/// project). Pure, testable.
pub fn session_matches(cwd: Option<&str>, e: &crate::raw::RawEntry) -> bool {
    let Some(c) = cwd.filter(|s| !s.trim().is_empty()) else {
        return true;
    };
    e.context
        .as_deref()
        .and_then(cwd_from_context)
        .map(|c2| cwd_norm(&c2) == cwd_norm(c))
        .unwrap_or(false)
}

/// 5.13 (new session): does the turn belong to the ACTIVE session? The CWD
/// (session_matches) AND after the session's start marker — the
/// /novo (the user's command) marks in the graph the ts of the restart and the
/// previous turns stop entering the model's context nor the
/// TUI's restore. Marker 0 = no /novo (everything passes). Pure,
/// testable. The memory (the claims) is NOT a session: /novo only
/// restarts the conversation
pub fn session_active(cwd: Option<&str>, e: &crate::raw::RawEntry, start: i64) -> bool {
    session_matches(cwd, e) && (start <= 0 || e.ts >= start)
}

/// 5.19c: the GLOBAL session's list (the web's /sessoes) — pure
/// (testable): the segments between the saved markers (0 = the
/// first conversation; the last segment is the current one, open).
/// Newest first (the list the browser shows). Only the answered
/// turns (the same criterion as the restore: a conversation)
pub fn sessoes_listar(entries: &[crate::raw::RawEntry], markers: &[i64]) -> Vec<J> {
    let mut bounds: Vec<i64> = vec![0];
    for &m in markers.iter().filter(|&&m| m > 0) {
        bounds.push(m);
    }
    bounds.sort_unstable();
    bounds.dedup();
    let n = bounds.len();
    let mut out = Vec::new();
    for i in 0..n {
        let lo = bounds[i];
        let hi = if i + 1 < n { bounds[i + 1] } else { i64::MAX };
        let seg: Vec<&crate::raw::RawEntry> = entries
            .iter()
            .filter(|e| e.answer.is_some() && e.ts >= lo && e.ts < hi)
            .collect();
        out.push(json!({
            "idx": i + 1,
            "inicio": lo,
            "atual": i + 1 == n,
            "n": seg.len(),
            "primeira": seg
                .first()
                .map(|e| e.text.chars().take(48).collect::<String>())
                .unwrap_or_default(),
            "ultima": seg.last().map(|e| e.ts).unwrap_or(lo),
        }));
    }
    out.reverse();
    out
}

/// build 5.7 (structural continuity, an opencode concept): the
/// session as REAL MESSAGES — the K most recent turns
/// (user/assistant pairs) become the conversation the model sees in the
/// tools loop, instead of a text block in the system. The short follow-up
/// ("sim quero") is the next message of that conversation: the
/// model continues the thread without a special pipeline. Pure (testable).
/// The drafting is fail-soft: if ANY part leaks a secret, the
/// whole history is discarded (the ask goes on without the conversation — the
/// conservative path, one-shot; the secret never enters the prompt,
/// level 1 gate). The same window as the CURRENT SESSION block
/// (SESSION_RECENT_LIMIT; the prompt doesn't grow without limit) and the same
/// truncation (400 chars per part).
pub fn session_messages(
    secrets: &SecretStore,
    session: Option<&[crate::raw::RawEntry]>,
) -> Vec<J> {
    let es = match session {
        Some(es) => es,
        None => return Vec::new(),
    };
    // the conversation: the answered turns + the FAILED asks
    // (status "error", no answer). A failed ask is a turn too —
    // without it the model's context jumps over the question and
    // the next follow-up loses the thread (5.16u, measured in the
    // TUI). Other entries without an answer (old captures,
    // ingestions) are not turns: they stay out
    let in_conv: Vec<&crate::raw::RawEntry> = es
        .iter()
        .filter(|e| e.answer.is_some() || e.status.as_deref() == Some("error"))
        .collect();
    if in_conv.is_empty() {
        return Vec::new();
    }
    // the most recent ones, in chronological order
    let mut recent: Vec<&crate::raw::RawEntry> = in_conv
        .iter()
        .rev()
        .take(SESSION_RECENT_LIMIT)
        .copied()
        .collect();
    recent.reverse();
    let mut msgs = Vec::new();
    for e in &recent {
        let q = match secrets.redact(&plain_truncate(&e.text, 400, true)) {
            Ok(r) => r,
            Err(_) => return Vec::new(),
        };
        msgs.push(json!({"role": "user", "content": q}));
        match e.answer.as_deref() {
            Some(a) => {
                let a = match secrets.redact(&plain_truncate(a, 400, true)) {
                    Ok(r) => r,
                    Err(_) => return Vec::new(),
                };
                msgs.push(json!({"role": "assistant", "content": a}));
            }
            None => {
                // the failed ask: the question stands and the model
                // sees it was not answered (the marker keeps the
                // conversation's user/assistant alternation)
                msgs.push(json!({
                    "role": "assistant",
                    "content": crate::lang::ct("sessao_sem_resposta")
                }));
            }
        }
    }
    msgs
}

/// the SUBSTANTIVE char count of an answer — the non-whitespace
/// characters minus the markdown code ticks (`). A word wrapped in
/// `code` ticks is still the same word; the ticks are not substance.
/// (MEASURED 2026-12-20: "A pasta `Website`" escaped the old <15 bound
/// by its two backticks — a raw count saw 15, not the 13 real words.)
fn substantive_chars(text: &str) -> usize {
    text.chars()
        .filter(|c| !c.is_whitespace() && *c != '`')
        .count()
}

/// 5.42e + 2026-12-20: is this answer DEGENERATE — a fragment that is
/// NOT a real answer? Used by the session capture, the answer cache and
/// the model router (one definition, three doors): a degenerate answer
/// is stored LIKE A FAILED ASK (not imitated), never cached (not
/// poisoned), and demotes the model.
///
/// A degenerate answer is a SHORT fragment that does not read as a
/// complete answer: an upstream truncation ("A pasta Website",
/// "A pasta `Website`", "O problema está"), a stalling confirmation
/// ("Sim, agora", "ok"), or pure structure junk ("|", "```", "|---|").
///
/// MEASURED (2026-12-14, "faz uma tabela com 20 linhas"): the model
/// returned "|" for the table and the session carried "assistant: |"
/// into every following question — the model imitated its own broken
/// pattern. MEASURED (2026-12-20): the repeat of "e a Website, para que
/// serve?" kept returning "A pasta Website" because the session carried
/// that truncated answer (the backtick variant "A pasta `Website`"
/// escaped the old pure-punctuation rule).
///
/// A short answer that IS complete is kept: a sentence that ends with
/// terminal punctuation ("Sim.", "Nao sei.") or a bare value ("2026").
/// A long answer (>= 15 substantive chars) is never degenerate. Pure,
/// testable.
pub fn is_degenerate_answer(ans: &str) -> bool {
    // long enough to be a real answer
    if substantive_chars(ans) >= 15 {
        return false;
    }
    let non_ws: Vec<char> = ans.chars().filter(|c| !c.is_whitespace()).collect();
    if non_ws.is_empty() {
        // empty / pure whitespace = a fragment
        return true;
    }
    // a bare value (a year, a count) is a real answer
    if non_ws.iter().all(|c| c.is_ascii_digit()) {
        return false;
    }
    // a complete short sentence ends with terminal punctuation; a
    // fragment (a truncation, a stall, or pure structure) does not
    let last = *non_ws.last().unwrap();
    !matches!(last, '.' | '!' | '?' | '…' | ':' | ';' | '”' | ')' | ']')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(ts: i64, text: &str, answer: Option<&str>) -> crate::raw::RawEntry {
        crate::raw::RawEntry {
            ts,
            source: "test".to_string(),
            text: text.to_string(),
            context: None,
            answer: answer.map(|s| s.to_string()),
            status: None,
        }
    }

    #[test]
    fn sessions_recent_block_empty_and_no_answer() {
        assert!(session_recent_block(&[], 8).is_empty());
        let sem = entry(1, "oi", None);
        assert!(session_recent_block(std::slice::from_ref(&sem), 8).is_empty());
        let es = vec![
            entry(1, "oi", Some("ola")),
            entry(2, "oi2", Some("ola2")),
        ];
        let b = session_recent_block(&es, 8);
        assert!(b.contains("user: oi"));
        assert!(b.contains("nous: ola"));
    }

    #[test]
    fn sessions_matches_by_project() {
        let a = entry(1, "oi", Some("ola"));
        let with_ctx = crate::raw::RawEntry {
            context: Some(r"TUI. CWD: C:\projs\A".to_string()),
            ..a.clone()
        };
        assert!(session_matches(Some(r"C:\projs\A"), &with_ctx));
        assert!(session_matches(Some(r"c:\projs\a\"), &with_ctx));
        assert!(!session_matches(Some(r"C:\projs\B"), &with_ctx));
        assert!(session_matches(None, &with_ctx));
        assert!(!session_matches(Some(r"C:\projs\A"), &a));
    }

    #[test]
    fn sessions_active_respects_the_start_marker() {
        // cwd None = no filter (session_matches returns true for all)
        let cwd = None;
        let before = entry(100, "oi", Some("ola"));
        let after = entry(200, "oi2", Some("ola2"));
        assert!(session_active(cwd, &before, 0));
        assert!(session_active(cwd, &after, 0));
        assert!(!session_active(cwd, &before, 150));
        assert!(session_active(cwd, &after, 150));
    }

    #[test]
    fn is_degenerate_answer_catches_junk_and_keeps_real() {
        // the MEASURED case: a lone pipe (the truncated table)
        assert!(is_degenerate_answer("|"));
        assert!(is_degenerate_answer("  |\n"));
        // pure structure / markdown fragments
        assert!(is_degenerate_answer("```"));
        assert!(is_degenerate_answer("#"));
        assert!(is_degenerate_answer("|---|"));
        // 2026-12-20: the MEASURED truncated fragments — short and with
        // no terminal punctuation (the model stalled or the upstream cut
        // it). The backtick variant is caught: the ticks are not
        // substance, so the count is 13, not 15
        assert!(is_degenerate_answer("A pasta Website"));
        assert!(is_degenerate_answer("A pasta `Website`"));
        assert!(is_degenerate_answer("O problema está"));
        // a stalling confirmation (no terminal punctuation) is a fragment
        assert!(is_degenerate_answer("Sim, agora"));
        assert!(is_degenerate_answer("Ok"));
        // short but REAL answers end with terminal punctuation
        assert!(!is_degenerate_answer("Sim."));
        assert!(!is_degenerate_answer("Nao sei."));
        assert!(!is_degenerate_answer("Ok."));
        // a bare number is a real answer (a year, a count)
        assert!(!is_degenerate_answer("2026"));
        // long answers are never degenerate (the length bound)
        assert!(!is_degenerate_answer("uma resposta normal e completa"));
    }

    #[test]
    fn plain_truncate_keep_lines_preserves_tables() {
        let table = "| # | A |\n|---|---|\n| 1 | x |\n| 2 | y |";
        // the conversation (upstream): newlines kept, the table stays a table
        let kept = plain_truncate(table, 400, true);
        assert!(kept.contains('\n'));
        assert_eq!(kept, table);
        // the oracle's text block: flattened to spaces (the 8B's clean lines)
        let flat = plain_truncate(table, 400, false);
        assert!(!flat.contains('\n'));
        assert_eq!(flat, "| # | A | |---|---| | 1 | x | | 2 | y |");
        // markdown emphasis is stripped in BOTH (style does not leak)
        let md = "**bold** and `code`\nline2";
        assert!(!plain_truncate(md, 400, true).contains('*'));
        assert!(!plain_truncate(md, 400, false).contains('`'));
        // truncation still bounds the size (400 + "...")
        let long = "x\n".repeat(300);
        assert_eq!(plain_truncate(&long, 400, true).chars().count(), 403);
    }

    #[test]
    fn sessions_listar_cuts_segments() {
        let entries = vec![
            entry(10, "a", Some("x")),
            entry(250, "b", Some("y")),
            entry(400, "c", Some("z")),
        ];
        let l = sessoes_listar(&entries, &[]);
        assert_eq!(l.len(), 1);
        let l2 = sessoes_listar(&entries, &[200, 300]);
        assert_eq!(l2.len(), 3);
        assert_eq!(l2[0]["idx"], 3);
    }
}
