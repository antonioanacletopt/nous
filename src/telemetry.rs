/// Phase 1 (RAG plan): telemetry per LLM call + brain health.
///
/// - CallLog: one JSON line per LLM call in data/nous_llm_calls.jsonl
///   (stage, prompt hash, tokens, latency, success, error class).
///   NEVER the prompt text: only the hash (sha256, 8-hex) — the RAG
///   principle: the log stays local (and rotated), the graph stays clean,
///   and the hash allows grouping calls by template without storing
///   sensitive content.
/// - OpTracker: sliding window per operation (extract / classify /
///   answer). The brain becomes "unhealthy" with >=5 samples and >=50%
///   failures in the window (RAG lesson F7: without a minimum number of
///   samples, the learned behavior "looks adaptive and is worse").
///   Whoever sleeps or answers consults before spending the brain.
/// - TraceRing: the last 200 requests (ask/eval) with the ids of the
///   claims that entered the prompt — the answer to "why it grounded
///   (or not)".
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ----- LLM call log (rotated JSONL) -----

#[derive(Debug, Clone, Serialize)]
pub struct CallRecord {
    pub ts: i64,
    pub request_id: String,
    /// the pipeline operation that made the call (the caller's
    /// stage: answer, conversa, chat, extract, classify, ...;
    /// <stage>-parse for a parse failure of a JSON call)
    pub stage: String,
    /// sha256 of the prompt (the system text or the full body,
    /// 8-hex; empty in parse records)
    pub prompt_hash: String,
    pub user_chars: u64,
    pub latency_ms: u64,
    pub success: bool,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

const DEFAULT_MAX_LINES: u64 = 10_000;

pub struct CallLog {
    path: PathBuf,
    max_lines: u64,
    /// approximate in-memory counter (avoids reading the file on every
    /// call; the exact count only happens on rotation)
    count: Mutex<u64>,
    write_lock: Mutex<()>,
}

impl CallLog {
    pub fn new(path: PathBuf) -> Self {
        Self::with_max(path, DEFAULT_MAX_LINES)
    }

    pub fn with_max(path: PathBuf, max_lines: u64) -> Self {
        let count = Self::count_lines(&path);
        Self {
            path,
            max_lines,
            count: Mutex::new(count),
            write_lock: Mutex::new(()),
        }
    }

    fn count_lines(path: &Path) -> u64 {
        std::fs::read_to_string(path)
            .map(|t| t.lines().count() as u64)
            .unwrap_or(0)
    }

    pub fn record(&self, r: &CallRecord) {
        let _w = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut n = *self.count.lock().unwrap_or_else(|e| e.into_inner());
        if n >= self.max_lines {
            // rotation: keep the most recent half (the file is small
            // and this happens rarely — once per 10k calls)
            if let Ok(t) = std::fs::read_to_string(&self.path) {
                let lines: Vec<&str> = t.lines().collect();
                let keep_from = lines.len().saturating_sub((self.max_lines / 2) as usize);
                let mut s = lines[keep_from..].join("\n");
                if !s.is_empty() {
                    s.push('\n');
                }
                if std::fs::write(&self.path, s).is_ok() {
                    n = (lines.len() - keep_from) as u64;
                }
            }
        }
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            if let Ok(line) = serde_json::to_string(r) {
                let _ = writeln!(f, "{line}");
                n += 1;
            }
        }
        *self.count.lock().unwrap_or_else(|e| e.into_inner()) = n;
    }

    /// Number of lines in the file (for tests / verification).
    #[cfg(test)]
    pub fn file_lines(&self) -> u64 {
        Self::count_lines(&self.path)
    }
}

// ----- kernel health per operation -----

#[derive(Debug, Clone, Default, Serialize)]
pub struct StageStats {
    pub n: u64,
    pub ok: u64,
    pub err: u64,
    pub error_rate: f64,
    pub avg_ms: u64,
    pub max_ms: u64,
    pub unhealthy: bool,
}

