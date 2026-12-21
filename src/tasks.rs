//! 5.16t: the scheduled tasks of the daemon — the long-duration
//! work that survives the window closed and the restarts.
//!
//! Design (user's decisions, 16t):
//! - tasks.json in the data dir (the same pattern of the
//!   answer_cache_chat.json): the daemon loads it at startup ->
//!   the tasks survive a restart
//! - ONE scheduler thread in the daemon (pure code, a tick every
//!   30s): "which task is due?" -> each trigger = ONE NORMAL ASK
//!   (the exact same path as the chat: tools, routes, cache, RAW)
//!   in an ISOLATED session — a dedicated CWD per task (this
//!   module's task_cwd): the task sees its own previous runs and
//!   nothing of the user's conversation
//! - the alert is a tool call (`notify`): the signal is the call
//!   itself — zero vocabulary in the prompt
//!
//! This module is pure data + pure decisions (parse_freq, is_due,
//! the store): the LLM never sees a "scheduler" — it just calls
//! the tools. All the time is unix seconds (now_ts); the local
//! time appears only in the display (hms, daily_slot)

use crate::raw::now_ts;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// a task's frequency (structured: the parser is the only place
/// that understands the free text the model writes)
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "tipo")]
pub enum TaskFreq {
    /// every X minutes (the hours arrive as X*60)
    #[serde(rename = "intervalo")]
    Intervalo { minutos: i64 },
    /// every day at HH:MM (local time)
    #[serde(rename = "diario")]
    Diario { hora: u32, minuto: u32 },
}

/// one scheduled task (a line of tasks.json)
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Task {
    pub id: String,
    /// the user's text — the instruction sent on EVERY run (it is
    /// complete by itself: the run has no other context than the
    /// previous runs of this same task)
    pub texto: String,
    pub freq: TaskFreq,
    /// created at (unix ts)
    pub criada: i64,
    /// last run at (unix ts; 0 = never ran)
    pub ultima: i64,
    /// the last run's observation (the answer, or the error;
    /// truncated)
    pub obs: String,
}

/// an alert (the `notify` tool). In memory only: an alert is
/// consumed quickly (the TUI's panel shows it when open; the
/// scheduler's canvas page delivers it when closed)
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Alert {
    pub ts: i64,
    pub texto: String,
}

/// 5.60: the alerts' queue caps. The queue was unbounded (pushed by
/// the notify tool from every task run + the scheduler, cleared only
/// when a browser canvas opened or the user marked it read): a
/// periodic task calling `notify` each run grew it linearly forever,
/// and every 30s tick cloned + serialized it all. Cap = newest
/// ALERTS_CAP (the oldest drop) + a per-message length bound
pub const ALERTS_CAP: usize = 200;
pub const ALERT_TEXT_MAX: usize = 500;

/// 5.60: push an alert with the caps (the single door — every push
/// site goes through here). Returns true if an older alert was
/// dropped to make room
pub fn push_alert(q: &mut Vec<Alert>, texto: impl Into<String>) -> bool {
    let texto: String = texto.into();
    let texto: String = if texto.chars().count() > ALERT_TEXT_MAX {
        let t: String = texto.chars().take(ALERT_TEXT_MAX).collect();
        format!("{t}…")
    } else {
        texto
    };
    q.push(Alert { ts: now_ts(), texto });
    let dropped = q.len() > ALERTS_CAP;
    if dropped {
        let overflow = q.len() - ALERTS_CAP;
        q.drain(..overflow);
    }
    dropped
}

/// tasks.json in the data dir (loaded at startup -> it survives
/// the restart; fail-soft: a missing or corrupt file = no tasks,
/// the startup never fails for this)
/// 5.60: the tasks' cap (a task is a FULL LLM ask when due: the
/// number of scheduled asks bounds the cost, and a task whose
/// instruction lets the model create tasks compounds — without a
/// cap, "check X, schedule follow-ups" runs forever)
pub const MAX_TASKS: usize = 20;

pub struct TaskStore {
    path: PathBuf,
    tasks: Vec<Task>,
    /// 5.60: the load's error (a corrupt tasks.json — the file
    /// EXISTED but did not parse). The load stays fail-soft (the
    /// daemon boots), but the user must SEE that their tasks were
    /// dropped (the pre-5.60 path swallowed it: a half-written file
    /// = zero tasks, no log line)
    load_error: Option<String>,
}

