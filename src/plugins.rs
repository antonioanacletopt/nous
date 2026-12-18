//! 5.53: the CODE-PLUGIN contract (docs/plugins.md). The core stays
//! small and stable; the extensions live OUTSIDE it, as Rust crates
//! (dylibs) that the core discovers, compiles, loads, and dispatches.
//!
//! The contract is TWO traits + one env:
//!
//! - `Plugin`: the capability. A plugin declares its TOOLS (the Nous
//!   sees them) and optionally a TICK (the scheduler runs it). The
//!   core never knows what a plugin does — only that it has tools
//!   and a call door.
//!
//! - `DbProvider`: the repository. The plugin that provides it
//!   (SQLite today, Postgres tomorrow) is the ONLY one that knows of
//!   the storage engine. The core dispatches SQL to it; the financial
//!   plugin uses it. The core never holds the `Db` directly.
//!
//! - `PluginEnv`: the SHORT surface the core hands to a plugin at
//!   init. The plugin NEVER sees the graph, the router, the MCPs, or
//!   the ToolEnv — only what it declares it needs (the data dir, the
//!   DB, the log, the vault).
//!
//! What the core guarantees (the risks, from docs/plugins.md):
//! - a panic in a plugin does NOT kill the daemon (the core wraps
//!   the call in catch_unwind, like exec_tool)
//! - the build is separate from the core's (the auto-update keeps
//!   rebuilding the core; the plugins rebuild cheaper)
//! - the dylib is compiled against the SAME rustc as the core
//! - fail-soft: a plugin that fails to load = its tools are absent
//!   (like the MCPs — the house never falls)
//!
//! This file is the CONTRACT (the traits + the env + the toy loader
//! that proves the mechanism with a built-in "hello" plugin). The
//! REAL loader (discover + compile + libloading) is the next step.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Value as J};

use crate::tools::ToolDef;

/// 5.53: the result of ONE plugin tool call. The same spirit as the
/// core's ToolResult (Material / Empty / Error) — but defined in the
/// contract, not in the core (a plugin must not depend on the
/// core's private types)
#[derive(Debug, Clone)]
pub enum PluginResult {
    Material(String),
    Empty(String),
    Error(String),
}

impl PluginResult {
    /// the text the model will see (an error is text too — the loop
    /// continues, the model adapts)
    pub fn text(&self) -> String {
        match self {
            PluginResult::Material(t) | PluginResult::Empty(t) | PluginResult::Error(t) => t.clone(),
        }
    }
    pub fn is_material(&self) -> bool {
        matches!(self, PluginResult::Material(_))
    }
}

/// 5.53: the repository's ABSTRACTION. The plugin that provides it
/// (SQLite today, Postgres tomorrow) is the only one that knows of
/// the storage engine. The core dispatches SQL to it; the financial
/// plugin uses it. The trait is Send + Sync (the daemon's threads —
/// asks, the scheduler — share it behind the plugin's own mutex)
pub trait DbProvider: Send + Sync {
    /// a read-only query (the pages' sql sources, the financial
    /// plugin's reads). Returns the rows as a JSON array of objects
    fn query(&self, sql: &str, params: &[J]) -> anyhow::Result<J>;
    /// a write (the financial plugin's inserts/updates). Returns the
    /// number of rows affected
    fn exec(&self, sql: &str, params: &[J]) -> anyhow::Result<u64>;
    /// the schema (the pages' "show me the schema" door)
    fn schema(&self) -> anyhow::Result<String>;
}

/// 5.53: the SHORT surface the core hands to a plugin. The plugin
/// NEVER sees the graph, the router, the MCPs, or the ToolEnv — only
/// what it declares it needs. This is what makes the mechanism safe:
/// the surface is short and explicit
pub struct PluginEnv<'a> {
    /// where the plugin stores its own state (its templates, its
    /// cache)
    pub data_dir: &'a Path,
    /// the repository (the plugin that provides it). None = the
    /// repository is not available (the plugin degrades, fail-soft)
    pub db: Option<&'a dyn DbProvider>,
    /// the daemon's log (the plugin's messages go to daemon.log)
    pub log: &'a dyn Fn(&str),
    /// the vault (the plugin's secrets live in it)
    pub vault: Option<&'a crate::secrets::SecretStore>,
}

