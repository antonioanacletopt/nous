/// 3.5/3.6 (plano RAG): lint do grafo a zero LLM + decaimento
/// reversivel. O lint corre no fim de cada sono e pela CLI
/// (`nous lint`); o relatorio fica em data/lint.jsonl (guarda os
/// ultimos 20) e as contradicoes abertas viram a pergunta
/// "«A» contradiz «B» — qual manda?" (arbitragem 4.4).
///
/// Severidades: warn (algo a corrigir), info (higiena), advisory
/// (nota de contexto).
///
/// Decaimento (3.6): tudo REVERSIVEL — prev_score + auto_demoted
/// ficam nos attrs e a reafirmacao (bump no sono) retira-os.
use crate::graph::Graph;
use crate::raw::now_ts;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

/// quantos relatorios guardar (o plano manda 20)
pub const LINT_KEEP: usize = 20;
const MAX_SAMPLES: usize = 5;
const DEMOTE_AFTER_SECS: i64 = 60 * 24 * 3600; // 60 dias
const DEMOTE_MAX_SCORE: f64 = 0.5;
const DEMOTE_DELTA: f64 = 0.10;
const DEMOTE_MIN_SCORE: f64 = 0.05;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct LintIssue {
    pub code: String,
    pub severity: String,
    pub count: u64,
    /// no maximo MAX_SAMPLES amostras (o relatorio e para ler)
    pub samples: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct LintReport {
    pub ts: i64,
    pub claims: usize,
    pub issues: Vec<LintIssue>,
    /// contradicoes abertas (ambas as pontas vivas), na forma da
    /// pergunta: "«A» contradiz «B»"
    pub open_contradictions: Vec<String>,
    /// 3.6: claims rebaixadas neste relatorio
    pub demoted: u64,
    /// 3.6: deadlines vencidas marcadas "deprecated"
    pub deprecated: u64,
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
    color.insert(node, 1); // em curso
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
    color.insert(node, 2); // fechado
    path.pop();
    None
}

fn short(t: &str, n: usize) -> String {
    let s: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
    s.chars().take(n).collect()
}

/// Lint + decaimento (o decaimento E parte do lint: ambos so correm
/// no sono — o writer unico, como tudo).
pub fn run(g: &Graph) -> Result<LintReport> {
    let claims = g.list_claims(100_000)?;
    let now = now_ts();
    let mut issues: Vec<LintIssue> = Vec::new();
    let mut demoted = 0u64;
    let mut deprecated = 0u64;

    // --- supersedes_cycle (warn): corrente nova->antiga em ciclo ---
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

    // --- dangling_superseded (warn): status sem aresta ---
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

    // --- contradicoes: obsoletas (info) vs abertas (pergunta) ---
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
                    open.push(format!(
                        "«{}» contradiz «{}»",
                        short(&x.text, 60),
                        short(&y.text, 60)
                    ));
                }
            }
            // uma ponta fora do limite de leitura: nao julgar
            _ => {}
        }
    }

    // --- provenancia orfa (advisory): fonte sem no Source ---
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

    // --- 3.6: decaimento reversivel ---
    for c in &claims {
        if c.kind == "gate" {
            continue;
        }
        // ja fora do jogo: nao se toca
        if ["false", "superseded", "deprecated"].contains(&c.status.as_str()) {
            continue;
        }
        // deadline vencida -> deprecated (decisao: SO deadlines —
        // um custo com data antiga e historia que o bebe precisa para
        // responder "quanto custava?"; se o preco mudou a aresta
        // SUPERSEDES trata, nao o decaimento)
        if c.kind == "deadline" && c.event_time > 0 && c.event_time < now {
            if let Err(e) = g.update_claim(&c.id, Some("deprecated"), None) {
                eprintln!("decaimento: falha em {}: {e}", c.id);
                continue;
            }
            deprecated += 1;
            continue;
        }
        // sem reafirmacao > 60 dias e score baixo: -0.10 com rastro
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
                    eprintln!("decaimento: falha nos attrs de {}: {e}", c.id);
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
    })
}

/// Guardar o relatorio (1 linha JSON; mantem os LINT_KEEP mais
/// recentes — a mesma rotacao do log de chamadas).
pub fn store(path: &Path, r: &LintReport) -> Result<()> {
    let line = serde_json::to_string(r)?;
    if path.exists() {
        let old = std::fs::read_to_string(path)?;
        let old_lines: Vec<&str> = old.lines().collect();
        // as mais RECENTES estao no fim: manter as LINT_KEEP-1
        // ultimas e anexar a nova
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

/// O ultimo relatorio guardado (para a CLI e a API).
pub fn latest(path: &Path) -> Option<LintReport> {
    let line = std::fs::read_to_string(path).ok()?.lines().last()?.to_string();
    serde_json::from_str(&line).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotacao_mantem_os_ultimos() {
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
