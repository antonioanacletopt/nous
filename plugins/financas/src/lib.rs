//! The FINANCAS plugin (docs/plugins.md, step 4). The financial
//! domain: accounts, transactions, categories, rules, credits,
//! budgets, recurrente, report.
//!
//! The plugin receives the DB function pointers from the core (the
//! FFI shims: nous_db_query, nous_db_exec, nous_free_str) as
//! arguments to the call/tick fns. It uses them to run SQL.

use serde_json::{json, Value as J};

// 6.3: the bank statement's parser (moved from the core's src/stmt.rs).
// Pure (no I/O, no DB): the tests run on synthetic fixtures
mod stmt;
// 6.4: the Enable Banking sync (PSD2): the link (the JWT RS256, the
// approval's URL, the code -> the session) + the sync (the accounts,
// the transactions, the balances -> the tabular layer). Moved from
// the core's src/eb.rs (the financial domain)
mod eb;

// ------------------------------------------------------------------
// The DB access helpers. The function pointers are received from the
// core (the FFI shims). The plugin casts them back to the correct
// signatures and calls them
// ------------------------------------------------------------------

/// the DB query function's signature (the db-sqlite plugin's db_query).
/// `unsafe` because it dereferences raw pointers (the FFI's contract)
type DbQueryFn = unsafe extern "C" fn(
    db: *mut u8,
    sql: *const u8,
    sql_len: usize,
    params_json: *const u8,
    params_len: usize,
) -> *mut u8;

/// the DB exec function's signature (the db-sqlite plugin's db_exec)
type DbExecFn = unsafe extern "C" fn(
    db: *mut u8,
    sql: *const u8,
    sql_len: usize,
    params_json: *const u8,
    params_len: usize,
) -> i64;

/// the DB free function's signature (the db-sqlite plugin's db_free)
type DbFreeFn = unsafe extern "C" fn(p: *mut u8);

struct DbAccess {
    query: DbQueryFn,
    exec: DbExecFn,
    free: DbFreeFn,
    ptr: *mut u8,
}

impl DbAccess {
    fn new(
        query_fn: *mut u8,
        exec_fn: *mut u8,
        free_fn: *mut u8,
        ptr: *mut u8,
    ) -> Option<Self> {
        // 5.53 step 5: the DB is a PLUGIN (the one that provides the
        // 'db' contract), not the core. Its connection is static
        // inside the plugin, so the `ptr` arg is opaque/ignored —
        // the pointers existing is the signal that a DB is available
        if query_fn.is_null() || exec_fn.is_null() || free_fn.is_null() {
            return None;
        }
        // SAFETY: the function pointers are the DB plugin's exports
        // (the same rustc, the same ABI)
        let query = unsafe { std::mem::transmute::<*mut u8, DbQueryFn>(query_fn) };
        let exec = unsafe { std::mem::transmute::<*mut u8, DbExecFn>(exec_fn) };
        let free = unsafe { std::mem::transmute::<*mut u8, DbFreeFn>(free_fn) };
        Some(Self { query, exec, free, ptr })
    }

    fn query(&self, sql: &str, params: &J) -> anyhow::Result<Vec<J>> {
        let params_json = serde_json::to_string(params).unwrap_or_else(|_| "[]".to_string());
        // SAFETY: the function pointers are the DB plugin's exports (the
        // same rustc, the same ABI); the args are valid for the call
        let res = unsafe {
            (self.query)(
                self.ptr,
                sql.as_ptr(),
                sql.len(),
                params_json.as_ptr(),
                params_json.len(),
            )
        };
        if res.is_null() {
            return Err(anyhow::anyhow!("db query returned null"));
        }
        let text = unsafe {
            let len = *(res as *const usize);
            let real_data = std::slice::from_raw_parts(res.add(std::mem::size_of::<usize>()), len);
            let s = if real_data.last() == Some(&0) {
                &real_data[..real_data.len() - 1]
            } else {
                real_data
            };
            let t = String::from_utf8_lossy(s).to_string();
            (self.free)(res);
            t
        };
        if text.starts_with("error:") {
            return Err(anyhow::anyhow!("{}", text.trim_start_matches("error:").trim()));
        }
        let v: J = serde_json::from_str(&text).map_err(|e| anyhow::anyhow!("db query parse: {e}"))?;
        Ok(v.as_array().cloned().unwrap_or_default())
    }

    /// a write. Returns the rows affected (the FFI's i64; -1 on an
    /// error inside the DB plugin — the SQL's error is visible in the
    /// next query, and the ingest's insert is idempotent anyway)
    fn exec(&self, sql: &str, params: &J) -> i64 {
        let params_json = serde_json::to_string(params).unwrap_or_else(|_| "[]".to_string());
        // SAFETY: the function pointers are the DB plugin's exports (the
        // same rustc, the same ABI); the args are valid for the call
        unsafe {
            (self.exec)(
                self.ptr,
                sql.as_ptr(),
                sql.len(),
                params_json.as_ptr(),
                params_json.len(),
            )
        }
    }
}