/// 5.53: the CAPABILITY contract. A plugin declares its tools (the
/// Nous sees them) and implements their call. Optionally it declares
/// a tick (the scheduler runs it periodically — the financial sync)
pub trait Plugin: Send + Sync {
    /// the plugin's name (its folder in data/plugins/)
    fn name(&self) -> &str;
    /// the tools the plugin gives to the Nous (name + description +
    /// params). The core adds them to the builtin + MCP list
    fn tools(&self) -> Vec<ToolDef>;
    /// call one of the plugin's tools (the core dispatches here).
    /// `name` is the tool's name; `args` is the JSON arguments; `env`
    /// is the short surface
    fn call(&self, name: &str, args: &J, env: &PluginEnv) -> PluginResult;
    /// (optional) the periodic tick (the scheduler). The financial
    /// plugin's sync lives here. The default does nothing
    fn tick(&self, _env: &PluginEnv) {}
    /// (optional) the tick's frequency, in seconds. None = no tick
    fn tick_secs(&self) -> Option<u64> {
        None
    }
}

/// 5.53: a loaded plugin + the tools it declared (the core's table).
/// The Arc lets the table be shared (the ask's thread, the scheduler's
/// thread) without cloning the plugin
pub struct LoadedPlugin {
    pub plugin: Arc<dyn Plugin>,
}

impl LoadedPlugin {
    pub fn new(plugin: Arc<dyn Plugin>) -> Self {
        Self { plugin }
    }
    /// the tools the plugin declared (the core adds them to the list)
    pub fn tools(&self) -> Vec<ToolDef> {
        self.plugin.tools()
    }
    /// dispatch a tool call to the plugin (the core wraps it in
    /// catch_unwind: a panic does NOT kill the daemon)
    pub fn call(&self, name: &str, args: &J, env: &PluginEnv) -> PluginResult {
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.plugin.call(name, args, env)
        }));
        match res {
            Ok(r) => r,
            Err(_) => PluginResult::Error(format!(
                "error: the plugin '{}' panicked on the tool '{}' (the panic is in \
the daemon log); the call did not run",
                self.plugin.name(),
                name
            )),
        }
    }
    /// the plugin's tick (the scheduler calls it; a panic is caught)
    pub fn tick(&self, env: &PluginEnv) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.plugin.tick(env)
        }));
    }
    pub fn tick_secs(&self) -> Option<u64> {
        self.plugin.tick_secs()
    }
    pub fn name(&self) -> &str {
        self.plugin.name()
    }
}

/// 5.53: the table of loaded plugins (the core's registry). The ask's
/// thread (tool dispatch) and the scheduler's thread (the ticks) read
/// it. A failed plugin is logged and left out (fail-soft, like the
/// MCPs)
pub struct PluginRegistry {
    plugins: Vec<LoadedPlugin>,
    /// 5.53: the plugins that FAILED at load (the /plugins state shows
    /// them with the reason — the user sees the missing crate, the
    /// compile error; the house never falls and never hides)
    failed: Vec<J>,
}

impl PluginRegistry {
    pub fn new() -> Self {
        Self {
            plugins: Vec::new(),
            failed: Vec::new(),
        }
    }
    /// register a plugin (the loader calls this after a successful
    /// load). A duplicate name is refused (the first wins, the
    /// second is logged)
    pub fn register(&mut self, plugin: Arc<dyn Plugin>, log: &dyn Fn(&str)) {
        let name = plugin.name().to_string();
        if self.plugins.iter().any(|p| p.name() == name) {
            log(&format!("plugin: '{name}' already registered — the new one is refused"));
            return;
        }
        log(&format!("plugin: '{name}' loaded ({} tools)", plugin.tools().len()));
        self.plugins.push(LoadedPlugin::new(plugin));
    }
    /// record a failed load (the /plugins state shows it)
    pub fn record_failure(&mut self, name: &str, reason: &str, log: &dyn Fn(&str)) {
        log(&format!("plugin: '{name}' failed to load: {reason}"));
        self.failed.push(json!({ "name": name, "reason": reason }));
    }
    /// all the tools of all the plugins (the core adds them to the
    /// builtin + MCP list). A plugin that panics in tools() is
    /// skipped (fail-soft)
    pub fn tools(&self) -> Vec<ToolDef> {
        let mut out = Vec::new();
        for p in &self.plugins {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| p.tools()));
            if let Ok(ts) = res {
                out.extend(ts);
            }
        }
        out
    }
    /// find the plugin that owns a tool (by the tool's name). None =
    /// the tool is not a plugin's (the core tries the builtins + the
    /// MCPs)
    pub fn find(&self, tool: &str) -> Option<&LoadedPlugin> {
        self.plugins
            .iter()
            .find(|p| p.tools().iter().any(|t| t.name == tool))
    }
    /// the plugins that have a tick (the scheduler runs them)
    pub fn with_ticks(&self) -> impl Iterator<Item = &LoadedPlugin> {
        self.plugins.iter().filter(|p| p.tick_secs().is_some())
    }
    /// the plugins' names (the /plugins state)
    pub fn names(&self) -> Vec<String> {
        self.plugins.iter().map(|p| p.name().to_string()).collect()
    }
    /// the failed loads (the /plugins state)
    pub fn failures(&self) -> &[J] {
        &self.failed
    }
    /// the plugin that owns a tool, by name (the dispatch's door)
    pub fn plugin_for(&self, tool: &str) -> Option<&LoadedPlugin> {
        self.find(tool)
    }
}

