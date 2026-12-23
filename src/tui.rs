// build 5: the TUI face — the full screen (header, messages,
// input, footer) for the interactive terminal. The conversation
// logic (the brain, in main.rs) runs on its own thread and talks
// to this face through the Face trait (face.rs) over a channel:
// the TUI only draws and collects keys. No TTY, no TUI: the
// caller falls back to the text face.

use crate::face::{Face, Tone};
use anyhow::Result;
use crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, Event as CEvent, KeyCode, KeyEvent,
    KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use crossterm::execute;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

// the screen type (in ratatui 0.29 the terminal module is private;
// Terminal is re-exported at the root, generic over the backend)
type TScreen = ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// the brain's request to the TUI (the brain runs on another
/// thread; the channel is unidirectional and the input/question
/// answer uses a one-shot channel)
pub enum Request {
    Line(Tone, String),
    Thinking(String),
    StopThinking,
    /// 5.10 (B): one stream delta (appends to the streaming message)
    Delta(String),
    /// 5.10 (B): the stream's final text (replaces the streamed one)
    DeltaEnd(String),
    /// 5.10 (B): the rid of the streaming ask (Esc = /v1/cancel);
    /// None = the ask ended
    Rid(Option<String>),
    /// 5.12 (P1.2): the conversation's plan (the agent's tool) —
    /// (text, state); replaces the whole block
    Todo(Vec<(String, String)>),
    /// 5.13 (T4): the status panel (the panel thread updates every
    /// 10s; the lines already formatted)
    Info(Vec<String>),
    /// 5.13 (new session): the /novo — the messages area becomes
    /// empty (the new context starts here)
    Clear,
    Input { dev: mpsc::Sender<Option<String>> },
    Question { label: String, dev: mpsc::Sender<String> },
    /// 5.16m: the selection CARD (the OpenCode style): the TUI
    /// draws the bordered block (title, body, options) and the
    /// user picks with the arrows + enter (or Esc = cancel, or a
    /// digit, or a click). Returns the index (None = cancel).
    /// 5.69: body_max = the body lines shown (the card wraps at
    /// the width; the default cap is small, a decision the user
    /// must READ — the shell's authorization — gets more)
    Select {
        title: String,
        body: String,
        options: Vec<String>,
        dev: mpsc::Sender<Option<usize>>,
        body_max: usize,
    },
    /// 5.75: the ACCORDION block (a tool's result): the summary +
    /// the full content. The TUI draws it collapsed (a click on the
    /// summary or 'e' expands it in place)
    Block {
        tone: Tone,
        summary: String,
        content: String,
    },
    End,
}

/// the brain's Face when the conversation runs into the TUI (own
/// thread; lines only go out, the inputs block until the user)
struct Remote {
    tx: mpsc::Sender<Request>,
}

impl Face for Remote {
    fn line(&mut self, tone: Tone, s: &str) {
        self.tx.send(Request::Line(tone, s.to_string())).ok();
    }
    fn question(&mut self, label: &str) -> Result<String> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(Request::Question {
                label: label.to_string(),
                dev: tx,
            })
            .map_err(|e| anyhow::anyhow!("{}", crate::lang::cf1("tui_saiu", e.to_string())))?;
        rx.recv().map_err(|e| anyhow::anyhow!("{}", crate::lang::cf1("tui_saiu_resp", e.to_string())))
    }
    fn pending_input(&mut self) -> Result<Option<String>> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(Request::Input { dev: tx })
            .map_err(|e| anyhow::anyhow!("{}", crate::lang::cf1("tui_saiu", e.to_string())))?;
        rx.recv().map_err(|e| anyhow::anyhow!("{}", crate::lang::cf1("tui_saiu_resp", e.to_string())))
    }
    fn select(
        &mut self,
        title: &str,
        body: &str,
        options: &[String],
        body_max: usize,
    ) -> Result<Option<usize>> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(Request::Select {
                title: title.to_string(),
                body: body.to_string(),
                options: options.to_vec(),
                dev: tx,
                body_max,
            })
            .map_err(|e| anyhow::anyhow!("{}", crate::lang::cf1("tui_saiu", e.to_string())))?;
        rx.recv().map_err(|e| anyhow::anyhow!("{}", crate::lang::cf1("tui_saiu_resp", e.to_string())))
    }
    fn thinking(&mut self, label: &str) {
        self.tx.send(Request::Thinking(label.to_string())).ok();
    }
    fn stop_thinking(&mut self) {
        self.tx.send(Request::StopThinking).ok();
    }
    fn delta(&mut self, s: &str) {
        self.tx.send(Request::Delta(s.to_string())).ok();
    }
    fn delta_end(&mut self, s: &str) {
        self.tx.send(Request::DeltaEnd(s.to_string())).ok();
    }
    fn stream_rid(&mut self, rid: Option<&str>) {
        self.tx
            .send(Request::Rid(rid.map(str::to_string)))
            .ok();
    }
    fn block(&mut self, tone: Tone, summary: &str, content: &str) {
        self.tx
            .send(Request::Block {
                tone,
                summary: summary.to_string(),
                content: content.to_string(),
            })
            .ok();
    }
    fn todo(&mut self, tasks: &[(String, String)]) {
        self.tx
            .send(Request::Todo(tasks.to_vec()))
            .ok();
    }
    fn clear(&mut self) {
        self.tx.send(Request::Clear).ok();
    }
}

/// 5.75: the ACCORDION block (the OpenCode style): a tool's result
/// — the summary is always visible, the full content on demand (a
/// click on the summary, or 'e' in the answer focus, toggles it in
/// place). MEASURED (2026-12-23, the user): "I see everything that
/// is running" — the full outputs flooded the screen; what he wants
/// is the summary line and the content when he asks for it
struct Block {
    content: String,
    collapsed: bool,
}

struct Msg {
    tone: Tone,
    text: String,
    // 5.75: Some = an accordion (the text is the SUMMARY)
    block: Option<Block>,
}

/// 5.16m: the active selection card (the OpenCode style). While
/// present, the keys go to the card (the prompt is not touched).
/// 5.69: body_max (the body lines shown; the draw wraps at the
/// width — see selection_lines)
struct Selection {
    title: String,
    body: String,
    options: Vec<String>,
    cursor: usize,
    dev: mpsc::Sender<Option<usize>>,
    body_max: usize,
}

/// the drawable state of the TUI (the conversation logic NEVER
/// touches it directly: only the brain's requests and the keys)
///
/// build 5.3: the input is MULTI-LINE (Vec of logical lines) —
/// long text is visible in full (broken by word at the screen
/// width) and editable; the history stores the joined text (the
/// same one that goes to the brain).
struct Tui {
    msgs: Vec<Msg>,
    // logical lines of the input (the visible \n is a boundary)
    input: Vec<String>,
    // cursor: logical line + byte offset within it (char
    // boundary)
    cur_line: usize,
    cur_col: usize,
    history: Vec<String>,
    hist: Option<usize>,
    // the brain's pending decision (the label goes to the footer)
    question: Option<(String, mpsc::Sender<String>)>,
    // the pending main input
    pending_input: Option<mpsc::Sender<Option<String>>>,
    // the "thinking" indicator (label + when it started)
    thinking: Option<(String, Instant)>,
    // lines of scroll back in the messages area (0 = at the end;
    // units: DRAWN LINES, see wrap)
    back: usize,
    // when the last key arrived (paste burst detection: on
    // Windows a paste arrives as hundreds of key events in
    // milliseconds; a real user does not get to 30ms between
    // keys)
    last_key: Instant,
    // build 5.3.3 (user design): the focus — false = prompt
    // (edit/send), true = answer (scroll). TAB toggles; so the
    // arrows serve the history in the prompt and line by line in
    // the answer, without conflict
    focused: bool,
    // the rows of the messages area from the last frame (the page
    // size for the pgup/pgdn scroll)
    vis_rows: usize,
    // build 5.5: transient status message in the footer (F8 with
    // no image in the clipboard, etc.) — (text, when); the draw
    // shows it for 4s and clears it
    status_msg: Option<(String, Instant)>,
    // build 5.7: ATTACHED image (opencode concept: the attachment
    // is a placeholder in the box — the path NEVER appears in the
    // input; it goes with the message on Enter, as its own line;
    // Esc removes it)
    attached_img: Option<String>,
    // build 5.9: the active selection in the messages area —
    // (row_a, col_a, row_b, col_b) in ABSOLUTE coordinates of the
    // drawn lines (the index in disp, stable with the scroll —
    // the selection follows the text when the user scrolls).
    // None = no selection
    sel: Option<[usize; 4]>,
    // 5.66: the active selection in the INPUT box —
    // (line_a, col_a, line_b, col_b) in LOGICAL input lines + char
    // offsets (the user edits what they see; a drag crosses wrapped
    // segments). None = no selection
    in_sel: Option<[usize; 4]>,
    // 5.66: the drag anchor in the input box (line, col) — set on
    // Down, the Drag updates in_sel from it
    in_anchor: Option<(usize, usize)>,
    // 5.66: the last Down in the input box (when, row, col) — the
    // DOUBLE-CLICK (a 2nd Down within 350ms on the same cell) selects
    // the word under the cursor (row/col in the box's drawn coords)
    in_down: Option<(Instant, usize, usize)>,
    // build 5.9: the start of the messages window of the last
    // frame (the absolute -> screen map for the mouse:
    // screen_row + start = absolute row)
    start: usize,
    done: bool,
    // 5.16m: the active selection card (the OpenCode style);
    // None = no card up
    selection: Option<Selection>,
    // 5.10 (B): stream in progress — the last message is the one
    // receiving the deltas (until DeltaEnd)
    in_stream: bool,
    // 5.10 (B): the rid of the streaming ask (Esc = /v1/cancel in
    // the daemon)
    pending_rid: Option<String>,
    // 5.10 (B): the daemon's base (the /v1/cancel goes here)
    base: String,
    // 5.16s: the lines sent while the brain is busy (an ask in
    // progress) — delivered in order at the brain's next
    // pending_input (same session). Before they were shown as
    // sent and SILENTLY LOST (pending_input was None)
    queue: Vec<String>,
    // 5.12 (P1.2): the conversation's plan (text, state) — the
    // fixed block between the messages and the input
    todo: Vec<(String, String)>,
    // 5.13 (T3): two-step Ctrl+C — the 1st press arms (hint in
    // the footer), the 2nd (within <2s) exits. THE USER'S
    // MEASUREMENT: the "copy" Ctrl+C was leaving the TUI on the
    // first press
    ctrl_c_armed: bool,
    ctrl_c_when: Instant,
    // 5.13 (T3): the total drawn lines and the messages width of
    // the last frame (the keyboard selection and the copy need
    // them without recomputing the draw pipeline)
    total_disp: usize,
    w_disp: usize,
    // 5.75: per drawn line, the msg index when the line is an
    // ACCORDION's summary (the mouse's toggle map — rebuilt in the
    // draw; the block's 1st drawn line only)
    disp_block: Vec<Option<usize>>,
    // 5.13 (T4): the side status panel (F3 toggles; hidden on
    // narrow screens) + the current lines
    panel: bool,
    info: Vec<String>,
}

impl Tui {
    fn new() -> Self {
        Tui {
            msgs: Vec::new(),
            input: vec![String::new()],
            cur_line: 0,
            cur_col: 0,
            history: Vec::new(),
            hist: None,
            question: None,
            pending_input: None,
            thinking: None,
            back: 0,
            last_key: Instant::now(),
            focused: false,
            vis_rows: 20,
            status_msg: None,
            attached_img: None,
            sel: None,
            in_sel: None,
            in_anchor: None,
            in_down: None,
            start: 0,
            done: false,
            selection: None,
            in_stream: false,
            pending_rid: None,
            base: String::new(),
            queue: Vec::new(),
            todo: Vec::new(),
            ctrl_c_armed: false,
            ctrl_c_when: Instant::now(),
            total_disp: 0,
            w_disp: 80,
            disp_block: Vec::new(),
            panel: true,
            info: vec![crate::lang::ct("carregando").to_string()],
        }
    }

    /// 5.11 (S4/S10): a request from the conversation thread
    /// (extracted from the run loop to be testable). Two new
    /// behaviors:
    /// - a Line during the stream CLOSES the streaming message (the
    ///   partial text stays visible — the agent's narration while
    ///   working); the next delta creates the following message.
    ///   Without this the deltas would fall into the meta line
    ///   ([ferramenta: X])
    /// - End closes the TUI (5.10: the thread's End only exited the
    ///   inner while and the TUI stayed FROZEN after "sair" — only
    ///   Ctrl+C closed it)
    fn request(&mut self, p: Request) {
        match p {
            Request::Line(tone, s) => {
                self.in_stream = false;
                self.msg(tone, s);
            }
            Request::Thinking(s) => self.thinking = Some((s, Instant::now())),
            Request::StopThinking => self.thinking = None,
            // 5.10 (B): stream delta — appends to the streaming
            // message (created on the first one)
            Request::Delta(s) => {
                if !self.in_stream {
                    self.msgs.push(Msg {
                        tone: Tone::Body,
                        text: String::new(),
                        block: None,
                    });
                    self.back = 0;
                    self.in_stream = true;
                }
                if let Some(m) = self.msgs.last_mut() {
                    m.text.push_str(&s);
                }
            }
            // 5.10 (B): the stream's final text — replaces what was
            // streamed (authoritative: secrets resolved); with no
            // stream in progress, creates the message
            Request::DeltaEnd(s) => {
                if self.in_stream {
                    if let Some(m) = self.msgs.last_mut() {
                        m.text = s;
                    }
                } else {
                    self.msg(Tone::Body, s);
                }
                self.in_stream = false;
            }
            // 5.10 (B): the rid of the streaming ask (Esc = cancel)
            Request::Rid(r) => self.pending_rid = r,
            // 5.12 (P1.2): the plan changed — the block is
            // replaced wholesale (the tool sends the full list)
            Request::Todo(t) => self.todo = t,
            // 5.13 (T4): the status panel updated
            Request::Info(l) => self.info = l,
            // 5.13 (new session): the /novo — the area becomes
            // empty and the view returns to the end (the
            // confirmation arrives next, as a Line)
            Request::Clear => {
                self.msgs.clear();
                self.start = 0;
                self.back = 0;
                self.in_stream = false;
            }
            // the brain asks the user for the floor: the focus
            // returns to the prompt (design 5.3.3)
            Request::Input { dev } => {
                self.focused = false;
                // 5.16s: the queued lines are delivered FIRST —
                // the oldest one now; the brain asks again after
                // this ask and the rest follow in order (the same
                // session). Queue empty = the old behavior
                if let Some(l) = self.queue.first().cloned() {
                    self.queue.remove(0);
                    dev.send(Some(l)).ok();
                } else {
                    self.pending_input = Some(dev);
                }
            }
            Request::Question { label, dev } => {
                self.question = Some((label, dev));
                self.focused = false;
            }
            // 5.16m: the selection card is up — the view returns
            // to the end (the card is a fixed block, but the
            // conversation continues under it)
            Request::Select {
                title,
                body,
                options,
                dev,
                body_max,
            } => {
                self.selection = Some(Selection {
                    title,
                    body,
                    options,
                    cursor: 0,
                    dev,
                    body_max,
                });
                self.in_stream = false;
                self.back = 0;
            }
            // 5.75: the ACCORDION — like the meta's line, it CLOSES
            // the stream (the partial narration stays visible) and
            // the view returns to the end
            Request::Block {
                tone,
                summary,
                content,
            } => {
                self.in_stream = false;
                self.msgs.push(Msg {
                    tone,
                    text: summary,
                    block: Some(Block {
                        content,
                        collapsed: true,
                    }),
                });
                self.back = 0;
            }
            Request::End => self.done = true,
        }
    }

    fn msg(&mut self, tone: Tone, text: String) {
        self.msgs.push(Msg {
            tone,
            text,
            block: None,
        });
        self.back = 0; // a new message returns to the end
    }

    fn clear_input(&mut self) {
        self.input = vec![String::new()];
        self.cur_line = 0;
        self.cur_col = 0;
        self.hist = None;
    }

    /// build 5.3.1 (panic measured in the user's screenshot): the
    /// cursor can desync from the real line (the console delivers
    /// paste artifacts, e.g. \r as a visible-but-invisible char in
    /// the draw). Repair before use and log the desynced state —
    /// the TUI NEVER panics on input state; the log is the clue to
    /// catch the trigger if it comes back
    fn sanitize(&mut self) {
        if self.input.is_empty() {
            self.input = vec![String::new()];
            self.cur_line = 0;
            self.cur_col = 0;
            return;
        }
        if self.cur_line >= self.input.len() {
            eprintln!(
                "tui: cursor desynced (line {} of {} lines) — \
repaired; state: {input:?}",
                self.cur_line,
                self.input.len(),
                input = self.input
            );
            self.cur_line = self.input.len() - 1;
        }
        let max = self.input[self.cur_line].len();
        if self.cur_col > max {
            eprintln!(
                "tui: cursor desynced (column {} in line of \
{} bytes) — repaired; state: {input:?}",
                self.cur_col,
                max,
                input = self.input
            );
            self.cur_col = max;
        }
    }

    /// the input text as it goes to the brain (lines joined with
    /// \n; the trim only at the ends)
    fn input_text(&self) -> String {
        let t = self.input.join("\n");
        t.trim().to_string()
    }

    /// Enter: the text goes to the pending decision (if any) or to
    /// the brain's main input. build 5.7: if there is an ATTACHED
    /// image, it goes as its own line (in quotes) AFTER the text —
    /// the brain's detection extracts the path; the box, the
    /// history and the message shown to the user NEVER show the
    /// path (only the [img] placeholder; opencode concept)
    fn send(&mut self) {
        let line = self.input_text();
        self.clear_input();
        // the pending decision carries no image (the attachment
        // stays; the user can remove it with Esc or send next)
        // 5.13 (fix, MEASURED): an EMPTY Enter with a pending
        // question is NOT an answer — the user did not see the
        // prompt in the footer and the habitual Enter sent "",
        // which the client normalizes to "n" (refusal in 2s without
        // the user deciding anything). Only explicit text answers
        if self.question.is_some() && line.is_empty() {
            return;
        }
        if let Some((_, dev)) = self.question.take() {
            self.history.push(line.clone());
            self.msg(Tone::User, line.clone());
            dev.send(line).ok();
            return;
        }
        let img = self.attached_img.take();
        let to_send = match (&line, &img) {
            (_, Some(p)) if !line.is_empty() => format!("{line}\n\"{p}\""),
            (_, Some(p)) => format!("\"{p}\""),
            _ => line.clone(),
        };
        if !line.is_empty() {
            self.history.push(line.clone());
            self.msg(
                Tone::User,
                if img.is_some() {
                    format!("{line} [img]")
                } else {
                    line.clone()
                },
            );
        } else if img.is_some() {
            self.msg(Tone::User, "[img]".to_string());
        }
        if let Some(dev) = self.pending_input.take() {
            dev.send(Some(to_send)).ok();
        } else if !to_send.is_empty() {
            // 5.16s: the brain is busy (an ask in progress) — the
            // line is NOT lost: it goes to the queue and is
            // delivered at the brain's next pending_input (in
            // order, same session). The footer shows the count
            self.queue.push(to_send.clone());
            // 2026-12-20: also send it to the daemon's queue (POST
            // /v1/queue) so the daemon can read it and inject
            // corrections/hints into the prompt immediately
            let base = self.base.clone();
            let body = queue_body(&to_send);
            std::thread::spawn(move || {
                let _ = reqwest::blocking::Client::builder()
                    .timeout(Duration::from_secs(5))
                    .build()
                    .and_then(|c| {
                        c.post(format!("{base}/v1/queue"))
                            .body(body)
                            .send()
                    })
                    .ok();
            });
        }
    }

    /// Shift+Enter (or the Enter of a paste burst): a new logical
    /// line in the input
    fn new_line(&mut self) {
        self.input.insert(self.cur_line + 1, String::new());
        self.cur_line += 1;
        self.cur_col = 0;
        self.hist = None;
    }

    /// build 5.5: click in the input box (measured user feedback:
    /// only the arrows to position the cursor was too impractical).
    /// (row, col) in DRAWN coordinates of the box (col already
    /// discounts the "> " prompt); mapping = per drawn line
    /// (logical line, initial char, hidden leading spaces) — the
    /// same wrapping as the draw. Focuses the prompt and positions
    /// the cursor; clicking outside the box does nothing.
    /// 5.66: the drawn (row, col) of the box (col already discounts
    /// the "> " prompt) -> (logical line, CHAR offset). The same
    /// wrapping as the draw (the mapping comes from input_box)
    fn in_logical(
        &self,
        row: usize,
        col: usize,
        mapping: &[(usize, usize, usize)],
    ) -> Option<(usize, usize)> {
        let &(line, start, lead) = mapping.get(row)?;
        let max = self.input.get(line).map_or(0, |t| t.chars().count());
        Some((line, (start + lead + col).min(max)))
    }

    /// 5.66: place the cursor at a LOGICAL (line, char offset) —
    /// the byte conversion is the 5.66 fix (a click on a line with
    /// 'ç' used to panic: "byte index 110 is not a char boundary")
    fn in_place_cursor(&mut self, line: usize, char_off: usize) {
        if line >= self.input.len() {
            return;
        }
        let text = self.input[line].clone();
        let byte_idx = text
            .char_indices()
            .nth(char_off)
            .map(|(i, _)| i)
            .unwrap_or(text.len());
        self.focused = false;
        self.cur_line = line;
        self.cur_col = byte_idx;
        self.hist = None;
    }

    /// build 5.5: click in the input box (measured user feedback:
    /// only the arrows to position the cursor was too impractical).
    /// (row, col) in DRAWN coordinates of the box (col already
    /// discounts the "> " prompt); mapping = per drawn line
    /// (logical line, initial char, hidden leading spaces) — the
    /// same wrapping as the draw. Focuses the prompt and positions
    /// the cursor; clicking outside the box does nothing.
    fn click(&mut self, row: usize, col: usize, mapping: &[(usize, usize, usize)]) {
        if let Some((line, char_off)) = self.in_logical(row, col, mapping) {
            self.in_place_cursor(line, char_off);
        }
    }

    // ===== 5.66: the input selection (the user edits what they see) =====

    /// 5.66: clear the input selection (Esc / a single click /
    /// outside the box)
    fn in_clear_sel(&mut self) {
        self.in_sel = None;
        self.in_anchor = None;
        self.in_down = None;
    }

    /// 5.66: the drag extends the selection from the anchor to
    /// (line, char_off) — the order does not matter (the mask
    /// normalizes)
    fn in_drag_to(&mut self, line: usize, char_off: usize) {
        let Some((al, ac)) = self.in_anchor else {
            return;
        };
        if line >= self.input.len() {
            return;
        }
        let n = self.input[line].chars().count();
        self.in_sel = Some([al, ac, line, char_off.min(n)]);
    }

    /// 5.66: the double-click selects the word under the cursor
    /// (the cursor lands at the word's end)
    fn in_select_word(&mut self, line: usize, char_off: usize) {
        let Some(txt) = self.input.get(line) else {
            return;
        };
        let Some((s, e)) = word_bounds(txt, char_off) else {
            return;
        };
        self.in_anchor = Some((line, s));
        self.in_sel = Some([line, s, line, e]);
        self.in_place_cursor(line, e);
    }

    /// 5.66: replace the input selection with new_text ("" =
    /// delete). Selection in CHAR offsets; the cursor lands AFTER
    /// the replacement (where the next char goes); the selection
    /// dies
    fn in_replace(&mut self, new_text: &str) {
        let Some(s) = self.in_sel else {
            return;
        };
        let [la, ca, lb, cb] = normalize_in_sel(s);
        if la >= self.input.len() || lb >= self.input.len() {
            self.in_sel = None;
            return;
        }
        let to_bytes = |t: &str, c: usize| -> usize {
            let c = c.min(t.chars().count());
            t.char_indices().nth(c).map(|(i, _)| i).unwrap_or(t.len())
        };
        let bs = to_bytes(&self.input[la], ca);
        let be = to_bytes(&self.input[lb], cb);
        if la == lb {
            let mut l = self.input[la].clone();
            l.replace_range(bs..be, new_text);
            self.input[la] = l;
            self.cur_col = bs + new_text.len();
        } else {
            // the merged line: what was BEFORE the selection on the
            // first line + the replacement + what was AFTER it on
            // the last (the middle lines die — the selection covers
            // them whole)
            let keep_end = self.input[lb][be..].to_string();
            let keep_start = self.input[la][..bs].to_string();
            self.input.truncate(la + 1);
            self.input[la] = format!("{keep_start}{new_text}{keep_end}");
            self.cur_col = bs + new_text.len();
        }
        self.cur_line = la;
        self.in_sel = None;
        self.in_anchor = None;
        self.hist = None;
    }

    /// 5.66: copy the input selection to the clipboard (Ctrl+C /
    /// the same confirm as the messages' selection). The highlight
    /// stays (the user sees what was copied)
    fn in_copy_sel(&mut self) {
        let Some(s) = self.in_sel else {
            return;
        };
        let txt = in_sel_text(&self.input, s);
        if txt.trim().is_empty() {
            self.in_clear_sel();
            return;
        }
        match crate::clip::set_text(&txt) {
            Ok(()) => self.status_msg = Some((
                crate::lang::cf1("copiado_chars", txt.chars().count().to_string()),
                Instant::now(),
            )),
            Err(e) => {
                self.status_msg = Some((crate::lang::cf1("copiar_falhou", e.to_string()), Instant::now()));
            }
        }
    }

    /// 5.66: the cursor's CHAR offset in its line (cur_col is bytes;
    /// the selection lives in chars)
    fn in_char_off(&self) -> usize {
        self.input[self.cur_line][..self.cur_col].chars().count()
    }

    /// 5.66: Shift+arrow — extend the selection from the anchor to
    /// (line, char_off). `from` is the cursor position BEFORE the
    /// move (the arms capture it; the first Shift+arrow becomes the
    /// anchor). A mouse drag in progress keeps ITS anchor — the
    /// selection continues from where the mouse left it
    fn in_extend(&mut self, from: (usize, usize), line: usize, char_off: usize) {
        if line >= self.input.len() {
            return;
        }
        let n = self.input[line].chars().count();
        let char_off = char_off.min(n);
        let (al, ac) = match self.in_anchor {
            Some(a) => a,
            None => {
                self.in_anchor = Some(from);
                from
            }
        };
        self.in_sel = Some([al, ac, line, char_off]);
    }

    /// 5.66: the plain Left move (extracted so the Shift+Left arm
    /// reuses it and moves + extends in one gesture)
    fn in_left(&mut self) {
        if self.cur_col > 0 {
            let start = self.input[self.cur_line][..self.cur_col]
                .char_indices()
                .next_back()
                .map(|(i, _)| i)
                .unwrap_or(0);
            self.cur_col = start;
        } else if self.cur_line > 0 {
            self.cur_line -= 1;
            self.cur_col = self.input[self.cur_line].len();
        }
    }

