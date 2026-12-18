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


// 5.54: category_set moved to the financas plugin (the dylib) — the
// financial domain lives there. The core no longer has it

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


    // 6.2: tests moved to the financas plugin (cents_of, installment_due)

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
