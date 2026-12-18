/// BUILD 5.17: the finances (the first user of the tabular layer).
///
/// The model's doors (the tools): fin_ingest (a statement's PDF),
/// fin_add (a single line by hand), fin_list, fin_set_category,
/// fin_rule_add, fin_accounts. The orchestration is CODE (the
/// parse, the idempotent insert, the learned rules); the
/// CLASSIFICATION is the model (the first time: fin_set_category;
/// after: fin_rule_add teaches the code and the next statements
/// classify themselves).
///
/// The amounts are CENTS everywhere (integer; never float).
use crate::db::Db;
use crate::pdf;
use crate::stmt;
use anyhow::{anyhow, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value as J};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// the id in the DB (only [a-z0-9-]: the slug keeps it safe)
fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}

fn euros(cents: i64) -> String {
    format!("{:.2}", cents as f64 / 100.0)
}

/// 5.38: "-12.34" -> -1234, exactly (no float). The inverse of euros
pub fn cents_of(eur: &str) -> Option<i64> {
    let v = eur.trim();
    let (neg, v) = match v.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, v),
    };
    let (int, dec) = v.split_once('.').unwrap_or((v, "0"));
    if int.is_empty() || dec.len() > 2 || !int.bytes().all(|c| c.is_ascii_digit())
        || !dec.bytes().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let d: i64 = format!("{dec:0<2}").parse().ok()?;
    let c = int.parse::<i64>().ok()?.checked_mul(100)?.checked_add(d)?;
    Some(if neg { -c } else { c })
}

/// 5.38: the net of a list of movements (their montante_eur), in cents
fn movs_total(movs: &[J]) -> i64 {
    movs.iter()
        .filter_map(|m| m["montante_eur"].as_str().and_then(cents_of))
        .sum()
}

fn find_or_create_account(
    conn: &Connection,
    nome: &str,
    tipo: &str,
    iban: Option<&str>,
) -> Result<String> {
    // the canonical identity: the SAME physical account must map to
    // ONE row no matter which display name is used (a bank account
    // is its IBAN; a card is its masked PAN, stored in the same
    // column). The name match is the fallback
    if let Some(ident) = iban.map(str::trim).filter(|s| !s.is_empty()) {
        let id: Option<String> = conn
            .query_row(
                "SELECT id FROM fin_account WHERE iban = ?1",
                params![ident],
                |r| r.get(0),
            )
            .ok();
        if let Some(id) = id {
            return Ok(id);
        }
    }
    let id: Option<String> = conn
        .query_row(
            "SELECT id FROM fin_account WHERE lower(nome) = lower(?1)",
            params![nome],
            |r| r.get(0),
        )
        .ok();
    if let Some(id) = id {
        return Ok(id);
    }
    let base = slug(nome);
    let base = if base.is_empty() { "conta".to_string() } else { base };
    let mut i = 1usize;
    loop {
        let id = if i == 1 { base.clone() } else { format!("{base}-{i}") };
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM fin_account WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .unwrap_or(1);
        if n == 0 {
            conn.execute(
                "INSERT INTO fin_account (id, nome, tipo, iban) VALUES (?1, ?2, ?3, ?4)",
                params![id, nome, tipo, iban],
            )?;
            return Ok(id);
        }
        i += 1;
    }
}

// 5.53: find_or_create_category moved to the financas plugin


/// the PURE core of the learned rules (testable): the longest
/// pattern that the description contains wins (specificity)
pub fn pick_rule(descricao: &str, rules: &[(String, String)]) -> Option<String> {
    let low = descricao.to_lowercase();
    rules
        .iter()
        .find(|(p, _)| !p.is_empty() && low.contains(&p.to_lowercase()))
        .map(|(_, c)| c.clone())
}