// ------------------------------------------------------------------
// The financial functions
// ------------------------------------------------------------------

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
fn cents_of(eur: &str) -> Option<i64> {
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

fn find_or_create_account(
    db: &DbAccess,
    nome: &str,
    tipo: &str,
    iban: Option<&str>,
) -> anyhow::Result<String> {
    if let Some(ident) = iban.map(str::trim).filter(|s| !s.is_empty()) {
        let rows = db.query("SELECT id FROM fin_account WHERE iban = ?1", &json!([ident]))?;
        if let Some(id) = rows.first().and_then(|r| r.get("id")).and_then(|v| v.as_str()) {
            return Ok(id.to_string());
        }
    }
    let rows = db.query("SELECT id FROM fin_account WHERE lower(nome) = lower(?1)", &json!([nome]))?;
    if let Some(id) = rows.first().and_then(|r| r.get("id")).and_then(|v| v.as_str()) {
        return Ok(id.to_string());
    }
    let base = slug(nome);
    let base = if base.is_empty() { "conta".to_string() } else { base };
    let mut i = 1usize;
    loop {
        let id = if i == 1 { base.clone() } else { format!("{base}-{i}") };
        let rows = db.query("SELECT COUNT(*) as n FROM fin_account WHERE id = ?1", &json!([id]))?;
        let n = rows.first().and_then(|r| r.get("n")).and_then(|v| v.as_i64()).unwrap_or(1);
        if n == 0 {
            db.exec("INSERT INTO fin_account (id, nome, tipo, iban) VALUES (?1, ?2, ?3, ?4)", &json!([id, nome, tipo, iban.unwrap_or("")]));
            return Ok(id);
        }
        i += 1;
    }
}

fn find_or_create_category(db: &DbAccess, nome: &str, tipo: &str) -> anyhow::Result<String> {
    let rows = db.query("SELECT id FROM fin_category WHERE lower(nome) = lower(?1)", &json!([nome]))?;
    if let Some(id) = rows.first().and_then(|r| r.get("id")).and_then(|v| v.as_str()) {
        return Ok(id.to_string());
    }
    let base = slug(nome);
    let base = if base.is_empty() { "categoria".to_string() } else { base };
    let mut i = 1usize;
    loop {
        let id = if i == 1 { base.clone() } else { format!("{base}-{i}") };
        let rows = db.query("SELECT COUNT(*) as n FROM fin_category WHERE id = ?1", &json!([id]))?;
        let n = rows.first().and_then(|r| r.get("n")).and_then(|v| v.as_i64()).unwrap_or(1);
        if n == 0 {
            db.exec("INSERT INTO fin_category (id, nome, tipo) VALUES (?1, ?2, ?3)", &json!([id, nome, tipo]));
            return Ok(id);
        }
        i += 1;
    }
}

fn fin_add(
    db: &DbAccess,
    conta: &str,
    tipo: &str,
    data: &str,
    descricao: &str,
    montante_cents: i64,
    categoria: Option<&str>,
) -> anyhow::Result<J> {
    if conta.is_empty() || data.is_empty() || descricao.is_empty() {
        return Err(anyhow::anyhow!("missing conta, data, or descricao"));
    }
    let acc = find_or_create_account(db, conta, if tipo.is_empty() { "conta" } else { tipo }, None)?;
    let cat_id = match categoria {
        Some(c) if !c.trim().is_empty() => find_or_create_category(db, c.trim(), "despesa")?,
        _ => String::new(),
    };
    db.exec(
        "INSERT INTO fin_transaction (conta, data, descricao, montante, saldo, categoria, origem) VALUES (?1, ?2, ?3, ?4, NULL, ?5, 'manual')",
        &json!([acc, data, descricao, montante_cents, cat_id]),
    );
    Ok(json!({
        "ok": true,
        "conta": conta,
        "data": data,
        "descricao": descricao,
        "montante_eur": euros(montante_cents),
        "categoria": categoria.unwrap_or(""),
    }))
}

fn fin_list(
    db: &DbAccess,
    conta: Option<&str>,
    mes: Option<&str>,
    categoria: Option<&str>,
) -> anyhow::Result<J> {
    let mut sql = String::from("SELECT t.id, t.conta, a.nome as conta_nome, t.data, t.descricao, t.montante, t.saldo, c.nome as categoria_nome FROM fin_transaction t LEFT JOIN fin_account a ON a.id = t.conta LEFT JOIN fin_category c ON c.id = t.categoria WHERE 1=1");
    let mut params: Vec<J> = Vec::new();
    if let Some(c) = conta {
        sql.push_str(" AND a.nome = ?");
        params.push(J::String(c.to_string()));
    }
    if let Some(m) = mes {
        sql.push_str(" AND strftime('%Y-%m', t.data) = ?");
        params.push(J::String(m.to_string()));
    }
    if let Some(cat) = categoria {
        sql.push_str(" AND c.nome = ?");
        params.push(J::String(cat.to_string()));
    }
    sql.push_str(" ORDER BY t.data DESC, t.id DESC LIMIT 500");
    let rows = db.query(&sql, &J::Array(params))?;
    let total: i64 = rows.iter().filter_map(|r| r.get("montante").and_then(|v| v.as_i64())).sum();
    Ok(json!({
        "linhas": rows,
        "total_eur": euros(total),
        "contagem": rows.len(),
    }))
}

fn fin_accounts(db: &DbAccess) -> anyhow::Result<J> {
    let rows = db.query("SELECT id, nome, tipo, iban FROM fin_account ORDER BY nome", &json!([]))?;
    Ok(J::Array(rows))
}

fn fin_categories(db: &DbAccess) -> anyhow::Result<J> {
    let rows = db.query("SELECT id, nome, tipo, mes_seguinte_dia FROM fin_category ORDER BY nome", &json!([]))?;
    Ok(J::Array(rows))
}

fn fin_set_category(
    db: &DbAccess,
    ids: &[i64],
    categoria: &str,
    tipo: &str,
) -> anyhow::Result<J> {
    let cat_id = find_or_create_category(db, categoria, tipo)?;
    for id in ids {
        db.exec("UPDATE fin_transaction SET categoria = ?1 WHERE id = ?2", &json!([cat_id, id]));
    }
    Ok(json!({ "ok": true, "categoria": categoria, "linhas": ids.len() }))
}

fn fin_rule_add(
    db: &DbAccess,
    conta: Option<&str>,
    padrao: &str,
    categoria: &str,
) -> anyhow::Result<J> {
    let cat_id = find_or_create_category(db, categoria, "despesa")?;
    let acc_id: Option<String> = match conta {
        Some(c) => {
            let rows = db.query("SELECT id FROM fin_account WHERE lower(nome) = lower(?1)", &json!([c]))?;
            rows.first().and_then(|r| r.get("id")).and_then(|v| v.as_str()).map(|s| s.to_string())
        }
        None => None,
    };
    db.exec(
        "INSERT INTO fin_rule (conta, padrao, categoria) VALUES (?1, ?2, ?3)",
        &json!([acc_id.unwrap_or_default(), padrao, cat_id]),
    );
    Ok(json!({ "ok": true, "padrao": padrao, "categoria": categoria }))
}

fn valid_mes(s: &str) -> bool {
    if s.len() != 7 || s.as_bytes().get(4) != Some(&b'-') {
        return false;
    }
    match (s[..4].parse::<i32>(), s[5..].parse::<i32>()) {
        (Ok(y), Ok(m)) => (1900..=2100).contains(&y) && (1..=12).contains(&m),
        _ => false,
    }
}

// 5.54: a category's month rule (the effective month). The core's
// fin_category_set moved to the plugin (the financial domain lives
// here). `mes_seguinte_dia` is the day (1-31) from which a movement
// counts for the NEXT month (the salary that arrives at the end of
// the month counts for the next one); absent = remove the rule (the
// calendar month). The database's trigger recomputes the existing
// movements' month
fn fin_category_set(
    db: &DbAccess,
    categoria: &str,
    mes_seguinte_dia: Option<i64>,
) -> anyhow::Result<J> {
    if let Some(d) = mes_seguinte_dia {
        if !(1..=31).contains(&d) {
            return Err(anyhow::anyhow!("dia invalido: {d} (1 a 31)"));
        }
    }
    if categoria.trim().is_empty() {
        return Err(anyhow::anyhow!("categoria vazia"));
    }
    // the category must exist (the UPDATE is a no-op on a missing one;
    // the error is the same the core gave)
    let rows = db.query(
        "SELECT id FROM fin_category WHERE lower(nome) = lower(?1) OR id = ?1",
        &json!([categoria.trim()]),
    )?;
    if rows.is_empty() {
        return Err(anyhow::anyhow!("categoria nao encontrada: {categoria}"));
    }
    db.exec(
        "UPDATE fin_category SET mes_seguinte_dia = ?2 WHERE lower(nome) = lower(?1) OR id = ?1",
        &json!([categoria.trim(), mes_seguinte_dia]),
    );
    Ok(json!({ "ok": true, "categoria": categoria, "mes_seguinte_dia": mes_seguinte_dia }))
}

fn valid_iso_date(s: &str) -> bool {
    if s.len() != 10 {
        return false;
    }
    let y: i32 = match s[..4].parse() { Ok(y) => y, Err(_) => return false };
    let m: i32 = match s[5..7].parse() { Ok(m) => m, Err(_) => return false };
    let d: i32 = match s[8..10].parse() { Ok(d) => d, Err(_) => return false };
    (1900..=2100).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d)
}

/// the fin_credit_set's arguments (the clippy's too-many-args: 12
/// params -> one struct; the dispatch builds it from the JSON args)
struct CreditSetArgs {
    instituicao: String,
    contrato: Option<String>,
    produto: Option<String>,
    saldo_cents: i64,
    prestacao_cents: i64,
    taxa: Option<String>,
    vencimento: Option<String>,
    fim_contrato: Option<String>,
    data_extrato: Option<String>,
    pago_cents: Option<i64>,
    amortizado_cents: Option<i64>,
}