    /// 5.66: the plain Right move (same as in_left)
    fn in_right(&mut self) {
        let line = &self.input[self.cur_line];
        if self.cur_col < line.len() {
            let next = line[self.cur_col..]
                .char_indices()
                .next()
                .map(|(_, c)| c.len_utf8())
                .unwrap_or(1);
            self.cur_col += next;
        } else if self.cur_line + 1 < self.input.len() {
            self.cur_line += 1;
            self.cur_col = 0;
        }
    }

    /// 5.66: Ctrl+arrow — jump to the previous/next word edge (the
    /// word = a run of alphanumeric + '_')
    fn in_word_move(&mut self, forward: bool) {
        let line = self.input[self.cur_line].clone();
        let chars: Vec<char> = line.chars().collect();
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let c = line[..self.cur_col].chars().count();
        let n = chars.len();
        let target = if forward {
            if c < n && is_word(chars[c]) {
                word_bounds(&line, c).map_or(c + 1, |(_, e)| e)
            } else if c < n {
                c + 1
            } else {
                c
            }
        } else if c > 0 && is_word(chars[c - 1]) {
            word_bounds(&line, c - 1).map_or(c - 1, |(s, _)| s)
        } else if c > 0 {
            c - 1
        } else {
            c
        };
        self.cur_col = line
            .char_indices()
            .nth(target)
            .map(|(i, _)| i)
            .unwrap_or(line.len());
    }

    /// 5.66: Ctrl+Backspace/Delete — delete the word before/after
    /// the cursor (a word that CONTAINS the cursor dies whole, the
    /// editor's standard)
    fn in_word_delete(&mut self, forward: bool) {
        let line = self.input[self.cur_line].clone();
        let chars: Vec<char> = line.chars().collect();
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let c = line[..self.cur_col].chars().count();
        let n = chars.len();
        let (s, e) = if forward {
            if c < n && is_word(chars[c]) {
                // inside the word: from the cursor to its end
                word_bounds(&line, c).map_or((c, c + 1), |(_, e)| (c, e))
            } else {
                // skip the non-word run, then the next word
                let mut e = c;
                while e < n && !is_word(chars[e]) {
                    e += 1;
                }
                if e < n {
                    word_bounds(&line, e).map_or((c, c), |(_, e2)| (c, e2))
                } else {
                    (c, c)
                }
            }
        } else if c > 0 && is_word(chars[c - 1]) {
            // the whole word containing the cursor (or its end)
            word_bounds(&line, c - 1).unwrap_or((c - 1, c))
        } else {
            // the non-word run before the cursor
            let mut s = c;
            while s > 0 && !is_word(chars[s - 1]) {
                s -= 1;
            }
            (s, c)
        };
        if e <= s {
            return;
        }
        let to_bytes = |t: &str, ch: usize| -> usize {
            t.char_indices().nth(ch.min(t.chars().count())).map(|(i, _)| i).unwrap_or(t.len())
        };
        let bs = to_bytes(&line, s);
        let be = to_bytes(&line, e);
        let mut l = line;
        l.replace_range(bs..be, "");
        self.input[self.cur_line] = l;
        self.cur_col = bs;
        self.hist = None;
    }

    /// build 5.9: end of the drag — extract the selected text (the
    /// DRAWN LINES, the same pipeline as the draw: the user copies
    /// what they SAW, line breaks included) and copy it to the
    /// clipboard (the native FFI in clip.rs). The selection stays
    /// highlighted (the user sees what was copied); the footer
    /// confirms. Fail-soft: on error, the status message says so
    fn copy_selection(&mut self, s: [usize; 4], w: usize) {
        let lines = displayed_lines(&self.msgs, w);
        let txt = selection_text(&lines, s[0], s[1], s[2], s[3]);
        self.sel = Some(s); // keep the highlight
        if txt.trim().is_empty() {
            self.sel = None;
            return;
        }
        match crate::clip::set_text(&txt) {
            Ok(()) => self.status_msg = Some((
                crate::lang::cf1("copiado_chars", txt.chars().count().to_string()),
                Instant::now(),
            )),
            Err(e) => self.status_msg = Some((crate::lang::cf1("copiar_falhou", e.to_string()), Instant::now())),
        }
    }

    /// build 5.5/5.6.1: read the clipboard via a PowerShell file.
    /// The clipboard can only be read in an STA process (the
    /// console is MTA): PowerShell -Sta. MEASURED: the command has
    /// to run via a FILE (-File) — with -Command, CreateProcess
    /// re-quotes the argument and the
    /// [System.Windows.Forms.Clipboard] type does not resolve;
    /// Add-Type is also mandatory (the host does not pre-load
    /// WinForms). Image = save the bitmap as PNG at the dest.
    /// 5.13 (fix, MEASURED by the user: "it would not let me paste
    /// the image"): a copied image FILE (Explorer) has no bitmap
    /// in the clipboard (GetImage() = null) — now taken from the
    /// file list, copied to the dest with the original extension
    /// (the daemon's mime comes from the extension); the result
    /// says what there was (Image/Text/Nothing).
    fn read_clipboard(&self, dest: &std::path::Path) -> Pasted {
        let script = dest.parent().unwrap().join("clip.ps1");
        let ps = "param([string]$destino)\r\n\
try {\r\n\
  Add-Type -AssemblyName System.Windows.Forms\r\n\
  $i = [System.Windows.Forms.Clipboard]::GetImage()\r\n\
  if ($null -ne $i) {\r\n\
    $i.Save($destino, [System.Drawing.Imaging.ImageFormat]::Png)\r\n\
    'IMG'\r\n\
    exit 0\r\n\
  }\r\n\
} catch {}\r\n\
try {\r\n\
  Add-Type -AssemblyName System.Windows.Forms\r\n\
  if ([System.Windows.Forms.Clipboard]::ContainsFileDropList()) {\r\n\
    $f = [System.Windows.Forms.Clipboard]::GetFileDropList()\r\n\
    if ($f.Count -eq 1) {\r\n\
      $p = $f[0]\r\n\
      $e = [System.IO.Path]::GetExtension($p)\r\n\
      if ($e -like '*.png' -or $e -like '*.jpg' -or $e -like '*.jpeg' -or $e -like '*.gif' -or $e -like '*.webp' -or $e -like '*.bmp') {\r\n\
        $t = [System.IO.Path]::ChangeExtension($destino, $e)\r\n\
        Copy-Item $p $t -Force\r\n\
        \"ARQ $t\"\r\n\
        exit 0\r\n\
      }\r\n\
    }\r\n\
  }\r\n\
} catch {}\r\n\
try {\r\n\
  Add-Type -AssemblyName System.Windows.Forms\r\n\
  $t = [System.Windows.Forms.Clipboard]::GetText()\r\n\
  if (-not [string]::IsNullOrEmpty($t)) { 'TXT'; exit 0 }\r\n\
} catch {}\r\n\
'NADA'\r\n\
exit 1\r\n";
        if std::fs::write(&script, ps).is_err() {
            return Pasted::Nothing;
        }
        let output = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Sta",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                script.to_string_lossy().as_ref(),
                dest.to_string_lossy().as_ref(),
            ])
            .output()
            .ok()
            .and_then(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .trim()
                    .to_string()
                    .into()
            })
            .unwrap_or_default();
        interpret_pasted(&output, dest)
    }

    /// build 5.5/5.6.1/5.7: paste from the clipboard. If there is
    /// an IMAGE, save it to a temp PNG and ATTACH it (build 5.7,
    /// opencode concept): the attachment is an `[img]` placeholder
    /// in the box — the path NEVER appears in the input (the user
    /// should not see the temp detail); it goes with the message on
    /// Enter as its own line (the brain's detection handles the
    /// rest). One attachment at a time (pasting another replaces
    /// it). With the flag `text_via_terminal=true` (Ctrl+V), the
    /// Text case does nothing: the terminal already delivers the
    /// pasted text as keys (the burst), and reading it too would
    /// duplicate. No image (F8) = hint in the footer.
    fn paste_clipboard(&mut self, text_via_terminal: bool) {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join("nous");
        let _ = std::fs::create_dir_all(&dir);
        let dest = dir.join(format!("clip-{ts}.png"));
        match self.read_clipboard(&dest) {
            Pasted::Image(p) => {
                self.attached_img = Some(p);
                self.status_msg = Some((
                    crate::lang::ct("img_anexada").to_string(),
                    Instant::now(),
                ));
            }
            Pasted::Text if text_via_terminal => {}
            _ => {
                self.status_msg = Some((
                    crate::lang::ct("clip_sem_img").to_string(),
                    Instant::now(),
                ));
            }
        }
    }

    fn key(&mut self, k: KeyEvent) {
        // MEASURED (user's screenshot): on Windows crossterm
        // delivers the key TWICE (Press and Release in the kind
        // field); handling both events duplicated every character
        // ("ola" -> "oolláa"). Only Press/Repeat insert
        if k.kind == KeyEventKind::Release {
            return;
        }
        // build 5.3.1: before any operation, the cursor state must
        // be valid (repair + log if it is not)
        self.sanitize();
        // 5.16m: while the selection card is up, the keys go to
        // the card (the OpenCode style: arrows + enter + esc +
        // digits). The prompt is not touched by accident; Ctrl+C
        // stays the exit (its arm comes first in the match below)
        let ctrl_c = k.code == KeyCode::Char('c')
            && k.modifiers.contains(KeyModifiers::CONTROL);
        if self.selection.is_some() && !ctrl_c {
            self.last_key = Instant::now();
            self.selection_key(&k);
            return;
        }
        // build 5.3: the Enter of a BURST (paste) does not send —
        // it becomes a new line. MEASURED: the Windows console
        // delivers the pasted text as hundreds of KEY_EVENTs in
        // milliseconds (line breaks as VK_RETURN); a human Enter
        // always comes >30ms after the previous key
        let now = Instant::now();
        let burst = now.duration_since(self.last_key) < Duration::from_millis(30);
        self.last_key = now;
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        match k.code {
            // 5.13 (T3): Ctrl+C is NO LONGER the exit — MEASURED
            // by the user: he uses it to copy and it was leaving
            // the TUI. With a selection: copies. Without: the 1st
            // press arms (hint in the footer), the 2nd (within
            // <2s) exits
            KeyCode::Char('c') if ctrl => {
                if let Some(s) = self.sel {
                    self.copy_selection(s, self.w_disp);
                } else if self.in_sel.is_some() {
                    // 5.66: the input selection copies too
                    self.in_copy_sel();
                } else if self.ctrl_c_armed
                    && now.duration_since(self.ctrl_c_when) < Duration::from_secs(2)
                {
                    self.done = true;
                } else {
                    self.ctrl_c_armed = true;
                    self.ctrl_c_when = now;
                    self.status_msg = Some((
                        crate::lang::ct("ctrlc_sair").to_string(),
                        now,
                    ));
                }
            }
            // 5.66: the classic editor shortcuts (the user's ask:
            // edit the question as fluently as in opencode)
            KeyCode::Char('a') if ctrl => {
                self.cur_col = 0;
                self.in_clear_sel();
            }
            KeyCode::Char('e') if ctrl => {
                self.cur_col = self.input[self.cur_line].len();
                self.in_clear_sel();
            }
            KeyCode::Char('x') if ctrl => {
                // cut = copy + delete
                if let Some(s) = self.in_sel {
                    let txt = in_sel_text(&self.input, s);
                    if !txt.trim().is_empty() {
                        let _ = crate::clip::set_text(&txt);
                    }
                    self.in_replace("");
                }
            }
            // 5.13 (T4): F3 toggles the status panel
            KeyCode::F(3) => {
                self.panel = !self.panel;
                self.status_msg = Some((
                    if self.panel {
                        crate::lang::ct("painel_ligado")
                    } else {
                        crate::lang::ct("painel_desligado")
                    }
                    .to_string(),
                    now,
                ));
            }
            // build 5.5: F8 pastes the IMAGE from the clipboard
            KeyCode::F(8) => self.paste_clipboard(false),
            // build 5.6.1: Ctrl+V with a screenshot in the
            // clipboard pastes the IMAGE (the terminal only
            // delivers text; the bitmap the TUI takes from the
            // clipboard). With text, it does nothing: the terminal
            // delivers the text as keys (the burst).
            // 5.13 (fix, MEASURED by the user): Windows Terminal
            // by default RESERVES Ctrl+V for its own paste — with
            // an image in the clipboard there is no text to inject
            // and the key is swallowed (the event never reaches
            // here). That is why the image is pasted via RIGHT
            // CLICK or F8 (the hints say so); this branch is only
            // effective in terminals that deliver the Ctrl+V
            KeyCode::Char('v') if ctrl => self.paste_clipboard(true),
            // build 5.3.3: TAB toggles the focus (user design):
            // prompt <-> answer. In the prompt the arrows are the
            // history; in the answer, the line-by-line scroll
            // 5.17.6 (fix, MEASURED by the user: the pasted payment
            // plan arrived torn — alternating cells missing): the
            // Windows console delivers the TABS of a pasted table
            // as Tab keys, and every one of them TOGGLED THE FOCUS:
            // the cells went alternately to the prompt and to the
            // answer (which drops them), and the line breaks that
            // landed with the focus on the answer were lost too. A
            // Tab inside a burst is the table's column separator:
            // it becomes a space (the cells stay separated for the
            // brain) and the mode never changes. A human Tab
            // (isolated, no burst) keeps the toggle
            KeyCode::Tab => {
                if burst {
                    let mut l = self.input[self.cur_line].clone();
                    l.insert(self.cur_col, ' ');
                    self.input[self.cur_line] = l;
                    self.cur_col += 1;
                    self.hist = None;
                } else {
                    self.focused = !self.focused;
                }
            }
            _ if self.focused => self.response_key(&k, burst),
            KeyCode::Enter => {
                if k.modifiers.contains(KeyModifiers::SHIFT) || burst {
                    self.new_line();
                } else {
                    self.send();
                }
            }
            // 5.66: Ctrl+Backspace deletes the whole word before
            // the cursor
            KeyCode::Backspace if ctrl => self.in_word_delete(false),
            KeyCode::Backspace => {
                // 5.66: erasing with a selection REMOVES it (the
                // selection dies)
                if self.in_sel.is_some() {
                    self.in_replace("");
                } else if self.cur_col > 0 {
                    let line = self.input[self.cur_line].clone();
                    let start = line[..self.cur_col]
                        .char_indices()
                        .next_back()
                        .map(|(i, _)| i)
                        .unwrap_or(0);
                    let mut l = line;
                    l.replace_range(start..self.cur_col, "");
                    self.input[self.cur_line] = l;
                    self.cur_col = start;
                    self.hist = None;
                } else if self.cur_line > 0 {
                    // join the previous line (removes the \n)
                    let current = self.input.remove(self.cur_line);
                    let prev = self.cur_line - 1;
                    let prev_len = self.input[prev].len();
                    self.input[prev].push_str(&current);
                    self.cur_line = prev;
                    self.cur_col = prev_len;
                    self.hist = None;
                }
            }
            KeyCode::Char(c) => {
                // build 5.3.1: \r as a char is a paste artifact of
                // some terminals (invisible in the draw but counts
                // in the offsets) — discarded; \n as a char is the
                // line break of other terminals (incl. paste on
                // Linux) — becomes a logical line, never literal
                if c == '\r' {
                    return;
                }
                if c == '\n' {
                    self.new_line();
                    return;
                }
                // 5.66: typing with a selection REPLACES it
                if self.in_sel.is_some() {
                    self.in_replace(&c.to_string());
                } else {
                    let mut l = self.input[self.cur_line].clone();
                    l.insert(self.cur_col, c);
                    self.input[self.cur_line] = l;
                    self.cur_col += c.len_utf8();
                    self.hist = None;
                }
            }
            // 5.66: Ctrl+Delete deletes the whole word after the
            // cursor
            KeyCode::Delete if ctrl => self.in_word_delete(true),
            KeyCode::Delete => {
                // 5.66: deleting with a selection REMOVES it
                if self.in_sel.is_some() {
                    self.in_replace("");
                } else if self.cur_col < self.input[self.cur_line].len() {
                    let line = self.input[self.cur_line].clone();
                    let len = line[self.cur_col..]
                        .chars()
                        .next()
                        .map(|c| c.len_utf8())
                        .unwrap_or(1);
                    let mut l = line;
                    l.replace_range(self.cur_col..self.cur_col + len, "");
                    self.input[self.cur_line] = l;
                    self.hist = None;
                } else if self.cur_line + 1 < self.input.len() {
                    let next = self.input.remove(self.cur_line + 1);
                    self.input[self.cur_line].push_str(&next);
                    self.hist = None;
                }
            }
            // 5.66: the keyboard selection (Shift+arrow) — the
            // editor's standard for the keyboard-only user. The
            // Shift+Ctrl+arrow extends WORD by word. A plain arrow
            // with a selection CLEARS it (the cursor keeps moving)
            KeyCode::Left if ctrl && shift => {
                let from = (self.cur_line, self.in_char_off());
                self.in_word_move(false);
                self.in_extend(from, self.cur_line, self.in_char_off());
            }
            KeyCode::Right if ctrl && shift => {
                let from = (self.cur_line, self.in_char_off());
                self.in_word_move(true);
                self.in_extend(from, self.cur_line, self.in_char_off());
            }
            // 5.66: Ctrl+arrow jumps word by word (the editor's
            // standard; long questions are the norm here)
            KeyCode::Left if ctrl => {
                self.in_clear_sel();
                self.in_word_move(false);
            }
            KeyCode::Right if ctrl => {
                self.in_clear_sel();
                self.in_word_move(true);
            }
            KeyCode::Left if shift => {
                let from = (self.cur_line, self.in_char_off());
                self.in_left();
                self.in_extend(from, self.cur_line, self.in_char_off());
            }
            KeyCode::Right if shift => {
                let from = (self.cur_line, self.in_char_off());
                self.in_right();
                self.in_extend(from, self.cur_line, self.in_char_off());
            }
            KeyCode::Left => {
                self.in_clear_sel();
                self.in_left();
            }
            KeyCode::Right => {
                self.in_clear_sel();
                self.in_right();
            }
            KeyCode::Home if shift => {
                let from = (self.cur_line, self.in_char_off());
                self.cur_col = 0;
                self.in_extend(from, self.cur_line, 0);
            }
            KeyCode::End if shift => {
                let from = (self.cur_line, self.in_char_off());
                self.cur_col = self.input[self.cur_line].len();
                self.in_extend(from, self.cur_line, self.in_char_off());
            }
            KeyCode::Home => {
                self.in_clear_sel();
                self.cur_col = 0;
            }
            KeyCode::End => {
                self.in_clear_sel();
                self.cur_col = self.input[self.cur_line].len();
            }
            KeyCode::Esc => {
                // 5.66: Esc first drops the INPUT selection (the
                // least destructive thing on screen)
                if self.in_sel.is_some() {
                    self.in_clear_sel();
                    return;
                }
                // 5.10 (B): is there a streaming ask? Esc CANCELS
                // it in the daemon (/v1/cancel; the brain receives
                // the end and shows it). Fire-and-forget on a
                // thread: the key NEVER blocks on the network
                if let Some(rid) = self.pending_rid.take() {
                    let base = self.base.clone();
                    std::thread::spawn(move || {
                        let _ = reqwest::blocking::Client::builder()
                            .timeout(Duration::from_secs(5))
                            .build()
                            .and_then(|c| {
                                c.post(format!("{base}/v1/cancel"))
                                    .body(format!("{{\"rid\":\"{rid}\"}}"))
                                    .send()
                            })
                            .ok();
                    });
                    self.status_msg = Some((
                        crate::lang::ct("a_cancelar").to_string(),
                        Instant::now(),
                    ));
                    return;
                }
                // build 5.7: Esc first removes the pending
                // attachment (opencode concept: Esc cancels the
                // paste/attachment); without an attachment, it
                // clears the input as before
                if self.attached_img.take().is_some() {
                    self.status_msg = Some((
                        crate::lang::ct("anexo_removido").to_string(),
                        Instant::now(),
                    ));
                    return;
                }
                self.input = vec![String::new()];
                self.cur_line = 0;
                self.cur_col = 0;
            }
            KeyCode::Up if ctrl => {
                if self.cur_line > 0 {
                    self.cur_line -= 1;
                    // 5.66: clamp to a CHAR boundary (a plain min can
                    // land mid multi-byte char — the next slice panics)
                    self.cur_col =
                        boundary_at_most(&self.input[self.cur_line], self.cur_col);
                }
            }
            KeyCode::Down if ctrl => {
                if self.cur_line + 1 < self.input.len() {
                    self.cur_line += 1;
                    // 5.66: clamp to a CHAR boundary (same as Up)
                    self.cur_col =
                        boundary_at_most(&self.input[self.cur_line], self.cur_col);
                }
            }
            // the history REPLACES the input — a stale selection
            // would point at text that is no longer there
            KeyCode::Up => {
                self.in_clear_sel();
                self.hist_prev();
            }
            KeyCode::Down => {
                self.in_clear_sel();
                self.hist_next();
            }
            // build 5.3.3: in the prompt there is no scroll (the
            // user proposed the focus: tab goes to the answer, and
            // that is where the scrolling happens)
            _ => {}
        }
    }

    /// 5.16m: a key on the selection card (the OpenCode style).
    /// Up/Down move the cursor (wrapping); Enter confirms; Esc
    /// cancels; a digit (1..n) picks directly. Nothing else does
    /// anything (the card is a decision, not a text field)
    fn selection_key(&mut self, k: &KeyEvent) {
        let n = self.selection.as_ref().map_or(0, |s| s.options.len());
        let c = self.selection.as_ref().map_or(0, |s| s.cursor);
        let (move_cursor, answer) = match k.code {
            KeyCode::Up if n > 0 => (Some((c + n - 1) % n), None),
            KeyCode::Down if n > 0 => (Some((c + 1) % n), None),
            KeyCode::Enter if n > 0 => (None, Some(Some(c))),
            KeyCode::Esc => (None, Some(None)),
            KeyCode::Char(ch) if ch.is_ascii_digit() => {
                let i = ch as usize - '1' as usize;
                if i < n {
                    (None, Some(Some(i)))
                } else {
                    (None, None)
                }
            }
            _ => (None, None),
        };
        if let Some(i) = move_cursor {
            if let Some(s) = self.selection.as_mut() {
                s.cursor = i;
            }
        }
        if let Some(a) = answer {
            self.select_answer(a);
        }
    }

    /// 5.16m: the card got its answer — the choice (or the
    /// "canceled" line) goes to the conversation as the user's
    /// message (the decision is visible in the history) and the
    /// brain is unblocked. The order matters: the message first
    /// (the brain's follow-up lines must come after it)
    fn select_answer(&mut self, idx: Option<usize>) {
        let Some(sel) = self.selection.take() else {
            return;
        };
        let label = match idx.and_then(|i| sel.options.get(i)) {
            Some(o) => o.clone(),
            None => crate::lang::ct("select_cancelado").to_string(),
        };
        self.msg(Tone::User, label);
        sel.dev.send(idx).ok();
    }

    /// build 5.3.3 (user design): the focus is on the ANSWER.
    /// PgUp/PgDn = page by page; Up/Down = line by line;
    /// Home/End = to the start/end of the conversation; Esc = back
    /// to the prompt. Any other key does nothing (the prompt is
    /// not touched by accident while reading the answer)
    fn response_key(&mut self, k: &KeyEvent, burst: bool) {
        let page = (self.vis_rows / 2).max(5);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        match k.code {
            // 5.13 (T3): Shift+arrows = SELECT with the keyboard
            // (MEASURED by the user: to copy a lot of text, the
            // selection died at the end of the page and the
            // Shift+arrow did not follow). The auto-scroll takes
            // the end of the selection back to the end of the
            // conversation; Ctrl+C copies
            KeyCode::Down if shift => self.sel_key(1, 1),
            KeyCode::Up if shift => self.sel_key(-1, 1),
            KeyCode::PageDown if shift => self.sel_key(1, page),
            KeyCode::PageUp if shift => self.sel_key(-1, page),
            KeyCode::End if shift => self.sel_key_end(true),
            KeyCode::Home if shift => self.sel_key_end(false),
            KeyCode::PageUp => self.back = self.back.saturating_add(page),
            KeyCode::PageDown => self.back = self.back.saturating_sub(page),
            KeyCode::Up => self.back = self.back.saturating_add(1),
            KeyCode::Down => self.back = self.back.saturating_sub(1),
            // the large value is clamped in the draw to total-vis
            KeyCode::Home => self.back = self.back.saturating_add(1_000_000),
            KeyCode::End => self.back = 0,
            KeyCode::Esc => {
                // 5.13 (T3): the 1st Esc clears the selection (the
                // user is reading; leaving the focus is already the
                // 2nd Esc)
                if self.sel.take().is_some() {
                    return;
                }
                self.focused = false;
            }
            // 5.75: 'e' (expand) toggles the LAST accordion block —
            // the keyboard twin of the click (the click serves any
            // block). A burst (a paste) must not toggle: the keys
            // of the pasted text are not the user's intent
            KeyCode::Char('e') if !burst => {
                if let Some(m) = self.msgs.iter_mut().rev().find(|m| m.block.is_some()) {
                    if let Some(b) = m.block.as_mut() {
                        b.collapsed = !b.collapsed;
                    }
                }
            }
            _ => {}
        }
    }

    /// 5.13 (T3): the selection tip moves (the math is the pure
    /// function sel_move; here I only apply it)
    fn sel_key(&mut self, step: i32, page: usize) {
        let (sel, back) = sel_move(
            self.sel,
            self.start,
            self.vis_rows,
            self.total_disp,
            self.back,
            step,
            page,
        );
        self.sel = sel;
        self.back = back;
    }

    /// 5.13 (T3): Shift+End/Home — the tip goes to the end/start
    /// of the conversation (the auto-scroll too)
    fn sel_key_end(&mut self, to_end: bool) {
        let total = self.total_disp.max(1);
        let (sel, back) = match self.sel {
            None => {
                // no selection: anchor on the 1st visible line and
                // extend to the destination
                let r = if to_end { total - 1 } else { self.start };
                (Some([self.start, 0, r, 0]), if to_end { 0 } else { self.back })
            }
            Some(s) => {
                let r = if to_end { total - 1 } else { s[0] };
                let back = if to_end {
                    0
                } else if r < self.start {
                    (total.saturating_sub(self.vis_rows)).saturating_sub(r)
                } else {
                    self.back
                };
                (Some([s[0], s[1], r, s[3]]), back)
            }
        };
        self.sel = sel;
        self.back = back;
    }

    /// load a history entry into the box (the joined text becomes
    /// lines again at the \n)
    fn load_history(&mut self, i: usize) {
        self.input = self.history[i]
            .split('\n')
            .map(|s| s.to_string())
            .collect();
        self.cur_line = self.input.len() - 1;
        self.cur_col = self.input[self.cur_line].len();
    }

    fn hist_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let n = self.history.len();
        let i = match self.hist {
            Some(i) if i > 0 => i - 1,
            Some(_) => 0,
            None => n - 1,
        };
        self.hist = Some(i);
        self.load_history(i);
    }

    fn hist_next(&mut self) {
        if let Some(i) = self.hist {
            if i == 0 {
                self.hist = None;
                self.input = vec![String::new()];
                self.cur_line = 0;
                self.cur_col = 0;
            } else {
                self.hist = Some(i - 1);
                self.load_history(i - 1);
            }
        }
    }
}

