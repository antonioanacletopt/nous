// build 5: the face-of-the-conversation trait — "one brain, two
// faces". The logic (ask, !, @, guard, review, canvas) lives in
// functions that take &mut dyn Face; the text face (pipe, ssh,
// log, fallback) and the TUI face (interactive terminal) only
// draw and collect. Zero duplicated logic between the two faces.

use anyhow::Result;

/// the tone of a line (the logic decides the tone; the face decides the color)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// the user's line (the TUI shows the "tu" tag; the text face ignores it)
    User,
    /// an action header (the agent's task, the command to authorize)
    Title,
    /// supporting text (usage hints, soft confirmations)
    Meta,
    /// the model's voice (replies; the TUI does the markdown)
    Body,
    /// an agent memory query
    Memory,
    /// the backup guard
    Guard,
    /// the review panel
    Review,
    /// success (exception created, exit 0, backup done)
    Ok,
    /// warning (limits, soft failures, status != ok)
    Warning,
    /// error
    Error,
    /// the raw output of a command
    Output,
    /// 5.10 (A4): a diff line (the TUI colors by sign: + / -)
    Diff,
}

/// 5.16m: the typed answer of a numbered selection (pure): the
/// 1-based index within range; anything else = cancel. The code
/// never picks for the user
pub fn parse_select_answer(s: &str, n: usize) -> Option<usize> {
    match s.trim().parse::<usize>() {
        Ok(k) if k >= 1 && k <= n => Some(k - 1),
        _ => None,
    }
}

/// the face: the logic sends lines and questions; the face draws
/// them and returns the user's input
pub trait Face {
    /// an output line
    fn line(&mut self, tone: Tone, s: &str);
    /// a decision (authorize, backup, final word): shows the
    /// label and returns the user's line (trimmed)
    fn question(&mut self, label: &str) -> Result<String>;
    /// 5.16m: a decision with a CARD (the OpenCode style): a
    /// titled block with an optional body and numbered options.
    /// Returns the picked index (0-based); None = the user
    /// canceled (the code never picks for the user). Default
    /// (text face): the numbered list + a typed answer; the TUI
    /// overrides it with the interactive card (arrows + enter).
    /// 5.69: `body_max` — the body lines the card shows (the text
    /// face shows them all; the TUI caps and wraps at the width).
    /// A decision the user must READ (the shell's authorization)
    /// gets a bigger body than a plain list
    fn select(
        &mut self,
        title: &str,
        body: &str,
        options: &[String],
        body_max: usize,
    ) -> Result<Option<usize>> {
        self.line(Tone::Title, title);
        if !body.is_empty() {
            // 5.69: the text face honors the cap too (the same
            // contract the TUI card has)
            let mut n = 0;
            for l in body.lines() {
                n += 1;
                if n > body_max {
                    break;
                }
                self.line(Tone::Meta, l);
            }
        }
        for (i, o) in options.iter().enumerate() {
            self.line(Tone::Meta, &format!("  [{}] {}", i + 1, o));
        }
        let r = self.question(&crate::lang::cf1(
            "select_q",
            format!("1-{}", options.len().max(1)),
        ))?;
        Ok(parse_select_answer(&r, options.len()))
    }
    /// the main input (trimmed). None = EOF (text face only)
    fn pending_input(&mut self) -> Result<Option<String>>;
    /// the work indicator (the daemon answering)
    fn thinking(&mut self, label: &str);
    fn stop_thinking(&mut self);
    /// 5.10 (B): a text delta IN STREAM (the model speaking, as
    /// it arrives). Default: ignore (the text face does not
    /// stream — only the final reply via delta_end)
    fn delta(&mut self, _s: &str) {}
    /// 5.10 (B): the FINAL text of the stream (authoritative:
    /// secrets resolved). Replaces what was streamed. Default: a
    /// plain line (the text face shows the reply here)
    fn delta_end(&mut self, s: &str) {
        self.line(Tone::Body, s);
    }
    /// 5.10 (B): the rid of the streaming ask (so Esc can cancel
    /// it in the daemon). None = the ask ended. Default: ignore
    fn stream_rid(&mut self, _rid: Option<&str>) {}
    /// 5.75: the ACCORDION block (the OpenCode style, the user's
    /// measured request): a tool's result — the summary is always
    /// visible, the full content on demand. The TUI draws it
    /// collapsed (a click on the summary or 'e' expands it in
    /// place). Default (the text face: a pipe is not a screen —
    /// no accordion): the summary + the first 5 lines + the
    /// pointer to the full output
    fn block(&mut self, tone: Tone, summary: &str, content: &str) {
        self.line(tone, summary);
        let total = content.lines().count();
        let mut n = 0;
        for l in content.lines() {
            n += 1;
            if n > 5 {
                break;
            }
            // the cap per line (the old TUI's 200 chars: a pipe has
            // no wrap)
            let c: String = l.chars().take(200).collect();
            self.line(tone, &c);
        }
        if total > 5 {
            self.line(Tone::Meta, crate::lang::ct("bloco_mais"));
        }
    }
    /// 5.13 (new session): clear the conversation area (/novo).
    /// Default: nothing (the text face is a rolling log — there
    /// is no area to clear; only the TUI has one)
    fn clear(&mut self) {}
    /// 5.12 (P1.2): the conversation plan changed (the agent tool).
    /// (text, state) — the TUI shows it in a fixed block; the
    /// text face draws the lines (the default)
    fn todo(&mut self, tasks: &[(String, String)]) {
        let done = tasks
            .iter()
            .filter(|(_, e)| e == "done")
            .count();
        if tasks.is_empty() {
            self.line(Tone::Meta, crate::lang::ct("plano_limpo"));
            return;
        }
        self.line(
            Tone::Meta,
            &crate::lang::cf2("plano_progresso", done.to_string(), tasks.len().to_string()),
        );
        for (t, e) in tasks {
            let m = match e.as_str() {
                "done" => "[x]",
                "in_progress" => "[>]",
                _ => "[ ]",
            };
            self.line(Tone::Meta, &format!("{m} {t}"));
        }
    }
}