impl Default for PluginRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// 5.53: the TOY plugin (the "hello" that proves the mechanism). It
/// gives one tool (hello) that returns a greeting. It is built-in
/// (not a dylib): the first step proves the CONTRACT (the traits, the
/// env, the registry, the dispatch) without the dylib machinery. The
/// real loader (discover + compile + libloading) is the next step
pub struct HelloPlugin;

impl Plugin for HelloPlugin {
    fn name(&self) -> &str {
        "hello"
    }
    fn tools(&self) -> Vec<ToolDef> {
        vec![ToolDef {
            name: "hello".to_string(),
            read_only_hint: Some(true),
            description: "The plugin's HELLO (the toy that proves the \
plugin mechanism). Returns a greeting. Use it to confirm that the \
plugin system is alive (the first step of docs/plugins.md)."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "nome": { "type": "string", "description": "the name to greet (optional)" }
                }
            }),
        }]
    }
    fn call(&self, name: &str, args: &J, env: &PluginEnv) -> PluginResult {
        if name != "hello" {
            return PluginResult::Error(format!("error: unknown tool '{name}'"));
        }
        let nome = args
            .get("nome")
            .and_then(|n| n.as_str())
            .unwrap_or("mundo");
        (env.log)(&format!("hello plugin: greeting {nome}"));
        PluginResult::Material(format!(
            "Hello, {nome}! The plugin system is alive (the toy plugin \
worked; the real loader — discover + compile + libloading — is the \
next step)."
        ))
    }
}

// ----------------------------------------------------------------------
// 5.53 step 2: the REAL loader (discover + compile + libloading).
//
// The dylib's CONTRACT (what a plugin crate must export):
//
//   #[no_mangle]
//   pub extern "C" fn nous_plugin_vtable() -> *const u8 {
//       std::ptr::addr_of!(VTABLE).cast::<u8>()
//   }
//
// where VTABLE is a `PluginVtable`. The core reads the vtable
// (validated by the name fn) and wraps the raw pointers in a
// `DylibPlugin` (an `Arc<dyn Plugin>`). The vtable is 'static (the
// plugin crate's lifetime = the process's), so the wrapper is safe.
//
// The RESULT protocol: the vtable's `call` fn returns a heap-allocated
// NUL-terminated C string. The first byte is the kind (0 = Material,
// 1 = Empty, 2 = Error); the rest is the text. The core reads it
// (cstr) and frees it through the vtable's `free_result` (the same
// allocator that made it).
//
// This is the same shape as the in-process `Plugin` trait, but across
// the dylib boundary. The core never calls the plugin's Rust methods
// directly — it calls the vtable's extern "C" fns (the ABI is stable)
// ----------------------------------------------------------------------