fn match_rule(conn: &Connection, conta_id: &str, descricao: &str) -> Result<Option<String>> {
    let mut ps = conn.prepare(
        "SELECT padrao, categoria FROM fin_rule
         WHERE conta IS NULL OR conta = ?1
         ORDER BY length(padrao) DESC",
    )?;
    let rules: Vec<(String, String)> = ps
        .query_map(params![conta_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .filter_map(|r| r.ok())
        .collect();
    Ok(pick_rule(descricao, &rules))
}

/// imports a statement (a PDF): the parse (code) + the idempotent
/// insert (the UNIQUE never duplicates) + the auto-classification
/// (the learned rules). The answer says what arrived and what is
/// still WITHOUT a category (the model's part)
pub fn ingest(
    db: &Db,
    path: &Path,
    conta: &str,
    tipo: &str,
    iban: Option<&str>,
) -> Result<J> {
    if tipo != "conta" && tipo != "cartao" {
        return Err(anyhow!("tipo invalido: {tipo} (usa 'conta' ou 'cartao')"));
    }
    let pages = pdf::extract_pages(path)
        .with_context(|| format!("nao consegui ler o pdf: {}", path.display()))?;
    let parsed = stmt::parse(&pages);
    if parsed.rows.is_empty() {
        return Err(anyhow!(
            "nenhuma linha reconhecida no pdf ({} pagina(s)) — le o texto com read_pdf e regista as linhas com fin_add",
            pages.len()
        ));
    }
    let origem = path.to_string_lossy().to_string();
    let mut novo = 0usize;
    let mut dup = 0usize;
    let mut sem_cat: Vec<J> = Vec::new();
    db.with_conn(|conn| -> Result<()> {
        let acc = find_or_create_account(conn, conta, tipo, iban)?;
        for row in &parsed.rows {
            let cat = match_rule(conn, &acc, &row.descricao)?;
            let r = conn.execute(
                "INSERT OR IGNORE INTO fin_transaction
                 (conta, data, descricao, montante, saldo, categoria, origem)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![acc, row.data, row.descricao, row.montante, row.saldo, cat, origem],
            )?;
            if r > 0 {
                novo += 1;
                if cat.is_none() {
                    let id: i64 = conn
                        .query_row("SELECT last_insert_rowid()", [], |r| r.get(0))?;
                    sem_cat.push(json!({
                        "id": id,
                        "data": row.data,
                        "descricao": row.descricao,
                        "montante_eur": euros(row.montante)
                    }));
                }
            } else {
                dup += 1;
            }
        }
        Ok(())
    })?;
    let sem_total = sem_cat.len();
    Ok(json!({
        "conta": conta,
        "periodo": parsed.periodo.map(|(a, b)| format!("{a} a {b}")),
        "saldo_inicial": parsed.saldo_inicial.map(euros),
        "saldo_final": parsed.saldo_final.map(euros),
        "linhas_total": parsed.rows.len(),
        "novas": novo,
        "duplicadas": dup,
        "sem_categoria_total": sem_total,
        "sem_categoria": sem_cat.into_iter().take(15).collect::<Vec<_>>(),
        "categorias": categories(db)?,
    }))
}

/// 5.17.3: the bulk insert of the Enable Banking sync — the SAME
/// contract as ingest: the account (created if new), the LEARNED
/// rules (a rule taught by a statement classifies the bank's lines)
/// and the idempotent insert (a re-sync never duplicates). `iban`
/// is the account's canonical identifier (IBAN, or the masked PAN
/// for a card) and is what keeps a re-sync from creating a second
/// row for the same physical account. `rows` = (data YYYY-MM-DD,
/// descricao, montante_cents, saldo_cents?)
pub fn sync_rows(
    db: &Db,
    conta: &str,
    tipo: &str,
    iban: Option<&str>,
    rows: &[(String, String, i64, Option<i64>)],
) -> Result<J> {
    if tipo != "conta" && tipo != "cartao" {
        return Err(anyhow!("tipo invalido: {tipo} (usa 'conta' ou 'cartao')"));
    }
    let mut novo = 0usize;
    let mut dup = 0usize;
    let mut sem_cat: Vec<J> = Vec::new();
    db.with_conn(|conn| -> Result<()> {
        let acc = find_or_create_account(conn, conta, tipo, iban)?;
        for (data, descricao, montante, saldo) in rows {
            let cat = match_rule(conn, &acc, descricao)?;
            let r = conn.execute(
                "INSERT OR IGNORE INTO fin_transaction
                 (conta, data, descricao, montante, saldo, categoria, origem)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'eb')",
                params![acc, data, descricao, montante, saldo, cat],
            )?;
            if r > 0 {
                novo += 1;
                if cat.is_none() {
                    let id: i64 = conn
                        .query_row("SELECT last_insert_rowid()", [], |r| r.get(0))?;
                    sem_cat.push(json!({
                        "id": id,
                        "data": data,
                        "descricao": descricao,
                        "montante_eur": euros(*montante)
                    }));
                }
            } else {
                dup += 1;
            }
        }
        Ok(())
    })?;
    Ok(json!({
        "conta": conta,
        "linhas": rows.len(),
        "novas": novo,
        "duplicadas": dup,
        "sem_categoria_total": sem_cat.len(),
        "sem_categoria": sem_cat.into_iter().take(15).collect::<Vec<_>>()
    }))
}

// 5.53: add_row moved to the financas plugin


// 5.53: list_rows moved to the financas plugin


// 5.53: set_category moved to the financas plugin


/// 5.38: a category's month rule — from which day of the month its
/// movements count for the NEXT month (the user's salary arrives at
/// the end of the previous month). None = never (the calendar month).
/// The effective month of the existing movements is recomputed by the
/// database's trigger
pub fn category_set(db: &Db, categoria: &str, mes_seguinte_dia: Option<i64>) -> Result<J> {
    if let Some(d) = mes_seguinte_dia {
        if !(1..=31).contains(&d) {
            return Err(anyhow!("dia invalido: {d} (1 a 31)"));
        }
    }
    let n = db.with_conn(|conn| -> Result<usize> {
        Ok(conn.execute(
            "UPDATE fin_category SET mes_seguinte_dia = ?2
             WHERE lower(nome) = lower(?1) OR id = ?1",
            params![categoria.trim(), mes_seguinte_dia],
        )?)
    })?;
    if n == 0 {
        return Err(anyhow!("categoria nao encontrada: {categoria}"));
    }
    Ok(json!({"ok": true, "categoria": categoria, "mes_seguinte_dia": mes_seguinte_dia}))
}

// 5.53: add_rule moved to the financas plugin


/// the registered accounts (+ how many lines each has)
pub fn accounts(db: &Db) -> Result<J> {
    let rows = db.with_conn(|conn| -> Result<Vec<J>> {
        let mut ps = conn.prepare(
            "SELECT a.nome, a.tipo, a.iban, COUNT(t.id)
             FROM fin_account a
             LEFT JOIN fin_transaction t ON t.conta = a.id
             GROUP BY a.id
             ORDER BY a.nome",
        )?;
        let v: Vec<J> = ps
            .query_map([], |r| {
                Ok(json!({
                    "nome": r.get::<_, String>(0)?,
                    "tipo": r.get::<_, String>(1)?,
                    "iban": r.get::<_, Option<String>>(2)?,
                    "linhas": r.get::<_, i64>(3)?,
                }))
            })?
            .filter_map(|r| r.ok())
            .collect();
        Ok(v)
    })?;
    Ok(json!({"contas": rows}))
}

/// the existing categories (the model knows what exists before
/// creating)
pub fn categories(db: &Db) -> Result<J> {
    let rows = db.with_conn(|conn| -> Result<Vec<J>> {
        let mut ps = conn.prepare("SELECT nome, tipo FROM fin_category ORDER BY nome")?;
        let v: Vec<J> = ps
            .query_map([], |r| {
                Ok(json!({"nome": r.get::<_, String>(0)?, "tipo": r.get::<_, String>(1)?}))
            })?
            .filter_map(|r| r.ok())
            .collect();
        Ok(v)
    })?;
    Ok(json!({"categorias": rows}))
}

// 5.53: CreditSetParams moved to the financas plugin


// 5.53: credit_set moved to the financas plugin


/// 5.17d: the registered credits (the current state of each contract
/// + the last snapshot + how many statements the history has)
pub fn credit_list(db: &Db) -> Result<J> {
    let rows = db.with_conn(|conn| -> Result<Vec<J>> {
        let mut ps = conn.prepare(
            "SELECT c.id, c.instituicao, c.contrato, c.produto, c.saldo, c.prestacao,
                    c.taxa, c.vencimento, c.fim_contrato,
                    s.data, s.pago,
                    (SELECT COUNT(*) FROM fin_credit_stmt t WHERE t.credit = c.id)
             FROM fin_credit c
             LEFT JOIN fin_credit_stmt s
               ON s.credit = c.id AND s.data = (
                    SELECT MAX(data) FROM fin_credit_stmt t WHERE t.credit = c.id)
             ORDER BY c.instituicao",
        )?;
        let v: Vec<J> = ps
            .query_map([], |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "instituicao": r.get::<_, String>(1)?,
                    "contrato": r.get::<_, Option<String>>(2)?,
                    "produto": r.get::<_, Option<String>>(3)?,
                    "saldo_eur": euros(r.get::<_, i64>(4)?),
                    "prestacao_eur": euros(r.get::<_, i64>(5)?),
                    "taxa": r.get::<_, Option<String>>(6)?,
                    "vencimento": r.get::<_, Option<String>>(7)?,
                    "fim_contrato": r.get::<_, Option<String>>(8)?,
                    "ultimo_extrato": r.get::<_, Option<String>>(9)?,
                    "pago_ultimo_eur": r.get::<_, Option<i64>>(10)?.map(euros),
                    "extratos": r.get::<_, i64>(11)?,
                }))
            })?
            .filter_map(|r| r.ok())
            .collect();
        Ok(v)
    })?;
    let total: i64 = db.with_conn(|conn| {
        Ok(conn.query_row(
            "SELECT COALESCE(SUM(saldo), 0) FROM fin_credit",
            [],
            |r| r.get(0),
        )?)
    })?;
    Ok(json!({"creditos": rows, "saldo_total_eur": euros(total)}))
}