/// the text face: the REPL as always (pipe, ssh, log, fallback
/// when the TUI doesn't run). No colors, no indicator —
/// exactly what the user already has
pub struct Text;

impl Face for Text {
    fn line(&mut self, _tone: Tone, s: &str) {
        println!("{s}");
    }
    fn question(&mut self, label: &str) -> Result<String> {
        print!("{label}");
        std::io::Write::flush(&mut std::io::stdout())?;
        let mut r = String::new();
        std::io::stdin().read_line(&mut r)?;
        Ok(r.trim().to_string())
    }
    fn pending_input(&mut self) -> Result<Option<String>> {
        print!("> ");
        std::io::Write::flush(&mut std::io::stdout())?;
        let mut l = String::new();
        if std::io::stdin().read_line(&mut l)? == 0 {
            return Ok(None);
        }
        Ok(Some(l.trim().to_string()))
    }
    fn thinking(&mut self, _label: &str) {}
    fn stop_thinking(&mut self) {}
}

/// 6.7b: prompt for a SECRET (the vault's master passphrase) in the
/// terminal — the user stops re-running a command with --passphrase and
/// just types it where they already are. Hidden input: the passphrase
/// is never echoed to the screen (rpassword). On a non-tty (a pipe)
/// rpassword would read visibly, so fall back to a plain read_line; the
/// value is returned trimmed. Empty = the user pressed Enter (the
/// caller treats it as cancel).
pub fn secret_prompt(label: &str) -> Result<String> {
    let s = match rpassword::prompt_password(label) {
        Ok(s) => s,
        Err(_) => {
            // no tty (piped/ssh non-interactive): a plain read
            print!("{label}");
            std::io::Write::flush(&mut std::io::stdout())?;
            let mut r = String::new();
            std::io::stdin().read_line(&mut r)?;
            r
        }
    };
    Ok(s.trim().to_string())
}
