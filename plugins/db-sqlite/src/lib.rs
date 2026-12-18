//! 5.53 step 5: the DB (SQLite) plugin. It PROVIDES the "db" contract.
//!
//! The model (the user's rule): the DB is a plugin, like the pdf
//! reader. The core does NOT hold the Db directly. It loads THIS
//! plugin, which owns the SQLite connection (opened in `db_init`), and
//! hands its `db_query` / `db_exec` / `db_free` function pointers to
//! the plugins that REQUIRE the "db" contract (the financial plugin).
//!
//! A postgres DB plugin would export the SAME `db_query` / `db_exec` /
//! `db_free` signatures with a different engine. The financial plugin
//! works with either — the contract, not the plugin, is the dependency.
//!
//! The ABI (what the core reads from this dylib):
//! - `db_init(data_dir_ptr, data_dir_len) -> i32` : open the DB + run
//!   the migrations, ONCE. Returns 0 on success, 1 on failure. The
//!   core calls it right after loading the dylib
//! - `db_query(db, sql, sql_len, params_json, params_len) -> *mut u8` :
//!   a read-only query. Returns a (len, data) FFI string (the JSON
//!   array of rows), or null on error
//! - `db_exec(db, sql, sql_len, params_json, params_len) -> i64` : a
//!   write. Returns the rows affected, or -1 on error
//! - `db_free(p)` : free a string made by `db_query`
//!
//! The `db` pointer is opaque to the callers (it is this plugin's
//! `*mut Mutex<Connection>`; the core just passes it back and forth)

use std::sync::Mutex;

use rusqlite::Connection;
use serde_json::Value as J;

// ------------------------------------------------------------------
// the connection (owned by this plugin, behind a mutex — the daemon's
// threads share it, like the core's Db did)
// ------------------------------------------------------------------
static CONN: Mutex<Option<Connection>> = Mutex::new(None);

/// the FFI string format: (len: usize, data: [u8], NUL). The first 8
/// bytes are the length; the rest is the NUL-terminated data. The
/// same shape the core's `allocate_ffi_str` and the financial plugin's
/// `allocate_result` use
fn allocate_ffi_str(s: &str) -> *mut u8 {
    use std::alloc::{alloc_zeroed, Layout};
    let data_len = s.len() + 1; // +1 for NUL
    let total = std::mem::size_of::<usize>() + data_len;
    let layout = Layout::from_size_align(total, 1).unwrap();
    let ptr = unsafe { alloc_zeroed(layout) };
    if ptr.is_null() {
        std::alloc::handle_alloc_error(layout);
    }
    unsafe {
        (ptr as *mut usize).write(data_len);
        ptr.add(std::mem::size_of::<usize>())
            .copy_from_nonoverlapping(s.as_ptr(), s.len());
        *ptr.add(std::mem::size_of::<usize>() + s.len()) = 0;
    }
    ptr
}

/// read a (ptr, len) byte slice into a String. The CORE and the
/// financial plugin send their args this way (a plain byte pointer +
/// its length — the same shape the vtable's `call` uses for
/// name/args/data_dir). Note: this is the INPUT direction; the OUTPUT
/// direction (`db_query`'s result) uses the (len, data, NUL) FFI
/// string. Confusing the two is a crash (the core sends the data
/// dir's bytes; reading the first 8 as a "length" is a huge bogus
/// length = an access violation, MEASURED 2026-12-18)
unsafe fn bytes_to_string(p: *const u8, len: usize) -> String {
    if p.is_null() || len == 0 {
        return String::new();
    }
    let data = std::slice::from_raw_parts(p, len);
    // strip a trailing NUL if the caller NUL-terminated (harmless)
    let s = if data.last() == Some(&0) {
        &data[..data.len() - 1]
    } else {
        data
    };
    String::from_utf8_lossy(s).to_string()
}