/// 5.17e: a valid month (YYYY-MM)
pub fn valid_mes(s: &str) -> bool {
    if s.len() != 7 || s.as_bytes().get(4) != Some(&b'-') {
        return false;
    }
    match (s[..4].parse::<i32>(), s[5..].parse::<i32>()) {
        (Ok(y), Ok(m)) => (1900..=2100).contains(&y) && (1..=12).contains(&m),
        _ => false,
    }
}

// 5.53: budget_set moved to the financas plugin


// 5.53: recorrente_set moved to the financas plugin


/// 5.21: the month's PLAN of a category (the code decides; the
/// order is the spec: 1. the explicit fin_budget row — the user's
/// direct word wins over everything; 2. the sum of the ACTIVE
/// contracted values (desde <= mes <= ate/open); 3. a contracted
/// value that "follows the real" = the average of the up-to-3
/// months BEFORE `mes` with movement in the category (never the
/// month itself: a partial month would skew the plan))
fn plan_for(conn: &Connection, mes: &str, cat_id: &str) -> i64 {
    let explicit: Option<i64> = conn
        .query_row(
            "SELECT valor FROM fin_budget WHERE mes = ?1 AND categoria = ?2",
            params![mes, cat_id],
            |r| r.get(0),
        )
        .ok();
    if let Some(v) = explicit {
        return v;
    }
    let mut total = 0i64;
    let mut found = false;
    if let Ok(mut ps) = conn.prepare(
        "SELECT valor FROM fin_recorrente
         WHERE categoria = ?1 AND desde <= ?2 AND (ate IS NULL OR ate >= ?2)",
    ) {
        if let Ok(rows) = ps.query_map(params![cat_id, mes], |r| r.get::<_, Option<i64>>(0)) {
            for r in rows.filter_map(|r| r.ok()) {
                found = true;
                match r {
                    Some(v) => total += v,
                    None => total += follow_real(conn, mes, cat_id),
                }
            }
        }
    }
    if found { total } else { 0 }
}

