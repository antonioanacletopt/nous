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

fn find_or_create_category(conn: &Connection, nome: &str, tipo: &str) -> Result<String> {
    let id: Option<String> = conn
        .query_row(
            "SELECT id FROM fin_category WHERE lower(nome) = lower(?1)",
            params![nome],
            |r| r.get(0),
        )
        .ok();
    if let Some(id) = id {
        return Ok(id);
    }
    let base = slug(nome);
    let base = if base.is_empty() { "categoria".to_string() } else { base };
    let mut i = 1usize;
    loop {
        let id = if i == 1 { base.clone() } else { format!("{base}-{i}") };
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM fin_category WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .unwrap_or(1);
        if n == 0 {
            conn.execute(
                "INSERT INTO fin_category (id, nome, tipo) VALUES (?1, ?2, ?3)",
                params![id, nome, tipo],
            )?;
            return Ok(id);
        }
        i += 1;
    }
}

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

/// a single line by hand (the model's fallback: a line the code
/// did not see, read from the pdf's text)
pub fn add_row(
    db: &Db,
    conta: &str,
    tipo: &str,
    data: &str,
    descricao: &str,
    montante_cents: i64,
    categoria: Option<&str>,
) -> Result<J> {
    if !valid_iso_date(data) {
        return Err(anyhow!("data invalida: {data} (usa YYYY-MM-DD)"));
    }
    if tipo != "conta" && tipo != "cartao" {
        return Err(anyhow!("tipo invalido: {tipo} (usa 'conta' ou 'cartao')"));
    }
    let mut cat_id: Option<String> = None;
    db.with_conn(|conn| -> Result<()> {
        let acc = find_or_create_account(conn, conta, tipo, None)?;
        if let Some(c) = categoria {
            // a new category takes the type of the sign (a debit =
            // an expense); the user/model can fix it later
            let t = if montante_cents < 0 { "despesa" } else { "receita" };
            cat_id = Some(find_or_create_category(conn, c, t)?);
        }
        let r = conn.execute(
            "INSERT OR IGNORE INTO fin_transaction
             (conta, data, descricao, montante, saldo, categoria, origem)
             VALUES (?1, ?2, ?3, ?4, NULL, ?5, 'manual')",
            params![acc, data, descricao, montante_cents, cat_id],
        )?;
        if r == 0 {
            return Err(anyhow!("a linha ja existe (mesma conta, data, descricao e montante)"));
        }
        Ok(())
    })?;
    Ok(json!({"ok": true, "data": data, "descricao": descricao, "montante_eur": euros(montante_cents)}))
}

/// the registered lines (the filters are optional) + the totals of
/// the same window + the categories (the model knows what exists)
pub fn list_rows(
    db: &Db,
    conta: Option<&str>,
    mes: Option<&str>,
    categoria: Option<&str>,
) -> Result<J> {
    if let Some(m) = mes {
        if !m.chars().all(|c| c.is_ascii_digit() || c == '-') || m.len() != 7 {
            return Err(anyhow!("mes invalido: {m} (usa YYYY-MM)"));
        }
    }
    let em = mes.map(str::to_string);
    let (rows, total, count) = db.with_conn(|conn| -> Result<_> {
        let mut ps = conn.prepare(
            "SELECT t.id, t.data, t.descricao, t.montante, c.nome, a.nome
             FROM fin_transaction t
             JOIN fin_account a ON a.id = t.conta
             LEFT JOIN fin_category c ON c.id = t.categoria
             WHERE (?1 IS NULL OR lower(a.nome) = lower(?1))
               AND (?2 IS NULL OR t.mes = ?3)
               AND (?4 IS NULL OR lower(c.nome) = lower(?4))
             ORDER BY t.data DESC, t.id DESC
             LIMIT 50",
        )?;
        let rows: Vec<J> = ps
            .query_map(
                params![conta, mes, em, categoria],
                |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "data": r.get::<_, String>(1)?,
                        "descricao": r.get::<_, String>(2)?,
                        "montante_eur": euros(r.get::<_, i64>(3)?),
                        "categoria": r.get::<_, Option<String>>(4)?,
                        "conta": r.get::<_, String>(5)?,
                    }))
                },
            )?
            .filter_map(|r| r.ok())
            .collect();
        let (total, count): (i64, i64) = conn.query_row(
            "SELECT COALESCE(SUM(t.montante), 0), COUNT(*)
             FROM fin_transaction t
             JOIN fin_account a ON a.id = t.conta
             LEFT JOIN fin_category c ON c.id = t.categoria
             WHERE (?1 IS NULL OR lower(a.nome) = lower(?1))
               AND (?2 IS NULL OR t.mes = ?3)
               AND (?4 IS NULL OR lower(c.nome) = lower(?4))",
            params![conta, mes, em, categoria],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok((rows, total, count))
    })?;
    Ok(json!({
        "linhas": rows,
        "linhas_amostra_max": 50,
        "total_eur": euros(total),
        "total_linhas": count,
        "categorias": categories(db)?,
    }))
}

