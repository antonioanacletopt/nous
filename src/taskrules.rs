/// 4.5 (plano RAG): lifecycle dos gates nivel 2 — regras de
/// comportamento do bebe, versionadas e aprovadas explicitamente.
///
/// - regra nova nasce "proposed" (status doxa, FORA do prompt)
/// - so a aprovacao explicita do user a torna verified (entra no
///   prompt)
/// - correccao = nova versao: a antiga fica superseded (nunca
///   apagada) + aresta SUPERSEDES (nova -> antiga)
/// - guarda anti-duplicado: texto normalizado + sobreposicao de
///   tokens, com override force
/// - promocao por repeticao: o contador de auditoria (attrs) cresce
///   com as aceitacoes de feedback em asks onde o gate estava no
///   prompt; em GATE_PROMOTE_AT o gate fica permanente
///
/// Zero LLM: regras de comportamento sao aprovadas por humano, nao
/// inferidas.
use crate::graph::{Claim, ClaimDraft, Graph};
use crate::raw::now_ts;
use crate::text::{norm_pt, tokenize};
use anyhow::{anyhow, Result};

/// aceitacoes de feedback precisas para promover um gate a
/// "permanente" (numero de auditoria em attrs)
pub const GATE_PROMOTE_AT: u64 = 5;
/// sobreposicao de tokens de conteudo que faz duas regras serem
/// consideradas duplicadas (interseccao / o conjunto mais pequeno)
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

/// gate existente (viva) que e duplicado do texto: texto normalizado
/// identico ou sobreposicao de tokens alta. `exclude` retira um id
/// (a correccao compara contra as outras versoes).
pub fn find_duplicate(g: &Graph, text: &str, exclude: Option<&str>) -> Result<Option<Claim>> {
    find_duplicate_kind(g, "gate", text, exclude)
}

/// a guarda anti-duplicado generalizada por kind (build 2: as
/// excecoes de acao kind="action-rule" partilham a mesma guarda).
/// `exclude` retira um id (a correccao compara contra as outras
/// versoes).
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

/// regra nova nasce "proposed" (doxa): fora do prompt ate a
/// aprovacao. A guarda anti-duplicado bloqueia a menos que force.
pub fn propose(g: &Graph, text: &str, force: bool) -> Result<Claim> {
    let text = text.trim();
    if text.is_empty() {
        anyhow::bail!("texto da regra vazio");
    }
    if !force {
        if let Some(d) = find_duplicate(g, text, None)? {
            anyhow::bail!(
                "duplicado do gate '{}' ({}). Registar mesmo assim: usa force",
                d.id,
                d.text
            );
        }
    }
    let id = g.next_claim_id()?;
    let draft = ClaimDraft {
        text: text.to_string(),
        status: "doxa".into(),
        score: 0.5,
        source: "user".into(),
        domain: "gates".into(),
        kind: "gate".into(),
        sensitivity: "public".into(),
        attrs: "{}".into(),
        event_time: now_ts(),
    };
    g.create_claim(&id, &draft)?;
    Ok(g.claim(&id)?.ok_or_else(|| anyhow!("gate nao ficou criada"))?)
}

/// aprovacao explicita: proposed -> verified (entra no prompt).
pub fn approve(g: &Graph, id: &str) -> Result<Claim> {
    let c = g.claim(id)?.ok_or_else(|| anyhow!("claim '{id}' nao existe"))?;
    if c.kind != "gate" {
        anyhow::bail!("a claim '{id}' nao e um gate (tipo: {})", c.kind);
    }
    match c.status.as_str() {
        "doxa" => {}
        "verified" => anyhow::bail!("o gate '{id}' ja e verified"),
        st => anyhow::bail!("o gate '{id}' ja esta em estado morto ({st})"),
    }
    g.update_claim(&id, Some("verified"), Some(1.0))?;
    Ok(g.claim(&id)?.ok_or_else(|| anyhow!("gate nao ficou atualizada"))?)
}