fn fin_credit_set(db: &DbAccess, a: &CreditSetArgs) -> anyhow::Result<J> {
    let instituicao = a.instituicao.trim();
    let (contrato, produto, taxa, vencimento, fim_contrato, data_extrato) = (
        a.contrato.as_deref(),
        a.produto.as_deref(),
        a.taxa.as_deref(),
        a.vencimento.as_deref(),
        a.fim_contrato.as_deref(),
        a.data_extrato.as_deref(),
    );
    let (saldo_cents, prestacao_cents, pago_cents, amortizado_cents) = (
        a.saldo_cents,
        a.prestacao_cents,
        a.pago_cents,
        a.amortizado_cents,
    );
    if instituicao.is_empty() {
        return Err(anyhow::anyhow!("instituicao vazia"));
    }
    for (nome, d) in [("vencimento", vencimento), ("fim_contrato", fim_contrato), ("data_extrato", data_extrato)] {
        if let Some(d) = d {
            if !valid_iso_date(d) {
                return Err(anyhow::anyhow!("data invalida em {nome}: {d} (usa YYYY-MM-DD)"));
            }
        }
    }
    let c = contrato.map(str::trim).filter(|x| !x.is_empty());
    let (id, criado): (String, bool) = if let Some(c) = c {
        let rows = db.query("SELECT id FROM fin_credit WHERE lower(instituicao) = lower(?1) AND contrato = ?2", &json!([instituicao, c]))?;
        match rows.first().and_then(|r| r.get("id")).and_then(|v| v.as_str()) {
            Some(id) => (id.to_string(), false),
            None => {
                let base = slug(instituicao);
                let base = if base.is_empty() { "credito".to_string() } else { base };
                let id = format!("{base}-{}", slug(c));
                db.exec("INSERT INTO fin_credit (id, instituicao, contrato, produto, saldo, prestacao, taxa, vencimento, fim_contrato) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)", &json!([id, instituicao, c, produto, saldo_cents, prestacao_cents, taxa, vencimento, fim_contrato]));
                (id, true)
            }
        }
    } else {
        let rows = db.query("SELECT id FROM fin_credit WHERE lower(instituicao) = lower(?1)", &json!([instituicao]))?;
        match rows.len() {
            0 => {
                let base = slug(instituicao);
                let base = if base.is_empty() { "credito".to_string() } else { base };
                db.exec("INSERT INTO fin_credit (id, instituicao, contrato, produto, saldo, prestacao, taxa, vencimento, fim_contrato) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)", &json!([base, instituicao, c, produto, saldo_cents, prestacao_cents, taxa, vencimento, fim_contrato]));
                (base, true)
            }
            1 => {
                let id = rows[0].get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                (id, false)
            }
            n => return Err(anyhow::anyhow!("{n} creditos com a instituicao '{instituicao}': passa o numero do contrato")),
        }
    };
    db.exec("UPDATE fin_credit SET produto = COALESCE(?2, produto), contrato = COALESCE(?3, contrato), saldo = ?4, prestacao = ?5, taxa = COALESCE(?6, taxa), vencimento = COALESCE(?7, vencimento), fim_contrato = COALESCE(?8, fim_contrato) WHERE id = ?1", &json!([id, produto, c, saldo_cents, prestacao_cents, taxa, vencimento, fim_contrato]));
    let mut extrato: Option<J> = None;
    if let Some(d) = data_extrato {
        let prev_rows = db.query("SELECT data, saldo FROM fin_credit_stmt WHERE credit = ?1 AND data < ?2 ORDER BY data DESC LIMIT 1", &json!([id, d]))?;
        db.exec("INSERT INTO fin_credit_stmt (credit, data, saldo, pago, amortizado) VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(credit, data) DO UPDATE SET saldo = excluded.saldo, pago = excluded.pago, amortizado = excluded.amortizado", &json!([id, d, saldo_cents, pago_cents, amortizado_cents]));
        let mut j = json!({ "data": d, "saldo_eur": euros(saldo_cents), "pago_eur": pago_cents.map(euros), "amortizado_eur": amortizado_cents.map(euros) });
        if let Some(prev) = prev_rows.first() {
            let pd = prev.get("data").and_then(|v| v.as_str()).unwrap_or("");
            let ps = prev.get("saldo").and_then(|v| v.as_i64()).unwrap_or(0);
            j["comparacao"] = json!({ "data_anterior": pd, "saldo_anterior_eur": euros(ps), "var_saldo_eur": euros(ps - saldo_cents) });
        }
        extrato = Some(j);
    }
    Ok(json!({ "ok": true, "credit": id, "instituicao": instituicao, "criado": criado, "saldo_eur": euros(saldo_cents), "prestacao_eur": euros(prestacao_cents), "extrato": extrato }))
}

fn fin_credit_list(db: &DbAccess) -> anyhow::Result<J> {
    let rows = db.query("SELECT c.id, c.instituicao, c.contrato, c.produto, c.saldo, c.prestacao, c.taxa, c.vencimento, c.fim_contrato, s.data, s.pago, (SELECT COUNT(*) FROM fin_credit_stmt t WHERE t.credit = c.id) as extratos FROM fin_credit c LEFT JOIN fin_credit_stmt s ON s.credit = c.id AND s.data = (SELECT MAX(data) FROM fin_credit_stmt t WHERE t.credit = c.id) ORDER BY c.instituicao", &json!([]))?;
    let out: Vec<J> = rows.iter().map(|r| {
        json!({
            "id": r.get("id").cloned().unwrap_or_default(),
            "instituicao": r.get("instituicao").cloned().unwrap_or_default(),
            "contrato": r.get("contrato").cloned().unwrap_or_default(),
            "produto": r.get("produto").cloned().unwrap_or_default(),
            "saldo_eur": euros(r.get("saldo").and_then(|v| v.as_i64()).unwrap_or(0)),
            "prestacao_eur": euros(r.get("prestacao").and_then(|v| v.as_i64()).unwrap_or(0)),
            "taxa": r.get("taxa").cloned().unwrap_or_default(),
            "vencimento": r.get("vencimento").cloned().unwrap_or_default(),
            "fim_contrato": r.get("fim_contrato").cloned().unwrap_or_default(),
            "ultimo_extrato": r.get("data").cloned().unwrap_or_default(),
            "pago_ultimo_eur": r.get("pago").and_then(|v| v.as_i64()).map(euros),
            "extratos": r.get("extratos").and_then(|v| v.as_i64()).unwrap_or(0),
        })
    }).collect();
    let total_rows = db.query("SELECT COALESCE(SUM(saldo), 0) as total FROM fin_credit", &json!([]))?;
    let total = total_rows.first().and_then(|r| r.get("total")).and_then(|v| v.as_i64()).unwrap_or(0);
    Ok(json!({ "creditos": out, "saldo_total_eur": euros(total) }))
}

// ------------------------------------------------------------------
// 6.2: the month's REPORT (the core's report/report_page/summary
// moved to the plugin — the financial domain). The code computes
// (deterministic, never the model): plan vs real per category, the
// incomes, the expenses, the transito, the credits. The core's
// pages.rs (the source 'fin.report') and the http.rs (the summary)
// call the plugin's fin_report_data / fin_summary tools
// ------------------------------------------------------------------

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

/// 5.21: "follows the real" (the utility bills that vary): the
/// average of the up-to-3 months BEFORE `mes` with spending in the
/// category. Deterministic, testable
fn follow_real(db: &DbAccess, mes: &str, cat_id: &str) -> i64 {
    let rows = match db.query(
        "SELECT mes, SUM(-montante) as v FROM fin_transaction
         WHERE categoria = ?1 AND montante < 0 AND mes < ?2
         GROUP BY mes ORDER BY 1 DESC LIMIT 3",
        &json!([cat_id, mes]),
    ) {
        Ok(r) => r,
        Err(_) => return 0,
    };
    if rows.is_empty() {
        return 0;
    }
    let sum: i64 = rows.iter().filter_map(|r| r.get("v").and_then(|v| v.as_i64())).sum();
    (sum / rows.len() as i64).max(0)
}

/// 5.21: the month's PLAN of a category (the code decides; the order
/// is the spec: 1. the explicit fin_budget row; 2. the sum of the
/// ACTIVE contracted values; 3. a contracted value that "follows the
/// real" = the average of the up-to-3 months BEFORE `mes`)
fn plan_for(db: &DbAccess, mes: &str, cat_id: &str) -> i64 {
    // 1. the explicit budget row wins
    if let Ok(rows) = db.query(
        "SELECT valor FROM fin_budget WHERE mes = ?1 AND categoria = ?2",
        &json!([mes, cat_id]),
    ) {
        if let Some(v) = rows.first().and_then(|r| r.get("valor")).and_then(|v| v.as_i64()) {
            return v;
        }
    }
    // 2. the contracted values (desde <= mes <= ate/open)
    let mut total = 0i64;
    let mut found = false;
    if let Ok(rows) = db.query(
        "SELECT valor FROM fin_recorrente
         WHERE categoria = ?1 AND desde <= ?2 AND (ate IS NULL OR ate >= ?2)",
        &json!([cat_id, mes]),
    ) {
        for r in rows {
            found = true;
            match r.get("valor").and_then(|v| v.as_i64()) {
                Some(v) => total += v,
                None => total += follow_real(db, mes, cat_id),
            }
        }
    }
    if found { total } else { 0 }
}

/// the net of a list of movements (their montante_eur), in cents
fn movs_total(movs: &[J]) -> i64 {
    movs.iter()
        .filter_map(|m| m["montante_eur"].as_str().and_then(cents_of))
        .sum()
}

