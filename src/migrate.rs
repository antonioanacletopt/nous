/// Fase 7 (plano RAG): migracao deterministica da camada de
/// conhecimento do RAG (Neo4j) para o grafo do Nous. Zero LLM: o
/// export chega como JSON (Cypher -> API HTTP do Neo4j) e o mapeamento
/// e regra fixa por label/ktype. Fidelidade total — o 8B nao toca no
/// transporte (re-extrair meses de destilado era perder ouro).
///
/// Fontes: "neo4j-rag" (reliability 0.9) para o destilado; "user"
/// (1.0) so para regras com origem user (o dono e a fonte da regra).
///
/// O que NAO migra (por design, documentado no log-discussao):
/// - indice de codigo (CodeChunk, CodeFunction, CodeModule, File, ...)
///   ~129k nos: derivavel (reindexa-se dos ficheiros quando precisar)
/// - conversas cruas (OpencodeMessage, RawMessage) ~91k nos: vivem na
///   base local do OpenCode
/// - telemetria (ModelOutcome, TestRun, ...) ~10k nos: nao e memoria
/// - o unico :Secret (Fernet): a chave e derivada de passphrase do
///   user que nao viaja no export; o dono pode re-regista-lo no vault
use anyhow::Result;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::entities;
use crate::graph::{ClaimDraft, Graph};
use crate::text::norm_pt;

/// a fonte da migracao (reliability 0.9: destilado de meses, mas
/// produzido por um sistema, nao dito pelo dono)
pub const SOURCE_NAME: &str = "neo4j-rag";
pub const SOURCE_RELIABILITY: f64 = 0.9;
/// 7: tamanho minimo (chars) para o texto virar claim — abaixo disso e
/// so um nome (vai para a tabela de entidades 6.3, nao para o grafo)
const MIN_TEXT_LEN: usize = 20;

/// 7: um no do export (labels + propriedades, sem o vetor de embed).
/// `props` chega OU como objeto JSON OU como string JSON serializada
/// (o export PowerShell serializa OrderedHashtable para string para
/// evitar ambiguidade de casing no PS7).
#[derive(Deserialize)]
pub struct ExportNode {
    pub labels: Vec<String>,
    #[serde(deserialize_with = "de_props")]
    pub props: serde_json::Value,
}

fn de_props<'de, D: serde::Deserializer<'de>>(d: D) -> Result<serde_json::Value, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    match v {
        serde_json::Value::String(s) => {
            serde_json::from_str(&s).map_err(serde::de::Error::custom)
        }
        other => Ok(other),
    }
}

/// 7: par SUPERSEDES do Neo4j (winner = o no mais novo, que manda)
#[derive(Deserialize)]
pub struct SupPair {
    pub winner: String,
    pub loser: String,
}

/// 7: nome de entidade/feature (alimenta a tabela 6.3)
#[derive(Deserialize)]
pub struct EntName {
    pub name: String,
    #[serde(default)]
    #[allow(dead_code)]
    pub project: String,
}

/// 7: o resultado de mapear um no do export para uma claim
pub struct Mapped {
    pub text: String,
    pub kind: String,
    pub domain: String,
    pub source: String,
    pub event_time: i64,
    pub attrs: String,
    pub neo4j_id: String,
}