/// assigns a category to lines (by the ids of fin_ingest/fin_list)
pub fn set_category(db: &Db, ids: &[i64], categoria: &str, tipo: &str) -> Result<J> {
    if tipo != "receita" && tipo != "despesa" {
        return Err(anyhow!("tipo invalido: {tipo} (usa 'receita' ou 'despesa')"));
    }
    if ids.is_empty() {
        return Err(anyhow!("ids vazio: passa os ids das linhas (fin_ingest/fin_list)"));
    }
    let n = db.with_conn(|conn| -> Result<usize> {
        let id = find_or_create_category(conn, categoria, tipo)?;
        let marks = (2..=ids.len() + 1).map(|i| format!("?{i}")).collect::<Vec<_>>().join(", ");
        let mut ps = conn.prepare(&format!(
            "UPDATE fin_transaction SET categoria = ?1 WHERE id IN ({marks})"
        ))?;
        let mut p: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(id)];
        for i in ids {
            p.push(Box::new(*i));
        }
        let refs: Vec<&dyn rusqlite::ToSql> = p.iter().map(|b| b.as_ref()).collect();
        Ok(ps.execute(refs.as_slice())?)
    })?;
    Ok(json!({"ok": true, "categoria": categoria, "atualizadas": n}))
}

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

/// teaches a classification rule: a description containing the
/// pattern receives the category on the NEXT imports (the pattern
/// is a lowercase fragment, e.g. "continente", "mb way")
pub fn add_rule(
    db: &Db,
    padrao: &str,
    categoria: &str,
    tipo: &str,
    conta: Option<&str>,
) -> Result<J> {
    if tipo != "receita" && tipo != "despesa" {
        return Err(anyhow!("tipo invalido: {tipo} (usa 'receita' ou 'despesa')"));
    }
    let padrao = padrao.trim().to_lowercase();
    if padrao.len() < 3 {
        return Err(anyhow!("padrao curto demais: {padrao} (um fragmento da descricao, ex. 'continente')"));
    }
    db.with_conn(|conn| -> Result<()> {
        let cat = find_or_create_category(conn, categoria, tipo)?;
        let acc: Option<String> = match conta {
            Some(c) => Some(
                conn.query_row(
                    "SELECT id FROM fin_account WHERE lower(nome) = lower(?1)",
                    params![c],
                    |r| r.get(0),
                )
                .map_err(|_| anyhow!("conta nao encontrada: {c} (cria-a primeiro com fin_ingest/fin_add)"))?,
            ),
            None => None,
        };
        conn.execute(
            "INSERT INTO fin_rule (padrao, categoria, conta) VALUES (?1, ?2, ?3)",
            params![padrao, cat, acc],
        )?;
        Ok(())
    })?;
    Ok(json!({"ok": true, "padrao": padrao, "categoria": categoria}))
}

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

/// 5.17d: registers or updates a CREDIT (a loan) from its statement.
/// The layout of the statements is FREE (key-value, table, other —
/// each bank writes its own), so the EXTRACTION is the model's (it
/// reads the pdf with read_pdf and calls this tool with what it saw).
/// The code only STORES and COMPARES: the contract's current state is
/// the last statement (fin_credit, the upsert), and each statement
/// date adds a snapshot (fin_credit_stmt) — the amortization curve is
/// the real history. Amounts in CENTS
/// The credit set's parameters (5.40c: the struct replaces the 12 args)
pub struct CreditSetParams<'a> {
    pub db: &'a Db,
    pub instituicao: &'a str,
    pub contrato: Option<&'a str>,
    pub produto: Option<&'a str>,
    pub saldo_cents: i64,
    pub prestacao_cents: i64,
    pub taxa: Option<&'a str>,
    pub vencimento: Option<&'a str>,
    pub fim_contrato: Option<&'a str>,
    pub data_extrato: Option<&'a str>,
    pub pago_cents: Option<i64>,
    pub amortizado_cents: Option<i64>,
}

