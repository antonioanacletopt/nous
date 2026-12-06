/// 4.5 (RAG plan): level-2 gate lifecycle — baby behavior rules,
/// versioned and explicitly approved.
///
/// - a new rule is born "proposed" (doxa status, OUT of the prompt)
/// - only the user's explicit approval makes it verified (enters
///   the prompt)
/// - correction = new version: the old one becomes superseded
///   (never deleted) + SUPERSEDES edge (new -> old)
/// - duplicate guard: normalized text + token overlap, with force
///   override
/// - promotion by repetition: the audit counter (attrs) grows with
///   feedback acceptances on asks where the gate was in the prompt;
///   at GATE_PROMOTE_AT the gate becomes permanent
///
/// Zero LLM: behavior rules are approved by a human, not inferred.
use crate::graph::{Claim, ClaimDraft, Graph};
use crate::raw::now_ts;
use crate::text::{norm_pt, tokenize};
use anyhow::{anyhow, Result};

/// exact feedback acceptances needed to promote a gate to
/// "permanent" (audit number in attrs)
pub const GATE_PROMOTE_AT: u64 = 5;
/// content token overlap that makes two rules be considered
/// duplicates (intersection / the smaller set)
const DUP_OVERLAP: f64 = 0.8;

fn tokens(t: &str) -> Vec<String> {
    tokenize(t)
        .into_iter()
        .filter(|x| x.len() >= 3)
        .collect()
}

fn overlap(a: &[String], b: &[String]) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.iter().filter(|x| b.contains(*x)).count() as f64;
    let denom = a.len().min(b.len()) as f64;
    inter / denom
}

/// existing (live) gate that duplicates the text: identical
/// normalized text or high token overlap. `exclude` removes one id
/// (the correction compares against the other versions).
pub fn find_duplicate(g: &Graph, text: &str, exclude: Option<&str>) -> Result<Option<Claim>> {
    find_duplicate_kind(g, "gate", text, exclude)
}

/// the anti-duplicate guard generalized by kind (build 2: the
/// action-rule exceptions kind="action-rule" share the same guard).
/// `exclude` removes one id (the correction compares against the
/// other versions).
pub fn find_duplicate_kind(
    g: &Graph,
    kind: &str,
    text: &str,
    exclude: Option<&str>,
) -> Result<Option<Claim>> {
    let norm_new = norm_pt(text);
    let toks = tokens(text);
    for c in g.list_claims(1000)? {
        if c.kind != kind || c.status == "superseded" || c.status == "false" {
            continue;
        }
        if let Some(ex) = exclude {
            if c.id == ex {
                continue;
            }
        }
        if norm_pt(&c.text) == norm_new || overlap(&toks, &tokens(&c.text)) >= DUP_OVERLAP {
            return Ok(Some(c));
        }
    }
    Ok(None)
}

/// a new rule is born "proposed" (doxa): out of the prompt until
/// approval. The anti-duplicate guard blocks it unless force.
/// The author is the USER (the CLI and the /v1/gates/add
/// endpoint); the model's path (the gate_add tool, 5.16n) goes
/// through propose_source with source "modelo"
pub fn propose(g: &Graph, text: &str, force: bool) -> Result<Claim> {
    propose_source(g, text, force, "user")
}

/// propose with an explicit author (5.16n: the gate_add tool —
/// the MODEL registers the rule the user asked for; the graph
/// keeps who proposed it, the approval stays the user's)
pub fn propose_source(g: &Graph, text: &str, force: bool, source: &str) -> Result<Claim> {
    let text = text.trim();
    if text.is_empty() {
        anyhow::bail!("{}", crate::lang::ct("regra_texto"));
    }
    if !force {
        if let Some(d) = find_duplicate(g, text, None)? {
            anyhow::bail!("{}", crate::lang::cf2("gate_duplicado", &d.id, &d.text));
        }
    }
    let id = g.next_claim_id()?;
    let draft = ClaimDraft {
        text: text.to_string(),
        status: "doxa".into(),
        score: 0.5,
        source: source.to_string(),
        domain: "gates".into(),
        kind: "gate".into(),
        sensitivity: "public".into(),
        attrs: "{}".into(),
        event_time: now_ts(),
    };
    g.create_claim(&id, &draft)?;
    Ok(g.claim(&id)?.ok_or_else(|| anyhow!("{}", crate::lang::ct("gate_nao_criada")))?)
}

