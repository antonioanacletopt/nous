/// RAW buffer: append-only log (v6). During the day it is only written; sleep
/// is what filters, classifies, and reorganizes. The read cursor lives in the
/// graph (Meta {key: "raw_cursor"}), so the log never needs to be touched.
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::io::Write;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct RawEntry {
    pub ts: i64,
    pub source: String,
    pub text: String,
    /// v8 (step 2): where the conversation came from (e.g.: "project 'AI - Studies'
    /// (directory C:\\...)") — old entries don't have it (None)
    #[serde(default)]
    pub context: Option<String>,
    /// track B (session memory): the RESPONSE side of the exchange
    /// (the RAW is the daemon's conversation log; old entries and
    /// captures without a response have None)
    #[serde(default)]
    pub answer: Option<String>,
    /// track B (session memory): the status of the ask (ok,
    /// abstained_coverage, ...) — None in old entries
    #[serde(default)]
    pub status: Option<String>,
}

/// track B (idempotency): the same message (same source, same
/// context, same text) within the window = resend (client retry;
/// measured in OpenCode: the message comes in once and the harness
/// re-injects it on re-announcements — if the daemon sees the same ask twice,
/// it should only count one conversation). Outside the window, repeating the
/// same question is a new conversation (the user repeats on purpose).
pub const DEDUP_WINDOW_SECS: i64 = 600;

pub struct RawLog {
    path: std::path::PathBuf,
}

impl RawLog {
    pub fn open(path: std::path::PathBuf) -> Self {
        Self { path }
    }

    pub fn append(&self, source: &str, context: Option<&str>, text: &str) -> Result<u64> {
        self.append_answer(source, context, text, None, None)
    }

    /// track B (session memory): append the exchange WITH the
    /// response — the RAW is the daemon's conversation log (shared
    /// by all routes) and the prompt's session block reads these
    /// pairs. Idempotency still keys on (source, context, text): a
    /// resend does not update the response of the original entry.
    pub fn append_answer(
        &self,
        source: &str,
        context: Option<&str>,
        text: &str,
        answer: Option<&str>,
        status: Option<&str>,
    ) -> Result<u64> {
        self.append_at(source, context, text, answer, status, now_ts())
    }

    /// append with an explicit ts (the public `append` uses now_ts;
    /// tests need to control time)
    fn append_at(
        &self,
        source: &str,
        context: Option<&str>,
        text: &str,
        answer: Option<&str>,
        status: Option<&str>,
        ts: i64,
    ) -> Result<u64> {
        // idempotency: resend within the window = no-op (no
        // write, no duplicate in the sleep)
        let is_resend = self.lines()?.iter().any(|e| {
            e.source == source
                && e.context.as_deref() == context
                && e.text == text
                && (0..DEDUP_WINDOW_SECS).contains(&(ts - e.ts))
        });
        if is_resend {
            return self.total();
        }
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let entry = RawEntry {
            ts,
            source: source.to_string(),
            text: text.to_string(),
            context: context.map(|c| c.to_string()),
            answer: answer.map(|a| a.to_string()),
            status: status.map(|s| s.to_string()),
        };
        let line = serde_json::to_string(&entry)?;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        writeln!(f, "{line}")?;
        self.total()
    }

    /// Entries not yet processed by the sleep (after line `after`).
    pub fn pending(&self, after: u64) -> Result<Vec<RawEntry>> {
        Ok(self.lines()?.into_iter().skip(after as usize).collect())
    }