pub fn credit_set(p: &CreditSetParams) -> Result<J> {
    let CreditSetParams {
        db, instituicao, contrato, produto,
        saldo_cents, prestacao_cents, taxa,
        vencimento, fim_contrato, data_extrato,
        pago_cents, amortizado_cents,
    } = p;
    let instituicao = instituicao.trim();
    if instituicao.is_empty() {
        return Err(anyhow!("instituicao vazia (o banco, ex. 'Credibom')"));
    }
    for (nome, d) in [
        ("vencimento", vencimento),
        ("fim_contrato", fim_contrato),
        ("data_extrato", data_extrato),
    ] {
        if let Some(d) = d {
            if !valid_iso_date(d) {
                return Err(anyhow!("data invalida em {nome}: {d} (usa YYYY-MM-DD)"));
            }
        }
    }
    // the existing contract. With the contract's number: the exact
    // pair (institution, contract). Without it: the bank's single
    // contract (several = the error says to pass the number)
    let c = contrato.map(str::trim).filter(|x| !x.is_empty());
    let (id, criado): (String, bool) = db.with_conn(|conn| -> Result<_> {
        let found: Option<String> = match c {
            Some(c) => conn
                .query_row(
                    "SELECT id FROM fin_credit
                     WHERE lower(instituicao) = lower(?1) AND contrato = ?2",
                    params![instituicao, c],
                    |r| r.get(0),
                )
                .ok()
                .flatten(),
            None => {
                let mut ps = conn.prepare(
                    "SELECT id FROM fin_credit WHERE lower(instituicao) = lower(?1)",
                )?;
                let ids: Vec<String> = ps
                    .query_map(params![instituicao], |r| r.get(0))?
                    .filter_map(|r| r.ok())
                    .collect();
                match ids.len() {
                    0 => None,
                    1 => ids.into_iter().next(),
                    n => return Err(anyhow!(
                        "{n} creditos com a instituicao '{instituicao}': passa o numero do contrato"
                    )),
                }
            }
        };
        let (id, criado) = match found {
            Some(id) => (id, false),
            None => {
                let base = slug(instituicao);
                let base = if base.is_empty() { "credito".to_string() } else { base };
                let id = match c {
                    Some(c) => format!("{base}-{}", slug(c)),
                    None => base,
                };
                conn.execute(
                    "INSERT INTO fin_credit
                     (id, instituicao, contrato, produto, saldo, prestacao, taxa, vencimento, fim_contrato)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        id,
                        instituicao,
                        c,
                        produto,
                        saldo_cents,
                        prestacao_cents,
                        taxa,
                        vencimento,
                        fim_contrato
                    ],
                )?;
                (id, true)
            }
        };
        conn.execute(
            "UPDATE fin_credit SET
                 produto = COALESCE(?2, produto),
                 contrato = COALESCE(?3, contrato),
                 saldo = ?4,
                 prestacao = ?5,
                 taxa = COALESCE(?6, taxa),
                 vencimento = COALESCE(?7, vencimento),
                 fim_contrato = COALESCE(?8, fim_contrato)
             WHERE id = ?1",
            params![
                id,
                produto,
                c,
                saldo_cents,
                prestacao_cents,
                taxa,
                vencimento,
                fim_contrato
            ],
        )?;
        Ok((id, criado))
    })?;
    // the snapshot (the statement's date) + the comparison with the
    // previous one (the code's "guarda e compara": the balance moved
    // by X since the last statement)
    let mut extrato: Option<J> = None;
    if let Some(d) = data_extrato {
        let snap = db.with_conn(|conn| -> Result<_> {
            let prev: Option<(String, i64)> = conn
                .query_row(
                    "SELECT data, saldo FROM fin_credit_stmt
                     WHERE credit = ?1 AND data < ?2
                     ORDER BY data DESC LIMIT 1",
                    params![id, d],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .ok();
            conn.execute(
                "INSERT INTO fin_credit_stmt (credit, data, saldo, pago, amortizado)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(credit, data) DO UPDATE SET
                   saldo = excluded.saldo,
                   pago = excluded.pago,
                   amortizado = excluded.amortizado",
                params![id, d, saldo_cents, pago_cents, amortizado_cents],
            )?;
            Ok(prev)
        })?;
        let mut j = json!({
            "data": d,
            "saldo_eur": euros(*saldo_cents),
            "pago_eur": pago_cents.map(euros),
            "amortizado_eur": amortizado_cents.map(euros),
        });
        if let Some((pd, ps)) = snap {
            j["comparacao"] = json!({
                "data_anterior": pd,
                "saldo_anterior_eur": euros(ps),
                "var_saldo_eur": euros(ps - saldo_cents),
            });
        }
        extrato = Some(j);
    }
    Ok(json!({
        "ok": true,
        "credit": id,
        "instituicao": instituicao,
        "criado": criado,
        "saldo_eur": euros(*saldo_cents),
        "prestacao_eur": euros(*prestacao_cents),
        "extrato": extrato,
    }))
}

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

/// 5.17e: sets (or changes) the monthly PLAN of a category — the
/// budget. The report (the code) compares this plan with the real
/// spending of the month
pub fn budget_set(db: &Db, mes: &str, categoria: &str, valor_cents: i64) -> Result<J> {
    if !valid_mes(mes) {
        return Err(anyhow!("mes invalido: {mes} (usa YYYY-MM)"));
    }
    let categoria = categoria.trim();
    if categoria.is_empty() {
        return Err(anyhow!("categoria vazia (o nome, ex. 'Mercados')"));
    }
    if valor_cents < 0 {
        return Err(anyhow!("valor negativo: {valor_cents} (o plano e um valor positivo)"));
    }
    db.with_conn(|conn| -> Result<()> {
        // the plan is of the expenses: a new category is born
        // despesa (the user/model can retype it later)
        let cat = find_or_create_category(conn, categoria, "despesa")?;
        conn.execute(
            "INSERT INTO fin_budget (mes, categoria, valor) VALUES (?1, ?2, ?3)
             ON CONFLICT(mes, categoria) DO UPDATE SET valor = excluded.valor",
            params![mes, cat, valor_cents],
        )?;
        Ok(())
    })?;
    Ok(json!({
        "ok": true,
        "mes": mes,
        "categoria": categoria,
        "valor_eur": euros(valor_cents)
    }))
}

