/// Phase 7 (RAG plan): deterministic migration of the RAG knowledge
/// layer (Neo4j) into the Nous graph. Zero LLM: the export arrives as
/// JSON (Cypher -> Neo4j HTTP API) and the mapping is a fixed rule per
/// label/ktype. Full fidelity — the 8B never touches the transport
/// (re-extracting months of distilled material would be losing gold).
///
/// Sources: "neo4j-rag" (reliability 0.9) for the distilled material;
/// "user" (1.0) only for rules with user origin (the owner is the
/// source of the rule).
///
/// What is NOT migrated (by design, documented in log-discussao):
/// - code index (CodeChunk, CodeFunction, CodeModule, File, ...)
///   ~129k nodes: derivable (reindex from the files when needed)
/// - raw conversations (OpencodeMessage, RawMessage) ~91k nodes: they
///   live in the OpenCode local database
/// - telemetry (ModelOutcome, TestRun, ...) ~10k nodes: not memory
/// - the only :Secret (Fernet): the key is derived from the user's
///   passphrase, which does not travel in the export; the owner can
///   re-register it in the vault
use anyhow::Result;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::entities;
use crate::graph::{ClaimDraft, Graph};
use crate::text::norm_pt;

/// the migration source (reliability 0.9: months of distilled material,
/// but produced by a system, not stated by the owner)
pub const SOURCE_NAME: &str = "neo4j-rag";
pub const SOURCE_RELIABILITY: f64 = 0.9;
/// 7: minimum size (chars) for the text to become a claim — below that
/// it is just a name (goes to the 6.3 entity table, not to the graph)
const MIN_TEXT_LEN: usize = 20;

/// 7: a node of the export (labels + properties, without the embed
/// vector). `props` arrives EITHER as a JSON object OR as a serialized
/// JSON string (the PowerShell export serializes OrderedHashtable to a
/// string to avoid casing ambiguity in PS7).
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

/// 7: SUPERSEDES pair from Neo4j (winner = the newer node, which wins)
#[derive(Deserialize)]
pub struct SupPair {
    pub winner: String,
    pub loser: String,
}

/// 7: entity/feature name (feeds the 6.3 table)
#[derive(Deserialize)]
pub struct EntName {
    pub name: String,
    #[serde(default)]
    #[allow(dead_code)]
    pub project: String,
}

/// 7: the result of mapping an export node to a claim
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

/// list of steps from the export (e.g. playbooks' "steps") -> a single
/// text. In Neo4j the property arrives EITHER as an array OR as a
/// string with serialized JSON (the HTTP API returns both formats
/// depending on the node) — both paths handled.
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

/// 7: ISO date ("2026-06-16T21:15:57.887353+01:00") -> unix. Ignores
/// the fraction and the timezone (consistent approximation — what
/// matters is the order in dedupe). 0 if it does not parse.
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