/// 5.21: one movement's row (the report's per-category lists): the
/// id (the pointer back to fin_set_category), date, description,
/// amount, the account's name
fn mov_row(
    r: &rusqlite::Row,
) -> rusqlite::Result<(i64, String, String, i64, String)> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
}

/// 5.21: "follows the real" (the utility bills that vary): the
/// average of the up-to-3 months BEFORE `mes` with spending in the
/// category. Deterministic, testable
fn follow_real(conn: &Connection, mes: &str, cat_id: &str) -> i64 {
    let rows: Vec<(String, i64)> = {
        let Ok(mut ps) = conn.prepare(
            "SELECT mes, SUM(-montante)
             FROM fin_transaction
             WHERE categoria = ?1 AND montante < 0 AND mes < ?2
             GROUP BY mes
             ORDER BY 1 DESC LIMIT 3",
        ) else {
            return 0;
        };
        ps.query_map(params![cat_id, mes], |r| Ok((r.get(0)?, r.get(1)?)))
            .map(|it| it.filter_map(|r| r.ok()).collect())
            .unwrap_or_default()
    };
    if rows.is_empty() {
        return 0;
    }
    let sum: i64 = rows.iter().map(|(_, v)| v).sum();
    (sum / rows.len() as i64).max(0)
}

/// 5.17e: the month's REPORT (the CODE computes; the model only asks
/// for it): plan vs real per category, the incomes, the expenses,
/// the credits (the month's due installments + the balance owed).
///
/// 5.21 (the user's spec): the TRANSITO categories (the pass-through
/// remittances) are excluded from the incomes/expenses — the
/// principal cancels out, only the fee remains — and appear in the
/// `transito` section with their own detailed movement list. Every
/// category carries its month's MOVEMENTS (the user reads them one
/// by one, the uncategorized first, and says what each is). The
/// `meses` list feeds the page's month dropbox
pub fn report(db: &Db, mes: &str) -> Result<J> {
    if !valid_mes(mes) {
        return Err(anyhow!("mes invalido: {mes} (usa YYYY-MM)"));
    }
    // 5.38: the EFFECTIVE month (fin_transaction.mes, kept by triggers)
    let em = mes.to_string();
    db.with_conn(|conn| -> Result<J> {
        // the TRANSITO categories (5.21): the pass-through money —
        // out of the incomes/expenses, into their own section
        let transito: BTreeSet<String> = {
            let mut ps = conn.prepare("SELECT id FROM fin_category WHERE tipo = 'transito'")?;
            let it = ps.query_map([], |r| r.get(0))?;
            it.filter_map(|r| r.ok()).collect()
        };
        // the name + tipo of every category
        let mut cat_nome: BTreeMap<String, String> = BTreeMap::new();
        let mut cat_tipo: BTreeMap<String, String> = BTreeMap::new();
        {
            let mut ps = conn.prepare("SELECT id, nome, tipo FROM fin_category")?;
            for r in ps
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })?
                .filter_map(|r| r.ok())
            {
                cat_nome.insert(r.0.clone(), r.1);
                cat_tipo.insert(r.0, r.2);
            }
        }
        let nome_de = |k: &str| -> String {
            if k == "(sem)" {
                "(sem categoria)".to_string()
            } else {
                cat_nome.get(k).cloned().unwrap_or_else(|| k.to_string())
            }
        };
        // the incomes/expenses of the month (5.21: the transito's
        // principal is excluded — it cancels out; the fee remains
        // visible in the transito's section). 5.38 (the user's review:
        // "217,31 is obviously not my income — they are transfers"):
        // the INCOME is what is classified as income; an unclassified
        // credit is not income until the user says what it is (it is
        // listed among the uncategorized)
        let (receitas, despesas): (i64, i64) = conn
            .query_row(
                "SELECT COALESCE(SUM(CASE WHEN t.montante > 0
                                           AND t.categoria IN
                                               (SELECT id FROM fin_category WHERE tipo = 'receita')
                                      THEN t.montante END), 0),
                        COALESCE(SUM(CASE WHEN t.montante < 0 THEN -t.montante END), 0)
                  FROM fin_transaction t
                  WHERE t.mes = ?1
                    AND (t.categoria IS NULL
                         OR t.categoria NOT IN
                             (SELECT id FROM fin_category WHERE tipo = 'transito'))",
                params![em],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
        // the real spending of the month, per category (key = the
        // category's id; "(sem)" = the uncategorized — it appears,
        // it is never hidden). The transito's goes to its own map
        let mut real: BTreeMap<String, i64> = BTreeMap::new();
        let mut real_tr: BTreeMap<String, i64> = BTreeMap::new();
        {
            // 5.38: every category WITH movements in the month appears
            // (an income category's movements were invisible: only the
            // debits were counted). The real of an income category is
            // what came in; of the others, what went out
            let mut ps = conn.prepare(
                "SELECT t.categoria,
                        COALESCE(SUM(CASE WHEN t.montante < 0 THEN -t.montante ELSE 0 END), 0),
                        COALESCE(SUM(CASE WHEN t.montante > 0 THEN t.montante ELSE 0 END), 0)
                  FROM fin_transaction t
                  WHERE t.mes = ?1
                  GROUP BY t.categoria",
            )?;
            for r in ps
                .query_map(params![em], |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                })?
                .filter_map(|r| r.ok())
            {
                let (k, out, inn) = (r.0.unwrap_or_else(|| "(sem)".to_string()), r.1, r.2);
                if k != "(sem)" && transito.contains(&k) {
                    real_tr.insert(k, out);
                } else if cat_tipo.get(&k).map(String::as_str) == Some("receita") {
                    real.insert(k, inn);
                } else {
                    real.insert(k, out);
                }
            }
        }
        // the plan of the month (5.21: the explicit budget wins,
        // then the contracted values — see plan_for)
        let mut plano: BTreeMap<String, i64> = BTreeMap::new();
        for id in cat_nome.keys() {
            if transito.contains(id) {
                continue; // the pass-through has no plan
            }
            let p = plan_for(conn, mes, id);
            if p > 0 {
                plano.insert(id.clone(), p);
            }
        }
        // the report's categories = the union (a planned category
        // with zero real still appears; a real one without plan too)
        let mut cats: BTreeSet<String> = BTreeSet::new();
        cats.extend(plano.keys().cloned());
        cats.extend(real.keys().cloned());
        // the month's movements of one category (the user reads them
        // one by one — the uncategorized first — and says what each
        // is; the id is the pointer back to fin_set_category)
        let movs = |cat: Option<&str>| -> Vec<J> {
            let (sql, has_cat) = match cat {
                Some(_) => (
                    "SELECT t.id, t.data, t.descricao, t.montante, COALESCE(a.nome, t.conta)
                     FROM fin_transaction t LEFT JOIN fin_account a ON a.id = t.conta
                     WHERE t.mes = ?1 AND t.categoria = ?2 ORDER BY t.data, t.id",
                    true,
                ),
                None => (
                    // 5.34: the uncategorized's list shows BOTH the
                    // debits and the credits (the user's "I only see
                    // the debits, not the credits" — the income's
                    // movements, the transfers in, must be visible to
                    // be classified)
                    "SELECT t.id, t.data, t.descricao, t.montante, COALESCE(a.nome, t.conta)
                     FROM fin_transaction t LEFT JOIN fin_account a ON a.id = t.conta
                     WHERE t.mes = ?1 AND t.categoria IS NULL
                     ORDER BY t.data, t.id",
                    false,
                ),
            };
            let mut out = Vec::new();
            if let Ok(mut ps) = conn.prepare(sql) {
                // ONE named row-mapper (both branches share it: two
                // closure literals are two types, a fn is one)
                let rows = if has_cat {
                    ps.query_map(params![em, cat.unwrap()], mov_row).ok()
                } else {
                    ps.query_map(params![em], mov_row).ok()
                };
                if let Some(rows) = rows {
                    for r in rows.filter_map(|r| r.ok()) {
                        out.push(json!({
                            "id": r.0,
                            "data": r.1,
                            "descricao": r.2,
                            "montante_eur": euros(r.3),
                            "conta": r.4,
                        }));
                    }
                }
            }
            out
        };
        let mut categorias: Vec<J> = Vec::new();
        let mut total_plano = 0i64;
        let mut total_real = 0i64;
        for k in &cats {
            let p = plano.get(k).copied().unwrap_or(0);
            let r = real.get(k).copied().unwrap_or(0);
            // the budget's totals are the SPENDING (an income's plan
            // and real are shown on its own row, never summed here)
            if cat_tipo.get(k).map(String::as_str) != Some("receita") {
                total_plano += p;
                total_real += r;
            }
            let ms = movs(if k == "(sem)" { None } else { Some(k) });
            categorias.push(json!({
                "categoria": nome_de(k),
                "tipo": if k == "(sem)" { "sem".to_string() } else { cat_tipo.get(k).cloned().unwrap_or_else(|| "despesa".to_string()) },
                "plano_eur": euros(p),
                "real_eur": euros(r),
                "resta_eur": euros(p - r),
                "total_eur": euros(movs_total(&ms)),
                "n_movimentos": ms.len(),
                "movimentos": ms,
            }));
        }
        // the transito's section (5.21): per category — in, out,
        // the net (the fee + the timing's residue) and the detailed
        // movements
        let mut transito_rows: Vec<J> = Vec::new();
        {
            let mut ps = conn.prepare(
                "SELECT t.categoria, COALESCE(SUM(t.montante), 0)
                  FROM fin_transaction t
                  WHERE t.mes = ?1 AND t.montante > 0
                    AND t.categoria IN (SELECT id FROM fin_category WHERE tipo = 'transito')
                  GROUP BY t.categoria",
            )?;
            let mut in_tr: BTreeMap<String, i64> = BTreeMap::new();
            for r in ps
                .query_map(params![em], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })?
                .filter_map(|r| r.ok())
            {
                in_tr.insert(r.0, r.1);
            }
            let mut keys: BTreeSet<String> = BTreeSet::new();
            keys.extend(in_tr.keys().cloned());
            keys.extend(real_tr.keys().cloned());
            for k in keys {
                let entr = in_tr.get(&k).copied().unwrap_or(0);
                let said = real_tr.get(&k).copied().unwrap_or(0);
                transito_rows.push(json!({
                    "categoria": nome_de(&k),
                    "entradas_eur": euros(entr),
                    "saidas_eur": euros(said),
                    "net_eur": euros(entr - said),
                    "movimentos": movs(Some(&k)),
                }));
            }
        }
        // the credits: the current state of each contract + the
        // installments due THIS month (the due date in the month)
        let mut creditos: Vec<J> = Vec::new();
        let mut saldo_cred = 0i64;
        let mut prest_mes = 0i64;
        let mut prest_total = 0i64;
        {
            let mut ps = conn.prepare(
                "SELECT instituicao, contrato, produto, saldo, prestacao, taxa,
                        vencimento, fim_contrato
                 FROM fin_credit ORDER BY instituicao, id",
            )?;
            for r in ps
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, Option<String>>(6)?,
                        r.get::<_, Option<String>>(7)?,
                    ))
                })?
                .filter_map(|r| r.ok())
            {
                let (inst, contrato, produto, saldo, prest, taxa, venc, fim) = r;
                saldo_cred += saldo;
                prest_total += prest;
                if installment_due(venc.as_deref(), fim.as_deref(), mes) {
                    prest_mes += prest;
                }
                creditos.push(json!({
                    "instituicao": inst,
                    "contrato": contrato,
                    "produto": produto,
                    "saldo_eur": euros(saldo),
                    "prestacao_eur": euros(prest),
                    "taxa": taxa,
                    "vencimento": venc,
                    "fim_contrato": fim,
                }));
            }
        }
        // the months the page's dropbox offers (5.21): the months
        // with movement, newest first; the requested month always
        // appears (even empty: it carries the plan)
        let meses_v: Vec<String> = {
            let mut ps = conn.prepare(
                "SELECT DISTINCT mes FROM fin_transaction
                 ORDER BY 1 DESC LIMIT 12",
            )?;
            let mut v: Vec<String> = ps
                .query_map([], |r| r.get(0))?
                .filter_map(|r| r.ok())
                .collect();
            if !v.iter().any(|m| m == mes) {
                v.insert(0, mes.to_string());
            }
            v
        };
        // Imported transactions alone do not establish an opening
        // balance. Until statement anchors are reconciled, expose
        // unknown balances rather than fabricate an account position.
        let contas_v: Vec<J> = {
            let mut ps = conn.prepare(
                "SELECT a.id, a.nome, a.tipo FROM fin_account a
                 WHERE EXISTS (SELECT 1 FROM fin_transaction t WHERE t.conta = a.id)
                 ORDER BY a.tipo, a.nome",
            )?;
            let rows: Vec<(String, String, String)> = ps
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<_>>()?;
            rows
                .into_iter()
                .map(|(id, nome, tipo)| {
                    json!({
                        "id": id,
                        "nome": nome,
                        "tipo": tipo,
                        "final_eur": null,
                        "anterior_eur": null,
                    })
                })
                .collect()
        };
        Ok(json!({
            "mes": mes,
            "meses": meses_v,
            "contas": contas_v,
            "receitas_eur": euros(receitas),
            "despesas_eur": euros(despesas),
            "orcamento": {
                "plano_eur": euros(total_plano),
                "real_eur": euros(total_real),
                "resta_eur": euros(total_plano - total_real),
            },
            "categorias": categorias,
            "transito": transito_rows,
            "creditos": creditos,
            "saldo_creditos_eur": euros(saldo_cred),
            "prestacoes_mes_eur": euros(prest_mes),
            "prestacoes_total_eur": euros(prest_total),
        }))
    })
}