// ------------------------------------------------------------------
// the migrations (the SAME schema the core had in src/db.rs — the DB
// is now owned by this plugin, so the schema lives here)
// ------------------------------------------------------------------
const MIGRATIONS: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS meta (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );",
    "CREATE TABLE IF NOT EXISTS fin_account (
        id TEXT PRIMARY KEY,
        nome TEXT NOT NULL,
        tipo TEXT NOT NULL CHECK (tipo IN ('conta','cartao','credito','outro')),
        iban TEXT
    );
    CREATE TABLE IF NOT EXISTS fin_category (
        id TEXT PRIMARY KEY,
        nome TEXT NOT NULL UNIQUE,
        tipo TEXT NOT NULL CHECK (tipo IN ('receita','despesa'))
    );
    CREATE TABLE IF NOT EXISTS fin_transaction (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        conta TEXT NOT NULL REFERENCES fin_account(id),
        data TEXT NOT NULL,
        descricao TEXT NOT NULL,
        montante INTEGER NOT NULL,
        saldo INTEGER,
        categoria TEXT REFERENCES fin_category(id),
        origem TEXT NOT NULL,
        UNIQUE (conta, data, descricao, montante)
    );
    CREATE TABLE IF NOT EXISTS fin_rule (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        padrao TEXT NOT NULL,
        categoria TEXT NOT NULL REFERENCES fin_category(id),
        conta TEXT REFERENCES fin_account(id)
    );",
    "CREATE TABLE IF NOT EXISTS fin_credit (
        id TEXT PRIMARY KEY,
        instituicao TEXT NOT NULL,
        contrato TEXT,
        produto TEXT,
        saldo INTEGER NOT NULL,
        prestacao INTEGER NOT NULL,
        taxa TEXT,
        vencimento TEXT,
        fim_contrato TEXT
    );
    CREATE TABLE IF NOT EXISTS fin_credit_stmt (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        credit TEXT NOT NULL REFERENCES fin_credit(id),
        data TEXT NOT NULL,
        saldo INTEGER NOT NULL,
        pago INTEGER,
        amortizado INTEGER,
        UNIQUE (credit, data)
    );",
    "CREATE TABLE IF NOT EXISTS fin_budget (
        mes TEXT NOT NULL,
        categoria TEXT NOT NULL REFERENCES fin_category(id),
        valor INTEGER NOT NULL,
        PRIMARY KEY (mes, categoria)
    );",
    "CREATE TABLE fin_category_v2 (
        id TEXT PRIMARY KEY,
        nome TEXT NOT NULL UNIQUE,
        tipo TEXT NOT NULL CHECK (tipo IN ('receita','despesa','transito'))
    );
    INSERT INTO fin_category_v2 SELECT id, nome, tipo FROM fin_category;
    DROP TABLE fin_category;
    ALTER TABLE fin_category_v2 RENAME TO fin_category;
    CREATE TABLE IF NOT EXISTS fin_recorrente (
        id TEXT PRIMARY KEY,
        nome TEXT NOT NULL,
        categoria TEXT NOT NULL REFERENCES fin_category(id),
        valor INTEGER,
        desde TEXT NOT NULL,
        ate TEXT,
        nota TEXT
    );",
    "CREATE TABLE IF NOT EXISTS page_template (
        tipo TEXT PRIMARY KEY,
        titulo TEXT,
        html TEXT NOT NULL,
        versao INTEGER NOT NULL DEFAULT 1,
        actualizado TEXT
    );",
    "DROP TABLE IF EXISTS page_template;",
    "ALTER TABLE fin_category ADD COLUMN mes_seguinte_dia INTEGER;
    ALTER TABLE fin_transaction ADD COLUMN mes TEXT;
    UPDATE fin_transaction SET mes = substr(data, 1, 7);
    CREATE INDEX IF NOT EXISTS fin_transaction_mes ON fin_transaction(mes);
    CREATE TRIGGER fin_tx_mes_ins AFTER INSERT ON fin_transaction BEGIN
        UPDATE fin_transaction SET mes = CASE WHEN (SELECT mes_seguinte_dia FROM fin_category WHERE id = NEW.categoria) IS NOT NULL AND CAST(substr(NEW.data, 9, 2) AS INTEGER) >= (SELECT mes_seguinte_dia FROM fin_category WHERE id = NEW.categoria) THEN substr(date(substr(NEW.data, 1, 7) || '-01', '+1 month'), 1, 7) ELSE substr(NEW.data, 1, 7) END
        WHERE id = NEW.id;
    END;
    CREATE TRIGGER fin_tx_mes_upd AFTER UPDATE OF data, categoria ON fin_transaction BEGIN
        UPDATE fin_transaction SET mes = CASE WHEN (SELECT mes_seguinte_dia FROM fin_category WHERE id = NEW.categoria) IS NOT NULL AND CAST(substr(NEW.data, 9, 2) AS INTEGER) >= (SELECT mes_seguinte_dia FROM fin_category WHERE id = NEW.categoria) THEN substr(date(substr(NEW.data, 1, 7) || '-01', '+1 month'), 1, 7) ELSE substr(NEW.data, 1, 7) END
        WHERE id = NEW.id;
    END;
    CREATE TRIGGER fin_cat_mes_upd AFTER UPDATE OF mes_seguinte_dia ON fin_category BEGIN
        UPDATE fin_transaction SET mes = CASE WHEN (SELECT mes_seguinte_dia FROM fin_category WHERE id = NEW.id) IS NOT NULL AND CAST(substr(data, 9, 2) AS INTEGER) >= (SELECT mes_seguinte_dia FROM fin_category WHERE id = NEW.id) THEN substr(date(substr(data, 1, 7) || '-01', '+1 month'), 1, 7) ELSE substr(data, 1, 7) END
        WHERE categoria = NEW.id;
    END;",
];