/// the vtable the dylib exports (the FFI's shape). The first field is
/// the name (used to validate the vtable before trusting the rest).
/// The core reads it from the pointer the dylib's `nous_plugin_vtable`
/// returns
#[repr(C)]
pub struct PluginVtable {
    /// the plugin's name (a NUL-terminated C string, 'static). The
    /// core reads it through the FFI-safe helper (the bytes until the
    /// NUL)
    pub name: extern "C" fn() -> *const u8,
    pub tools_count: extern "C" fn() -> usize,
    /// one tool's name (a NUL-terminated C string, 'static)
    pub tool_name: extern "C" fn(i: usize) -> *const u8,
    /// one tool's description (a NUL-terminated C string, 'static)
    pub tool_description: extern "C" fn(i: usize) -> *const u8,
    /// one tool's parameters (a NUL-terminated JSON string, 'static)
    pub tool_parameters: extern "C" fn(i: usize) -> *const u8,
    pub tool_read_only: extern "C" fn(i: usize) -> bool,
    pub call: extern "C" fn(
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
    pub free_result: extern "C" fn(p: *mut u8),
    pub has_tick: extern "C" fn() -> bool,
    pub tick_secs: extern "C" fn() -> u64,
    pub tick: extern "C" fn(
        data_dir: *const u8,
        data_dir_len: usize,
        db_query_fn: *mut u8,
        db_exec_fn: *mut u8,
        db_free_fn: *mut u8,
        db_ptr: *mut u8,
    ),
}

/// 5.53: read a NUL-terminated C string (the vtable's name/desc/params
/// are 'static C strings; this is the FFI-safe way to read them). A
/// null pointer = an empty string (the caller validates the name)
unsafe fn cstr(p: *const u8) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0;
    while *p.add(len) != 0 {
        len += 1;
    }
    String::from_utf8_lossy(std::slice::from_raw_parts(p, len)).to_string()
}

/// 5.53: a plugin loaded from a dylib (the raw vtable wrapped in an
/// `Arc<dyn Plugin>`). The vtable is 'static (the plugin crate's
/// lifetime = the process's), so the wrapper is sound. The call is
/// wrapped in catch_unwind (a panic in the plugin does not kill the
/// daemon — the core's guarantee)
pub struct DylibPlugin {
    vt: *const PluginVtable,
    /// the plugin's name (read once at construction; the vtable's name
    /// fn is pure, so this is the same string for the plugin's whole
    /// life)
    name: String,
}

unsafe impl Send for DylibPlugin {}
unsafe impl Sync for DylibPlugin {}

impl Plugin for DylibPlugin {
    fn name(&self) -> &str {
        &self.name
    }
    fn tools(&self) -> Vec<ToolDef> {
        let n = unsafe { ((*self.vt).tools_count)() };
        (0..n)
            .map(|i| {
                let nm = unsafe { cstr(((*self.vt).tool_name)(i)) };
                let desc = unsafe { cstr(((*self.vt).tool_description)(i)) };
                let params = unsafe { cstr(((*self.vt).tool_parameters)(i)) };
                let ro = unsafe { ((*self.vt).tool_read_only)(i) };
                ToolDef {
                    name: nm,
                    description: desc,
                    parameters: serde_json::from_str(&params)
                        .unwrap_or_else(|_| json!({ "type": "object", "properties": {} })),
                    read_only_hint: ro.then_some(true),
                }
            })
            .collect()
    }
    fn call(&self, name: &str, args: &J, env: &PluginEnv) -> PluginResult {
        let args_json = serde_json::to_string(args).unwrap_or_else(|_| "{}".to_string());
        let dd = env.data_dir.as_os_str().as_encoded_bytes();
        // the DB function pointers + the db pointer (the core's FFI
        // shims). The plugin receives them and calls them to run SQL.
        // Null = the DB is not available (the plugin degrades)
        let db_ptr: *mut u8 = env
            .db
            .map(|d| {
                let db_ref = d as *const dyn DbProvider as *const crate::db::Db;
                db_ref as *mut u8
            })
            .unwrap_or(std::ptr::null_mut());
        let db_query_fn = if db_ptr.is_null() {
            std::ptr::null_mut()
        } else {
            crate::plugins::nous_db_query as *mut u8
        };
        let db_exec_fn = if db_ptr.is_null() {
            std::ptr::null_mut()
        } else {
            crate::plugins::nous_db_exec as *mut u8
        };
        let db_free_fn = if db_ptr.is_null() {
            std::ptr::null_mut()
        } else {
            crate::plugins::nous_free_str as *mut u8
        };
        let res_ptr = unsafe {
            ((*self.vt).call)(
                name.as_ptr(),
                name.len(),
                args_json.as_ptr(),
                args_json.len(),
                dd.as_ptr(),
                dd.len(),
                db_query_fn,
                db_exec_fn,
                db_free_fn,
                db_ptr,
            )
        };
        if res_ptr.is_null() {
            return PluginResult::Error(
                "error: the plugin returned a null result (the dylib's call failed)".to_string(),
            );
        }
        // the result is a heap-allocated (len, data) pair (the
        // plugin's Vec<u8>). The first 8 bytes are the length; the
        // rest is a NUL-terminated byte string. The first byte of the
        // string is the kind: 0 = Material, 1 = Empty, 2 = Error.
        // The core reads it and frees it through the vtable's
        // free_result (the same allocator that made it)
        let text = unsafe {
            let len = *(res_ptr as *const usize);
            let data = std::slice::from_raw_parts(res_ptr.add(std::mem::size_of::<usize>()), len);
            // strip the trailing NUL
            let s = if data.last() == Some(&0) {
                &data[..data.len() - 1]
            } else {
                data
            };
            String::from_utf8_lossy(s).to_string()
        };
        unsafe { ((*self.vt).free_result)(res_ptr) };
        match text.chars().next() {
            Some('0') => PluginResult::Material(text.chars().skip(1).collect()),
            Some('1') => PluginResult::Empty(text.chars().skip(1).collect()),
            _ => PluginResult::Error(text),
        }
    }
    fn tick(&self, env: &PluginEnv) {
        if !unsafe { ((*self.vt).has_tick)() } {
            return;
        }
        let dd = env.data_dir.as_os_str().as_encoded_bytes();
        let db_ptr: *mut u8 = env
            .db
            .map(|d| {
                let db_ref = d as *const dyn DbProvider as *const crate::db::Db;
                db_ref as *mut u8
            })
            .unwrap_or(std::ptr::null_mut());
        let db_query_fn = if db_ptr.is_null() { std::ptr::null_mut() } else { crate::plugins::nous_db_query as *mut u8 };
        let db_exec_fn = if db_ptr.is_null() { std::ptr::null_mut() } else { crate::plugins::nous_db_exec as *mut u8 };
        let db_free_fn = if db_ptr.is_null() { std::ptr::null_mut() } else { crate::plugins::nous_free_str as *mut u8 };
        unsafe { ((*self.vt).tick)(dd.as_ptr(), dd.len(), db_query_fn, db_exec_fn, db_free_fn, db_ptr) };
    }
    fn tick_secs(&self) -> Option<u64> {
        if unsafe { ((*self.vt).has_tick)() } {
            Some(unsafe { ((*self.vt).tick_secs)() })
        } else {
            None
        }
    }
}