/// 5.38: the months WITH data (distinct, newest first, at most the 12
/// most recent, only up to `now`)
pub fn data_months(db: &Db, now: &str) -> Vec<String> {
    db.with_conn(|c| {
        let mut ps = c.prepare(
            "SELECT DISTINCT mes FROM fin_transaction
             WHERE mes <= ?1
             ORDER BY 1 DESC LIMIT 12",
        )?;
        let v: Vec<String> = ps
            .query_map([now], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    })
    .unwrap_or_default()
}

/// 5.38: the sheet the page opens on — the requested month when it is
/// the current one or has data; otherwise the current month
pub fn default_month(mes: &str, now: &str, data: &[String]) -> String {
    if mes == now || data.iter().any(|d| d == mes) {
        mes.to_string()
    } else {
        now.to_string()
    }
}

/// 5.38: every month from the oldest with data up to `now` (gaps
/// included, newest first, at most 12); no data = just `now`
pub fn month_range(db: &Db, now: &str) -> Vec<String> {
    let data = data_months(db, now);
    let Some(oldest) = data.last() else {
        return vec![now.to_string()];
    };
    let ym = |s: &str| -> (i32, u32) {
        s.split_once('-')
            .and_then(|(y, m)| Some((y.parse().ok()?, m.parse().ok()?)))
            .unwrap_or((0, 0))
    };
    let (mut y, mut m) = ym(oldest);
    let (ny, nm) = ym(now);
    let mut v = Vec::new();
    while y < ny || (y == ny && m <= nm) {
        v.push(format!("{y:04}-{m:02}"));
        m += 1;
        if m > 12 {
            m = 1;
            y += 1;
        }
    }
    if v.len() > 12 {
        v.drain(..v.len() - 12);
    }
    v.reverse();
    v
}

/// 5.38: the financial report page's DATA — the template presents it
/// and never computes money. `meses` = one report per month (newest
/// first); `mes_aberto` = the sheet the page opens on; the credits are
/// the contracts' current state (the same in every month)
pub fn report_page(db: &Db, mes: &str, now: &str) -> Result<J> {
    if !valid_mes(mes) {
        return Err(anyhow!("mes invalido: {mes} (usa YYYY-MM)"));
    }
    let data = data_months(db, now);
    let aberto = default_month(mes, now, &data);
    let mut meses = Vec::new();
    for m in month_range(db, now) {
        meses.push(report(db, &m)?);
    }
    let first = meses.first().cloned().unwrap_or_else(|| json!({}));
    Ok(json!({
        "mes_pedido": mes,
        "mes_aberto": aberto,
        "meses": meses,
        "creditos": first["creditos"],
        "saldo_creditos_eur": first["saldo_creditos_eur"],
        "prestacoes_total_eur": first["prestacoes_total_eur"],
    }))
}

/// 5.17e: the SHORT summary (the TUI's `financas` door): the month's
/// totals, the budget's margin, the credits' position (the balance +
/// the next due date) and how much the month moved
pub fn summary(db: &Db, mes: Option<&str>) -> Result<J> {
    let mes = match mes {
        Some(m) => {
            if !valid_mes(m) {
                return Err(anyhow!("mes invalido: {m} (usa YYYY-MM)"));
            }
            m.to_string()
        }
        None => chrono::Local::now().format("%Y-%m").to_string(),
    };
    let rep = report(db, &mes)?;
    let (linhas, contas): (i64, i64) = db.with_conn(|conn| -> Result<_> {
        let l: i64 = conn.query_row(
            "SELECT COUNT(*) FROM fin_transaction WHERE mes = ?1",
            params![mes],
            |r| r.get(0),
        )?;
        let c: i64 = conn.query_row(
            "SELECT COUNT(DISTINCT conta) FROM fin_transaction WHERE mes = ?1",
            params![mes],
            |r| r.get(0),
        )?;
        Ok((l, c))
    })?;
    let hoje = chrono::Local::now().format("%Y-%m-%d").to_string();
    let prox: Option<String> = db.with_conn(|conn| {
        Ok(conn
            .query_row(
                "SELECT vencimento FROM fin_credit
                 WHERE vencimento IS NOT NULL AND vencimento >= ?1
                 ORDER BY vencimento LIMIT 1",
                params![hoje],
                |r| r.get(0),
            )
            .ok())
    })?;
    Ok(json!({
        "mes": mes,
        "receitas_eur": rep["receitas_eur"],
        "despesas_eur": rep["despesas_eur"],
        "orcamento": rep["orcamento"],
        "saldo_creditos_eur": rep["saldo_creditos_eur"],
        "creditos_n": rep["creditos"].as_array().map(|a| a.len()).unwrap_or(0),
        "proximo_vencimento": prox,
        "linhas_mes": linhas,
        "contas_mes": contas,
    }))
}

/// 5.38: is a credit's installment due in `mes` (YYYY-MM)? A due
/// that is a DAY of the month ("09") recurs every month while the
/// contract is active (no end, or the end's month not before `mes`);
/// a full date is due only in its own month
fn installment_due(venc: Option<&str>, fim: Option<&str>, mes: &str) -> bool {
    let Some(v) = venc.map(str::trim).filter(|v| !v.is_empty()) else {
        return false;
    };
    if v.len() >= 7 {
        return v.starts_with(mes);
    }
    let active = fim.map(|f| f.get(..7).unwrap_or(f) >= mes).unwrap_or(true);
    v.bytes().all(|c| c.is_ascii_digit()) && active
}

// 5.53: valid_iso_date moved to the financas plugin


#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_db(name: &str) -> (std::path::PathBuf, Db) {
        let dir = std::env::temp_dir().join(format!("nous-fin-{name}-{}", std::process::id()));
        let db = Db::open(&dir).expect("open");
        (dir, db)
    }

    fn stmt_pdf(name: &str, lines: &[&str]) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("nous-fin-{name}-{}", std::process::id())).with_extension("pdf");
        std::fs::write(&p, crate::pdf::build_pdf(lines)).expect("write");
        p
    }

    const LISTAGEM: &[&str] = &[
        "Listagem de Movimentos",
        "Data Operacao",
        "Data valor",
        "Descricao",
        "Montante Saldo Contabilistico",
        "05-01-2026",
        "05-01-2026",
        "Salario Acme Lda",
        "2500,00 EUR",
        "3000,00 EUR",
        "06-01-2026",
        "06-01-2026",
        "COMPRA CONTINENTE SEIXAL",
        "-45,20 EUR",
        "2954,80 EUR",
        "07-01-2026",
        "07-01-2026",
        "DIBITO DIRETO-EDP-12345",
        "-80,00 EUR",
        "2874,80 EUR",
    ];

    #[test]
    fn the_ingest_saves_and_is_idempotent() {
        let (dir, db) = tmp_db("ingest");
        let p = stmt_pdf("ingest", LISTAGEM);
        let v = ingest(&db, &p, "Santander", "conta", Some("PT50001800036065833302034")).expect("ingest");
        assert_eq!(v["novas"], 3);
        assert_eq!(v["duplicadas"], 0);
        assert_eq!(v["sem_categoria_total"], 3);
        // the same file again: zero new, three duplicates
        let v = ingest(&db, &p, "Santander", "conta", None).expect("re-ingest");
        assert_eq!(v["novas"], 0);
        assert_eq!(v["duplicadas"], 3);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&p);
    }

