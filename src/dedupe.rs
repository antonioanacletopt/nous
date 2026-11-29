/// Dedupe do grafo (manutencao).
///
/// Causa raiz do problema: re-executar a migracao (migrate) criou as
/// mesmas claims de novo — o dedupe do migrate e DENTRO do lote e o
/// migrate escreve direto no grafo (o dedupe do sono so ve o RAW).
/// Medido 2026-11-27: 17.890 claims, 5.367 grupos partilhavam o mesmo
/// neo4j_id (30% do grafo redundante): 5.130 duplicados puros (mesmo
/// texto) + 237 versoes (texto mudou no re-import).
///
/// Regras (deterministico, zero LLM, idempotente — re-correr num grafo
/// limpo nao muda nada):
/// - grupos com o mesmo neo4j_id (o atributo da origem da migracao):
///   - MESMO texto normalizado = duplicado puro: apaga-se tudo menos
///     o mais ANTIGO (created, depois id) — fica o id estavel
///   - texto DIFERENTE = versoes: a mais recente fica; as mais antigas
///     ficam superseded (supersede = antigo mas verdadeiro) + aresta
///     SUPERSEDES (nova -> antiga, a convencao da casa)
/// - o "mantido" e preferencialmente um claim VIVO (verified/doxa):
///   se o user marcou a antiga false e a nova vive, a nova fica
/// - claims SEM neo4j_id nunca sao tocadas (claims nativas; o dedupe
///   delas e papel do sono via RAW)
/// - kind=secret nunca e tocado por esta ferramenta (operacao
///   irreversivel reservada a `nous forget`, com o cofre)
///
/// Dry-run: o relatorio sem escrita. O daemon tem de estar PARADO
/// (escritor unico, como a migrate).

use std::collections::HashMap;

use anyhow::Result;

use crate::graph::Graph;
use crate::text::norm_pt;

#[derive(Default, Debug)]
pub struct DedupeReport {
    pub total: usize,
    /// grupos com mesmo neo4j_id e >1 claim
    pub groups: usize,
    /// grupos com texto identico (duplicados puros)
    pub pure: usize,
    /// claims apagadas
    pub deleted: usize,
    /// grupos com texto diferente (versoes)
    pub versioned: usize,
    /// claims marcadas superseded
    pub superseded: usize,
    /// grupos ignorados (contem kind=secret)
    pub skipped_secret: usize,
}

/// neo4j_id do atributo da migracao (None = claim nativa ou attrs sem
/// parse — fail-soft, como o resto do sistema)
fn nid_of(c: &crate::graph::Claim) -> Option<String> {
    crate::graph::claim_attr(c, "neo4j_id")
}

/// a parte numerica do id (c12345 -> 12345) — tie-break deterministico
fn id_num(id: &str) -> u64 {
    id.trim_start_matches('c')
        .parse::<u64>()
        .unwrap_or(0)
}

fn is_alive(c: &crate::graph::Claim) -> bool {
    c.status == "verified" || c.status == "doxa"
}