/// 5.53: the plugins' dir (the core looks here for the crates).
/// `data_dir/plugins/<nome>/`
pub fn plugins_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("plugins")
}

// ------------------------------------------------------------------
// 5.53 step 4: the FFI shims (the core's export symbols that the
// plugin crates call to access the DB). The plugin receives the Db
// as a *mut u8 (the core's &Db cast to a pointer). These shims cast
// it back and call the DbProvider methods
// ------------------------------------------------------------------

/// the core's export symbol: the plugin's DB query. The `db` pointer
/// is the core's `&Db` (cast to *mut u8). The plugin calls this to
/// run a read-only SQL query. Returns a (len, data) pair (the same
/// format as the plugin's result allocation)
///
/// # Safety
/// `db` must be a valid pointer to the core's `&Db` (the core passes
/// it in the PluginEnv). `sql` and `params_json` must be valid
/// pointers to NUL-terminated strings of the given lengths
#[no_mangle]
pub unsafe extern "C" fn nous_db_query(
    db: *mut u8,
    sql: *const u8,
    sql_len: usize,
    params_json: *const u8,
    params_len: usize,
) -> *mut u8 {
    // SAFETY: db is a valid pointer to the core's &Db (the core
    // passes it in the PluginEnv)
    let db_ref = unsafe { &*(db as *const crate::db::Db) };
    let sql_s = unsafe { cstr_len(sql, sql_len) };
    let params_s = unsafe { cstr_len(params_json, params_len) };
    let params: Vec<J> =
        serde_json::from_str(&params_s).unwrap_or_default();
    let res = db_ref.query(&sql_s, &params);
    match res {
        Ok(v) => {
            let text = v.to_string();
            allocate_ffi_str(&text)
        }
        Err(e) => {
            let text = format!("error: {e}");
            allocate_ffi_str(&text)
        }
    }
}