fn style_for(tone: Tone) -> Style {
    match tone {
        Tone::Title => Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
        Tone::Meta => Style::default().add_modifier(Modifier::DIM),
        Tone::Memory => Style::default().fg(Color::Blue),
        Tone::Guard => Style::default().fg(Color::Yellow),
        Tone::Review => Style::default().fg(Color::Magenta),
        Tone::Ok => Style::default().fg(Color::Green),
        Tone::Warning => Style::default().fg(Color::Yellow),
        Tone::Error => Style::default().fg(Color::Red),
        Tone::Output => Style::default().add_modifier(Modifier::DIM),
        // the diff has its own look in the draw (color per line)
        Tone::Diff => Style::default().add_modifier(Modifier::DIM),
        Tone::User | Tone::Body => Style::default(),
    }
}

/// build 5: the minimal, deterministic markdown of the answers —
/// only what models actually write: headings, **bold**,
/// `inline code` and ``` blocks (with the language). Pure
// function: testable without a terminal.
/// the table's budget (the chat's content width, minus the 2-char
/// "nous: " prefix; the screen's width is unknown here, so a
/// conservative constant keeps every table line on one drawn row —
/// the draw's wrap never splits a table)
const TABLE_MAX_W: usize = 62;
const TABLE_PAD: usize = 2;

/// is this a markdown table row (a line with at least two pipes, the
/// GFM form: "| a | b |")?
fn is_table_row(s: &str) -> bool {
    let t = s.trim();
    t.starts_with('|')
        && t.ends_with('|')
        && t[1..].chars().filter(|&c| c == '|').count() >= 1
}

/// is this a table separator (the GFM divider: "|---|---|", with
/// optional colons)? Each cell (between the pipes) is only dashes,
/// colons and spaces, and at least one dash is present
fn is_table_sep(s: &str) -> bool {
    let t = s.trim();
    if !(t.starts_with('|') && t.ends_with('|') && t.len() >= 4) {
        return false;
    }
    let cells: Vec<&str> = t.split('|').skip(1).collect();
    // the trailing empty cell (the final '|') is dropped
    let cells = &cells[..cells.len().saturating_sub(1)];
    cells.iter().all(|c| {
        let c = c.trim();
        !c.is_empty()
            && c.chars().all(|ch| ch == '-' || ch == ':' || ch == ' ')
    }) && cells.iter().any(|c| c.contains('-'))
}

/// a table cell: the inner text, trimmed
fn table_cell(s: &str) -> &str {
    s.trim().trim_matches('|').trim()
}

/// render a GFM table (the header + the separator + the rows) to
/// aligned `Line`s. The column widths are the max cell width per
/// column, capped so the whole table fits in TABLE_MAX_W (a too-wide
/// cell is ellipsized). Pure: testable without a terminal
fn render_table(header: &str, rows: &[String]) -> Vec<Line<'static>> {
    // the header's cells (the columns; the leading '|' is skipped, the
    // trailing empty cell of the final '|' is dropped)
    let h: Vec<String> = header
        .split('|')
        .skip(1)
        .map(|c| table_cell(c).to_string())
        .filter(|c| !c.is_empty() || header.ends_with('|'))
        .collect();
    let ncols = h.len();
    if ncols == 0 {
        return Vec::new();
    }
    // every row (the header + the data's rows) as cells, padded/
    // truncated to the header's column count
    let mut all: Vec<Vec<String>> = Vec::new();
    for r in std::iter::once(header.to_string()).chain(rows.iter().cloned()) {
        let v: Vec<String> = r
            .split('|')
            .skip(1)
            .map(|c| table_cell(c).to_string())
            .collect();
        let mut v = v;
        if v.len() < ncols {
            v.resize(ncols, String::new());
        } else {
            v.truncate(ncols);
        }
        all.push(v);
    }
    // the column widths: the max cell width per column, with a floor
    // of 3 (an empty column still shows a cell)
    let mut widths: Vec<usize> = vec![0; ncols];
    for r in &all {
        for (i, c) in r.iter().enumerate() {
            widths[i] = widths[i].max(c.chars().count());
        }
    }
    for w in widths.iter_mut() {
        *w = (*w).max(3);
    }
    // cap the total to the budget: shrink the widest columns by 1
    // each round until it fits (a column never goes below 3)
    let overhead = TABLE_PAD * (ncols + 1); // the pipes + the pads
    while widths.iter().sum::<usize>() + overhead > TABLE_MAX_W {
        let max = widths.iter().copied().max().unwrap_or(0);
        if max <= 3 {
            break;
        }
        for w in widths.iter_mut() {
            if *w == max {
                *w = max - 1;
            }
        }
    }
    // render each row: the cells padded to the column width, joined by
    // the pad, framed by pipes. The header (row 0) is bold; a dim
    // separator line sits under it
    let mut out: Vec<Line<'static>> = Vec::new();
    for (ri, r) in all.iter().enumerate() {
        let mut parts: Vec<String> = Vec::new();
        for (ci, cell) in r.iter().enumerate() {
            let w = widths[ci];
            let s: Vec<char> = cell.chars().collect();
            let disp: String = if s.len() > w {
                // too wide for the column: ellipsize (the draw's wrap
                // never splits a table because the whole row fits in
                // TABLE_MAX_W)
                let truncated: String = s.iter().take(w - 1).collect();
                format!("{truncated}…")
            } else {
                s.into_iter().collect()
            };
            let pad = w - disp.chars().count();
            parts.push(format!("{disp}{:pad$}", ""));
        }
        if ri == 1 {
            // the first data row: a dim separator under the header
            let sep: Vec<String> = parts
                .iter()
                .map(|p| "-".repeat(p.chars().count()))
                .collect();
            out.push(Line::from(Span::styled(
                format!("|{}|", sep.join(&" ".repeat(TABLE_PAD))),
                Style::default().add_modifier(Modifier::DIM),
            )));
        }
        let st = if ri == 0 {
            Style::default().add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        out.push(Line::from(Span::styled(
            format!("|{}|", parts.join(&" ".repeat(TABLE_PAD))),
            st,
        )));
    }
    out
}

fn render_markdown(text: &str) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut in_code = false;
    let mut table: Option<(String, Vec<String>)> = None; // (header, rows)
    let mut line_iter = text.lines().peekable();
    while let Some(line) = line_iter.next() {
        let t = line.trim_end();
        // a table row (outside code): collect the header + separator +
        // rows; when the table ends, flush it as aligned lines
        if !in_code && is_table_row(t) {
            // the next line is the separator (the GFM form): this is the
            // header
            if let Some(next) = line_iter.peek() {
                if is_table_sep(next) {
                    table = Some((t.to_string(), Vec::new()));
                    line_iter.next(); // consume the separator
                    // the data's rows
                    while let Some(r) = line_iter.peek() {
                        if !is_table_row(r) {
                            break;
                        }
                        if let Some(h) = table.as_mut() {
                            h.1.push(r.to_string());
                        }
                        line_iter.next();
                    }
                    if let Some((h, rows)) = table.take() {
                        out.extend(render_table(&h, &rows));
                    }
                    continue;
                }
            }
            // a single pipe line with no separator: treat as plain text
            out.push(Line::from(inline(t)));
            continue;
        }
        if let Some(rest) = t.strip_prefix("```") {
            // a code fence closes an open table (flush it)
            if table.is_some() {
                if let Some((h, rows)) = table.take() {
                    out.extend(render_table(&h, &rows));
                }
            }
            if in_code {
                in_code = false;
            } else {
                in_code = true;
                let lang = rest.trim();
                if !lang.is_empty() {
                    out.push(Line::from(Span::styled(
                        format!("[{lang}]"),
                        Style::default().add_modifier(Modifier::DIM),
                    )));
                }
            }
            continue;
        }
        if in_code {
            out.push(Line::from(vec![
                Span::styled("| ", Style::default().add_modifier(Modifier::DIM)),
                Span::styled(
                    t.to_string(),
                    Style::default().fg(Color::Rgb(255, 200, 87)),
                ),
            ]));
            continue;
        }
        if let Some(h) = t
            .strip_prefix("### ")
            .or_else(|| t.strip_prefix("## "))
            .or_else(|| t.strip_prefix("# "))
        {
            out.push(Line::from(Span::styled(
                h.to_string(),
                Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            )));
            continue;
        }
        out.push(Line::from(inline(t)));
    }
    // a table at the end of the text (no closing fence): flush it
    if let Some((h, rows)) = table.take() {
        out.extend(render_table(&h, &rows));
    }
    out
}

/// the inline segments of a line (bold **x** and inline code `x`)
fn inline(s: &str) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut normal = String::new();
    let mut i = 0usize;
    while i < s.len() {
        let c = s[i..].chars().next().unwrap();
        if c == '*' && s[i..].starts_with("**") {
            if let Some(end) = s[i + 2..].find("**") {
                if !normal.is_empty() {
                    spans.push(Span::raw(std::mem::take(&mut normal)));
                }
                spans.push(Span::styled(
                    s[i + 2..i + 2 + end].to_string(),
                    Style::default().add_modifier(Modifier::BOLD),
                ));
                i += end + 4;
                continue;
            }
        }
        if c == '`' {
            if let Some(end) = s[i + 1..].find('`') {
                if !normal.is_empty() {
                    spans.push(Span::raw(std::mem::take(&mut normal)));
                }
                spans.push(Span::styled(
                    s[i + 1..i + 1 + end].to_string(),
                    Style::default().add_modifier(Modifier::DIM),
                ));
                i += end + 2;
                continue;
            }
        }
        normal.push(c);
        i += c.len_utf8();
    }
    if !normal.is_empty() {
        spans.push(Span::raw(normal));
    }
    spans
}

/// build 5.3: word-wraps a line of characters to width w.
/// Returns, per drawn line: (the line's chars, the index of the
/// 1st char consumed in the original line, how many chars were
/// consumed). The space used as the break point is consumed but
/// not drawn (the word break); an unbreakable token wider than w
/// is cut by characters. Pure function: testable without a
/// terminal (the messages scroll and the input box rely on the
/// mapping that this return guarantees).
type WrapLine = (Vec<(char, Style)>, usize, usize);
fn wrap(ch: &[(char, Style)], w: usize) -> Vec<WrapLine> {
    let mut out: Vec<WrapLine> = Vec::new();
    if ch.is_empty() {
        return out;
    }
    let w = w.max(1);
    let mut i = 0usize;
    while i < ch.len() {
        let start = i;
        // leading spaces of the drawn line: consumed, hidden
        while i < ch.len() && ch[i].0 == ' ' {
            i += 1;
        }
        if i >= ch.len() {
            break;
        }
        let end_char = (i + w).min(ch.len());
        let end = if end_char == ch.len() {
            end_char
        } else {
            match (i..end_char).rev().find(|&p| ch[p].0 == ' ') {
                Some(p) if p > i => p,
                _ => end_char,
            }
        };
        out.push((ch[i..end].to_vec(), start, end - start));
        i = end;
    }
    out
}

/// what is in the clipboard (build 5.6.1; the PowerShell answer
/// only has ASCII — no encoding problem on stdout). 5.13
/// (fix): Image carries the REAL path — the bitmap is saved at
/// the dest, but a pasted file may keep its extension (.jpg does
/// not become .png: the daemon's mime comes from the extension)
#[derive(PartialEq, Debug)]
enum Pasted {
    Image(String),
    Text,
    Nothing,
}

/// 5.13 (fix): the PowerShell output -> what there was (pure,
/// testable). "IMG" = the bitmap was saved at the dest;
/// "ARQ <p>" = a copied image file was saved at <p> (the original
/// extension); the path must EXIST (the script failed or the file
/// was moved = Nothing, never a phantom path); "TXT" = text only
fn interpret_pasted(output: &str, dest: &std::path::Path) -> Pasted {
    let s = output.trim();
    if s == "IMG" {
        if dest.exists() {
            return Pasted::Image(dest.to_string_lossy().into_owned());
        }
    } else if let Some(p) = s.strip_prefix("ARQ ") {
        let pb = std::path::Path::new(p.trim());
        if !pb.as_os_str().is_empty() && pb.exists() {
            return Pasted::Image(pb.to_string_lossy().into_owned());
        }
    } else if s == "TXT" {
        return Pasted::Text;
    }
    Pasted::Nothing
}

/// the maximum height (in lines) of the input box (5.3; the mouse
/// click in 5.5 needs the same value: the layout is the same)
const MAX_IN: usize = 4;

/// 5.16m: the body lines shown in the selection card (the card is
/// a decision, not a reading area: the rest goes to "..."). 5.69:
/// the DEFAULT cap (the shell's authorization card and the MCP
/// approval cards pass a bigger one: the user must READ what they
/// are approving — the measured "I end up authorizing blind")
pub(crate) const SELECT_BODY_MAX: usize = 4;

/// 5.69: a styled char run back into one line (consecutive chars
/// with the same style collapse into a span). The inverse of the
/// span -> char flattening in selection_lines
fn chars_to_line(ch: &[(char, Style)]) -> Line<'static> {
    // built as (String, Style) pairs: a Span's content is a Cow and
    // the Owned side is what we can append to
    let mut runs: Vec<(String, Style)> = Vec::new();
    for (c, s) in ch {
        if let Some(last) = runs.last_mut() {
            if last.1 == *s {
                last.0.push(*c);
                continue;
            }
        }
        let mut t = String::new();
        t.push(*c);
        runs.push((t, *s));
    }
    Line::from(runs.into_iter().map(|(t, s)| Span::styled(t, s)).collect::<Vec<_>>())
}

/// 5.69: a body line as a styled char run, dimmed like before
/// (the body is secondary text; the code lines keep their color —
/// the DIM is added on top, the same rule dim_line applied)
fn body_line_chars(l: &Line<'static>) -> Vec<(char, Style)> {
    l.spans
        .iter()
        .flat_map(|s| {
            s.content
                .as_ref()
                .chars()
                .map(|c| (c, s.style.add_modifier(Modifier::DIM)))
        })
        .collect()
}

/// 5.16m: the selection card's CONTENT lines (the bordered block
/// adds the title line on top — see selection_geom). The body is
/// the server's text (markdown inline, dimmed, capped); the
/// options are numbered by position (the cursor's one is the
/// highlighted one); the last line is the navigation hint. Pure:
/// testable without a terminal.
/// 5.69: the body is WRAPPED at the card's width (the measured
/// TUI defect: the authorization's command was cut — 60 chars in
/// the tool line, the terminal width in the card's title, and the
/// card's body arrived EMPTY). Now: the full text, wrapped per
/// line with the SAME wrap the messages use (the mouse's math
/// stays in sync because selection_geom mirrors this exactly)
fn selection_lines(sel: &Selection, width: usize) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();
    let body = render_markdown(&sel.body);
    let mut shown = 0usize;
    let mut truncated = false;
    'body: for l in body.iter() {
        let ch = body_line_chars(l);
        let wrapped = if ch.is_empty() {
            Vec::new() // a blank line: one empty row (below)
        } else {
            wrap(&ch, width)
                .into_iter()
                .map(|(line, _s, _e)| line)
                .collect::<Vec<_>>()
        };
        if ch.is_empty() {
            if shown >= sel.body_max {
                truncated = true;
                break 'body;
            }
            out.push(Line::default());
            shown += 1;
            continue;
        }
        for wl in wrapped {
            if shown >= sel.body_max {
                truncated = true;
                break 'body;
            }
            out.push(chars_to_line(&wl));
            shown += 1;
        }
    }
    if truncated {
        out.push(Line::from(Span::styled(
            "...",
            Style::default().add_modifier(Modifier::DIM),
        )));
    }
    out.push(Line::default());
    for (i, o) in sel.options.iter().enumerate() {
        if i == sel.cursor {
            let st = Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD);
            out.push(Line::from(vec![
                Span::styled("> ", st),
                Span::styled(o.clone(), st),
            ]));
        } else {
            out.push(Line::from(Span::raw(o.clone())));
        }
    }
    out.push(Line::default());
    out.push(Line::from(Span::styled(
        crate::lang::ct("select_hint"),
        Style::default().add_modifier(Modifier::DIM),
    )));
    out
}

/// 5.16m: the card's geometry (pure — the mouse click needs the
/// SAME math as the draw): (total CONTENT lines, the 1st option's
/// content line). Content = the capped+wrapped body + a blank +
/// the options + a blank + the hint. 5.69: the wrap (width) and
/// the per-card cap (body_max) — it MUST mirror selection_lines
/// or the click picks the wrong option
fn selection_geom(
    body: &str,
    n_opt: usize,
    body_max: usize,
    width: usize,
) -> (usize, usize) {
    let rendered = render_markdown(body);
    let mut shown = 0usize;
    let mut truncated = false;
    'body: for l in rendered.iter() {
        let ch = body_line_chars(l);
        let n = if ch.is_empty() {
            1
        } else {
            wrap(&ch, width).len()
        };
        for _ in 0..n {
            if shown >= body_max {
                truncated = true;
                break 'body;
            }
            shown += 1;
        }
    }
    let capped = shown + usize::from(truncated);
    let opt_start = capped + 1;
    (opt_start + n_opt + 2, opt_start)
}

/// build 5.5: the screen layout (header, messages, plan,
/// selection, input, footer) — shared by the draw and the mouse
/// click (the click has to know where the input box is;
/// constraints are not duplicated). 5.12 (P1.2): the plan block;
/// 5.16m: the selection card (Length 0 = absent, the layout is
/// the same as before)
fn screen_layout(
    area: ratatui::layout::Rect,
    n_in: usize,
    n_todo: usize,
    n_sel: usize,
) -> std::rc::Rc<[ratatui::layout::Rect]> {
    Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(2),
            Constraint::Length(n_todo as u16),
            Constraint::Length(n_sel as u16),
            Constraint::Length(n_in as u16),
            Constraint::Length(1),
        ])
        .split(area)
}

/// build 5.3: the input box as drawn (the logical lines wrapped
/// at width w, margin 3 for the "> " prompt) + the cursor mapping:
/// (drawn lines, cursor's drawn line, cursor column on that line,
/// total height). The visible window (max_lines) is computed so
/// the cursor always stays in view. build 5.5: the 4th element is,
/// per drawn line of the window, (logical line, initial char on
/// that line, hidden leading spaces) — the inverse mapping the
/// mouse click uses to position the cursor.
/// the 5th element (5.66): the selection mask — one row per drawn
/// line, one bool per drawn char (true = selected)
type InputBoxResult =
    (Vec<String>, usize, usize, Vec<(usize, usize, usize)>, Vec<Vec<bool>>);
/// 5.66: the greatest char-boundary byte index that is <= b (a plain
/// min can land MID a multi-byte char when the cursor jumps lines;
/// the next slice — e.g. input_box's line[..cur_col] — would panic.
/// Same family as the click furo: cur_col is a byte offset and must
/// always be a boundary)
fn boundary_at_most(s: &str, b: usize) -> usize {
    let b = b.min(s.len());
    if s.is_char_boundary(b) {
        b
    } else {
        s.char_indices()
            .take_while(|(i, _)| *i <= b)
            .last()
            .map(|(i, _)| i)
            .unwrap_or(0)
    }
}

// ===== 5.66: the input box selection (the user edits what they see) =====

/// 5.66: normalize an input selection to (min line first); the same
/// line is fine (start col first). Pure
fn normalize_in_sel(sel: [usize; 4]) -> [usize; 4] {
    let [a, ca, b, cb] = sel;
    if a < b || (a == b && ca <= cb) {
        [a, ca, b, cb]
    } else {
        [b, cb, a, ca]
    }
}

/// 5.66: the selection as (line, char_start, char_end) per logical
/// line (the end is EXCLUSIVE; empty/invalid selections give
/// nothing). Pure
fn in_sel_ranges(input: &[String], sel: [usize; 4]) -> Vec<(usize, usize, usize)> {
    let [la, ca, lb, cb] = normalize_in_sel(sel);
    if la >= input.len() || lb >= input.len() {
        return Vec::new();
    }
    if la == lb {
        if ca >= cb {
            return Vec::new();
        }
        return vec![(la, ca, cb)];
    }
    let mut out = Vec::new();
    // the first line: from ca to its end
    let end_a = input[la].chars().count();
    out.push((la, ca.min(end_a), end_a));
    // the middle lines: whole
    for (l, mid) in input.iter().enumerate().skip(la + 1).take(lb - la - 1) {
        out.push((l, 0, mid.chars().count()));
    }
    // the last line: from its start to cb
    out.push((lb, 0, cb));
    out
}

/// 5.66: the selected text (the copy) — the logical slices joined
/// with \n (the user copies what they selected, wrapped or not).
/// Pure
fn in_sel_text(input: &[String], sel: [usize; 4]) -> String {
    let mut out = Vec::new();
    for (l, s, e) in in_sel_ranges(input, sel) {
        let line = &input[l];
        let bs = line.char_indices().nth(s).map(|(i, _)| i).unwrap_or(line.len());
        let be = line.char_indices().nth(e).map(|(i, _)| i).unwrap_or(line.len());
        out.push(line[bs..be].to_string());
    }
    out.join("\n")
}

/// 5.66: the word under a char position — word = a run of
/// alphanumeric + '_'. A position on a non-word char selects that
/// single char (the double-click on a space grabs the space). The
/// return is (start, end) in CHARS, end exclusive. Pure
fn word_bounds(line: &str, col_char: usize) -> Option<(usize, usize)> {
    let chars: Vec<char> = line.chars().collect();
    if chars.is_empty() {
        return None;
    }
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let i = col_char.min(chars.len().saturating_sub(1));
    let w = is_word(chars[i]);
    let mut s = i;
    while s > 0 && is_word(chars[s - 1]) {
        s -= 1;
    }
    let mut e = i + 1;
    while e < chars.len() && is_word(chars[e]) {
        e += 1;
    }
    if w && e > s {
        Some((s, e))
    } else {
        Some((i, i + 1))
    }
}

fn input_box(
    tui: &Tui,
    w: usize,
    max_lines: usize,
) -> InputBoxResult {
    let w = w.saturating_sub(3).max(1);
    let mut disp: Vec<String> = Vec::new();
    let mut mapping: Vec<(usize, usize, usize)> = Vec::new();
    let mut cur_disp = 0usize;
    let mut cur_col = 0usize;
    for (idx, line) in tui.input.iter().enumerate() {
        let ch: Vec<(char, Style)> = line
            .chars()
            .map(|c| (c, Style::default()))
            .collect();
        if idx == tui.cur_line {
            cur_disp = disp.len();
        }
        if ch.is_empty() {
            disp.push(String::new());
            mapping.push((idx, 0, 0));
            continue;
        }
        let wrapped = wrap(&ch, w);
        if idx == tui.cur_line {
            // build 5.3.2 (panic measured in the user's
            // screenshot): the target only exists for the cursor's
            // line. Before, the cursor offset was applied to ALL
            // lines — with line 1 shorter than line 2's offset,
            // the "line[..cur_col]" slice panicked out of bounds
            let target = line[..tui.cur_col].chars().count();
            let mut found = false;
            for (k, (chars, start, cons)) in wrapped.iter().enumerate() {
                if target < start + cons {
                    // build 5.3.1: the drawn position is counted
                    // in CHARS (here the clamp was counted in
                    // BYTES — txt.len(): an accent is 2 bytes but
                    // 1 char, and the cursor stayed beyond the end
                    // of the drawn line; the split in the draw
                    // panicked — the bug the user measured).
                    // lead = the leading spaces consumed (the drawn
                    // line starts at start+lead, not at start)
                    let lead = cons - chars.len();
                    cur_disp = disp.len() + k;
                    cur_col = target.saturating_sub(start + lead).min(chars.len());
                    found = true;
                    break;
                }
            }
            if !found {
                // cursor beyond the end (e.g. only spaces at the
                // end) — in CHARS (5.3.1: the same bytes bug
                // above)
                if let Some((chars, _, _)) = wrapped.last() {
                    cur_disp = disp.len() + wrapped.len() - 1;
                    cur_col = chars.len();
                }
            }
        }
        for (chars, start, cons) in wrapped {
            disp.push(chars.iter().map(|(c, _)| *c).collect());
            mapping.push((idx, start, cons - chars.len()));
        }
    }
    let total = disp.len();
    let start = if total > max_lines {
        cur_disp.saturating_sub(max_lines - 1)
    } else {
        0
    };
    let end = (start + max_lines).min(total);
    // 5.66: the selection mask (one row per drawn line, one bool per
    // drawn char) — a drawn char is the logical char at
    // start + lead + k of its line.
    // 5.66b (MEASURED in the field, the user's run: "range end index
    // 1 out of range for slice of length 0" at the first typed char):
    // the mask row is ALWAYS parallel to the drawn line (false when
    // nothing is selected) — the draw slices mask[..cur_col], and an
    // empty row panicked on the first keystroke
    let sel_mask: Vec<Vec<bool>> = match tui.in_sel {
        None => disp.iter().map(|d| vec![false; d.chars().count()]).collect(),
        Some(s) => {
            use std::collections::HashMap;
            let ranges: HashMap<usize, (usize, usize)> =
                in_sel_ranges(&tui.input, s)
                    .into_iter()
                    .map(|(l, a, b)| (l, (a, b)))
                    .collect();
            disp.iter()
                .enumerate()
                .map(|(m, _)| {
                    let (line, startc, lead) = mapping[m];
                    (0..disp[m].chars().count())
                        .map(|k| {
                            let idx = startc + lead + k;
                            ranges
                                .get(&line)
                                .is_some_and(|(a, b)| idx >= *a && idx < *b)
                        })
                        .collect()
                })
                .collect()
        }
    };
    (
        disp[start..end].to_vec(),
        cur_disp - start,
        cur_col,
        mapping[start..end].to_vec(),
        sel_mask[start..end].to_vec(),
    )
}

/// the chars of a line (with the style of each span) — the bridge
/// between the rendered markdown and the wrap
fn chars_of(l: &Line<'static>) -> Vec<(char, Style)> {
    l.spans
        .iter()
        .flat_map(|s| s.content.as_ref().chars().map(move |c| (c, s.style)))
        .collect()
}

/// build 5.9: the point (row, col) is inside the area (pure
/// function, testable)
fn point_in_area(row: u16, col: u16, x: u16, y: u16, w: u16, h: u16) -> bool {
    row >= y && row < y + h && col >= x && col < x + w
}

/// build 5.9: the messages' drawn lines IN CHARS ONLY (no style)
/// — the SAME pipeline as the draw (message_lines + wrap at the
/// area's width). The selection copies the text the user SAW: the
/// line breaks are the screen's
fn displayed_lines(msgs: &[Msg], w: usize) -> Vec<Vec<char>> {
    let (logical, _b) = message_lines(msgs);
    let mut disp: Vec<Vec<char>> = Vec::new();
    for l in &logical {
        let ch = chars_of(l);
        if ch.is_empty() {
            disp.push(Vec::new());
            continue;
        }
        for (line, _, _) in wrap(&ch, w) {
            disp.push(line.iter().map(|(c, _)| *c).collect());
        }
    }
    disp
}