/// Correr o dedupe (ver o cabecalho do modulo pelas regras).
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
        // texto normalizado (a mesma chave do dedupe da migracao e dos
        // evals — maiusculas/acentos nao distinguem versoes)
        let first = norm_pt(&claims[idxs[0]].text);
        let pure = idxs
            .iter()
            .all(|i| norm_pt(&claims[*i].text) == first);
        // ordem cronologica (created, depois id) — o mais antigo anda
        // primeiro, o mais recente no fim
        let mut order: Vec<usize> = idxs.clone();
        order.sort_by_key(|i| (claims[*i].created, id_num(&claims[*i].id)));
        // o mantido: puro = o mais antigo VIVO (ou o mais antigo);
        // versoes = o mais recente VIVO (ou o mais recente)
        let live: Vec<usize> = order.iter().copied().filter(|i| is_alive(&claims[*i])).collect();
        let keep = if pure {
            live.first().copied().unwrap_or(order[0])
        } else {
            live.last().copied().unwrap_or(*order.last().unwrap())
        };
        // as acoes, decididas ANTES de escrever (o dry-run e o apply
        // contam exatamente o mesmo)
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
                // a aresta completa a linhagem (lint: dangling_
                // superseded so marca quando a aresta falta)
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

    /// a ordem "antiga/recente" dos testes vem da ordem dos
    /// create_claim (created = now_ts; empate quebra pelo id)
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

    /// grafo temp com ficheiro proprio por teste (os testes correm em
    /// paralelo no mesmo processo)
    fn temp_graph(nome: &str) -> Graph {
        let dir = std::env::temp_dir().join(format!("dedupe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok();
        Graph::open(&dir.join(nome).to_string_lossy()).unwrap()
    }

    #[test]
    fn dedupe_puro_mantem_o_mais_antigo() {
        let g = temp_graph("g1.rl");
        let a1 = draft("O user mora em Lisboa.", r#"{"neo4j_id":"n1"}"#);
        let a2 = draft("O user mora em Lisboa.", r#"{"neo4j_id":"n1"}"#);
        let solo = draft("A mensalidade e 13,99 EUR.", r#"{"neo4j_id":"n2"}"#);
        let nativa = draft("Nota sem origem importada.", "{}");
        g.create_claim("c1", &a1).unwrap();
        g.create_claim("c2", &a2).unwrap();
        g.create_claim("c3", &solo).unwrap();
        g.create_claim("c4", &nativa).unwrap();

        // dry-run: relatorio sem escrita
        let dry = run(&g, true).unwrap();
        assert_eq!((dry.groups, dry.pure, dry.deleted, dry.versioned, dry.superseded), (1, 1, 1, 0, 0));
        assert_eq!(g.list_claims(100).unwrap().len(), 4);

        let rep = run(&g, false).unwrap();
        assert_eq!((rep.groups, rep.pure, rep.deleted, rep.versioned, rep.superseded), (1, 1, 1, 0, 0));
        let ids: Vec<String> = g.list_claims(100).unwrap().iter().map(|c| c.id.clone()).collect();
        assert!(ids.contains(&"c1".to_string())); // o mais antigo fica
        assert!(!ids.contains(&"c2".to_string())); // o duplicado sai
        assert!(ids.contains(&"c3".to_string())); // solo intocado
        assert!(ids.contains(&"c4".to_string())); // nativa intocada

        // idempotente: re-correr nao muda nada
        let rep2 = run(&g, false).unwrap();
        assert_eq!((rep2.groups, rep2.deleted, rep2.superseded), (0, 0, 0));
    }

    #[test]
    fn dedupe_versoes_mantem_a_mais_recente_e_supersede_a_linhagem() {
        let g = temp_graph("g2.rl");
        let v1 = draft("O user usa a ferramenta X.", r#"{"neo4j_id":"n1"}"#);
        let v2 = draft("O user usa a ferramenta Y (mudou em 2026).", r#"{"neo4j_id":"n1"}"#);
        g.create_claim("c1", &v1).unwrap();
        g.create_claim("c2", &v2).unwrap();

        let rep = run(&g, false).unwrap();
        assert_eq!((rep.versioned, rep.superseded, rep.deleted), (1, 1, 0));
        let c1 = g.claim("c1").unwrap().unwrap();
        let c2 = g.claim("c2").unwrap().unwrap();
        assert_eq!(c1.status, "superseded"); // a antiga nunca se apaga
        assert_eq!(c2.status, "verified"); // a recente manda
        // a linhagem ficou (nova -> antiga)
        let sup = g.directed_links("SUPERSEDES").unwrap();
        assert!(sup.contains(&("c2".to_string(), "c1".to_string())));
    }

    #[test]
    fn dedupe_nunca_toca_secrets() {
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
