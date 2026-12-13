/// 3.5/3.6 (RAG plan): graph lint with zero LLM + reversible
/// decay. The lint runs at the end of each sleep and via the CLI
/// (`nous lint`); the report goes to data/lint.jsonl (keeps the
/// last 20) and open contradictions become the question
/// "«A» contradiz «B»" — which wins? (arbitration 4.4).
///
/// Severities: warn (something to fix), info (hygiene), advisory
/// (context note).
///
/// Decay (3.6): everything REVERSIBLE — prev_score + auto_demoted
/// stay in the attrs and reaffirmation (bump during sleep) removes
/// them.
use crate::graph::Graph;
use crate::raw::now_ts;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

/// how many reports to keep (the plan calls for 20)
pub const LINT_KEEP: usize = 20;
const MAX_SAMPLES: usize = 5;
const DEMOTE_AFTER_SECS: i64 = 60 * 24 * 3600; // 60 days
const DEMOTE_MAX_SCORE: f64 = 0.5;
const DEMOTE_DELTA: f64 = 0.10;
const DEMOTE_MIN_SCORE: f64 = 0.05;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct LintIssue {
    pub code: String,
    pub severity: String,
    pub count: u64,
    /// at most MAX_SAMPLES samples (the report is meant to be read)
    pub samples: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct LintReport {
    pub ts: i64,
    pub claims: usize,
    pub issues: Vec<LintIssue>,
    /// open contradictions (both ends live), in the form of the
    /// question: "«A» contradiz «B»"
    pub open_contradictions: Vec<String>,
    /// 3.6: claims demoted in this report
    pub demoted: u64,
    /// 3.6: expired deadlines marked "deprecated"
    pub deprecated: u64,
    /// 5.40: contradictions auto-arbitrated (the weaker claim was
    /// marked "disputed" — NOT "false"; the user's verdict is the
    /// only path to "false"). The report records which was demoted
    /// and why (score gap / recency).
    pub auto_arbitrated: Vec<String>,
}

fn add_issue(issues: &mut Vec<LintIssue>, code: &str, sev: &str, sample: &str) {
    if let Some(i) = issues.iter_mut().find(|i| i.code == code) {
        i.count += 1;
        if i.samples.len() < MAX_SAMPLES {
            i.samples.push(sample.to_string());
        }
    } else {
        issues.push(LintIssue {
            code: code.to_string(),
            severity: sev.to_string(),
            count: 1,
            samples: vec![sample.to_string()],
        });
    }
}

fn dfs_cycle<'a>(
    node: &'a str,
    fwd: &'a HashMap<&'a str, Vec<&'a str>>,
    color: &mut HashMap<&'a str, u8>,
    path: &mut Vec<String>,
) -> Option<Vec<String>> {
    color.insert(node, 1); // in progress
    path.push(node.to_string());
    if let Some(nbrs) = fwd.get(node) {
        for n in nbrs {
            let c = color.get(n).copied().unwrap_or(0);
            if c == 1 {
                if let Some(pos) = path.iter().position(|x| x == *n) {
                    let mut cyc = path[pos..].to_vec();
                    cyc.push(n.to_string());
                    return Some(cyc);
                }
            } else if c == 0 {
                if let Some(cyc) = dfs_cycle(n, fwd, color, path) {
                    return Some(cyc);
                }
            }
        }
    }
    color.insert(node, 2); // done
    path.pop();
    None
}

fn short(t: &str, n: usize) -> String {
    let s: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
    s.chars().take(n).collect()
}

