//! The FINANCAS plugin (docs/plugins.md, step 4). The financial
//! domain: accounts, transactions, categories, rules, credits,
//! budgets, recurrente, report.
//!
//! The plugin receives the DB function pointers from the core (the
//! FFI shims: nous_db_query, nous_db_exec, nous_free_str) as
//! arguments to the call/tick fns. It uses them to run SQL.

use serde_json::{json, Value as J};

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

    fn exec(&self, sql: &str, params: &J) {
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
            );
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
];

extern "C" fn tools_count() -> usize { TOOLS.len() }

extern "C" fn tool_name(i: usize) -> *const u8 {
    static NAMES: &[&[u8]] = &[b"fin_add\0", b"fin_list\0", b"fin_accounts\0", b"fin_categories\0", b"fin_set_category\0", b"fin_rule_add\0", b"fin_credit_set\0", b"fin_credit_list\0", b"fin_budget_set\0", b"fin_recorrente_set\0", b"fin_category_set\0"];
    NAMES[i.min(NAMES.len() - 1)].as_ptr()
}

extern "C" fn tool_description(i: usize) -> *const u8 {
    static DESCS: &[&[u8]] = &[b"Add a single financial line by hand.\0", b"List the registered financial lines.\0", b"List the registered financial accounts.\0", b"List the financial categories.\0", b"Assign a category to the financial lines.\0", b"Teach a learned rule (auto-classification).\0", b"Set or update a credit (the bank contract).\0", b"List the registered credits.\0", b"Set the monthly PLAN (budget) of a category.\0", b"Set a CONTRACTED standing value (rent, ATL, utilities).\0", b"Sets a category's month rule (mes_seguinte_dia).\0"];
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
    ];
    PARAMS[i.min(PARAMS.len() - 1)].as_ptr()
}

extern "C" fn tool_read_only(i: usize) -> bool { TOOLS[i.min(TOOLS.len() - 1)].3 }

extern "C" fn call(
    name: *const u8,
    name_len: usize,
    args_json: *const u8,
    args_len: usize,
    _data_dir: *const u8,
    _data_dir_len: usize,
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

extern "C" fn has_tick() -> bool { false }
extern "C" fn tick_secs() -> u64 { 0 }

extern "C" fn tick(
    _data_dir: *const u8,
    _data_dir_len: usize,
    _db_query_fn: *mut u8,
    _db_exec_fn: *mut u8,
    _db_free_fn: *mut u8,
    _db_ptr: *mut u8,
) {}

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
};

#[no_mangle]
pub extern "C" fn nous_plugin_vtable() -> *const u8 {
    std::ptr::addr_of!(VTABLE).cast::<u8>()
}