impl TaskStore {
    pub fn open(data_dir: &Path) -> Self {
        let path = data_dir.join("tasks.json");
        let (tasks, load_error) = Self::read_file(&path);
        Self { path, tasks, load_error }
    }

    /// 5.60: the load's error, if the file existed but did not parse
    /// (the daemon logs it at boot — the tasks were dropped)
    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    fn read_file(path: &Path) -> (Vec<Task>, Option<String>) {
        let Ok(s) = std::fs::read_to_string(path) else {
            return (Vec::new(), None); // missing = the normal case
        };
        match serde_json::from_str(&s) {
            Ok(t) => (t, None),
            Err(e) => (Vec::new(), Some(format!("tasks.json corrupt: {e}"))),
        }
    }

    /// persist (fail-soft: a failed write drops only this update —
    /// the tasks of the running daemon stay in memory and the next
    /// write retries). 5.60: ATOMIC (tmp + rename) — a hard kill
    /// mid-write used to leave a half-written file that the next
    /// boot read as ZERO tasks (the user's schedule, gone, silent)
    pub fn save(&self) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let out = serde_json::to_string_pretty(&self.tasks)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        crate::fstools::write_atomic(&self.path, out)
    }

    pub fn len(&self) -> usize {
        self.tasks.len()
    }

    pub fn list(&self) -> Vec<&Task> {
        self.tasks.iter().collect()
    }

    pub fn get(&self, id: &str) -> Option<&Task> {
        self.tasks.iter().find(|t| t.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Task> {
        self.tasks.iter_mut().find(|t| t.id == id)
    }

    /// create (id `t<ts>`; a same-second collision gets a counter).
    /// 5.60: the cap — None when the store is full (the caller
    /// reports it; the model sees a clean error instead of a
    /// compounding schedule)
    pub fn add(&mut self, texto: &str, freq: TaskFreq) -> Option<&Task> {
        if self.tasks.len() >= MAX_TASKS {
            return None;
        }
        let now = now_ts();
        let mut id = format!("t{now}");
        let mut k = 2;
        while self.tasks.iter().any(|t| t.id == id) {
            id = format!("t{now}-{k}");
            k += 1;
        }
        self.tasks.push(Task {
            id,
            texto: texto.to_string(),
            freq,
            criada: now,
            ultima: 0,
            obs: String::new(),
        });
        Some(self.tasks.last().unwrap())
    }

    pub fn remove(&mut self, id: &str) -> bool {
        let n = self.tasks.len();
        self.tasks.retain(|t| t.id != id);
        self.tasks.len() < n
    }

    /// the due ones (the pure decision; the file's order)
    pub fn due(&self, now: i64) -> Vec<String> {
        self.tasks
            .iter()
            .filter(|t| is_due(&t.freq, t.ultima, now))
            .map(|t| t.id.clone())
            .collect()
    }
}

/// the task's dedicated CWD (the per-task session: the RAW's
/// session is isolated per CWD — the house's own mechanism,
/// 5.12 P2.1). It lives in the data dir: never inside a project
/// of the user
pub fn task_cwd(data_dir: &Path, id: &str) -> PathBuf {
    data_dir.join("tasks").join(id)
}

/// the free text of the frequency (what the model writes in the
/// tool call) -> structured. Accepted (pt + en, case-insensitive,
/// with or without the "a cada"/"every"):
/// - "a cada 15 min" / "15 min" / "a cada 2 h" / "2 horas"
///   ("every 15 min", "every 2 h")
/// - "diario 09:00" / "todos os dias 08:30" ("daily 09:00", a
///   bare "09:00" too — a clock is unambiguously a daily slot)
///   anything else = None (the tool returns the error to the model
///   with the expected formats; the loop continues)
pub fn parse_freq(s: &str) -> Option<TaskFreq> {
    let t = s.trim().to_lowercase();
    if t.is_empty() {
        return None;
    }
    // a clock (HH:MM) = a daily slot. The clock is the token with
    // the ':' (the hour digits sit BEFORE it); the remaining
    // tokens, if any, must be a known daily word (a free text
    // with a clock inside is NOT a frequency)
    if t.contains(':') {
        let mut tokens: Vec<&str> = t.split_whitespace().collect();
        let ci = tokens.iter().position(|tok| tok.contains(':'))?;
        let clock = tokens[ci];
        tokens.remove(ci);
        let prefix = tokens.join(" ");
        if !prefix.is_empty()
            && !matches!(
                prefix.as_str(),
                "diario" | "daily" | "dia" | "todos os dias" | "every day"
            )
        {
            return None;
        }
        let (h, m) = clock.split_once(':')?;
        let hora: u32 = h.trim().parse().ok()?;
        let minuto: u32 = m.trim().parse().ok()?;
        if !(0..=23).contains(&hora) || !(0..=59).contains(&minuto) {
            return None;
        }
        return Some(TaskFreq::Diario { hora, minuto });
    }
    // no clock = an interval: the unit decides (min or h)
    let t = t
        .strip_prefix("a cada")
        .or_else(|| t.strip_prefix("every"))
        .unwrap_or(&t)
        .trim()
        .to_string();
    let (num_s, unit) = t.rsplit_once(' ')?;
    let minutos = match unit.trim() {
        "min" | "mins" | "minuto" | "minutos" | "minute" | "minutes" => num_s.trim().parse().ok()?,
        "h" | "hora" | "horas" | "hour" | "hours" => num_s
            .trim()
            .parse::<i64>()
            .ok()?
            .checked_mul(60)?,
        _ => return None,
    };
    // 5.60: the cap. The input is the model's free text — "a cada
    // 9999999999999 min" used to parse: in a release build
    // `minutos*60` wrapped NEGATIVE, so is_due was true on EVERY
    // 30s tick (the ask re-ran forever, a self-DoS); in debug it
    // panicked inside the scheduler's tick. The cap (5 years of
    // minutes) is far above any real schedule and keeps the math
    // in range
    if !(1..=525_600).contains(&minutos) {
        return None;
    }
    Some(TaskFreq::Intervalo { minutos })
}

/// the "is it due" decision (pure; `now` is injected so the tests
/// don't depend on the wall clock). The INTERVALO: the last run +
/// the period <= now (a long run never double-triggers: `ultima`
/// is stamped at the START of the run). The DIARIO: today's slot
/// has passed and the last run was before it (one run per day,
/// even if the daemon was down at the slot's hour — it catches up
/// at the next tick, exactly once)
pub fn is_due(freq: &TaskFreq, ultima: i64, now: i64) -> bool {
    match freq {
        // 5.60: checked (parse_freq caps minutos at 5 years, but a
        // hand-edited tasks.json or a future unit must not be able
        // to overflow the i64 — a wrap would make the task due on
        // every tick)
        TaskFreq::Intervalo { minutos } => {
            // 5.60: a NON-POSITIVE interval is corrupted data (parse_freq
            // only produces positive ones; a hand-edited tasks.json can
            // carry a negative one). A negative step makes
            // `ultima + step <= now` true on EVERY tick (the task fires
            // forever) — refuse it: never due, no panic
            if *minutos <= 0 {
                return false;
            }
            ultima
                .checked_add(minutos.saturating_mul(60))
                .is_some_and(|d| d <= now)
        }
        TaskFreq::Diario { hora, minuto } => match daily_slot(*hora, *minuto) {
            Some(slot) => now >= slot && ultima < slot,
            None => false,
        },
    }
}

/// today's HH:MM (local time) as a unix ts — the "diario" slot.
/// None = an invalid clock (impossible: parse_freq validates)
pub fn daily_slot(hora: u32, minuto: u32) -> Option<i64> {
    let now = chrono::Local::now();
    now.date_naive()
        .and_hms_opt(hora, minuto, 0)?
        .and_local_timezone(chrono::Local)
        .latest()
        .map(|d| d.timestamp())
}

/// the user-facing display of the frequency (the TUI)
pub fn freq_display(f: &TaskFreq) -> String {
    match f {
        TaskFreq::Intervalo { minutos } => {
            if *minutos % 60 == 0 {
                format!("a cada {} h", minutos / 60)
            } else {
                format!("a cada {} min", minutos)
            }
        }
        TaskFreq::Diario { hora, minuto } => format!("diario {:02}:{:02}", hora, minuto),
    }
}

/// the local HH:MM of a unix ts (the display in the TUI)
pub fn hms(ts: i64) -> String {
    use chrono::TimeZone as _;
    chrono::Local
        .timestamp_opt(ts, 0)
        .latest()
        .map(|d| d.format("%H:%M").to_string())
        .unwrap_or_else(|| crate::raw::fmt_ts(ts))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("nous-tasks-test-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn parse_freq_intervalo_minutos() {
        for s in ["a cada 15 min", "15 min", "a cada 15 minutos", "every 15 minutes"] {
            assert_eq!(parse_freq(s), Some(TaskFreq::Intervalo { minutos: 15 }), "s={s}");
        }
        assert_eq!(
            parse_freq("45 mins"),
            Some(TaskFreq::Intervalo { minutos: 45 })
        );
    }

    #[test]
    fn parse_freq_intervalo_horas() {
        assert_eq!(parse_freq("a cada 2 h"), Some(TaskFreq::Intervalo { minutos: 120 }));
        assert_eq!(parse_freq("2 horas"), Some(TaskFreq::Intervalo { minutos: 120 }));
        assert_eq!(parse_freq("every 1 hour"), Some(TaskFreq::Intervalo { minutos: 60 }));
    }

    #[test]
    fn parse_freq_diario() {
        assert_eq!(
            parse_freq("diario 09:00"),
            Some(TaskFreq::Diario { hora: 9, minuto: 0 })
        );
        assert_eq!(
            parse_freq("todos os dias 08:30"),
            Some(TaskFreq::Diario { hora: 8, minuto: 30 })
        );
        assert_eq!(
            parse_freq("daily 17:45"),
            Some(TaskFreq::Diario { hora: 17, minuto: 45 })
        );
        // a bare clock is a daily slot (unambiguous)
        assert_eq!(
            parse_freq("09:05"),
            Some(TaskFreq::Diario { hora: 9, minuto: 5 })
        );
    }

    #[test]
    fn parse_freq_rejeita_invalido() {
        for s in [
            "",
            "   ",
            "15",
            "a cada 0 min",
            "-5 min",
            "diario 25:00",
            "diario 09:60",
            "reuni as 09:00",
            "15 x",
            "a cada",
        ] {
            assert_eq!(parse_freq(s), None, "s={s:?}");
        }
    }

    #[test]
    fn is_due_intervalo() {
        let f = TaskFreq::Intervalo { minutos: 5 };
        assert!(is_due(&f, 0, 300)); // 5 min after never running
        assert!(!is_due(&f, 0, 299));
        assert!(!is_due(&f, 1000, 1299)); // 299s after the last run
        assert!(is_due(&f, 1000, 1300)); // 300s
    }

    #[test]
    fn is_due_diario_com_o_relogio() {
        let now = now_ts();
        // today's 00:00 is in the past (unless it is exactly
        // 00:00): due if never ran; a run after the slot = not
        // due again (until tomorrow)
        let f = TaskFreq::Diario { hora: 0, minuto: 0 };
        if daily_slot(0, 0).unwrap() < now {
            assert!(is_due(&f, 0, now));
            assert!(!is_due(&f, now, now));
        }
        // today's 23:59: decided by the real comparison (both
        // branches are consistent with the slot)
        let f2 = TaskFreq::Diario { hora: 23, minuto: 59 };
        let slot = daily_slot(23, 59).unwrap();
        if now < slot {
            assert!(!is_due(&f2, 0, now));
        } else {
            assert!(is_due(&f2, 0, now));
        }
    }

    #[test]
    fn store_add_save_load_remove() {
        let dir = tmp_dir("crud");
        let mut s = TaskStore::open(&dir);
        assert_eq!(s.len(), 0);
        let t = s.add("verifica o inbox", TaskFreq::Intervalo { minutos: 15 }).unwrap();
        let id = t.id.clone();
        assert!(id.starts_with('t'));
        assert_eq!(s.len(), 1);
        s.save().unwrap();
        // a new store (a simulated restart): the same task
        let s2 = TaskStore::open(&dir);
        assert_eq!(s2.len(), 1);
        assert_eq!(s2.get(&id).unwrap().texto, "verifica o inbox");
        assert_eq!(
            s2.get(&id).unwrap().freq,
            TaskFreq::Intervalo { minutos: 15 }
        );
        // a corrupt file = empty (fail-soft: the startup never
        // fails) BUT the error is surfaced (the user's tasks were
        // dropped — the 5.60 fix: no longer a silent zero)
        std::fs::write(dir.join("tasks.json"), "{invalid").unwrap();
        let s_corrupt = TaskStore::open(&dir);
        assert_eq!(s_corrupt.len(), 0);
        assert!(s_corrupt.load_error().is_some(), "corrupt file must surface a load_error");
        // remove (a second remove = false)
        let mut s3 = TaskStore::open(&dir);
        let y = s3.add("y", TaskFreq::Intervalo { minutos: 5 }).unwrap();
        let y_id = y.id.clone();
        assert!(s3.remove(&y_id));
        assert!(!s3.remove(&y_id));
        s3.save().unwrap();
        assert_eq!(TaskStore::open(&dir).len(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn store_due_somente_os_que_estao() {
        let dir = tmp_dir("due");
        let mut s = TaskStore::open(&dir);
        let a = s.add("a", TaskFreq::Intervalo { minutos: 1 }).unwrap();
        let a_id = a.id.clone();
        s.get_mut(&a_id).unwrap().ultima = now_ts() - 30; // not due (30s < 60s)
        let b = s.add("b", TaskFreq::Intervalo { minutos: 1 }).unwrap();
        let b_id = b.id.clone();
        s.get_mut(&b_id).unwrap().ultima = now_ts() - 120; // due
        let due = s.due(now_ts());
        assert_eq!(due, vec![b_id]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 5.60: the model's free text can carry a huge interval. Before
    // the cap, "a cada 9999999999999 min" parsed: in a release build
    // `minutos*60` wrapped negative and is_due was true on EVERY
    // tick (a self-DoS); in debug it panicked the scheduler. Now the
    // parse rejects it (the cap is 5 years of minutes)
    #[test]
    fn parse_freq_rejects_overflow_intervals() {
        assert!(parse_freq("a cada 9999999999999 min").is_none());
        assert!(parse_freq("every 9999999999999 minutes").is_none());
        // the hours path already used checked_mul; keep it covered
        assert!(parse_freq("a cada 9999999999999 h").is_none());
        // a real schedule still parses
        assert_eq!(
            parse_freq("a cada 15 min"),
            Some(TaskFreq::Intervalo { minutos: 15 })
        );
        // the cap itself: 5 years is accepted, one above is not
        assert_eq!(
            parse_freq("a cada 525600 min"),
            Some(TaskFreq::Intervalo { minutos: 525_600 })
        );
        assert!(parse_freq("a cada 525601 min").is_none());
    }

    // 5.60: is_due must not overflow on a hand-edited tasks.json
    // (a unit/cap bypass). A huge stored interval stays due-once,
    // never every tick
    #[test]
    fn is_due_never_overflows_on_huge_interval() {
        let f = TaskFreq::Intervalo { minutos: i64::MAX / 2 };
        let now = now_ts();
        // never panics, and is a plain boolean decision
        let _ = is_due(&f, 0, now);
        // a wrapped (negative) interval from a corrupted file: due
        // at most once, not every tick
        let f2 = TaskFreq::Intervalo { minutos: -5 };
        assert!(!is_due(&f2, now - 100, now));
    }

    // 5.60: the cap — the store refuses the (MAX+1)th task so a
    // self-scheduling instruction cannot compound forever
    #[test]
    fn store_caps_the_number_of_tasks() {
        let dir = tmp_dir("cap");
        let mut s = TaskStore::open(&dir);
        for i in 0..MAX_TASKS {
            assert!(
                s.add(&format!("tarefa {i}"), TaskFreq::Intervalo { minutos: 1 }).is_some(),
                "task {i} should fit"
            );
        }
        assert!(
            s.add("a de mais", TaskFreq::Intervalo { minutos: 1 }).is_none(),
            "the cap must refuse the overflow task"
        );
        assert_eq!(s.len(), MAX_TASKS);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn freq_display_mostra_as_horas_em_h() {
        assert_eq!(
            freq_display(&TaskFreq::Intervalo { minutos: 120 }),
            "a cada 2 h"
        );
        assert_eq!(
            freq_display(&TaskFreq::Intervalo { minutos: 15 }),
            "a cada 15 min"
        );
        assert_eq!(
            freq_display(&TaskFreq::Diario { hora: 9, minuto: 5 }),
            "diario 09:05"
        );
    }

    #[test]
    fn task_cwd_isolado_por_id_e_na_data_dir() {
        // the base is an absolute temp path (the OS picks the
        // separator); the old hard-coded `C:\data` was a relative
        // path on Linux, so the cwd was NOT under `C:\data\tasks`
        let base = std::env::temp_dir().join("nous-task-cwd");
        let a = task_cwd(&base, "t1");
        let b = task_cwd(&base, "t2");
        assert_ne!(a, b);
        let tasks_dir = base.join("tasks");
        assert!(
            a.starts_with(&tasks_dir),
            "{:?} not under {:?}",
            a,
            tasks_dir
        );
        assert!(b.ends_with("t2"));
    }
}