/// the core's export symbol: the plugin's DB exec. The `db` pointer
/// is the core's `&Db`. The plugin calls this to run a write SQL.
/// Returns the number of rows affected
///
/// # Safety
/// `db` must be a valid pointer to the core's `&Db`. `sql` and
/// `params_json` must be valid pointers to NUL-terminated strings
#[no_mangle]
pub unsafe extern "C" fn nous_db_exec(
    db: *mut u8,
    sql: *const u8,
    sql_len: usize,
    params_json: *const u8,
    params_len: usize,
) -> i64 {
    let db_ref = unsafe { &*(db as *const crate::db::Db) };
    let sql_s = unsafe { cstr_len(sql, sql_len) };
    let params_s = unsafe { cstr_len(params_json, params_len) };
    let params: Vec<J> = serde_json::from_str(&params_s).unwrap_or_default();
    db_ref.exec(&sql_s, &params).unwrap_or(0) as i64
}

/// the core's export symbol: free a string allocated by the core's
/// FFI shims (the plugin calls this after reading the string)
///
/// # Safety
/// `p` must be a valid pointer to an allocation made by
/// `allocate_ffi_str` (or null)
#[no_mangle]
pub unsafe extern "C" fn nous_free_str(p: *mut u8) {
    if p.is_null() {
        return;
    }
    // SAFETY: p is a valid pointer to an allocation made by
    // allocate_ffi_str
    unsafe {
        use std::alloc::{dealloc, Layout};
        let len = *(p as *const usize);
        let total = std::mem::size_of::<usize>() + len;
        let layout = Layout::from_size_align(total, 1).unwrap();
        dealloc(p, layout);
    }
}

/// read a (len, data) pair from a raw pointer (the FFI's string
/// format). The first 8 bytes are the length; the rest is the data
/// (NUL-terminated)
unsafe fn cstr_len(p: *const u8, _total_len: usize) -> String {
    if p.is_null() {
        return String::new();
    }
    // the FFI string is NOT length-prefixed (the plugin passes raw
    // bytes + len). Read until NUL or the given length
    let mut len = 0;
    while len < _total_len && *p.add(len) != 0 {
        len += 1;
    }
    String::from_utf8_lossy(std::slice::from_raw_parts(p, len)).to_string()
}

/// allocate an FFI string (a (len, data) pair on the heap). The
/// plugin reads it and frees it through nous_free_str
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

/// 5.53: load ONE plugin from its dir (the dylib + the export symbol).
/// Returns the `Arc<dyn Plugin>` or an error (the caller records the
/// failure, fail-soft). The dylib is compiled FIRST (cargo build); a
/// missing/failed build = an error (the plugin is absent, the house
/// continues)
pub fn load_plugin_from_dir(
    dir: &Path,
    log: &dyn Fn(&str),
) -> Result<Arc<dyn Plugin>, String> {
    // the dylib's name (the platform's extension). Cargo puts it in
    // target/release/ (not the crate root)
    #[cfg(windows)]
    let dylib_name = format!("{}.dll", dir.file_name().and_then(|n| n.to_str()).unwrap_or("plugin"));
    #[cfg(not(windows))]
    let dylib_name = format!("lib{}.so", dir.file_name().and_then(|n| n.to_str()).unwrap_or("plugin"));
    let dylib_path = dir.join("target").join("release").join(&dylib_name);
    if !dylib_path.exists() {
        // the dylib is not built: compile it (cargo build)
        log(&format!("plugin: building {} (the dylib is missing)", dir.display()));
        let build = std::process::Command::new("cargo")
            .args(["build", "--release"])
            .current_dir(dir)
            .output()
            .map_err(|e| format!("cargo not found: {e}"))?;
        if !build.status.success() {
            let out = String::from_utf8_lossy(&build.stderr);
            return Err(format!("the plugin failed to build: {}", out.chars().take(500).collect::<String>()));
        }
        if !dylib_path.exists() {
            return Err(format!(
                "the build finished but the dylib is missing: {}",
                dylib_path.display()
            ));
        }
    }
    // load the dylib (the only unsafe point; trusted: the plugins are
    // the user's own code)
    let lib = unsafe { libloading::Library::new(&dylib_path) }
        .map_err(|e| format!("the dylib could not be loaded: {e}"))?;
    // get the export symbol
    let sym: libloading::Symbol<unsafe extern "C" fn() -> *const u8> =
        unsafe { lib.get(b"nous_plugin_vtable") }
            .map_err(|e| format!("the dylib does not export nous_plugin_vtable: {e}"))?;
    let vtable_ptr = unsafe { sym() } as *const PluginVtable;
    if vtable_ptr.is_null() {
        return Err("the plugin's vtable pointer is null".to_string());
    }
    // validate the vtable (the name fn must return a non-empty string)
    let name = unsafe { cstr(((*vtable_ptr).name)()) };
    if name.is_empty() {
        return Err("the plugin's vtable has an empty name".to_string());
    }
    log(&format!("plugin: loaded '{name}' from {}", dylib_path.display()));
    // keep the Library alive (the dylib must not be unloaded while the
    // vtable is in use; the process's lifetime is long enough)
    std::mem::forget(lib);
    Ok(Arc::new(DylibPlugin { vt: vtable_ptr, name }))
}