// 5.53: test moved to the financas plugin (add_rule)


// 5.53: test moved to the financas plugin (set_category/list_rows)


// 5.53: test moved to the financas plugin (add_row)


    // 5.17.3: the SAME physical account (IBAN) must map to ONE row
    // no matter which display name each source uses. The bank's name
    // (the holder's) and a friendly name are the SAME account
    #[test]
    fn sync_rows_keeps_one_account_per_canonical_identity() {
        let (_dir, db) = tmp_db("eb-identity");
        let iban = "PT50001800036065833302034";
        let rows_a = vec![
            ("2026-09-10".to_string(), "Uber Trip".to_string(), -2399, None),
            ("2026-09-11".to_string(), "SALARIO".to_string(), 150000, None),
        ];
        let r1 = sync_rows(&db, "Santander", "conta", Some(iban), &rows_a).expect("a");
        assert_eq!(r1["novas"].as_u64().unwrap(), 2);
        // the bank's own name for the SAME account (same IBAN): it
        // must merge into the existing account, not create a second
        // one. A different description is a different row (the UNIQUE
        // includes the description)
        let rows_b = vec![
            ("2026-09-10".to_string(), "UBER N.V. TRIP 12345".to_string(), -2399, None),
            ("2026-09-12".to_string(), "COMPRA CONTINENTE".to_string(), -510, None),
        ];
        let r2 = sync_rows(
            &db, "ANTONIO MARIA DA ROSA ANACLETO", "conta", Some(iban), &rows_b,
        )
        .expect("b");
        assert_eq!(r2["novas"].as_u64().unwrap(), 2);
        // ONE account (matched by IBAN), FOUR lines
        let a = accounts(&db).expect("accounts");
        assert_eq!(a["contas"].as_array().unwrap().len(), 1);
        let n: i64 = db.with_conn(|c| {
            Ok(c.query_row("SELECT COUNT(*) FROM fin_transaction", [], |r| r.get(0))?)
        })
        .expect("count");
        assert_eq!(n, 4);
    }

    // 5.17d: the credit is stored (the upsert) and the snapshots are
    // the history (the comparison is the code's)
