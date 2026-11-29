/// O grafo fica atraz de uma interface fina (P2): se o Relate falhar no
/// prototipo, troca-se o engine aqui sem tocar no resto do sistema.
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
    // ----- v8: conhecimento classificado dinamicamente -----
    /// contexto: nome de projeto, "pessoal", "familia", nome de pessoa, "geral"
    pub domain: String,
    /// fact | decision | event | secret | preference | account | cost | deadline
    pub kind: String,
    /// public | personal | secret
    pub sensitivity: String,
    /// JSON de atributos (ex.: {"servico":"Netflix","custo_mensal":"13,99 EUR"})
    pub attrs: String,
    /// quando o facto aconteceu / a decisao foi tomada (0 = desconhecido)
    pub event_time: i64,
}

/// Ler um atributo JSON da claim (fail-soft: attrs sem parse ou sem a
/// chave -> None). E a unica porta de leitura dos attrs — o dedupe
/// (neo4j_id) e a migracao idempotente precisam do mesmo acesso.
pub fn claim_attr(c: &Claim, key: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(&c.attrs).ok()?;
    v.get(key)?
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// 4.1: feedback do user num ask (no no grafo; idempotente por ask).
#[derive(Debug, Clone)]
pub struct Feedback {
    pub id: String,
    pub ask_id: String,
    pub ts: i64,
    pub action: String,
    pub reason: String,
    pub edited: String,
}

/// Rascunho de claim para criar (v8: campos da categorizacao dinamica).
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

/// Como a claim e mostrada no contexto do LLM. Segredos: NUNCA o valor
/// (ele nem existe aqui - fica em secrets.enc), apenas a metadada.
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
    line.push_str(" ");
    line.push_str(&c.text);
    if c.kind == "secret" {
        line.push_str(" (valor encriptado; nao mostrado)");
    }
    line
}

/// A claim para o user (CLI/API): a linha do prompt mais a
/// sensibilidade e os tempos do grafo (quando o bebe a aprendeu e
/// quando a ultima vez que a tocou). O prompt do LLM continua a usar
/// a `claim_line` magra — estes campos nao ajudam o modelo e custam
/// tokens em cada ask.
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

fn s(v: &str) -> Value {
    Value::String(v.into())
}
fn f64(v: f64) -> Value {
    Value::Float(v)
}
fn i64(v: i64) -> Value {
    Value::Int(v)
}