/// Lint + decay (decay IS part of the lint: both only run during
/// sleep — the sole writer, like everything else).
pub fn run(g: &Graph) -> Result<LintReport> {
    let claims = g.list_claims(100_000)?;
    let now = now_ts();
    let mut issues: Vec<LintIssue> = Vec::new();
    let mut demoted = 0u64;
    let mut deprecated = 0u64;
    let mut auto_arbitrated: Vec<String> = Vec::new();

    // --- supersedes_cycle (warn): new->old chain in a cycle ---
    let sup = g.directed_links("SUPERSEDES")?;
    {
        let mut fwd: HashMap<&str, Vec<&str>> = HashMap::new();
        for (a, b) in &sup {
            fwd.entry(a.as_str()).or_default().push(b.as_str());
        }
        let mut color: HashMap<&str, u8> = HashMap::new();
        let mut path = Vec::new();
        for start in fwd.keys() {
            if color.get(start).copied().unwrap_or(0) == 0 {
                if let Some(cyc) = dfs_cycle(start, &fwd, &mut color, &mut path) {
                    add_issue(&mut issues, "supersedes_cycle", "warn", &cyc.join(" -> "));
                    break;
                }
            }
        }
    }

    // --- dangling_superseded (warn): status without an edge ---
    let sup_ids: std::collections::HashSet<&str> =
        sup.iter().flat_map(|(a, b)| [a.as_str(), b.as_str()]).collect();
    for c in &claims {
        if c.status == "superseded" && !sup_ids.contains(c.id.as_str()) {
            add_issue(
                &mut issues,
                "dangling_superseded",
                "warn",
                &format!("{} «{}»", c.id, short(&c.text, 60)),
            );
        }
    }

    // --- contradictions: stale (info) vs open (question) ---
    let contra = g.undirected_pairs("CONTRADICTS")?;
    let by_id: HashMap<&str, &crate::graph::Claim> =
        claims.iter().map(|c| (c.id.as_str(), c)).collect();
    let mut open: Vec<String> = Vec::new();
    for (a, b) in &contra {
        match (by_id.get(a.as_str()), by_id.get(b.as_str())) {
            (Some(x), Some(y)) => {
                let dead = ["false", "superseded", "deprecated"]
                    .contains(&x.status.as_str())
                    || ["false", "superseded", "deprecated"].contains(&y.status.as_str());
                if dead {
                    add_issue(
                        &mut issues,
                        "stale_conflict",
                        "info",
                        &format!("{a}~{b}"),
                    );
                } else {
                    // 5.40: auto-arbitration — if one claim is
                    // CLEARLY stronger (score gap >= 0.30) or clearly
                    // more recent (>= 30 days newer) AND the weaker
                    // is "doxa" (unverified), mark the weaker one
                    // "disputed". This is NOT a user verdict: the
                    // claim is not marked "false" (that is the
                    // user's only path). The stronger claim keeps
                    // its status. The report records the decision.
                    let score_gap = (x.score - y.score).abs();
                    let x_older = y.event_time > x.event_time;
                    let days_diff = if x.event_time > 0 && y.event_time > 0 {
                        (y.event_time - x.event_time).abs() / 86400
                    } else {
                        0
                    };
                    let weak_is_doxa = |c: &crate::graph::Claim| c.status == "doxa";
                    let (weaker, stronger, reason) = if score_gap >= 0.30 {
                        if x.score < y.score {
                            (x, y, format!("score gap {:.2}", score_gap))
                        } else {
                            (y, x, format!("score gap {:.2}", score_gap))
                        }
                    } else if days_diff >= 30 {
                        if x_older {
                            (x, y, format!("{} dias mais antiga", days_diff))
                        } else {
                            (y, x, format!("{} dias mais antiga", days_diff))
                        }
                    } else {
                        (x, y, String::new()) // no auto-arbitration
                    };
                    if !reason.is_empty() && weak_is_doxa(weaker) {
                        // demote the weaker doxa claim to "disputed"
                        if let Err(e) = g.update_claim(
                            &weaker.id,
                            Some("disputed"),
                            None,
                        ) {
                            eprintln!("arbitration: failed on {}: {e}", weaker.id);
                        } else {
                            auto_arbitrated.push(format!(
                                "{} -> disputed ({}; vencedora: {})",
                                weaker.id, reason, stronger.id
                            ));
                            // update the by_id reference (the claim
                            // changed status; the open list below
                            // uses the old reference)
                            continue;
                        }
                    }
                    open.push(format!(
                        "«{}» contradiz «{}»",
                        short(&x.text, 60),
                        short(&y.text, 60)
                    ));
                }
            }
            // one end outside the read limit: don't judge
            _ => {}
        }
    }

    // --- orphan provenance (advisory): source with no Source node ---
    for c in &claims {
        if g.source_reliability(&c.source).is_none() {
            add_issue(
                &mut issues,
                "orphan_source",
                "advisory",
                &format!("{} (fonte {})", c.id, c.source),
            );
        }
    }

    // --- 3.6: reversible decay ---
    for c in &claims {
        if c.kind == "gate" {
            continue;
        }
        // already out of the game: don't touch it
        if ["false", "superseded", "deprecated"].contains(&c.status.as_str()) {
            continue;
        }
        // expired deadline -> deprecated (decision: ONLY deadlines —
        // a cost with an old date is history the baby needs to
        // answer "how much did it cost?"; if the price changed, the
        // SUPERSEDES edge handles it, not the decay)
        if c.kind == "deadline" && c.event_time > 0 && c.event_time < now {
            if let Err(e) = g.update_claim(&c.id, Some("deprecated"), None) {
                eprintln!("decay: failed on {}: {e}", c.id);
                continue;
            }
            deprecated += 1;
            continue;
        }
        // no reaffirmation for > 60 days and low score: -0.10 with a trail
        if c.updated > 0
            && now.saturating_sub(c.updated) > DEMOTE_AFTER_SECS
            && c.score <= DEMOTE_MAX_SCORE
        {
            let ns = (c.score - DEMOTE_DELTA).max(DEMOTE_MIN_SCORE);
            if ns < c.score {
                if g.update_claim(&c.id, None, Some(ns)).is_err() {
                    continue;
                }
                let mut a: serde_json::Value =
                    serde_json::from_str(&c.attrs).unwrap_or(serde_json::json!({}));
                if !a.is_object() {
                    a = serde_json::json!({});
                }
                a["prev_score"] = serde_json::json!(c.score);
                a["auto_demoted"] = serde_json::json!(true);
                if let Err(e) = g.set_claim_attrs(&c.id, &a.to_string()) {
                    eprintln!("decay: failed setting attrs for {}: {e}", c.id);
                }
                demoted += 1;
            }
        }
    }

    Ok(LintReport {
        ts: now,
        claims: claims.len(),
        issues,
        open_contradictions: open,
        demoted,
        deprecated,
        auto_arbitrated,
    })
}