// 5.53: test moved to the financas plugin (credit_set)


// 5.53: test moved to the financas plugin (add_row)


    #[test]
    fn cents_of_is_exact_and_rejects_garbage() {
        assert_eq!(cents_of("12.34"), Some(1234));
        assert_eq!(cents_of("-0.05"), Some(-5));
        assert_eq!(cents_of("7"), Some(700));
        assert_eq!(cents_of("7.5"), Some(750));
        assert_eq!(cents_of("1.234"), None);
        assert_eq!(cents_of("x"), None);
        assert_eq!(cents_of(""), None);
    }

    #[test]
    fn a_due_day_recurs_until_the_contract_ends() {
        assert!(installment_due(Some("09"), Some("2033-12-09"), "2026-12"));
        assert!(installment_due(Some("31"), None, "2026-12"));
        assert!(!installment_due(Some("31"), Some("2026-11-30"), "2026-12"), "ended");
        assert!(installment_due(Some("2026-12-09"), None, "2026-12"));
        assert!(!installment_due(Some("2026-11-09"), None, "2026-12"));
        assert!(!installment_due(None, None, "2026-12"));
        assert!(!installment_due(Some("-"), None, "2026-12"));
    }

    // 5.17e: the budget (the plan) + the report (the CODE's plan vs
    // real: the categories are the union of plan and real; the
    // credits' month = the due date in the month)