/// build 5.9: the selection in (row, col) of the drawn lines ->
/// text (pure function, testable). INCLUSIVE at both ends (the
/// cell where the user releases belongs to the selection, as in
/// terminal selections). Normalizes the ends (the drag can go in
/// any direction), clamps to the lines' lengths and includes the
/// '\n' between the lines
fn selection_text(lines: &[Vec<char>], ra: usize, ca: usize, rb: usize, cb: usize) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let (lo, hi) = if (ra, ca) <= (rb, cb) {
        ((ra, ca), (rb, cb))
    } else {
        ((rb, cb), (ra, ca))
    };
    let last = lines.len() - 1;
    let hi_row = hi.0.min(last);
    let mut out = String::new();
    for (i, line) in lines.iter().enumerate().take(hi_row + 1).skip(lo.0) {
        let start = if i == lo.0 { lo.1 } else { 0 };
        let end = if i == hi_row {
            if hi.0 > last {
                line.len() // the end passes the end: the whole line
            } else {
                hi.1.saturating_add(1) // inclusive at the final end
            }
        } else {
            line.len()
        };
        let start = start.min(line.len());
        let end = end.min(line.len());
        if end > start {
            out.push_str(&line[start..end].iter().collect::<String>());
        }
        if i < hi_row {
            out.push('\n');
        }
    }
    out
}

/// build 5.9: the drawn line with the selection highlighted
/// (REVERSE over this line's range) — the SAME semantics as
/// selection_text (inclusive at the ends: the user sees exactly
/// what they copy). The span merging breaks when the style changes
/// OR when entering/leaving the selection
fn selected_line(chars: &[(char, Style)], sel: Option<[usize; 4]>, abs: usize) -> Line<'static> {
    let mut range: Option<(usize, usize)> = None;
    if let Some([ra, ca, rb, cb]) = sel {
        let (lo, hi) = if (ra, ca) <= (rb, cb) {
            ((ra, ca), (rb, cb))
        } else {
            ((rb, cb), (ra, ca))
        };
        if abs >= lo.0 && abs <= hi.0 {
            let c0 = if abs == lo.0 { lo.1 } else { 0 };
            // open end at the +1: the selection is inclusive at
            // the tip
            let c1 = if abs == hi.0 {
                hi.1.saturating_add(1)
            } else {
                usize::MAX
            };
            if c1 > c0 {
                range = Some((c0, c1));
            }
        }
    }
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let inside = range.is_some_and(|(a, b)| i >= a && i < b);
        let mut j = i + 1;
        while j < chars.len() {
            let dj = range.is_some_and(|(a, b)| j >= a && j < b);
            if dj != inside || chars[j].1 != chars[i].1 {
                break;
            }
            j += 1;
        }
        let txt: String = chars[i..j].iter().map(|(c, _)| c).collect();
        let st = chars[i].1;
        let st = if inside {
            st.add_modifier(Modifier::REVERSED)
        } else {
            st
        };
        spans.push(Span::styled(txt, st));
        i = j;
    }
    Line::from(spans)
}

/// 5.66: the input's drawn spans — the base style, with REVERSED on
/// the selected runs (the same highlight as the messages' selection).
/// Pure over the char slice + the mask (true = selected)
fn sel_runs(chars: &[char], mask: &[bool], base: Style) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let inside = mask.get(i).copied().unwrap_or(false);
        let mut j = i + 1;
        while j < chars.len() && mask.get(j).copied().unwrap_or(false) == inside {
            j += 1;
        }
        let s: String = chars[i..j].iter().collect();
        let st = if inside {
            base.add_modifier(Modifier::REVERSED)
        } else {
            base
        };
        spans.push(Span::styled(s, st));
        i = j;
    }
    spans
}

/// build 5.3.2: the messages' logical lines (pure function,
/// testable without a terminal). Between two messages there is
/// ALWAYS a blank line — the user measured it on screen: without
/// the space, the end of one answer glued to the next question
/// and you could not see where one ended and the other began.
/// 5.76: the JSON body of the POST /v1/queue (MEASURED, 2026-12-23,
/// the user's dica never reached the daemon): the old body was a
/// format! that escaped only the double quotes — a Windows path
/// ("C:\Users\...") produced an INVALID escape (\U), the daemon
/// answered 400 (json_invalido) and the TUI's fire-and-forget
/// thread discarded the response. The dica sat in the TUI's local
/// queue ("fila: 1 na espera") without ever being injectable into
/// the running ask. serde_json escapes everything (0 "queue: added
/// message" lines in the whole daemon.log = the POST had never
/// succeeded)
fn queue_body(msg: &str) -> String {
    serde_json::json!({"msg": msg}).to_string()
}

/// the messages' logical lines (the draw wraps them at the screen
/// width). Returns (the lines, the BLOCK MAP): per logical line,
/// `Some(msg_index)` when the line is an ACCORDION's summary (5.75)
/// — the mouse's toggle target — `None` otherwise (the content's
/// lines and the plain messages)
fn message_lines(msgs: &[Msg]) -> (Vec<Line<'static>>, Vec<Option<usize>>) {
    let mut logical: Vec<Line<'static>> = Vec::new();
    let mut bmap: Vec<Option<usize>> = Vec::new();
    for (idx, m) in msgs.iter().enumerate() {
        if !logical.is_empty() {
            logical.push(Line::default()); // the space between messages
            bmap.push(None);
        }
        // 5.75: the ACCORDION (a tool's result). Collapsed = the
        // summary line + the marker; expanded = the summary + the
        // full content (the diff's lines keep the sign's color)
        if let Some(b) = &m.block {
            let mut spans = vec![Span::styled(m.text.clone(), style_for(m.tone))];
            // the marker (the state, the OpenCode style) + the
            // size (dim, on the same line). 5.76: the SELF-
            // EXPLANATORY hint (MEASURED, 2026-12-23, the user's
            // screenshot: the "▸ 84" was there but he could not
            // tell it was expandable — "não vejo como eu posso ver
            // o que está a correr"): the line says it
            let marker = if b.collapsed { "▸" } else { "▾" };
            let n = b.content.lines().count();
            let hint = if b.collapsed {
                crate::lang::ct("bloco_abrir")
            } else {
                crate::lang::ct("bloco_fechar")
            };
            spans.push(Span::styled(
                format!(" {marker} {n} · {hint}"),
                Style::default().add_modifier(Modifier::DIM),
            ));
            logical.push(Line::from(spans));
            bmap.push(Some(idx));
            if !b.collapsed {
                for cl in b.content.lines() {
                    let st = match cl.chars().next() {
                        Some('+') => Style::default().fg(Color::Green),
                        Some('-') => Style::default().fg(Color::Red),
                        _ => Style::default().add_modifier(Modifier::DIM),
                    };
                    logical.push(Line::from(Span::styled(cl.to_string(), st)));
                    bmap.push(None);
                }
            }
            continue;
        }
        match m.tone {
            Tone::User => {
                logical.push(Line::from(vec![
                    Span::styled(
                        crate::lang::ct("lbl_tu"),
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(m.text.clone()),
                ]));
            }
            Tone::Body => {
                let body = render_markdown(&m.text);
                let mut it = body.into_iter();
                match it.next() {
                    Some(first) => {
                        let mut spans = vec![
                            Span::styled(
                                "nous:",
                                Style::default()
                                    .fg(Color::Green)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::raw(" "),
                        ];
                        spans.extend(first);
                        logical.push(Line::from(spans));
                        logical.extend(it);
                    }
                    None => {
                        logical.push(Line::from(vec![Span::styled(
                            "nous:",
                            Style::default()
                                .fg(Color::Green)
                                .add_modifier(Modifier::BOLD),
                        )]));
                    }
                }
            }
            // 5.10 (A4): the diff — color per line by the sign
            // (terminal git: + green, - red, context dim)
            Tone::Diff => {
                let st = match m.text.chars().next() {
                    Some('+') => Style::default().fg(Color::Green),
                    Some('-') => Style::default().fg(Color::Red),
                    _ => Style::default().add_modifier(Modifier::DIM),
                };
                logical.push(Line::from(Span::styled(
                    m.text.clone(),
                    st,
                )));
            }
            other => {
                let parts: Vec<&str> = m.text.lines().collect();
                if parts.is_empty() {
                    logical.push(Line::default());
                } else {
                    for p in parts {
                        logical.push(Line::from(Span::styled(
                            p.to_string(),
                            style_for(other),
                        )));
                    }
                }
            }
        }
        // 5.75: pad the map with the lines the match pushed (None:
        // a plain line, not an accordion's summary)
        while bmap.len() < logical.len() {
            bmap.push(None);
        }
    }
    (logical, bmap)
}

/// draws a frame (the TUI only draws; it decides nothing)
///
/// build 5.3: the messages are broken at the CHAR level at the
/// screen width BEFORE the draw (ratatui wraps by logical line and
/// the scroll counted logical, not drawn — a long answer was not
/// visible in full, not even from the end). The scroll (PgUp/PgDn)
/// now counts DRAWN LINES. The input box grows (1..4 lines) as the
/// text does.
/// 5.12 (P1.2): the plan block's lines — header with the progress
/// + the tasks (cap 7 + marker). Pure and testable.
///   States: pendente [ ] / em_curso [>] / concluido [x]
fn todo_lines(tasks: &[(String, String)]) -> Vec<Line<'static>> {
    if tasks.is_empty() {
        return Vec::new();
    }
    let done = tasks
        .iter()
        .filter(|(_, e)| e == "done")
        .count();
    let mut out = vec![Line::from(vec![
        Span::styled(
            crate::lang::ct("plano_lbl"),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" ({}/{})", done, tasks.len()),
            Style::default().add_modifier(Modifier::DIM),
        ),
    ])];
    for (t, e) in tasks.iter().take(7) {
        let (m, color) = match e.as_str() {
            "done" => ("[x]", Color::Green),
            "in_progress" => ("[>]", Color::Yellow),
            _ => ("[ ]", Color::DarkGray),
        };
        out.push(Line::from(Span::styled(
            format!("{m} {t}"),
            Style::default().fg(color),
        )));
    }
    if tasks.len() > 7 {
        out.push(Line::from(Span::styled(
            crate::lang::cf1("plano_mais", (tasks.len() - 7).to_string()),
            Style::default().add_modifier(Modifier::DIM),
        )));
    }
    out
}

fn draw(t: &mut TScreen, tui: &mut Tui) -> Result<()> {
    // build 5.3.1: the state is repaired BEFORE any use — the TUI
    // never panics on the input (the sanitize log catches the
    // trigger if the desync happens again)
    tui.sanitize();
    // build 5.5: the status hint (F8 without image, etc.) lasts 4s
    if let Some((_, d)) = &tui.status_msg {
        if Instant::now().duration_since(*d) >= Duration::from_secs(4) {
            tui.status_msg = None;
        }
    }
    let area = t.size()?; // the size is (w,h); the layout wants a Rect
    // 5.13 (T4): the side status panel (F3) — on narrow screens it
    // turns off by itself (the chat has priority)
    const PANEL_W: u16 = 30;
    let (rect, panel) = main_rect(area.width, area.height, tui.panel);
    // the box first: its height changes the messages' layout
    // (the 5th element, 5.66: the selection mask)
    let (in_lines, cur_disp, cur_col, _mapping, in_sel_mask) =
        input_box(tui, rect.width as usize, MAX_IN);
    // 5.12 (P1.2): the plan block (fixed, between the messages and
    // the input; empty = the layout of before)
    let todo_l = todo_lines(&tui.todo);
    let n_todo = todo_l.len();
    // 5.16m: the selection card (the content lines + the title
    // line of the border; absent = height 0). 5.69: the body
    // wraps at the card's width (the vertical layout spans rect;
    // the LEFT border takes 1 column) — the mouse uses the SAME
    // width (selection_geom), so the click stays in sync
    let card_w = (rect.width.saturating_sub(1)).max(1) as usize;
    let sel_l = tui
        .selection
        .as_ref()
        .map(|s| selection_lines(s, card_w));
    let n_sel = sel_l.as_ref().map_or(0, |l| l.len() + 1);
    let parts = screen_layout(rect, in_lines.len(), n_todo, n_sel);
    let header = Line::from(vec![
        Span::styled(
            "nous",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(crate::lang::ct("banner_somos"), Style::default().add_modifier(Modifier::DIM)),
    ]);
    let (logical, bmap) = message_lines(&tui.msgs);
    // break at the screen width (drawn lines) and the scroll
    // window (0 = at the end). build 5.3.3: the rightmost column
    // of the area is the scroll bar (1 col), so the text width is
    // width-1
    let w = (parts[1].width.saturating_sub(1)).max(1) as usize;
    let mut disp: Vec<Vec<(char, Style)>> = Vec::new();
    // 5.75: per drawn line, the msg index when it is an ACCORDION's
    // summary (the mouse's toggle; the block's 1st drawn line only)
    let mut disp_block: Vec<Option<usize>> = Vec::new();
    for (l, b) in logical.iter().zip(bmap.iter()) {
        let ch = chars_of(l);
        if ch.is_empty() {
            disp.push(Vec::new());
            disp_block.push(None);
            continue;
        }
        let mut first = true;
        for (line, _, _) in wrap(&ch, w) {
            disp.push(line);
            disp_block.push(if first { *b } else { None });
            first = false;
        }
    }
    tui.disp_block = disp_block;
    let vis = parts[1].height as usize;
    // the scroll page (pgup/pgdn in the answer focus)
    tui.vis_rows = vis;
    let total = disp.len();
    // 5.13 (T3): the frame state for the keys (the keyboard
    // selection and the Ctrl+C copy use these values)
    tui.total_disp = total;
    tui.w_disp = w;
    let back = tui.back.min(total.saturating_sub(vis));
    let start = total.saturating_sub(vis).saturating_sub(back);
    let end = (start + vis).min(total);
    // build 5.9: the window in absolute coordinates (the mouse
    // map in the selection) + the highlight of the active
    // selection
    tui.start = start;
    let window: Vec<Line<'static>> = disp[start..end]
        .iter()
        .enumerate()
        .map(|(i, chars)| selected_line(chars, tui.sel, start + i))
        .collect();
    // the scroll bar (no overflow = no bar)
    let bar = scrollbar(total, vis, start);
    // the input box (the cursor is a block; the pending decision
    // stays in yellow; the continuation lines align under the "> ")
    let deciding = tui.question.is_some();
    let input_style = if deciding {
        Style::default().fg(Color::Yellow)
    } else {
        Style::default()
    };
    let block_bg = if deciding {
        Color::Yellow
    } else {
        Color::DarkGray
    };
    // build 5.7: the attachment's placeholder (opencode concept:
    // [img] after the text; the path is NEVER shown)
    let chip: Option<Span<'static>> = tui.attached_img.as_ref().map(|_| {
        Span::styled(
            " [img]",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::DIM),
        )
    });
    let pending_input: Vec<Line<'static>> = in_lines
        .iter()
        .enumerate()
        .map(|(k, txt)| {
            let prompt = if k == 0 {
                Span::styled(
                    "> ",
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                Span::raw("  ")
            };
            let chip_here = if k == 0 { chip.clone() } else { None };
            let chs: Vec<char> = txt.chars().collect();
            // 5.66: the selection mask of THIS drawn line (parallel
            // to the chars; empty = nothing selected on it)
            let mask = in_sel_mask.get(k).cloned().unwrap_or_default();
            let mut spans = vec![prompt];
            if k == cur_disp {
                // final guard (5.3.1): the cursor never exceeds the
                // drawn line; with the mapping in chars this min
                // never fires — if it does, the sanitize log has
                // already recorded the state
                let cc = cur_col.min(chs.len());
                let before: Vec<char> = chs[..cc].to_vec();
                let after: Vec<char> = chs[cc..].to_vec();
                let mask_before: Vec<bool> = mask[..cc].to_vec();
                let mask_after: Vec<bool> = mask[cc..].to_vec();
                spans.extend(sel_runs(&before, &mask_before, input_style));
                spans.push(Span::styled("█", Style::default().bg(block_bg)));
                spans.extend(sel_runs(&after, &mask_after, input_style));
            } else {
                spans.extend(sel_runs(&chs, &mask, input_style));
            }
            if let Some(c) = chip_here {
                spans.push(c);
            }
            Line::from(spans)
        })
        .collect();
    // the footer: the pending decision, the indicator, or the hint
    // (with multi-line input the keys change — the hint says so)
    // build 5.9: the active selection has its own hint (what the
    // drag did and how the user confirms/clears it)
    // 5.66: the INPUT selection has its own hint too (typing
    // replaces it — the user needs to know before the first key)
    let hint = if tui.in_sel.is_some() {
        crate::lang::ct("hint_insel")
    } else if tui.sel.is_some() {
        crate::lang::ct("hint_sel")
    } else if tui.focused {
        crate::lang::ct("hint_foco")
    } else if tui.input.len() > 1 {
        crate::lang::ct("hint_multilinha")
    } else {
        crate::lang::ct("hint_normal")
    };
    // 5.16s: the queue is visible in the footer while non-empty
    // (it rides the thinking/status/hint line — the question
    // branch is exempt: with a question up, the keys go to the
    // question and sending is not possible)
    let q_suf = if tui.queue.is_empty() {
        String::new()
    } else {
        format!(
            "  {}",
            crate::lang::cf1("fila_na", tui.queue.len().to_string())
        )
    };
    let footer = if let Some((label, _)) = &tui.question {
        Line::from(Span::styled(label.clone(), Style::default().fg(Color::Yellow)))
    } else if let Some((r, since)) = &tui.thinking {
        let t = (Instant::now().duration_since(*since).as_millis() / 400) % 4;
        Line::from(Span::styled(
            format!("{r}{}{}", ".".repeat(t as usize), q_suf),
            Style::default().add_modifier(Modifier::DIM),
        ))
    } else if let Some((m, _)) = &tui.status_msg {
        // build 5.5: the status hint (F8 without image) takes
        // precedence over the normal hint
        Line::from(Span::styled(
            format!("{m}{q_suf}"),
            Style::default().add_modifier(Modifier::DIM),
        ))
    } else if tui.attached_img.is_some() {
        // build 5.7: the active attachment has its own persistent
        // hint (only the [img] in the box; the temp detail never
        // appears)
        Line::from(Span::styled(
            format!("{}{}", crate::lang::ct("img_anexada"), q_suf),
            Style::default().add_modifier(Modifier::DIM),
        ))
    } else {
        Line::from(Span::styled(
            format!("{}{}", hint, q_suf),
            Style::default().add_modifier(Modifier::DIM),
        ))
    };
    // a single draw per iteration of the loop (ratatui only paints
    // inside the frame)
    t.draw(|frame| {
        frame.render_widget(Paragraph::new(header), parts[0]);
        frame.render_widget(Paragraph::new(window), parts[1]);
        // build 5.3.3: the bar (the thumb is proportional to what
        // is seen; the position follows the window)
        if let Some((thumb, top)) = bar {
            let bx = parts[1].x + parts[1].width - 1;
            for r in 0..vis {
                let c = if (top..top + thumb).contains(&r) { '█' } else { '░' };
                frame.buffer_mut()[(bx, parts[1].y + r as u16)]
                    .set_char(c)
                    .set_style(Style::default().add_modifier(Modifier::DIM));
            }
        }
        // 5.12 (P1.2): the plan (empty = height-0 rect)
        if !todo_l.is_empty() {
            frame.render_widget(Paragraph::new(todo_l), parts[2]);
        }
        // 5.16m: the selection card (the OpenCode look: the left
        // border + the title, like the status panel)
        if let Some(sl) = &sel_l {
            let title = tui.selection.as_ref().unwrap().title.clone();
            frame.render_widget(
                Paragraph::new(sl.clone()).block(
                    ratatui::widgets::Block::default()
                        .borders(ratatui::widgets::Borders::LEFT)
                        .title(title),
                ),
                parts[3],
            );
        }
        frame.render_widget(Paragraph::new(pending_input), parts[4]);
        frame.render_widget(Paragraph::new(footer), parts[5]);
        // 5.13 (T4): the side status panel — the lines already
        // formatted by the panel thread (daemon + mcp + project);
        // the style (dimmed label, value in the state's color) is
        // the opencode one (the user's request)
        if panel {
            let pl = panel_lines(&tui.info);
            frame.render_widget(
                Paragraph::new(pl).block(
                    ratatui::widgets::Block::default()
                        .borders(ratatui::widgets::Borders::LEFT)
                        .title(crate::lang::ct("painel_titulo")),
                ),
                ratatui::layout::Rect::new(
                    area.width - PANEL_W,
                    0,
                    PANEL_W,
                    area.height,
                ),
            );
        }
    })?;
    Ok(())
}

/// 5.13 (T4): the main rect (with/without the status panel) — the
/// SAME count in the draw and in the mouse (if they diverged, the
/// click would miss the box/the message). Returns the rect and
/// whether the panel is fitting (on narrow screens it turns off
/// by itself)
fn main_rect(area_w: u16, area_h: u16, panel: bool) -> (ratatui::layout::Rect, bool) {
    const PANEL_W: u16 = 30;
    if panel && area_w > PANEL_W + 20 {
        (
            ratatui::layout::Rect::new(0, 0, area_w - PANEL_W, area_h),
            true,
        )
    } else {
        (ratatui::layout::Rect::new(0, 0, area_w, area_h), false)
    }
}

/// 5.13 (T4 fix): the last component of a path for the panel
/// ("C:\a\b\c" -> "c"); root/empty returns it as is. The panel's
/// width is 30 — the full path never fits
fn path_tail(p: &str) -> String {
    let t = p.trim_end_matches(['\\', '/']);
    match t.rsplit(['\\', '/']).next() {
        Some(c) if !c.is_empty() => c.to_string(),
        _ => p.to_string(),
    }
}

/// 5.17.2: seconds in human form for the panel (short, always fits
/// the 28-char line): 45s, 3m, 2h, 3d
fn dur_disp(segs: u64) -> String {
    if segs < 60 {
        format!("{segs}s")
    } else if segs < 3600 {
        format!("{}m", segs / 60)
    } else if segs < 86400 {
        format!("{}h", segs / 3600)
    } else {
        format!("{}d", segs / 86400)
    }
}