/// explicit approval: proposed -> verified (enters the prompt).
pub fn approve(g: &Graph, id: &str) -> Result<Claim> {
    let c = g.claim(id)?.ok_or_else(|| anyhow!("{}", crate::lang::cf1("claim_nao_existe", id)))?;
    if c.kind != "gate" {
        anyhow::bail!("{}", crate::lang::cf2("nao_e_gate", id, c.kind));
    }
    match c.status.as_str() {
        "doxa" => {}
        "verified" => anyhow::bail!("{}", crate::lang::ct("gate_verified")),
        st => anyhow::bail!("{}", crate::lang::cf2("gate_morto", id, st)),
    }
    g.update_claim(&id, Some("verified"), Some(1.0))?;
    Ok(g.claim(&id)?.ok_or_else(|| anyhow!("{}", crate::lang::ct("gate_nao_atualizada")))?)
}

/// correction = new version (task_rules): the old one becomes
/// superseded + SUPERSEDES (new -> old), never deleted. If the old
/// one was active, the new one is active (direct correction by the
/// user); if it was proposed, the new one is proposed (not approved
/// yet).
pub fn correct(g: &Graph, id: &str, new_text: &str) -> Result<Claim> {
    let new_text = new_text.trim();
    if new_text.is_empty() {
        anyhow::bail!("{}", crate::lang::ct("versao_vazia"));
    }
    let old = g.claim(id)?.ok_or_else(|| anyhow!("{}", crate::lang::cf1("claim_nao_existe", id)))?;
    if old.kind != "gate" {
        anyhow::bail!("{}", crate::lang::cf2("nao_e_gate", id, old.kind));
    }
    if old.status == "superseded" || old.status == "false" {
        anyhow::bail!("{}", crate::lang::cf2("gate_morto_corrige", id, old.status));
    }
    let version = {
        let v: serde_json::Value = serde_json::from_str(&old.attrs).unwrap_or(serde_json::json!({}));
        v.get("versao").and_then(|x| x.as_u64()).unwrap_or(1) + 1
    };
    let nid = g.next_claim_id()?;
    let attrs = serde_json::json!({
        "versao": version,
        "supera": old.id
    });
    let draft = ClaimDraft {
        text: new_text.to_string(),
        status: if old.status == "verified" {
            "verified".into()
        } else {
            "doxa".into()
        },
        score: 1.0,
        source: "user".into(),
        domain: "gates".into(),
        kind: "gate".into(),
        sensitivity: "public".into(),
        attrs: attrs.to_string(),
        event_time: now_ts(),
    };
    g.create_claim(&nid, &draft)?;
    g.add_edge(&nid, &old.id, "SUPERSEDES", "correccao de gate (4.5: nova versao)")?;
    g.update_claim(&old.id, Some("superseded"), None)?;
    Ok(g.claim(&nid)?.ok_or_else(|| anyhow!("{}", crate::lang::ct("versao_nao_criada")))?)
}