/// Save the report (1 JSON line; keeps the LINT_KEEP most recent —
/// the same rotation as the calls log).
pub fn store(path: &Path, r: &LintReport) -> Result<()> {
    let line = serde_json::to_string(r)?;
    if path.exists() {
        let old = std::fs::read_to_string(path)?;
        let old_lines: Vec<&str> = old.lines().collect();
        // the most RECENT ones are at the end: keep the last
        // LINT_KEEP-1 and append the new one
        let recent: Vec<&str> = old_lines.iter().rev().take(LINT_KEEP - 1).copied().collect();
        let mut buf = String::new();
        for l in recent.iter().rev() {
            buf.push_str(l);
            buf.push('\n');
        }
        buf.push_str(&line);
        buf.push('\n');
        std::fs::write(path, buf)?;
    } else {
        std::fs::write(path, format!("{line}\n"))?;
    }
    Ok(())
}

/// The last saved report (for the CLI and the API).
pub fn latest(path: &Path) -> Option<LintReport> {
    let line = std::fs::read_to_string(path).ok()?.lines().last()?.to_string();
    serde_json::from_str(&line).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_keeps_last() {
        let dir = std::env::temp_dir().join(format!("nous_lint_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok();
        let p = dir.join("lint.jsonl");
        let r = LintReport {
            ts: 1,
            claims: 0,
            issues: vec![],
            open_contradictions: vec![],
            demoted: 0,
            deprecated: 0,
            auto_arbitrated: vec![],
        };
        for _ in 0..(LINT_KEEP + 5) {
            store(&p, &r).unwrap();
        }
        let lines = std::fs::read_to_string(&p).unwrap().lines().count();
        assert_eq!(lines, LINT_KEEP);
        let last = latest(&p).unwrap();
        assert_eq!(last.claims, 0);
        std::fs::remove_dir_all(&dir).ok();
    }
}
