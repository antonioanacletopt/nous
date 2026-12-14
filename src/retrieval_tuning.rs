/// 5.40: retrieval self-tuning — the system measures its own
/// retrieval performance (latency + user verdicts) and adjusts its
/// behavior. The parameters live in a file
/// (data/retrieval_tuning.json) and are read by retrieval.rs on
/// every select(). The adjustments are registered in the graph
/// (kind="decisao") and the user is informed via a weekly email
/// (the scheduler task).
///
/// The principle: the system learns from the user's reactions (the
/// verdicts of 5.39c) and from the latency. If the retrieval is slow
/// (latency above the threshold) and the user rejects the answer,
/// the system tries a different strategy (deeper navigation, more
/// claims) and records the outcome. Zero LLM: the rules are
/// deterministic, the parameters are bounded, and every change is
/// reversible (the previous value is kept in the graph's attrs).
use crate::graph::Graph;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// The tuning parameters (read by retrieval.rs on every select).
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct TuningParams {
    /// the max depth of the structural navigation (1-5; default 3)
    #[serde(default = "default_depth")]
    pub nav_depth: usize,
    /// the cap of claims that enter the primary via navigation
    #[serde(default = "default_max_claims")]
    pub nav_max_claims: usize,
    /// the per-anchor cap at each depth
    #[serde(default = "default_per_anchor")]
    pub nav_per_anchor: usize,
    /// the score attenuation factor per depth (default 1.5)
    #[serde(default = "default_attenuation")]
    pub attenuation: f64,
    /// the timestamp of the last adjustment
    #[serde(default)]
    pub last_adjusted: i64,
    /// the number of adjustments made
    #[serde(default)]
    pub adjustments: u64,
}

fn default_depth() -> usize {
    3
}
fn default_max_claims() -> usize {
    12
}
fn default_per_anchor() -> usize {
    3
}
fn default_attenuation() -> f64 {
    1.5
}

impl Default for TuningParams {
    fn default() -> Self {
        Self {
            nav_depth: default_depth(),
            nav_max_claims: default_max_claims(),
            nav_per_anchor: default_per_anchor(),
            attenuation: default_attenuation(),
            last_adjusted: 0,
            adjustments: 0,
        }
    }
}

/// Clamp the params to the safe ranges (a corrupted file can never
/// make the navigation explode or stop).
impl TuningParams {
    pub fn sanitize(&mut self) {
        self.nav_depth = self.nav_depth.clamp(1, 5);
        self.nav_max_claims = self.nav_max_claims.clamp(4, 24);
        self.nav_per_anchor = self.nav_per_anchor.clamp(1, 6);
        if !(1.0..=3.0).contains(&self.attenuation) {
            self.attenuation = default_attenuation();
        }
    }
}

/// The metrics of the period (the last 7 days).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct PeriodMetrics {
    /// the total asks
    pub asks: u64,
    /// the asks where the retrieval was used (from_chat)
    pub retrieval_asks: u64,
    /// the total retrieval latency (ms)
    pub retrieval_latency_ms: u64,
    /// 5.41: the asks that went through the tool loop
    pub tool_asks: u64,
    /// 5.41: the total tool loop LLM latency (ms)
    pub tool_llm_ms: u64,
    /// 5.41: the total tool loop rounds
    pub tool_rounds: u64,
    /// the user verdicts: approved
    pub verdicts_approved: u64,
    /// the user verdicts: rejected
    pub verdicts_rejected: u64,
    /// the user verdicts: neutral
    pub verdicts_neutral: u64,
}

impl PeriodMetrics {
    /// The average latency per retrieval ask (ms); 0 when there is
    /// no data.
    pub fn avg_latency_ms(&self) -> f64 {
        if self.retrieval_asks > 0 {
            self.retrieval_latency_ms as f64 / self.retrieval_asks as f64
        } else {
            0.0
        }
    }
    /// The approval rate (0.0-1.0); 1.0 when there is no signal
    /// (no verdicts = neutral, the system must not punish itself
    /// for silence).
    pub fn approval_rate(&self) -> f64 {
        let total = self.verdicts_approved + self.verdicts_rejected;
        if total > 0 {
            self.verdicts_approved as f64 / total as f64
        } else {
            1.0
        }
    }
    /// 5.41: the average LLM latency per tool ask (ms); 0 when
    /// there is no tool loop data.
    pub fn avg_tool_llm_ms(&self) -> f64 {
        if self.tool_asks > 0 {
            self.tool_llm_ms as f64 / self.tool_asks as f64
        } else {
            0.0
        }
    }
    /// 5.41: the average rounds per tool ask; 0 when there is no
    /// tool loop data.
    pub fn avg_tool_rounds(&self) -> f64 {
        if self.tool_asks > 0 {
            self.tool_rounds as f64 / self.tool_asks as f64
        } else {
            0.0
        }
    }
}

