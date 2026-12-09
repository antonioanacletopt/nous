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
    let like = mes.map(|m| format!("{m}%"));
    let (rows, total, count) = db.with_conn(|conn| -> Result<_> {
        let mut ps = conn.prepare(
            "SELECT t.id, t.data, t.descricao, t.montante, c.nome, a.nome
             FROM fin_transaction t
             JOIN fin_account a ON a.id = t.conta
             LEFT JOIN fin_category c ON c.id = t.categoria
             WHERE (?1 IS NULL OR lower(a.nome) = lower(?1))
               AND (?2 IS NULL OR t.data LIKE ?3)
               AND (?4 IS NULL OR lower(c.nome) = lower(?4))
             ORDER BY t.data DESC, t.id DESC
             LIMIT 50",
        )?;
        let rows: Vec<J> = ps
            .query_map(
                params![conta, mes, like, categoria],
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
               AND (?2 IS NULL OR t.data LIKE ?3)
               AND (?4 IS NULL OR lower(c.nome) = lower(?4))",
            params![conta, mes, like, categoria],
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
pub fn credit_set(
    db: &Db,
    instituicao: &str,
    contrato: Option<&str>,
    produto: Option<&str>,
    saldo_cents: i64,
    prestacao_cents: i64,
    taxa: Option<&str>,
    vencimento: Option<&str>,
    fim_contrato: Option<&str>,
    data_extrato: Option<&str>,
    pago_cents: Option<i64>,
    amortizado_cents: Option<i64>,
) -> Result<J> {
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
            "saldo_eur": euros(saldo_cents),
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
        "saldo_eur": euros(saldo_cents),
        "prestacao_eur": euros(prestacao_cents),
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

/// 5.17e: the month's REPORT (the CODE computes; the model only asks
/// for it): plan vs real per category, the incomes, the expenses,
/// the credits (the month's due installments + the balance owed)
pub fn report(db: &Db, mes: &str) -> Result<J> {
    if !valid_mes(mes) {
        return Err(anyhow!("mes invalido: {mes} (usa YYYY-MM)"));
    }
    let like = format!("{mes}%");
    db.with_conn(|conn| -> Result<J> {
        let (receitas, despesas): (i64, i64) = conn
            .query_row(
                "SELECT COALESCE(SUM(CASE WHEN montante > 0 THEN montante END), 0),
                        COALESCE(SUM(CASE WHEN montante < 0 THEN -montante END), 0)
                 FROM fin_transaction WHERE data LIKE ?1",
                params![like],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
        // the real spending of the month, per category (the
        // uncategorized one groups under its own name: it appears,
        // it is never hidden)
        let mut real: BTreeMap<String, i64> = BTreeMap::new();
        {
            let mut ps = conn.prepare(
                "SELECT COALESCE(c.nome, '(sem categoria)'), COALESCE(SUM(-t.montante), 0)
                 FROM fin_transaction t
                 LEFT JOIN fin_category c ON c.id = t.categoria
                 WHERE t.data LIKE ?1 AND t.montante < 0
                 GROUP BY t.categoria",
            )?;
            for r in ps
                .query_map(params![like], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })?
            .filter_map(|r| r.ok())
            {
                real.insert(r.0, r.1);
            }
        }
        // the plan of the month, per category
        let mut plano: BTreeMap<String, i64> = BTreeMap::new();
        {
            let mut ps = conn.prepare(
                "SELECT c.nome, b.valor
                 FROM fin_budget b
                 JOIN fin_category c ON c.id = b.categoria
                 WHERE b.mes = ?1",
            )?;
            for r in ps
                .query_map(params![mes], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
                })?
                .filter_map(|r| r.ok())
            {
                plano.insert(r.0, r.1);
            }
        }
        // the report's categories = the union (a planned category
        // with zero real still appears; a real one without plan too)
        let mut cats: BTreeSet<String> = BTreeSet::new();
        cats.extend(plano.keys().cloned());
        cats.extend(real.keys().cloned());
        let mut categorias: Vec<J> = Vec::new();
        let mut total_plano = 0i64;
        let mut total_real = 0i64;
        for n in cats {
            let p = plano.get(&n).copied().unwrap_or(0);
            let r = real.get(&n).copied().unwrap_or(0);
            total_plano += p;
            total_real += r;
            categorias.push(json!({
                "categoria": n,
                "plano_eur": euros(p),
                "real_eur": euros(r),
                "resta_eur": euros(p - r),
            }));
        }
        // the credits: the current state of each contract + the
        // installments due THIS month (the due date in the month)
        let mut creditos: Vec<J> = Vec::new();
        let mut saldo_cred = 0i64;
        let mut prest_mes = 0i64;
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
                if let Some(v) = &venc {
                    if v.starts_with(mes) {
                        prest_mes += prest;
                    }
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
        Ok(json!({
            "mes": mes,
            "receitas_eur": euros(receitas),
            "despesas_eur": euros(despesas),
            "orcamento": {
                "plano_eur": euros(total_plano),
                "real_eur": euros(total_real),
                "resta_eur": euros(total_plano - total_real),
            },
            "categorias": categorias,
            "creditos": creditos,
            "saldo_creditos_eur": euros(saldo_cred),
            "prestacoes_mes_eur": euros(prest_mes),
        }))
    })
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
    let like = format!("{mes}%");
    let (linhas, contas): (i64, i64) = db.with_conn(|conn| -> Result<_> {
        let l: i64 = conn.query_row(
            "SELECT COUNT(*) FROM fin_transaction WHERE data LIKE ?1",
            params![like],
            |r| r.get(0),
        )?;
        let c: i64 = conn.query_row(
            "SELECT COUNT(DISTINCT conta) FROM fin_transaction WHERE data LIKE ?1",
            params![like],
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
        let v = credit_set(
            &db, "Credibom", Some("20261009123"), Some("auto"),
            992116, 15381, Some("8.3% TAN"), Some("2026-12-09"), Some("2033-12-09"),
            Some("2026-10-09"), Some(15381), Some(112),
        )
        .expect("credit 1");
        assert_eq!(v["criado"], true);
        assert_eq!(v["saldo_eur"], "9921.16");
        assert_eq!(v["extrato"]["comparacao"].is_null(), true, "sem anterior: {v}");
        // the next statement: the SAME contract (updated, not a 2nd
        // one) + the comparison with the previous snapshot
        let v = credit_set(
            &db, "Credibom", Some("20261009123"), Some("auto"),
            976623, 15381, Some("8.3% TAN"), Some("2026-11-09"), Some("2033-12-09"),
            Some("2026-11-09"), Some(15381), Some(154),
        )
        .expect("credit 2");
        assert_eq!(v["criado"], false, "o contrato ja existia: {v}");
        assert_eq!(v["extrato"]["comparacao"]["var_saldo_eur"], "154.93");
        assert_eq!(v["extrato"]["comparacao"]["saldo_anterior_eur"], "9921.16");
        // re-running the same statement (the model reads the pdf
        // again): the snapshot is an upsert (no duplicate)
        let _ = credit_set(
            &db, "Credibom", Some("20261009123"), None,
            976623, 15381, None, Some("2026-11-09"), None,
            Some("2026-11-09"), Some(15381), Some(154),
        )
        .expect("re-snapshot");
        let l = credit_list(&db).expect("list");
        assert_eq!(l["creditos"].as_array().unwrap().len(), 1, "{l}");
        assert_eq!(l["creditos"][0]["extratos"], 2);
        assert_eq!(l["saldo_total_eur"], "9766.23");
        assert_eq!(l["creditos"][0]["pago_ultimo_eur"], "153.81");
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
        credit_set(&db, "Credibom", Some("1"), None, 992116, 15381, None, Some("2026-03-09"), None, None, None, None).expect("cred");
        credit_set(&db, "Santander", Some("2"), None, 500000, 25000, None, Some("2026-04-15"), None, None, None, None).expect("cred2");
        let v = report(&db, "2026-03").expect("report");
        assert_eq!(v["mes"], "2026-03");
        assert_eq!(v["receitas_eur"], "2500.00");
        assert_eq!(v["despesas_eur"], "48.70");
        assert_eq!(v["orcamento"]["plano_eur"], "600.00");
        assert_eq!(v["orcamento"]["real_eur"], "48.70");
        assert_eq!(v["orcamento"]["resta_eur"], "551.30");
        // the categories = the union (planned without real, real
        // without plan — the uncategorized one appears under its name)
        let cats = v["categorias"].as_array().unwrap();
        assert_eq!(cats.len(), 3, "{cats:?}");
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
        assert!(credit_set(
            &db, "X", None, None, 100, 100, None, Some("09/12/2026"), None, None, None, None
        )
        .is_err());
        // several credits of the same bank = the contract disambiguates
        credit_set(&db, "Santander", Some("A"), None, 1000, 100, None, None, None, None, None, None).expect("c a");
        credit_set(&db, "Santander", Some("B"), None, 2000, 200, None, None, None, None, None, None).expect("c b");
        let e = credit_set(&db, "Santander", None, None, 100, 100, None, None, None, None, None, None)
            .expect_err("ambiguo");
        assert!(e.to_string().contains("contrato"), "{e}");
        // with the contract, the right one is updated (the saldo
        // moves; the other stays)
        let v = credit_set(&db, "Santander", Some("B"), None, 1900, 200, None, None, None, None, None, None)
            .expect("update b");
        assert_eq!(v["saldo_eur"], "19.00");
        let l = credit_list(&db).expect("list");
        assert_eq!(l["creditos"].as_array().unwrap().len(), 2);
        assert_eq!(l["saldo_total_eur"], "29.00");
    }
}
