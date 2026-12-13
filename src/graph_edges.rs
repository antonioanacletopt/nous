/// Phase 9/10 + 5.40: where the graph gets its true power.
///
/// Edge detection (CONTRADICTS, REFINES, SUPPORTS, DUPLICATES,
/// RELATED_TO) already lives in SONO (the 8B's verdicts create the
/// edges — sleep.rs); this module has the multi-hop EXPANSION of
/// retrieval.
///
/// 5.40 (graph/sleep rework, structural core): the retrieval is no
/// longer a syntactic scan (token overlap + vector cosine over the
/// whole graph) with edges as an add-on. The edges ARE the search:
/// from the anchors (the top lexical/semantic hits, or an entity
/// node) the retrieval navigates the graph by edge kind, depth 3,
/// and the linked claims enter the PRIMARY context (with a depth-
/// attenuated score), not just the expanded add-on. A question about
/// "projeto X" resolves the entity, follows OWNER_OF / PART_OF /
/// RELATED_TO, and the linked claims enter WITHOUT needing token
/// overlap with the question.
use crate::graph::{Claim, Graph};
use std::collections::HashSet;

/// 9: multi-hop expansion limits (the expanded add-on)
pub const MAX_MULTI_HOP_DEPTH: usize = 2;
pub const MAX_MULTI_HOP_CLAIMS: usize = 8;
pub const MAX_PER_ANCHOR: usize = 2;

/// 5.40: structural navigation limits (the primary search)
/// depth 3: anchor -> edge1 -> edge2 -> edge3
pub const STRUCT_DEPTH: usize = 3;
/// the cap of claims that enter the primary via navigation
pub const STRUCT_MAX_CLAIMS: usize = 12;
/// per-anchor cap at each depth (avoids one hub claiming the budget)
pub const STRUCT_MAX_PER_ANCHOR: usize = 3;

/// 9: edge kinds (in addition to SUPERSEDES, which already exists)
pub const EDGE_KINDS: &[&str] = &[
    "CONTRADICTS",
    "REFINES",
    "SUPPORTS",
    "DUPLICATES",
    "RELATED_TO",
];

/// 5.40: edge kinds for the structural navigation. The dynamic
/// principle: ANY edge kind the sleep created is followed (the graph
/// adapts to new relation types; the list is for the EXPANDED
/// add-on only, which has a fixed budget). The navigation follows
/// everything that is not a SUPERSEDES (that one is already handled
/// by the status, entering as history).
fn is_nav_kind(kind: &str) -> bool {
    kind != "SUPERSEDES"
}

/// 9: multi-hop expansion (1-2 edges) from the retrieved claims.
/// Returns the linked claims (with the edge kind and the reason).
/// This is the EXPANDED add-on (outside the primary budget).
pub fn multi_hop_expand(
    graph: &Graph,
    anchors: &[Claim],
    seen: &HashSet<String>,
) -> Vec<(Claim, String, String)> {
    let mut out: Vec<(Claim, String, String)> = Vec::new();
    let mut visited: HashSet<String> = seen.clone();
    let mut queue: Vec<(Claim, usize)> = anchors.iter().cloned().map(|c| (c, 0)).collect();

    while let Some((anchor, depth)) = queue.pop() {
        if depth >= MAX_MULTI_HOP_DEPTH {
            continue;
        }
        let rels = match graph.relations(&anchor.id) {
            Ok(r) => r,
            Err(_) => continue,
        };
        let mut per_anchor = 0usize;
        for (other_id, kind, reason) in rels {
            if per_anchor >= MAX_PER_ANCHOR {
                break;
            }
            if visited.contains(&other_id) {
                continue;
            }
            // 9: only relevant edge kinds (SUPERSEDES is already handled
            // in retrieval; the new ones come in here)
            if !EDGE_KINDS.contains(&kind.as_str()) && kind != "SUPERSEDES" {
                continue;
            }
            if let Ok(Some(claim)) = graph.claim(&other_id) {
                visited.insert(other_id.clone());
                let claim_clone = claim.clone();
                out.push((claim, kind, reason));
                per_anchor += 1;
                if out.len() >= MAX_MULTI_HOP_CLAIMS {
                    return out;
                }
                // 9: follow 1 more edge (only if depth < 2)
                if depth + 1 < MAX_MULTI_HOP_DEPTH {
                    queue.push((claim_clone, depth + 1));
                }
            }
        }
    }
    out
}