/// 5.21: the CONTRACTED values (the user's spec: the rent, the ATL,
/// the utilities "enter the budget automatically"). One row = one
/// standing value of a category, active from `desde` to `ate`
/// (inclusive; NULL = open). `valor_cents` NULL = the value FOLLOWS
/// the real (the bill varies month to month — the plan is the
/// average of the last months with movement, computed by the code).
///
/// The IDENTITY of a standing value is (categoria, nome, desde):
/// `valor` and `ate` are UPDATABLE fields, never part of the id. So
/// capping the old rent when it rises is an UPDATE of the same row,
/// not a new one (no double-count in the plan); the category in the
/// id keeps the same nome apart across categories
pub fn recorrente_set(
    db: &Db,
    nome: &str,
    categoria: &str,
    valor_cents: Option<i64>,
    desde: &str,
    ate: Option<&str>,
    nota: Option<&str>,
) -> Result<J> {
    let nome = nome.trim();
    let categoria = categoria.trim();
    if nome.is_empty() || categoria.is_empty() {
        return Err(anyhow!("nome e categoria sao obrigatorios"));
    }
    if !valid_mes(desde) {
        return Err(anyhow!("desde invalido: {desde} (usa YYYY-MM)"));
    }
    if let Some(a) = ate {
        if !valid_mes(a) {
            return Err(anyhow!("ate invalido: {a} (usa YYYY-MM)"));
        }
        if a < desde {
            return Err(anyhow!("ate antes de desde: {a} < {desde}"));
        }
    }
    if let Some(v) = valor_cents {
        if v < 0 {
            return Err(anyhow!("valor negativo: {v}"));
        }
    }
    let ate = ate.map(str::trim).filter(|s| !s.is_empty());
    let resumo = match (valor_cents, &ate) {
        (Some(v), _) => format!(
            "{v} cents desde {desde}{}",
            ate.map(|a| format!(" ate {a}")).unwrap_or_default()
        ),
        (None, _) => format!(
            "segue o real desde {desde}{}",
            ate.map(|a| format!(" ate {a}")).unwrap_or_default()
        ),
    };
    // the id comes from the CATEGORY's id + nome + desde (the
    // identity); valor/ate are updatable, never in the id
    let id = db.with_conn(|conn| -> Result<String> {
        let cat = find_or_create_category(conn, categoria, "despesa")?;
        let id = slug(&format!("{cat} {nome} {desde}"));
        conn.execute(
            "INSERT INTO fin_recorrente (id, nome, categoria, valor, desde, ate, nota)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
               nome = excluded.nome,
               categoria = excluded.categoria,
               valor = excluded.valor,
               ate = excluded.ate,
               nota = excluded.nota",
            params![id, nome, cat, valor_cents, desde, ate, nota],
        )?;
        Ok(id)
    })?;
    Ok(json!({"ok": true, "id": id, "resumo": resumo}))
}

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