/// open (or create) <data_dir>/nous.db + run the pending migrations.
/// Called ONCE by the core's `db_init`. Returns Ok(()) on success
fn open_db(data_dir: &str) -> anyhow::Result<()> {
    std::fs::create_dir_all(data_dir)?;
    let path = std::path::Path::new(data_dir).join("nous.db");
    let mut conn = Connection::open(&path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "busy_timeout", "5000")?;
    // the migrations run with FK OFF (the v5 step rebuilds fin_category
    // while other tables reference it); ON after the commit
    conn.pragma_update(None, "foreign_keys", "OFF")?;
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if (version as usize) < MIGRATIONS.len() {
        let tx = conn.transaction()?;
        for (i, step) in MIGRATIONS.iter().enumerate() {
            if (i as i64) >= version {
                tx.execute_batch(step)?;
            }
        }
        tx.pragma_update(None, "user_version", MIGRATIONS.len() as i64)?;
        tx.commit()?;
    }
    conn.pragma_update(None, "foreign_keys", "ON")?;
    *CONN.lock().unwrap() = Some(conn);
    Ok(())
}

// ------------------------------------------------------------------
// the FFI exports (what the core reads from this dylib)
// ------------------------------------------------------------------

/// open the DB + run the migrations, ONCE. Returns 0 on success, 1 on
/// failure. The core calls it right after loading the dylib
///
/// # Safety
/// `data_dir` must be a valid byte slice of `data_dir_len` bytes (the
/// core passes the data dir's path)
#[no_mangle]
pub unsafe extern "C" fn db_init(data_dir: *const u8, data_dir_len: usize) -> i32 {
    let dir = bytes_to_string(data_dir, data_dir_len);
    match open_db(&dir) {
        Ok(()) => 0,
        Err(_) => 1,
    }
}

/// a read-only query. Returns a (len, data) FFI string (the JSON array
/// of rows as objects), or null on error
///
/// # Safety
/// `sql` and `params_json` must be valid byte slices of their lengths;
/// the result (when non-null) must be freed with `db_free`
#[no_mangle]
pub unsafe extern "C" fn db_query(
    _db: *mut u8,
    sql: *const u8,
    sql_len: usize,
    params_json: *const u8,
    params_len: usize,
) -> *mut u8 {
    let sql = bytes_to_string(sql, sql_len);
    let params_s = bytes_to_string(params_json, params_len);
    let params: Vec<J> = serde_json::from_str(&params_s).unwrap_or_default();
    let guard = CONN.lock().unwrap();
    let Some(conn) = guard.as_ref() else {
        return std::ptr::null_mut();
    };
    let res = run_query(conn, &sql, &params);
    match res {
        Ok(rows) => {
            let text = serde_json::to_string(&rows).unwrap_or_else(|_| "[]".to_string());
            allocate_ffi_str(&text)
        }
        Err(e) => {
            let text = format!("error: {e}");
            allocate_ffi_str(&text)
        }
    }
}

/// a write. Returns the rows affected, or -1 on error
///
/// # Safety
/// `sql` and `params_json` must be valid byte slices of their lengths
#[no_mangle]
pub unsafe extern "C" fn db_exec(
    _db: *mut u8,
    sql: *const u8,
    sql_len: usize,
    params_json: *const u8,
    params_len: usize,
) -> i64 {
    let sql = bytes_to_string(sql, sql_len);
    let params_s = bytes_to_string(params_json, params_len);
    let params: Vec<J> = serde_json::from_str(&params_s).unwrap_or_default();
    let guard = CONN.lock().unwrap();
    let Some(conn) = guard.as_ref() else {
        return -1;
    };
    match run_exec(conn, &sql, &params) {
        Ok(n) => n as i64,
        Err(_) => -1,
    }
}

/// free a string made by `db_query`
///
/// # Safety
/// `p` must be a non-null pointer made by this plugin's `db_query`
/// (the matching allocator), and must not be freed twice
#[no_mangle]
pub unsafe extern "C" fn db_free(p: *mut u8) {
    if p.is_null() {
        return;
    }
    // SAFETY: `p` is a valid pointer from `allocate_ffi_str` (the
    // `# Safety` contract); the deallocation is the matching one
    unsafe {
        use std::alloc::{dealloc, Layout};
        let len = *(p as *const usize);
        let total = std::mem::size_of::<usize>() + len;
        let layout = Layout::from_size_align(total, 1).unwrap();
        dealloc(p, layout);
    }
}