fn prop_str(p: &serde_json::Value, k: &str) -> String {
    match p.get(k) {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Number(n)) => n.to_string(),
        Some(serde_json::Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

/// lista de steps do export (ex.: "steps" dos playbooks) -> texto
/// unico. No Neo4j a propriedade chega OU como array OU como string
/// com JSON serializado (a API HTTP devolve os dois formatos consoante
/// o no) — os dois caminhos.
fn prop_steps(p: &serde_json::Value, k: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(v) = p.get(k) {
        match v {
            serde_json::Value::Array(a) => {
                parts.extend(a.iter().filter_map(|x| x.as_str().map(String::from)))
            }
            serde_json::Value::String(s) => {
                if let Ok(vec) = serde_json::from_str::<Vec<String>>(s) {
                    parts.extend(vec);
                }
            }
            _ => {}
        }
    }
    parts
        .into_iter()
        .filter(|s| !s.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" | ")
}

/// 7: data ISO ("2026-06-16T21:15:57.887353+01:00") -> unix. Ignora a
/// fracao e o timezone (aproximacao consistente — o que importa e a
/// ordem no dedupe). 0 se nao parsear.
pub fn iso_to_unix(s: &str) -> i64 {
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' {
        return 0;
    }
    let num = |a: usize, n: usize| -> Option<i64> {
        let mut v = 0i64;
        for &c in &b[a..a + n] {
            if !c.is_ascii_digit() {
                return None;
            }
            v = v * 10 + (c - b'0') as i64;
        }
        Some(v)
    };
    let (y, mo, d, h, mi, se) = match (
        num(0, 4),
        num(5, 2),
        num(8, 2),
        num(11, 2),
        num(14, 2),
        num(17, 2),
    ) {
        (Some(y), Some(mo), Some(d), Some(h), Some(mi), Some(se)) => (y, mo, d, h, mi, se),
        _ => return 0,
    };
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return 0;
    }
    days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + se
}