    /// step 7 (RAW retention, Q17) + 5.40 (safe cleanup): moves the
    /// first `count` entries (those processed by the last sleep) to
    /// raw-archive.jsonl, leaving the buffer with only the pending
    /// ones. The file stays LOCAL (the RAW never leaves the machine,
    /// P3) and is the complete history for review.
    ///
    /// 5.40: SAFETY — the archive is APPEND-ONLY and the buffer is
    /// rewritten via tmp+rename. Before the rename, we verify:
    /// (a) the tmp file has exactly `rest.len()` lines, (b) the
    /// archive gained exactly `n` lines. If either check fails, the
    /// tmp is deleted and the original buffer is left untouched
    /// (no data loss, no partial archive). On Windows the rename
    /// can fail if the file is locked: we retry once after a short
    /// sleep, and if it still fails we return an error (the caller
    /// can retry next sleep; the entries are still in the buffer).
    pub fn archive_processed(&self, count: usize) -> Result<()> {
        if count == 0 {
            return Ok(());
        }
        let all = self.lines()?;
        let n = count.min(all.len());
        let (moved, rest) = all.split_at(n);
        let arch = self.path.with_file_name("raw-archive.jsonl");
        if let Some(parent) = arch.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // count the archive lines BEFORE the append (for the check)
        let arch_lines_before = self.count_lines(&arch);
        {
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&arch)?;
            for e in moved {
                writeln!(f, "{}", serde_json::to_string(e)?)?;
            }
        }
        // 5.40: verify the archive gained exactly n lines
        let arch_lines_after = self.count_lines(&arch);
        if arch_lines_after != arch_lines_before + n as u64 {
            anyhow::bail!(
                "archive integrity check failed: expected {} lines, found {} (gained {}, expected {})",
                arch_lines_before + n as u64,
                arch_lines_after,
                arch_lines_after - arch_lines_before,
                n
            );
        }
        // write the rest via tmp + rename (least likely to
        // collide with a concurrent CLI append)
        let mut out = String::new();
        for e in rest {
            out.push_str(&serde_json::to_string(e)?);
            out.push('\n');
        }
        let tmp = self.path.with_extension("jsonl.tmp");
        std::fs::write(&tmp, &out)?;
        // 5.40: verify the tmp has exactly rest.len() lines
        let tmp_lines = self.count_lines(&tmp);
        if tmp_lines != rest.len() as u64 {
            let _ = std::fs::remove_file(&tmp);
            anyhow::bail!(
                "buffer rewrite integrity check failed: expected {} lines, found {}",
                rest.len(),
                tmp_lines
            );
        }
        // 5.40: rename with one retry (Windows file lock)
        if std::fs::rename(&tmp, &self.path).is_err() {
            std::thread::sleep(std::time::Duration::from_millis(200));
            if std::fs::rename(&tmp, &self.path).is_err() {
                let _ = std::fs::remove_file(&self.path);
                if std::fs::rename(&tmp, &self.path).is_err() {
                    let _ = std::fs::remove_file(&tmp);
                    anyhow::bail!("buffer rename failed after retry (file locked?)");
                }
            }
        }
        Ok(())
    }

    /// 5.40: count the lines of a file (fail-soft: 0 if missing).
    fn count_lines(&self, path: &std::path::Path) -> u64 {
        std::fs::read_to_string(path)
            .map(|t| t.lines().count() as u64)
            .unwrap_or(0)
    }

    pub fn total(&self) -> Result<u64> {
        Ok(self.lines()?.len() as u64)
    }

    /// 5.12 (P2.2): the complete conversation history — the archive
    /// file (the entries the sleep already processed) + the current
    /// buffer, in chronological order. It is the source of the RESTORE
    /// of the conversation in the TUI (the user does not lose the
    /// conversation if the TUI closes/crashes): the conversation stays
    /// available even after the sleep
    pub fn history(&self) -> Result<Vec<RawEntry>> {
        let mut all = self.read_archive()?;
        all.extend(self.lines()?);
        Ok(all)
    }

    /// the archive file (append-only; never rewritten) — the oldest
    /// entries, already processed by the sleep
    fn read_archive(&self) -> Result<Vec<RawEntry>> {
        let arch = self.path.with_file_name("raw-archive.jsonl");
        if !arch.exists() {
            return Ok(Vec::new());
        }
        let text = std::fs::read_to_string(&arch)?;
        let mut out = Vec::new();
        for (i, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let e: RawEntry = serde_json::from_str(line)
                .map_err(|e| anyhow!("raw-archive.jsonl linha {}: {e}", i + 1))?;
            out.push(e);
        }
        Ok(out)
    }

    fn lines(&self) -> Result<Vec<RawEntry>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let text = std::fs::read_to_string(&self.path)?;
        let mut out = Vec::new();
        for (i, line) in text.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let e: RawEntry =
                serde_json::from_str(line).map_err(|e| anyhow!("raw.jsonl linha {}: {e}", i + 1))?;
            out.push(e);
        }
        Ok(out)
    }
}

pub fn now_ts() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Format epoch seconds as "YYYY-MM-DD HH:MM" (UTC) for context.
pub fn fmt_ts(ts: i64) -> String {
    let rem = ts.rem_euclid(86400);
    let (hh, mm) = (rem / 3600, (rem % 3600) / 60);
    let (y, m, d) = ts_civil(ts);
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}")
}

