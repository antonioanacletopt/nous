/// 4.4 (RAG plan): contradiction -> user arbitration.
///
/// Deterministic scan of open CONTRADICTS pairs (neither side in a
/// dead state) and the interactive resolution: the user picks the
/// winner; the winner gets source=user with confidence >= 0.9, the
/// loser becomes superseded (NEVER deleted — Nota 5), the edge is
/// marked resolved with winner/by/reason and the decision is
/// recorded as a claim (memory of what was decided and why).
///
/// Zero LLM: this is the strongest accuracy signal that exists (the
/// user saying which of the two facts wins), so it does not go
/// through inference.
use crate::graph::{Claim, ClaimDraft, Graph};
use crate::raw::now_ts;
use anyhow::{anyhow, Result};

/// states in which a side of a contradiction is already "dead": the
/// pair stops being open (the lint treats them as stale_conflict, info)
const DEAD: &[&str] = &["false", "superseded", "deprecated"];

#[derive(Debug, Clone)]
pub struct OpenPair {
    pub a: Claim,
    pub b: Claim,
}

/// open CONTRADICTS pairs, as questions for the user.
pub fn open_pairs(g: &Graph) -> Result<Vec<OpenPair>> {
    let claims = g.list_claims(100_000)?;
    let by_id: std::collections::HashMap<&str, &Claim> =
        claims.iter().map(|c| (c.id.as_str(), c)).collect();
    let mut out: Vec<OpenPair> = Vec::new();
    for (a, b) in g.undirected_pairs("CONTRADICTS")? {
        let (Some(x), Some(y)) = (by_id.get(a.as_str()), by_id.get(b.as_str())) else {
            continue;
        };
        if DEAD.contains(&x.status.as_str()) || DEAD.contains(&y.status.as_str()) {
            continue;
        }
        out.push(OpenPair { a: (*x).clone(), b: (*y).clone() });
    }
    Ok(out)
}

/// the user question for the pair ("«A» contradiz «B» — qual manda?")
pub fn question(p: &OpenPair) -> String {
    let short = |c: &Claim| -> String {
        c.text.split_whitespace().take(12).collect::<Vec<_>>().join(" ")
    };
    format!("«{}» contradiz «{}» — qual manda?", short(&p.a), short(&p.b))
}

/// 4.4: the user picks the winner. Complete and as atomic as
/// possible (the daemon is the sole writer):
/// - winner: verified, score >= 0.9, source "user" (the original stays
///   in attrs.original_source)
/// - loser: superseded (never deleted)
/// - edge: resolved + winner + by + reason + ts
/// - decision: claim kind=decision linked to both (memory)
pub fn resolve(
    g: &Graph,
    winner_id: &str,
    loser_id: &str,
    reason: &str,
    by: &str,
) -> Result<Claim> {
    let reason = reason.trim();
    let w = g.claim(winner_id)?.ok_or_else(|| anyhow!("{}", crate::lang::cf1("vencedor_nao", winner_id)))?;
    let l = g.claim(loser_id)?.ok_or_else(|| anyhow!("{}", crate::lang::cf1("perdedor_nao", loser_id)))?;
    if w.id == l.id {
        anyhow::bail!("{}", crate::lang::ct("mesmo_claim"));
    }
    if DEAD.contains(&w.status.as_str()) {
        anyhow::bail!("{}", crate::lang::cf2("vencedor_morto", winner_id, &w.status));
    }
    if DEAD.contains(&l.status.as_str()) {
        anyhow::bail!("{}", crate::lang::cf2("perdedor_morto", loser_id, &l.status));
    }
    let ts = now_ts();
    // the edge must exist (the pair is open) — without it there is no
    // contradiction to resolve
    if !g.resolve_contradicts_edge(&w.id, &l.id, &w.id, by, reason, ts)? {
        anyhow::bail!("{}", crate::lang::cf2("sem_aresta", winner_id, loser_id));
    }
    // winner: source user + arbitration confidence (>= 0.9)
    let mut attrs: serde_json::Value =
        serde_json::from_str(&w.attrs).unwrap_or(serde_json::json!({}));
    if !attrs.is_object() {
        attrs = serde_json::json!({});
    }
    attrs["original_source"] = serde_json::json!(w.source);
    g.update_claim(&w.id, Some("verified"), Some(w.score.max(0.9)))?;
    g.set_claim_attrs(&w.id, &attrs.to_string())?;
    if w.source != "user" {
        // the source changes to "user" (user arbitration is the
        // strongest origin); the original source's reliability has
        // already been used
        g.set_claim_source(&w.id, "user")?;
    }
    // loser: superseded (the record stays; never deleted)
    g.update_claim(&l.id, Some("superseded"), None)?;
    // decision recorded as memory (kind=decision, linked to both)
    let did = g.next_claim_id()?;
    let draft = ClaimDraft {
        text: format!(
            "Arbitragem do user ({by}): «{}» manda sobre «{}»{}",
            w.text,
            l.text,
            if reason.is_empty() { String::new() } else { format!(" (motivo: {reason})") }
        ),
        status: "verified".into(),
        score: 1.0,
        source: "user".into(),
        domain: w.domain.clone(),
        kind: "decision".into(),
        sensitivity: "personal".into(),
        attrs: serde_json::json!({
            "arbitragem": {"vencedor": w.id, "perdedor": l.id, "por": by}
        })
        .to_string(),
        event_time: ts,
    };
    g.create_claim(&did, &draft)?;
    g.add_edge(&did, &w.id, "RELATED_TO", "arbitragem: vencedor")?;
    g.add_edge(&did, &l.id, "RELATED_TO", "arbitragem: perdedor")?;
    Ok(g.claim(&did)?.ok_or_else(|| anyhow!("{}", crate::lang::ct("decisao_nao")))?)
}

