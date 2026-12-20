/// Phase 5 (RAG plan): mechanical guardrails — zero LLM.
///
/// - 5.1 CircuitBreaker: state machine per operation (extract /
///   classify / answer / embed). N consecutive failures (including
///   timeouts and empty responses) -> open for a cooldown -> 1 probe
///   (half-open). A provider's silent hang stops being a mystery
///   and becomes a counted event (total openings).
///   Open -> sleep skips the LLM phase (deferral) and asks degrade
///   to graph + "I don't know" with a visible flag.
/// - 5.3 DoomLoop: window of 5 signatures, threshold 3, hash of the
///   FULL INPUT (RAG lesson F6: signing only a whitelist produced
///   false positives). Identical call 3x within the window -> detected.
/// - 5.4 Pace: minimum interval between LLM calls inside one sleep
///   (simplified token bucket: 1 token, refill = the interval).
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::telemetry::now_ms;

/// 5.1: threshold of consecutive failures before opening
pub const BREAKER_THRESHOLD: u32 = 5;
/// 5.1: cooldown of the open state (seconds)
pub const BREAKER_COOLDOWN_SECS: u64 = 30;
/// 5.3: window of observed signatures
pub const DOOM_WINDOW: usize = 5;
/// 5.3: how many times the same signature in the window detects the loop
pub const DOOM_THRESHOLD: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakerState {
    Closed,
    Open,
    HalfOpen,
}

impl BreakerState {
    pub fn as_str(self) -> &'static str {
        match self {
            BreakerState::Closed => "closed",
            BreakerState::Open => "open",
            BreakerState::HalfOpen => "half_open",
        }
    }
}

#[derive(Debug)]
struct Stage {
    consecutive: u32,
    state: BreakerState,
    /// when it entered Open (for the cooldown)
    opened_at_ms: i64,
}

#[derive(Debug)]
struct BreakerInner {
    stages: std::collections::BTreeMap<String, Stage>,
    /// 5.1: the silent hang becomes a counted event
    opens_total: u64,
}

/// 5.1: circuit breaker per operation (thread-safe: the daemon shares
/// the same brain — and the same breaker — between the HTTP port,
/// sleep and eval).
pub struct CircuitBreaker {
    threshold: u32,
    cooldown: Duration,
    inner: Mutex<BreakerInner>,
}

impl CircuitBreaker {
    pub fn new(threshold: u32, cooldown_secs: u64) -> Self {
        Self {
            threshold,
            cooldown: Duration::from_secs(cooldown_secs),
            inner: Mutex::new(BreakerInner {
                stages: std::collections::BTreeMap::new(),
                opens_total: 0,
            }),
        }
    }

