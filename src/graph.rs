/// The graph sits behind a thin interface (P2): if Relate fails in the
/// prototype, the engine is swapped here without touching the rest of the
/// system.
use anyhow::{anyhow, Result};
use relate::{Database, Value};
use std::collections::BTreeMap;

use crate::raw::now_ts;

#[derive(Debug, Clone)]
pub struct Source {
    pub name: String,
    pub domain: String,
    pub reliability: f64,
}

#[derive(Debug, Clone)]
pub struct Claim {
    pub id: String,
    pub text: String,
    /// doxa | verified | disputed | false
    pub status: String,
    pub score: f64,
    pub source: String,
    pub created: i64,
    pub updated: i64,
    // ----- v8: dynamically classified knowledge -----
    /// context: project name, "pessoal", "familia", a person's name, "geral"
    pub domain: String,
    /// fact | decision | event | secret | preference | account | cost | deadline
    pub kind: String,
    /// public | personal | secret
    pub sensitivity: String,
    /// JSON of attributes (e.g. {"servico":"Netflix","custo_mensal":"13,99 EUR"})
    pub attrs: String,
    /// when the fact happened / the decision was made (0 = unknown)
    pub event_time: i64,
}

/// Read a JSON attribute of the claim (fail-soft: unparseable attrs or
/// missing key -> None). This is the only read path for attrs — the dedupe
/// (neo4j_id) and the idempotent migration need the same access.
pub fn claim_attr(c: &Claim, key: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(&c.attrs).ok()?;
    v.get(key)?
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// 4.1: user feedback on an ask (node in the graph; idempotent per ask).
#[derive(Debug, Clone)]
pub struct Feedback {
    pub id: String,
    pub ask_id: String,
    pub ts: i64,
    pub action: String,
    pub reason: String,
    pub edited: String,
}

/// Draft claim to create (v8: fields of the dynamic categorization).
#[derive(Debug, Clone, Default)]
pub struct ClaimDraft {
    pub text: String,
    pub status: String,
    pub score: f64,
    pub source: String,
    pub domain: String,
    pub kind: String,
    pub sensitivity: String,
    pub attrs: String,
    pub event_time: i64,
}

/// 5.16r (1): the LEARNED ROUTES — the daemon's record of how a
/// question was routed (the exposed servers, the tools that ran,
/// the model, the variant, the latency). The knowledge lives in
/// the graph (the user's flag: the orchestration decisions are
/// stored and reused, never hardcoded in the code). The consult
/// (zero LLM) reads the recent window below; the sleep prunes it.
/// A route claim NEVER enters the prompt: every consumer filters
/// it out by kind (the same rule as the gates)
pub const ROUTE_KIND: &str = "route";
/// the consult's window: the newest claims scanned for records
/// (the routes are the newest of the graph: event_time = the ask)
pub const ROUTE_WINDOW: usize = 2000;
/// the similarity floor (bge-m3 cosine of the questions) for a
/// record to count as "a similar question". MEASURED (2026-12-07,
/// bge-m3-cpu, live questions): same intent 0.73-0.92, different
/// intents 0.34-0.54 — 0.70 sits in the middle of the gap (a
/// false exposure costs prefill; a miss costs nothing: the
/// aliases-only behavior stays)
pub const ROUTE_MIN_SIM: f64 = 0.70;
/// the cap of records (the sleep prunes to it: the consult's
/// cost is bounded by this number of vectors)
pub const ROUTE_MAX: usize = 100;

/// 5.22 (the generic page builder): the REQUISITO — the knowledge of
/// what a page's kind should contain (the user's flag: the
/// requirements live in the graph, never hardcoded). A claim of kind
/// "requisito", ONE per "tipo", with a deterministic id
/// (requisito-<slug(tipo)>): idempotent per tipo. Like the routes, a
/// requisito claim is the house's procedural knowledge: the model
/// reads it (page_requirements) to build the page, and the user edits
/// the claim to change the requirement — zero rebuild.
pub const REQUISITO_KIND: &str = "requisito";

/// 5.58 (the topic focus): the per-conversation control record —
/// which topic is the ACTIVE focus of the conversation, which are
/// parked ("deixa esta por enquanto") or resolved ("ok, esta parte
/// ja esta bem"), and the claims discovered under each. Like the
/// routes and requirements, a topico claim is the house's control
/// data: it NEVER enters the prompt (every consumer filters it out
/// by kind) — what it controls is which of the OTHER claims enter
/// the context of that conversation.
pub const TOPICO_KIND: &str = "topico";

/// 5.68: the per-project WORKS registry (the parallel fronts) —
/// the user's work goals per project: what they are, their state
/// (em curso / estacionado / concluido), the subtasks and the
/// current notes. Like the topics, it is the house's control
/// data: the registry claim NEVER enters the RAG (every consumer
/// filters it out by kind) — the works enter the context by their
/// own section (TIER 1, always, outside the budget): "continuar"
/// is topically empty, relevance cannot select the task.
pub const TRABALHO_KIND: &str = "trabalho";

/// How the claim is shown in the LLM context. Secrets: NEVER the value
/// (it does not even exist here - it stays in secrets.enc), only the metadata.
pub fn claim_line(c: &Claim) -> String {
    let mut line = format!(
        "[{}] [{}] [score {:.2}] [fonte: {}] [dominio: {}] [tipo: {}]",
        c.id, c.status, c.score, c.source, c.domain, c.kind
    );
    if c.event_time > 0 {
        line.push_str(&format!("[quando: {}]", crate::raw::fmt_ts(c.event_time)));
    }
    if !c.attrs.is_empty() && c.attrs != "{}" {
        line.push_str(&format!(" [atr: {}]", c.attrs));
    }
    line.push(' ');
    line.push_str(&c.text);
    if c.kind == "secret" {
        line.push_str(" (valor encriptado; nao mostrado)");
    }
    line
}

/// The claim for the user (CLI/API): the prompt line plus the
/// sensitivity and the graph times (when the baby learned it and
/// the last time it touched it). The LLM prompt keeps using
/// the slim `claim_line` — these fields do not help the model and cost
/// tokens on every ask.
pub fn claim_line_full(c: &Claim) -> String {
    let mut line = claim_line(c);
    line.push_str(&format!(" [sens: {}]", c.sensitivity));
    if c.created > 0 {
        line.push_str(&format!(" [criado: {}]", crate::raw::fmt_ts(c.created)));
    }
    if c.updated > 0 && c.updated != c.created {
        line.push_str(&format!(" [atualizado: {}]", crate::raw::fmt_ts(c.updated)));
    }
    line
}

pub struct Graph {
    db: Database,
}

fn str_val(v: &str) -> Value {
    Value::String(v.into())
}
fn float_val(v: f64) -> Value {
    Value::Float(v)
}
fn int_val(v: i64) -> Value {
    Value::Int(v)
}

fn to_params(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
}

fn parse_claim(r: &[Value]) -> Option<Claim> {
    Some(Claim {
        id: r[0].as_string()?.to_string(),
        text: r[1].as_string()?.to_string(),
        status: r[2].as_string()?.to_string(),
        score: r[3].as_number().unwrap_or(0.0),
        source: r[4].as_string().map(|x| x.to_string()).unwrap_or_default(),
        created: r[5].as_int().unwrap_or(0),
        updated: r[6].as_int().unwrap_or(0),
        // v8: old claims do not have these props - default values
        domain: r.get(7).and_then(|v| v.as_string()).map(|x| x.to_string()).filter(|x| !x.is_empty()).unwrap_or_else(|| "geral".into()),
        kind: r.get(8).and_then(|v| v.as_string()).map(|x| x.to_string()).filter(|x| !x.is_empty()).unwrap_or_else(|| "fact".into()),
        sensitivity: r.get(9).and_then(|v| v.as_string()).map(|x| x.to_string()).filter(|x| !x.is_empty()).unwrap_or_else(|| "personal".into()),
        attrs: r.get(10).and_then(|v| v.as_string()).map(|x| x.to_string()).unwrap_or_else(|| "{}".into()),
        event_time: r.get(11).and_then(|v| v.as_int()).unwrap_or(0),
    })
}

const CLAIM_PROJ: &str = "RETURN cl.id AS id, cl.text AS t, cl.status AS st, \
     cl.score AS sc, cl.source AS s, cl.created AS c, cl.updated AS u, \
     cl.domain AS d, cl.kind AS k, cl.sens AS se, cl.attrs AS a, \
     cl.event_time AS et";

/// (id, ts, passed, total, pass_rate, avg_overall)
type EvalRunRow = (String, i64, i64, i64, f64, f64);

impl Graph {
    pub fn open(path: &str) -> Result<Self> {
        let db = Database::open(path).map_err(|e| anyhow!("graph: {e}"))?;
        for key in ["claim_seq", "raw_cursor"] {
            let mut conn = db.connect().map_err(|e| anyhow!("graph: {e}"))?;
            let r = conn
                .query_with_params(
                    "MATCH (m:Meta {key: $k}) RETURN m.value AS v",
                    to_params(&[("k", str_val(key))]),
                )
                .map_err(|e| anyhow!("graph: {e}"))?;
            if r.rows.is_empty() {
                conn.query_with_params(
                    "CREATE (m:Meta {key: $k, value: 0})",
                    to_params(&[("k", str_val(key))]),
                )
                .map_err(|e| anyhow!("graph: {e}"))?;
            }
        }
        Ok(Graph { db })
    }

    fn run(&self, cypher: &str, p: &[(&str, Value)]) -> Result<Vec<Vec<Value>>> {
        let mut conn = self.db.connect().map_err(|e| anyhow!("graph: {e}"))?;
        let r = if p.is_empty() {
            conn.query(cypher).map_err(|e| anyhow!("graph: {e}"))?
        } else {
            conn.query_with_params(cypher, to_params(p)).map_err(|e| anyhow!("graph: {e}"))?
        };
        Ok(r.rows)
    }

    // ----- meta (counters, RAW cursor) -----

    pub fn meta_value(&self, key: &str) -> Result<i64> {
        let rows = self.run("MATCH (m:Meta {key: $k}) RETURN m.value AS v", &[("k", str_val(key))])?;
        Ok(rows.first().and_then(|r| r[0].as_int()).unwrap_or(0))
    }

    /// Set a meta counter, creating it when missing. Before: only an
    /// existing key was updated (MATCH ... SET), so every key other
    /// than the two created at open() was silently dropped
    /// (last_sleep_ts, router_canary_ts: MEASURED 2026-12-13, the
    /// daily canaries ran on every 30s tick)
    pub fn set_meta(&self, key: &str, value: i64) -> Result<()> {
        let rows = self.run(
            "MATCH (m:Meta {key: $k}) SET m.value = $v RETURN m.key AS k",
            &[("k", str_val(key)), ("v", int_val(value))],
        )?;
        if rows.is_empty() {
            self.run(
                "CREATE (m:Meta {key: $k, value: $v})",
                &[("k", str_val(key)), ("v", int_val(value))],
            )?;
        }
        Ok(())
    }

    // ----- sources -----

    pub fn add_source(&self, name: &str, domain: &str, reliability: f64) -> Result<()> {
        self.run("MATCH (s:Source {name: $n}) DETACH DELETE s", &[("n", str_val(name))])?;
        self.run(
            "CREATE (s:Source {name: $n, domain: $d, reliability: $r})",
            &[("n", str_val(name)), ("d", str_val(domain)), ("r", float_val(reliability))],
        )?;
        Ok(())
    }

    pub fn source_reliability(&self, name: &str) -> Option<f64> {
        self.run(
            "MATCH (s:Source {name: $n}) RETURN s.reliability AS r",
            &[("n", str_val(name))],
        )
        .ok()
        .and_then(|rows| rows.first().and_then(|r| r[0].as_number()))
    }

    pub fn list_sources(&self) -> Result<Vec<Source>> {
        let rows = self.run(
            "MATCH (s:Source) RETURN s.name AS n, s.domain AS d, s.reliability AS r",
            &[],
        )?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                Some(Source {
                    name: r[0].as_string()?.to_string(),
                    domain: r[1].as_string().map(|x| x.to_string()).unwrap_or_default(),
                    reliability: r[2].as_number().unwrap_or(0.5),
                })
            })
            .collect())
    }

    // ----- claims -----

    pub fn next_claim_id(&self) -> Result<String> {
        let seq = self.meta_value("claim_seq")? + 1;
        self.set_meta("claim_seq", seq)?;
        Ok(format!("c{seq}"))
    }

    /// v8: creates the claim with the dynamic categorization (domain, kind,
    /// sensitivity, attributes, event time).
    pub fn create_claim(&self, id: &str, d: &ClaimDraft) -> Result<()> {
        let now = now_ts();
        // ensure the source exists (default reliability 0.5)
        if self.source_reliability(&d.source).is_none() {
            self.run(
                "CREATE (s:Source {name: $n, domain: 'desconhecido', reliability: 0.5})",
                &[("n", str_val(&d.source))],
            )?;
        }
        self.run(
            "CREATE (cl:Claim {id: $id, text: $t, status: $st, score: $sc, \
             source: $s, created: $c, updated: $u, domain: $do, kind: $k, \
             sens: $se, attrs: $a, event_time: $et})",
            &[
                ("id", str_val(id)),
                ("t", str_val(&d.text)),
                ("st", str_val(&d.status)),
                ("sc", float_val(d.score)),
                ("s", str_val(&d.source)),
                ("c", int_val(now)),
                ("u", int_val(now)),
                ("do", str_val(&d.domain)),
                ("k", str_val(&d.kind)),
                ("se", str_val(&d.sensitivity)),
                ("a", str_val(&d.attrs)),
                ("et", int_val(d.event_time)),
            ],
        )?;
        self.run(
            "MATCH (cl:Claim {id: $id}), (s:Source {name: $s}) CREATE (cl)-[:SOURCED_FROM]->(s)",
            &[("id", str_val(id)), ("s", str_val(&d.source))],
        )?;
        Ok(())
    }

    pub fn claim(&self, id: &str) -> Result<Option<Claim>> {
        let rows = self.run(
            &format!("MATCH (cl:Claim {{id: $id}}) {CLAIM_PROJ}"),
            &[("id", str_val(id))],
        )?;
        Ok(rows.first().and_then(|r| parse_claim(r)))
    }

    /// 5.22: the deterministic id of a tipo's requirement claim
    /// (requisito-<slug(tipo)>): idempotent per tipo
    fn requisito_id(tipo: &str) -> String {
        let mut out = String::new();
        for c in tipo.to_lowercase().chars() {
            if c.is_ascii_alphanumeric() {
                out.push(c);
            } else if !out.is_empty() && !out.ends_with('-') {
                out.push('-');
            }
        }
        format!("requisito-{}", out.trim_matches('-'))
    }

    /// 5.22: store (idempotent) the requirement of a tipo. 5.38: the
    /// instructions live in the page's md file now; the graph's
    /// requirement is only read as the older builds' fallback, so
    /// storing one is a test helper
    #[cfg(test)]
    pub fn requisito_set(&self, tipo: &str, texto: &str) -> Result<()> {
        let id = Self::requisito_id(tipo);
        if self.claim(&id)?.is_some() {
            self.delete_claim(&id)?;
        }
        let attrs = serde_json::json!({ "tipo": tipo }).to_string();
        let draft = ClaimDraft {
            text: texto.to_string(),
            status: "verified".to_string(),
            score: 1.0,
            source: "nous".to_string(),
            domain: "geral".to_string(),
            kind: REQUISITO_KIND.to_string(),
            sensitivity: "public".to_string(),
            attrs,
            event_time: 0,
        };
        self.create_claim(&id, &draft)?;
        Ok(())
    }

    /// 5.22: read the requirement of a tipo (None when not stored)
    pub fn requisito_for(&self, tipo: &str) -> Result<Option<String>> {
        let id = Self::requisito_id(tipo);
        Ok(self
            .claim(&id)?
            .filter(|c| c.kind == REQUISITO_KIND)
            .map(|c| c.text))
    }

    /// Lead B: the user's identity record — the verified claim
    /// marked with the "identidade" attribute. The key is the attribute
    /// marker, NOT the username (measured on the real graph: the username
    /// appears in dozens of claims as a file path, and the text search was
    /// ambiguous — c1874, a md->pdf script, won the LIMIT 1). The alias
    /// username -> name lives in the record (knowledge in the graph, not
    /// code): the user edits the claim to change the name, zero rebuild.
    pub fn identity_claim(&self) -> Result<Option<Claim>> {
        let rows = self.run(
            &format!(
                "MATCH (cl:Claim) WHERE cl.attrs CONTAINS 'identidade' \
                 AND cl.status = 'verified' {CLAIM_PROJ} LIMIT 1"
            ),
            &[],
        )?;
        Ok(rows.first().and_then(|r| parse_claim(r)))
    }

    pub fn list_claims(&self, limit: usize) -> Result<Vec<Claim>> {
        // 7: deterministic order (most recent first) — with the
        // 10k claims from the migration the take(limit) is significant and
        // reproducible (before, the graph order was arbitrary)
        let rows = self.run(
            &format!(
                "MATCH (cl:Claim) {CLAIM_PROJ} ORDER BY cl.event_time DESC, cl.id ASC"
            ),
            &[],
        )?;
        // 6.7: infra claims (kind "vault", e.g. vault-salt) stay
        // out of the searchable memory; the direct read (claim(id))
        // keeps working for whoever managed them
        Ok(rows
            .into_iter()
            .filter_map(|r| parse_claim(&r))
            .filter(|c| c.kind != "vault")
            .take(limit)
            .collect())
    }

    /// Delete a claim (and its edges). A user cleanup operation;
    /// "false" never deletes itself - it stays as a record (v3).
    pub fn delete_claim(&self, id: &str) -> Result<()> {
        self.run("MATCH (cl:Claim {id: $id}) DETACH DELETE cl", &[("id", str_val(id))])?;
        Ok(())
    }

    /// 3.6: replace the attributes (decay stores prev_score +
    /// auto_demoted here; reaffirmation removes them on the bump).
    pub fn set_claim_attrs(&self, id: &str, attrs: &str) -> Result<()> {
        self.run(
            "MATCH (cl:Claim {id: $id}) SET cl.attrs = $a, cl.updated = $u",
            &[("id", str_val(id)), ("a", str_val(attrs)), ("u", int_val(now_ts()))],
        )?;
        Ok(())
    }

    /// 3.5: directed edges of a kind (e.g. SUPERSEDES, from=new,
    /// to=old) — the lint needs the direction to detect cycles.
    pub fn directed_links(&self, kind: &str) -> Result<Vec<(String, String)>> {
        let rows = self.run(
            &format!("MATCH (a:Claim)-[r:{kind}]->(b:Claim) RETURN a.id AS a, b.id AS b"),
            &[],
        )?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                Some((
                    r.first()?.as_string()?.to_string(),
                    r.get(1)?.as_string()?.to_string(),
                ))
            })
            .collect())
    }

    /// 3.5: (non-duplicated) pairs of an edge kind, a.id < b.id.
    pub fn undirected_pairs(&self, kind: &str) -> Result<Vec<(String, String)>> {
        let rows = self.run(
            &format!(
                "MATCH (a:Claim)-[r:{kind}]-(b:Claim) WHERE a.id < b.id \
                 RETURN a.id AS a, b.id AS b"
            ),
            &[],
        )?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                Some((
                    r.first()?.as_string()?.to_string(),
                    r.get(1)?.as_string()?.to_string(),
                ))
            })
            .collect())
    }

    pub fn update_claim(&self, id: &str, status: Option<&str>, score: Option<f64>) -> Result<()> {
        let now = now_ts();
        if let Some(st) = status {
            self.run(
                "MATCH (cl:Claim {id: $id}) SET cl.status = $st, cl.updated = $u",
                &[("id", str_val(id)), ("st", str_val(st)), ("u", int_val(now))],
            )?;
        }
        if let Some(sc) = score {
            self.run(
                "MATCH (cl:Claim {id: $id}) SET cl.score = $sc, cl.updated = $u",
                &[("id", str_val(id)), ("sc", float_val(sc)), ("u", int_val(now))],
            )?;
        }
        Ok(())
    }

    /// Links of a claim (both directions, any kind).
    /// Returns (other_id, edge_kind, reason).
    pub fn relations(&self, id: &str) -> Result<Vec<(String, String, String)>> {
        let rows = self.run(
            "MATCH (a:Claim)-[r]-(b:Claim {id: $id}) \
             RETURN a.id AS o, type(r) AS k, r.reason AS rr",
            &[("id", str_val(id))],
        )?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                let o = r.first().and_then(|v| v.as_string())?.to_string();
                let k = r.get(1).and_then(|v| v.as_string()).map(|x| x.to_string()).unwrap_or_default();
                let rr = r.get(2).and_then(|v| v.as_string()).map(|x| x.to_string()).unwrap_or_default();
                Some((o, k, rr))
            })
            .collect())
    }

    /// Relations: SUPPORTS, CONTRADICTS, RELATED_TO (SUPERSEDES in step 5)
    pub fn add_edge(&self, from: &str, to: &str, kind: &str, reason: &str) -> Result<()> {
        let now = now_ts();
        let cypher = format!(
            "MATCH (a:Claim {{id: $a}}), (b:Claim {{id: $b}}) \
             CREATE (a)-[:{kind} {{reason: $r, ts: $ts}}]->(b)"
        );
        self.run(
            &cypher,
            &[("a", str_val(from)), ("b", str_val(to)), ("r", str_val(reason)), ("ts", int_val(now))],
        )?;
        Ok(())
    }

    pub fn total_claims(&self) -> Result<i64> {
        let rows = self.run("MATCH (cl:Claim) RETURN count(cl) AS n", &[])?;
        Ok(rows.first().and_then(|r| r[0].as_int()).unwrap_or(0))
    }

    /// the house's base knowledge (the distribution's seed): a small set
    /// of GENERIC claims (the how-the-house-works facts, nothing personal)
    /// written ONCE on the first boot — a fresh install has an empty graph
    /// and the model starts with the minimum to be useful. Idempotent:
    /// the "base_seeded" meta flag is set after the first write, so a
    /// restart never re-seeds. The claims are doxa (candidates), the same
    /// as a memory_record — they gain weight when the user confirms them
    pub fn seed_base_claims(&self) -> Result<usize> {
        if self.meta_value("base_seeded").unwrap_or(0) != 0 {
            return Ok(0);
        }
        let base: [(&str, &str); 4] = [
            (
                "O Nous e uma casa de memoria: tudo o que o user fala e guardado no grafo como claims (doxa por defeito), e as respostas saem da memoria, nao da generacao livre.",
                "fact",
            ),
            (
                "Um claim tem 5 estados (doxa, verified, disputed, false, superseded) e ganha peso quando o user o confirma; o comando para confirmar e `nous set-status <id> verified`.",
                "fact",
            ),
            (
                "O user pode pedir para gravar algo na memoria com a tool memory_record (tipos: fact, preference, decision, lesson, cost); o id do claim e devolvido na resposta.",
                "fact",
            ),
            (
                "O Nous tem plugins (financas, readers, db) que estendem a capacidade sem recompilar o core; o user ve as metricas de cada plugin no painel e o daemon avisa autonomamente se um plugin tem muitos erros.",
                "fact",
            ),
        ];
        let mut n = 0;
        for (text, kind) in base {
            let id = self.next_claim_id()?;
            let draft = ClaimDraft {
                text: text.to_string(),
                status: "doxa".into(),
                score: 0.5,
                source: "seed".into(),
                domain: "geral".into(),
                kind: kind.to_string(),
                sensitivity: "public".into(),
                attrs: "{}".into(),
                event_time: now_ts(),
            };
            self.create_claim(&id, &draft)?;
            n += 1;
        }
        self.set_meta("base_seeded", now_ts())?;
        Ok(n)
    }

    pub fn count_by_status(&self, status: &str) -> Result<i64> {
        let rows = self.run(
            "MATCH (cl:Claim {status: $s}) RETURN count(cl) AS n",
            &[("s", str_val(status))],
        )?;
        Ok(rows.first().and_then(|r| r[0].as_int()).unwrap_or(0))
    }

    // ----- phase 4: user feedback (4.1) -----

    /// 4.1: idempotent per ask — the same ask_id updates instead of
    /// duplicating (the user can change their mind and resend the feedback).
    pub fn store_feedback(
        &self,
        id: &str,
        ask_id: &str,
        ts: i64,
        action: &str,
        reason: &str,
        edited: &str,
    ) -> Result<()> {
        let rows = self.run(
            "MATCH (f:Feedback {ask_id: $a}) RETURN f.id AS i",
            &[("a", str_val(ask_id))],
        )?;
        if let Some(fid) = rows.first().and_then(|r| r[0].as_string()) {
            self.run(
                "MATCH (f:Feedback {id: $i}) SET f.ts = $ts, f.action = $ac, \
                 f.reason = $r, f.edited = $e",
                &[
                    ("i", str_val(fid)),
                    ("ts", int_val(ts)),
                    ("ac", str_val(action)),
                    ("r", str_val(reason)),
                    ("e", str_val(edited)),
                ],
            )?;
            return Ok(());
        }
        self.run(
            "CREATE (f:Feedback {id: $i, ask_id: $a, ts: $ts, action: $ac, \
             reason: $r, edited: $e})",
            &[
                ("i", str_val(id)),
                ("a", str_val(ask_id)),
                ("ts", int_val(ts)),
                ("ac", str_val(action)),
                ("r", str_val(reason)),
                ("e", str_val(edited)),
            ],
        )?;
        Ok(())
    }

    pub fn find_feedback(&self, ask_id: &str) -> Result<Option<Feedback>> {
        let rows = self.run(
            "MATCH (f:Feedback {ask_id: $a}) RETURN f.id AS i, f.ts AS t, \
             f.action AS ac, f.reason AS r, f.edited AS e",
            &[("a", str_val(ask_id))],
        )?;
        Ok(rows.first().map(|r| Feedback {
            id: r.first().and_then(|v| v.as_string()).unwrap_or_default().to_string(),
            ask_id: ask_id.to_string(),
            ts: r.get(1).and_then(|v| v.as_int()).unwrap_or(0),
            action: r.get(2).and_then(|v| v.as_string()).unwrap_or_default().to_string(),
            reason: r.get(3).and_then(|v| v.as_string()).unwrap_or_default().to_string(),
            edited: r.get(4).and_then(|v| v.as_string()).unwrap_or_default().to_string(),
        }))
    }

    /// most recent first (sorting in Rust — Relate is
    /// conservative)
    pub fn list_feedback(&self, limit: usize) -> Result<Vec<Feedback>> {
        let rows = self.run(
            "MATCH (f:Feedback) RETURN f.id AS i, f.ask_id AS a, f.ts AS t, \
             f.action AS ac, f.reason AS r, f.edited AS e",
            &[],
        )?;
        let mut out: Vec<Feedback> = rows
            .into_iter()
            .filter_map(|r| {
                Some(Feedback {
                    id: r.first()?.as_string()?.to_string(),
                    ask_id: r.get(1)?.as_string()?.to_string(),
                    ts: r.get(2).and_then(|v| v.as_int()).unwrap_or(0),
                    action: r.get(3).and_then(|v| v.as_string()).unwrap_or_default().to_string(),
                    reason: r.get(4).and_then(|v| v.as_string()).unwrap_or_default().to_string(),
                    edited: r.get(5).and_then(|v| v.as_string()).unwrap_or_default().to_string(),
                })
            })
            .collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.ts));
        out.truncate(limit);
        Ok(out)
    }

    /// 4.4: change the source of a claim (the user's arbitration becomes
    /// the origin; the original source stays in attrs.original_source).
    pub fn set_claim_source(&self, id: &str, source: &str) -> Result<()> {
        self.run(
            "MATCH (cl:Claim {id: $id}) SET cl.source = $src, cl.updated = $u",
            &[
                ("id", str_val(id)),
                ("src", str_val(source)),
                ("u", int_val(now_ts())),
            ],
        )?;
        Ok(())
    }

    /// 4.1: harden/soften a source according to the feedback
    /// outcome (clamped 0..1). "user" is never adjusted: it is the origin
    /// of arbitration, not a source with a score.
    pub fn set_source_reliability(&self, name: &str, value: f64) -> Result<()> {
        let v = value.clamp(0.0, 1.0);
        self.run(
            "MATCH (s:Source {name: $n}) SET s.reliability = $r",
            &[("n", str_val(name)), ("r", float_val(v))],
        )?;
        Ok(())
    }

    // ----- 5.40: edge pruning (safe cleanup) -----

    /// 5.40: prune obsolete edges. An edge is "obsolete" when:
    /// - it is a CONTRADICTS edge with resolved=true (the user
    ///   already decided which wins; the edge is history, not
    ///   active conflict) AND both claims are "dead" (false,
    ///   superseded, or deprecated) — the conflict is fully resolved
    /// - it is a SUPPORTS/RELATED_TO edge where BOTH endpoints are
    ///   dead (the relation is between two non-live claims)
    ///
    /// Zero LLM, idempotent (a re-run on a pruned graph deletes
    /// nothing). Returns the number of edges deleted.
    pub fn prune_obsolete_edges(&self) -> Result<usize> {
        // CONTRADICTS edges that are resolved AND both ends dead
        let n1 = self.run(
            "MATCH (x:Claim)-[r:CONTRADICTS {resolved: true}]-(y:Claim) \
             WHERE (x.status IN ['false','superseded','deprecated']) \
               AND (y.status IN ['false','superseded','deprecated']) \
             DELETE r RETURN count(r) AS n",
            &[],
        )?;
        // SUPPORTS/RELATED_TO edges where both ends are dead
        let n2 = self.run(
            "MATCH (x:Claim)-[r:SUPPORTS|RELATED_TO]-(y:Claim) \
             WHERE (x.status IN ['false','superseded','deprecated']) \
               AND (y.status IN ['false','superseded','deprecated']) \
             DELETE r RETURN count(r) AS n",
            &[],
        )?;
        let c1 = n1.first().and_then(|r| r[0].as_int()).unwrap_or(0) as usize;
        let c2 = n2.first().and_then(|r| r[0].as_int()).unwrap_or(0) as usize;
        Ok(c1 + c2)
    }

    // ----- phase 4: contradiction arbitration (4.4) -----

    /// 4.4: mark the CONTRADICTS edge (either direction) as
    /// resolved, with the winner and the record of the user's decision.
    /// Returns false if the edge does not exist.
    pub fn resolve_contradicts_edge(
        &self,
        a: &str,
        b: &str,
        winner: &str,
        by: &str,
        reason: &str,
        ts: i64,
    ) -> Result<bool> {
        let rows = self.run(
            "MATCH (x:Claim {id: $a})-[r:CONTRADICTS]-(y:Claim {id: $b}) \
             SET r.resolved = true, r.winner = $w, r.by = $by, \
             r.motivo = $m, r.resolved_ts = $ts \
             RETURN count(r) AS n",
            &[
                ("a", str_val(a)),
                ("b", str_val(b)),
                ("w", str_val(winner)),
                ("by", str_val(by)),
                ("m", str_val(reason)),
                ("ts", int_val(ts)),
            ],
        )?;
        Ok(rows.first().and_then(|r| r[0].as_int()).unwrap_or(0) > 0)
    }

    // ----- phase 1: evals (EvalRun node; "accuracy over time"
    //           becomes a query, not memory) -----

    /// Store the result of an eval run (keeps the 20 most
    /// recent; sorting is done in Rust — Relate is conservative).
    pub fn store_eval_run(
        &self,
        ts: i64,
        passed: i64,
        total: i64,
        pass_rate: f64,
        avg_overall: f64,
        payload: &str,
    ) -> Result<()> {
        let id = format!("e{ts}");
        self.run(
            "CREATE (e:EvalRun {id: $id, ts: $ts, passed: $p, total: $t, \
             pass_rate: $pr, avg_overall: $ao, payload: $pl})",
            &[
                ("id", str_val(&id)),
                ("ts", int_val(ts)),
                ("p", int_val(passed)),
                ("t", int_val(total)),
                ("pr", float_val(pass_rate)),
                ("ao", float_val(avg_overall)),
                ("pl", str_val(payload)),
            ],
        )?;
        let all = self.run("MATCH (e:EvalRun) RETURN e.id AS i, e.ts AS t", &[])?;
        let mut runs: Vec<(String, i64)> = all
            .into_iter()
            .filter_map(|r| {
                Some((
                    r[0].as_string()?.to_string(),
                    r.get(1).and_then(|v| v.as_int()).unwrap_or(0),
                ))
            })
            .collect();
        runs.sort_by_key(|x| x.1);
        for (oid, _) in runs.iter().take(runs.len().saturating_sub(20)) {
            self.run("MATCH (e:EvalRun {id: $id}) DETACH DELETE e", &[("id", str_val(oid))]).ok();
        }
        Ok(())
    }

    /// Most recent runs first: (id, ts, passed, total,
    /// pass_rate, avg_overall)
    pub fn list_eval_runs(&self, limit: usize) -> Result<Vec<EvalRunRow>> {
        let rows = self.run(
            "MATCH (e:EvalRun) RETURN e.id AS i, e.ts AS t, e.passed AS p, \
             e.total AS to, e.pass_rate AS pr, e.avg_overall AS ao",
            &[],
        )?;
        let mut runs: Vec<EvalRunRow> = rows
            .into_iter()
            .filter_map(|r| {
                Some((
                    r[0].as_string()?.to_string(),
                    r.get(1).and_then(|v| v.as_int()).unwrap_or(0),
                    r.get(2).and_then(|v| v.as_int()).unwrap_or(0),
                    r.get(3).and_then(|v| v.as_int()).unwrap_or(0),
                    r.get(4).and_then(|v| v.as_number()).unwrap_or(0.0),
                    r.get(5).and_then(|v| v.as_number()).unwrap_or(0.0),
                ))
            })
            .collect();
        runs.sort_by_key(|a| std::cmp::Reverse(a.1));
        runs.truncate(limit);
        Ok(runs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static TMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn temp_graph() -> (std::path::PathBuf, Graph) {
        let n = TMP.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let d = std::env::temp_dir()
            .join(format!("nous-gr-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&d).ok();
        let p = d.join("g.rl");
        let g = Graph::open(p.to_str().unwrap()).expect("open");
        (d, g)
    }

    // a meta key that open() does not create is created by set_meta
    // (before, the update matched nothing and the value was lost),
    // updated in place afterwards, and survives a reopen
    #[test]
    fn set_meta_creates_a_new_key_and_updates_it() {
        let (d, g) = temp_graph();
        assert_eq!(g.meta_value("router_canary_ts").unwrap(), 0);
        g.set_meta("router_canary_ts", 42).unwrap();
        assert_eq!(g.meta_value("router_canary_ts").unwrap(), 42);
        g.set_meta("router_canary_ts", 43).unwrap();
        assert_eq!(g.meta_value("router_canary_ts").unwrap(), 43);
        let n = g.run("MATCH (m:Meta {key: 'router_canary_ts'}) RETURN m.value AS v", &[]).unwrap().len();
        assert_eq!(n, 1, "one node, never a duplicate");
        drop(g);
        let g2 = Graph::open(d.join("g.rl").to_str().unwrap()).expect("reopen");
        assert_eq!(g2.meta_value("router_canary_ts").unwrap(), 43);
    }

    // 5.22: the page's REQUIREMENT (the house's knowledge of the
    // spec, in the graph). Round-trips, is idempotent per tipo (a
    // re-set is an update, never a duplicate), and a typeless tipo
    // reads None
    #[test]
    fn the_requisito_roundtrips_and_is_idempotent_per_tipo() {
        let (d, g) = temp_graph();
        assert!(g.requisito_for("relatorio_financeiro").unwrap().is_none());
        g.requisito_set("relatorio_financeiro", "a spec v1").expect("set");
        assert_eq!(
            g.requisito_for("relatorio_financeiro").unwrap().as_deref(),
            Some("a spec v1")
        );
        // a re-set (the requirement changes) is an UPDATE of the same
        // claim, not a duplicate
        g.requisito_set("relatorio_financeiro", "a spec v2").expect("set 2");
        assert_eq!(
            g.requisito_for("relatorio_financeiro").unwrap().as_deref(),
            Some("a spec v2")
        );
        // another tipo is independent
        g.requisito_set("lista_compras", "outra spec").expect("set 3");
        assert_eq!(
            g.requisito_for("lista_compras").unwrap().as_deref(),
            Some("outra spec")
        );
        assert_eq!(
            g.requisito_for("relatorio_financeiro").unwrap().as_deref(),
            Some("a spec v2")
        );
        // the claim carries the kind marker (the filter reads it)
        let c = g.claim(&Graph::requisito_id("relatorio_financeiro")).unwrap().expect("claim");
        assert_eq!(c.kind, REQUISITO_KIND);
        let _ = std::fs::remove_dir_all(&d);
    }

    // the base knowledge (the distribution's seed): a fresh install gets
    // the generic claims ONCE; a restart (the same graph) never re-seeds
    // (the base_seeded meta flag). The claims are doxa, source "seed"
    #[test]
    fn the_base_seed_runs_once_and_never_reseeds() {
        let (d, g) = temp_graph();
        // a fresh graph: the seed writes the base claims
        let n = g.seed_base_claims().unwrap();
        assert_eq!(n, 4, "the four generic base claims");
        assert!(g.total_claims().unwrap() >= 4, "the graph has the base claims");
        // the meta flag is set
        assert_ne!(g.meta_value("base_seeded").unwrap(), 0, "the seed is marked");
        // a restart (a second call on the same graph) never re-seeds
        let n2 = g.seed_base_claims().unwrap();
        assert_eq!(n2, 0, "the second seed is a no-op");
        // and it survives a reopen (a daemon restart)
        drop(g);
        let g2 = Graph::open(d.join("g.rl").to_str().unwrap()).expect("reopen");
        assert_eq!(g2.seed_base_claims().unwrap(), 0, "a restart never re-seeds");
        // the base claims are doxa + source seed (the same as a memory_record)
        let claims = g2.list_claims(100).unwrap();
        let seeded = claims.iter().filter(|c| c.source == "seed").count();
        assert_eq!(seeded, 4, "the four seeded claims are there");
        for c in claims.iter().filter(|c| c.source == "seed") {
            assert_eq!(c.status, "doxa", "the seed claims are candidates, not truth");
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