/// 5.53: discover + load ALL the plugins in the plugins dir (the
/// daemon's start + the plugin_reload tool call this). Each subdir is
/// a plugin (its Cargo.toml's name). A failed plugin is logged and
/// left out (fail-soft, like the MCPs — the house never falls)
pub fn load_all_plugins(
    reg: &mut PluginRegistry,
    data_dir: &Path,
    log: &dyn Fn(&str),
) {
    let dir = plugins_dir(data_dir);
    if !dir.exists() {
        return; // no plugins dir = no plugins (the house continues)
    }
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) => {
            log(&format!("plugin: the plugins dir is not readable: {e}"));
            return;
        }
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        // the plugin's name (the dir's name)
        let name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string();
        match load_plugin_from_dir(&p, log) {
            Ok(plugin) => reg.register(plugin, log),
            Err(e) => reg.record_failure(&name, &e, log),
        }
    }
}

/// 5.53: reload the plugins (the plugin_reload tool). Unloads the
/// current ones (by replacing the registry) and loads fresh from the
/// dir. The daemon's registry is behind a Mutex (the reload takes the
/// write lock)
pub fn reload_plugins(
    reg: &mut PluginRegistry,
    data_dir: &Path,
    log: &dyn Fn(&str),
) -> (usize, usize) {
    // clear the current plugins (the Arcs drop; the dylibs stay loaded
    // for the process's lifetime, but the registry no longer uses them)
    *reg = PluginRegistry::new();
    load_all_plugins(reg, data_dir, log);
    (reg.names().len(), reg.failures().len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// a temp data dir (the tests need a Path; the hello plugin does
    /// not write, so a dir that exists is enough). The std::env::temp
    /// dir + a unique name (no tempfile dependency). Returns the
    /// owned PathBuf (the test keeps it alive for the &Path borrow)
    fn tmp_data_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("nous-plugins-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn env_with(dir: &Path) -> PluginEnv<'_> {
        PluginEnv {
            data_dir: dir,
            db: None,
            log: &|_: &str| {},
            vault: None,
        }
    }

    #[test]
    fn the_toy_plugin_gives_the_hello_tool() {
        let reg = PluginRegistry::new();
        let tools = reg.tools();
        assert!(tools.is_empty(), "an empty registry has no tools");
        let mut reg = PluginRegistry::new();
        reg.register(Arc::new(HelloPlugin), &|_: &str| {});
        let tools = reg.tools();
        assert_eq!(tools.len(), 1, "the hello plugin gives one tool");
        assert_eq!(tools[0].name, "hello");
    }

    #[test]
    fn the_toy_plugin_calls_hello() {
        let dir = tmp_data_dir("hello");
        let mut reg = PluginRegistry::new();
        reg.register(Arc::new(HelloPlugin), &|_: &str| {});
        let env = env_with(&dir);
        let res = reg.plugin_for("hello").unwrap().call("hello", &json!({"nome": "nos"}), &env);
        assert!(res.is_material(), "hello is a material result");
        assert!(res.text().contains("nos"), "the greeting names the user");
        // an unknown tool is an error (the loop continues, the model adapts)
        let bad = reg.plugin_for("hello").unwrap().call("nao_existe", &json!({}), &env);
        assert!(!bad.is_material(), "an unknown tool is not material");
    }

    #[test]
    fn a_failed_plugin_is_recorded_and_the_house_keeps_running() {
        let mut reg = PluginRegistry::new();
        reg.record_failure("quebrado", "compile error", &|_: &str| {});
        assert_eq!(reg.failures().len(), 1, "the failure is recorded");
        assert_eq!(reg.failures()[0]["name"], "quebrado");
        // the house keeps running: the registry is still usable
        let tools = reg.tools();
        assert!(tools.is_empty(), "no tools from a failed plugin");
    }

}