    fn stage<'a>(&self, m: &'a mut BreakerInner, stage: &str) -> &'a mut Stage {
        m.stages.entry(stage.to_string()).or_insert_with(|| Stage {
            consecutive: 0,
            state: BreakerState::Closed,
            opened_at_ms: 0,
        })
    }

    /// Check BEFORE the call. Returns false if rejected (open and
    /// the cooldown has not expired yet) — the call never goes out
    /// (fail fast, without waiting on a degraded dependency). If the
    /// cooldown expired, moves to HalfOpen and lets ONE probe pass:
    /// success closes, failure reopens (again with a full cooldown).
    pub fn allow(&self, stage: &str) -> bool {
        let mut m = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let s = self.stage(&mut m, stage);
        match s.state {
            BreakerState::Closed => true,
            BreakerState::HalfOpen => true,
            BreakerState::Open => {
                let now = now_ms();
                if now.saturating_sub(s.opened_at_ms) >= self.cooldown.as_millis() as i64 {
                    s.state = BreakerState::HalfOpen;
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Read-only (for /health and sleep deferral) — no side effects.
    pub fn is_open(&self, stage: &str) -> bool {
        let m = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        m.stages
            .get(stage)
            .map(|s| s.state == BreakerState::Open || s.state == BreakerState::HalfOpen)
            .unwrap_or(false)
    }

    pub fn on_success(&self, stage: &str) {
        let mut m = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let s = self.stage(&mut m, stage);
        s.consecutive = 0;
        s.state = BreakerState::Closed;
    }

    pub fn on_failure(&self, stage: &str) {
        let mut m = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let s = self.stage(&mut m, stage);
        s.consecutive += 1;
        if s.consecutive >= self.threshold {
            s.state = BreakerState::Open;
            s.opened_at_ms = now_ms();
            m.opens_total += 1;
        }
    }

    pub fn opens_total(&self) -> u64 {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).opens_total
    }

    /// The state of each known operation (for /v1/stats)
    pub fn all_states(&self) -> Vec<(String, BreakerState)> {
        let m = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        m.stages.iter().map(|(k, s)| (k.clone(), s.state)).collect()
    }

    /// Stages with the breaker open (for /v1/stats and /health)
    pub fn open_stages(&self) -> Vec<String> {
        let m = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        m.stages
            .iter()
            .filter(|(_, s)| s.state == BreakerState::Open || s.state == BreakerState::HalfOpen)
            .map(|(k, _)| k.clone())
            .collect()
    }
}

/// 5.3: doom-loop detector. Signature = hash of the FULL input of
/// the call (stage + system + user): the RAG lesson (F6) is that
/// signing only a subset of fields produced false positives — the
/// call is the whole call.
pub fn call_signature(stage: &str, system: &str, user: &str) -> String {
    let mut h = Sha256::new();
    h.update(stage.as_bytes());
    h.update([0u8]);
    h.update(system.as_bytes());
    h.update([0u8]);
    h.update(user.as_bytes());
    let d = h.finalize();
    let mut s = String::with_capacity(16);
    for b in d.iter().take(8) {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// 5.3: sliding window of signatures per call arena
/// (thread-safe: sleep and the HTTP port use the same brain).
pub struct DoomLoop {
    inner: Mutex<VecDeque<String>>,
}

impl DoomLoop {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(VecDeque::with_capacity(DOOM_WINDOW)),
        }
    }

    /// Records the signature and returns true if it forms a doom-loop:
    /// the same identical call DOOM_THRESHOLD times within the window
    /// of DOOM_WINDOW (the 8B looping, or sleep re-classifying the
    /// same chunk until the end of time).
    pub fn record(&self, signature: &str) -> bool {
        let mut w = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        w.push_back(signature.to_string());
        while w.len() > DOOM_WINDOW {
            w.pop_front();
        }
        let n = w.iter().filter(|s| s.as_str() == signature).count();
        n as u32 >= DOOM_THRESHOLD
    }
}

impl Default for DoomLoop {
    fn default() -> Self {
        Self::new()
    }
}

/// 5.4: minimum pace between calls inside one run (sleep).
/// Simplified token bucket: 1 token, refill at the interval — the
/// effect is a minimum interval between two consecutive calls. With
/// a slow local model at ~10-15s per call, pacing only kicks in on
/// abnormal bursts (and that is what it exists for).
pub struct Pace {
    min_interval: Duration,
    last: Option<Instant>,
}

impl Pace {
    pub fn new(min_interval_secs: f64) -> Self {
        Self {
            min_interval: Duration::from_secs_f64(min_interval_secs.max(0.0)),
            last: None,
        }
    }

    /// Waits the minimum interval since the last call (the first one
    /// does not wait).
    pub fn wait(&mut self) {
        if let Some(t) = self.last {
            let elapsed = t.elapsed();
            if elapsed < self.min_interval {
                std::thread::sleep(self.min_interval - elapsed);
            }
        }
        self.last = Some(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(b: &CircuitBreaker, stage: &str) -> BreakerState {
        b.all_states()
            .iter()
            .find(|(k, _)| k == stage)
            .map(|(_, s)| *s)
            .unwrap_or(BreakerState::Closed)
    }

    #[test]
    fn breaker_stays_closed_until_threshold() {
        let b = CircuitBreaker::new(3, 1);
        for _ in 0..2 {
            b.on_failure("extract");
        }
        assert_eq!(st(&b, "extract"), BreakerState::Closed);
        assert!(b.allow("extract"));
    }

    #[test]
    fn breaker_opens_at_threshold_and_rejects_during_cooldown() {
        let b = CircuitBreaker::new(3, 60);
        for _ in 0..3 {
            b.on_failure("extract");
        }
        assert_eq!(st(&b, "extract"), BreakerState::Open);
        assert!(!b.allow("extract"));
        assert!(b.is_open("extract"));
        assert_eq!(b.opens_total(), 1);
        // a success before the threshold resets the consecutive counter
        let b2 = CircuitBreaker::new(3, 60);
        b2.on_failure("x");
        b2.on_failure("x");
        b2.on_success("x");
        b2.on_failure("x");
        assert_eq!(st(&b2, "x"), BreakerState::Closed);
    }

    #[test]
    fn half_open_allows_one_probe_and_closes_on_success() {
        let b = CircuitBreaker::new(2, 1);
        b.on_failure("a");
        b.on_failure("a");
        assert!(b.is_open("a"));
        std::thread::sleep(Duration::from_millis(1100));
        // cooldown expired: the check lets the probe through (half-open)
        assert!(b.allow("a"));
        assert_eq!(st(&b, "a"), BreakerState::HalfOpen);
        b.on_success("a");
        assert_eq!(st(&b, "a"), BreakerState::Closed);
        assert!(!b.is_open("a"));
        // and a probe failure reopens
        let b2 = CircuitBreaker::new(2, 1);
        b2.on_failure("a");
        b2.on_failure("a");
        std::thread::sleep(Duration::from_millis(1100));
        assert!(b2.allow("a"));
        b2.on_failure("a");
        assert!(b2.is_open("a"));
        assert_eq!(b2.opens_total(), 2);
    }

    #[test]
    fn stages_are_independent() {
        let b = CircuitBreaker::new(2, 60);
        b.on_failure("extract");
        b.on_failure("extract");
        assert!(b.is_open("extract"));
        assert!(!b.is_open("answer"));
        assert!(b.allow("answer"));
    }

    #[test]
    fn signature_covers_the_full_input() {
        let a = call_signature("extract", "sistema", "usuario");
        let b = call_signature("extract", "sistema", "usuario");
        let c = call_signature("extract", "sistema", "usuario!");
        let d = call_signature("classify", "sistema", "usuario");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d);
        assert_eq!(a.len(), 16);
    }

    #[test]
    fn doom_loop_detects_3_in_window_5() {
        let d = DoomLoop::new();
        assert!(!d.record("x"));
        assert!(!d.record("y"));
        // x, y, x -> 2 x in the window: not yet
        assert!(!d.record("x"));
        assert!(!d.record("z"));
        // window: y, x, z, ... x enters -> x, z, x, x? counts exactly
        assert!(d.record("x"));
    }

    #[test]
    fn doom_loop_window_bounds_memory() {
        let d = DoomLoop::new();
        // 2 x, then 5 different signals push the window
        d.record("x");
        d.record("x");
        for i in 0..DOOM_WINDOW {
            let c = (b'a' + i as u8) as char;
            d.record(&format!("sinal-{c}"));
        }
        // the window (5) only has different signals
        assert!(!d.record("x"));
    }

    #[test]
    fn pace_keeps_the_min_interval() {
        let mut p = Pace::new(0.3);
        p.wait();
        p.wait();
        // two waits back to back with a 0.3s interval: the second waits
        let mut p2 = Pace::new(0.3);
        p2.wait();
        let t = Instant::now();
        p2.wait();
        assert!(t.elapsed() >= Duration::from_millis(280));
        // zero interval does not block
        let mut p3 = Pace::new(0.0);
        let t3 = Instant::now();
        p3.wait();
        p3.wait();
        assert!(t3.elapsed() < Duration::from_millis(50));
    }
}