/// 5.40: the structural result — a claim reached by navigating the
/// graph, with the depth and the edge kind of the LAST hop (the
/// path is implicit in the depth; the label shows the kind).
#[derive(Debug, Clone)]
pub struct NavClaim {
    pub claim: Claim,
    /// 1-5 edges from the anchor (bounded by the depth param)
    pub depth: usize,
    /// the edge kind of the last hop
    pub edge_kind: String,
    /// the reason of the last hop
    pub reason: String,
}

/// 5.40: the structural navigation's parameters (the defaults come
/// from the constants above; the tuner may adjust them within the
/// safe ranges and the change is persisted in
/// data/retrieval_tuning.json).
#[derive(Debug, Clone, Copy)]
pub struct NavConfig {
    pub depth: usize,
    pub max_claims: usize,
    pub per_anchor: usize,
    pub attenuation: f64,
}

impl Default for NavConfig {
    fn default() -> Self {
        Self {
            depth: STRUCT_DEPTH,
            max_claims: STRUCT_MAX_CLAIMS,
            per_anchor: STRUCT_MAX_PER_ANCHOR,
            attenuation: 1.5,
        }
    }
}

/// 5.40: structural navigation — follow edges from the anchors,
/// depth up to `cfg.depth`, and return the claims reached (outside
/// `seen`). The navigation is BREADTH-FIRST: depth 1 first, then
/// depth 2, and so on. The per-anchor cap prevents a hub from
/// claiming the whole budget. The total cap bounds the primary's
/// growth.
///
/// The score attenuation is applied by the caller (retrieval.rs):
/// a claim at depth d gets score = anchor_score / (cfg.attenuation
/// ^ d).
///
/// Dynamic: ANY edge kind is followed (is_nav_kind). The graph
/// adapts to new relation types the sleep creates.
pub fn structural_navigate(
    graph: &Graph,
    anchors: &[Claim],
    seen: &HashSet<String>,
    cfg: NavConfig,
) -> Vec<NavClaim> {
    let mut out: Vec<NavClaim> = Vec::new();
    let mut visited: HashSet<String> = seen.clone();
    // BFS: (anchor, depth)
    let mut queue: Vec<(Claim, usize)> =
        anchors.iter().cloned().map(|c| (c, 0)).collect();

    while let Some((anchor, depth)) = queue.pop() {
        if depth >= cfg.depth {
            continue;
        }
        let rels = match graph.relations(&anchor.id) {
            Ok(r) => r,
            Err(_) => continue,
        };
        let mut per_anchor = 0usize;
        for (other_id, kind, reason) in rels {
            if per_anchor >= cfg.per_anchor {
                break;
            }
            if !is_nav_kind(&kind) {
                continue;
            }
            if visited.contains(&other_id) {
                continue;
            }
            if let Ok(Some(claim)) = graph.claim(&other_id) {
                visited.insert(other_id.clone());
                let claim_clone = claim.clone();
                out.push(NavClaim {
                    claim: claim.clone(),
                    depth: depth + 1,
                    edge_kind: kind,
                    reason,
                });
                per_anchor += 1;
                if out.len() >= cfg.max_claims {
                    return out;
                }
                // follow 1 more edge
                if depth + 1 < cfg.depth {
                    queue.push((claim_clone, depth + 1));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_edge_kinds() {
        assert!(EDGE_KINDS.contains(&"CONTRADICTS"));
        assert!(EDGE_KINDS.contains(&"REFINES"));
        assert!(EDGE_KINDS.contains(&"SUPPORTS"));
        assert!(EDGE_KINDS.contains(&"DUPLICATES"));
        assert!(EDGE_KINDS.contains(&"RELATED_TO"));
    }

    #[test]
    fn test_is_nav_kind() {
        assert!(is_nav_kind("CONTRADICTS"));
        assert!(is_nav_kind("RELATED_TO"));
        assert!(is_nav_kind("OWNER_OF")); // dynamic: a new kind
        assert!(!is_nav_kind("SUPERSEDES")); // handled by status
    }
}