// 5.53: test moved to the financas plugin (budget_set/credit_set)


// 5.53: test moved to the financas plugin (budget_set)


// 5.53: test moved to the financas plugin (credit_set)


    // 5.21: the CONTRACTED values (recorrente_set) - validation and
    // the upsert (the same "nome desde ate" re-set = still one row;
    // the rent "will be 656 from January" = a NEW row, a new desde)
// 5.53: test moved to the financas plugin (recorrente_set)


    // 5.21: the month's PLAN (plan_for) - the order is the spec:
    // 1. the explicit fin_budget (the direct word wins); 2. the sum
    // of the ACTIVE contracted values (desde <= mes <= ate/open);
    // out of range = 0
// 5.53: test moved to the financas plugin (recorrente_set)


    // 5.21: "follows the real" (follow_real) - the average of the
    // up-to-3 months BEFORE the month with spending; none = 0. A
    // contracted value WITHOUT 'valor' feeds this into the plan
// 5.53: test moved to the financas plugin (recorrente_set)


    // 5.21: the report's TRANSITO - the pass-through money is OUT of
    // the incomes/expenses (the principal cancels) and in its own
    // section (in, out, the net + the detailed movements). The
    // normal categories keep their movements (the pointer)
// 5.53: test moved to the financas plugin (add_row)

}