// ------------------------------------------------------------------
// the query/exec helpers (the rusqlite -> JSON bridge). The params are
// a JSON array; each element is bound in order (?1, ?2, ...)
// ------------------------------------------------------------------
fn run_query(conn: &Connection, sql: &str, params: &[J]) -> anyhow::Result<Vec<J>> {
    let mut ps = conn.prepare(sql)?;
    let col_names: Vec<String> = ps.column_names().map(|s| s.to_string()).collect();
    let mut rows: Vec<J> = Vec::new();
    // bind the params in order
    let bindings: Vec<Box<dyn rusqlite::ToSql>> = params
        .iter()
        .map(|v| json_to_sql(v))
        .collect::<Result<_, anyhow::Error>>()?;
    let refs: Vec<&dyn rusqlite::ToSql> = bindings.iter().map(|b| b.as_ref()).collect();
    let mut stmt = ps.query(refs.as_slice())?;
    while let Some(row) = stmt.next()? {
        let mut obj = serde_json::Map::new();
        for (i, name) in col_names.iter().enumerate() {
            let v = row_to_json(row, i)?;
            obj.insert(name.clone(), v);
        }
        rows.push(J::Object(obj));
    }
    Ok(rows)
}

fn run_exec(conn: &Connection, sql: &str, params: &[J]) -> anyhow::Result<u64> {
    let bindings: Vec<Box<dyn rusqlite::ToSql>> = params
        .iter()
        .map(|v| json_to_sql(v))
        .collect::<Result<_, anyhow::Error>>()?;
    let refs: Vec<&dyn rusqlite::ToSql> = bindings.iter().map(|b| b.as_ref()).collect();
    Ok(conn.execute(sql, refs.as_slice())? as u64)
}

fn json_to_sql(v: &J) -> anyhow::Result<Box<dyn rusqlite::ToSql>> {
    Ok(match v {
        J::Null => Box::new(None::<i64>),
        J::Bool(b) => Box::new(*b),
        J::Number(n) => match n.as_i64() {
            Some(i) => Box::new(i),
            None => Box::new(n.as_f64().unwrap_or(0.0)),
        },
        J::String(s) => Box::new(s.clone()),
        other => Box::new(other.to_string()),
    })
}

fn row_to_json(row: &rusqlite::Row<'_>, i: usize) -> anyhow::Result<J> {
    // the column's type is read dynamically (rusqlite's Value)
    let v: rusqlite::types::Value = row.get(i)?;
    Ok(match v {
        rusqlite::types::Value::Null => J::Null,
        rusqlite::types::Value::Integer(n) => J::from(n),
        rusqlite::types::Value::Real(f) => J::from(f),
        rusqlite::types::Value::Text(s) => J::String(s),
        rusqlite::types::Value::Blob(b) => J::String(format!("blob({} bytes)", b.len())),
    })
}

// ------------------------------------------------------------------
// the vtable (the plugin's contract with the core). This plugin
// PROVIDES a contract ("db") but gives NO tools (it is not a
// capability the model calls — it is the repository the other plugins
// use). The vtable's tools_count is 0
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
    static NAME: [u8; 10] = *b"db-sqlite\0";
    NAME.as_ptr()
}

extern "C" fn tools_count() -> usize {
    0
}

extern "C" fn tool_name(_i: usize) -> *const u8 {
    static E: [u8; 1] = *b"\0";
    E.as_ptr()
}
extern "C" fn tool_description(_i: usize) -> *const u8 {
    static E: [u8; 1] = *b"\0";
    E.as_ptr()
}
extern "C" fn tool_parameters(_i: usize) -> *const u8 {
    static E: [u8; 1] = *b"\0";
    E.as_ptr()
}
extern "C" fn tool_read_only(_i: usize) -> bool {
    false
}

/// this plugin has no tools (it provides the "db" contract). A call is
/// an error (the core should never dispatch a tool to it)
extern "C" fn call(
    _name: *const u8,
    _name_len: usize,
    _args_json: *const u8,
    _args_len: usize,
    _data_dir: *const u8,
    _data_dir_len: usize,
    _db_query_fn: *mut u8,
    _db_exec_fn: *mut u8,
    _db_free_fn: *mut u8,
    _db_ptr: *mut u8,
) -> *mut u8 {
    allocate_ffi_str("2error: db-sqlite has no tools (it provides the db contract)")
}

extern "C" fn free_result(p: *mut u8) {
    // SAFETY: `p` is a string made by this plugin's `allocate_ffi_str`
    // (the same allocator); `db_free` is the matching deallocator
    unsafe {
        db_free(p);
    }
}

extern "C" fn has_tick() -> bool {
    false
}
extern "C" fn tick_secs() -> u64 {
    0
}
extern "C" fn tick(
    _data_dir: *const u8,
    _data_dir_len: usize,
    _db_query_fn: *mut u8,
    _db_exec_fn: *mut u8,
    _db_free_fn: *mut u8,
    _db_ptr: *mut u8,
) {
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