/// correccao = nova versao (task_rules): a antiga fica superseded +
/// SUPERSEDES (nova -> antiga), nunca apagada. Se a antiga era
/// ativa, a nova e ativa (correccao direta do user); se era
/// proposed, a nova e proposed (ainda nao foi aprovada).
pub fn correct(g: &Graph, id: &str, new_text: &str) -> Result<Claim> {
    let new_text = new_text.trim();
    if new_text.is_empty() {
        anyhow::bail!("texto da nova versao vazio");
    }
    let old = g.claim(id)?.ok_or_else(|| anyhow!("claim '{id}' nao existe"))?;
    if old.kind != "gate" {
        anyhow::bail!("a claim '{id}' nao e um gate (tipo: {})", old.kind);
    }
    if old.status == "superseded" || old.status == "false" {
        anyhow::bail!(
            "o gate '{id}' ja esta em estado morto ({}); corrige uma versao viva",
            old.status
        );
    }
    let ver = {
        let v: serde_json::Value = serde_json::from_str(&old.attrs).unwrap_or(serde_json::json!({}));
        v.get("versao").and_then(|x| x.as_u64()).unwrap_or(1) + 1
    };
    let nid = g.next_claim_id()?;
    let attrs = serde_json::json!({
        "versao": ver,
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
    Ok(g.claim(&nid)?.ok_or_else(|| anyhow!("nova versao nao ficou criada"))?)
}

/// promocao por repeticao: o ask aceito em que o gate estava no
/// prompt conta na auditoria (attrs.repeticoes); em GATE_PROMOTE_AT
/// o gate fica permanente (attrs.permanente). Devolve o numero de
/// gates atualizados.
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
    fn overlap_igual_e_diferente() {
        let a = tokens("responde sempre em portugues de portugal e sem markdown");
        let b = tokens("Responde SEMPRE em português de Portugal, sem markdown");
        assert!(overlap(&a, &b) >= DUP_OVERLAP);
        let c = tokens("nunca partilhes segredos com outros modelos");
        assert!(overlap(&a, &c) < DUP_OVERLAP);
    }

    #[test]
    fn propor_aprovar_corrigir() {
        let (d, g) = temp_graph();
        // nasce proposed (doxa), fora do prompt
        let c1 = propose(&g, "Responde sempre em pt-PT, nunca em pt-BR", false).unwrap();
        assert_eq!(c1.status, "doxa");
        // guardas: o mesmo texto (normalizado) e sobreposicao alta
        let dup = find_duplicate(&g, "responde sempre em pt-PT, nunca em pt-BR!", None).unwrap();
        assert!(dup.is_some());
        assert!(propose(&g, "Responde sempre em pt-PT, nunca em pt-BR", false).is_err());
        // force passa
        let cf = propose(&g, "Responde sempre em pt-PT, nunca em pt-BR", true).unwrap();
        // aprovacao explicita
        let a1 = approve(&g, &c1.id).unwrap();
        assert_eq!(a1.status, "verified");
        assert!(approve(&g, &c1.id).is_err(), "ja verified");
        // correccao = nova versao: a antiga fica superseded (fica la)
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
    fn correccao_de_proposta_mantem_proposta() {
        let (d, g) = temp_graph();
        let c1 = propose(&g, "Cita sempre a fonte de cada facto", false).unwrap();
        let c2 = correct(&g, &c1.id, "Cita a fonte (id da claim) de cada facto").unwrap();
        assert_eq!(c2.status, "doxa", "proposta corrigida continua proposta");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn promocao_por_repeticao_com_auditoria() {
        let (d, g) = temp_graph();
        let c1 = propose(&g, "Nunca inventes datas", false).unwrap();
        approve(&g, &c1.id).unwrap();
        for _ in 0..GATE_PROMOTE_AT {
            on_accept(&g, &[c1.id.clone()]).unwrap();
        }
        let fin = g.claim(&c1.id).unwrap().unwrap();
        let a: serde_json::Value = serde_json::from_str(&fin.attrs).unwrap();
        assert_eq!(a["repeticoes"].as_u64().unwrap(), GATE_PROMOTE_AT);
        assert_eq!(a["permanente"].as_bool().unwrap(), true);
        // idempotencia do flag: nao reescreve a marcar outra vez
        on_accept(&g, &[c1.id.clone()]).unwrap();
        let fin = g.claim(&c1.id).unwrap().unwrap();
        let a: serde_json::Value = serde_json::from_str(&fin.attrs).unwrap();
        assert_eq!(a["repeticoes"].as_u64().unwrap(), GATE_PROMOTE_AT + 1);
        std::fs::remove_dir_all(&d).ok();
    }
}