/// dias desde a epoch (Gregoriana proleptica, algoritmo de Hinnant)
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// 7: mapear um no do export para uma claim (None = nao vira claim:
/// sem texto util ou flag desativada). Deterministico.
pub fn map_node(labels: &[String], props: &serde_json::Value) -> Option<Mapped> {
    let has = |l: &str| labels.iter().any(|x| x == l);
    let content = prop_str(props, "content");
    let summary = prop_str(props, "summary");
    let description = prop_str(props, "description");
    let name = prop_str(props, "name");
    let key = prop_str(props, "key");
    let value = prop_str(props, "value");
    let title = prop_str(props, "title");
    let note = prop_str(props, "note");
    let ktype = prop_str(props, "ktype");
    let scope = prop_str(props, "scope");
    let project_id = prop_str(props, "project_id");
    let origin = prop_str(props, "origin");
    let is_pref = has("Preference")
        || has("GlobalPreference")
        || has("ProjectPreference")
        || has("LearnedPreference");

    // instrucao desativada nao e conhecimento (flag morta no RAG)
    if has("SystemInstruction")
        && props
            .get("enabled")
            .and_then(|v| v.as_bool())
            == Some(false)
    {
        return None;
    }

    // texto por tipo (do mais especifico ao generico)
    let text = if has("GateRule") {
        let cond = prop_str(props, "condition");
        let eff = prop_str(props, "effect");
        let reason = prop_str(props, "reason");
        let mut t = format!("Gate: {cond} -> {eff}");
        if !reason.is_empty() {
            t = format!("{t} (motivo: {reason})");
        }
        t
    } else if is_pref {
        // SEMPRE com a key (o topic da preferencia — "search.engine:
        // DuckDuckGo without API key" e pesquisavel; o valor so, nao)
        if !key.is_empty() && !value.is_empty() {
            format!("{key}: {value}")
        } else if !value.is_empty() {
            value
        } else {
            description
        }
    } else if has("TwoTierContent") {
        // 8: conteudo de duas camadas (o Atlantic usa este label)
        // properties: title, tier1 (resumo), tier2 (detalhe), project_id
        let tier1 = prop_str(props, "tier1");
        let tier2 = prop_str(props, "tier2");
        if !title.is_empty() && !tier1.is_empty() {
            if !tier2.is_empty() {
                format!("{title}: {tier1} (detalhe: {tier2})")
            } else {
                format!("{title}: {tier1}")
            }
        } else if !tier1.is_empty() {
            tier1
        } else {
            title
        }
    } else if has("OpencodeSession") {
        // 8: sessoes do OpenCode (historico de trabalho por projeto)
        // properties: id, project_id, started_at, summary, key_decisions
        let summary = prop_str(props, "summary");
        let decisions = prop_str(props, "key_decisions");
        if !summary.is_empty() && !decisions.is_empty() {
            format!("{summary} (decisoes: {decisions})")
        } else if !summary.is_empty() {
            summary
        } else if !decisions.is_empty() {
            decisions
        } else {
            name
        }
    } else if has("CommunityReport") {
        // 8: relatorios das comunidades (agrupamentos semanticos)
        // properties: community_id, title, summary, member_count
        let summary = prop_str(props, "summary");
        if !title.is_empty() && !summary.is_empty() {
            format!("{title}: {summary}")
        } else if !summary.is_empty() {
            summary
        } else {
            title
        }
    } else if has("Assumption") {
        // 8: pressupostos (ADR) — properties: content, status
        let status = prop_str(props, "status");
        if !content.is_empty() {
            if !status.is_empty() {
                format!("{content} (status: {status})")
            } else {
                content
            }
        } else {
            description
        }
    } else if has("ProjectConvention") {
        // 8: convencoes de projeto — properties: name, description, project_id
        if !name.is_empty() && !description.is_empty() {
            format!("{name}: {description}")
        } else if !description.is_empty() {
            description
        } else {
            name
        }
    } else if has("Lesson") {
        // 8: lições (Learning + Lesson) — properties: content, topic
        if !content.is_empty() {
            content
        } else {
            description
        }
    } else if !content.is_empty() {
        content
    } else if has("CodingStandard")
        || has("DesignRule")
        || has("LintRule")
        || has("SonarRule")
        || has("Policy")
        || has("AnalysisFinding")
    {
        if !title.is_empty() && !description.is_empty() {
            format!("{title}: {description}")
        } else if !description.is_empty() {
            description
        } else {
            title
        }
    } else if has("Feature") {
        let d = prop_str(props, "llm_description");
        if d.len() >= MIN_TEXT_LEN {
            format!("{name}: {d}")
        } else {
            String::new() // so nome -> entidade 6.3, nao claim
        }
    } else if has("Routine") || has("KnowledgeItem") {
        let extra = if has("KnowledgeItem") { note } else { description };
        if extra.len() >= MIN_TEXT_LEN {
            format!("{name}: {extra}")
        } else {
            name
        }
    } else if summary.len() >= MIN_TEXT_LEN {
        summary
    } else if description.len() >= MIN_TEXT_LEN {
        if name.is_empty() {
            description
        } else {
            format!("{name}: {description}")
        }
    } else {
        // Document/Playbook: o corpo e o array "steps" (o nome so
        // fica abaixo do MIN_TEXT_LEN e so ele seria migar lixo)
        let steps = prop_steps(props, "steps");
        if !name.is_empty() && !steps.is_empty() {
            format!("{name}: {steps}")
        } else {
            name
        }
    };
    let text = text.trim().to_string();
    if text.len() < MIN_TEXT_LEN {
        return None;
    }

    // kind: so regras GERAIS de origem user viram gate ativo (as
    // verificadas entram no prompt de todo ask — 38 regras de projeto
    // ali afogariam o bebe); o resto e conhecimento recuperavel
    let is_rule_node = has("TaskRule") || has("GateRule");
    let user_origin = origin == "user";
    let kind = if is_rule_node
        && project_id.is_empty()
        && (scope == "global" || scope == "user")
        && user_origin
    {
        "gate".to_string()
    } else if ktype.contains("decision") || has("ArchitectureDecision") || has("Decision") {
        "decision".to_string()
    } else if has("SystemInstruction") || ktype == "preference" || is_pref {
        "preference".to_string()
    } else if has("TwoTierContent") || has("OpencodeSession") || has("CommunityReport") {
        // 8: conhecimento de projeto (conteudo, sessoes, relatorios)
        "fact".to_string()
    } else if has("Assumption") {
        // 8: pressupostos sao decisoes (ou viram falsas)
        "decision".to_string()
    } else if has("ProjectConvention") || has("Lesson") {
        // 8: convencoes e lições sao preferencias/estilos
        "preference".to_string()
    } else {
        "fact".to_string()
    };
    let source = if is_rule_node && user_origin {
        "user".to_string()
    } else {
        SOURCE_NAME.to_string()
    };
    let domain = if project_id.is_empty() {
        "geral".to_string()
    } else {
        project_id
    };

    // attrs: rastro da origem (para auditoria e possivel re-processo)
    let mut a = serde_json::Map::new();
    for (k, v) in [
        ("neo4j_id", prop_str(props, "id")),
        ("topic", prop_str(props, "topic")),
        ("ktype", ktype.clone()),
        ("scope", scope.clone()),
        ("origin", origin.clone()),
        ("task", prop_str(props, "task")),
        ("key", key.clone()),
        ("source_file", prop_str(props, "source_file")),
        ("category", prop_str(props, "category")),
        ("applyTo", prop_str(props, "applyTo")),
        ("severity", prop_str(props, "severity")),
        ("priority", prop_str(props, "priority")),
        ("confidence", prop_str(props, "confidence")),
        ("version", prop_str(props, "version")),
        ("community_id", prop_str(props, "community_id")),
        ("status", prop_str(props, "status")),
    ] {
        if !v.is_empty() {
            a.insert(k.to_string(), serde_json::Value::String(v));
        }
    }

    Some(Mapped {
        text,
        kind,
        domain,
        source,
        event_time: iso_to_unix(&prop_str(props, "created_at")),
        attrs: serde_json::to_string(&a).unwrap_or_else(|_| "{}".to_string()),
        neo4j_id: prop_str(props, "id"),
    })
}