/// The tuning store (data/retrieval_tuning.json).
pub struct TuningStore {
    path: std::path::PathBuf,
}

impl TuningStore {
    pub fn open(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join("retrieval_tuning.json"),
        }
    }

    pub fn load(&self) -> TuningParams {
        let mut p: TuningParams = std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        p.sanitize();
        p
    }

    pub fn save(&self, p: &TuningParams) -> Result<(), anyhow::Error> {
        crate::fstools::write_atomic(&self.path, serde_json::to_string_pretty(p)?)?;
        Ok(())
    }
}

/// The tuning engine: measures the metrics and adjusts the params.
/// The graph is borrowed (the call is synchronous and the sleep
/// keeps the lock-free Graph alive for the whole run).
pub struct Tuner<'a> {
    store: TuningStore,
    graph: &'a Graph,
}

impl<'a> Tuner<'a> {
    pub fn new(data_dir: &Path, graph: &'a Graph) -> Self {
        Self {
            store: TuningStore::open(data_dir),
            graph,
        }
    }

    /// Adjust the params based on the period metrics. Returns the
    /// number of adjustments made (0 = no change needed).
    ///
    /// The rules are deterministic and bounded:
    /// - Rule 1: high latency + low approval -> increase depth
    ///   (the retrieval is not finding the right claims; a deeper
    ///   navigation may reach them)
    /// - Rule 2: low latency + high approval -> decrease depth
    ///   (the retrieval is fast and accurate; shallower is enough)
    /// - Rule 3: high latency + high approval -> increase
    ///   max_claims (the retrieval is slow but accurate; more
    ///   claims in the primary may reduce the need for re-asks)
    pub fn adjust(&self, m: &PeriodMetrics) -> Result<usize, anyhow::Error> {
        let p = self.store.load();
        let mut new_p = p.clone();
        let mut adjustments = 0usize;
        let avg_latency = m.avg_latency_ms();
        let approval_rate = m.approval_rate();

        if avg_latency > 500.0 && approval_rate < 0.5 && new_p.nav_depth < 5 {
            new_p.nav_depth += 1;
            adjustments += 1;
        }
        if avg_latency < 200.0 && approval_rate > 0.8 && new_p.nav_depth > 1 {
            new_p.nav_depth -= 1;
            adjustments += 1;
        }
        if avg_latency > 500.0 && approval_rate > 0.8 && new_p.nav_max_claims < 20 {
            new_p.nav_max_claims += 2;
            adjustments += 1;
        }
        // 5.41 rule 4: the tool loop's LLM latency is high and the
        // approval is low — the model is spending too many rounds
        // without a good answer. The tuner cannot change the model
        // or the prompt (those are config), but it CAN log the
        // measurement so the user sees the cost. The adjustment is
        // a no-op on the params (the params are for retrieval, not
        // for the tool loop) but the claim is registered with the
        // tool loop's metrics (the auto-improvement loop sees it).
        let tool_latency = m.avg_tool_llm_ms();
        let tool_rounds = m.avg_tool_rounds();
        if tool_latency > 800.0 && approval_rate < 0.5 && m.tool_asks >= 3 {
            // register the measurement as a claim (kind="decisao")
            // — the auto-improvement loop reads these claims and
            // can act on them (reduce max rounds, switch model,
            // etc.)
            let id = self.graph.next_claim_id()?;
            let reason = format!(
                "tool loop tuning: avg LLM {:.0}ms, avg rounds {:.1}, tool asks {} (approval {:.0}%) — the loop is slow and the user is not satisfied",
                tool_latency,
                tool_rounds,
                m.tool_asks,
                approval_rate * 100.0
            );
            let draft = crate::graph::ClaimDraft {
                text: reason,
                status: "verified".to_string(),
                score: 1.0,
                source: "daemon".to_string(),
                domain: "tool_loop".to_string(),
                kind: "decisao".to_string(),
                sensitivity: "public".to_string(),
                attrs: format!(
                    "{{\"tool_asks\": {}, \"tool_llm_ms\": {}, \"tool_rounds\": {}, \"approval\": {}}}",
                    m.tool_asks,
                    m.tool_llm_ms,
                    m.tool_rounds,
                    approval_rate
                ),
                event_time: crate::raw::now_ts(),
            };
            self.graph.create_claim(&id, &draft)?;
            adjustments += 1;
        }

        if adjustments > 0 {
            new_p.last_adjusted = crate::raw::now_ts();
            new_p.adjustments += adjustments as u64;
            self.store.save(&new_p)?;
            // register the adjustment in the graph (kind="decisao")
            // with the previous values (reversible)
            let id = self.graph.next_claim_id()?;
            let reason = format!(
                "retrieval tuning: depth {} -> {} max_claims {} -> {} per_anchor {} -> {} attenuation {} -> {:.2} (latency {:.0}ms approval {:.0}%)",
                p.nav_depth,
                new_p.nav_depth,
                p.nav_max_claims,
                new_p.nav_max_claims,
                p.nav_per_anchor,
                new_p.nav_per_anchor,
                p.attenuation,
                new_p.attenuation,
                avg_latency,
                approval_rate * 100.0
            );
            let draft = crate::graph::ClaimDraft {
                text: reason,
                status: "verified".to_string(),
                score: 1.0,
                source: "daemon".to_string(),
                domain: "retrieval".to_string(),
                kind: "decisao".to_string(),
                sensitivity: "public".to_string(),
                attrs: format!(
                    "{{\"adjustments\": {}, \"depth\": {}, \"max_claims\": {}, \"per_anchor\": {}, \"attenuation\": {}, \"prev_depth\": {}, \"prev_max_claims\": {}, \"prev_per_anchor\": {}, \"prev_attenuation\": {}}}",
                    new_p.adjustments,
                    new_p.nav_depth,
                    new_p.nav_max_claims,
                    new_p.nav_per_anchor,
                    new_p.attenuation,
                    p.nav_depth,
                    p.nav_max_claims,
                    p.nav_per_anchor,
                    p.attenuation
                ),
                event_time: new_p.last_adjusted,
            };
            self.graph.create_claim(&id, &draft)?;
        }
        Ok(adjustments)
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_params() {
        let p = TuningParams::default();
        assert_eq!(p.nav_depth, 3);
        assert_eq!(p.nav_max_claims, 12);
        assert_eq!(p.nav_per_anchor, 3);
        assert!((p.attenuation - 1.5).abs() < 0.01);
    }

    #[test]
    fn sanitize_clamps() {
        let mut p = TuningParams {
            nav_depth: 99,
            nav_max_claims: 1,
            nav_per_anchor: 0,
            attenuation: 9.0,
            last_adjusted: 0,
            adjustments: 0,
        };
        p.sanitize();
        assert_eq!(p.nav_depth, 5);
        assert_eq!(p.nav_max_claims, 4);
        assert_eq!(p.nav_per_anchor, 1);
        assert!((p.attenuation - 1.5).abs() < 0.01);
    }

    #[test]
    fn metrics_helpers() {
        let m = PeriodMetrics {
            asks: 10,
            retrieval_asks: 4,
            retrieval_latency_ms: 800,
            tool_asks: 2,
            tool_llm_ms: 2000,
            tool_rounds: 6,
            verdicts_approved: 3,
            verdicts_rejected: 1,
            verdicts_neutral: 0,
        };
        assert!((m.avg_latency_ms() - 200.0).abs() < 0.01);
        assert!((m.approval_rate() - 0.75).abs() < 0.01);
        assert!((m.avg_tool_llm_ms() - 1000.0).abs() < 0.01);
        assert!((m.avg_tool_rounds() - 3.0).abs() < 0.01);
        let empty = PeriodMetrics::default();
        assert_eq!(empty.avg_latency_ms(), 0.0);
        assert_eq!(empty.approval_rate(), 1.0);
        assert_eq!(empty.avg_tool_llm_ms(), 0.0);
        assert_eq!(empty.avg_tool_rounds(), 0.0);
    }

    #[test]
    fn adjust_increases_depth_on_high_latency_low_approval() {
        let dir =
            std::env::temp_dir().join(format!("tuning_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).ok();
        let g = Graph::open(&dir.join("tuning.rl").to_string_lossy()).unwrap();
        let t = Tuner::new(&dir, &g);
        let before = t.store.load();
        let m = PeriodMetrics {
            asks: 100,
            retrieval_asks: 80,
            retrieval_latency_ms: 50000, // 625ms avg
            tool_asks: 0,
            tool_llm_ms: 0,
            tool_rounds: 0,
            verdicts_approved: 10,
            verdicts_rejected: 30,
            verdicts_neutral: 0,
        };
        let n = t.adjust(&m).unwrap();
        assert!(n > 0);
        let after = t.store.load();
        assert!(after.nav_depth > before.nav_depth);
        // the adjustment is registered in the graph
        let claims = g.list_claims(100).unwrap();
        assert!(claims
            .iter()
            .any(|c| c.kind == "decisao" && c.text.contains("retrieval tuning")));
        let _ = std::fs::remove_dir_all(&dir);
    }


}