/// days since the epoch (proleptic Gregorian, Hinnant's algorithm)
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// 7: map an export node to a claim (None = does not become a claim:
/// no useful text or flag disabled). Deterministic.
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

    // a disabled instruction is not knowledge (dead flag in the RAG)
    if has("SystemInstruction")
        && props
            .get("enabled")
            .and_then(|v| v.as_bool())
            == Some(false)
    {
        return None;
    }

    // text by type (from most specific to generic)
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
        // ALWAYS with the key (the preference topic — "search.engine:
        // DuckDuckGo without API key" is searchable; the value alone, is not)
        if !key.is_empty() && !value.is_empty() {
            format!("{key}: {value}")
        } else if !value.is_empty() {
            value
        } else {
            description
        }
    } else if has("TwoTierContent") {
        // 8: two-tier content (Atlantic uses this label)
        // properties: title, tier1 (summary), tier2 (detail), project_id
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
        // 8: OpenCode sessions (work history per project)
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
        // 8: community reports (semantic groupings)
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
        // 8: assumptions (ADR) — properties: content, status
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
        // 8: project conventions — properties: name, description, project_id
        if !name.is_empty() && !description.is_empty() {
            format!("{name}: {description}")
        } else if !description.is_empty() {
            description
        } else {
            name
        }
    } else if has("Lesson") {
        // 8: lessons (Learning + Lesson) — properties: content, topic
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
            String::new() // name only -> 6.3 entity, not a claim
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
        // Document/Playbook: the body is the "steps" array (the name
        // alone stays below MIN_TEXT_LEN and migrating just it would
        // be migrating junk)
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

    // kind: only GENERAL user-origin rules become active gates (the
    // verified ones go into every ask's prompt — 38 project rules
    // there would drown the baby); the rest is retrievable knowledge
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
        // 8: project knowledge (content, sessions, reports)
        "fact".to_string()
    } else if has("Assumption") {
        // 8: assumptions are decisions (or they turn out false)
        "decision".to_string()
    } else if has("ProjectConvention") || has("Lesson") {
        // 8: conventions and lessons are preferences/styles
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

    // attrs: provenance trail (for auditing and possible re-processing)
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

/// 7: run the migration (the daemon must be STOPPED — single writer).
/// Idempotent: re-running the same export does not duplicate — dedupe
/// by normalized text WITHIN the batch + 8: against the existing graph
/// (by origin neo4j_id and by text; the lesson of the 2026-11-26
/// re-importation, which duplicated 5.4k claims because only the batch
/// dedupe existed). Text of the same origin changed between exports =
/// version: creates the new one and supersedes the old one.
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

    // map + dedupe by normalized text (the most recent wins)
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
    // 8: IDEMPOTENCY ACROSS RUNS (lesson of the 2026-11-26
    // re-importation: 5.4k duplicates — the dedupe above only sees the
    // batch and the migrate writes directly into the graph, outside the
    // sleep dedupe).
    // Index the existing claims by origin (neo4j_id) and by text:
    // re-running the same export creates nothing new.
    // (claim_id, normalized_text, state)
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
        // 8: the same origin or the same text is already in the graph
        // -> do not recreate. Origin exists but the text changed ->
        // version: create the new one and supersede the old one (the
        // same semantics as Neo4j)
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
        // the index keeps up (a second entry with the same nid in the
        // SAME batch cannot create two winners)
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

    // supersedes from Neo4j: the loser becomes superseded (never
    // deleted). Guard: only if the WINNER also migrated as a claim —
    // if the newer one was name only (Feature without description ->
    // 6.3 entity), the loser keeps being the best version of the
    // knowledge and stays verified
    for p in supers {
        if !id_map.contains_key(&p.winner) {
            continue;
        }
        if let Some(loser_id) = id_map.get(&p.loser) {
            graph.update_claim(loser_id, Some("superseded"), None)?;
            // the edge completes the lineage (lint: dangling_superseded
            // only marks when the edge is missing; house convention:
            // new -> old)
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

    // 6.3: the entity table grows with the exported names
    // (canonical = norm_pt; grow handles MERGE/dedupe)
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
    fn iso_to_unix_base_cases() {
        assert_eq!(iso_to_unix("1970-01-01T00:00:00"), 0);
        assert_eq!(iso_to_unix("1970-01-01T00:00:00.123456+00:00"), 0);
        // 2026-01-01 = 1767225600 (verified against the civil epoch)
        assert_eq!(iso_to_unix("2026-01-01T00:00:00Z"), 1_767_225_600);
        assert_eq!(iso_to_unix("2026-01-01T01:00:00+00:00"), 1_767_225_600 + 3600);
        assert_eq!(iso_to_unix("lixo"), 0);
        assert_eq!(iso_to_unix("2026-13-01T00:00:00"), 0);
    }

    #[test]
    fn learning_ktype_decision_becomes_decision() {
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
    fn global_user_rule_becomes_gate() {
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
        // a rule with project scope is not an active gate (it is knowledge)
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
    fn feature_name_only_is_not_a_claim() {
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
    fn disabled_instruction_is_not_migrated() {
        let n = node(
            &["SystemInstruction"],
            serde_json::json!({
                "id": "s1", "content": "Regra de output antiga que foi desativada no RAG.",
                "enabled": false, "scope": "global"
            }),
        );
        assert!(map_node(&n.labels, &n.props).is_none());
        // active -> preference (how the user wants output/work)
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
    fn community_report_and_preference() {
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
        // the key (topic) is never lost, whatever the size of the value
        assert_eq!(mp.text, "cloak.api.sem_roles: Sem roles no CAMP: nao aplicar permissoes locais.");
    }

    #[test]
    fn document_steps_become_a_claim() {
        // direct array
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
        // string with serialized JSON (the real format of the Neo4j export)
        let n3 = node(
            &["Playbook"],
            serde_json::json!({
                "id": "d3", "name": "code-review",
                "steps": "[\"Check diff for dead code\", \"Run the linter\"]"
            }),
        );
        let m3 = map_node(&n3.labels, &n3.props).unwrap();
        assert_eq!(m3.text, "code-review: Check diff for dead code | Run the linter");
        // no steps: the short name alone does not make it (skipped, as before)
        let n2 = node(&["Document"], serde_json::json!({"id": "d2", "name": "pre-deploy"}));
        assert!(map_node(&n2.labels, &n2.props).is_none());
    }

    #[test]
    fn run_dedup_and_supersede_in_temp_graph() {
        let dir = std::env::temp_dir().join(format!("migrate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok();
        let g = Graph::open(&dir.join("g.rl").to_string_lossy()).unwrap();
        let nodes = vec![
            node(&["Learning"], serde_json::json!({
                "id": "a", "content": "O user adora o sabor chocolate", "created_at": "2026-01-01T00:00:00"
            })),
            // duplicate (same normalized text) but OLDER
            node(&["Learning"], serde_json::json!({
                "id": "b", "content": "o user ADORA o sabor CHOCOLATE", "created_at": "2025-01-01T00:00:00"
            })),
            // duplicate but more recent -> this one stays
            node(&["Learning"], serde_json::json!({
                "id": "c", "content": "O user adora o sabor chocolate", "created_at": "2026-06-01T00:00:00"
            })),
            // the loser of the supersede (c is the most recent of the text)
            node(&["Learning"], serde_json::json!({
                "id": "d", "content": "Versao antiga da informacao que foi substituida por outra.",
                "created_at": "2026-05-01T00:00:00"
            })),
            // no useful text -> skip
            node(&["Feature"], serde_json::json!({ "id": "e", "name": "curto" })),
        ];
        // winner "c" migrated (the most recent of the text) -> "d"
        // becomes superseded; the 2nd pair has a winner absent from the
        // graph (name only) -> does not touch the loser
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
            EntName { name: "x".into(), project: "".into() }, // too short
        ];
        let rep = run(&g, &nodes, &supers, &ents, &dir).unwrap();
        assert_eq!(rep.nodes, 5);
        assert_eq!(rep.created, 2); // (a/b -> c) + d
        assert_eq!(rep.deduped, 2); // a and b fall in c's dedupe
        assert_eq!(rep.skipped_no_text, 1);
        assert_eq!(rep.superseded, 1);
        assert_eq!(rep.entities_added, 1);
        // the loser became superseded (verify via the neo4j_id attr)
        let claims = g.list_claims(100).unwrap();
        let loser = claims
            .iter()
            .find(|c| c.attrs.contains("\"neo4j_id\":\"d\""));
        assert!(loser.is_some(), "claim d nao encontrada");
        assert_eq!(loser.unwrap().status, "superseded");
        // the SUPERSEDES edge links the winner (c) to the loser (d)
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
    fn run_is_idempotent_between_runs() {
        // lesson of the 2026-11-26 re-importation: re-running the same
        // export must not duplicate (own directory — tests run in
        // parallel and the previous test deletes its own)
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
        // same export again: creates nothing
        let rep2 = run(&g, &nodes, &[], &[], &dir).unwrap();
        assert_eq!(rep2.created, 0);
        assert_eq!(rep2.deduped, 2);
        assert_eq!(g.list_claims(100).unwrap().len(), 2);
        // the text of the same ORIGIN changed between exports ->
        // version: create the new one and supersede the old one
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