#[cfg(test)]
mod tests {
    use super::*;

    static TMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn temp_graph() -> (std::path::PathBuf, Graph) {
        let n = TMP.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let d = std::env::temp_dir().join(format!(
            "nous-arb-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&d).ok();
        let p = d.join("g.rl");
        let g = Graph::open(p.to_str().unwrap()).unwrap();
        (d, g)
    }

    fn draft(text: &str, score: f64) -> ClaimDraft {
        ClaimDraft {
            text: text.into(),
            status: "verified".into(),
            score,
            source: "api".into(),
            domain: "netflix".into(),
            kind: "cost".into(),
            sensitivity: "personal".into(),
            attrs: "{}".into(),
            event_time: 1,
        }
    }

    #[test]
    fn open_pairs_and_resolution() {
        let (d, g) = temp_graph();
        let a = g.next_claim_id().unwrap();
        let b = g.next_claim_id().unwrap();
        g.create_claim(&a, &draft("O custo mensal e 13,99 EUR", 0.9)).unwrap();
        g.create_claim(&b, &draft("O custo mensal e 15,99 EUR", 0.9)).unwrap();
        g.add_edge(&a, &b, "CONTRADICTS", "custos diferentes").unwrap();
        // open pair (neither in a dead state)
        let pairs = open_pairs(&g).unwrap();
        assert_eq!(pairs.len(), 1);
        assert!(question(&pairs[0]).contains("qual manda?"));
        // the user picks the winner
        let dec = resolve(&g, &a, &b, "o user confirmou 13,99", "user").unwrap();
        assert_eq!(dec.kind, "decision", "a decisao fica registada como memoria");
        let w = g.claim(&a).unwrap().unwrap();
        assert_eq!(w.status, "verified");
        assert!(w.score >= 0.9, "a confianca da arbitragem e >= 0.9");
        assert_eq!(w.source, "user");
        let l = g.claim(&b).unwrap().unwrap();
        assert_eq!(l.status, "superseded", "o perdedor nunca e apagado");
        // the pair stops being open
        assert!(open_pairs(&g).unwrap().is_empty());
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn resolve_without_edge_fails() {
        let (d, g) = temp_graph();
        let a = g.next_claim_id().unwrap();
        let b = g.next_claim_id().unwrap();
        g.create_claim(&a, &draft("um facto", 0.5)).unwrap();
        g.create_claim(&b, &draft("outro facto", 0.5)).unwrap();
        assert!(
            resolve(&g, &a, &b, "", "user").is_err(),
            "sem aresta CONTRADICTS nao ha contradicao para resolver"
        );
        std::fs::remove_dir_all(&d).ok();
    }
}
