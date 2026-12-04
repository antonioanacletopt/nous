/// Phase 9/10: where the graph gets its true power.
///
/// Edge detection (CONTRADICTS, REFINES, SUPPORTS, DUPLICATES,
/// RELATED_TO) already lives in SONO (the 8B's verdicts create the edges —
/// sleep.rs); this module only has the multi-hop EXPANSION of retrieval
/// (1-2 edges; RAG uses _MAX_DEPTH = 2). RAG has 5 types of
/// edges with multi-hop expansion; Nous has the same types and the
/// expansion.
use crate::graph::{Claim, Graph};
use std::collections::HashSet;

/// 9: multi-hop expansion limits
pub const MAX_MULTI_HOP_DEPTH: usize = 2;
pub const MAX_MULTI_HOP_CLAIMS: usize = 8;
pub const MAX_PER_ANCHOR: usize = 2;

/// 9: edge kinds (in addition to SUPERSEDES, which already exists)
pub const EDGE_KINDS: &[&str] = &[
    "CONTRADICTS",
    "REFINES",
    "SUPPORTS",
    "DUPLICATES",
    "RELATED_TO",
];

/// 9: multi-hop expansion (1-2 edges) from the retrieved claims.
/// Returns the linked claims (with the edge kind and the reason).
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
}