/// promotion by repetition: an accepted ask where the gate was in
/// the prompt counts into the audit (attrs.repeticoes); at
/// GATE_PROMOTE_AT the gate becomes permanent (attrs.permanente).
/// Returns the number of updated gates.
pub fn on_accept(g: &Graph, gate_ids: &[String]) -> Result<usize> {
    let mut n = 0;
    for id in gate_ids {
        let Some(c) = g.claim(id)? else {
            continue;
        };
        if c.kind != "gate" || c.status != "verified" {
            continue;
        }
        let mut a: serde_json::Value =
            serde_json::from_str(&c.attrs).unwrap_or(serde_json::json!({}));
        if !a.is_object() {
            a = serde_json::json!({});
        }
        let k = a.get("repeticoes").and_then(|x| x.as_u64()).unwrap_or(0) + 1;
        a["repeticoes"] = serde_json::json!(k);
        if k >= GATE_PROMOTE_AT
            && !a.get("permanente").and_then(|x| x.as_bool()).unwrap_or(false)
        {
            a["permanente"] = serde_json::json!(true);
        }
        g.set_claim_attrs(&c.id, &a.to_string())?;
        n += 1;
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    static TMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn temp_graph() -> (std::path::PathBuf, Graph) {
        let n = TMP.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let d = std::env::temp_dir().join(format!(
            "nous-tr-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&d).ok();
        let p = d.join("g.rl");
        let g = Graph::open(p.to_str().unwrap()).unwrap();
        (d, g)
    }

    #[test]
    fn overlap_same_and_different() {
        let a = tokens("responde sempre em portugues de portugal e sem markdown");
        let b = tokens("Responde SEMPRE em português de Portugal, sem markdown");
        assert!(overlap(&a, &b) >= DUP_OVERLAP);
        let c = tokens("nunca partilhes segredos com outros modelos");
        assert!(overlap(&a, &c) < DUP_OVERLAP);
    }

    #[test]
    fn propose_approve_correct() {
        let (d, g) = temp_graph();
        // born "proposed" (doxa), out of the prompt
        let c1 = propose(&g, "Responde sempre em pt-PT, nunca em pt-BR", false).unwrap();
        assert_eq!(c1.status, "doxa");
        // guards: same text (normalized) and high overlap
        let dup = find_duplicate(&g, "responde sempre em pt-PT, nunca em pt-BR!", None).unwrap();
        assert!(dup.is_some());
        assert!(propose(&g, "Responde sempre em pt-PT, nunca em pt-BR", false).is_err());
        // force passes
        let cf = propose(&g, "Responde sempre em pt-PT, nunca em pt-BR", true).unwrap();
        // explicit approval
        let a1 = approve(&g, &c1.id).unwrap();
        assert_eq!(a1.status, "verified");
        assert!(approve(&g, &c1.id).is_err(), "ja verified");
        // correction = new version: the old one becomes superseded (stays there)
        let c2 = correct(&g, &c1.id, "Responde em pt-PT, curto, em texto simples").unwrap();
        assert_eq!(c2.status, "verified", "correccao de gate ativa e ativa");
        let old = g.claim(&c1.id).unwrap().unwrap();
        assert_eq!(old.status, "superseded", "a antiga nunca e apagada");
        let v: serde_json::Value = serde_json::from_str(&c2.attrs).unwrap();
        assert_eq!(v["versao"].as_u64().unwrap(), 2);
        assert_eq!(v["supera"].as_str().unwrap(), c1.id);
        let _ = cf;
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn propose_source_marks_the_author() {
        // 5.16n: the model's gate_add tool — the graph keeps who
        // proposed the rule (the approval stays the user's)
        let (d, g) = temp_graph();
        let c = propose_source(&g, "Nunca afirmes o que nao verificaste", false, "modelo").unwrap();
        assert_eq!(c.status, "doxa");
        assert_eq!(c.kind, "gate");
        assert_eq!(c.source, "modelo");
        // the user's path keeps the author "user"
        let u = propose(&g, "A regra do user continua a ser do user", false).unwrap();
        assert_eq!(u.source, "user");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn correction_of_proposal_keeps_proposal() {
        let (d, g) = temp_graph();
        let c1 = propose(&g, "Cita sempre a fonte de cada facto", false).unwrap();
        let c2 = correct(&g, &c1.id, "Cita a fonte (id da claim) de cada facto").unwrap();
        assert_eq!(c2.status, "doxa", "proposta corrigida continua proposta");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn promotion_by_repetition_with_audit() {
        let (d, g) = temp_graph();
        let c1 = propose(&g, "Nunca inventes datas", false).unwrap();
        approve(&g, &c1.id).unwrap();
        for _ in 0..GATE_PROMOTE_AT {
            on_accept(&g, &[c1.id.clone()]).unwrap();
        }
        let final_claim = g.claim(&c1.id).unwrap().unwrap();
        let a: serde_json::Value = serde_json::from_str(&final_claim.attrs).unwrap();
        assert_eq!(a["repeticoes"].as_u64().unwrap(), GATE_PROMOTE_AT);
        assert_eq!(a["permanente"].as_bool().unwrap(), true);
        // idempotency of the flag: does not rewrite to mark again
        on_accept(&g, &[c1.id.clone()]).unwrap();
        let final_claim = g.claim(&c1.id).unwrap().unwrap();
        let a: serde_json::Value = serde_json::from_str(&final_claim.attrs).unwrap();
        assert_eq!(a["repeticoes"].as_u64().unwrap(), GATE_PROMOTE_AT + 1);
        std::fs::remove_dir_all(&d).ok();
    }
}