/// 5.17e: the month's REPORT (the CODE computes; the model only asks
/// for it): plan vs real per category, the incomes, the expenses,
/// the credits. The TRANSITO categories are excluded from the
/// incomes/expenses (the principal cancels out, only the fee
/// remains) and appear in their own section
fn fin_report(db: &DbAccess, mes: &str) -> anyhow::Result<J> {
    if !valid_mes(mes) {
        return Err(anyhow::anyhow!("mes invalido: {mes} (usa YYYY-MM)"));
    }
    let em = mes.to_string();
    // the TRANSITO categories
    let transito: Vec<String> = db.query("SELECT id FROM fin_category WHERE tipo = 'transito'", &json!([]))?
        .into_iter().filter_map(|r| r.get("id").and_then(|v| v.as_str()).map(String::from)).collect();
    let is_transito = |k: &str| transito.iter().any(|t| t == k);
    // the name + tipo of every category
    let cat_rows = db.query("SELECT id, nome, tipo FROM fin_category", &json!([]))?;
    let mut cat_nome: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    let mut cat_tipo: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
    for r in &cat_rows {
        if let (Some(id), Some(nome), Some(tipo)) = (
            r.get("id").and_then(|v| v.as_str()),
            r.get("nome").and_then(|v| v.as_str()),
            r.get("tipo").and_then(|v| v.as_str()),
        ) {
            cat_nome.insert(id.to_string(), nome.to_string());
            cat_tipo.insert(id.to_string(), tipo.to_string());
        }
    }
    let nome_de = |k: &str| -> String {
        if k == "(sem)" { "(sem categoria)".to_string() } else { cat_nome.get(k).cloned().unwrap_or_else(|| k.to_string()) }
    };
    // the incomes/expenses of the month (the transito's principal is
    // excluded; an unclassified credit is not income)
    let rev_desp = db.query(
        "SELECT COALESCE(SUM(CASE WHEN t.montante > 0 AND t.categoria IN (SELECT id FROM fin_category WHERE tipo = 'receita') THEN t.montante END), 0) as receitas,
                COALESCE(SUM(CASE WHEN t.montante < 0 THEN -t.montante END), 0) as despesas
         FROM fin_transaction t
         WHERE t.mes = ?1 AND (t.categoria IS NULL OR t.categoria NOT IN (SELECT id FROM fin_category WHERE tipo = 'transito'))",
        &json!([em]),
    )?;
    let receitas = rev_desp.first().and_then(|r| r.get("receitas")).and_then(|v| v.as_i64()).unwrap_or(0);
    let despesas = rev_desp.first().and_then(|r| r.get("despesas")).and_then(|v| v.as_i64()).unwrap_or(0);
    // the real spending of the month, per category
    let real_rows = db.query(
        "SELECT t.categoria,
                COALESCE(SUM(CASE WHEN t.montante < 0 THEN -t.montante ELSE 0 END), 0) as out,
                COALESCE(SUM(CASE WHEN t.montante > 0 THEN t.montante ELSE 0 END), 0) as inn
         FROM fin_transaction t WHERE t.mes = ?1 GROUP BY t.categoria",
        &json!([em]),
    )?;
    let mut real: std::collections::BTreeMap<String, i64> = std::collections::BTreeMap::new();
    let mut real_tr: std::collections::BTreeMap<String, i64> = std::collections::BTreeMap::new();
    for r in &real_rows {
        let k = r.get("categoria").and_then(|v| v.as_str()).unwrap_or("(sem)").to_string();
        let out = r.get("out").and_then(|v| v.as_i64()).unwrap_or(0);
        let inn = r.get("inn").and_then(|v| v.as_i64()).unwrap_or(0);
        if k != "(sem)" && is_transito(&k) {
            real_tr.insert(k, out);
        } else if cat_tipo.get(&k).map(String::as_str) == Some("receita") {
            real.insert(k, inn);
        } else {
            real.insert(k, out);
        }
    }
    // the plan of the month
    let mut plano: std::collections::BTreeMap<String, i64> = std::collections::BTreeMap::new();
    for id in cat_nome.keys() {
        if is_transito(id) { continue; }
        let p = plan_for(db, mes, id);
        if p > 0 { plano.insert(id.clone(), p); }
    }
    // the report's categories = the union
    let mut cats: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    cats.extend(plano.keys().cloned());
    cats.extend(real.keys().cloned());
    // the month's movements of one category
    let movs = |cat: Option<&str>| -> Vec<J> {
        let (sql, params) = match cat {
            Some(c) => (
                "SELECT t.id, t.data, t.descricao, t.montante, COALESCE(a.nome, t.conta) as conta
                 FROM fin_transaction t LEFT JOIN fin_account a ON a.id = t.conta
                 WHERE t.mes = ?1 AND t.categoria = ?2 ORDER BY t.data, t.id",
                json!([em, c]),
            ),
            None => (
                "SELECT t.id, t.data, t.descricao, t.montante, COALESCE(a.nome, t.conta) as conta
                 FROM fin_transaction t LEFT JOIN fin_account a ON a.id = t.conta
                 WHERE t.mes = ?1 AND t.categoria IS NULL ORDER BY t.data, t.id",
                json!([em]),
            ),
        };
        match db.query(sql, &params) {
            Ok(rows) => rows.into_iter().map(|r| json!({
                "id": r.get("id").cloned().unwrap_or_default(),
                "data": r.get("data").cloned().unwrap_or_default(),
                "descricao": r.get("descricao").cloned().unwrap_or_default(),
                "montante_eur": euros(r.get("montante").and_then(|v| v.as_i64()).unwrap_or(0)),
                "conta": r.get("conta").cloned().unwrap_or_default(),
            })).collect(),
            Err(_) => Vec::new(),
        }
    };
    let mut categorias: Vec<J> = Vec::new();
    let mut total_plano = 0i64;
    let mut total_real = 0i64;
    for k in &cats {
        let p = plano.get(k).copied().unwrap_or(0);
        let r = real.get(k).copied().unwrap_or(0);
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
    // the transito's section
    let mut transito_rows: Vec<J> = Vec::new();
    {
        let in_rows = db.query(
            "SELECT t.categoria, COALESCE(SUM(t.montante), 0) as v
             FROM fin_transaction t
             WHERE t.mes = ?1 AND t.montante > 0 AND t.categoria IN (SELECT id FROM fin_category WHERE tipo = 'transito')
             GROUP BY t.categoria",
            &json!([em]),
        ).unwrap_or_default();
        let mut in_tr: std::collections::BTreeMap<String, i64> = std::collections::BTreeMap::new();
        for r in &in_rows {
            if let (Some(k), Some(v)) = (r.get("categoria").and_then(|v| v.as_str()), r.get("v").and_then(|v| v.as_i64())) {
                in_tr.insert(k.to_string(), v);
            }
        }
        let mut keys: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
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
    // the credits
    let mut creditos: Vec<J> = Vec::new();
    let mut saldo_cred = 0i64;
    let mut prest_mes = 0i64;
    let mut prest_total = 0i64;
    let credit_rows = db.query("SELECT instituicao, contrato, produto, saldo, prestacao, taxa, vencimento, fim_contrato FROM fin_credit ORDER BY instituicao, id", &json!([])).unwrap_or_default();
    for r in &credit_rows {
        let inst = r.get("instituicao").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let contrato = r.get("contrato").and_then(|v| v.as_str());
        let produto = r.get("produto").and_then(|v| v.as_str());
        let saldo = r.get("saldo").and_then(|v| v.as_i64()).unwrap_or(0);
        let prest = r.get("prestacao").and_then(|v| v.as_i64()).unwrap_or(0);
        let taxa = r.get("taxa").and_then(|v| v.as_str());
        let venc = r.get("vencimento").and_then(|v| v.as_str());
        let fim = r.get("fim_contrato").and_then(|v| v.as_str());
        saldo_cred += saldo;
        prest_total += prest;
        if installment_due(venc, fim, mes) { prest_mes += prest; }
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
    // the months the page's dropbox offers
    let meses_v: Vec<String> = {
        let rows = db.query("SELECT DISTINCT mes FROM fin_transaction ORDER BY 1 DESC LIMIT 12", &json!([])).unwrap_or_default();
        let mut v: Vec<String> = rows.into_iter().filter_map(|r| r.get("mes").and_then(|v| v.as_str()).map(String::from)).collect();
        if !v.iter().any(|m| m == mes) { v.insert(0, mes.to_string()); }
        v
    };
    // the accounts (no opening balance — imported transactions alone
    // do not establish one)
    let contas_v: Vec<J> = {
        let rows = db.query(
            "SELECT a.id, a.nome, a.tipo FROM fin_account a
             WHERE EXISTS (SELECT 1 FROM fin_transaction t WHERE t.conta = a.id)
             ORDER BY a.tipo, a.nome",
            &json!([]),
        ).unwrap_or_default();
        rows.into_iter().map(|r| json!({
            "id": r.get("id").cloned().unwrap_or_default(),
            "nome": r.get("nome").cloned().unwrap_or_default(),
            "tipo": r.get("tipo").cloned().unwrap_or_default(),
            "final_eur": null,
            "anterior_eur": null,
        })).collect()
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
}

/// 5.38: the months WITH data (distinct, newest first, at most 12,
/// only up to `now`)
fn data_months(db: &DbAccess, now: &str) -> Vec<String> {
    db.query("SELECT DISTINCT mes FROM fin_transaction WHERE mes <= ?1 ORDER BY 1 DESC LIMIT 12", &json!([now]))
        .unwrap_or_default()
        .into_iter().filter_map(|r| r.get("mes").and_then(|v| v.as_str()).map(String::from))
        .collect()
}

/// 5.38: the sheet the page opens on
fn default_month(mes: &str, now: &str, data: &[String]) -> String {
    if mes == now || data.iter().any(|d| d == mes) { mes.to_string() } else { now.to_string() }
}

/// 5.38: every month from the oldest with data up to `now` (gaps
/// included, newest first, at most 12); no data = just `now`
fn month_range(db: &DbAccess, now: &str) -> Vec<String> {
    let data = data_months(db, now);
    let Some(oldest) = data.last() else { return vec![now.to_string()]; };
    let ym = |s: &str| -> (i32, u32) {
        s.split_once('-').and_then(|(y, m)| Some((y.parse().ok()?, m.parse().ok()?))).unwrap_or((0, 0))
    };
    let (mut y, mut m) = ym(oldest);
    let (ny, nm) = ym(now);
    let mut v = Vec::new();
    while y < ny || (y == ny && m <= nm) {
        v.push(format!("{y:04}-{m:02}"));
        m += 1;
        if m > 12 { m = 1; y += 1; }
    }
    if v.len() > 12 { v.drain(..v.len() - 12); }
    v.reverse();
    v
}

/// 5.38: the financial report page's DATA — the template presents it
/// and never computes money. `meses` = one report per month (newest
/// first); `mes_aberto` = the sheet the page opens on; the credits
/// are the contracts' current state (the same in every month)
fn fin_report_data(db: &DbAccess, mes: &str, now: &str) -> anyhow::Result<J> {
    if !valid_mes(mes) {
        return Err(anyhow::anyhow!("mes invalido: {mes} (usa YYYY-MM)"));
    }
    let data = data_months(db, now);
    let aberto = default_month(mes, now, &data);
    let mut meses = Vec::new();
    for m in month_range(db, now) {
        meses.push(fin_report(db, &m)?);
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
/// totals, the budget's margin, the credits' position, how much the
/// month moved
fn fin_summary(db: &DbAccess, mes: Option<&str>) -> anyhow::Result<J> {
    let mes = match mes {
        Some(m) => {
            if !valid_mes(m) { return Err(anyhow::anyhow!("mes invalido: {m} (usa YYYY-MM)")); }
            m.to_string()
        }
        None => chrono::Local::now().format("%Y-%m").to_string(),
    };
    let rep = fin_report(db, &mes)?;
    let l: i64 = db.query("SELECT COUNT(*) as n FROM fin_transaction WHERE mes = ?1", &json!([mes]))
        .unwrap_or_default().first().and_then(|r| r.get("n")).and_then(|v| v.as_i64()).unwrap_or(0);
    let c: i64 = db.query("SELECT COUNT(DISTINCT conta) as n FROM fin_transaction WHERE mes = ?1", &json!([mes]))
        .unwrap_or_default().first().and_then(|r| r.get("n")).and_then(|v| v.as_i64()).unwrap_or(0);
    let hoje = chrono::Local::now().format("%Y-%m-%d").to_string();
    let prox = db.query("SELECT vencimento FROM fin_credit WHERE vencimento IS NOT NULL AND vencimento >= ?1 ORDER BY vencimento LIMIT 1", &json!([hoje]))
        .unwrap_or_default().first().and_then(|r| r.get("vencimento")).and_then(|v| v.as_str()).map(String::from);
    Ok(json!({
        "mes": mes,
        "receitas_eur": rep["receitas_eur"],
        "despesas_eur": rep["despesas_eur"],
        "orcamento": rep["orcamento"],
        "saldo_creditos_eur": rep["saldo_creditos_eur"],
        "creditos_n": rep["creditos"].as_array().map(|a| a.len()).unwrap_or(0),
        "proximo_vencimento": prox,
        "linhas_mes": l,
        "contas_mes": c,
    }))
}

fn fin_budget_set(db: &DbAccess, mes: &str, categoria: &str, valor_cents: i64) -> anyhow::Result<J> {
    if !valid_mes(mes) {
        return Err(anyhow::anyhow!("mes invalido: {mes} (usa YYYY-MM)"));
    }
    let categoria = categoria.trim();
    if categoria.is_empty() {
        return Err(anyhow::anyhow!("categoria vazia"));
    }
    if valor_cents < 0 {
        return Err(anyhow::anyhow!("valor negativo: {valor_cents}"));
    }
    let cat = find_or_create_category(db, categoria, "despesa")?;
    db.exec("INSERT INTO fin_budget (mes, categoria, valor) VALUES (?1, ?2, ?3) ON CONFLICT(mes, categoria) DO UPDATE SET valor = excluded.valor", &json!([mes, cat, valor_cents]));
    Ok(json!({ "ok": true, "mes": mes, "categoria": categoria, "valor_eur": euros(valor_cents) }))
}

fn fin_recorrente_set(
    db: &DbAccess,
    nome: &str,
    categoria: &str,
    valor_cents: Option<i64>,
    desde: &str,
    ate: Option<&str>,
    nota: Option<&str>,
) -> anyhow::Result<J> {
    let nome = nome.trim();
    let categoria = categoria.trim();
    if nome.is_empty() || categoria.is_empty() {
        return Err(anyhow::anyhow!("nome e categoria sao obrigatorios"));
    }
    if !valid_mes(desde) {
        return Err(anyhow::anyhow!("desde invalido: {desde} (usa YYYY-MM)"));
    }
    if let Some(a) = ate {
        if !valid_mes(a) {
            return Err(anyhow::anyhow!("ate invalido: {a} (usa YYYY-MM)"));
        }
        if a < desde {
            return Err(anyhow::anyhow!("ate antes de desde: {a} < {desde}"));
        }
    }
    if let Some(v) = valor_cents {
        if v < 0 {
            return Err(anyhow::anyhow!("valor negativo: {v}"));
        }
    }
    let ate = ate.map(str::trim).filter(|s| !s.is_empty());
    let resumo = match (valor_cents, &ate) {
        (Some(v), _) => format!("{v} cents desde {desde}{}", ate.map(|a| format!(" ate {a}")).unwrap_or_default()),
        (None, _) => format!("segue o real desde {desde}{}", ate.map(|a| format!(" ate {a}")).unwrap_or_default()),
    };
    let cat = find_or_create_category(db, categoria, "despesa")?;
    let id = slug(&format!("{cat} {nome} {desde}"));
    db.exec("INSERT INTO fin_recorrente (id, nome, categoria, valor, desde, ate, nota) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT(id) DO UPDATE SET nome = excluded.nome, categoria = excluded.categoria, valor = excluded.valor, ate = excluded.ate, nota = excluded.nota", &json!([id, nome, cat, valor_cents, desde, ate, nota]));
    Ok(json!({ "ok": true, "id": id, "resumo": resumo }))
}

// ------------------------------------------------------------------
// 6.3: the STATEMENT'S INGEST (the core's fin::ingest moved to the
// plugin — the financial domain). The code recognizes the lines
// (the stmt parser, on the pdf-extract's text) + the idempotent
// insert (the UNIQUE never duplicates) + the auto-classification
// (the learned rules). The answer says what arrived and what is
// still WITHOUT a category (the model's part)
// ------------------------------------------------------------------

/// the PURE core of the learned rules (testable): the longest
/// pattern that the description contains wins (specificity)
fn pick_rule(descricao: &str, rules: &[(String, String)]) -> Option<String> {
    let low = descricao.to_lowercase();
    rules
        .iter()
        .find(|(p, _)| !p.is_empty() && low.contains(&p.to_lowercase()))
        .map(|(_, c)| c.clone())
}

/// the learned rules of an account (the longest pattern first: the
/// specificity wins)
fn match_rule(db: &DbAccess, conta_id: &str, descricao: &str) -> anyhow::Result<Option<String>> {
    let rows = db.query(
        "SELECT padrao, categoria FROM fin_rule
         WHERE conta IS NULL OR conta = ?1
         ORDER BY length(padrao) DESC",
        &json!([conta_id]),
    )?;
    let rules: Vec<(String, String)> = rows
        .into_iter()
        .filter_map(|r| {
            Some((
                r.get("padrao")?.as_str()?.to_string(),
                r.get("categoria")?.as_str()?.to_string(),
            ))
        })
        .collect();
    Ok(pick_rule(descricao, &rules))
}

/// 6.3: imports a statement (a PDF): the parse (code) + the
/// idempotent insert + the auto-classification. The tool's door
/// (the core's tool_fin_ingest) passes the .pdf's PATH; the plugin
/// reads it (the file is on the user's disk, not the core's data
/// dir — the path is absolute or was joined with the cwd by the
/// core)
fn fin_ingest(
    db: &DbAccess,
    path: &str,
    conta: &str,
    tipo: &str,
    iban: Option<&str>,
) -> anyhow::Result<J> {
    if tipo != "conta" && tipo != "cartao" {
        return Err(anyhow::anyhow!("tipo invalido: {tipo} (usa 'conta' ou 'cartao')"));
    }
    // 5.17 (500 fix): pdf-extract can PANIC on unusual PDFs instead of
    // returning an error (the legacy StandardEncoding). The panic is
    // caught and turned into a readable error: the tool reports it,
    // the model tells the user, the ask survives
    let pages = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        pdf_extract::extract_text_by_pages(path)
    })) {
        Ok(r) => r.map_err(|e| anyhow::anyhow!("nao consegui ler o pdf ({path}): {e}"))?,
        Err(_) => {
            return Err(anyhow::anyhow!(
                "nao consegui ler o pdf ({path}): o formato deste ficheiro e invulgar e o leitor falhou \
sem recuperar — converte para um PDF normal e tenta de novo"
            ))
        }
    };
    let parsed = stmt::parse(&pages);
    if parsed.rows.is_empty() {
        return Err(anyhow::anyhow!(
            "nenhuma linha reconhecida no pdf ({} pagina(s)) — le o texto com read_pdf e regista as linhas com fin_add",
            pages.len()
        ));
    }
    let origem = path.to_string();
    let mut novo = 0usize;
    let mut dup = 0usize;
    let mut sem_cat: Vec<J> = Vec::new();
    let acc = find_or_create_account(db, conta, tipo, iban)?;
    for row in &parsed.rows {
        let cat = match_rule(db, &acc, &row.descricao)?;
        let r = db.exec(
            "INSERT OR IGNORE INTO fin_transaction
             (conta, data, descricao, montante, saldo, categoria, origem)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            &json!([acc, row.data, row.descricao, row.montante, row.saldo, cat, origem]),
        );
        // the affected rows: the insert (1) or the duplicate (0)
        if r == 1 {
            novo += 1;
            if cat.is_none() {
                // the new row's id (the model's door: fin_set_category)
                let id_rows = db.query("SELECT last_insert_rowid() as id", &json!([]))?;
                let id = id_rows
                    .first()
                    .and_then(|r| r.get("id"))
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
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
        "categorias": json!({"categorias": categories_rows(db)?}),
    }))
}

/// the categories' names (the model knows what exists before
/// creating) — the shape of the core's fin::categories
fn categories_rows(db: &DbAccess) -> anyhow::Result<Vec<J>> {
    let rows = db.query("SELECT nome, tipo FROM fin_category ORDER BY nome", &json!([]))?;
    let v = rows
        .into_iter()
        .map(|r| {
            json!({
                "nome": r.get("nome").cloned().unwrap_or_default(),
                "tipo": r.get("tipo").cloned().unwrap_or_default(),
            })
        })
        .collect();
    Ok(v)
}

// ------------------------------------------------------------------
// The vtable
// ------------------------------------------------------------------

#[repr(C)]
struct PluginVtable {
    name: extern "C" fn() -> *const u8,
    tools_count: extern "C" fn() -> usize,
    tool_name: extern "C" fn(i: usize) -> *const u8,
    tool_description: extern "C" fn(i: usize) -> *const u8,
    tool_parameters: extern "C" fn(i: usize) -> *const u8,
    tool_read_only: extern "C" fn(i: usize) -> bool,
    call: extern "C" fn(
        name: *const u8,
        name_len: usize,
        args_json: *const u8,
        args_len: usize,
        data_dir: *const u8,
        data_dir_len: usize,
        db_query_fn: *mut u8,
        db_exec_fn: *mut u8,
        db_free_fn: *mut u8,
        db_ptr: *mut u8,
    ) -> *mut u8,
    free_result: extern "C" fn(p: *mut u8),
    has_tick: extern "C" fn() -> bool,
    tick_secs: extern "C" fn() -> u64,
    tick: extern "C" fn(
        data_dir: *const u8,
        data_dir_len: usize,
        db_query_fn: *mut u8,
        db_exec_fn: *mut u8,
        db_free_fn: *mut u8,
        db_ptr: *mut u8,
    ),
    tick_result: extern "C" fn(
        data_dir: *const u8,
        data_dir_len: usize,
        db_query_fn: *mut u8,
        db_exec_fn: *mut u8,
        db_free_fn: *mut u8,
        db_ptr: *mut u8,
    ) -> *mut u8,
}

extern "C" fn plugin_name() -> *const u8 {
    static NAME: [u8; 9] = *b"financas\0";
    NAME.as_ptr()
}

const TOOLS: &[(&str, &str, &str, bool)] = &[
    ("fin_add", "Add a single financial line by hand.", r#"{"type":"object","properties":{"conta":{"type":"string"},"tipo":{"type":"string"},"data":{"type":"string"},"descricao":{"type":"string"},"montante":{"type":"integer"},"categoria":{"type":"string"}},"required":["conta","data","descricao","montante"]}"#, false),
    ("fin_list", "List the registered financial lines.", r#"{"type":"object","properties":{"conta":{"type":"string"},"mes":{"type":"string"},"categoria":{"type":"string"}}}"#, true),
    ("fin_accounts", "List the registered financial accounts.", r#"{"type":"object","properties":{}}"#, true),
    ("fin_categories", "List the financial categories.", r#"{"type":"object","properties":{}}"#, true),
    ("fin_set_category", "Assign a category to the financial lines.", r#"{"type":"object","properties":{"ids":{"type":"array","items":{"type":"integer"}},"categoria":{"type":"string"},"tipo":{"type":"string"}},"required":["ids","categoria"]}"#, false),
    ("fin_rule_add", "Teach a learned rule (auto-classification).", r#"{"type":"object","properties":{"conta":{"type":"string"},"padrao":{"type":"string"},"categoria":{"type":"string"}},"required":["padrao","categoria"]}"#, false),
    ("fin_credit_set", "Set or update a credit (the bank contract: institution, balance, installment, rate, dates).", r#"{"type":"object","properties":{"instituicao":{"type":"string"},"contrato":{"type":"string"},"produto":{"type":"string"},"saldo":{"type":"integer","description":"cents"},"prestacao":{"type":"integer","description":"cents"},"taxa":{"type":"string"},"vencimento":{"type":"string"},"fim_contrato":{"type":"string"},"data_extrato":{"type":"string"},"pago":{"type":"integer"},"amortizado":{"type":"integer"}},"required":["instituicao","saldo","prestacao"]}"#, false),
    ("fin_credit_list", "List the registered credits (the current state of each contract + the last snapshot).", r#"{"type":"object","properties":{}}"#, true),
    ("fin_budget_set", "Set the monthly PLAN (budget) of a category.", r#"{"type":"object","properties":{"mes":{"type":"string","description":"YYYY-MM"},"categoria":{"type":"string"},"valor":{"type":"integer","description":"cents"}},"required":["mes","categoria","valor"]}"#, false),
    ("fin_recorrente_set", "Set a CONTRACTED standing value (the rent, the ATL, the utilities that enter the budget automatically).", r#"{"type":"object","properties":{"nome":{"type":"string"},"categoria":{"type":"string"},"valor":{"type":"integer","description":"cents (null = follows the real)"},"desde":{"type":"string","description":"YYYY-MM"},"ate":{"type":"string","description":"YYYY-MM (null = open)"},"nota":{"type":"string"}},"required":["nome","categoria","desde"]}"#, false),
    ("fin_category_set", "Sets a category's month rule: from which day of the month its movements count for the NEXT month (e.g. the salary that arrives at the end of the month counts for the next one: mes_seguinte_dia 25). Without mes_seguinte_dia the rule is removed (the calendar month). All the reports follow it at once.", r#"{"type":"object","properties":{"categoria":{"type":"string","description":"the category's name (e.g. 'Salario')"},"mes_seguinte_dia":{"type":"integer","description":"the day (1-31) from which a movement counts for the next month; absent = remove the rule"}},"required":["categoria"]}"#, false),
    ("fin_report_data", "The month's financial report's DATA (one report per month, the open sheet, the credits). The page engine resolves the source 'fin.report' through this tool. Read-only.", r#"{"type":"object","properties":{"mes":{"type":"string","description":"the month, YYYY-MM (optional; without it the current month)"},"now":{"type":"string","description":"the current month, YYYY-MM (the page passes it)"}}}"#, true),
    ("fin_summary", "The month's SHORT financial summary (the totals, the budget's margin, the credits' position, how much the month moved). Read-only.", r#"{"type":"object","properties":{"mes":{"type":"string","description":"the month, YYYY-MM (optional; without it the current month)"}}}"#, true),
    ("fin_ingest", "Imports a BANK STATEMENT (a .pdf) into the financial database: the code recognizes the lines (date, description, amount, balance) and stores them; importing the same file again never creates duplicates. Use when the user gives you a statement to register (a checking account or a credit card). The result lists the lines WITHOUT a category: classify them with fin_set_category (the ids are in the result) and, for the recurring merchants, teach the system with fin_rule_add (a description's fragment, e.g. 'continente') so the NEXT statements classify themselves.", r#"{"type":"object","properties":{"caminho":{"type":"string","description":"the path of the statement's .pdf file (absolute)"},"conta":{"type":"string","description":"the account's name (created if it does not exist yet, e.g. 'Santander')"},"tipo":{"type":"string","enum":["conta","cartao"],"description":"the account's type: 'conta' (checking) or 'cartao' (credit card)"},"iban":{"type":"string","description":"the account's IBAN, when the statement shows it (optional, first import only)"}},"required":["caminho","conta","tipo"]}"#, false),
    ("fin_sync", "SYNC the bank's accounts (Enable Banking, PSD2): the code pulls the transactions from the last sync (or 90 days for the first), stores them in the database (the learned rules classify, the UNIQUE never duplicates). Three states: no code + not linked = the LINK's step 1 (the approval's URL opens in the browser); the code = the link's step 2 (the session is created) + the first sync; no code + linked = the sync now. Use when the user asks to sync the bank, or when they give you the one-time code after approving at the bank. The result lists the lines WITHOUT a category: classify them with fin_set_category and teach the recurring ones with fin_rule_add.", r#"{"type":"object","properties":{"codigo":{"type":"string","description":"the one-time code from the bank's approval page (only for the link's step 2)"},"aspsp":{"type":"string","description":"the bank's name, when several are available (e.g. 'Santander')"}}}"#, false),
];

extern "C" fn tools_count() -> usize { TOOLS.len() }

extern "C" fn tool_name(i: usize) -> *const u8 {
    static NAMES: &[&[u8]] = &[b"fin_add\0", b"fin_list\0", b"fin_accounts\0", b"fin_categories\0", b"fin_set_category\0", b"fin_rule_add\0", b"fin_credit_set\0", b"fin_credit_list\0", b"fin_budget_set\0", b"fin_recorrente_set\0", b"fin_category_set\0", b"fin_report_data\0", b"fin_summary\0", b"fin_ingest\0", b"fin_sync\0"];
    NAMES[i.min(NAMES.len() - 1)].as_ptr()
}

extern "C" fn tool_description(i: usize) -> *const u8 {
    static DESCS: &[&[u8]] = &[b"Add a single financial line by hand.\0", b"List the registered financial lines.\0", b"List the registered financial accounts.\0", b"List the financial categories.\0", b"Assign a category to the financial lines.\0", b"Teach a learned rule (auto-classification).\0", b"Set or update a credit (the bank contract).\0", b"List the registered credits.\0", b"Set the monthly PLAN (budget) of a category.\0", b"Set a CONTRACTED standing value (rent, ATL, utilities).\0", b"Sets a category's month rule (mes_seguinte_dia).\0", b"The month's report DATA (one report per month, the open sheet, the credits).\0", b"The month's SHORT financial summary.\0", b"Imports a BANK STATEMENT (a .pdf) into the financial database.\0", b"SYNC the bank's accounts (Enable Banking, PSD2).\0"];
    DESCS[i.min(DESCS.len() - 1)].as_ptr()
}

extern "C" fn tool_parameters(i: usize) -> *const u8 {
    static PARAMS: &[&[u8]] = &[
        br#"{"type":"object","properties":{"conta":{"type":"string"},"tipo":{"type":"string"},"data":{"type":"string"},"descricao":{"type":"string"},"montante":{"type":"integer"},"categoria":{"type":"string"}},"required":["conta","data","descricao","montante"]}\0"#,
        br#"{"type":"object","properties":{"conta":{"type":"string"},"mes":{"type":"string"},"categoria":{"type":"string"}}}\0"#,
        br#"{"type":"object","properties":{}}\0"#,
        br#"{"type":"object","properties":{}}\0"#,
        br#"{"type":"object","properties":{"ids":{"type":"array","items":{"type":"integer"}},"categoria":{"type":"string"},"tipo":{"type":"string"}},"required":["ids","categoria"]}\0"#,
        br#"{"type":"object","properties":{"conta":{"type":"string"},"padrao":{"type":"string"},"categoria":{"type":"string"}},"required":["padrao","categoria"]}\0"#,
        br#"{"type":"object","properties":{"instituicao":{"type":"string"},"contrato":{"type":"string"},"produto":{"type":"string"},"saldo":{"type":"integer"},"prestacao":{"type":"integer"},"taxa":{"type":"string"},"vencimento":{"type":"string"},"fim_contrato":{"type":"string"},"data_extrato":{"type":"string"},"pago":{"type":"integer"},"amortizado":{"type":"integer"}},"required":["instituicao","saldo","prestacao"]}\0"#,
        br#"{"type":"object","properties":{}}\0"#,
        br#"{"type":"object","properties":{"mes":{"type":"string"},"categoria":{"type":"string"},"valor":{"type":"integer"}},"required":["mes","categoria","valor"]}\0"#,
        br#"{"type":"object","properties":{"nome":{"type":"string"},"categoria":{"type":"string"},"valor":{"type":"integer"},"desde":{"type":"string"},"ate":{"type":"string"},"nota":{"type":"string"}},"required":["nome","categoria","desde"]}\0"#,
        br#"{"type":"object","properties":{"categoria":{"type":"string"},"mes_seguinte_dia":{"type":"integer"}},"required":["categoria"]}\0"#,
        br#"{"type":"object","properties":{"mes":{"type":"string"},"now":{"type":"string"}}}\0"#,
        br#"{"type":"object","properties":{"mes":{"type":"string"}}}\0"#,
        br#"{"type":"object","properties":{"caminho":{"type":"string"},"conta":{"type":"string"},"tipo":{"type":"string","enum":["conta","cartao"]},"iban":{"type":"string"}},"required":["caminho","conta","tipo"]}\0"#,
        br#"{"type":"object","properties":{"codigo":{"type":"string"},"aspsp":{"type":"string"}}}\0"#,
    ];
    PARAMS[i.min(PARAMS.len() - 1)].as_ptr()
}

extern "C" fn tool_read_only(i: usize) -> bool { TOOLS[i.min(TOOLS.len() - 1)].3 }

extern "C" fn call(
    name: *const u8,
    name_len: usize,
    args_json: *const u8,
    args_len: usize,
    data_dir: *const u8,
    data_dir_len: usize,
    db_query_fn: *mut u8,
    db_exec_fn: *mut u8,
    db_free_fn: *mut u8,
    db_ptr: *mut u8,
) -> *mut u8 {
    let db = match DbAccess::new(db_query_fn, db_exec_fn, db_free_fn, db_ptr) {
        Some(d) => d,
        None => {
            return allocate_result("2error: the financial database is not available");
        }
    };
    let tool = unsafe {
        let b = std::slice::from_raw_parts(name, name_len);
        String::from_utf8_lossy(b).to_string()
    };
    let args: J = {
        let b = unsafe { std::slice::from_raw_parts(args_json, args_len) };
        let s = String::from_utf8_lossy(b);
        serde_json::from_str(&s).unwrap_or_else(|_| json!({}))
    };
    let opt = |k: &str| -> Option<String> {
        args.get(k).and_then(|v| v.as_str()).map(str::trim).filter(|v| !v.is_empty()).map(str::to_string)
    };
    let result: anyhow::Result<J> = match tool.as_str() {
        "fin_add" => fin_add(&db, &opt("conta").unwrap_or_default(), &opt("tipo").unwrap_or_default(), &opt("data").unwrap_or_default(), &opt("descricao").unwrap_or_default(), args.get("montante").and_then(|m| m.as_i64()).unwrap_or(0), opt("categoria").as_deref()),
        "fin_list" => fin_list(&db, opt("conta").as_deref(), opt("mes").as_deref(), opt("categoria").as_deref()),
        "fin_accounts" => fin_accounts(&db),
        "fin_categories" => fin_categories(&db),
        "fin_set_category" => {
            let ids: Vec<i64> = args.get("ids").and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|v| v.as_i64()).collect()).unwrap_or_default();
            fin_set_category(&db, &ids, &opt("categoria").unwrap_or_default(), &opt("tipo").unwrap_or_else(|| "despesa".to_string()))
        }
        "fin_rule_add" => fin_rule_add(&db, opt("conta").as_deref(), &opt("padrao").unwrap_or_default(), &opt("categoria").unwrap_or_default()),
        "fin_credit_set" => {
            let a = CreditSetArgs {
                instituicao: opt("instituicao").unwrap_or_default(),
                contrato: opt("contrato"),
                produto: opt("produto"),
                saldo_cents: args.get("saldo").and_then(|m| m.as_i64()).unwrap_or(0),
                prestacao_cents: args.get("prestacao").and_then(|m| m.as_i64()).unwrap_or(0),
                taxa: opt("taxa"),
                vencimento: opt("vencimento"),
                fim_contrato: opt("fim_contrato"),
                data_extrato: opt("data_extrato"),
                pago_cents: args.get("pago").and_then(|m| m.as_i64()),
                amortizado_cents: args.get("amortizado").and_then(|m| m.as_i64()),
            };
            fin_credit_set(&db, &a)
        }
        "fin_credit_list" => fin_credit_list(&db),
        "fin_budget_set" => fin_budget_set(&db, &opt("mes").unwrap_or_default(), &opt("categoria").unwrap_or_default(), args.get("valor").and_then(|m| m.as_i64()).unwrap_or(0)),
        "fin_recorrente_set" => fin_recorrente_set(&db, &opt("nome").unwrap_or_default(), &opt("categoria").unwrap_or_default(), args.get("valor").and_then(|m| m.as_i64()), &opt("desde").unwrap_or_default(), opt("ate").as_deref(), opt("nota").as_deref()),
        "fin_category_set" => fin_category_set(&db, &opt("categoria").unwrap_or_default(), args.get("mes_seguinte_dia").and_then(|m| m.as_i64())),
        "fin_report_data" => {
            let now = opt("now").unwrap_or_else(|| chrono::Local::now().format("%Y-%m").to_string());
            let mes = opt("mes").unwrap_or_else(|| chrono::Local::now().format("%Y-%m").to_string());
            fin_report_data(&db, &mes, &now)
        }
        "fin_summary" => fin_summary(&db, opt("mes").as_deref()),
        "fin_ingest" => fin_ingest(&db, &opt("caminho").unwrap_or_default(), &opt("conta").unwrap_or_default(), &opt("tipo").unwrap_or_default(), opt("iban").as_deref()),
        "fin_sync" => {
            // 6.4: the data_dir (the eb.json + the PEM are there)
            let dd = {
                let b = unsafe { std::slice::from_raw_parts(data_dir, data_dir_len) };
                std::path::PathBuf::from(String::from_utf8_lossy(b).as_ref())
            };
            let codigo = opt("codigo").unwrap_or_default();
            let aspsp = opt("aspsp").unwrap_or_default();
            // the browser (fail-soft: a failure does not kill the
            // link — the URL is in the result)
            let open_url = |url: &str| {
                #[cfg(windows)]
                {
                    std::process::Command::new("rundll32")
                        .args(["url.dll,FileProtocolHandler", url])
                        .spawn()
                        .ok();
                }
                #[cfg(not(windows))]
                {
                    std::process::Command::new("xdg-open").arg(url).spawn().ok();
                }
            };
            eb::link_or_sync(&db, &dd, &codigo, &aspsp, &|_| {}, &open_url)
        }
        _ => Err(anyhow::anyhow!("unknown tool '{tool}'")),
    };
    match result {
        Ok(v) => allocate_result(&format!("0{v}")),
        Err(e) => allocate_result(&format!("2error: {e}")),
    }
}

extern "C" fn free_result(p: *mut u8) {
    if p.is_null() { return; }
    unsafe {
        use std::alloc::{dealloc, Layout};
        let len = *(p as *const usize);
        let total = std::mem::size_of::<usize>() + len;
        let layout = Layout::from_size_align(total, 1).unwrap();
        dealloc(p, layout);
    }
}

// 6.4b: the periodic bank's sync (the PSD2 link's consent is
// checked every tick; a consent's expiry is REPORTED — the core's
// scheduler turns it into the user's alert). The tick runs every
// 60s; the actual sync is gated by the eb.json's last_sync (the
// config's sync_minutes, the plugin reads it from the config file)
extern "C" fn has_tick() -> bool { true }
extern "C" fn tick_secs() -> u64 { 60 }

extern "C" fn tick(
    _data_dir: *const u8,
    _data_dir_len: usize,
    _db_query_fn: *mut u8,
    _db_exec_fn: *mut u8,
    _db_free_fn: *mut u8,
    _db_ptr: *mut u8,
) {
    // the core uses tick_result (not tick): the result carries the
    // consent's expiry report
}

/// the tick's RESULT (the core's scheduler reads it: the consent's
/// expiry -> the alert). The sync's report is a JSON (the estado:
/// "sincronizado", "consent_expirado", "nao_ligado", or the error)
extern "C" fn tick_result(
    data_dir: *const u8,
    data_dir_len: usize,
    db_query_fn: *mut u8,
    db_exec_fn: *mut u8,
    db_free_fn: *mut u8,
    db_ptr: *mut u8,
) -> *mut u8 {
    let Ok(dd) = (unsafe {
        let b = std::slice::from_raw_parts(data_dir, data_dir_len);
        String::from_utf8(b.to_vec())
    }) else {
        return std::ptr::null_mut();
    };
    let dd = std::path::PathBuf::from(dd);
    let db = match DbAccess::new(db_query_fn, db_exec_fn, db_free_fn, db_ptr) {
        Some(d) => d,
        None => return std::ptr::null_mut(),
    };
    match eb::tick_sync(&db, &dd, &|_| {}) {
        Ok(v) => allocate_result(&v.to_string()),
        Err(e) => allocate_result(&format!("{{\"estado\":\"erro\",\"erro\":\"{e}\"}}")),
    }
}

fn allocate_result(msg: &str) -> *mut u8 {
    use std::alloc::{alloc_zeroed, Layout};
    let data_len = msg.len() + 1;
    let total = std::mem::size_of::<usize>() + data_len;
    let layout = Layout::from_size_align(total, 1).unwrap();
    let ptr = unsafe { alloc_zeroed(layout) };
    if ptr.is_null() { std::alloc::handle_alloc_error(layout); }
    unsafe {
        (ptr as *mut usize).write(data_len);
        ptr.add(std::mem::size_of::<usize>()).copy_from_nonoverlapping(msg.as_ptr(), msg.len());
        *ptr.add(std::mem::size_of::<usize>() + msg.len()) = 0;
    }
    ptr
}

static VTABLE: PluginVtable = PluginVtable {
    name: plugin_name,
    tools_count,
    tool_name,
    tool_description,
    tool_parameters,
    tool_read_only,
    call,
    free_result,
    has_tick,
    tick_secs,
    tick,
    tick_result,
};

#[no_mangle]
pub extern "C" fn nous_plugin_vtable() -> *const u8 {
    std::ptr::addr_of!(VTABLE).cast::<u8>()
}
