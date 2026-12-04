/// Dedupe of the graph (maintenance).
///
/// Root cause of the problem: re-running the migration (migrate) created the
/// same claims again — the migration's dedupe is INSIDE the batch and the
/// migration writes straight into the graph (the sleep dedupe only sees the RAW).
/// Measured 2026-11-27: 17,890 claims, 5,367 groups shared the same
/// neo4j_id (30% of the graph redundant): 5,130 pure duplicates (same
/// text) + 237 versions (text changed on the re-import).
///
/// Rules (deterministic, zero LLM, idempotent — re-running on a clean
/// graph changes nothing):
/// - groups with the same neo4j_id (the migration's origin attribute):
///   - SAME normalized text = pure duplicate: delete everything but
///     the OLDEST (created, then id) — a stable id is left behind
///   - DIFFERENT text = versions: the newest stays; the older ones
///     become superseded (superseded = old but true) + edge
///     SUPERSEDES (new -> old, the house convention)
/// - the "kept" one is preferably a LIVE claim (verified/doxa):
///   if the user marked the old one false and the new one lives, the new one stays
/// - claims WITHOUT neo4j_id are never touched (native claims; the dedupe
///   of them is the sleep's job via the RAW)
/// - kind=secret is never touched by this tool (irreversible
///   operation reserved for `nous forget`, with the vault)
///
/// Dry-run: the report without writing. The daemon has to be STOPPED
/// (single writer, like the migrate).

use std::collections::HashMap;

use anyhow::Result;

use crate::graph::Graph;
use crate::text::norm_pt;

#[derive(Default, Debug)]
pub struct DedupeReport {
    pub total: usize,
    /// groups with the same neo4j_id and >1 claim
    pub groups: usize,
    /// groups with identical text (pure duplicates)
    pub pure: usize,
    /// deleted claims
    pub deleted: usize,
    /// groups with different text (versions)
    pub versioned: usize,
    /// claims marked superseded
    pub superseded: usize,
    /// groups ignored (contain kind=secret)
    pub skipped_secret: usize,
}

/// neo4j_id from the migration's attribute (None = native claim or
/// unparsed attrs — fail-soft, like the rest of the system)
fn nid_of(c: &crate::graph::Claim) -> Option<String> {
    crate::graph::claim_attr(c, "neo4j_id")
}

/// the numeric part of the id (c12345 -> 12345) — deterministic tie-break
fn id_num(id: &str) -> u64 {
    id.trim_start_matches('c')
        .parse::<u64>()
        .unwrap_or(0)
}

fn is_alive(c: &crate::graph::Claim) -> bool {
    c.status == "verified" || c.status == "doxa"
}

