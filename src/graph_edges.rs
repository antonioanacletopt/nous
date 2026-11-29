/// Fase 9/10: o grafo a dar o seu verdadeiro poder.
///
/// A deteccao de arestas (CONTRADICTS, REFINES, SUPPORTS, DUPLICATES,
/// RELATED_TO) ja vive no SONO (os veredictos do 8B criam as arestas —
/// sleep.rs); este modulo so tem a EXPANSAO multi-hop do retrieval
/// (1-2 arestas; o RAG usa _MAX_DEPTH = 2). O RAG tem 5 tipos de
/// arestas com expansao multi-hop; o Nous tem os mesmos tipos e a
/// expansao.
use crate::graph::{Claim, Graph};
use std::collections::HashSet;

/// 9: limites da expansao multi-hop
pub const MAX_MULTI_HOP_DEPTH: usize = 2;
pub const MAX_MULTI_HOP_CLAIMS: usize = 8;
pub const MAX_PER_ANCHOR: usize = 2;

/// 9: tipos de arestas (além de SUPERSEDES, que já existe)
pub const EDGE_KINDS: &[&str] = &[
    "CONTRADICTS",
    "REFINES",
    "SUPPORTS",
    "DUPLICATES",
    "RELATED_TO",
];

/// 9: expansao multi-hop (1-2 arestas) a partir das claims recuperadas.
/// Devolve as claims ligadas (com o tipo de aresta e o motivo).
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
            // 9: so tipos de aresta relevantes (SUPERSEDES ja e tratado
            // no retrieval; aqui entram as novas)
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
                // 9: seguir mais 1 aresta (so se depth < 2)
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
