/// 4.4 (plano RAG): contradicao -> arbitragem do user.
///
/// Scan deterministico dos pares CONTRADICTS abertos (ningum dos dois
/// lados em estado morto) e a resolucao interativa: o user escolhe o
/// vencedor; o vencedor fica origin=user com confianca >= 0.9, o
/// perdedor fica superseded (NUNCA apagado — Nota 5), a aresta e
/// marcada como resolvida com winner/by/motivo e a decisao e
/// registada como claim (memoria do que foi decidido e por que).
///
/// Zero LLM: e o sinal de acuracia mais forte que existe (o user a
/// dizer qual dos dois factos manda), por isso nao passa por
/// inferencia.
use crate::graph::{Claim, ClaimDraft, Graph};
use crate::raw::now_ts;
use anyhow::{anyhow, Result};

/// estados em que o lado de uma contradicao ja "morreu": o par deixa
/// de ser aberto (o lint trata-os como stale_conflict, info)
const DEAD: &[&str] = &["false", "superseded", "deprecated"];

#[derive(Debug, Clone)]
pub struct OpenPair {
    pub a: Claim,
    pub b: Claim,
}

/// pares CONTRADICTS abertos, como perguntas para o user.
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

/// a pergunta do user para o par ("«A» contradiz «B» — qual manda?")
pub fn question(p: &OpenPair) -> String {
    let short = |c: &Claim| -> String {
        c.text.split_whitespace().take(12).collect::<Vec<_>>().join(" ")
    };
    format!("«{}» contradiz «{}» — qual manda?", short(&p.a), short(&p.b))
}

/// 4.4: o user escolhe o vencedor. Operacao completa e atomica o
/// possivel (o daemon e o escritor unico):
/// - vencedor: verified, score >= 0.9, source "user" (o original fica
///   em attrs.original_source)
/// - perdedor: superseded (nunca apagado)
/// - aresta: resolved + winner + by + motivo + ts
/// - decisao: claim kind=decision ligada as duas (memoria)
pub fn resolve(
    g: &Graph,
    winner_id: &str,
    loser_id: &str,
    reason: &str,
    by: &str,
) -> Result<Claim> {
    let reason = reason.trim();
    let w = g.claim(winner_id)?.ok_or_else(|| anyhow!("vencedor '{winner_id}' nao existe"))?;
    let l = g.claim(loser_id)?.ok_or_else(|| anyhow!("perdedor '{loser_id}' nao existe"))?;
    if w.id == l.id {
        anyhow::bail!("vencedor e perdedor nao podem ser a mesma claim");
    }
    if DEAD.contains(&w.status.as_str()) {
        anyhow::bail!("o vencedor '{winner_id}' ja esta em estado morto ({})", w.status);
    }
    if DEAD.contains(&l.status.as_str()) {
        anyhow::bail!("o perdedor '{loser_id}' ja esta em estado morto ({})", l.status);
    }
    let ts = now_ts();
    // a aresta tem de existir (o par e aberto) — sem ela nao ha
    // contradicao para resolver
    if !g.resolve_contradicts_edge(&w.id, &l.id, &w.id, by, reason, ts)? {
        anyhow::bail!("sem aresta CONTRADICTS entre {winner_id} e {loser_id}");
    }
    // vencedor: origem user + confianca da arbitragem (>= 0.9)
    let mut attrs: serde_json::Value =
        serde_json::from_str(&w.attrs).unwrap_or(serde_json::json!({}));
    if !attrs.is_object() {
        attrs = serde_json::json!({});
    }
    attrs["original_source"] = serde_json::json!(w.source);
    g.update_claim(&w.id, Some("verified"), Some(w.score.max(0.9)))?;
    g.set_claim_attrs(&w.id, &attrs.to_string())?;
    if w.source != "user" {
        // o source muda para "user" (a arbitragem do user e a origem
        // mais forte); a fiabilidade do fonte original ja foi usada
        g.set_claim_source(&w.id, "user")?;
    }
    // perdedor: superseded (o registro fica; nunca se apaga)
    g.update_claim(&l.id, Some("superseded"), None)?;
    // decisao registada como memoria (kind=decision, ligada as duas)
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
    Ok(g.claim(&did)?.ok_or_else(|| anyhow!("decisao nao ficou criada"))?)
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
    fn pares_abertos_e_resolucao() {
        let (d, g) = temp_graph();
        let a = g.next_claim_id().unwrap();
        let b = g.next_claim_id().unwrap();
        g.create_claim(&a, &draft("O custo mensal e 13,99 EUR", 0.9)).unwrap();
        g.create_claim(&b, &draft("O custo mensal e 15,99 EUR", 0.9)).unwrap();
        g.add_edge(&a, &b, "CONTRADICTS", "custos diferentes").unwrap();
        // par aberto (ningum em estado morto)
        let pairs = open_pairs(&g).unwrap();
        assert_eq!(pairs.len(), 1);
        assert!(question(&pairs[0]).contains("qual manda?"));
        // o user escolhe o vencedor
        let dec = resolve(&g, &a, &b, "o user confirmou 13,99", "user").unwrap();
        assert_eq!(dec.kind, "decision", "a decisao fica registada como memoria");
        let w = g.claim(&a).unwrap().unwrap();
        assert_eq!(w.status, "verified");
        assert!(w.score >= 0.9, "a confianca da arbitragem e >= 0.9");
        assert_eq!(w.source, "user");
        let l = g.claim(&b).unwrap().unwrap();
        assert_eq!(l.status, "superseded", "o perdedor nunca e apagado");
        // o par deixa de estar aberto
        assert!(open_pairs(&g).unwrap().is_empty());
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn resolver_sem_aresta_falha() {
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