/// Run the dedupe (see the module header for the rules).
pub fn run(graph: &Graph, dry_run: bool) -> Result<DedupeReport> {
    let claims = graph.list_claims(100_000)?;
    let mut by_nid: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, c) in claims.iter().enumerate() {
        if let Some(n) = nid_of(c) {
            by_nid.entry(n).or_default().push(i);
        }
    }
    let mut rep = DedupeReport {
        total: claims.len(),
        ..Default::default()
    };
    for idxs in by_nid.values() {
        if idxs.len() < 2 {
            continue;
        }
        if idxs.iter().any(|i| claims[*i].kind == "secret") {
            rep.skipped_secret += 1;
            continue;
        }
        rep.groups += 1;
        // normalized text (the same key as the migration's dedupe and the
        // evals — case/accents do not distinguish versions)
        let first = norm_pt(&claims[idxs[0]].text);
        let pure = idxs
            .iter()
            .all(|i| norm_pt(&claims[*i].text) == first);
        // chronological order (created, then id) — the oldest goes
        // first, the newest at the end
        let mut order: Vec<usize> = idxs.clone();
        order.sort_by_key(|i| (claims[*i].created, id_num(&claims[*i].id)));
        // the kept one: pure = the oldest LIVE (or the oldest);
        // versions = the newest LIVE (or the newest)
        let live: Vec<usize> = order.iter().copied().filter(|i| is_alive(&claims[*i])).collect();
        let keep = if pure {
            live.first().copied().unwrap_or(order[0])
        } else {
            live.last().copied().unwrap_or(*order.last().unwrap())
        };
        // the actions, decided BEFORE writing (the dry-run and the apply
        // count exactly the same)
        let mut to_delete = 0usize;
        let mut to_supersede = 0usize;
        for i in order.iter().copied().filter(|i| *i != keep) {
            if pure {
                to_delete += 1;
            } else if is_alive(&claims[i]) {
                to_supersede += 1;
            }
        }
        if dry_run {
            rep.pure += if pure { 1 } else { 0 };
            rep.versioned += if pure { 0 } else { 1 };
            rep.deleted += to_delete;
            rep.superseded += to_supersede;
            continue;
        }
        for i in order.iter().copied().filter(|i| *i != keep) {
            let id = claims[i].id.clone();
            if pure {
                graph.delete_claim(&id)?;
                rep.deleted += 1;
            } else if is_alive(&claims[i]) {
                graph.update_claim(&id, Some("superseded"), None)?;
                // the edge completes the lineage (lint: dangling_
                // superseded only flags when the edge is missing)
                graph.add_edge(
                    &claims[keep].id,
                    &id,
                    "SUPERSEDES",
                    "dedupe: versao anterior da mesma origem",
                )?;
                rep.superseded += 1;
            }
        }
        rep.pure += if pure { 1 } else { 0 };
        rep.versioned += if pure { 0 } else { 1 };
    }
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// the "old/new" ordering of the tests comes from the order of the
    /// create_claim calls (created = now_ts; ties broken by the id)
    fn draft(text: &str, attrs: &str) -> crate::graph::ClaimDraft {
        crate::graph::ClaimDraft {
            text: text.to_string(),
            status: "verified".to_string(),
            score: 0.9,
            source: "user".to_string(),
            domain: "geral".to_string(),
            kind: "fact".to_string(),
            sensitivity: "personal".to_string(),
            attrs: attrs.to_string(),
            event_time: 0,
        }
    }

    /// temp graph with its own file per test (tests run in parallel in
    /// the same process)
    fn temp_graph(name: &str) -> Graph {
        let dir = std::env::temp_dir().join(format!("dedupe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok();
        Graph::open(&dir.join(name).to_string_lossy()).unwrap()
    }

    #[test]
    fn dedupe_pure_keeps_the_oldest() {
        let g = temp_graph("g1.rl");
        let a1 = draft("O user mora em Lisboa.", r#"{"neo4j_id":"n1"}"#);
        let a2 = draft("O user mora em Lisboa.", r#"{"neo4j_id":"n1"}"#);
        let solo = draft("A mensalidade e 13,99 EUR.", r#"{"neo4j_id":"n2"}"#);
        let native = draft("Nota sem origem importada.", "{}");
        g.create_claim("c1", &a1).unwrap();
        g.create_claim("c2", &a2).unwrap();
        g.create_claim("c3", &solo).unwrap();
        g.create_claim("c4", &native).unwrap();

        // dry-run: report without writing
        let dry = run(&g, true).unwrap();
        assert_eq!((dry.groups, dry.pure, dry.deleted, dry.versioned, dry.superseded), (1, 1, 1, 0, 0));
        assert_eq!(g.list_claims(100).unwrap().len(), 4);

        let rep = run(&g, false).unwrap();
        assert_eq!((rep.groups, rep.pure, rep.deleted, rep.versioned, rep.superseded), (1, 1, 1, 0, 0));
        let ids: Vec<String> = g.list_claims(100).unwrap().iter().map(|c| c.id.clone()).collect();
        assert!(ids.contains(&"c1".to_string())); // the oldest stays
        assert!(!ids.contains(&"c2".to_string())); // the duplicate goes
        assert!(ids.contains(&"c3".to_string())); // the solo one untouched
        assert!(ids.contains(&"c4".to_string())); // the native one untouched

        // idempotent: re-running changes nothing
        let rep2 = run(&g, false).unwrap();
        assert_eq!((rep2.groups, rep2.deleted, rep2.superseded), (0, 0, 0));
    }

    #[test]
    fn dedupe_versions_keeps_the_newest_and_supersedes_the_lineage() {
        let g = temp_graph("g2.rl");
        let v1 = draft("O user usa a ferramenta X.", r#"{"neo4j_id":"n1"}"#);
        let v2 = draft("O user usa a ferramenta Y (mudou em 2026).", r#"{"neo4j_id":"n1"}"#);
        g.create_claim("c1", &v1).unwrap();
        g.create_claim("c2", &v2).unwrap();

        let rep = run(&g, false).unwrap();
        assert_eq!((rep.versioned, rep.superseded, rep.deleted), (1, 1, 0));
        let c1 = g.claim("c1").unwrap().unwrap();
        let c2 = g.claim("c2").unwrap().unwrap();
        assert_eq!(c1.status, "superseded"); // the old one is never deleted
        assert_eq!(c2.status, "verified"); // the newest rules
        // the lineage remained (new -> old)
        let sup = g.directed_links("SUPERSEDES").unwrap();
        assert!(sup.contains(&("c2".to_string(), "c1".to_string())));
    }

    #[test]
    fn dedupe_never_touches_secrets() {
        let g = temp_graph("g3.rl");
        let d = crate::graph::ClaimDraft {
            kind: "secret".to_string(),
            ..draft("Password do banco: X", r#"{"neo4j_id":"n1"}"#)
        };
        let d2 = draft("Password do banco: X", r#"{"neo4j_id":"n1"}"#);
        g.create_claim("c1", &d).unwrap();
        g.create_claim("c2", &d2).unwrap();
        let rep = run(&g, false).unwrap();
        assert_eq!((rep.groups, rep.skipped_secret), (0, 1));
        assert_eq!(g.list_claims(100).unwrap().len(), 2);
    }
}