/// sliding window per operation (RAG lessons: 600s window;
/// minimum number of samples before trusting a learned value)
const WINDOW_SECS: i64 = 600;
const MIN_SAMPLES: u64 = 5;
const UNHEALTHY_RATE: f64 = 0.5;

type OpSample = (i64, bool, u64);

#[derive(Clone)]
pub struct OpTracker {
    inner: Arc<Mutex<HashMap<String, VecDeque<OpSample>>>>,
}

impl Default for OpTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl OpTracker {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn record(&self, stage: &str, ok: bool, latency_ms: u64) {
        self.record_at(stage, now_ms(), ok, latency_ms);
    }

    /// variant with an explicit timestamp (window tests)
    pub fn record_at(&self, stage: &str, ts: i64, ok: bool, latency_ms: u64) {
        let mut h = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let v = h.entry(stage.to_string()).or_default();
        v.push_back((ts, ok, latency_ms));
        let cut = ts - WINDOW_SECS * 1000;
        while let Some(&(t, _, _)) = v.front() {
            if t < cut {
                v.pop_front();
            } else {
                break;
            }
        }
    }

    pub fn stats(&self, stage: &str) -> StageStats {
        let h = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = now_ms();
        let s = match h.get(stage) {
            Some(v) => compute(v.iter().copied(), now),
            None => StageStats::default(),
        };
        s
    }

    pub fn is_unhealthy(&self, stage: &str) -> bool {
        self.stats(stage).unhealthy
    }

    /// all observed operations (for /v1/stats), sorted
    pub fn all(&self) -> Vec<(String, StageStats)> {
        let h = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = now_ms();
        let mut stages: Vec<&String> = h.keys().collect();
        stages.sort();
        stages
            .into_iter()
            .map(|st| {
                let v = h.get(st).unwrap();
                (st.clone(), compute(v.iter().copied(), now))
            })
            .collect()
    }
}

fn compute<'a>(
    items: impl Iterator<Item = (i64, bool, u64)> + 'a,
    now: i64,
) -> StageStats {
    let cut = now - WINDOW_SECS * 1000;
    let mut s = StageStats::default();
    for (t, ok, ms) in items {
        if t < cut {
            continue;
        }
        s.n += 1;
        if ok {
            s.ok += 1;
        } else {
            s.err += 1;
        }
        s.avg_ms += ms;
        s.max_ms = s.max_ms.max(ms);
    }
    match s.avg_ms.checked_div(s.n) {
        Some(avg) => {
            s.avg_ms = avg;
            s.error_rate = s.err as f64 / s.n as f64;
        }
        None => {
            // n == 0: no samples in the window
            s.avg_ms = 0;
            s.error_rate = 0.0;
        }
    }
    s.unhealthy = s.n >= MIN_SAMPLES && s.error_rate >= UNHEALTHY_RATE;
    s
}

// ----- trace per request (ring 200) -----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestTrace {
    pub id: String,
    /// "ask" | "eval"
    pub kind: String,
    pub ts: i64,
    pub total_ms: u64,
    /// "ok" | "dont_know" | "brain_unhealthy" | "error"
    pub status: String,
    /// ids of the claims that entered the prompt (the "why it grounded")
    pub claim_ids: Vec<String>,
    pub prompt_chars: u64,
    pub user_chars: u64,
    /// 5.41: the tool loop's rounds (0 = no tools; the breakdown
    /// shows where the latency is)
    #[serde(default)]
    pub tool_rounds: u32,
    /// 5.41: the LLM's share of the total (the tool execution is
    /// the remainder)
    #[serde(default)]
    pub tool_llm_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

use serde::Deserialize;

pub struct TraceRing {
    inner: Mutex<VecDeque<RequestTrace>>,
}

impl Default for TraceRing {
    fn default() -> Self {
        Self::new()
    }
}

