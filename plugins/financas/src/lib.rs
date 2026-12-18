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

/// the DB query function's signature (the core's nous_db_query)
type DbQueryFn = extern "C" fn(
    db: *mut u8,
    sql: *const u8,
    sql_len: usize,
    params_json: *const u8,
    params_len: usize,
) -> *mut u8;

/// the DB exec function's signature (the core's nous_db_exec)
type DbExecFn = extern "C" fn(
    db: *mut u8,
    sql: *const u8,
    sql_len: usize,
    params_json: *const u8,
    params_len: usize,
) -> i64;

/// the DB free function's signature (the core's nous_free_str)
type DbFreeFn = extern "C" fn(p: *mut u8);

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
        if ptr.is_null() {
            return None;
        }
        // SAFETY: the function pointers are the core's FFI shims (the
        // same rustc, the same ABI)
        let query = unsafe { std::mem::transmute::<*mut u8, DbQueryFn>(query_fn) };
        let exec = unsafe { std::mem::transmute::<*mut u8, DbExecFn>(exec_fn) };
        let free = unsafe { std::mem::transmute::<*mut u8, DbFreeFn>(free_fn) };
        Some(Self { query, exec, free, ptr })
    }

    fn query(&self, sql: &str, params: &J) -> anyhow::Result<Vec<J>> {
        let params_json = serde_json::to_string(params).unwrap_or_else(|_| "[]".to_string());
        let res = (self.query)(
            self.ptr,
            sql.as_ptr(),
            sql.len(),
            params_json.as_ptr(),
            params_json.len(),
        );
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
        (self.exec)(
            self.ptr,
            sql.as_ptr(),
            sql.len(),
            params_json.as_ptr(),
            params_json.len(),
        );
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
    b"financas\0".as_ptr()
}

const TOOLS: &[(&str, &str, &str, bool)] = &[
    ("fin_add", "Add a single financial line by hand.", r#"{"type":"object","properties":{"conta":{"type":"string"},"tipo":{"type":"string"},"data":{"type":"string"},"descricao":{"type":"string"},"montante":{"type":"integer"},"categoria":{"type":"string"}},"required":["conta","data","descricao","montante"]}"#, false),
    ("fin_list", "List the registered financial lines.", r#"{"type":"object","properties":{"conta":{"type":"string"},"mes":{"type":"string"},"categoria":{"type":"string"}}}"#, true),
    ("fin_accounts", "List the registered financial accounts.", r#"{"type":"object","properties":{}}"#, true),
    ("fin_categories", "List the financial categories.", r#"{"type":"object","properties":{}}"#, true),
    ("fin_set_category", "Assign a category to the financial lines.", r#"{"type":"object","properties":{"ids":{"type":"array","items":{"type":"integer"}},"categoria":{"type":"string"},"tipo":{"type":"string"}},"required":["ids","categoria"]}"#, false),
    ("fin_rule_add", "Teach a learned rule (auto-classification).", r#"{"type":"object","properties":{"conta":{"type":"string"},"padrao":{"type":"string"},"categoria":{"type":"string"}},"required":["padrao","categoria"]}"#, false),
];

extern "C" fn tools_count() -> usize { TOOLS.len() }

extern "C" fn tool_name(i: usize) -> *const u8 {
    static NAMES: &[&[u8]] = &[b"fin_add\0", b"fin_list\0", b"fin_accounts\0", b"fin_categories\0", b"fin_set_category\0", b"fin_rule_add\0"];
    NAMES[i.min(NAMES.len() - 1)].as_ptr()
}

extern "C" fn tool_description(i: usize) -> *const u8 {
    static DESCS: &[&[u8]] = &[b"Add a single financial line by hand.\0", b"List the registered financial lines.\0", b"List the registered financial accounts.\0", b"List the financial categories.\0", b"Assign a category to the financial lines.\0", b"Teach a learned rule (auto-classification).\0"];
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
        _ => Err(anyhow::anyhow!("unknown tool '{tool}'")),
    };
    match result {
        Ok(v) => allocate_result(&format!("0{}", v.to_string())),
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