fn valid_iso_date(s: &str) -> bool {
    if s.len() != 10 {
        return false;
    }
    let p: Vec<&str> = s.split('-').collect();
    if p.len() != 3 || p[0].len() != 4 || p[1].len() != 2 || p[2].len() != 2 {
        return false;
    }
    if !p.iter().all(|x| x.chars().all(|c| c.is_ascii_digit())) {
        return false;
    }
    let (y, m, d): (i32, i32, i32) = match (p[0].parse(), p[1].parse(), p[2].parse()) {
        (Ok(a), Ok(b), Ok(c)) => (a, b, c),
        _ => return false,
    };
    (1900..=2100).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d)
}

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

    #[test]
    fn the_rules_classify_the_next_import() {
        let (dir, db) = tmp_db("rules");
        let p = stmt_pdf("rules", LISTAGEM);
        ingest(&db, &p, "Santander", "conta", None).expect("ingest");
        // the model learned: "continente" is a market, "edp" is energy
        add_rule(&db, "continente", "Mercados", "despesa", None).expect("rule");
        add_rule(&db, "edp", "Energia", "despesa", None).expect("rule");
        let p2 = stmt_pdf("rules2", &[
            "Listagem de Movimentos",
            "05-02-2026",
            "05-02-2026",
            "COMPRA CONTINENTE BOM DIA",
            "-30,00 EUR",
            "100,00 EUR",
            "06-02-2026",
            "06-02-2026",
            "DIBITO DIRETO-EDP-12345",
            "-70,00 EUR",
            "70,00 EUR",
        ]);
        let v = ingest(&db, &p2, "Santander", "conta", None).expect("ingest 2");
        assert_eq!(v["novas"], 2);
        assert_eq!(v["sem_categoria_total"], 0, "as regras devem ter classificado: {v}");
        // the longest pattern wins (specificity)
        assert_eq!(
            pick_rule(
                "COMPRA CONTINENTE SEIXAL",
                &[( "mercado".into(), "X".into()), ("continente".into(), "Mercados".into())]
            ),
            Some("Mercados".to_string())
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_file(&p2);
    }

    #[test]
    fn set_category_and_list() {
        let (dir, db) = tmp_db("cat");
        let p = stmt_pdf("cat", LISTAGEM);
        let v = ingest(&db, &p, "Santander", "conta", None).expect("ingest");
        let ids: Vec<i64> = v["sem_categoria"]
            .as_array()
            .expect("sem_categoria")
            .iter()
            .filter(|l| l["descricao"].as_str().unwrap().contains("EDP"))
            .map(|l| l["id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids.len(), 1);
        set_category(&db, &ids, "Energia", "despesa").expect("set");
        let l = list_rows(&db, Some("santander"), Some("2026-01"), None).expect("list");
        assert_eq!(l["total_linhas"], 3);
        assert_eq!(l["total_eur"], euros(250000 - 4520 - 8000));
        let edp = l["linhas"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["descricao"].as_str().unwrap().contains("EDP"))
            .expect("edp");
        assert_eq!(edp["categoria"], "Energia");
        let a = accounts(&db).expect("accounts");
        assert_eq!(a["contas"].as_array().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn add_row_validates_and_stores() {
        let (_dir, db) = tmp_db("add");
        assert!(add_row(&db, "Santander", "conta", "2026/01/05", "ruim", 100, None).is_err());
        let v = add_row(&db, "Santander", "conta", "2026-01-05", "Pagamento cartao", -30086, Some("Cartao"))
            .expect("add");
        assert_eq!(v["montante_eur"], "-300.86");
        let l = list_rows(&db, None, None, None).expect("list");
        assert_eq!(l["total_linhas"], 1);
        // the duplicate is an error (the model knows)
        assert!(add_row(&db, "Santander", "conta", "2026-01-05", "Pagamento cartao", -30086, None).is_err());
    }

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
    #[test]
    fn the_credit_set_stores_updates_and_snapshots() {
        let (_dir, db) = tmp_db("credit");
        // first statement: the contract is created + the snapshot
        let v = credit_set(&CreditSetParams { db: &db, instituicao: "Credibom", contrato: Some("20261009123"), produto: Some("auto"), saldo_cents: 992116, prestacao_cents: 15381, taxa: Some("8.3% TAN"), vencimento: Some("2026-12-09"), fim_contrato: Some("2033-12-09"), data_extrato: Some("2026-10-09"), pago_cents: Some(15381), amortizado_cents: Some(112), })
        .expect("credit 1");
        assert_eq!(v["criado"], true);
        assert_eq!(v["saldo_eur"], "9921.16");
        assert_eq!(v["extrato"]["comparacao"].is_null(), true, "sem anterior: {v}");
        // the next statement: the SAME contract (updated, not a 2nd
        // one) + the comparison with the previous snapshot
        let v = credit_set(&CreditSetParams { db: &db, instituicao: "Credibom", contrato: Some("20261009123"), produto: Some("auto"), saldo_cents: 976623, prestacao_cents: 15381, taxa: Some("8.3% TAN"), vencimento: Some("2026-11-09"), fim_contrato: Some("2033-12-09"), data_extrato: Some("2026-11-09"), pago_cents: Some(15381), amortizado_cents: Some(154), })
        .expect("credit 2");
        assert_eq!(v["criado"], false, "o contrato ja existia: {v}");
        assert_eq!(v["extrato"]["comparacao"]["var_saldo_eur"], "154.93");
        assert_eq!(v["extrato"]["comparacao"]["saldo_anterior_eur"], "9921.16");
        // re-running the same statement (the model reads the pdf
        // again): the snapshot is an upsert (no duplicate)
        let _ = credit_set(&CreditSetParams { db: &db, instituicao: "Credibom", contrato: Some("20261009123"), produto: None, saldo_cents: 976623, prestacao_cents: 15381, taxa: None, vencimento: Some("2026-11-09"), fim_contrato: None, data_extrato: Some("2026-11-09"), pago_cents: Some(15381), amortizado_cents: Some(154), })
        .expect("re-snapshot");
        let l = credit_list(&db).expect("list");
        assert_eq!(l["creditos"].as_array().unwrap().len(), 1, "{l}");
        assert_eq!(l["creditos"][0]["extratos"], 2);
        assert_eq!(l["saldo_total_eur"], "9766.23");
        assert_eq!(l["creditos"][0]["pago_ultimo_eur"], "153.81");
    }

    /// 5.38: the effective month — a category's day moves its late
    /// movements to the next month (the salary on the 30th is next
    /// month's income); the triggers keep it on insert, on a new
    /// category and on the rule's change
    #[test]
    fn a_category_day_moves_its_late_movements_to_the_next_month() {
        let (_dir, db) = tmp_db("mes-efetivo");
        add_row(&db, "Santander", "conta", "2026-11-30", "ORDENADO X", 298000, Some("Salario")).unwrap();
        add_row(&db, "Santander", "conta", "2026-12-02", "COMPRA", -1000, Some("Mercados")).unwrap();
        assert_eq!(report(&db, "2026-11").unwrap()["receitas_eur"], "2980.00");
        category_set(&db, "Salario", Some(25)).unwrap();
        assert_eq!(report(&db, "2026-11").unwrap()["receitas_eur"], "0.00", "moved out of November");
        let dez = report(&db, "2026-12").unwrap();
        assert_eq!(dez["receitas_eur"], "2980.00", "December's income");
        assert_eq!(dez["despesas_eur"], "10.00");
        // a new movement of the category follows the rule at insert
        add_row(&db, "Santander", "conta", "2026-12-30", "ORDENADO Y", 160000, Some("Salario")).unwrap();
        assert_eq!(report(&db, "2027-01").unwrap()["receitas_eur"], "1600.00");
        // a movement BEFORE the day stays in its month
        add_row(&db, "Santander", "conta", "2026-12-10", "ACERTO", 5000, Some("Salario")).unwrap();
        assert_eq!(report(&db, "2026-12").unwrap()["receitas_eur"], "3030.00");
        // the rule removed: the calendar month again
        category_set(&db, "Salario", None).unwrap();
        assert_eq!(report(&db, "2026-11").unwrap()["receitas_eur"], "2980.00");
        assert!(category_set(&db, "Salario", Some(40)).is_err());
        assert!(category_set(&db, "nao existe", Some(5)).is_err());
    }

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
    #[test]
    fn the_budget_and_report_compare_plan_with_real() {
        let (_dir, db) = tmp_db("report");
        // the month's lines (one income, two expenses: one with a
        // category, one without) + one line OUTSIDE the month
        add_row(&db, "Santander", "conta", "2026-03-05", "Salario Acme", 250000, Some("Salario")).expect("salario");
        add_row(&db, "Santander", "conta", "2026-03-06", "COMPRA CONTINENTE", -4520, Some("Mercados")).expect("mercado");
        add_row(&db, "Santander", "conta", "2026-03-07", "Cafe", -350, None).expect("cafe");
        add_row(&db, "Santander", "conta", "2026-02-10", "Antiga", -1000, None).expect("antiga");
        // the plan of the month (Mercados with real, Energia without)
        budget_set(&db, "2026-03", "Mercados", 50000).expect("orc 1");
        budget_set(&db, "2026-03", "Energia", 10000).expect("orc 2");
        // the credits (one due in the month, one due after)
        credit_set(&CreditSetParams { db: &db, instituicao: "Credibom", contrato: Some("1"), produto: None, saldo_cents: 992116, prestacao_cents: 15381, taxa: None, vencimento: Some("2026-03-09"), fim_contrato: None, data_extrato: None, pago_cents: None, amortizado_cents: None, }).expect("cred");
        credit_set(&CreditSetParams { db: &db, instituicao: "Santander", contrato: Some("2"), produto: None, saldo_cents: 500000, prestacao_cents: 25000, taxa: None, vencimento: Some("2026-04-15"), fim_contrato: None, data_extrato: None, pago_cents: None, amortizado_cents: None, }).expect("cred2");
        let v = report(&db, "2026-03").expect("report");
        assert_eq!(v["mes"], "2026-03");
        assert_eq!(v["contas"].as_array().unwrap().len(), 1);
        assert!(v["contas"][0]["anterior_eur"].is_null());
        assert!(v["contas"][0]["final_eur"].is_null());
        assert_eq!(v["receitas_eur"], "2500.00");
        assert_eq!(v["despesas_eur"], "48.70");
        assert_eq!(v["orcamento"]["plano_eur"], "600.00");
        assert_eq!(v["orcamento"]["real_eur"], "48.70");
        assert_eq!(v["orcamento"]["resta_eur"], "551.30");
        // the categories = the union (planned without real, real
        // without plan — the uncategorized one appears under its name)
        let cats = v["categorias"].as_array().unwrap();
        assert_eq!(cats.len(), 4, "{cats:?}");
        // 5.38: the income category appears with what came in, and it
        // never enters the spending totals
        let sal = cats.iter().find(|c| c["categoria"] == "Salario").expect("salario");
        assert_eq!(sal["real_eur"], "2500.00");
        assert_eq!(sal["tipo"], "receita");
        let mercados = cats.iter().find(|c| c["categoria"] == "Mercados").expect("mercados");
        assert_eq!(mercados["plano_eur"], "500.00");
        assert_eq!(mercados["real_eur"], "45.20");
        assert_eq!(mercados["resta_eur"], "454.80");
        let energia = cats.iter().find(|c| c["categoria"] == "Energia").expect("energia");
        assert_eq!(energia["real_eur"], "0.00");
        let sem = cats.iter().find(|c| c["categoria"] == "(sem categoria)").expect("sem");
        assert_eq!(sem["real_eur"], "3.50");
        // the credits: both contracts; only the one due in the
        // month counts in the month's installments
        assert_eq!(v["creditos"].as_array().unwrap().len(), 2);
        assert_eq!(v["saldo_creditos_eur"], "14921.16");
        assert_eq!(v["prestacoes_mes_eur"], "153.81");
        // the summary: the same numbers + the month's movement
        let s = summary(&db, Some("2026-03")).expect("summary");
        assert_eq!(s["mes"], "2026-03");
        assert_eq!(s["creditos_n"], 2);
        assert_eq!(s["linhas_mes"], 3);
        assert_eq!(s["contas_mes"], 1);
        // an invalid month is an error (the model fixes the call)
        assert!(report(&db, "2026-3").is_err());
        assert!(summary(&db, Some("2026-13")).is_err());
        // the budget is an upsert (setting again = changing, not
        // duplicating)
        budget_set(&db, "2026-03", "Mercados", 40000).expect("orc 1b");
        let v = report(&db, "2026-03").expect("report 2");
        assert_eq!(v["orcamento"]["plano_eur"], "500.00");
    }

    #[test]
    fn the_budget_set_validates() {
        let (_dir, db) = tmp_db("budget");
        assert!(budget_set(&db, "2026-3", "X", 100).is_err());
        assert!(budget_set(&db, "2026-03", "X", -1).is_err());
        assert!(budget_set(&db, "2026-03", "  ", 100).is_err());
        let v = budget_set(&db, "2026-03", "Mercados", 40000).expect("set");
        assert_eq!(v["valor_eur"], "400.00");
    }

    #[test]
    fn the_credit_set_validates_and_disambiguates() {
        let (_dir, db) = tmp_db("credit2");
        // bad dates are errors (the model fixes the call)
        assert!(credit_set(&CreditSetParams { db: &db, instituicao: "X", contrato: None, produto: None, saldo_cents: 100, prestacao_cents: 100, taxa: None, vencimento: Some("09/12/2026"), fim_contrato: None, data_extrato: None, pago_cents: None, amortizado_cents: None, })
        .is_err());
        // several credits of the same bank = the contract disambiguates
        credit_set(&CreditSetParams { db: &db, instituicao: "Santander", contrato: Some("A"), produto: None, saldo_cents: 1000, prestacao_cents: 100, taxa: None, vencimento: None, fim_contrato: None, data_extrato: None, pago_cents: None, amortizado_cents: None, }).expect("c a");
        credit_set(&CreditSetParams { db: &db, instituicao: "Santander", contrato: Some("B"), produto: None, saldo_cents: 2000, prestacao_cents: 200, taxa: None, vencimento: None, fim_contrato: None, data_extrato: None, pago_cents: None, amortizado_cents: None, }).expect("c b");
        let e = credit_set(&CreditSetParams { db: &db, instituicao: "Santander", contrato: None, produto: None, saldo_cents: 100, prestacao_cents: 100, taxa: None, vencimento: None, fim_contrato: None, data_extrato: None, pago_cents: None, amortizado_cents: None, })
            .expect_err("ambiguo");
        assert!(e.to_string().contains("contrato"), "{e}");
        // with the contract, the right one is updated (the saldo
        // moves; the other stays)
        let v = credit_set(&CreditSetParams { db: &db, instituicao: "Santander", contrato: Some("B"), produto: None, saldo_cents: 1900, prestacao_cents: 200, taxa: None, vencimento: None, fim_contrato: None, data_extrato: None, pago_cents: None, amortizado_cents: None, })
            .expect("update b");
        assert_eq!(v["saldo_eur"], "19.00");
        let l = credit_list(&db).expect("list");
        assert_eq!(l["creditos"].as_array().unwrap().len(), 2);
        assert_eq!(l["saldo_total_eur"], "29.00");
    }

    // 5.21: the CONTRACTED values (recorrente_set) - validation and
    // the upsert (the same "nome desde ate" re-set = still one row;
    // the rent "will be 656 from January" = a NEW row, a new desde)
    #[test]
    fn the_recorrente_set_validates_and_upserts() {
        let (_dir, db) = tmp_db("recset");
        // validation (the errors never touch the DB)
        assert!(recorrente_set(&db, "", "Cat", None, "2026-01", None, None).is_err(), "nome vazio");
        assert!(recorrente_set(&db, "X", "", None, "2026-01", None, None).is_err(), "categoria vazia");
        assert!(recorrente_set(&db, "X", "Cat", None, "2026-1", None, None).is_err(), "desde invalido");
        assert!(recorrente_set(&db, "X", "Cat", None, "2026-02", Some("2026-01"), None).is_err(), "ate antes de desde");
        assert!(recorrente_set(&db, "X", "Cat", Some(-5), "2026-01", None, None).is_err(), "valor negativo");
        // a valid standing value
        let v = recorrente_set(&db, "Renda", "Renda", Some(64000), "2026-01", None, None).expect("ok");
        assert_eq!(v["ok"], true);
        assert!(v["resumo"].as_str().unwrap().contains("64000"), "resumo: {v}");
        // the SAME standing value re-set (a new value + a cap) = an
        // UPDATE of the same row (valor/ate are updatable, never in
        // the id) - still one row, the fields moved
        recorrente_set(&db, "Renda", "Renda", Some(65600), "2026-01", Some("2026-12"), None).expect("upsert");
        let (n, valor, ate): (i64, i64, Option<String>) = db
            .with_conn(|c| -> Result<_> {
                let n = c.query_row("SELECT COUNT(*) FROM fin_recorrente", [], |r| r.get(0))?;
                let (valor, ate) = c.query_row(
                    "SELECT valor, ate FROM fin_recorrente",
                    [],
                    |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?)),
                )?;
                Ok((n, valor, ate))
            })
            .expect("count");
        assert_eq!(n, 1, "o mesmo recorrente (mesma identidade) nao duplica");
        assert_eq!(valor, 65600, "o valor foi actualizado");
        assert_eq!(ate.as_deref(), Some("2026-12"), "o ate foi actualizado");
    }

    // 5.21: the month's PLAN (plan_for) - the order is the spec:
    // 1. the explicit fin_budget (the direct word wins); 2. the sum
    // of the ACTIVE contracted values (desde <= mes <= ate/open);
    // out of range = 0
    #[test]
    fn the_plan_prefers_the_explicit_budget_over_the_contracted() {
        let (_dir, db) = tmp_db("plan");
        // "Renda": a contracted 640 EUR from 2026-01 (open)
        recorrente_set(&db, "Renda", "Renda", Some(64000), "2026-01", None, None).expect("ok");
        // "Renda2": the same but capped at 2026-12 (a raise from 2027)
        recorrente_set(&db, "Renda", "Renda2", Some(64000), "2026-01", Some("2026-12"), None).expect("ok");
        // "Duplo": two active contracted values = the plan is the sum
        recorrente_set(&db, "A", "Duplo", Some(10000), "2026-01", None, None).expect("ok");
        recorrente_set(&db, "B", "Duplo", Some(5000), "2026-01", None, None).expect("ok");
        let plan = |mes: &str, cat: &str| -> i64 {
            db.with_conn(|c| -> Result<i64> {
                let id = find_or_create_category(c, cat, "despesa")?;
                Ok(plan_for(c, mes, &id))
            })
            .expect("plan")
        };
        // the contracted alone (no budget yet) enters the plan
        assert_eq!(plan("2026-06", "Renda"), 64000, "o contratado entra no orcamento");
        assert_eq!(plan("2026-06", "Duplo"), 15000, "os contratados somam");
        // the cap is respected (2027-01 is past 'ate 2026-12')
        assert_eq!(plan("2026-06", "Renda2"), 64000, "dentro do intervalo");
        assert_eq!(plan("2027-01", "Renda2"), 0, "fora do intervalo = 0");
        // the explicit budget WINS over the contracted (this month only)
        budget_set(&db, "2026-06", "Renda", 65600).expect("budget");
        assert_eq!(plan("2026-06", "Renda"), 65600, "a palavra direta ganha");
        assert_eq!(plan("2026-07", "Renda"), 64000, "no outro mes continua o contratado");
    }

    // 5.21: "follows the real" (follow_real) - the average of the
    // up-to-3 months BEFORE the month with spending; none = 0. A
    // contracted value WITHOUT 'valor' feeds this into the plan
    #[test]
    fn the_follow_real_averages_the_three_previous_months() {
        let (_dir, db) = tmp_db("follow");
        // four months of bills; the plan of 2026-06 = the average of
        // the three before (05, 04, 03 - the 02 falls off the window)
        add_row(&db, "Santander", "conta", "2026-02-05", "DDB ED", -10000, Some("Energia")).expect("ok");
        add_row(&db, "Santander", "conta", "2026-03-05", "DDB ED", -20000, Some("Energia")).expect("ok");
        add_row(&db, "Santander", "conta", "2026-04-05", "DDB ED", -30000, Some("Energia")).expect("ok");
        add_row(&db, "Santander", "conta", "2026-05-05", "DDB ED", -40000, Some("Energia")).expect("ok");
        let av = db
            .with_conn(|c| -> Result<i64> {
                let id = find_or_create_category(c, "Energia", "despesa")?;
                Ok(follow_real(c, "2026-06", &id))
            })
            .expect("avg");
        assert_eq!(av, 30000, "media dos 3 meses anteriores");
        // a category with no movement at all = 0
        let z = db
            .with_conn(|c| -> Result<i64> {
                let id = find_or_create_category(c, "Vazio", "despesa")?;
                Ok(follow_real(c, "2026-06", &id))
            })
            .expect("z");
        assert_eq!(z, 0, "sem movimentos = 0");
        // a contracted value WITHOUT 'valor' follows the real
        recorrente_set(&db, "Energia", "Energia", None, "2026-01", None, None).expect("ok");
        let p = db
            .with_conn(|c| -> Result<i64> {
                let id = find_or_create_category(c, "Energia", "despesa")?;
                Ok(plan_for(c, "2026-06", &id))
            })
            .expect("p");
        assert_eq!(p, 30000, "o contratado sem valor segue o real");
    }

    // 5.21: the report's TRANSITO - the pass-through money is OUT of
    // the incomes/expenses (the principal cancels) and in its own
    // section (in, out, the net + the detailed movements). The
    // normal categories keep their movements (the pointer)
    #[test]
    fn the_report_excludes_transito_and_lists_it_its_own() {
        let (_dir, db) = tmp_db("transito");
        // the transito category (the pass-through's remittances)
        db.with_conn(|c| -> Result<()> {
            find_or_create_category(c, "Remessas", "transito")?;
            Ok(())
        })
        .expect("cat");
        // the month's normal money
        add_row(&db, "Santander", "conta", "2026-06-01", "Salario Acme", 250000, Some("Salario")).expect("ok");
        add_row(&db, "Santander", "conta", "2026-06-03", "COMPRA CONTINENTE", -4520, Some("Mercados")).expect("ok");
        // the pass-through: in (the wife's) and out (the MoneyGram)
        add_row(&db, "Santander", "conta", "2026-06-05", "RECEBIDO KATIA", 31000, Some("Remessas")).expect("ok");
        add_row(&db, "Santander", "conta", "2026-06-06", "MONEYGRAM PORTUGAL", -31399, Some("Remessas")).expect("ok");
        let r = report(&db, "2026-06").expect("report");
        // the transito's principal is OUT of the totals
        assert_eq!(r["receitas_eur"], "2500.00", "receitas sem transito");
        assert_eq!(r["despesas_eur"], "45.20", "despesas sem transito");
        // the transito's section: in, out, the net + the movements
        let tr = r["transito"].as_array().expect("tr");
        assert_eq!(tr.len(), 1, "uma categoria de transito");
        assert_eq!(tr[0]["categoria"], "Remessas");
        assert_eq!(tr[0]["entradas_eur"], "310.00");
        assert_eq!(tr[0]["saidas_eur"], "313.99");
        assert_eq!(tr[0]["net_eur"], "-3.99", "o net: a taxa + o residuo");
        assert_eq!(tr[0]["movimentos"].as_array().unwrap().len(), 2);
        // the normal category keeps its movements (the pointer)
        let cats = r["categorias"].as_array().expect("cats");
        let merc = cats.iter().find(|c| c["categoria"] == "Mercados").expect("merc");
        assert_eq!(merc["movimentos"].as_array().unwrap().len(), 1);
        assert_eq!(merc["movimentos"][0]["descricao"], "COMPRA CONTINENTE");
        // the dropbox's months include the requested month
        assert!(r["meses"].as_array().unwrap().iter().any(|m| m == "2026-06"));
    }
}