/// 5.13 (T4): the panel's lines from the daemon's data (pure,
/// testable): brain + breaker + embed + graph + sleep + asks +
/// MCP + project/cwd. Each section is fail-soft (absent field =
/// the line drops out, the panel never panics). MEASURED by the
/// user: the long lines broke badly at the width of 30 — now each
/// line has <= 28 chars (the details on sub-lines with 2 spaces).
/// pub since 5.18d: the web's sidebar (/v1/painel) renders the SAME
/// lines (one render, zero duplication)
pub fn info_lines_from_data(
    stats: &serde_json::Value,
    tools: &serde_json::Value,
    project: &str,
    cwd: &str,
) -> Vec<String> {
    let mut l: Vec<String> = Vec::new();
    if let Some(pref) = stats["modelos"]["preferred"].as_str() {
        l.push(crate::lang::cf1("pn_cerebro", pref));
        let m = &stats["modelos"]["metricas"][pref];
        if m.is_object() {
            let n = m["n"].as_u64().unwrap_or(0);
            let failures = m["falhas"].as_u64().unwrap_or(0);
            let avg_ms = m["media_ms_sucesso"].as_u64().unwrap_or(0);
            l.push(crate::lang::cf2("pn_chamadas", n.to_string(), failures.to_string()));
            l.push(crate::lang::cf1("pn_media", avg_ms.to_string()));
        }
    }
    let open = stats["breaker"]["abertos"].as_array().map(|a| a.len()).unwrap_or(0);
    l.push(if open == 0 {
        crate::lang::ct("pn_breaker_fechado").to_string()
    } else {
        crate::lang::cf1("pn_breaker_aberto", open.to_string())
    });
    if let Some(mdl) = stats["embed"]["modelo"].as_str() {
        let ok = stats["embed"]["disponivel"].as_bool().unwrap_or(false);
        l.push(crate::lang::cf2("pn_embed", mdl, if ok { crate::lang::ct("pn_ok") } else { crate::lang::ct("pn_fora") }));
    }
    if let Some(c) = stats["claims_total"].as_u64() {
        let pend = stats["pending_raw"].as_u64().unwrap_or(0);
        l.push(crate::lang::cf1("pn_grafo", c.to_string()));
        l.push(crate::lang::cf1("pn_pendentes", pend.to_string()));
    }
    l.push(if stats["a_dormir"].as_bool().unwrap_or(false) {
        crate::lang::ct("pn_sono_dormir").to_string()
    } else {
        crate::lang::ct("pn_sono_activo").to_string()
    });
    if let Some(a) = stats["asks"].as_u64() {
        l.push(crate::lang::cf1("pn_asks", a.to_string()));
    }
    // 5.59: the pending authorizations (from ANY client) — the
    // user's standard: "does it need my decision or authorization?".
    // The web renders the answerable card (its poll reads the same
    // data); the panel shows the line + the content (the answer
    // comes from the web or from the stream that raised it)
    if let Some(a) = stats["auths_pendentes"].as_array() {
        if !a.is_empty() {
            l.push(crate::lang::cf1("pn_auth_pend", a.len().to_string()));
            for p in a.iter().take(3) {
                let q = match p["t"].as_str().unwrap_or("") {
                    "auth" => p["cmd"].as_str().unwrap_or("?"),
                    "revisao" => p["ficheiro"].as_str().unwrap_or("?"),
                    "aprovacao" => p["titulo"]
                        .as_str()
                        .unwrap_or(p["tool"].as_str().unwrap_or("?")),
                    _ => "?",
                };
                let q: String = q.chars().take(60).collect();
                l.push(format!("  [{}] {}", p["id"].as_str().unwrap_or("?"), q));
            }
        }
    }
    // 5.71: the FOREGROUND command running RIGHT NOW (the agent's
    // `run`): what it is doing + how long it runs + when the last
    // output was (the stall is visible: no more silent freezes —
    // the 2026-12-22 incident was 76 min without a single sign).
    // 5.71b: + the TAIL of the output (the user sees WHAT it is
    // doing, not just that it runs). Absent field (an old daemon)
    // = the section drops out
    if let Some(cc) = stats["comandos_em_curso"].as_array() {
        for c in cc.iter().take(3) {
            let cmdq: String = c["cmd"].as_str().unwrap_or("?").chars().take(44).collect();
            let segs = c["segs_a_correr"].as_u64().unwrap_or(0);
            let sem = c["sem_saida_ha"].as_u64().unwrap_or(0);
            l.push(if sem >= 30 {
                crate::lang::cf3(
                    "pn_cmd_stall",
                    cmdq,
                    dur_disp(segs),
                    sem.to_string(),
                )
            } else {
                crate::lang::cf3(
                    "pn_cmd_run",
                    cmdq,
                    dur_disp(segs),
                    sem.to_string(),
                )
            });
            // the last output (the "is it working?" made concrete)
            if let Some(t) = c["ultimo"].as_str() {
                if !t.is_empty() {
                    let tq: String = t.chars().take(24).collect();
                    l.push(crate::lang::cf1("pn_cmd_ultimo", tq));
                }
            }
        }
    }
    // 5.71b: the user's messages waiting to be injected into the
    // running work (the input is NOT lost in a queue until the task
    // ends: the daemon reads it at the next step of the loop)
    if let Some(n) = stats["na_fila"].as_u64() {
        if n > 0 {
            l.push(crate::lang::cf1("pn_fila", n.to_string()));
        }
    }
    // 5.17.2: the background — what is running NOW and the last
    // results (the user does not have to ask "is it still working
    // or did it crash?"). Absent field (an old daemon) = the
    // section drops out (the same fail-soft as the other sections)
    let fundo = &stats["fundo"];
    if fundo.is_object() {
        let asks_cur = fundo["asks"].as_u64().unwrap_or(0);
        let tarefa = fundo["tarefa"].as_object();
        let eval_cor = fundo["eval"].as_bool().unwrap_or(false);
        let warm_cor = fundo["warmup"].as_bool().unwrap_or(false);
        let procs: Vec<&serde_json::Value> = fundo["procs"]
            .as_array()
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        let procs_cor: Vec<&serde_json::Value> = procs
            .iter()
            .copied()
            .filter(|p| p["estado"].as_str() == Some("a_correr"))
            .collect();
        let n_act = asks_cur as usize
            + usize::from(tarefa.is_some())
            + usize::from(eval_cor)
            + usize::from(warm_cor)
            + procs_cor.len();
        if n_act > 0 {
            l.push(crate::lang::cf1("pn_fundo", n_act.to_string()));
            if asks_cur > 0 {
                l.push(crate::lang::cf1("pn_f_asks", asks_cur.to_string()));
            }
            if let Some(t) = tarefa {
                l.push(crate::lang::cf2(
                    "pn_f_tarefa",
                    t["id"].as_str().unwrap_or("?"),
                    dur_disp(t["segs"].as_u64().unwrap_or(0)),
                ));
            }
            if eval_cor {
                l.push(crate::lang::ct("pn_f_eval").to_string());
            }
            if warm_cor {
                l.push(crate::lang::ct("pn_f_warmup").to_string());
            }
            for p in &procs_cor {
                l.push(crate::lang::cf2(
                    "pn_f_proc",
                    p["id"].as_str().unwrap_or("?"),
                    dur_disp(p["segs"].as_u64().unwrap_or(0)),
                ));
            }
        } else {
            l.push(crate::lang::ct("pn_fundo_quieto").to_string());
        }
        // the last results of the background processes (the "did it
        // crash?" answer): at most the 2 most recent (the daemon
        // sends them newest first)
        for p in procs
            .iter()
            .filter(|p| p["estado"].as_str() != Some("a_correr"))
            .take(2)
        {
            if p["estado"].as_str() == Some("morto") {
                l.push(crate::lang::cf1(
                    "pn_f_proc_morto",
                    p["id"].as_str().unwrap_or("?"),
                ));
            } else if p["estado"].as_str() == Some("perdido") {
                // 5.17.5: the daemon restarted while it ran (the pid
                // is the check: the task manager)
                l.push(crate::lang::cf2(
                    "pn_f_proc_perdido",
                    p["id"].as_str().unwrap_or("?"),
                    p["pid"].as_u64().unwrap_or(0).to_string(),
                ));
            } else {
                l.push(crate::lang::cf2(
                    "pn_f_proc_fim",
                    p["id"].as_str().unwrap_or("?"),
                    p["codigo"].as_i64().unwrap_or(-1).to_string(),
                ));
            }
        }
    }
    // 5.17.2: the heartbeat (when the house last moved)
    if let Some(ts) = stats["ultima_actividade"].as_i64() {
        if ts > 0 {
            l.push(crate::lang::cf1("pn_ultimo", crate::tasks::hms(ts)));
        }
    }
    // 5.17.3: the bank (the auto-import's state: when it last
    // synced + the consent's end, a warning when it nears). Absent
    // field (an old daemon) = the line drops out (fail-soft)
    if let Some(b) = stats["banco"].as_object() {
        if b["ligado"].as_bool().unwrap_or(false) {
            if let Some(ts) = b["ultimo_sync"].as_i64() {
                if ts > 0 {
                    l.push(crate::lang::cf1("pn_banco", crate::tasks::hms(ts)));
                }
            }
            let vu = b["valid_until"].as_i64().unwrap_or(0);
            if vu > 0 {
                let dias = vu.saturating_sub(chrono::Utc::now().timestamp()) / 86_400;
                if dias < 14 {
                    l.push(crate::lang::cf1("pn_banco_exp", dias.to_string()));
                }
            }
        } else {
            l.push(crate::lang::ct("pn_banco_sem").to_string());
        }
    }
    // 5.18: the tunnel (the phone's door) — the state file the
    // tunnel's thread writes. Null/absent = not configured: the
    // line drops out (the same fail-soft as the other sections)
    if let Some(t) = stats["tunel"].as_object() {
        if t["estado"].as_str() == Some("ativo") {
            // 5.19a: the pid is the daemon's detail (the log, the
            // tunnel's state file) — the panel shows the state
            l.push(crate::lang::ct("pn_tunel").to_string());
        } else {
            l.push(crate::lang::ct("pn_tunel_fora").to_string());
        }
    }
    // 8c: the plugins' metrics (the auto-improvement's feedback). One
    // header line (the number active) + one sub-line per plugin (the
    // name, the calls, the errors). A plugin with errors is the one
    // the model should improve. The failed loads are flagged. Absent
    // field (an old daemon) = the section drops out (fail-soft)
    if let Some(p) = stats["plugins"].as_object() {
        let carregados = p["carregados"].as_array();
        if let Some(arr) = carregados {
            if !arr.is_empty() {
                l.push(crate::lang::cf1("pn_plugins", arr.len().to_string()));
                for pl in arr {
                    let name = pl["name"].as_str().unwrap_or("?");
                    let calls = pl["calls"].as_u64().unwrap_or(0);
                    let errors = pl["errors"].as_u64().unwrap_or(0);
                    l.push(crate::lang::cf3(
                        "pn_plugin",
                        name,
                        calls.to_string(),
                        errors.to_string(),
                    ));
                }
                // the failed loads (the user sees the missing crate, the
                // compile error — the house never hides)
                if let Some(fails) = p["falhados"].as_array() {
                    for f in fails {
                        if let Some(n) = f["name"].as_str() {
                            l.push(crate::lang::cf1("pn_plugin_falha", n));
                        }
                    }
                }
            }
        }
    }
    // 5.16t: the scheduled tasks (only when non-zero: the panel
    // is for the state that matters; the details are in `tarefas`).
    // Absent field = the line drops out (the same fail-soft as the
    // other sections: the panel never panics)
    if let Some(n) = stats["tarefas"].as_u64() {
        if n > 0 {
            l.push(crate::lang::cf1("pn_tarefas", n.to_string()));
            // 5.17.2: when the tasks last ran (and whether they
            // succeeded) — a sub-line under the count
            if let Some(ut) = stats["ultima_tarefa"].as_object() {
                l.push(crate::lang::cf2(
                    "pn_f_ultima",
                    crate::tasks::hms(ut["ts"].as_i64().unwrap_or(0)),
                    if ut["ok"].as_bool().unwrap_or(false) {
                        crate::lang::ct("pn_ok")
                    } else {
                        crate::lang::ct("pn_w_erro")
                    },
                ));
            }
        }
    }
    if let Some(n) = stats["alertas"].as_u64() {
        if n > 0 {
            l.push(crate::lang::cf1("pn_alertas", n.to_string()));
        }
    }
    l.push(String::new());
    match tools["mcp"].as_array() {
        None => l.push(crate::lang::ct("pn_mcp_sem").to_string()),
        Some(arr) if arr.is_empty() => l.push(crate::lang::ct("pn_mcp_nao").to_string()),
        Some(arr) => {
            l.push(crate::lang::cf1("pn_mcp_n", arr.len().to_string()));
            for s in arr {
                let name = s["nome"].as_str().unwrap_or("?");
                let active = s["ativo"].as_bool().unwrap_or(false);
                let n = s["ferramentas"].as_u64().unwrap_or(0);
                // 5.19d: the pause is a state of its own (the
                // server is alive; the switch is off)
                let st = if s["pausado"].as_bool().unwrap_or(false) {
                    crate::lang::ct("pn_pausado")
                } else if active {
                    crate::lang::ct("pn_ok")
                } else {
                    crate::lang::ct("pn_fora")
                };
                l.push(crate::lang::cf3("pn_mcp_srv", name, st, n.to_string()));
            }
        }
    }
    l.push(String::new());
    // 5.19a: no CWD (the web — it has no project) = the whole
    // project block is noise: it drops out. The TUI always sends
    // its CWD, so it keeps the block
    if !cwd.trim().is_empty() {
        let project = if project.trim().is_empty() {
            crate::lang::ct("pn_sem_marcador").to_string()
        } else {
            project.to_string()
        };
        l.push(crate::lang::cf1("pn_projeto", &project));
        l.push(crate::lang::cf1("pn_cwd", path_tail(cwd)));
    }
    l
}

/// 5.19e: the panel's row split + tone (pure, testable) — SHARED
/// by the TUI (the ratatui colors) and the web's sidebar (the
/// css classes): one decision, two skins. The tone's words come
/// from the table (ct), so they follow the active language:
/// green = good (closed/ok/idle), red = bad (down), yellow =
/// attention (OPEN/sleeping/active), plain = neutral, dim =
/// the sub-lines (2 spaces) and the lines without ":"
pub fn panel_row(s: &str) -> (String, String, &'static str) {
    if s.starts_with(' ') {
        return (String::new(), s.trim_start().to_string(), "dim");
    }
    match s.split_once(": ") {
        None => (String::new(), s.to_string(), "dim"),
        Some((label, value)) => {
            let tone = if value.contains(crate::lang::ct("pn_fora")) {
                "bad"
            } else if value.contains(crate::lang::ct("pn_w_open"))
                || value == crate::lang::ct("pn_w_dormir")
                || value.contains(crate::lang::ct("pn_w_ativos"))
                // 5.60 (B11): a pending authorization is the SAME
                // kind of "this needs you" as an open breaker — the
                // warn tone (the pre-5.60 line fell through to
                // "plain": invisible against the noise)
                || value.contains(crate::lang::ct("pn_auth_ate"))
            {
                "warn"
            } else if value == crate::lang::ct("pn_w_fechado")
                || value == crate::lang::ct("pn_ok")
                || value.ends_with(" ok")
                || value == crate::lang::ct("pn_w_quieto")
            {
                "ok"
            } else {
                "plain"
            };
            (label.to_string(), value.to_string(), tone)
        }
    }
}

/// 5.13 (T4 fix): the panel's style on the opencode model (the
/// user's MEASUREMENT: "prettier and more professional") —
/// dimmed label, value in the state's color (the decision is
/// panel_row; 5.19e moved it to the shared door)
fn panel_lines(lines: &[String]) -> Vec<Line<'static>> {
    lines
        .iter()
        .map(|s| {
            if s.is_empty() {
                return Line::default();
            }
            let (label, value, tone) = panel_row(s);
            if label.is_empty() {
                return Line::from(Span::styled(
                    s.clone(),
                    Style::default().add_modifier(Modifier::DIM),
                ));
            }
            let color = match tone {
                "bad" => Some(Color::Red),
                "warn" => Some(Color::Yellow),
                "ok" => Some(Color::Green),
                _ => None,
            };
            let mut st = Style::default();
            if let Some(c) = color {
                st = st.fg(c);
            }
            Line::from(vec![
                Span::styled(
                    format!("{label}: "),
                    Style::default().add_modifier(Modifier::DIM),
                ),
                Span::styled(value, st),
            ])
        })
        .collect()
}

/// 5.13 (T4): the panel's lines (the daemon answers in 10s; if
/// it is down, the panel says so — fail-soft, never panics)
fn info_lines(base: &str, project: &str, cwd: &str) -> Vec<String> {
    match (
        crate::get_json(base, "/v1/stats").ok(),
        crate::get_json(base, "/v1/tools").ok(),
    ) {
        (Some(s), Some(t)) => info_lines_from_data(&s, &t, project, cwd),
        (Some(s), None) => info_lines_from_data(&s, &serde_json::json!({}), project, cwd),
        (None, _) => vec![
            crate::lang::ct("pn_daemon_fora").to_string(),
            String::new(),
            crate::lang::cf1("pn_projeto", project),
            crate::lang::cf1("pn_cwd", cwd),
        ],
    }
}

/// 5.13 (T3): the extension of the selection by Shift+arrows
/// (pure, testable). `step` +1 = down, -1 = up (x `page`: 1 line
/// or 1 page). Without a selection: anchor on the 1st visible
/// line and start extending. The tip moves and the auto-scroll
/// (the new `back`) follows it: going down, the tip stays on the
/// last visible line; going up, on the 1st. That way the
/// selection passes the end of the page and reaches the end of
/// the conversation (the bug MEASURED by the user)
fn sel_move(
    sel: Option<[usize; 4]>,
    start: usize,
    vis: usize,
    total: usize,
    back: usize,
    step: i32,
    page: usize,
) -> (Option<[usize; 4]>, usize) {
    let vis = vis.max(1);
    let total = total.max(1);
    let delta = step * page.max(1) as i32;
    match sel {
        None => {
            if step < 0 {
                return (None, back);
            }
            let r1 = (start as i32 + 1).clamp(start as i32, (total - 1) as i32) as usize;
            (Some([start, 0, r1, 0]), back)
        }
        Some(s) => {
            let r1 = (s[2] as i32 + delta).clamp(s[0] as i32, (total - 1) as i32) as usize;
            let back = if r1 >= start + vis {
                // the tip went below the visible end: scroll down
                // until it is the last line (back = total - vis - start)
                (total.saturating_sub(vis)).saturating_sub((r1 - vis + 1).min(total.saturating_sub(vis)))
            } else if r1 < start {
                // the tip went above the visible start: scroll up
                // until it is the 1st line
                (total.saturating_sub(vis)).saturating_sub(r1)
            } else {
                back
            };
            (Some([s[0], s[1], r1, s[3]]), back)
        }
    }
}

/// build 5.3.3: the scroll bar's geometry (pure function,
/// testable): no overflow = None; with, the thumb's size
/// (proportional to vis/total, minimum 2) and the top row,
/// proportional to the window's position. The thumb never passes
/// the end of the bar
fn scrollbar(total: usize, vis: usize, start: usize) -> Option<(usize, usize)> {
    if vis == 0 || total <= vis {
        return None;
    }
    let thumb = ((vis * vis) / total).max(2).min(vis);
    let max_top = vis.saturating_sub(thumb);
    let top = start.saturating_mul(max_top) / (total - vis);
    Some((thumb, top))
}

/// build 5: the TUI's gate. Fails if there is no terminal (the
/// caller falls back to the text face). On any exit (normal,
/// error, Ctrl+C) the terminal returns to its previous state.
pub fn run(
    base: &str,
    cwd: &str,
    project: &str,
    marker: &str,
    cfg_file: &str,
) -> Result<()> {
    let res = run_inner(base, cwd, project, marker, cfg_file);
    let mut out = std::io::stdout();
    execute!(out, LeaveAlternateScreen, DisableMouseCapture).ok();
    disable_raw_mode().ok();
    res
}