impl TraceRing {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(VecDeque::new()),
        }
    }

    pub fn push(&self, t: RequestTrace) {
        let mut q = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        q.push_back(t);
        while q.len() > 200 {
            q.pop_front();
        }
    }

    /// most recent first
    pub fn recent(&self, n: usize) -> Vec<RequestTrace> {
        let q = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        q.iter().rev().take(n).cloned().collect()
    }

    /// 5.40: every trace in the ring (newest last) — the retrieval
    /// tuner aggregates the window's latency from here.
    pub fn all(&self) -> Vec<RequestTrace> {
        let q = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        q.iter().cloned().collect()
    }
}

// ----- tests (RAG stance: exact shapes + false positives) -----

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("nous-telemetry-{tag}-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&d);
        d
    }

    #[test]
    fn calllog_rotation_keeps_half() {
        let d = tmp_dir("rot");
        let p = d.join("calls.jsonl");
        let log = CallLog::with_max(p.clone(), 10);
        for i in 0..15 {
            log.record(&CallRecord {
                ts: i,
                request_id: format!("r{i}"),
                stage: "answer".into(),
                prompt_hash: "abcd1234".into(),
                user_chars: 10,
                latency_ms: 100,
                success: true,
                prompt_tokens: 0,
                completion_tokens: 0,
                error: None,
            });
        }
        // 15 records with max 10: rotation fires when the file
        // already has 10 (keeps 5) and the file grows back to 10
        let n = log.file_lines();
        assert_eq!(n, 10, "a rotacao nunca deixa passar o max; havia {n}");
        let content = std::fs::read_to_string(&p).unwrap();
        // the oldest lines were left out
        assert!(!content.contains("\"r0\""));
        assert!(content.contains("\"r14\""));
    }

    #[test]
    fn tracker_not_unhealthy_with_few_failures() {
        let t = OpTracker::new();
        for _ in 0..4 {
            t.record("extract", false, 100);
        }
        assert!(!t.is_unhealthy("extract"), "4 falhas nao chegam (min 5)");
    }

    #[test]
    fn tracker_unhealthy_with_five_failures_in_window() {
        let t = OpTracker::new();
        for _ in 0..5 {
            t.record("extract", false, 100);
        }
        assert!(t.is_unhealthy("extract"));
        let s = t.stats("extract");
        assert_eq!(s.n, 5);
        assert_eq!(s.err, 5);
        assert!((s.error_rate - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn tracker_successes_dilute_below_threshold() {
        let t = OpTracker::new();
        // 2 failures + 4 successes = 40% < 50%: not unhealthy
        for _ in 0..2 {
            t.record("answer", false, 100);
        }
        for _ in 0..4 {
            t.record("answer", true, 100);
        }
        assert!(!t.is_unhealthy("answer"), "40% de falhas nao chega a 50%");
    }

    #[test]
    fn tracker_window_expires() {
        let t = OpTracker::new();
        let now = now_ms();
        // 5 old failures (outside the window)
        for _ in 0..5 {
            t.record_at("classify", now - 700_000, false, 100);
        }
        assert!(!t.is_unhealthy("classify"), "fora da janela de 600s");
        // and 5 recent ones: unhealthy
        for _ in 0..5 {
            t.record_at("classify", now, false, 100);
        }
        assert!(t.is_unhealthy("classify"));
    }

    #[test]
    fn ring_limits_to_200() {
        let r = TraceRing::new();
        for i in 0..250 {
            r.push(RequestTrace {
                id: format!("t{i}"),
                kind: "ask".into(),
                ts: i,
                total_ms: 1,
                status: "ok".into(),
                claim_ids: vec![],
                prompt_chars: 0,
                user_chars: 0,
                tool_rounds: 0,
                tool_llm_ms: 0,
                error: None,
            });
        }
        let rec = r.recent(200);
        assert_eq!(rec.len(), 200);
        assert_eq!(rec[0].id, "t249", "o mais recente primeiro");
        assert!(!rec.iter().any(|t| t.id == "t49"));
    }
}