/// (Year, month, day) civil UTC from epoch seconds — the same days
/// conversion as fmt_ts (Hinnant), shared to avoid duplicating the
/// algorithm. The date bonus of retrieval 7 compares the claim's event_time
/// against the date anchored in the question with this.
pub fn ts_civil(ts: i64) -> (i64, i64, i64) {
    let days = ts.div_euclid(86400);
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

/// Simple parser of "YYYY-MM-DD" or "YYYY-MM-DD HH:MM" to epoch seconds.
/// Returns None if the format is not recognized (the model can write
/// free-form dates; in that case the baby has no "when").
pub fn parse_date(s: &str) -> Option<i64> {
    let s = s.trim();
    let (date, time) = match s.split_once('T').or_else(|| s.split_once(' ')) {
        Some((d, t)) => (d, t),
        None => (s, "00:00"),
    };
    let mut p = date.split('-');
    let y: i64 = p.next()?.parse().ok()?;
    let m: i64 = p.next()?.parse().ok()?;
    let d: i64 = p.next()?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let (hh, mm): (i64, i64) = match time.split_once(':') {
        Some((h, mi)) => (h.parse().ok()?, mi.parse().ok()?),
        None => (0, 0),
    };
    if !(0..=23).contains(&hh) || !(0..=59).contains(&mm) {
        return None;
    }
    let (y, m) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * m + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + hh * 3600 + mm * 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_raw() -> RawLog {
        let d = std::env::temp_dir().join(format!("raw-dedup-{}", std::process::id()));
        std::fs::create_dir_all(&d).ok();
        let _ = std::fs::remove_file(d.join("raw.jsonl"));
        RawLog::open(d.join("raw.jsonl"))
    }

    #[test]
    fn append_is_idempotent_within_window() {
        let log = tmp_raw();
        let t = now_ts();
        log.append_at("cli", Some("ctx"), "oi", None, None, t).unwrap();
        assert_eq!(log.total().unwrap(), 1);
        // resend (2s later; same source/ctx/text) = no-op
        let total = log.append_at("cli", Some("ctx"), "oi", None, None, t + 2).unwrap();
        assert_eq!(total, 1, "reenvio dentro da janela nao pode duplicar");
        assert_eq!(log.total().unwrap(), 1);
        // different source or context = distinct conversation
        log.append_at("cli", None, "oi", None, None, t + 3).unwrap();
        log.append_at("opencode", Some("ctx"), "oi", None, None, t + 4).unwrap();
        assert_eq!(log.total().unwrap(), 3);
        // outside the window = the user repeats on purpose: it is a new conversation
        log.append_at(
            "cli",
            Some("ctx"),
            "oi",
            None,
            None,
            t + DEDUP_WINDOW_SECS + 5,
        )
        .unwrap();
        assert_eq!(log.total().unwrap(), 4);
        let _ = std::fs::remove_file(log.path);
    }

    #[test]
    fn append_answer_keeps_pair_and_old_entries_parse() {
        // track B (session memory): the question+response pair stays in
        // the RAW (the daemon's conversation log) and the old entries
        // (without the fields) still parse (serde default)
        let d = std::env::temp_dir().join(format!("raw-sessao-{}", std::process::id()));
        std::fs::create_dir_all(&d).ok();
        let p = d.join("raw.jsonl");
        let _ = std::fs::remove_file(&p);
        // old entry (format without answer/status)
        std::fs::write(
            &p,
            "{\"ts\":1000,\"source\":\"cli\",\"text\":\"oi\"}\n",
        )
        .unwrap();
        let log = RawLog::open(p.clone());
        let all = log.lines().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].answer, None, "entrada antiga tem answer=None");
        assert_eq!(all[0].status, None);
        // complete pair
        log.append_answer("cli", Some("ctx"), "qual e o projeto?", Some("nous"), Some("ok"))
            .unwrap();
        let all = log.lines().unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[1].answer.as_deref(), Some("nous"));
        assert_eq!(all[1].status.as_deref(), Some("ok"));
        // resend with response = no-op (the original entry does not change)
        log.append_answer("cli", Some("ctx"), "qual e o projeto?", Some("OUTRA"), Some("ok"))
            .unwrap();
        let all = log.lines().unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[1].answer.as_deref(), Some("nous"));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn p22_history_is_archive_plus_buffer_in_order() {
        // 5.12 (P2.2): the complete history (the source of the restore of the
        // conversation in the TUI) = the archive (what the sleep already
        // processed) + the current buffer, in chronological order
        let d = std::env::temp_dir().join(format!("raw-p22-{}", std::process::id()));
        std::fs::create_dir_all(&d).ok();
        let p = d.join("raw.jsonl");
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_file(d.join("raw-archive.jsonl"));
        let log = RawLog::open(p.clone());
        log.append_answer("cli", Some("c1"), "p1", Some("r1"), None).unwrap();
        log.append_answer("cli", Some("c2"), "p2", Some("r2"), None).unwrap();
        // the sleep processes the 1st: it goes to the archive
        log.archive_processed(1).unwrap();
        // and the conversation continues in the buffer
        log.append_answer("cli", Some("c3"), "p3", Some("r3"), None)
            .unwrap();
        // the buffer only has the pending ones
        assert_eq!(log.total().unwrap(), 2);
        // the history has all three, in the order they happened
        let h = log.history().unwrap();
        assert_eq!(h.len(), 3);
        assert_eq!(h[0].text, "p1");
        assert_eq!(h[1].text, "p2");
        assert_eq!(h[2].text, "p3");
        // no archive file = only the buffer (same thing)
        let _ = std::fs::remove_file(d.join("raw-archive.jsonl"));
        let h = log.history().unwrap();
        assert_eq!(h.len(), 2);
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_dir_all(&d);
    }
}