fn run_inner(
    base: &str,
    cwd: &str,
    project: &str,
    marker: &str,
    cfg_file: &str,
) -> Result<()> {
    enable_raw_mode()?;
    let mut out = std::io::stdout();
    // build 5.3.3: mouse capture by the user (the wheel scrolls
    // the messages area). A measured and communicated trade-off:
    // in Windows Terminal the right-click-to-paste is no longer
    // the terminal's (the mouse becomes ours); Ctrl+V still pastes
    // (the console handles it below the mouse mode)
    execute!(out, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = ratatui::backend::CrosstermBackend::new(std::io::stdout());
    let mut terminal = ratatui::Terminal::new(backend)?;
    // the conversation logic runs on its own thread (the ask takes
    // 15-25s and the TUI has to keep drawing the "a pensar...")
    let ctx = format!(
        "TUI interativa. CWD: {cwd}{}",
        if project.is_empty() {
            String::new()
        } else {
            format!(". Projeto atual: {project} (detetado por {marker})")
        }
    );
    let base_own = base.to_string();
    let cwd_own = cwd.to_string();
    let cfg_own = cfg_file.to_string();
    let (tx, rx) = mpsc::channel::<Request>();
    // 5.13 (T4): the channel's clone for the panel thread (before
    // the original goes to the conversation thread)
    let tx_panel = tx.clone();
    std::thread::spawn(move || {
        let mut face = Remote { tx };
        let r = crate::conversation(
            &base_own,
            &mut face,
            &ctx,
            std::path::Path::new(&cwd_own),
            &cfg_own,
        );
        if let Err(e) = r {
            face.line(Tone::Error, &crate::lang::cf1("erro_2", e.to_string()));
        }
        face.tx.send(Request::End).ok();
    });
    // 5.13 (T4): the status panel — the thread updates the lines
    // every 10s (stats + tools). The Drop guard stops it on any
    // TUI exit (without this the live thread would prevent the
    // process from exiting)
    let base_p = base.to_string();
    let proj_p = project.to_string();
    let cwd_p = cwd.to_string();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    struct StopGuard(std::sync::Arc<std::sync::atomic::AtomicBool>);
    impl Drop for StopGuard {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    let _stop_guard = StopGuard(stop.clone());
    std::thread::spawn(move || {
        loop {
            let lines = info_lines(&base_p, &proj_p, &cwd_p);
            let _ = tx_panel.send(Request::Info(lines));
            // 10s, waking every second to check the stop (the TUI
            // exit does not get stuck in the sleep)
            for _ in 0..10 {
                if stop.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    });
    let mut tui = Tui::new();
    tui.base = base.to_string();
    // 5.12 (P2.2): the conversation RESTORE — the last exchanges
    // of this project in the daemon (the user does not lose the
    // conversation if the TUI closes/crashes; the conversation
    // persists in the RAW). Fail-soft: daemon down or error =
    // clean start (the one from before)
    if let Ok(v) = crate::get_json(base, &format!("/v1/sessao?cwd={cwd}")) {
        if let Some(trocas) = v.get("trocas").and_then(|t| t.as_array()) {
            for t in trocas {
                if let (Some(q), Some(a)) = (
                    t.get("pergunta").and_then(|x| x.as_str()),
                    t.get("resposta").and_then(|x| x.as_str()),
                ) {
                    if !q.trim().is_empty() && !a.trim().is_empty() {
                        tui.msg(Tone::User, q.to_string());
                        tui.msg(Tone::Body, a.to_string());
                    }
                }
            }
        }
    }
    tui.msg(
        Tone::Meta,
        crate::lang::ct("ajuda_dica").to_string(),
    );
    loop {
        while let Ok(p) = rx.try_recv() {
            tui.request(p);
        }
        if tui.done {
            break;
        }
        // build 5.3: drain ALL pending events before redrawing.
        // A paste is thousands of events; handling them one per
        // frame (50ms + draw) took minutes and made the screen
        // jitter. Human typing (one key per frame) does not
        // change; the paste arrives whole in one frame
        let mut has = crossterm::event::poll(Duration::from_millis(50)).unwrap_or(false);
        while has {
            match crossterm::event::read() {
                Ok(CEvent::Key(k)) => tui.key(k),
                // build 5.3.3: the mouse wheel scrolls the
                // messages (3 lines per notch; the clamp is in the
                // draw). Works with the focus anywhere — the wheel
                // is not ambiguous
                Ok(CEvent::Mouse(m)) => match m.kind {
                    MouseEventKind::ScrollUp => tui.back = tui.back.saturating_add(3),
                    MouseEventKind::ScrollDown => tui.back = tui.back.saturating_sub(3),
                    // 5.13 (fix, MEASURED by the user: "it would
                    // not let me paste the image"): the RIGHT click
                    // pastes the image from the clipboard (the
                    // same as F8/Ctrl+V). The mouse is captured by
                    // the TUI, so the terminal no longer does its
                    // own "paste" of the right click — the event
                    // arrived and nothing happened (the user's
                    // natural gesture)
                    MouseEventKind::Down(MouseButton::Right) => {
                        tui.paste_clipboard(false)
                    }
                    // build 5.5/5.9: the left button — ON the input
                    // box it positions the cursor (the 2-char "> "
                    // precedes the text); ON the messages area it
                    // STARTS/UPDATES the selection (the drag copies
                    // — the alternate screen + the capture removed
                    // the terminal's native selection); IN ANY
                    // OTHER ZONE it clears the selection. The
                    // wheel stays global
                    MouseEventKind::Down(MouseButton::Left)
                    | MouseEventKind::Drag(MouseButton::Left)
                    | MouseEventKind::Up(MouseButton::Left) => {
                        if let Ok(area) = terminal.size() {
                            // 5.13 (T4): the SAME rect as the draw
                            // (the panel occupies the right margin)
                            let (rect, _p) =
                                main_rect(area.width, area.height, tui.panel);
                            let (in_lines, _, _, mapping, _) =
                                input_box(&tui, rect.width as usize, MAX_IN);
                            // 5.16m: the card's height (the SAME
                            // math as the draw; 5.69: wrapped at
                            // the card's width, the border's 1 col)
                            let n_sel = tui.selection.as_ref().map_or(0, |s| {
                                selection_lines(
                                    s,
                                    (rect.width.saturating_sub(1)).max(1) as usize,
                                )
                                .len()
                                    + 1
                            });
                            let parts = screen_layout(
                                rect,
                                in_lines.len(),
                                todo_lines(&tui.todo).len(),
                                n_sel,
                            );
                            let box_rect = parts[4];
                            let msg_area = parts[1];
                            let in_box = point_in_area(
                                m.row,
                                m.column,
                                box_rect.x,
                                box_rect.y,
                                box_rect.width,
                                box_rect.height,
                            );
                            let in_messages = point_in_area(
                                m.row,
                                m.column,
                                msg_area.x,
                                msg_area.y,
                                msg_area.width,
                                msg_area.height,
                            );
                            match m.kind {
                                MouseEventKind::Down(MouseButton::Left) => {
                                    // 5.16m: while the card is up, a
                                    // click on an option row picks it;
                                    // the card swallows the click (it
                                    // is a decision, not the box/the
                                    // messages)
                                    let in_card = tui.selection.as_ref().is_some_and(|_s| {
                                        let r = parts[3];
                                        point_in_area(
                                            m.row, m.column,
                                            r.x, r.y, r.width, r.height,
                                        )
                                    });
                                    if in_card {
                                        if let Some(s) = &tui.selection {
                                            // 5.69: the SAME wrap
                                            // width as the draw (the
                                            // border's 1 col)
                                            let (total, opt_start) = selection_geom(
                                                &s.body,
                                                s.options.len(),
                                                s.body_max,
                                                (parts[3].width.saturating_sub(1)).max(1)
                                                    as usize,
                                            );
                                            // the border's title is
                                            // row 0; the content starts
                                            // at row 1
                                            let row = (m.row - parts[3].y) as usize;
                                            let i = row
                                                .saturating_sub(1)
                                                .saturating_sub(opt_start);
                                            if i < s.options.len() && row < 1 + total {
                                                tui.select_answer(Some(i));
                                            }
                                        }
                                        tui.in_clear_sel();
                                        tui.sel = None;
                                    } else if in_box {
                                        // 5.66: the full edit gestures
                                        // (the user's ask: edit the
                                        // question like in opencode) —
                                        // single click places the
                                        // cursor; a DOUBLE click (2nd
                                        // Down <350ms on the same
                                        // cell) selects the word; the
                                        // Drag extends the selection
                                        let (row, col) = (
                                            (m.row - box_rect.y) as usize,
                                            (m.column - box_rect.x)
                                                .saturating_sub(2)
                                                as usize,
                                        );
                                        let now_i = Instant::now();
                                        let dbl = match tui.in_down {
                                            Some((t0, r0, c0)) => {
                                                r0 == row
                                                    && c0 == col
                                                    && now_i.duration_since(t0)
                                                        < Duration::from_millis(350)
                                            }
                                            None => false,
                                        };
                                        if let Some(pos) = tui.in_logical(row, col, &mapping) {
                                            if dbl {
                                                tui.in_select_word(pos.0, pos.1);
                                            } else {
                                                tui.click(row, col, &mapping);
                                                tui.in_anchor = Some(pos);
                                                tui.in_sel = None;
                                            }
                                        }
                                        tui.in_down = Some((now_i, row, col));
                                        tui.sel = None;
                                    } else if in_messages {
                                        let r = tui.start.saturating_add(
                                            (m.row - msg_area.y) as usize,
                                        );
                                        // a click on the messages
                                        // drops the INPUT selection
                                        // (one selection at a time)
                                        tui.in_clear_sel();
                                        // 5.75: a click on the ACCORDION's
                                        // summary line toggles the block
                                        // (the OpenCode style; the 'e' key
                                        // serves the last one) — the
                                        // toggle wins (no point selection:
                                        // it would highlight a cell)
                                        let toggled = tui
                                            .disp_block
                                            .get(r)
                                            .copied()
                                            .flatten()
                                            .and_then(|mi| {
                                                tui.msgs
                                                    .get_mut(mi)
                                                    .and_then(|m| m.block.as_mut())
                                                    .map(|b| {
                                                        b.collapsed = !b.collapsed;
                                                    })
                                            })
                                            .is_some();
                                        if toggled {
                                            tui.sel = None;
                                        } else {
                                            let c = m.column.saturating_sub(msg_area.x) as usize;
                                            tui.sel = Some([r, c, r, c]);
                                        }
                                    } else {
                                        tui.in_clear_sel();
                                        tui.sel = None;
                                    }
                                }
                                MouseEventKind::Drag(MouseButton::Left) => {
                                    // 5.66: the INPUT drag extends the
                                    // selection from the anchor (the
                                    // Down set it)
                                    if in_box && tui.in_anchor.is_some() {
                                        if let Some(pos) = tui.in_logical(
                                            (m.row - box_rect.y) as usize,
                                            (m.column - box_rect.x).saturating_sub(2) as usize,
                                            &mapping,
                                        ) {
                                            tui.in_drag_to(pos.0, pos.1);
                                        }
                                    }
                                    // only drags if there is a
                                    // selection in progress (the
                                    // Down started it); outside the
                                    // area, the tip stays where it
                                    // was
                                    if let (Some(s), true) = (tui.sel, in_messages) {
                                        let r = tui.start
                                            .saturating_add((m.row - msg_area.y) as usize);
                                        let c = m.column.saturating_sub(msg_area.x) as usize;
                                        tui.sel = Some([s[0], s[1], r, c]);
                                    }
                                }
                                MouseEventKind::Up(MouseButton::Left) => {
                                    // 5.66: the input drag ends (the
                                    // selection STAYS — the user can
                                    // now type over it / Esc clears)
                                    tui.in_anchor = None;
                                    if let Some(s) = tui.sel.take() {
                                        if s[0] == s[2] && s[1] == s[3] {
                                            // short click: clears
                                        } else {
                                            // the same width as the
                                            // draw (text =
                                            // width-1, the scroll
                                            // bar occupies the last
                                            // column)
                                            let w = (msg_area.width.saturating_sub(1)).max(1)
                                                as usize;
                                            tui.copy_selection(s, w);
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                },
                Ok(_) => {}
                Err(_) => break,
            }
            has = crossterm::event::poll(Duration::from_millis(0)).unwrap_or(false);
        }
        draw(&mut terminal, &mut tui)?;
        if tui.done {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(l: &Line<'static>) -> String {
        l.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn markdown_makes_code_blocks() {
        let l = render_markdown("```\ncode x\n```");
        assert_eq!(l.len(), 1);
        assert!(text_of(&l[0]).contains("code x"));
    }

    #[test]
    fn markdown_shows_the_block_language() {
        let l = render_markdown("```rust\nlet x = 1;\n```");
        assert_eq!(l.len(), 2);
        assert_eq!(text_of(&l[0]), "[rust]");
        assert!(text_of(&l[1]).contains("let x = 1;"));
    }

    #[test]
    fn inline_makes_bold_and_code() {
        let s = inline("**a** b `c`");
        assert_eq!(s.len(), 3);
        assert!(s[0].style.add_modifier.contains(Modifier::BOLD));
        assert!(s[2].style.add_modifier.contains(Modifier::DIM));
        assert_eq!(s[0].content.as_ref(), "a");
        assert_eq!(s[1].content.as_ref(), " b ");
        assert_eq!(s[2].content.as_ref(), "c");
    }

    #[test]
    fn inline_without_markdown_is_one_span() {
        let s = inline("ola mundo");
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].content.as_ref(), "ola mundo");
    }

    #[test]
    fn markdown_makes_headings() {
        let l = render_markdown("# Titulo\n## Sub\n### Mais");
        assert_eq!(l.len(), 3);
        assert_eq!(text_of(&l[0]), "Titulo");
        assert_eq!(text_of(&l[2]), "Mais");
    }

    #[test]
    fn the_table_helpers_detect_the_gfm_form() {
        assert!(is_table_row("| Passo | Estado |"));
        assert!(is_table_row("| a | b |"));
        assert!(!is_table_row("no pipes"));
        assert!(!is_table_row("| only one"));
        assert!(is_table_sep("| --- | --- |"));
        assert!(is_table_sep("|:---|---:|"));
        assert!(!is_table_sep("| a | b |"));
    }

    #[test]
    fn markdown_makes_tables() {
        // the user's real table (the "passos 2 a 9"): header + separator
        // + rows. It must render as aligned lines (no raw pipes), the
        // header bold, a dim separator under it, and every line fit in
        // the budget (the draw's wrap never splits a table)
        let md = "| Passo | Estado |\n| --- | --- |\n| 2. Indexacao | Nao executada |\n| 3. Ler Docs | Nao executada |\n| 9. Opinião final | Nao executada |";
        let l = render_markdown(md);
        // 1 header + 1 separator + 3 data rows = 5 lines
        assert_eq!(l.len(), 5, "5 drawn lines for the table: {l:?}");
        let all: String = l.iter().map(text_of).collect::<Vec<_>>().join("\n");
        // no raw pipe-run (the GFM form is gone): every '|' is a single
        // frame char, separated by spaces (the pad)
        assert!(!all.contains("| -"), "the separator is not raw: {all}");
        assert!(all.contains("Passo"), "the header text is there: {all}");
        assert!(all.contains("Indexacao"), "a data cell is there: {all}");
        assert!(all.contains("Opini"), "the last row is there: {all}");
        // the header is bold
        assert!(l[0]
            .spans
            .iter()
            .any(|s| s.style.add_modifier.contains(Modifier::BOLD)));
        // the separator (line 1) is dim
        assert!(l[1]
            .spans
            .iter()
            .any(|s| s.style.add_modifier.contains(Modifier::DIM)));
        // every line fits in the table's budget (the wrap never splits it)
        for line in &l {
            let w: usize = line.spans.iter().map(|s| s.content.chars().count()).sum();
            assert!(w <= TABLE_MAX_W, "a table line overflows: {w} > {TABLE_MAX_W}");
        }
    }

    #[test]
    fn markdown_tables_in_code_blocks_are_plain() {
        // a pipe line INSIDE a code block is not a table (the code
        // block takes priority)
        let md = "```\n| a | b |\n| --- | --- |\n| 1 | 2 |\n```";
        let l = render_markdown(md);
        let all: String = l.iter().map(text_of).collect::<Vec<_>>().join("\n");
        // the code block renders each line with the "| " dim prefix
        assert!(all.contains("| a | b |"), "the pipe line is code, not a table: {all}");
    }

    #[test]
    fn markdown_wide_table_is_ellipsized() {
        // a very wide cell is ellipsized (the column is capped so the
        // whole row fits in the budget)
        let md = "| Col | Detalhe |\n| --- | --- |\n| A | uma descricao muito longa que nao deve caber na largura do chat |";
        let l = render_markdown(md);
        for line in &l {
            let w: usize = line.spans.iter().map(|s| s.content.chars().count()).sum();
            assert!(w <= TABLE_MAX_W, "the wide table line overflows: {w}");
        }
        // the long cell is ellipsized (it has the ellipsis char)
        let all: String = l.iter().map(text_of).collect::<Vec<_>>().join("\n");
        assert!(all.contains('…'), "the too-wide cell is ellipsized: {all}");
    }

    #[test]
    fn markdown_preserves_accents_and_chars() {
        // pt-PT with non-ASCII chars must not break the cursor
        // position (the advance is by char, not by byte)
        let s = inline("**ç** é `õ`");
        assert_eq!(s.len(), 3);
        assert!(s[0].style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(s[0].content.as_ref(), "ç");
        assert_eq!(s[1].content.as_ref(), " é ");
        assert_eq!(s[2].content.as_ref(), "õ");
    }

    // ===== build 5.3: wrap, multi-line box, paste =====

    fn chs(s: &str) -> Vec<(char, Style)> {
        s.chars().map(|c| (c, Style::default())).collect()
    }

    fn txt(w: &[(Vec<(char, Style)>, usize, usize)]) -> Vec<String> {
        w.iter()
            .map(|(c, _, _)| c.iter().map(|(x, _)| x).collect())
            .collect()
    }

    #[test]
    fn wrap_breaks_words_and_leads_with_no_space() {
        // "ola mundo bonito" with w=8: breaks at the last space
        // that fits; the following lines start with the word (no
        // space in front)
        let w = wrap(&chs("ola mundo bonito"), 8);
        assert_eq!(txt(&w), vec!["ola", "mundo", "bonito"]);
        // the mapping covers all the chars (contiguous, no holes)
        let end: usize = w.iter().map(|(_, s, c)| s + c).max().unwrap_or(0);
        assert_eq!(end, "ola mundo bonito".len());
    }

    #[test]
    fn wrap_cuts_unbreakable_tokens() {
        // a long URL has no spaces: cut by characters
        let w = wrap(&chs("abcdefghij"), 3);
        assert_eq!(txt(&w), vec!["abc", "def", "ghi", "j"]);
    }

    #[test]
    fn wrap_short_and_empty() {
        assert_eq!(txt(&wrap(&chs("oi"), 8)), vec!["oi"]);
        assert!(wrap(&[], 8).is_empty());
    }

    #[test]
    fn point_in_area_tests_the_borders() {
        // area at (x=2, y=3), 10x5
        assert!(point_in_area(3, 2, 2, 3, 10, 5));
        assert!(point_in_area(7, 11, 2, 3, 10, 5));
        assert!(!point_in_area(2, 2, 2, 3, 10, 5)); // above
        assert!(!point_in_area(8, 2, 2, 3, 10, 5)); // below
        assert!(!point_in_area(3, 1, 2, 3, 10, 5)); // left
        assert!(!point_in_area(3, 12, 2, 3, 10, 5)); // right
    }

    #[test]
    fn selection_text_copies_one_line_and_many() {
        let line_of = |s: &str| s.chars().collect::<Vec<char>>();
        let lines = vec![
            line_of("ola mundo"),
            line_of(""),
            line_of("a memoria"),
            line_of("e o fio"),
        ];
        // middle of a line
        assert_eq!(selection_text(&lines, 0, 4, 0, 9), "mundo");
        // several lines: inclusive at the ends (column 3 is the
        // space of "ola mundo"; column 7 passes the end of the
        // last line = the whole line) and the '\n' between the
        // lines
        assert_eq!(
            selection_text(&lines, 0, 3, 3, 7),
            " mundo\n\na memoria\ne o fio"
        );
        // the inverted ends (the backward drag) give the same
        assert_eq!(
            selection_text(&lines, 0, 3, 3, 7),
            selection_text(&lines, 3, 7, 0, 3)
        );
    }

    #[test]
    fn selection_text_clamps_beyond_the_end() {
        let lines = vec!["curta".chars().collect::<Vec<char>>()];
        // columns beyond the end of the line do not count
        assert_eq!(selection_text(&lines, 0, 2, 0, 99), "rta");
        // lines beyond the end do not either
        assert_eq!(selection_text(&lines, 0, 0, 5, 1), "curta");
        assert_eq!(selection_text(&[], 0, 0, 0, 1), "");
    }

    #[test]
    fn displayed_lines_is_what_the_user_sees() {
        let msgs = vec![Msg {
            tone: Tone::User,
            text: "ola".to_string(),
            block: None,
        }];
        // w=80: no break; the "tu" line has the tone's own
        // prefix — the important thing: the text arrives whole
        let disp = displayed_lines(&msgs, 80);
        assert!(disp.iter().any(|l| l.iter().collect::<String>().contains("ola")));
        // wide line break = the text breaks at the width
        let disp = displayed_lines(&msgs, 6);
        let all: String = disp
            .iter()
            .map(|l| l.iter().collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all.contains("ola"));
        assert!(disp.iter().all(|l| l.len() <= 6));
    }

    #[test]
    fn selected_line_highlights_only_the_range() {
        let chars = chs("abcdefghij");
        // no selection: a single span, no REVERSE
        let l = selected_line(&chars, None, 0);
        assert_eq!(l.spans.len(), 1);
        assert!(!l.spans[0].style.add_modifier.contains(Modifier::REVERSED));
        // selection on columns 2..=6 of line 0: the whole text
        // arrives, only the range stays in REVERSE
        let l = selected_line(&chars, Some([0, 2, 0, 6]), 0);
        let mut acc = String::new();
        let mut rev = String::new();
        for s in &l.spans {
            let t = s.content.as_ref();
            acc.push_str(t);
            if s.style.add_modifier.contains(Modifier::REVERSED) {
                rev.push_str(t);
            }
        }
        assert_eq!(acc, "abcdefghij");
        // inclusive at both ends: columns 2,3,4,5,6
        assert_eq!(rev, "cdefg");
        // another line: nothing highlighted
        let l = selected_line(&chars, Some([0, 2, 0, 6]), 1);
        for s in &l.spans {
            assert!(!s.style.add_modifier.contains(Modifier::REVERSED));
        }
        // selection over several lines: the middle line is whole
        // (the selection goes from line 0 to 2; line 1 is
        // interior)
        let l = selected_line(&chars, Some([0, 2, 2, 5]), 1);
        let rev: String = l
            .spans
            .iter()
            .filter(|s| s.style.add_modifier.contains(Modifier::REVERSED))
            .map(|s| s.content.as_ref().to_string())
            .collect();
        assert_eq!(rev, "abcdefghij");
    }

    #[test]
    fn the_box_shows_a_whole_long_line_wrapped() {
        // the screenshot bug: a long question stopped being seen.
        // Now: it breaks the width and the box grows (max 4)
        let mut t = Tui::new();
        let long_text = "qual e a diferenca entre recall e precision num sistema de retrieval";
        t.input = vec![long_text.to_string()];
        t.cur_line = 0;
        t.cur_col = long_text.len();
        let (lines, cur_disp, cur_col, _, _) = input_box(&t, 30, 4);
        assert!(lines.len() > 1, "tem de quebrar: {lines:?}");
        // the cursor at the end of the text stays on the last
        // drawn line
        assert_eq!(cur_disp, lines.len() - 1);
        assert_eq!(cur_col, lines[cur_disp].len());
        // no word is lost in the break (the break space is
        // consumed but not drawn)
        let orig: Vec<&str> = long_text.split(' ').collect();
        let joined = lines.join(" ");
        let drawn: Vec<&str> = joined.split(' ').filter(|s| !s.is_empty()).collect();
        assert_eq!(orig, drawn);
    }

    #[test]
    fn the_cursor_mid_a_long_line_stays_visible() {
        let mut t = Tui::new();
        let long_text = "uma pergunta muito longa que ocupa varias linhas do ecran certo";
        t.input = vec![long_text.to_string()];
        t.cur_line = 0;
        t.cur_col = 10; // near the start
        let (lines, cur_disp, _, _, _) = input_box(&t, 20, 4);
        // the window (4 lines) must contain the cursor's line
        assert!(cur_disp < lines.len());
    }

    #[test]
    fn backspace_at_line_start_joins_the_previous() {
        let mut t = Tui::new();
        t.input = vec!["ola".into(), "mundo".into()];
        t.cur_line = 1;
        t.cur_col = 0;
        t.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(t.input.len(), 1);
        assert_eq!(t.input[0], "olamundo");
        assert_eq!(t.cur_col, 3);
    }

    #[test]
    fn a_pasted_enter_becomes_a_line_and_does_not_send() {
        // burst: the Enter <30ms after the previous key (the
        // paste) must not fire the send
        let mut t = Tui::new();
        t.input = vec![String::new()];
        t.last_key = Instant::now(); // "just now"
        t.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        t.last_key = Instant::now(); // the burst continues
        t.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(t.input.len(), 2, "o Enter do paste vira linha");
        assert!(t.msgs.is_empty(), "nada foi enviado");
    }

    #[test]
    fn a_slow_enter_sends() {
        // the human Enter (>30ms after the last key) sends
        let mut t = Tui::new();
        t.input = vec!["ola".to_string()];
        t.cur_line = 0;
        t.cur_col = 3;
        t.last_key = Instant::now() - Duration::from_millis(100);
        t.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(t.msgs.len(), 1);
        assert_eq!(t.msgs[0].text, "ola");
        assert_eq!(t.input, vec![String::new()]);
    }

    #[test]
    fn shift_enter_makes_a_line_without_a_burst() {
        let mut t = Tui::new();
        t.input = vec!["x".to_string()];
        t.cur_line = 0;
        t.cur_col = 1;
        t.last_key = Instant::now() - Duration::from_millis(500);
        t.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
        assert_eq!(t.input.len(), 2);
        assert!(t.msgs.is_empty());
    }

    // ===== 5.66: the byte/char panics (MEASURED: the TUI panicked at
    // a click on a line with 'ç' — "byte index 110 is not a char
    // boundary") =====

    // the click maps a CHAR offset; cur_col is a BYTE offset. Before,
    // text[..target] sliced BYTES and panicked on multi-byte input
    #[test]
    fn a_click_on_a_multibyte_line_does_not_panic() {
        let mut t = Tui::new();
        // the 'ç' is 2 bytes: the char offsets around it are NOT byte
        // offsets
        t.input = vec!["o worker já foi apagado".to_string()];
        let mapping = vec![(0usize, 0usize, 0usize)];
        // click at drawn col 11 (the char after 'ç', a space)
        t.click(0, 11, &mapping);
        assert_eq!(t.cur_line, 0);
        let want = "o worker já foi apagado"
            .char_indices()
            .nth(11)
            .map(|(i, _)| i)
            .unwrap();
        assert_eq!(t.cur_col, want, "the byte offset of char 11");
        assert!(t.input[0].is_char_boundary(t.cur_col));
        // clicking past the end clamps to the full (byte) length
        t.click(0, 999, &mapping);
        assert_eq!(t.cur_col, t.input[0].len());
        // the next draw must not panic either (input_box slices
        // line[..cur_col])
        let _ = input_box(&t, 40, 4);
    }

    // Ctrl+Up/Down: the clamp must land on a CHAR boundary (a plain
    // min can land mid multi-byte char when jumping lines; the next
    // slice would panic)
    #[test]
    fn ctrl_up_down_clamps_to_a_char_boundary() {
        let mut t = Tui::new();
        // line 1 "aé" (boundaries 0,1,3), the cursor at 1 (a boundary
        // of the old line); line 0 "éa" (boundaries 0,2,3) — the
        // plain min would land at 1, MID the 'é'
        t.input = vec!["éa".to_string(), "aé".to_string()];
        t.cur_line = 1;
        t.cur_col = 1;
        t.key(KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL));
        assert_eq!(t.cur_line, 0);
        assert!(
            t.input[0].is_char_boundary(t.cur_col),
            "clamped column {} is a boundary",
            t.cur_col
        );
        assert_eq!(t.cur_col, 0, "'éa' has no boundary in (0, 1]");
        // the draw must not panic
        let _ = input_box(&t, 20, 4);
        // the round trip back
        t.key(KeyEvent::new(KeyCode::Down, KeyModifiers::CONTROL));
        assert_eq!(t.cur_line, 1);
        assert!(t.input[1].is_char_boundary(t.cur_col));
    }

    // boundary_at_most: the pure helper
    #[test]
    fn boundary_at_most_floors_to_the_previous_boundary() {
        assert_eq!(boundary_at_most("abc", 3), 3);
        assert_eq!(boundary_at_most("abc", 1), 1);
        assert_eq!(boundary_at_most("ábc", 1), 0, "mid 'á' floors to 0");
        assert_eq!(boundary_at_most("ábc", 2), 2, "the 'á' end is a boundary");
        assert_eq!(boundary_at_most("ábc", 99), 4, "past the end clamps (á=2 bytes)");
        assert_eq!(boundary_at_most("", 5), 0);
    }

    // ===== 5.66: the input editing (the user's ask: edit the
    // question as fluently as in opencode — mouse selection,
    // double-click word, drag, replace, word shortcuts) =====

    // the pure helpers first
    #[test]
    fn word_bounds_grabs_the_word_or_the_single_char() {
        assert_eq!(word_bounds("ola mundo", 1), Some((0, 3)));
        assert_eq!(word_bounds("ola mundo", 7), Some((4, 9)));
        assert_eq!(word_bounds("a_b c", 2), Some((0, 3)), "_ is a word char");
        assert_eq!(word_bounds("a b", 1), Some((1, 2)), "a space grabs itself");
        assert_eq!(word_bounds("abc", 99), Some((0, 3)), "past the end = the word");
        assert_eq!(word_bounds("", 0), None);
    }

    #[test]
    fn the_in_sel_helpers_are_pure_and_safe() {
        let input = vec!["linha um".to_string(), "linha dois".to_string()];
        // reversed endpoints normalize
        assert_eq!(
            normalize_in_sel([1, 2, 0, 4]),
            [0, 4, 1, 2]
        );
        // a two-line selection: to the end of line 0 + to col 3 of 1
        // ("linha um": the space is char 5, 'u' is char 6)
        let r = in_sel_ranges(&input, [0, 6, 1, 3]);
        assert_eq!(r, vec![(0, 6, 8), (1, 0, 3)]);
        // the text joins the logical slices with \n (the user copies
        // what they selected, wrapped or not)
        assert_eq!(in_sel_text(&input, [0, 6, 1, 3]), "um\nlin");
        // an empty/invalid selection gives nothing (no panic)
        assert!(in_sel_ranges(&input, [0, 2, 0, 2]).is_empty());
        assert!(in_sel_ranges(&input, [5, 0, 6, 1]).is_empty());
    }

    // the mask: input_box's 5th element marks the selected chars
    #[test]
    fn the_input_box_returns_the_selection_mask() {
        let mut t = Tui::new();
        t.input = vec!["hello world".to_string()];
        t.cur_line = 0;
        t.cur_col = 5;
        // no selection: the mask is all false — and ALWAYS parallel
        // to the drawn line (5.66b: the draw slices mask[..cur_col];
        // an empty row panicked at the first typed char, measured in
        // the field by the user)
        let (lines, _, _, _, mask) = input_box(&t, 40, 4);
        assert_eq!(mask[0].len(), lines[0].chars().count());
        assert!(mask[0].iter().all(|&b| !b));
        // select "world" (chars 5..10)
        t.in_sel = Some([0, 5, 0, 10]);
        let (lines, _, _, _, mask) = input_box(&t, 40, 4);
        let m = &mask[0];
        assert_eq!(m.len(), lines[0].chars().count());
        assert!((0..5).all(|i| !m[i]));
        assert!((5..10).all(|i| m[i]));
        assert!((10..11).all(|i| !m[i]));
    }

    // 5.66b: the draw's exact slicing pattern, at EVERY cursor
    // position, with and without a selection (the field panic was
    // mask[..1] on an empty row — the first typed char)
    #[test]
    fn the_draw_slicing_never_panics_on_the_mask() {
        let mut t = Tui::new();
        // multi-byte text: char count != byte count
        t.input = vec!["café çá".to_string()];
        t.cur_line = 0;
        // every valid cursor position (a char boundary — the 5.66
        // invariant: the writes only create boundaries; sanitize
        // repairs a desync before the draw)
        let bounds: Vec<usize> = t.input[0]
            .char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(t.input[0].len()))
            .collect();
        for &cc in &bounds {
            t.cur_col = cc;
            let (lines, cur_disp, cur_col, _, mask) = input_box(&t, 40, 4);
            let txt = &lines[cur_disp];
            let chs: Vec<char> = txt.chars().collect();
            // the invariant the draw relies on
            assert_eq!(
                mask[cur_disp].len(),
                chs.len(),
                "the mask row must be parallel to the drawn line"
            );
            let cc = cur_col.min(chs.len());
            // the exact slices of the draw (the 5.66b furo)
            let _before: Vec<bool> = mask[cur_disp][..cc].to_vec();
            let _after: Vec<bool> = mask[cur_disp][cc..].to_vec();
            // and the spans
            let _ = sel_runs(&chs[..cc], &mask[cur_disp][..cc], Style::default());
            let _ = sel_runs(&chs[cc..], &mask[cur_disp][cc..], Style::default());
        }
        // with a selection too
        t.in_sel = Some([0, 2, 0, 5]);
        for &cc in &bounds {
            t.cur_col = cc;
            let (lines, cur_disp, cur_col, _, mask) = input_box(&t, 40, 4);
            let cc = cur_col.min(lines[cur_disp].chars().count());
            let _before: Vec<bool> = mask[cur_disp][..cc].to_vec();
            let _after: Vec<bool> = mask[cur_disp][cc..].to_vec();
        }
    }

    // double-click (the method, not the mouse plumbing)
    #[test]
    fn the_double_click_selects_the_word() {
        let mut t = Tui::new();
        t.input = vec!["apaga o worker antigo".to_string()];
        t.in_select_word(0, 11); // on 'k' (inside "worker", chars 8..14)
        assert_eq!(t.in_sel, Some([0, 8, 0, 14]));
        assert_eq!(t.cur_col, "apaga o worker".len()); // the word's end
        // typing replaces the word (the rest of the line survives)
        t.key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
        assert_eq!(t.input[0], "apaga o n antigo");
        assert!(t.in_sel.is_none());
    }

    // the drag extends from the anchor (order-independent)
    #[test]
    fn the_drag_extends_the_selection_from_the_anchor() {
        let mut t = Tui::new();
        t.input = vec!["uma linha".to_string()];
        t.in_anchor = Some((0, 8));
        t.in_drag_to(0, 3); // backwards: stored raw, the readers
        // normalize
        assert_eq!(t.in_sel, Some([0, 8, 0, 3]));
        assert_eq!(in_sel_ranges(&t.input, [0, 8, 0, 3]), vec![(0, 3, 8)]);
        // a two-line drag
        t.input = vec!["abc".to_string(), "def".to_string(), "ghi".to_string()];
        t.in_anchor = Some((0, 1));
        t.in_drag_to(2, 2);
        assert_eq!(t.in_sel, Some([0, 1, 2, 2]));
        assert_eq!(in_sel_text(&t.input, [0, 1, 2, 2]), "bc\ndef\ngh");
    }

    // typing/erasing with a selection replaces it
    #[test]
    fn typing_with_a_selection_replaces_it() {
        let mut t = Tui::new();
        t.input = vec!["ola mundo".to_string()];
        t.in_sel = Some([0, 4, 0, 9]); // "mundo"
        t.key(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::NONE));
        assert_eq!(t.input[0], "ola X");
        assert_eq!(t.cur_col, 5, "after the replacement");
        // a multi-line selection collapses to one line + the text
        let mut t = Tui::new();
        t.input = vec!["abc".to_string(), "def".to_string(), "ghi".to_string()];
        t.in_sel = Some([0, 1, 2, 2]); // "bc\ndef\ngh"
        t.key(KeyEvent::new(KeyCode::Char('Z'), KeyModifiers::NONE));
        assert_eq!(t.input.len(), 1);
        assert_eq!(t.input[0], "aZi");
        // Backspace with a selection removes it
        let mut t = Tui::new();
        t.input = vec!["ola mundo".to_string()];
        t.in_sel = Some([0, 4, 0, 9]);
        t.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(t.input[0], "ola ");
        // Delete with a selection removes it
        let mut t = Tui::new();
        t.input = vec!["ola mundo".to_string()];
        t.in_sel = Some([0, 4, 0, 9]);
        t.key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
        assert_eq!(t.input[0], "ola ");
        // Esc drops the selection (and nothing else)
        let mut t = Tui::new();
        t.input = vec!["ola mundo".to_string()];
        t.in_sel = Some([0, 4, 0, 9]);
        t.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(t.in_sel.is_none());
        assert_eq!(t.input[0], "ola mundo", "the text is untouched");
    }

    // Ctrl+A / Ctrl+E: line start / end
    #[test]
    fn ctrl_a_and_ctrl_e_jump_to_the_line_edges() {
        let mut t = Tui::new();
        t.input = vec!["ola mundo".to_string()];
        t.cur_line = 0;
        t.cur_col = 5;
        t.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        assert_eq!(t.cur_col, 0);
        t.key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert_eq!(t.cur_col, 9);
        // with a multi-byte line, the end is the BYTE length
        let mut t = Tui::new();
        t.input = vec!["café".to_string()];
        t.cur_line = 0;
        t.cur_col = 0;
        t.key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert_eq!(t.cur_col, "café".len());
    }

    // Ctrl+arrow: word by word
    #[test]
    fn ctrl_arrows_jump_word_by_word() {
        let mut t = Tui::new();
        t.input = vec!["hello world foo".to_string()];
        t.cur_line = 0;
        t.cur_col = 0;
        t.key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));
        assert_eq!(t.cur_col, 5, "end of 'hello'");
        t.key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));
        assert_eq!(t.cur_col, 6, "on the space: it moves by one (emacs)");
        t.key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL));
        assert_eq!(t.cur_col, 11, "end of 'world'");
        t.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
        assert_eq!(t.cur_col, 6, "start of 'world'");
        t.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
        assert_eq!(t.cur_col, 5, "back over the space");
        t.key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
        assert_eq!(t.cur_col, 0, "start of 'hello'");
    }

    // Ctrl+Backspace / Ctrl+Delete: the word dies
    #[test]
    fn ctrl_backspace_and_ctrl_delete_eat_words() {
        let mut t = Tui::new();
        t.input = vec!["hello world".to_string()];
        t.cur_line = 0;
        t.cur_col = 11; // end
        t.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL));
        assert_eq!(t.input[0], "hello ", "the whole word, not one char");
        t.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL));
        assert_eq!(t.input[0], "hello", "the space run (one step)");
        t.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL));
        assert_eq!(t.input[0], "", "'hello'");
        let mut t = Tui::new();
        t.input = vec!["hello world".to_string()];
        t.cur_line = 0;
        t.cur_col = 0;
        t.key(KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL));
        assert_eq!(t.input[0], " world", "Ctrl+Delete eats 'hello'");
        // a word that CONTAINS the cursor dies whole
        let mut t = Tui::new();
        t.input = vec!["abcdef".to_string()];
        t.cur_line = 0;
        t.cur_col = 3;
        t.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::CONTROL));
        assert_eq!(t.input[0], "");
        t.key(KeyEvent::new(KeyCode::Delete, KeyModifiers::CONTROL));
        assert_eq!(t.input[0], "");
    }

    // Shift+arrow: the keyboard selection (the keyboard-only user
    // gets the same editor as the mouse)
    #[test]
    fn shift_arrows_select_like_the_mouse() {
        let mut t = Tui::new();
        t.input = vec!["ola mundo".to_string()];
        t.cur_line = 0;
        t.cur_col = 9; // at the end
        // three Shift+Left select "ndo" (the anchor is the position
        // BEFORE the first move)
        t.key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
        t.key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
        t.key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
        assert_eq!(t.in_sel, Some([0, 9, 0, 6]));
        assert_eq!(in_sel_text(&t.input, [0, 9, 0, 6]), "ndo");
        // a plain arrow CLEARS the selection and keeps moving
        t.key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        assert!(t.in_sel.is_none());
        assert_eq!(t.cur_col, 5);
        // Shift+Home selects to the start
        t.key(KeyEvent::new(KeyCode::Home, KeyModifiers::SHIFT));
        assert_eq!(t.in_sel, Some([0, 5, 0, 0]));
        // typing replaces the keyboard selection too ("ola m" -> "X")
        t.key(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::NONE));
        assert_eq!(t.input[0], "Xundo");
    }

    #[test]
    fn shift_ctrl_arrows_extend_word_by_word() {
        let mut t = Tui::new();
        t.input = vec!["hello world".to_string()];
        t.cur_line = 0;
        t.cur_col = 11; // at the end
        t.key(KeyEvent::new(
            KeyCode::Left,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ));
        assert_eq!(t.in_sel, Some([0, 11, 0, 6]), "the whole word");
        // the 2nd press is on the space: it moves by one (emacs)
        t.key(KeyEvent::new(
            KeyCode::Left,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ));
        assert_eq!(t.in_sel, Some([0, 11, 0, 5]), "…plus the space");
        // the 3rd press eats 'hello'
        t.key(KeyEvent::new(
            KeyCode::Left,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ));
        assert_eq!(t.in_sel, Some([0, 11, 0, 0]), "the whole line");
    }

    // the draw: the selected runs get the REVERSED modifier
    #[test]
    fn the_selected_runs_are_reversed_in_the_draw() {
        let chars: Vec<char> = "abc".chars().collect();
        let mask = vec![false, true, false];
        let spans = sel_runs(&chars, &mask, Style::default());
        assert_eq!(spans.len(), 3);
        assert!(!spans[0].style.add_modifier.contains(Modifier::REVERSED));
        assert!(spans[1].style.add_modifier.contains(Modifier::REVERSED));
        assert!(!spans[2].style.add_modifier.contains(Modifier::REVERSED));
        // a shorter mask is safe (the rest is unselected — merged
        // into one plain span)
        let spans = sel_runs(&chars, &[false], Style::default());
        assert_eq!(spans.len(), 1);
        assert!(!spans[0].style.add_modifier.contains(Modifier::REVERSED));
    }

    // the full pipeline: the selection survives a wrap (the mask
    // follows the chars across the drawn lines)
    #[test]
    fn the_selection_mask_survives_the_wrap() {
        let mut t = Tui::new();
        t.input = vec!["aa bb cc".to_string()];
        t.cur_line = 0;
        t.cur_col = 6;
        t.in_sel = Some([0, 0, 0, 8]); // the whole line
        let (lines, _, _, _, mask) = input_box(&t, 8, 4); // forces a wrap
        // every DRAWN char is selected (the wrap hides the leading
        // space of a segment — it is not drawn, so not counted)
        let drawn: usize = lines.iter().map(|l| l.chars().count()).sum();
        let total: usize = mask.iter().map(|m| m.iter().filter(|&&b| b).count()).sum();
        assert!(drawn >= 7, "it must wrap into several lines: {lines:?}");
        assert_eq!(total, drawn, "every drawn char is selected");
    }

    // ===== 5.16s: the input queue (the brain busy, the lines are
    // not lost — before they were shown as sent and dropped) =====

    #[test]
    fn a_send_while_busy_queues_the_line() {
        // no pending_input (an ask in progress) — the line is
        // queued, shown as sent, and the input is cleared
        let mut t = Tui::new();
        t.input = vec!["detalhe um".to_string()];
        t.cur_line = 0;
        t.cur_col = "detalhe um".len();
        t.send();
        assert_eq!(t.queue.len(), 1);
        assert_eq!(t.queue[0], "detalhe um");
        assert!(t.pending_input.is_none());
        assert_eq!(t.msgs.len(), 1, "a linha e visivel como enviada");
        assert_eq!(t.msgs[0].text, "detalhe um");
        assert_eq!(t.input, vec![String::new()], "o input fica limpo");
    }

    #[test]
    fn an_empty_enter_is_not_queued() {
        let mut t = Tui::new();
        t.input = vec![String::new()];
        t.send();
        assert!(t.queue.is_empty());
        assert!(t.msgs.is_empty());
    }

    #[test]
    fn queued_lines_are_delivered_in_order_at_the_next_inputs() {
        // the brain asks for input (twice: one ask per line) —
        // the queue drains in order and the LAST ask is the one
        // that waits for the user (the old behavior)
        let mut t = Tui::new();
        t.queue.push("primeira".to_string());
        t.queue.push("segunda".to_string());
        let (d1, r1) = mpsc::channel();
        t.request(Request::Input { dev: d1 });
        assert!(
            t.pending_input.is_none(),
            "entregue da fila: nao fica a espera do user"
        );
        assert_eq!(r1.recv().unwrap().unwrap(), "primeira");
        let (d2, r2) = mpsc::channel();
        t.request(Request::Input { dev: d2 });
        assert_eq!(r2.recv().unwrap().unwrap(), "segunda");
        // a THIRD ask is the one that finds the queue empty and
        // waits for the user (each queued line = one full ask)
        let (d3, r3) = mpsc::channel();
        t.request(Request::Input { dev: d3 });
        assert!(t.pending_input.is_some(), "fila esvaziada: espera do user");
        assert!(r3.try_recv().is_err(), "nada foi enviado a este");
    }

    #[test]
    fn an_empty_queue_keeps_the_old_behavior() {
        let mut t = Tui::new();
        let (d, _r) = mpsc::channel();
        t.request(Request::Input { dev: d });
        assert!(t.pending_input.is_some());
        assert!(t.queue.is_empty());
    }

    // ===== build 5.3.1: the measured panic (cursor in bytes vs chars) =====

    #[test]
    fn an_accent_at_line_end_does_not_break_the_cursor() {
        // The exact case from the user's screenshot: "ol" + "á".
        // The á is 2 bytes / 1 char; the cursor at the end stays
        // at offset 4 (bytes) but the drawn line has 3 CHARS — the
        // draw's split panicked with "range start index 4 out of
        // range for slice of length 3". Now the mapping is in
        // chars
        let mut t = Tui::new();
        t.input = vec!["olá".to_string()];
        t.cur_line = 0;
        t.cur_col = "olá".len(); // 4 bytes
        let (lines, cur_disp, cur_col, _, _) = input_box(&t, 30, 4);
        // the split that panicked, exactly as in the draw:
        let chs: Vec<char> = lines[cur_disp].chars().collect();
        let _before: String = chs[..cur_col].iter().collect();
        let _after: String = chs[cur_col..].iter().collect();
        // and the cursor is really at the end of the drawn line
        assert_eq!(cur_col, chs.len());
    }

    #[test]
    fn an_accent_mid_a_wrapped_line_stays_visible() {
        // accents in long text that wraps: the mapping has to be
        // contiguous (the cursor at any byte boundary lands on a
        // valid column of the drawn line)
        let mut t = Tui::new();
        let long_text = "está a correr o diagnóstico do kernel português?";
        t.input = vec![long_text.to_string()];
        t.cur_line = 0;
        for boundary in long_text.char_indices().map(|(i, _)| i) {
            t.cur_col = boundary;
            let (lines, cur_disp, cur_col, _, _) = input_box(&t, 12, 4);
            let chs: Vec<char> = lines[cur_disp].chars().collect();
            let _before: String = chs[..cur_col].iter().collect();
            let _after: String = chs[cur_col..].iter().collect();
        }
    }

    #[test]
    fn sanitize_fixes_a_column_beyond_the_end() {
        let mut t = Tui::new();
        t.input = vec!["ab".to_string()];
        t.cur_line = 0;
        t.cur_col = 99;
        t.sanitize();
        assert_eq!(t.cur_col, "ab".len());
        // and the box keeps working without a panic
        let (lines, cur_disp, cur_col, _, _) = input_box(&t, 30, 4);
        assert!(cur_col <= lines[cur_disp].len());
    }

    #[test]
    fn sanitize_fixes_a_line_beyond_the_end() {
        let mut t = Tui::new();
        t.input = vec!["a".to_string(), "b".to_string()];
        t.cur_line = 5;
        t.cur_col = 0;
        t.sanitize();
        assert_eq!(t.cur_line, 1);
    }

    #[test]
    fn a_pasted_cr_does_not_enter_the_input() {
        let mut t = Tui::new();
        t.key(KeyEvent::new(KeyCode::Char('\r'), KeyModifiers::NONE));
        assert_eq!(t.input, vec![String::new()]);
        assert_eq!(t.cur_col, 0);
    }

    #[test]
    fn a_newline_as_char_becomes_a_logical_line() {
        let mut t = Tui::new();
        t.input = vec!["a".to_string()];
        t.cur_col = 1;
        t.key(KeyEvent::new(KeyCode::Char('\n'), KeyModifiers::NONE));
        assert_eq!(t.input.len(), 2);
        assert_eq!(t.cur_line, 1);
        assert!(t.msgs.is_empty());
    }

    // ===== build 5.3.2: the 2nd panic (offset to all lines), the
    // space between messages, the scroll to the ends =====

    #[test]
    fn the_cursor_on_line_2_does_not_touch_shorter_line_1() {
        // The exact case from the user's screenshot: 2 lines in
        // the input, the 1st shorter than the cursor's offset on
        // the 2nd. The mapping applied the offset to ALL lines
        // (the out-of-bounds slice) and panicked with "byte index
        // 59 is out of bounds of 'a que ele armazena'". No panic
        // and the draw's split works:
        let mut t = Tui::new();
        t.input = vec![
            "a que ele armazena".to_string(),
            "os dados em forma de grafos onde os nos representam as entidades".to_string(),
        ];
        t.cur_line = 1;
        t.cur_col = 59; // valid on line 2, beyond line 1
        let (lines, cur_disp, cur_col, _, _) = input_box(&t, 30, 4);
        let chs: Vec<char> = lines[cur_disp].chars().collect();
        let _before: String = chs[..cur_col].iter().collect();
        let _after: String = chs[cur_col..].iter().collect();
        // the cursor stays inside the drawn line
        assert!(cur_col <= chs.len());
    }

    #[test]
    fn there_is_a_blank_line_between_messages() {
        // the user measured it on screen: without the space, the
        // answer glued to the next question and you could not see
        // where it ended
        let two = vec![
            Msg { tone: Tone::User, text: "ola".into(), block: None },
            Msg { tone: Tone::Body, text: "tudo bem".into(), block: None },
        ];
        let (l, _b) = message_lines(&two);
        assert_eq!(l.len(), 3, "tu + espaco + nous: {l:?}");
        assert!(l[1].spans.is_empty(), "a linha do meio e branca");
        let one = vec![Msg { tone: Tone::User, text: "ola".into(), block: None }];
        assert_eq!(message_lines(&one).0.len(), 1);
        assert!(message_lines(&[]).0.is_empty());
    }

    // 5.16p: the label and the text are separated by ':' (the user
    // measured it on screen: "you" glued to the text — a short
    // reply like "nao" was unreadable after the label)
    #[test]
    fn the_labels_are_separated_from_the_text_by_a_colon() {
        let two = vec![
            Msg { tone: Tone::User, text: "ola".into(), block: None },
            Msg { tone: Tone::Body, text: "tudo bem".into(), block: None },
        ];
        let (l, _b) = message_lines(&two);
        let user_txt: String = l[0]
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(
            user_txt == "tu:  ola" || user_txt == "you: ola",
            "a etiqueta tu/you e separada do texto por ':': {user_txt:?}"
        );
        let body_txt: String = l[2]
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert!(
            body_txt.starts_with("nous: "),
            "a etiqueta nous e separada do texto por ':': {body_txt:?}"
        );
        assert!(body_txt.ends_with("tudo bem"));
    }

    // ===== build 5.3.3: focus (user design) =====

    #[test]
    fn tab_toggles_the_focus() {
        let mut t = Tui::new();
        assert!(!t.focused);
        t.last_key = Instant::now() - Duration::from_millis(500);
        t.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert!(t.focused);
        t.last_key = Instant::now() - Duration::from_millis(500);
        t.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert!(!t.focused);
    }

    // 5.17.6: the tabs of a pasted table must not hijack the focus
    #[test]
    fn a_pasted_table_keeps_every_cell_and_the_focus() {
        // the MEASURED scenario (the user's payment plan): a burst
        // of rows "cell<TAB>cell<TAB>cell<ENTER>". Before the fix
        // each Tab toggled the focus and the answer pane swallowed
        // the alternating cells
        let mut t = Tui::new();
        t.input = vec![String::new()];
        t.last_key = Instant::now() - Duration::from_millis(500);
        let row = |t: &mut Tui, cells: &[&str], first: bool| {
            for (i, c) in cells.iter().enumerate() {
                if !first && i == 0 {
                    // the line break of the paste (a burst Enter)
                    t.last_key = Instant::now();
                    t.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                }
                t.last_key = Instant::now();
                for ch in c.chars() {
                    t.key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
                }
                if i + 1 < cells.len() {
                    t.last_key = Instant::now();
                    t.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
                }
            }
        };
        row(&mut t, &["1", "Normal", "2026-09-30", "Paga", "62,37"], true);
        row(&mut t, &["2", "Normal", "2026-10-31", "Paga", "62,75"], false);
        // every cell arrived, in order, separated (the space is the
        // tab's replacement) — nothing went to the answer pane
        assert_eq!(
            t.input,
            vec![
                "1 Normal 2026-09-30 Paga 62,37".to_string(),
                "2 Normal 2026-10-31 Paga 62,75".to_string(),
            ],
            "a tabela chegou rasgada: {:?}",
            t.input
        );
        assert!(!t.focused, "o paste roubou o foco");
        assert!(t.msgs.is_empty(), "nada foi enviado");
        // and the serialized text (what the brain receives) keeps
        // the lines
        assert_eq!(
            t.input_text(),
            "1 Normal 2026-09-30 Paga 62,37\n2 Normal 2026-10-31 Paga 62,75"
        );
    }

    #[test]
    fn in_answer_focus_the_arrows_scroll_line_by_line() {
        let mut t = Tui::new();
        t.focused = true;
        t.key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(t.back, 1);
        t.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(t.back, 0);
        // at the end it does not go negative
        t.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(t.back, 0);
    }

    #[test]
    fn in_answer_focus_pgup_pages_and_home_end_go_to_the_ends() {
        let mut t = Tui::new();
        t.focused = true;
        t.vis_rows = 20; // the page is half the area, minimum 5
        t.key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
        assert_eq!(t.back, 10, "pgup = meia pagina");
        t.key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        assert!(t.back > 1000, "home vai ao inicio de uma vez (clamp no desenho)");
        t.key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        assert_eq!(t.back, 0, "end volta ao fim");
    }

    #[test]
    fn in_answer_focus_typing_does_not_touch_the_prompt() {
        let mut t = Tui::new();
        t.focused = true;
        t.key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        t.key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(t.input, vec![String::new()]);
        assert!(t.msgs.is_empty());
        // Esc returns to the prompt
        t.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!t.focused);
    }

    #[test]
    fn in_prompt_focus_editing_and_history_keep_working() {
        let mut t = Tui::new();
        t.input = vec!["ola".to_string()];
        t.cur_col = 3;
        t.key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert_eq!(t.input[0], "olax");
        // up = history (the scroll no longer competes)
        t.history = vec!["pergunta anterior".to_string()];
        t.key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(t.input, vec!["pergunta anterior".to_string()]);
    }

    #[test]
    fn the_scroll_bar_exists_only_with_overflow() {
        assert!(scrollbar(10, 20, 0).is_none(), "sem overflow, sem barra");
        assert_eq!(scrollbar(20, 20, 0), None);
        // 100 lines, 20 visible: thumb of 4 (20*20/100)
        let (thumb, top) = scrollbar(100, 20, 0).unwrap();
        assert_eq!((thumb, top), (4, 0));
        // in the middle and at the end the thumb follows without
        // passing the end
        let (_, middle) = scrollbar(100, 20, 40).unwrap();
        let (thumb, end_top) = scrollbar(100, 20, 80).unwrap();
        assert!(middle > 0 && middle < 16);
        assert_eq!(end_top + thumb, 20, "no fim, o polegar encosta ao fundo");
    }

    // build 5.5: the click positions the cursor (measured user
    // feedback: only the arrows was too impractical)

    #[test]
    fn a_click_mid_line_positions_the_cursor() {
        let mut t = Tui::new();
        t.input = vec!["ola mundo".to_string()];
        t.cur_col = 8; // at the end
        let (_, _, _, mapping, _) = input_box(&t, 40, 4);
        // click after the 2nd drawn char ("ol|a mundo")
        t.click(0, 2, &mapping);
        assert_eq!(t.cur_line, 0);
        assert_eq!(t.cur_col, "ol".len());
        // what is typed next lands at the clicked point
        t.key(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::NONE));
        assert_eq!(t.input[0], "olXa mundo");
    }

    #[test]
    fn a_click_on_a_wrapped_line_maps_to_the_logical_line() {
        // the long logical line is wrapped into drawn lines: the
        // click on the 2nd drawn line positions the cursor on the
        // logical one, after the visible content of both
        let mut t = Tui::new();
        let long_text = "uma pergunta muito longa que ocupa varias linhas do ecran certo";
        t.input = vec![long_text.to_string()];
        let (lines, _, _, mapping, _) = input_box(&t, 20, 4);
        assert!(lines.len() > 1, "tem de quebrar: {lines:?}");
        t.click(1, lines[1].len(), &mapping);
        assert_eq!(t.cur_line, 0, "a linha quebrada e a mesma logica");
        // typing at the point: lands at the end of the 2nd visible
        // piece (before the break space, which exists on the
        // logical line)
        t.key(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::NONE));
        assert_eq!(
            t.input[0],
            "uma pergunta muito longa queX ocupa varias linhas do ecran certo"
        );
    }

    #[test]
    fn a_click_outside_the_window_does_not_touch_the_cursor() {
        let mut t = Tui::new();
        t.input = vec!["ola".to_string()];
        t.cur_col = 3;
        let (_, _, _, mapping, _) = input_box(&t, 40, 4);
        t.click(5, 0, &mapping); // row 5 does not exist in the box
        assert_eq!(t.cur_line, 0);
        assert_eq!(t.cur_col, 3);
    }

    #[test]
    fn a_click_returns_the_focus_to_the_prompt() {
        // the user is reading the answer (answer focus) and clicks
        // on the input: back to the prompt with the cursor at the
        // point
        let mut t = Tui::new();
        t.focused = true;
        t.input = vec!["ola mundo".to_string()];
        t.cur_col = 8;
        let (_, _, _, mapping, _) = input_box(&t, 40, 4);
        t.click(0, 3, &mapping);
        assert!(!t.focused);
        assert_eq!(t.cur_col, "ola".len());
    }

    // 5.11 (S4/S10): the brain's request — stream + meta lines +
    // End (the "sair" closes the TUI)

    #[test]
    fn a_meta_line_in_the_stream_closes_the_streamed_message() {
        let mut t = Tui::new();
        // 1st round in stream
        t.request(Request::Delta("vou ler o".into()));
        t.request(Request::Delta(" ficheiro".into()));
        assert!(t.in_stream);
        assert_eq!(t.msgs.last().unwrap().text, "vou ler o ficheiro");
        // the tool runs: meta line (before the fix, the 2nd
        // round's deltas appended HERE)
        t.request(Request::Line(Tone::Meta, "[ferramenta: file_read a.txt]".into()));
        assert!(!t.in_stream, "a linha meta encerra o stream");
        // 2nd round: new message, without touching the meta
        t.request(Request::Delta("mudei a linha".into()));
        assert!(t.in_stream);
        // the final text replaces only the last one
        t.request(Request::DeltaEnd("Feito: a linha mudou".into()));
        assert!(!t.in_stream);
        assert_eq!(t.msgs.len(), 3);
        assert_eq!(t.msgs[0].text, "vou ler o ficheiro");
        assert!(matches!(t.msgs[1].tone, Tone::Meta));
        assert_eq!(t.msgs[2].text, "Feito: a linha mudou");
    }

    #[test]
    fn a_delta_end_without_a_stream_creates_a_message() {
        let mut t = Tui::new();
        t.request(Request::DeltaEnd("resposta direta".into()));
        assert_eq!(t.msgs.len(), 1);
        assert_eq!(t.msgs[0].text, "resposta direta");
        assert!(!t.in_stream);
    }

    #[test]
    fn the_conversation_end_closes_the_tui() {
        let mut t = Tui::new();
        t.request(Request::End);
        assert!(t.done, "o Fim do fio da conversa fecha a TUI (S10)");
    }

    // 5.12 (P1.2): the conversation's plan (the fixed block)

    #[test]
    fn the_plan_block_is_replaced_wholesale() {
        let mut t = Tui::new();
        assert!(t.todo.is_empty());
        assert!(todo_lines(&t.todo).is_empty());
        t.request(Request::Todo(vec![
            ("ler o ficheiro".into(), "in_progress".into()),
            ("editar".into(), "pending".into()),
        ]));
        assert_eq!(t.todo.len(), 2);
        // header + the 2 tasks
        assert_eq!(todo_lines(&t.todo).len(), 3);
        // the 2nd call REPLACES (the tool sends the full list)
        t.request(Request::Todo(vec![("editar".into(), "done".into())]));
        assert_eq!(t.todo.len(), 1);
        // empty list = the block disappears
        t.request(Request::Todo(vec![]));
        assert!(t.todo.is_empty());
        assert!(todo_lines(&t.todo).is_empty());
    }

    #[test]
    fn the_plan_block_caps_at_seven_tasks() {
        let ts: Vec<(String, String)> = (0..10)
            .map(|i| (format!("tarefa {i}"), "pending".to_string()))
            .collect();
        // header + 7 + the "(+3 mais)" marker
        assert_eq!(todo_lines(&ts).len(), 9);
    }

    // ---------- 5.13 (T3): the selection by Shift+arrows ----------

    #[test]
    fn sel_move_starts_at_the_first_visible_lines() {
        // total 100, vis 20, window in the middle (start=50, back=30)
        let (sel, back) = sel_move(None, 50, 20, 100, 30, 1, 1);
        assert_eq!(sel, Some([50, 0, 51, 0]), "ancora na 1a visivel");
        assert_eq!(back, 30, "ainda nao ha motivo para scroll");
        // up without a selection = nothing
        let (sel, back) = sel_move(None, 50, 20, 100, 30, -1, 1);
        assert_eq!(sel, None);
        assert_eq!(back, 30);
    }

    #[test]
    fn sel_move_follows_the_scroll_to_the_end_of_the_conversation() {
        // the user's MEASUREMENT: the selection did not stop at
        // the end of the page
        let mut sel = Some([50, 0, 69, 0]); // the tip on the last visible
        let mut back = 30usize; // start=50, vis=20, total=100
        for _ in 0..35 {
            (sel, back) = sel_move(sel, 100 - 20 - back, 20, 100, back, 1, 1);
        }
        assert_eq!(sel, Some([50, 0, 99, 0]), "a ponta chega ao fim");
        assert_eq!(back, 0, "o fim da conversa e a pagina do fim");
    }

    #[test]
    fn sel_move_up_does_not_pass_the_anchor_and_the_scroll_follows() {
        // the tip is already on the anchor: it does not move
        let (sel, _) = sel_move(Some([10, 0, 10, 0]), 0, 20, 100, 0, -1, 5);
        assert_eq!(sel, Some([10, 0, 10, 0]));
        // up: the tip moves inside the window (start=30, vis=20)
        let (sel, back) = sel_move(Some([20, 0, 41, 0]), 30, 20, 100, 0, -1, 10);
        assert_eq!(sel, Some([20, 0, 31, 0]), "41-10; continua visivel");
        assert_eq!(back, 0);
        // more: the tip goes above the window and the scroll
        // follows it
        let (sel, back) = sel_move(Some([20, 0, 31, 0]), 30, 20, 100, 0, -1, 5);
        assert_eq!(sel, Some([20, 0, 26, 0]));
        assert_eq!(back, 54, "inicio' = 26 (100-20-54)");
    }

    // ---------- 5.13 (T4): the status panel ----------

    #[test]
    fn main_rect_hides_the_panel_on_narrow_screens() {
        let (r, p) = main_rect(120, 40, true);
        assert!(p, "ecra largo: painel a caber");
        assert_eq!(r.width, 90);
        let (r, p) = main_rect(40, 40, true);
        assert!(!p, "ecra estreito: o chat tem prioridade");
        assert_eq!(r.width, 40);
        let (r, p) = main_rect(120, 40, false);
        assert!(!p, "desligado com F3: sem painel");
        assert_eq!(r.width, 120);
    }

    #[test]
    fn info_lines_from_data_assembles_the_sections_and_is_fail_soft() {
        let stats = serde_json::json!({
            "modelos": {
                "preferred": "gpt-4o-mini",
                "metricas": {
                    "gpt-4o-mini": {"n": 157, "falhas": 11, "media_ms_sucesso": 11953}
                }
            },
            "breaker": {"abertos": []},
            "embed": {"modelo": "bge-m3-cpu", "disponivel": true},
            "claims_total": 12758,
            "pending_raw": 139,
            "a_dormir": false,
            "asks": 56
        });
        let tools = serde_json::json!({
            "mcp": [
                {"nome": "acme", "ferramentas": 63, "ativo": true},
                {"nome": "caido", "ferramentas": 0, "ativo": false}
            ]
        });
        let l = info_lines_from_data(&stats, &tools, "projeto-a", "C:\\x");
        let s = l.join("\n");
        assert!(s.contains("cerebro: gpt-4o-mini"), "{s}");
        // the user's MEASUREMENT: the metrics line broke at the
        // width of 30 — now it is a sub-line (<= 28 chars)
        assert!(s.contains("  157 chamadas, 11 falhas"), "{s}");
        assert!(s.contains("  media: 11953 ms"), "{s}");
        assert!(s.contains("breaker: fechado"), "{s}");
        assert!(s.contains("sono: activo"), "{s}");
        assert!(s.contains("  139 pendentes"), "{s}");
        assert!(s.contains("acme: ok (63 tools)"), "{s}");
        assert!(s.contains("caido: fora (0 tools)"), "{s}");
        assert!(s.contains("projeto: projeto-a"), "{s}");
        // the cwd is the last component (the path never fits in 30)
        assert!(s.contains("cwd: x"), "{s}");
        // NO line passes 28 chars (the panel's usable width) —
        // what caused the measured ugly draw
        assert!(
            l.iter()
                .all(|x| x.chars().count() <= 28),
            "uma linha passa de 28: {s}"
        );
        // an empty project does not leave the value blank
        let l2 = info_lines_from_data(&stats, &tools, "", "C:\\x");
        let s2 = l2.join("\n");
        assert!(s2.contains("projeto: (sem marcador)"), "{s2}");
        // 5.19a: no CWD (the web) = the project block drops out
        // (it is noise there: the web has no project)
        let l2b = info_lines_from_data(&stats, &tools, "", "");
        let s2b = l2b.join("\n");
        assert!(!s2b.contains("projeto:"), "{s2b}");
        assert!(!s2b.contains("cwd:"), "{s2b}");
        // fail-soft: the empty JSON does not panic (daemon out of
        // spec)
        let l = info_lines_from_data(&serde_json::json!({}), &serde_json::json!({}), "p", "c");
        let s = l.join("\n");
        assert!(s.contains("mcp: (sem dados)"), "{s}");
        assert!(s.contains("projeto: p"), "{s}");
    }

    // 5.19e: the row's split + tone (the shared decision of the
    // TUI's colors and the web's css classes)
    #[test]
    fn panel_row_splits_label_value_and_gives_the_tone() {
        let (l, v, t) = panel_row("breaker: fechado");
        assert_eq!((l.as_str(), v.as_str(), t), ("breaker", "fechado", "ok"));
        let (_, v, t) = panel_row("tunel: fora (a reiniciar)");
        assert_eq!((v.as_str(), t), ("fora (a reiniciar)", "bad"));
        let (_, v, t) = panel_row("breaker: 2 ABERTO(S)");
        assert_eq!((v.as_str(), t), ("2 ABERTO(S)", "warn"));
        let (_, v, t) = panel_row("sono: a dormir");
        assert_eq!((v.as_str(), t), ("a dormir", "warn"));
        let (_, v, t) = panel_row("fundo: 3 ativos");
        assert_eq!((v.as_str(), t), ("3 ativos", "warn"));
        let (_, v, t) = panel_row("embed: bge-m3-cpu ok");
        assert_eq!((v.as_str(), t), ("bge-m3-cpu ok", "ok"));
        let (l, v, t) = panel_row("fundo: quieto");
        assert_eq!((l.as_str(), v.as_str(), t), ("fundo", "quieto", "ok"));
        let (l, v, t) = panel_row("  139 pendentes");
        assert_eq!((l.as_str(), v.as_str(), t), ("", "139 pendentes", "dim"));
        // a line without ": " stays dim (the whole line is the value)
        let (l, v, t) = panel_row("sem dois pontos e espaco");
        assert_eq!((l.as_str(), v.as_str(), t), ("", "sem dois pontos e espaco", "dim"));
        let (l, v, t) = panel_row("cerebro: qwen-3.8-27b");
        assert_eq!((l.as_str(), v.as_str(), t), ("cerebro", "qwen-3.8-27b", "plain"));
    }

    // 5.19d: the pause is a state of its own in the panel (the
    // server is alive; the switch is off)
    #[test]
    fn info_lines_from_data_shows_the_paused_server_as_paused() {
        let tools = serde_json::json!({
            "mcp": [
                {"nome": "acme", "ferramentas": 5, "ativo": false, "pausado": true},
                {"nome": "outro", "ferramentas": 2, "ativo": true}
            ]
        });
        let s = info_lines_from_data(&serde_json::json!({}), &tools, "p", "c").join("\n");
        assert!(s.contains("acme: pausado (5 tools)"), "{s}");
        assert!(s.contains("outro: ok (2 tools)"), "{s}");
    }

    // 5.16t: the tasks/alerts lines — shown only when non-zero,
    // and absent fields (an old daemon) drop out silently
    #[test]
    fn info_lines_from_data_shows_tarefas_e_alertas_somente_nao_zeros() {
        let stats = serde_json::json!({"tarefas": 2, "alertas": 1});
        let l = info_lines_from_data(&stats, &serde_json::json!({}), "p", "c");
        let s = l.join("\n");
        assert!(s.contains("tarefas: 2"), "{s}");
        assert!(s.contains("alertas: 1"), "{s}");
        // zero = the lines stay out (the panel is for the state
        // that matters)
        let l2 = info_lines_from_data(&serde_json::json!({"tarefas": 0, "alertas": 0}), &serde_json::json!({}), "p", "c");
        let s2 = l2.join("\n");
        assert!(!s2.contains("tarefas:"), "{s2}");
        assert!(!s2.contains("alertas:"), "{s2}");
        // absent = out (the old daemon's payload)
        let l3 = info_lines_from_data(&serde_json::json!({}), &serde_json::json!({}), "p", "c");
        assert!(!l3.join("\n").contains("tarefas:"));
    }

    // 5.17.2: the background section (what is running now + the
    // last results + the heartbeat). Active = one line per item;
    // quiet = only the header; absent field (an old daemon) = the
    // section drops out (fail-soft)
    #[test]
    fn info_lines_from_data_shows_the_background_section() {
        let stats = serde_json::json!({
            "fundo": {
                "asks": 2,
                "tarefa": {"id": "t1", "segs": 45},
                "eval": true,
                "warmup": false,
                "procs": [
                    {"id": "proc-2", "estado": "a_correr", "codigo": -1, "segs": 180},
                    {"id": "proc-3", "estado": "perdido", "codigo": -1, "pid": 46184, "segs": 900},
                    {"id": "proc-1", "estado": "terminado", "codigo": 0, "segs": 600},
                    {"id": "proc-0", "estado": "morto", "codigo": -1, "segs": 700}
                ]
            },
            "ultima_tarefa": {"id": "t1", "ts": 1700000000, "ok": true},
            "tarefas": 1,
            "ultima_actividade": 1700000123
        });
        let l = info_lines_from_data(&stats, &serde_json::json!({}), "p", "c");
        let s = l.join("\n");
        // 2 asks + 1 task + eval + 1 running proc = 5
        assert!(s.contains("fundo: 5 ativos"), "{s}");
        assert!(s.contains("  pedidos em curso: 2"), "{s}");
        assert!(s.contains("  tarefa t1: 45s"), "{s}");
        assert!(s.contains("  eval a correr"), "{s}");
        assert!(s.contains("  proc-2: 3m"), "{s}");
        // 5.17.5: the lost process (a restart while it ran: the pid
        // is the check)
        assert!(s.contains("  proc-3: perdido, pid 46184"), "{s}");
        // the last results (at most the 2 most recent)
        assert!(s.contains("  proc-1: fim (c=0)"), "{s}");
        // the 3rd non-running one does not enter (the cap of 2)
        assert!(!s.contains("proc-0"), "the cap of 2 broke: {s}");
        // the heartbeat (the HH:MM is timezone-local: the prefix
        // only)
        assert!(s.contains("ultima atividade: "), "{s}");
        // the last task run, under the count
        assert!(s.contains("tarefas: 1"), "{s}");
        assert!(s.contains("  ultima: "), "{s}");
        assert!(
            l.iter().all(|x| x.chars().count() <= 28),
            "uma linha passa de 28: {s}"
        );
        // quiet: nothing running = only the header (no items)
        let stats2 = serde_json::json!({
            "fundo": {"asks": 0, "tarefa": null, "eval": false, "warmup": false, "procs": []}
        });
        let l2 = info_lines_from_data(&stats2, &serde_json::json!({}), "p", "c");
        let s2 = l2.join("\n");
        assert!(s2.contains("fundo: quieto"), "{s2}");
        assert!(!s2.contains("em curso"), "{s2}");
        // a failed last task run shows the error word
        let stats3 = serde_json::json!({
            "fundo": {"asks": 0, "tarefa": null, "eval": false, "warmup": false, "procs": []},
            "ultima_tarefa": {"id": "t9", "ts": 1700000000, "ok": false},
            "tarefas": 1
        });
        let l3 = info_lines_from_data(&stats3, &serde_json::json!({}), "p", "c");
        assert!(l3.join("\n").contains("  ultima: "), "{}", l3.join("\n"));
        assert!(l3.join("\n").contains("erro"), "{}", l3.join("\n"));
        // fail-soft: the field is absent (an old daemon) = no section
        let l4 = info_lines_from_data(&serde_json::json!({}), &serde_json::json!({}), "p", "c");
        assert!(!l4.join("\n").contains("fundo:"));
    }

    // 5.17.3: the bank's line (the auto-import's state: the last
    // sync's time, the consent's warning when it nears, the not
    // linked, the absent field = no line)
    #[test]
    fn info_lines_from_data_shows_the_bank_line() {
        let now = chrono::Utc::now().timestamp();
        // linked + a far consent: only the sync's time
        let stats = serde_json::json!({
            "banco": {
                "ligado": true,
                "ultimo_sync": 1700000000,
                "valid_until": now + 100 * 86_400,
                "obs": ""
            }
        });
        let s = info_lines_from_data(&stats, &serde_json::json!({}), "p", "c").join("\n");
        assert!(s.contains("banco: "), "{s}");
        assert!(!s.contains("expira"), "{s}");
        assert!(!s.contains("sem ligacao"), "{s}");
        // a near consent (< 14 days): the warning's line
        let stats2 = serde_json::json!({
            "banco": {"ligado": true, "ultimo_sync": 1700000000, "valid_until": now + 3 * 86_400}
        });
        let s2 = info_lines_from_data(&stats2, &serde_json::json!({}), "p", "c").join("\n");
        assert!(s2.contains("expira"), "{s2}");
        // not linked: the state's line
        let stats3 = serde_json::json!({"banco": {"ligado": false, "ultimo_sync": 0, "valid_until": 0}});
        let s3 = info_lines_from_data(&stats3, &serde_json::json!({}), "p", "c").join("\n");
        assert!(s3.contains("sem ligacao"), "{s3}");
        // absent (an old daemon): no line
        let s4 = info_lines_from_data(&serde_json::json!({}), &serde_json::json!({}), "p", "c").join("\n");
        assert!(!s4.contains("banco:"), "{s4}");
    }

    // 8c: the plugins' metrics in the panel (the auto-improvement's
    // feedback). The header (the number active) + one sub-line per
    // plugin (the name, the calls, the errors) + the failed loads.
    // Absent field (an old daemon) = no section (fail-soft)
    #[test]
    fn info_lines_from_data_shows_the_plugins_line() {
        // two loaded plugins (one with errors) + one failed load
        let stats = serde_json::json!({
            "plugins": {
                "carregados": [
                    {"name": "financas", "tools": 15, "provides": ["financas"], "calls": 10, "errors": 0, "avg_ms": 12, "last_ms": 8},
                    {"name": "readers", "tools": 1, "provides": ["readers"], "calls": 3, "errors": 1, "avg_ms": 40, "last_ms": 90}
                ],
                "falhados": [{"name": "quebrado", "reason": "compile error"}]
            }
        });
        let l = info_lines_from_data(&stats, &serde_json::json!({}), "p", "c");
        let s = l.join("\n");
        assert!(s.contains("plugins: 2"), "{s}");
        assert!(s.contains("financas"), "{s}");
        assert!(s.contains("readers"), "{s}");
        // the failed load is flagged
        assert!(s.contains("quebrado"), "{s}");
        // the lines never grow past 28 chars
        assert!(
            l.iter().all(|x| x.chars().count() <= 28),
            "uma linha passa de 28: {s}"
        );
        // absent (an old daemon): no section
        let s2 = info_lines_from_data(&serde_json::json!({}), &serde_json::json!({}), "p", "c").join("\n");
        assert!(!s2.contains("plugins:"), "{s2}");
        // empty (no plugins loaded): no header (the section drops out)
        let stats_empty = serde_json::json!({"plugins": {"carregados": [], "falhados": []}});
        let s3 = info_lines_from_data(&stats_empty, &serde_json::json!({}), "p", "c").join("\n");
        assert!(!s3.contains("plugins:"), "{s3}");
    }

    // 5.17.2: the compact durations (the panel's lines never grow)
    #[test]
    fn dur_disp_is_compact() {
        assert_eq!(dur_disp(0), "0s");
        assert_eq!(dur_disp(59), "59s");
        assert_eq!(dur_disp(60), "1m");
        assert_eq!(dur_disp(180), "3m");
        assert_eq!(dur_disp(3599), "59m");
        assert_eq!(dur_disp(3600), "1h");
        assert_eq!(dur_disp(86400), "1d");
        assert_eq!(dur_disp(200_000), "2d");
    }

    #[test]
    fn path_tail_returns_the_last_component() {
        assert_eq!(path_tail(r"C:\Users\voce\source\AI - Studies"), "AI - Studies");
        assert_eq!(path_tail(r"C:\x"), "x");
        assert_eq!(path_tail("/a/b/c"), "c");
        // root and empty: as is
        assert_eq!(path_tail(r"C:\"), "C:");
        assert_eq!(path_tail(""), "");
        // trailing separators do not count as a component
        assert_eq!(path_tail(r"C:\a\b\"), "b");
    }

    #[test]
    fn panel_lines_opencode_style_label_dim_value_colored() {
        let l = panel_lines(&[
            "breaker: fechado".to_string(),
            "  157 chamadas, 11 falhas".to_string(),
            "embed: bge-m3-cpu fora".to_string(),
            "breaker: 1 ABERTO(S)".to_string(),
            "sono: a dormir".to_string(),
            String::new(),
        ]);
        // dimmed label + value in green (fechado = good)
        assert!(
            l[0].spans[0].style.add_modifier.contains(Modifier::DIM),
            "o rotulo e DIM"
        );
        assert_eq!(l[0].spans[1].style.fg, Some(Color::Green));
        // sub-line: dimmed as a whole
        assert!(l[1].spans[0].style.add_modifier.contains(Modifier::DIM));
        // fora = red; ABERTO and a dormir = yellow
        assert_eq!(l[2].spans[1].style.fg, Some(Color::Red));
        assert_eq!(l[3].spans[1].style.fg, Some(Color::Yellow));
        assert_eq!(l[4].spans[1].style.fg, Some(Color::Yellow));
        // empty line = empty
        assert!(l[5].spans.is_empty());
    }

    // ---------- 5.13 (fix): the empty Enter does not refuse ----------

    #[test]
    fn an_empty_enter_with_a_pending_question_does_not_answer() {
        // MEASURED: the user did not see the prompt in the footer;
        // the habitual Enter (empty box) sent "" which the client
        // normalizes to "n" — a refusal in 2s without the user
        // deciding
        let mut t = Tui::new();
        let (tx, rx) = mpsc::channel::<String>();
        t.question = Some(("[shell] `x`? (s / n)".to_string(), tx));
        // Enter with the empty box: the question stays pending
        t.send();
        assert!(t.question.is_some(), "o Enter vazio nao responde");
        assert!(rx.try_recv().is_err(), "nada foi enviado ao daemon");
        // explicit text answers
        t.input = vec!["s".to_string()];
        t.send();
        assert!(t.question.is_none(), "a pergunta foi respondida");
        assert_eq!(rx.try_recv().ok().as_deref(), Some("s"));
    }

    // ---------- 5.13 (fix): the image paste ----------

    #[test]
    fn interpret_pasted_bitmap_saved_at_the_dest() {
        let dir = std::env::temp_dir().join("nous-teste-interpretar");
        let _ = std::fs::create_dir_all(&dir);
        let dest = dir.join("clip-x.png");
        std::fs::write(&dest, b"x").unwrap();
        assert_eq!(
            interpret_pasted("IMG", &dest),
            Pasted::Image(dest.to_string_lossy().into_owned())
        );
        // "IMG" without the file = the script failed = Nothing
        assert_eq!(
            interpret_pasted("IMG", &dir.join("inexistente.png")),
            Pasted::Nothing
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn interpret_pasted_copied_file_keeps_the_extension() {
        // the user's MEASUREMENT: copy a .jpg in Explorer and paste
        // — there is no bitmap in the clipboard, there is a file
        // (CF_HDROP)
        let dir = std::env::temp_dir().join("nous-teste-interpretar-arq");
        let _ = std::fs::create_dir_all(&dir);
        let file = dir.join("clip-x.jpg");
        std::fs::write(&file, b"x").unwrap();
        let s = format!("ARQ {}", file.to_string_lossy());
        assert_eq!(
            interpret_pasted(&s, &dir.join("clip-x.png")),
            Pasted::Image(file.to_string_lossy().into_owned()),
            "o caminho real (a extensao .jpg) e que conta p/ o mime"
        );
        // without the file = Nothing (never a phantom path)
        assert_eq!(
            interpret_pasted("ARQ C:\\nao\\existe.jpg", &dir.join("clip-x.png")),
            Pasted::Nothing
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn interpret_pasted_text_and_nothing() {
        assert_eq!(interpret_pasted("TXT", std::path::Path::new("x")), Pasted::Text);
        assert_eq!(
            interpret_pasted("NADA", std::path::Path::new("x")),
            Pasted::Nothing
        );
        assert_eq!(
            interpret_pasted("", std::path::Path::new("x")),
            Pasted::Nothing,
            "script que nao devolve nada = Nada"
        );
    }

    // ===== 5.16m: the selection card (the OpenCode style) =====

    fn sel(n: usize) -> Selection {
        let (tx, _rx) = mpsc::channel();
        Selection {
            title: "Titulo".to_string(),
            body: "linha1\nlinha2".to_string(),
            options: (0..n).map(|i| format!("opcao {i}")).collect(),
            cursor: 0,
            dev: tx,
            body_max: SELECT_BODY_MAX,
        }
    }

    #[test]
    fn the_card_lines_carry_body_options_and_hint() {
        let s = sel(3);
        let l = selection_lines(&s, 80);
        // body (2 lines) + blank + 3 options + blank + hint = 8
        assert_eq!(l.len(), 8);
        // the cursor's option (the 1st) is the highlighted one
        assert!(text_of(&l[3]).starts_with("> "));
        assert!(!text_of(&l[4]).starts_with("> "));
        assert_eq!(text_of(&l[4]), "opcao 1");
        // the last line is the navigation hint
        assert!(text_of(&l[7]).contains("enter"));
    }

    #[test]
    fn the_card_body_is_capped() {
        let mut s = sel(1);
        s.body = "a\nb\nc\nd\ne\nf".to_string();
        let l = selection_lines(&s, 80);
        // 4 body lines + "..." + blank + 1 option + blank + hint
        assert_eq!(l.len(), 9);
        assert_eq!(text_of(&l[4]), "...");
        // the geom agrees with the draw (the mouse uses it):
        // 4 body + "..." + blank + 1 option + blank + hint = 9
        let (total, opt_start) = selection_geom(&s.body, 1, s.body_max, 80);
        assert_eq!((total, opt_start), (9, 6));
        // a short body: no cap, the options right after
        let s2 = sel(2);
        let (total, opt_start) = selection_geom(&s2.body, 2, s2.body_max, 80);
        assert_eq!((total, opt_start), (7, 3));
    }

    // 5.69: the authorization's card — the measured TUI defect was
    // the command cut (60 chars in the tool line, the title's width
    // in the card, the body EMPTY). Now: a big body_max shows the
    // full text, and a long line WRAPS (the geom mirrors the draw)
    #[test]
    fn the_auth_card_shows_the_full_body_and_wraps() {
        let mut s = sel(5);
        s.body_max = 18;
        // 12 short lines: all shown, no "..."
        s.body = (0..12).map(|i| format!("linha {i}")).collect::<Vec<_>>().join("\n");
        let l = selection_lines(&s, 80);
        // 12 body + blank + 5 options + blank + hint = 20
        assert_eq!(l.len(), 20);
        assert!(text_of(&l[11]).contains("linha 11"));
        assert!(l.iter().all(|x| text_of(x) != "..."), "sem truncagem");
        let (total, opt_start) = selection_geom(&s.body, 5, s.body_max, 80);
        assert_eq!((total, opt_start), (20, 13));
        // a 120-char line at width 40: the wrap decides the rows
        let mut s2 = sel(2);
        s2.body_max = 18;
        s2.body = format!("{} e fim", "x".repeat(120));
        let l2 = selection_lines(&s2, 40);
        let (total, opt_start) = selection_geom(&s2.body, 2, s2.body_max, 40);
        // the geom agrees with the draw (the mouse's invariant)
        assert_eq!(total, l2.len());
        assert!(opt_start >= 3);
    }

    #[test]
    fn the_card_keys_move_confirm_and_cancel() {
        let (tx, _rx) = mpsc::channel();
        let mut t = Tui::new();
        let mut s = sel(3);
        s.dev = tx;
        t.selection = Some(s);
        // the prompt keys do NOT touch the prompt (the card is up)
        t.key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert_eq!(t.input, vec![String::new()]);
        // Down moves the cursor (wrapping), Up back
        t.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(t.selection.as_ref().unwrap().cursor, 1);
        t.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(t.selection.as_ref().unwrap().cursor, 2);
        t.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(t.selection.as_ref().unwrap().cursor, 0);
        // a digit picks directly
        t.key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE));
        assert!(t.selection.is_none());
        // and the choice is in the history (the user's message)
        assert_eq!(t.msgs.last().unwrap().text, "opcao 2");
    }

    #[test]
    fn the_card_esc_cancels_and_says_so() {
        let (tx, rx) = mpsc::channel::<Option<usize>>();
        let mut t = Tui::new();
        let mut s = sel(2);
        s.dev = tx;
        t.selection = Some(s);
        t.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(t.selection.is_none());
        assert_eq!(rx.recv().unwrap(), None);
        // the history shows the cancellation (not silence)
        assert_eq!(t.msgs.len(), 1);
    }

    #[test]
    fn the_card_enter_sends_the_cursor_choice() {
        let (tx, rx) = mpsc::channel::<Option<usize>>();
        let mut t = Tui::new();
        let mut s = sel(2);
        s.dev = tx;
        t.selection = Some(s);
        t.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        t.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(rx.recv().unwrap(), Some(1));
    }

    // ===== 5.75: the accordion (the OpenCode style, the user's
    // measured request: the summary line, the content on demand) =====

    fn accordion_msg(collapsed: bool) -> Msg {
        Msg {
            tone: Tone::Meta,
            text: "[ferramenta: run — ok (10ms)]".into(),
            block: Some(Block {
                content: "linha 1\nlinha 2\nlinha 3\nlinha 4\nlinha 5".into(),
                collapsed,
            }),
        }
    }

    #[test]
    fn the_accordion_collapses_and_expands() {
        // collapsed = the summary line only (the marker + the size)
        let msgs = vec![accordion_msg(true)];
        let (l, b) = message_lines(&msgs);
        assert_eq!(l.len(), 1, "collapsed: only the summary: {l:?}");
        let t = text_of(&l[0]);
        assert!(t.contains("▸"), "the collapsed marker: {t:?}");
        assert!(t.contains("5"), "the size (the 5 lines): {t:?}");
        // 5.76: the SELF-EXPLANATORY hint (the user measured he
        // could not tell the block was expandable)
        assert!(
            t.contains("abrir") || t.contains("expand"),
            "the hint says how to open it: {t:?}"
        );
        assert_eq!(b, vec![Some(0)], "the summary is the toggle target");
        // expanded = the summary + the full content
        let msgs = vec![accordion_msg(false)];
        let (l, b) = message_lines(&msgs);
        assert_eq!(l.len(), 6, "expanded: summary + 5 lines: {l:?}");
        let t = text_of(&l[0]);
        assert!(t.contains("▾"), "the expanded marker");
        assert!(
            t.contains("fechar") || t.contains("collapse"),
            "the hint flips to close: {t:?}"
        );
        assert_eq!(
            b,
            vec![Some(0), None, None, None, None, None],
            "only the summary toggles"
        );
        // the content's lines arrive whole (the copy sees them)
        let disp = displayed_lines(&msgs, 80);
        assert!(disp
            .iter()
            .any(|c| c.iter().collect::<String>() == "linha 4"));
    }

    #[test]
    fn the_block_request_makes_a_collapsed_message() {
        let mut t = Tui::new();
        t.request(Request::Block {
            tone: Tone::Meta,
            summary: "[ferramenta: run — ok (10ms)]".into(),
            content: "a\nb\nc".into(),
        });
        assert_eq!(t.msgs.len(), 1);
        assert!(t.msgs[0].block.is_some(), "a block msg");
        assert!(
            t.msgs[0].block.as_ref().unwrap().collapsed,
            "collapsed by default (the user's request: the summary first)"
        );
    }

    #[test]
    fn the_e_key_toggles_the_last_block_in_the_answer_focus() {
        let mut t = Tui::new();
        t.msgs.push(accordion_msg(true));
        // the answer's focus (TAB)
        t.last_key = Instant::now() - Duration::from_millis(500);
        t.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert!(t.focused);
        // 'e' (a human key, not a burst) expands
        t.last_key = Instant::now() - Duration::from_millis(500);
        t.key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
        assert!(
            !t.msgs[0].block.as_ref().unwrap().collapsed,
            "e expands the last block"
        );
        // and collapses again
        t.last_key = Instant::now() - Duration::from_millis(500);
        t.key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
        assert!(
            t.msgs[0].block.as_ref().unwrap().collapsed,
            "e collapses it again"
        );
    }

    // ===== 5.76: the queue's body (the dica that never reached
    // the daemon: a Windows path broke the hand-built JSON) =====

    #[test]
    fn the_queue_body_survives_paths_quotes_and_unicode() {
        // MEASURED (2026-12-23, the user's own dica): a path with
        // backslashes + double quotes. The old format! escaped only
        // the quotes -> "C:\Users\..." -> the invalid escape \U ->
        // the daemon answered 400 and the TUI discarded the error
        let msg = "a documentacao esta aqui: \"C:\\Users\\z004zz3y\\source\\Lysis\\Docs\"";
        let body = queue_body(msg);
        let v: serde_json::Value =
            serde_json::from_str(&body).expect("o corpo tem de ser JSON valido");
        assert_eq!(v["msg"], msg, "round-trip: o daemon le exatamente o que o user digitou");
        // newlines (the multi-line input) and accents too
        let msg2 = "linha 1\nlinha 2 — çãõ";
        let v2: serde_json::Value =
            serde_json::from_str(&queue_body(msg2)).expect("valid");
        assert_eq!(v2["msg"], msg2);
    }

    #[test]
    fn a_paste_burst_does_not_toggle_the_block() {
        // the pasted text is hundreds of keys in milliseconds: its
        // 'e' is not the user's intent (the same 5.3 burst rule)
        let mut t = Tui::new();
        t.msgs.push(accordion_msg(true));
        t.last_key = Instant::now() - Duration::from_millis(500);
        t.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert!(t.focused);
        // a burst: keys <30ms apart
        t.last_key = Instant::now();
        t.key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        t.key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
        assert!(
            t.msgs[0].block.as_ref().unwrap().collapsed,
            "the burst's 'e' does not expand"
        );
    }
}