#[derive(Default)]
pub struct Report {
    pub nodes: usize,
    pub created: usize,
    pub skipped_no_text: usize,
    pub deduped: usize,
    pub superseded: usize,
    pub entities_added: usize,
    pub gates: usize,
    pub decisions: usize,
    pub preferences: usize,
    pub facts: usize,
}

/// 7: correr a migracao (o daemon tem de estar PARADO — escritor
/// unico). Idempotente: re-executar o mesmo export nao duplica —
/// dedupe por texto normalizado DENTRO do lote + 8: contra o grafo
/// existente (por origem neo4j_id e por texto; a liçao da
/// re-importacao 2026-11-26, que duplicou 5.4k claims porque so havia
/// o dedupe do lote). Texto da mesma origem mudado entre exports =
/// versao: cria a nova e supersede a antiga.
pub fn run(
    graph: &Graph,
    nodes: &[ExportNode],
    supers: &[SupPair],
    ent_names: &[EntName],
    data_dir: &Path,
) -> Result<Report> {
    if graph.source_reliability(SOURCE_NAME).is_none() {
        graph.add_source(SOURCE_NAME, "migracao do RAG", SOURCE_RELIABILITY)?;
    }
    if graph.source_reliability("user").is_none() {
        graph.add_source("user", "o proprio user", 1.0)?;
    }

    // mapear + dedupe por texto normalizado (ganha o mais recente)
    let mut by_text: HashMap<String, (i64, Mapped)> = HashMap::new();
    let mut skipped = 0usize;
    let mut mapped = 0usize;
    for n in nodes {
        match map_node(&n.labels, &n.props) {
            Some(m) => {
                mapped += 1;
                let key = norm_pt(&m.text);
                match by_text.get(&key) {
                    Some((t, _)) if *t >= m.event_time => {}
                    _ => {
                        by_text.insert(key, (m.event_time, m));
                    }
                }
            }
            None => skipped += 1,
        }
    }

    let mut id_map: HashMap<String, String> = HashMap::new();
    let mut rep = Report {
        nodes: nodes.len(),
        skipped_no_text: skipped,
        ..Default::default()
    };
    // 8: IDEMPOTENCIA ENTRE EXECUCOES (liçao da re-importacao
    // 2026-11-26: 5.4k duplicados — o dedupe acima so ve o lote e o
    // migrate escreve direto no grafo, fora do dedupe do sono).
    // Indicial as claims ja existentes por origem (neo4j_id) e por
    // texto: re-correr o mesmo export nao cria nada de novo.
    // (claim_id, texto_normalizado, estado)
    let mut existing_by_nid: HashMap<String, Vec<(String, String, String)>> = HashMap::new();
    let mut existing_texts: HashSet<String> = HashSet::new();
    for c in &graph.list_claims(100_000)? {
        let t = norm_pt(&c.text);
        existing_texts.insert(t.clone());
        if let Some(n) = crate::graph::claim_attr(c, "neo4j_id") {
            existing_by_nid
                .entry(n)
                .or_default()
                .push((c.id.clone(), t, c.status.clone()));
        }
    }
    for (_, (_t, m)) in by_text.into_iter() {
        // 8: a mesma origem ou o mesmo texto ja estao no grafo -> nao
        // recriar. Origem existe mas o texto mudou -> versao: cria a
        // nova e supersede a antiga (a mesma semantica do Neo4j)
        let ntext = norm_pt(&m.text);
        let group = existing_by_nid.get(&m.neo4j_id).cloned();
        if let Some(g) = &group {
            if g.iter().any(|(_, t, _)| *t == ntext) {
                continue;
            }
        } else if existing_texts.contains(&ntext) {
            continue;
        }
        let id = graph.next_claim_id()?;
        let score = if m.source == "user" {
            1.0
        } else {
            SOURCE_RELIABILITY
        };
        let draft = ClaimDraft {
            text: m.text,
            status: "verified".to_string(),
            score,
            source: m.source,
            domain: m.domain,
            kind: m.kind.clone(),
            sensitivity: "personal".to_string(),
            attrs: m.attrs,
            event_time: m.event_time,
        };
        graph.create_claim(&id, &draft)?;
        if let Some(g) = group {
            for (old_id, _, st) in &g {
                if st == "verified" || st == "doxa" {
                    graph.update_claim(old_id, Some("superseded"), None)?;
                    graph.add_edge(
                        &id,
                        old_id,
                        "SUPERSEDES",
                        "migracao: versao anterior da mesma origem",
                    )?;
                    rep.superseded += 1;
                }
            }
        }
        // o indice acompanha (uma segunda entrada do mesmo nid no
        // MESMO lote nao pode criar dois vencedores)
        existing_by_nid
            .entry(m.neo4j_id.clone())
            .or_default()
            .push((id.clone(), ntext, "verified".to_string()));
        id_map.insert(m.neo4j_id.clone(), id);
        rep.created += 1;
        match m.kind.as_str() {
            "gate" => rep.gates += 1,
            "decision" => rep.decisions += 1,
            "preference" => rep.preferences += 1,
            _ => rep.facts += 1,
        }
    }
    rep.deduped = mapped - rep.created;

    // supersedes do Neo4j: o perdedor fica superseded (nunca apagado).
    // Guarda: so se o VENCEDOR tambem migrou como claim — se o mais
    // novo foi so nome (Feature sem descricao -> entidade 6.3), o
    // perdedor continua a ser a melhor versao do conhecimento e fica
    // verified
    for p in supers {
        if !id_map.contains_key(&p.winner) {
            continue;
        }
        if let Some(loser_id) = id_map.get(&p.loser) {
            graph.update_claim(loser_id, Some("superseded"), None)?;
            // a aresta completa a linhagem (lint: dangling_superseded
            // so marca quando a aresta falta; convention da casa:
            // nova -> antiga)
            if let Some(winner_id) = id_map.get(&p.winner) {
                if winner_id != loser_id {
                    graph.add_edge(
                        winner_id,
                        loser_id,
                        "SUPERSEDES",
                        "migracao do RAG (linhagem do Neo4j)",
                    )?;
                }
            }
            rep.superseded += 1;
        }
    }

    // 6.3: a tabela de entidades cresce com os nomes exportados
    // (canonica = norm_pt; o grow trata MERGE/dedupe)
    let table = crate::entities::EntityTable::open(data_dir);
    let mut ents = table.load().unwrap_or_default();
    let before = ents.len();
    let now = crate::raw::now_ts();
    for e in ent_names {
        if (2..=80).contains(&e.name.trim().len()) {
            entities::grow(&mut ents, &e.name, now);
        }
    }
    if ents.len() != before {
        table.save(&ents)?;
    }
    rep.entities_added = ents.len() - before;
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(labels: &[&str], props: serde_json::Value) -> ExportNode {
        ExportNode {
            labels: labels.iter().map(|s| s.to_string()).collect(),
            props,
        }
    }

    #[test]
    fn iso_to_unix_casos_base() {
        assert_eq!(iso_to_unix("1970-01-01T00:00:00"), 0);
        assert_eq!(iso_to_unix("1970-01-01T00:00:00.123456+00:00"), 0);
        // 2026-01-01 = 1767225600 (verificado contra o epoch civil)
        assert_eq!(iso_to_unix("2026-01-01T00:00:00Z"), 1_767_225_600);
        assert_eq!(iso_to_unix("2026-01-01T01:00:00+00:00"), 1_767_225_600 + 3600);
        assert_eq!(iso_to_unix("lixo"), 0);
        assert_eq!(iso_to_unix("2026-13-01T00:00:00"), 0);
    }

    #[test]
    fn learning_ktype_decision_vira_decision() {
        let n = node(
            &["Learning"],
            serde_json::json!({
                "id": "l1", "ktype": "auto-extraction-decision",
                "project_id": "demo-rag", "content": "Decisao: o ranking do tier technology tem 5 niveis de precedencia.",
                "created_at": "2026-10-05T10:00:00"
            }),
        );
        let m = map_node(&n.labels, &n.props).unwrap();
        assert_eq!(m.kind, "decision");
        assert_eq!(m.domain, "demo-rag");
        assert_eq!(m.source, SOURCE_NAME);
        assert_eq!(m.neo4j_id, "l1");
        assert!(m.attrs.contains("\"ktype\""));
    }

    #[test]
    fn regra_global_de_user_vira_gate() {
        let n = node(
            &["TaskRule"],
            serde_json::json!({
                "id": "t1", "scope": "global", "origin": "user",
                "project_id": "", "content": "REGRA GLOBAL: nunca fazer commit sem autorizacao expressa do user.",
                "created_at": "2026-11-09T19:06:37"
            }),
        );
        let m = map_node(&n.labels, &n.props).unwrap();
        assert_eq!(m.kind, "gate");
        assert_eq!(m.source, "user");
        assert_eq!(m.domain, "geral");
        // regra com escopo de projeto nao e gate ativo (e conhecimento)
        let n2 = node(
            &["TaskRule"],
            serde_json::json!({
                "id": "t2", "scope": "user+project", "origin": "user",
                "project_id": "CLOAK", "content": "Regra do CLOAK: o commit da FE exige npm run build sem warnings primeiro.",
                "created_at": "2026-11-09T19:06:39"
            }),
        );
        let m2 = map_node(&n2.labels, &n2.props).unwrap();
        assert_eq!(m2.kind, "fact");
        assert_eq!(m2.domain, "CLOAK");
    }

    #[test]
    fn feature_so_nome_nao_vira_claim() {
        let n = node(
            &["Feature"],
            serde_json::json!({"id": "f1", "name": "opencode::ui", "project_id": "rag"}),
        );
        assert!(map_node(&n.labels, &n.props).is_none());
        let n2 = node(
            &["Feature"],
            serde_json::json!({
                "id": "f2", "name": "opencode::tui",
                "llm_description": "A interface de terminal do opencode: renderizacao de sessoes em tempo real.",
                "project_id": "rag"
            }),
        );
        let m = map_node(&n2.labels, &n2.props).unwrap();
        assert!(m.text.starts_with("opencode::tui:"));
        assert_eq!(m.kind, "fact");
    }

    #[test]
    fn instrucao_desativada_nao_migra() {
        let n = node(
            &["SystemInstruction"],
            serde_json::json!({
                "id": "s1", "content": "Regra de output antiga que foi desativada no RAG.",
                "enabled": false, "scope": "global"
            }),
        );
        assert!(map_node(&n.labels, &n.props).is_none());
        // ativa -> preference (como o user quer o output/trabalho)
        let n2 = node(
            &["SystemInstruction"],
            serde_json::json!({
                "id": "s2", "content": "Para diagramas, usar sintaxe Mermaid dentro de blocos de codigo.",
                "enabled": true, "scope": "global"
            }),
        );
        let m = map_node(&n2.labels, &n2.props).unwrap();
        assert_eq!(m.kind, "preference");
    }

    #[test]
    fn community_report_e_preference() {
        let n = node(
            &["CommunityReport"],
            serde_json::json!({
                "id": "cr1", "project_id": "demo-rag",
                "summary": "Estes componentes formam o sistema de gestao de preferencias em FastAPI."
            }),
        );
        let m = map_node(&n.labels, &n.props).unwrap();
        assert_eq!(m.kind, "fact");
        assert_eq!(m.domain, "demo-rag");
        let p = node(
            &["Preference"],
            serde_json::json!({
                "id": "p1", "project_id": "CLOAK",
                "key": "cloak.api.sem_roles", "value": "Sem roles no CAMP: nao aplicar permissoes locais."
            }),
        );
        let mp = map_node(&p.labels, &p.props).unwrap();
        assert_eq!(mp.kind, "preference");
        // a key (topic) nunca se perde, qualquer que seja o tamanho
        // do valor
        assert_eq!(mp.text, "cloak.api.sem_roles: Sem roles no CAMP: nao aplicar permissoes locais.");
    }

    #[test]
    fn document_steps_vira_claim() {
        // array direto
        let n = node(
            &["Document"],
            serde_json::json!({
                "id": "d1", "name": "pre-deploy",
                "steps": ["Review all changes", "Run full test suite without warnings"]
            }),
        );
        let m = map_node(&n.labels, &n.props).unwrap();
        assert_eq!(
            m.text,
            "pre-deploy: Review all changes | Run full test suite without warnings"
        );
        assert_eq!(m.kind, "fact");
        // string com JSON serializado (o formato real do export do Neo4j)
        let n3 = node(
            &["Playbook"],
            serde_json::json!({
                "id": "d3", "name": "code-review",
                "steps": "[\"Check diff for dead code\", \"Run the linter\"]"
            }),
        );
        let m3 = map_node(&n3.labels, &n3.props).unwrap();
        assert_eq!(m3.text, "code-review: Check diff for dead code | Run the linter");
        // sem steps: o nome curto so nao chega (e skip, como antes)
        let n2 = node(&["Document"], serde_json::json!({"id": "d2", "name": "pre-deploy"}));
        assert!(map_node(&n2.labels, &n2.props).is_none());
    }

    #[test]
    fn run_dedup_e_supersede_em_grafo_temp() {
        let dir = std::env::temp_dir().join(format!("migrate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok();
        let g = Graph::open(&dir.join("g.rl").to_string_lossy()).unwrap();
        let nodes = vec![
            node(&["Learning"], serde_json::json!({
                "id": "a", "content": "O user adora o sabor chocolate", "created_at": "2026-01-01T00:00:00"
            })),
            // duplicado (mesmo texto normalizado) mas MAIS ANTIGO
            node(&["Learning"], serde_json::json!({
                "id": "b", "content": "o user ADORA o sabor CHOCOLATE", "created_at": "2025-01-01T00:00:00"
            })),
            // duplicado mas mais recente -> este fica
            node(&["Learning"], serde_json::json!({
                "id": "c", "content": "O user adora o sabor chocolate", "created_at": "2026-06-01T00:00:00"
            })),
            // o perdedor do supersede (e o c, o mais recente do texto)
            node(&["Learning"], serde_json::json!({
                "id": "d", "content": "Versao antiga da informacao que foi substituida por outra.",
                "created_at": "2026-05-01T00:00:00"
            })),
            // sem texto util -> skip
            node(&["Feature"], serde_json::json!({ "id": "e", "name": "curto" })),
        ];
        // winner "c" migrou (e o mais recente do texto) -> "d" fica
        // superseded; o 2o par tem winner ausente do grafo (so nome)
        // -> nao toca no loser
        let supers = vec![
            SupPair {
                winner: "c".to_string(),
                loser: "d".to_string(),
            },
            SupPair {
                winner: "w".to_string(),
                loser: "d".to_string(),
            },
        ];
        let ents = vec![
            EntName { name: "push_service.push_service".into(), project: "".into() },
            EntName { name: "x".into(), project: "".into() }, // curto demais
        ];
        let rep = run(&g, &nodes, &supers, &ents, &dir).unwrap();
        assert_eq!(rep.nodes, 5);
        assert_eq!(rep.created, 2); // (a/b -> c) + d
        assert_eq!(rep.deduped, 2); // a e b caem no dedupe do c
        assert_eq!(rep.skipped_no_text, 1);
        assert_eq!(rep.superseded, 1);
        assert_eq!(rep.entities_added, 1);
        // o perdedor ficou superseded (verificar pelo attrs neo4j_id)
        let claims = g.list_claims(100).unwrap();
        let loser = claims
            .iter()
            .find(|c| c.attrs.contains("\"neo4j_id\":\"d\""));
        assert!(loser.is_some(), "claim d nao encontrada");
        assert_eq!(loser.unwrap().status, "superseded");
        // a aresta SUPERSEDES liga a vencedora (c) a perdedora (d)
        let sup = g.directed_links("SUPERSEDES").unwrap();
        assert_eq!(sup.len(), 1);
        let by_neo = |n: &str| {
            claims
                .iter()
                .find(|c| c.attrs.contains(&format!("\"neo4j_id\":\"{n}\"")))
                .unwrap()
                .id
                .clone()
        };
        assert_eq!(sup[0], (by_neo("c"), by_neo("d")));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn run_e_idempotente_entre_execucoes() {
        // liçao da re-importacao 2026-11-26: re-correr o mesmo export
        // nao pode duplicar (diretorio proprio — os testes correm em
        // paralelo e o teste anterior apaga o dele)
        let dir = std::env::temp_dir().join(format!("migrate-idem-{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok();
        let g = Graph::open(&dir.join("idem.rl").to_string_lossy()).unwrap();
        let nodes = vec![
            node(&["Learning"], serde_json::json!({
                "id": "a", "content": "O user adora o sabor chocolate", "created_at": "2026-01-01T00:00:00"
            })),
            node(&["Learning"], serde_json::json!({
                "id": "b", "content": "Outra memoria distinta do user.", "created_at": "2026-02-01T00:00:00"
            })),
        ];
        let rep1 = run(&g, &nodes, &[], &[], &dir).unwrap();
        assert_eq!(rep1.created, 2);
        // mesmo export de novo: nao cria nada
        let rep2 = run(&g, &nodes, &[], &[], &dir).unwrap();
        assert_eq!(rep2.created, 0);
        assert_eq!(rep2.deduped, 2);
        assert_eq!(g.list_claims(100).unwrap().len(), 2);
        // o texto da mesma ORIGEM mudou entre exports -> versao: cria a
        // nova e supersede a antiga
        let nodes_v2 = vec![node(
            &["Learning"],
            serde_json::json!({
                "id": "a", "content": "O user adora o sabor morango (mudou de gosto).", "created_at": "2026-03-01T00:00:00"
            }),
        )];
        let rep3 = run(&g, &nodes_v2, &[], &[], &dir).unwrap();
        assert_eq!(rep3.created, 1);
        assert_eq!(rep3.superseded, 1);
        let claims = g.list_claims(100).unwrap();
        assert_eq!(claims.len(), 3);
        let sup = g.directed_links("SUPERSEDES").unwrap();
        assert_eq!(sup.len(), 1); // a(v2) -> a(v1)
        std::fs::remove_dir_all(&dir).ok();
    }
}