fn params(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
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
        // v8: claims antigas nao tem estas props - valores por defeito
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

impl Graph {
    pub fn open(path: &str) -> Result<Self> {
        let db = Database::open(path).map_err(|e| anyhow!("graph: {e}"))?;
        for key in ["claim_seq", "raw_cursor"] {
            let mut conn = db.connect().map_err(|e| anyhow!("graph: {e}"))?;
            let r = conn
                .query_with_params(
                    "MATCH (m:Meta {key: $k}) RETURN m.value AS v",
                    params(&[("k", s(key))]),
                )
                .map_err(|e| anyhow!("graph: {e}"))?;
            if r.rows.is_empty() {
                conn.query_with_params(
                    "CREATE (m:Meta {key: $k, value: 0})",
                    params(&[("k", s(key))]),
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
            conn.query_with_params(cypher, params(p)).map_err(|e| anyhow!("graph: {e}"))?
        };
        Ok(r.rows)
    }

    // ----- meta (contadores, cursor do RAW) -----

    pub fn meta_value(&self, key: &str) -> Result<i64> {
        let rows = self.run("MATCH (m:Meta {key: $k}) RETURN m.value AS v", &[("k", s(key))])?;
        Ok(rows.first().and_then(|r| r[0].as_int()).unwrap_or(0))
    }

    pub fn set_meta(&self, key: &str, value: i64) -> Result<()> {
        self.run(
            "MATCH (m:Meta {key: $k}) SET m.value = $v",
            &[("k", s(key)), ("v", i64(value))],
        )?;
        Ok(())
    }

    // ----- fontes -----

    pub fn add_source(&self, name: &str, domain: &str, reliability: f64) -> Result<()> {
        self.run("MATCH (s:Source {name: $n}) DETACH DELETE s", &[("n", s(name))])?;
        self.run(
            "CREATE (s:Source {name: $n, domain: $d, reliability: $r})",
            &[("n", s(name)), ("d", s(domain)), ("r", f64(reliability))],
        )?;
        Ok(())
    }

    pub fn source_reliability(&self, name: &str) -> Option<f64> {
        self.run(
            "MATCH (s:Source {name: $n}) RETURN s.reliability AS r",
            &[("n", s(name))],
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

    /// v8: cria a claim com a categorizacao dinamica (dominio, tipo,
    /// sensibilidade, atributos, tempo do evento).
    pub fn create_claim(&self, id: &str, d: &ClaimDraft) -> Result<()> {
        let now = now_ts();
        // garante que a fonte existe (reliability padrao 0.5)
        if self.source_reliability(&d.source).is_none() {
            self.run(
                "CREATE (s:Source {name: $n, domain: 'desconhecido', reliability: 0.5})",
                &[("n", s(&d.source))],
            )?;
        }
        self.run(
            "CREATE (cl:Claim {id: $id, text: $t, status: $st, score: $sc, \
             source: $s, created: $c, updated: $u, domain: $do, kind: $k, \
             sens: $se, attrs: $a, event_time: $et})",
            &[
                ("id", s(id)),
                ("t", s(&d.text)),
                ("st", s(&d.status)),
                ("sc", f64(d.score)),
                ("s", s(&d.source)),
                ("c", i64(now)),
                ("u", i64(now)),
                ("do", s(&d.domain)),
                ("k", s(&d.kind)),
                ("se", s(&d.sensitivity)),
                ("a", s(&d.attrs)),
                ("et", i64(d.event_time)),
            ],
        )?;
        self.run(
            "MATCH (cl:Claim {id: $id}), (s:Source {name: $s}) CREATE (cl)-[:SOURCED_FROM]->(s)",
            &[("id", s(id)), ("s", s(&d.source))],
        )?;
        Ok(())
    }

    pub fn claim(&self, id: &str) -> Result<Option<Claim>> {
        let rows = self.run(
            &format!("MATCH (cl:Claim {{id: $id}}) {CLAIM_PROJ}"),
            &[("id", s(id))],
        )?;
        Ok(rows.first().map(|r| parse_claim(r)).flatten())
    }

    /// pista B: o registo de identidade do user — a claim verified
    /// marcada com o atributo "identidade". A chave e o marcador do
    /// atributo, NAO o username (medido no grafo real: o username
    /// aparece em dezenas de claims como caminho de ficheiro, e a
    /// procura por texto era ambigua — a c1874, um script md->pdf,
    /// ganhava a LIMIT 1). O alias username -> nome vive no registo
    /// (conhecimento no grafo, nao codigo): o user edita a claim
    /// para mudar o nome, zero rebuild.
    pub fn identity_claim(&self) -> Result<Option<Claim>> {
        let rows = self.run(
            &format!(
                "MATCH (cl:Claim) WHERE cl.attrs CONTAINS 'identidade' \
                 AND cl.status = 'verified' {CLAIM_PROJ} LIMIT 1"
            ),
            &[],
        )?;
        Ok(rows.first().map(|r| parse_claim(r)).flatten())
    }

    pub fn list_claims(&self, limit: usize) -> Result<Vec<Claim>> {
        // 7: ordem deterministica (mais recentes primeiro) — com as
        // 10k claims da migracao o take(limit) e significativo e
        // reprodutivel (antes a ordem do grafo era arbitraria)
        let rows = self.run(
            &format!(
                "MATCH (cl:Claim) {CLAIM_PROJ} ORDER BY cl.event_time DESC, cl.id ASC"
            ),
            &[],
        )?;
        // 6.7: claims de infra (kind "vault", ex.: vault-salt) ficam
        // fora da memoria pesquisavel; a leitura direta (claim(id))
        // continua a funcionar para quem as geriu
        Ok(rows
            .into_iter()
            .filter_map(|r| parse_claim(&r))
            .filter(|c| c.kind != "vault")
            .take(limit)
            .collect())
    }

    /// Apagar uma claim (e as suas arestas). Operacao de limpeza do user;
    /// o "falso" nunca se apaga sozinho - fica como registo (v3).
    pub fn delete_claim(&self, id: &str) -> Result<()> {
        self.run("MATCH (cl:Claim {id: $id}) DETACH DELETE cl", &[("id", s(id))])?;
        Ok(())
    }

    /// 3.6: substituir os atributos (o decaimento guarda prev_score +
    /// auto_demoted aqui; a reafirmacao retira-os no bump).
    pub fn set_claim_attrs(&self, id: &str, attrs: &str) -> Result<()> {
        self.run(
            "MATCH (cl:Claim {id: $id}) SET cl.attrs = $a, cl.updated = $u",
            &[("id", s(id)), ("a", s(attrs)), ("u", i64(now_ts()))],
        )?;
        Ok(())
    }

    /// 3.5: arestas dirigidas de um tipo (ex.: SUPERSEDES, from=nova,
    /// to=antiga) — o lint precisa da direccao para detetar ciclos.
    pub fn directed_links(&self, kind: &str) -> Result<Vec<(String, String)>> {
        let rows = self.run(
            &format!("MATCH (a:Claim)-[r:{kind}]->(b:Claim) RETURN a.id AS a, b.id AS b"),
            &[],
        )?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                Some((
                    r.get(0)?.as_string()?.to_string(),
                    r.get(1)?.as_string()?.to_string(),
                ))
            })
            .collect())
    }

    /// 3.5: pares (sem repetir) de um tipo de aresta, a.id < b.id.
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
                    r.get(0)?.as_string()?.to_string(),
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
                &[("id", s(id)), ("st", s(st)), ("u", i64(now))],
            )?;
        }
        if let Some(sc) = score {
            self.run(
                "MATCH (cl:Claim {id: $id}) SET cl.score = $sc, cl.updated = $u",
                &[("id", s(id)), ("sc", f64(sc)), ("u", i64(now))],
            )?;
        }
        Ok(())
    }

    /// Ligacoes de uma claim (ambos os sentidos, qualquer tipo).
    /// Devolve (outro_id, tipo_da_aresta, motivo).
    pub fn relations(&self, id: &str) -> Result<Vec<(String, String, String)>> {
        let rows = self.run(
            "MATCH (a:Claim)-[r]-(b:Claim {id: $id}) \
             RETURN a.id AS o, type(r) AS k, r.reason AS rr",
            &[("id", s(id))],
        )?;
        Ok(rows
            .into_iter()
            .filter_map(|r| {
                let o = r.get(0).and_then(|v| v.as_string())?.to_string();
                let k = r.get(1).and_then(|v| v.as_string()).map(|x| x.to_string()).unwrap_or_default();
                let rr = r.get(2).and_then(|v| v.as_string()).map(|x| x.to_string()).unwrap_or_default();
                Some((o, k, rr))
            })
            .collect())
    }

    /// Relacoes: SUPPORTS, CONTRADICTS, RELATED_TO (SUPERSEDES no passo 5)
    pub fn add_edge(&self, from: &str, to: &str, kind: &str, reason: &str) -> Result<()> {
        let now = now_ts();
        let cypher = format!(
            "MATCH (a:Claim {{id: $a}}), (b:Claim {{id: $b}}) \
             CREATE (a)-[:{kind} {{reason: $r, ts: $ts}}]->(b)"
        );
        self.run(
            &cypher,
            &[("a", s(from)), ("b", s(to)), ("r", s(reason)), ("ts", i64(now))],
        )?;
        Ok(())
    }

    pub fn total_claims(&self) -> Result<i64> {
        let rows = self.run("MATCH (cl:Claim) RETURN count(cl) AS n", &[])?;
        Ok(rows.first().and_then(|r| r[0].as_int()).unwrap_or(0))
    }

    pub fn count_by_status(&self, status: &str) -> Result<i64> {
        let rows = self.run(
            "MATCH (cl:Claim {status: $s}) RETURN count(cl) AS n",
            &[("s", s(status))],
        )?;
        Ok(rows.first().and_then(|r| r[0].as_int()).unwrap_or(0))
    }

    // ----- fase 4: feedback do user (4.1) -----

    /// 4.1: idempotente por ask — o mesmo ask_id atualiza em vez de
    /// duplicar (o user pode mudar de ideia e reenviar o feedback).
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
            &[("a", s(ask_id))],
        )?;
        if let Some(fid) = rows.first().and_then(|r| r[0].as_string()) {
            self.run(
                "MATCH (f:Feedback {id: $i}) SET f.ts = $ts, f.action = $ac, \
                 f.reason = $r, f.edited = $e",
                &[
                    ("i", s(fid)),
                    ("ts", i64(ts)),
                    ("ac", s(action)),
                    ("r", s(reason)),
                    ("e", s(edited)),
                ],
            )?;
            return Ok(());
        }
        self.run(
            "CREATE (f:Feedback {id: $i, ask_id: $a, ts: $ts, action: $ac, \
             reason: $r, edited: $e})",
            &[
                ("i", s(id)),
                ("a", s(ask_id)),
                ("ts", i64(ts)),
                ("ac", s(action)),
                ("r", s(reason)),
                ("e", s(edited)),
            ],
        )?;
        Ok(())
    }

    pub fn find_feedback(&self, ask_id: &str) -> Result<Option<Feedback>> {
        let rows = self.run(
            "MATCH (f:Feedback {ask_id: $a}) RETURN f.id AS i, f.ts AS t, \
             f.action AS ac, f.reason AS r, f.edited AS e",
            &[("a", s(ask_id))],
        )?;
        Ok(rows.first().map(|r| Feedback {
            id: r.get(0).and_then(|v| v.as_string()).unwrap_or_default().to_string(),
            ask_id: ask_id.to_string(),
            ts: r.get(1).and_then(|v| v.as_int()).unwrap_or(0),
            action: r.get(2).and_then(|v| v.as_string()).unwrap_or_default().to_string(),
            reason: r.get(3).and_then(|v| v.as_string()).unwrap_or_default().to_string(),
            edited: r.get(4).and_then(|v| v.as_string()).unwrap_or_default().to_string(),
        }))
    }

    /// os mais recentes primeiro (a ordenacao em Rust — o Relate e
    /// conservador)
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
                    id: r.get(0)?.as_string()?.to_string(),
                    ask_id: r.get(1)?.as_string()?.to_string(),
                    ts: r.get(2).and_then(|v| v.as_int()).unwrap_or(0),
                    action: r.get(3).and_then(|v| v.as_string()).unwrap_or_default().to_string(),
                    reason: r.get(4).and_then(|v| v.as_string()).unwrap_or_default().to_string(),
                    edited: r.get(5).and_then(|v| v.as_string()).unwrap_or_default().to_string(),
                })
            })
            .collect();
        out.sort_by(|a, b| b.ts.cmp(&a.ts));
        out.truncate(limit);
        Ok(out)
    }

    /// 4.4: mudar a fonte de uma claim (a arbitragem do user passa a
    /// ser a origem; a fonte original fica em attrs.original_source).
    pub fn set_claim_source(&self, id: &str, source: &str) -> Result<()> {
        self.run(
            "MATCH (cl:Claim {id: $id}) SET cl.source = $src, cl.updated = $u",
            &[
                ("id", s(id)),
                ("src", s(source)),
                ("u", i64(now_ts())),
            ],
        )?;
        Ok(())
    }

    /// 4.1: endurecer/amolecer uma fonte consoante o resultado do
    /// feedback (clampa 0..1). O "user" nao se ajusta: e a origem da
    /// arbitragem, nao uma fonte com score.
    pub fn set_source_reliability(&self, name: &str, value: f64) -> Result<()> {
        let v = value.clamp(0.0, 1.0);
        self.run(
            "MATCH (s:Source {name: $n}) SET s.reliability = $r",
            &[("n", s(name)), ("r", f64(v))],
        )?;
        Ok(())
    }

    // ----- fase 4: arbitragem de contradicoes (4.4) -----

    /// 4.4: marcar a aresta CONTRADICTS (qualquer direccao) como
    /// resolvida, com o vencedor e o registo da decisao do user.
    /// Devolve false se a aresta nao existe.
    pub fn resolve_contradicts_edge(
        &self,
        a: &str,
        b: &str,
        winner: &str,
        by: &str,
        motivo: &str,
        ts: i64,
    ) -> Result<bool> {
        let rows = self.run(
            "MATCH (x:Claim {id: $a})-[r:CONTRADICTS]-(y:Claim {id: $b}) \
             SET r.resolved = true, r.winner = $w, r.by = $by, \
             r.motivo = $m, r.resolved_ts = $ts \
             RETURN count(r) AS n",
            &[
                ("a", s(a)),
                ("b", s(b)),
                ("w", s(winner)),
                ("by", s(by)),
                ("m", s(motivo)),
                ("ts", i64(ts)),
            ],
        )?;
        Ok(rows.first().and_then(|r| r[0].as_int()).unwrap_or(0) > 0)
    }

    // ----- fase 1: evals (no EvalRun; "acuracia ao longo do tempo"
    //           passa a ser uma consulta, nao memoria) -----

    /// Guardar o resultado de uma corrida do eval (mantem os 20 mais
    /// recentes; a ordenacao faz-se em Rust — o Relate e conservador).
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
                ("id", s(&id)),
                ("ts", i64(ts)),
                ("p", i64(passed)),
                ("t", i64(total)),
                ("pr", f64(pass_rate)),
                ("ao", f64(avg_overall)),
                ("pl", s(payload)),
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
            self.run("MATCH (e:EvalRun {id: $id}) DETACH DELETE e", &[("id", s(oid))]).ok();
        }
        Ok(())
    }

    /// As corridas mais recentes primeiro: (id, ts, passed, total,
    /// pass_rate, avg_overall)
    pub fn list_eval_runs(&self, limit: usize) -> Result<Vec<(String, i64, i64, i64, f64, f64)>> {
        let rows = self.run(
            "MATCH (e:EvalRun) RETURN e.id AS i, e.ts AS t, e.passed AS p, \
             e.total AS to, e.pass_rate AS pr, e.avg_overall AS ao",
            &[],
        )?;
        let mut runs: Vec<(String, i64, i64, i64, f64, f64)> = rows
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
        runs.sort_by(|a, b| b.1.cmp(&a.1));
        runs.truncate(limit);
        Ok(runs)
    }
}
