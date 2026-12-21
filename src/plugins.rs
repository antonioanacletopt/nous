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

// ----------------------------------------------------------------------
// 5.53 step 5: the plugin's MANIFEST (plugin.toml) + the dependency
// and CONTRACT resolution.
//
// The model (the user's rule):
// - a plugin DEPENDS on another plugin (by exact name) when it needs
//   that plugin's TOOLS. The loader loads the dependency first
//   (topological order)
// - a plugin REQUIRES a CONTRACT (a protocol) when it needs a
//   CAPABILITY, not a specific plugin. Any loaded plugin that PROVIDES
//   that contract satisfies it. A sqlite DB plugin and a postgres DB
//   plugin both provide "db"; the financial plugin requires "db" and
//   works with either. The contract, not the plugin, is the dependency
// - the CORE can also provide contracts (today it provides "db", the
//   built-in SQLite). A plugin that requires "db" is satisfied by the
//   core's Db even before a dedicated DB plugin exists
//
// The manifest is SEPARATE from the Cargo.toml: the Cargo.toml is for
// the build (cargo); the plugin.toml is for the RUNTIME (the loader
// reads it to resolve dependencies + contracts before loading the
// dylib). A missing plugin.toml = a self-contained plugin (no deps,
// no contracts) — backward compatible with the hello/financas of
// step 4
// ----------------------------------------------------------------------

/// the plugin.toml's parsed form (the loader reads it before loading)
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default)]
pub struct PluginManifest {
    /// the plugin's name (should match the dir's name; the dir wins)
    pub name: String,
    /// the plugin's version (the manifest's own, not the crate's)
    pub version: String,
    /// the contracts this plugin PROVIDES (other plugins' `requires`
    /// may be satisfied by them)
    pub provides: Vec<String>,
    /// the contracts this plugin REQUIRES (satisfied by any loaded
    /// plugin that provides them, or by the core)
    pub requires: Vec<String>,
    /// the exact plugin names this plugin DEPENDS on (loaded first)
    pub depends_on: Vec<String>,
}

impl PluginManifest {
    /// read <dir>/plugin.toml. A missing file = a self-contained
    /// manifest (no deps, no contracts) — the plugin still loads. A
    /// corrupt file = an Err (the loader records the failure)
    pub fn read(dir: &Path) -> Result<Self, String> {
        let p = dir.join("plugin.toml");
        if !p.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(&p)
            .map_err(|e| format!("plugin.toml not readable: {e}"))?;
        let m: PluginManifest = toml::from_str(&text)
            .map_err(|e| format!("plugin.toml is not valid TOML: {e}"))?;
        Ok(m)
    }
}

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

/// 5.53 step 5: the DB's FFI function pointers, as the DB plugin
/// (the one that PROVIDES the "db" contract) exported them. The core
/// reads them from the loaded DB plugin's dylib and hands them to the
/// plugins that REQUIRE "db". A postgres DB plugin exports the SAME
/// signatures — the callers (the financial plugin) do not change.
/// `None` = no DB plugin is loaded (the dependent plugin degrades)
#[derive(Clone, Copy)]
pub struct DbFfi {
    /// the `db_query` export of the DB plugin
    pub query: *mut u8,
    /// the `db_exec` export of the DB plugin
    pub exec: *mut u8,
    /// the `db_free` export of the DB plugin
    pub free: *mut u8,
    /// the opaque DB pointer the DB plugin hands out (the core passes
    /// it back to query/exec; the DB plugin owns it)
    pub ptr: *mut u8,
}

// SAFETY: the function pointers are the DB plugin's exports, valid for
// the process's lifetime (the dylib is never unloaded). The daemon's
// threads (the ask, the scheduler) share them behind the registry's
// Mutex, so Send + Sync is sound
unsafe impl Send for DbFfi {}
unsafe impl Sync for DbFfi {}

/// 5.53: the SHORT surface the core hands to a plugin. The plugin
/// NEVER sees the graph, the router, the MCPs, or the ToolEnv — only
/// what it declares it needs. This is what makes the mechanism safe:
/// the surface is short and explicit
pub struct PluginEnv<'a> {
    /// where the plugin stores its own state (its templates, its
    /// cache)
    pub data_dir: &'a Path,
    /// the repository (the plugin that provides it). None = the
    /// repository is not available (the plugin degrades, fail-soft).
    /// Step 5: this is now the DB's FFI function pointers (read from
    /// the DB plugin), not the core's Db
    pub db: Option<&'a DbFfi>,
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
    /// (optional) the tick's RESULT (the scheduler reads it: the
    /// financas plugin reports the consent's expiry, the core
    /// delivers the alert). The default is None
    fn tick_result(&self, _env: &PluginEnv) -> Option<J> {
        None
    }
    /// (optional) the tick's frequency, in seconds. None = no tick
    fn tick_secs(&self) -> Option<u64> {
        None
    }
}

/// 5.53: a loaded plugin + the tools it declared (the core's table).
/// The Arc lets the table be shared (the ask's thread, the scheduler's
/// thread) without cloning the plugin
/// the per-plugin METRICS (the auto-improvement's feedback). The model
/// needs to see how a plugin performs (calls, errors, average time) to
/// decide whether to improve it. The counters are behind a Mutex: the
/// ask's threads (tool dispatch) and the scheduler's thread (the ticks)
/// update them concurrently
#[derive(Default)]
struct PluginMetrics {
    /// the tool calls dispatched to this plugin
    calls: u64,
    /// the calls that came back as an Error (a panic counts too)
    errors: u64,
    /// the total wall time of the calls (the average = total / calls)
    total_nanos: u64,
    /// the last call's wall time (the slowest-recent signal)
    last_nanos: u64,
}

impl PluginMetrics {
    /// record a tool call (the outcome + its wall time)
    fn record(&mut self, was_error: bool, nanos: u64) {
        self.calls += 1;
        self.total_nanos += nanos;
        self.last_nanos = nanos;
        if was_error {
            self.errors += 1;
        }
    }
    /// the metrics as a JSON object (the plugin_state tool + the
    /// /plugins state read it)
    fn as_json(&self) -> J {
        let avg = self.total_nanos.checked_div(self.calls).unwrap_or(0);
        json!({
            "calls": self.calls,
            "errors": self.errors,
            "avg_ms": avg / 1_000_000,
            "last_ms": self.last_nanos / 1_000_000,
        })
    }
}

pub struct LoadedPlugin {
    pub plugin: Arc<dyn Plugin>,
    /// 5.53 step 5: the manifest (the contracts it provides, its deps).
    /// The registry uses it to satisfy another plugin's `requires`
    pub manifest: PluginManifest,
    /// 8c: the per-plugin metrics (the auto-improvement's feedback)
    metrics: std::sync::Mutex<PluginMetrics>,
}

impl LoadedPlugin {
    pub fn new(plugin: Arc<dyn Plugin>, manifest: PluginManifest) -> Self {
        Self {
            plugin,
            manifest,
            metrics: std::sync::Mutex::new(PluginMetrics::default()),
        }
    }
    /// the metrics snapshot (the plugin_state tool + the /plugins state)
    pub fn metrics(&self) -> J {
        self.metrics
            .lock()
            .unwrap_or_else(|x| x.into_inner())
            .as_json()
    }
    /// the contracts this plugin provides (step 5)
    pub fn provides(&self) -> &[String] {
        &self.manifest.provides
    }
    /// the tools the plugin declared (the core adds them to the list)
    pub fn tools(&self) -> Vec<ToolDef> {
        self.plugin.tools()
    }
    /// dispatch a tool call to the plugin (the core wraps it in
    /// catch_unwind: a panic does NOT kill the daemon). The call's
    /// outcome + wall time are recorded in the plugin's metrics (the
    /// auto-improvement's feedback)
    pub fn call(&self, name: &str, args: &J, env: &PluginEnv) -> PluginResult {
        let start = std::time::Instant::now();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.plugin.call(name, args, env)
        }));
        let outcome = match res {
            Ok(r) => r,
            Err(_) => PluginResult::Error(format!(
                "error: the plugin '{}' panicked on the tool '{}' (the panic is in \
the daemon log); the call did not run",
                self.plugin.name(),
                name
            )),
        };
        // the metrics (a panic counts as an error; the wall time is
        // measured either way)
        let was_error = matches!(outcome, PluginResult::Error(_));
        let nanos = start.elapsed().as_nanos() as u64;
        self.metrics
            .lock()
            .unwrap_or_else(|x| x.into_inner())
            .record(was_error, nanos);
        outcome
    }
    /// the plugin's tick (the scheduler calls it; a panic is caught)
    pub fn tick(&self, env: &PluginEnv) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.plugin.tick(env)
        }));
    }
    /// the plugin's tick's result (the scheduler reads it; a panic is
    /// caught)
    pub fn tick_result(&self, env: &PluginEnv) -> Option<J> {
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.plugin.tick_result(env)
        }));
        res.ok().flatten()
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
    /// 5.53 step 5: the DB plugin's FFI function pointers (the plugin
    /// that PROVIDES the "db" contract). The loader sets this when it
    /// loads the DB plugin; the dispatch reads it to build the
    /// PluginEnv for the plugins that REQUIRE "db"
    db_ffi: Option<DbFfi>,
}

impl PluginRegistry {
    pub fn new() -> Self {
        Self {
            plugins: Vec::new(),
            failed: Vec::new(),
            db_ffi: None,
        }
    }
    /// step 5: set the DB plugin's FFI function pointers (the loader
    /// calls this after a successful `db_init`)
    pub fn set_db_ffi(&mut self, ffi: DbFfi) {
        self.db_ffi = Some(ffi);
    }
    /// step 5: the DB plugin's FFI function pointers (None = no DB
    /// plugin loaded). The dispatch reads this to build the PluginEnv
    pub fn db_ffi(&self) -> Option<DbFfi> {
        self.db_ffi
    }
    /// register a plugin (the loader calls this after a successful
    /// load). A duplicate name is refused (the first wins, the second
    /// is a quiet no-op — 5.60: it used to log an "already registered"
    /// error on every boot)
    pub fn register(
        &mut self,
        plugin: Arc<dyn Plugin>,
        manifest: PluginManifest,
        log: &dyn Fn(&str),
    ) {
        let name = plugin.name().to_string();
        if self.plugins.iter().any(|p| p.name() == name) {
            // 5.60: a REFUSED duplicate is a quiet no-op, not an error
            // (the pre-5.60 line logged "already registered" on every
            // boot: the built-in `hello` toy vs the `hello` crate in
            // data/plugins/ — a normal, expected overlap, not a fault)
            return;
        }
        let provided = if manifest.provides.is_empty() {
            String::new()
        } else {
            format!(" provides {}", manifest.provides.join(", "))
        };
        log(&format!(
            "plugin: '{name}' loaded ({} tools){provided}",
            plugin.tools().len()
        ));
        self.plugins.push(LoadedPlugin::new(plugin, manifest));
    }
    /// step 5: the contracts provided by the LOADED plugins (the set
    /// the loader matches a plugin's `requires` against)
    pub fn provided_contracts(&self) -> Vec<String> {
        let mut out = Vec::new();
        for p in &self.plugins {
            for c in p.provides() {
                if !out.contains(c) {
                    out.push(c.clone());
                }
            }
        }
        out
    }
    /// step 5: is a contract satisfied by a loaded plugin OR by the
    /// core's built-in providers? `core_contracts` is the set the core
    /// provides (today: "db", the built-in SQLite). The loader calls
    /// this to resolve a plugin's `requires` before loading it
    pub fn contract_satisfied(&self, contract: &str, core_contracts: &[&str]) -> bool {
        core_contracts.contains(&contract) || self.provided_contracts().contains(&contract.to_string())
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
    /// run all the plugins' ticks (the scheduler's door). Returns
    /// the financas plugin's tick result (the core reads the
    /// "consent_expirado" flag and delivers the alert)
    pub fn tick_all(&self, env: &PluginEnv) -> Option<J> {
        let mut financas_result = None;
        for p in self.with_ticks() {
            if p.name() == "financas" {
                financas_result = p.tick_result(env);
            } else {
                p.tick(env);
            }
        }
        financas_result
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
    /// 6.2: the plugin by its NAME (not tool name): the core's
    /// fin_source closures find the financas plugin by name
    pub fn find_plugin(&self, name: &str) -> Option<&LoadedPlugin> {
        self.plugins.iter().find(|p| p.name() == name)
    }
    /// 8c: the plugin's METRICS snapshot (the plugin_state tool). None
    /// = the plugin is not loaded
    pub fn metrics_for(&self, name: &str) -> Option<J> {
        self.find_plugin(name).map(|p| p.metrics())
    }
    /// 8c: ALL the loaded plugins' metrics as a JSON array (the panel's
    /// /v1/stats + /v1/painel read it). One object per plugin: the name,
    /// the number of tools, the contracts it provides, and the metrics
    /// (calls, errors, avg_ms, last_ms)
    pub fn metrics_snapshot(&self) -> J {
        let arr: Vec<J> = self
            .plugins
            .iter()
            .map(|p| {
                let m = p.metrics();
                json!({
                    "name": p.name(),
                    "tools": p.tools().len(),
                    "provides": p.provides(),
                    "calls": m["calls"],
                    "errors": m["errors"],
                    "avg_ms": m["avg_ms"],
                    "last_ms": m["last_ms"],
                })
            })
            .collect();
        json!(arr)
    }
    /// 8c: DISABLE a plugin (the plugin_disable tool). Removes it from
    /// the registry WITHOUT a daemon restart: its tools disappear from
    /// the next ask, its tick stops. The dylib stays loaded for the
    /// process's lifetime (libloading cannot unload it safely), but the
    /// registry no longer dispatches to it. A plugin that is the DB
    /// provider (the "db" contract) is REFUSED — disabling it would
    /// break every plugin that requires "db". Returns the number of
    /// tools that disappeared (0 = the plugin was not loaded)
    pub fn disable(&mut self, name: &str, log: &dyn Fn(&str)) -> Result<usize, String> {
        let idx = self
            .plugins
            .iter()
            .position(|p| p.name() == name)
            .ok_or_else(|| format!("the plugin '{name}' is not loaded"))?;
        // the DB provider must not be disabled (it would break the
        // plugins that require "db")
        if self.plugins[idx].provides().contains(&"db".to_string()) {
            return Err(format!(
                "the plugin '{name}' provides the 'db' contract — disabling it would break the plugins that use the database"
            ));
        }
        let tools = self.plugins[idx].tools().len();
        self.plugins.remove(idx);
        log(&format!(
            "plugin: '{name}' disabled ({} tools removed; the dylib stays loaded for the process's lifetime)",
            tools
        ));
        Ok(tools)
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
    /// the tick's RESULT (the same format as a tool's result: a
    /// heap-allocated (len, data) pair; null = no result). The
    /// financas plugin reports the consent's expiry here
    pub tick_result: extern "C" fn(
        data_dir: *const u8,
        data_dir_len: usize,
        db_query_fn: *mut u8,
        db_exec_fn: *mut u8,
        db_free_fn: *mut u8,
        db_ptr: *mut u8,
    ) -> *mut u8,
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
        // step 5: the DB function pointers come from the DB plugin (the
        // one that PROVIDES the "db" contract), not from the core. The
        // core read them from the loaded DB plugin's dylib and put them
        // in the PluginEnv. Null = no DB plugin (the plugin degrades)
        let (db_query_fn, db_exec_fn, db_free_fn, db_ptr) = match env.db {
            Some(d) => (d.query, d.exec, d.free, d.ptr),
            None => (
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ),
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
        // step 5: the DB function pointers come from the DB plugin
        // (the PluginEnv), not from the core
        let (db_query_fn, db_exec_fn, db_free_fn, db_ptr) = match env.db {
            Some(d) => (d.query, d.exec, d.free, d.ptr),
            None => (
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ),
        };
        unsafe { ((*self.vt).tick)(dd.as_ptr(), dd.len(), db_query_fn, db_exec_fn, db_free_fn, db_ptr) };
    }
    fn tick_result(&self, env: &PluginEnv) -> Option<J> {
        if !unsafe { ((*self.vt).has_tick)() } {
            return None;
        }
        let dd = env.data_dir.as_os_str().as_encoded_bytes();
        let (db_query_fn, db_exec_fn, db_free_fn, db_ptr) = match env.db {
            Some(d) => (d.query, d.exec, d.free, d.ptr),
            None => (
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ),
        };
        let res_ptr =
            unsafe { ((*self.vt).tick_result)(dd.as_ptr(), dd.len(), db_query_fn, db_exec_fn, db_free_fn, db_ptr) };
        if res_ptr.is_null() {
            return None;
        }
        let text = unsafe {
            let len = *(res_ptr as *const usize);
            let data = std::slice::from_raw_parts(res_ptr.add(std::mem::size_of::<usize>()), len);
            let s = if data.last() == Some(&0) {
                &data[..data.len() - 1]
            } else {
                data
            };
            String::from_utf8_lossy(s).to_string()
        };
        unsafe { ((*self.vt).free_result)(res_ptr) };
        // the result is a JSON string (the financas tick's report)
        serde_json::from_str(&text).ok()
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

/// 5.53 step 5: the dylib's FILE name. Cargo names the cdylib after
/// the crate's name with HYPHENS turned into UNDERSCORES (db-sqlite
/// -> db_sqlite.dll); the plugin's DIR keeps the hyphen. So the file
/// name is derived from the dir name by replacing '-' with '_'
fn dylib_file_name(dir: &Path) -> String {
    let base = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("plugin");
    let crate_name = base.replace('-', "_");
    #[cfg(windows)]
    let name = format!("{}.dll", crate_name);
    #[cfg(not(windows))]
    let name = format!("lib{}.so", crate_name);
    name
}

/// 5.53: load ONE plugin from its dir (the dylib + the export symbol).
/// Returns the `Arc<dyn Plugin>` or an error (the caller records the
/// failure, fail-soft). The dylib is compiled FIRST (cargo build); a
/// missing/failed build = an error (the plugin is absent, the house
/// continues)
pub fn load_plugin_from_dir(
    dir: &Path,
    log: &dyn Fn(&str),
) -> Result<(Arc<dyn Plugin>, PluginManifest), String> {
    // step 5: read the manifest FIRST (the deps/contracts are known
    // before the dylib loads; a missing manifest = self-contained)
    let manifest = PluginManifest::read(dir)?;
    // the dylib's name (the platform's extension). Cargo puts it in
    // target/release/ (not the crate root)
    let dylib_name = dylib_file_name(dir);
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
    Ok((Arc::new(DylibPlugin { vt: vtable_ptr, name }), manifest))
}

/// 5.53 step 5: the discovered plugins (dir + manifest), BEFORE the
/// topological sort. The loader reads every subdir's manifest (a
/// missing manifest = self-contained) and keeps the list for the sort
#[derive(Clone)]
struct DiscoveredPlugin {
    dir: PathBuf,
    name: String,
    manifest: PluginManifest,
}

/// 5.53 step 5: topologically order the plugins so that a plugin's
/// DEPENDENCIES (depends_on by name, and the plugins that satisfy its
/// `requires` contracts) come BEFORE it. A cycle = the plugins in it
/// are left out (the house never falls). Returns the ordered names;
/// the caller loads them in that order. A plugin whose contract
/// cannot be satisfied (by any discovered plugin or the core) is left
/// out too (fail-soft)
fn topo_order_plugins(
    discovered: &[DiscoveredPlugin],
    core_contracts: &[&str],
    log: &dyn Fn(&str),
) -> Vec<String> {
    let n = discovered.len();
    // index by name
    let idx: std::collections::HashMap<&str, usize> = discovered
        .iter()
        .enumerate()
        .map(|(i, d)| (d.name.as_str(), i))
        .collect();
    // the provided contracts of each discovered plugin
    let provides: Vec<Vec<&str>> = discovered
        .iter()
        .map(|d| d.manifest.provides.iter().map(String::as_str).collect())
        .collect();
    // for each plugin, the SET of plugins it depends on (by index):
    // depends_on (exact name) + the providers of each required
    // contract. A contract satisfied by the core is NOT an edge (the
    // core is always "loaded")
    let mut deps: Vec<Vec<usize>> = vec![Vec::new(); n];
    for i in 0..n {
        let m = &discovered[i].manifest;
        // depends_on: exact plugin names
        for dep in &m.depends_on {
            if let Some(&j) = idx.get(dep.as_str()) {
                deps[i].push(j);
            }
        }
        // requires: contracts -> any provider
        for req in &m.requires {
            if core_contracts.contains(&req.as_str()) {
                continue; // the core provides it; no edge
            }
            for (j, prov) in provides.iter().enumerate() {
                if prov.contains(&req.as_str()) && j != i {
                    deps[i].push(j);
                }
            }
        }
    }
    // Kahn's algorithm (a topological sort). `indeg[i]` = how many of
    // i's deps are not yet ordered. A stack (`ready`) gives a valid
    // topological order (the deps before the dependents)
    let mut indeg: Vec<usize> = deps.iter().map(|d| d.len()).collect();
    let mut order: Vec<usize> = Vec::new();
    let mut ready: Vec<usize> = (0..n).filter(|&i| indeg[i] == 0).collect();
    while let Some(i) = ready.pop() {
        order.push(i);
        // decrement the indegree of every plugin that depends on i
        for j in 0..n {
            if deps[j].contains(&i) {
                indeg[j] -= 1;
                if indeg[j] == 0 && !order.contains(&j) && !ready.contains(&j) {
                    ready.push(j);
                }
            }
        }
    }
    // a plugin not in `order` is in a cycle (or depends on a cycle):
    // leave it out, log it
    for (i, d) in discovered.iter().enumerate() {
        if !order.contains(&i) {
            log(&format!(
                "plugin: '{}' not loaded (a dependency cycle or an unsatisfied contract)",
                d.name
            ));
        }
    }
    order
        .into_iter()
        .map(|i| discovered[i].name.clone())
        .collect()
}

/// 5.53: discover + load ALL the plugins in the plugins dir (the
/// daemon's start + the plugin_reload tool call this). Each subdir is
/// a plugin. Step 5: the manifests are read first, the plugins are
/// ordered topologically (dependencies + contracts first), and each
/// is loaded in that order. A failed plugin is logged and left out
/// (fail-soft, like the MCPs — the house never falls). `core_contracts`
/// is the set of contracts the CORE provides (today: "db")
pub fn load_all_plugins(
    reg: &mut PluginRegistry,
    data_dir: &Path,
    core_contracts: &[&str],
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
    // discover: read every subdir's manifest (a missing/corrupt
    // manifest is a failure for that plugin, fail-soft)
    let mut discovered: Vec<DiscoveredPlugin> = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown")
            .to_string();
        match PluginManifest::read(&p) {
            Ok(manifest) => discovered.push(DiscoveredPlugin { dir: p, name, manifest }),
            Err(e) => reg.record_failure(&name, &e, log),
        }
    }
    // order: dependencies + contracts first (the topological sort)
    let order = topo_order_plugins(&discovered, core_contracts, log);
    // load in the order (the deps are already in the registry, so a
    // plugin's `requires` is satisfied by then)
    for name in &order {
        let d = discovered.iter().find(|d| &d.name == name).unwrap();
        match load_plugin_from_dir(&d.dir, log) {
            Ok((plugin, manifest)) => {
                let provides_db = manifest.provides.iter().any(|c| c == "db");
                reg.register(plugin, manifest, log);
                // step 5: if this plugin PROVIDES the "db" contract,
                // open its DB (db_init) and keep its FFI function
                // pointers for the plugins that require "db"
                if provides_db {
                    match init_db_plugin(&d.dir, data_dir, log) {
                        Ok(ffi) => {
                            reg.set_db_ffi(ffi);
                            log(&format!(
                                "plugin: '{name}' provides the db contract (the DB is open)"
                            ));
                        }
                        Err(e) => {
                            log(&format!("plugin: '{name}' db_init failed: {e}"));
                        }
                    }
                }
            }
            Err(e) => reg.record_failure(name.as_str(), e.as_str(), log),
        }
    }
}

/// 5.53 step 5: open the DB plugin's database + read its FFI function
/// pointers. The DB plugin exports `db_init` (open the DB + run the
/// migrations), `db_query`, `db_exec`, `db_free` (the same signatures
/// a postgres DB plugin would — the contract, not the plugin, is the
/// dependency). The core calls `db_init` ONCE (with the data dir) and
/// keeps the function pointers in the registry (the PluginEnv for the
/// dependent plugins)
fn init_db_plugin(dir: &Path, data_dir: &Path, log: &dyn Fn(&str)) -> Result<DbFfi, String> {
    // the dylib's name (the same convention as load_plugin_from_dir)
    let dylib_name = dylib_file_name(dir);
    let dylib_path = dir.join("target").join("release").join(&dylib_name);
    let lib = unsafe { libloading::Library::new(&dylib_path) }
        .map_err(|e| format!("the db dylib could not be loaded: {e}"))?;
    // db_init(data_dir_ptr, data_dir_len) -> i32
    type DbInitFn = unsafe extern "C" fn(*const u8, usize) -> i32;
    let db_init: libloading::Symbol<DbInitFn> =
        unsafe { lib.get(b"db_init") }
            .map_err(|e| format!("the db dylib does not export db_init: {e}"))?;
    // db_query / db_exec / db_free (the contract's signatures)
    type DbQueryFn = unsafe extern "C" fn(
        *mut u8,
        *const u8,
        usize,
        *const u8,
        usize,
    ) -> *mut u8;
    type DbExecFn = unsafe extern "C" fn(*mut u8, *const u8, usize, *const u8, usize) -> i64;
    type DbFreeFn = unsafe extern "C" fn(*mut u8);
    let db_query: libloading::Symbol<DbQueryFn> =
        unsafe { lib.get(b"db_query") }
            .map_err(|e| format!("the db dylib does not export db_query: {e}"))?;
    let db_exec: libloading::Symbol<DbExecFn> =
        unsafe { lib.get(b"db_exec") }
            .map_err(|e| format!("the db dylib does not export db_exec: {e}"))?;
    let db_free: libloading::Symbol<DbFreeFn> =
        unsafe { lib.get(b"db_free") }
            .map_err(|e| format!("the db dylib does not export db_free: {e}"))?;
    // open the DB (the migrations run here, ONCE)
    let dd = data_dir.as_os_str().as_encoded_bytes();
    let rc = unsafe { (*db_init)(dd.as_ptr(), dd.len()) };
    if rc != 0 {
        return Err("db_init returned non-zero (the DB did not open)".to_string());
    }
    // the opaque DB pointer: the DB plugin owns its connection; the
    // core passes a null pointer (the DB plugin's query/exec use its
    // own static connection, so the `db` arg is opaque/ignored)
    let ffi = DbFfi {
        query: *db_query as *mut u8,
        exec: *db_exec as *mut u8,
        free: *db_free as *mut u8,
        ptr: std::ptr::null_mut(),
    };
    // keep the Library alive (the dylib must not be unloaded while its
    // function pointers are in use)
    std::mem::forget(lib);
    log(&format!("plugin: db initialized from {}", dylib_path.display()));
    Ok(ffi)
}

/// 5.53: reload the plugins (the plugin_reload tool). Unloads the
/// current ones (by replacing the registry) and loads fresh from the
/// dir. The daemon's registry is behind a Mutex (the reload takes the
/// write lock)
pub fn reload_plugins(
    reg: &mut PluginRegistry,
    data_dir: &Path,
    core_contracts: &[&str],
    log: &dyn Fn(&str),
) -> (usize, usize) {
    // clear the current plugins (the Arcs drop; the dylibs stay loaded
    // for the process's lifetime, but the registry no longer uses them)
    *reg = PluginRegistry::new();
    load_all_plugins(reg, data_dir, core_contracts, log);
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
        reg.register(Arc::new(HelloPlugin), PluginManifest::default(), &|_: &str| {});
        let tools = reg.tools();
        assert_eq!(tools.len(), 1, "the hello plugin gives one tool");
        assert_eq!(tools[0].name, "hello");
    }

    #[test]
    fn the_toy_plugin_calls_hello() {
        let dir = tmp_data_dir("hello");
        let mut reg = PluginRegistry::new();
        reg.register(Arc::new(HelloPlugin), PluginManifest::default(), &|_: &str| {});
        let env = env_with(&dir);
        let res = reg.plugin_for("hello").unwrap().call("hello", &json!({"nome": "nos"}), &env);
        assert!(res.is_material(), "hello is a material result");
        assert!(res.text().contains("nos"), "the greeting names the user");
        // an unknown tool is an error (the loop continues, the model adapts)
        let bad = reg.plugin_for("hello").unwrap().call("nao_existe", &json!({}), &env);
        assert!(!bad.is_material(), "an unknown tool is not material");
    }

    /// 8c: the per-plugin METRICS count the calls + the errors (the
    /// auto-improvement's feedback). A material call is not an error;
    /// an Error result is
    #[test]
    fn the_metrics_count_calls_and_errors() {
        let dir = tmp_data_dir("metrics");
        let mut reg = PluginRegistry::new();
        reg.register(Arc::new(HelloPlugin), PluginManifest::default(), &|_: &str| {});
        let env = env_with(&dir);
        // before any call: zero
        let m = reg.metrics_for("hello").unwrap();
        assert_eq!(m["calls"], 0);
        assert_eq!(m["errors"], 0);
        // a material call (not an error)
        reg.plugin_for("hello").unwrap().call("hello", &json!({"nome": "nos"}), &env);
        let m = reg.metrics_for("hello").unwrap();
        assert_eq!(m["calls"], 1, "the material call is counted");
        assert_eq!(m["errors"], 0, "a material call is not an error");
        // an error call (the unknown tool)
        reg.plugin_for("hello").unwrap().call("nao_existe", &json!({}), &env);
        let m = reg.metrics_for("hello").unwrap();
        assert_eq!(m["calls"], 2, "the error call is counted too");
        assert_eq!(m["errors"], 1, "the error call is an error");
    }

    /// 8c: DISABLE removes a plugin from the registry (its tools
    /// disappear) WITHOUT a restart. The DB provider is refused
    #[test]
    fn disable_removes_the_plugin_and_refuses_the_db_provider() {
        let mut reg = PluginRegistry::new();
        reg.register(Arc::new(HelloPlugin), PluginManifest::default(), &|_: &str| {});
        assert_eq!(reg.names().len(), 1);
        // disabling the hello plugin removes it (1 tool)
        let tools = reg.disable("hello", &|_: &str| {}).unwrap();
        assert_eq!(tools, 1, "the hello plugin had one tool");
        assert!(reg.names().is_empty(), "the plugin is gone");
        assert!(reg.tools().is_empty(), "its tools are gone");
        // disabling a plugin that is not loaded is a clean error
        assert!(reg.disable("hello", &|_: &str| {}).is_err());
        // the DB provider is refused: a plugin that provides "db"
        // cannot be disabled (it would break the plugins that use it)
        let mut reg2 = PluginRegistry::new();
        let manifest = PluginManifest {
            name: "dbfake".to_string(),
            version: String::new(),
            provides: vec!["db".to_string()],
            requires: Vec::new(),
            depends_on: Vec::new(),
        };
        reg2.register(Arc::new(HelloPlugin), manifest, &|_: &str| {});
        // rename: the HelloPlugin's name is "hello", but it PROVIDES
        // "db" — the refusal is by the provided contract, not the name
        assert!(reg2.disable("hello", &|_: &str| {}).is_err());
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

    /// step 5: a manifest reads its provides/requires/depends_on
    #[test]
    fn the_manifest_reads_provides_requires_depends() {
        let dir = tmp_data_dir("manifest");
        std::fs::write(
            dir.join("plugin.toml"),
            "name = \"x\"\nversion = \"1\"\nprovides = [\"a\", \"b\"]\nrequires = [\"db\"]\ndepends_on = [\"y\"]\n",
        )
        .unwrap();
        let m = PluginManifest::read(&dir).unwrap();
        assert_eq!(m.name, "x");
        assert_eq!(m.provides, vec!["a", "b"]);
        assert_eq!(m.requires, vec!["db"]);
        assert_eq!(m.depends_on, vec!["y"]);
    }

    /// step 5: a missing manifest = a self-contained plugin (no deps)
    #[test]
    fn a_missing_manifest_is_self_contained() {
        let dir = tmp_data_dir("manifest-empty");
        let m = PluginManifest::read(&dir).unwrap();
        assert!(m.provides.is_empty());
        assert!(m.requires.is_empty());
        assert!(m.depends_on.is_empty());
    }

    /// step 5: the topological order puts the dependency BEFORE its
    /// dependent (by name, and by contract)
    #[test]
    fn the_topo_order_puts_dependencies_first() {
        let db = DiscoveredPlugin {
            dir: PathBuf::from("db"),
            name: "db-sqlite".to_string(),
            manifest: PluginManifest {
                name: "db-sqlite".into(),
                version: "1".into(),
                provides: vec!["db".into()],
                requires: vec![],
                depends_on: vec![],
            },
        };
        let fin = DiscoveredPlugin {
            dir: PathBuf::from("fin"),
            name: "financas".to_string(),
            manifest: PluginManifest {
                name: "financas".into(),
                version: "1".into(),
                provides: vec!["financas".into()],
                requires: vec!["db".into()],
                depends_on: vec![],
            },
        };
        // the financial plugin comes FIRST in the list, but the DB
        // must load first (it satisfies the "db" contract)
        let discovered = vec![fin.clone(), db.clone()];
        let order = topo_order_plugins(&discovered, &[], &|_: &str| {});
        assert_eq!(order, vec!["db-sqlite", "financas"], "the DB (the contract's provider) loads before the financial plugin: {order:?}");
    }

    /// step 5: a contract satisfied by the CORE is not an edge (the
    /// plugin loads even with no DB plugin)
    #[test]
    fn a_core_contract_is_not_a_dependency_edge() {
        let fin = DiscoveredPlugin {
            dir: PathBuf::from("fin"),
            name: "financas".to_string(),
            manifest: PluginManifest {
                name: "financas".into(),
                version: "1".into(),
                provides: vec!["financas".into()],
                requires: vec!["db".into()],
                depends_on: vec![],
            },
        };
        // the core provides "db": the financial plugin loads alone
        let discovered = vec![fin];
        let order = topo_order_plugins(&discovered, &["db"], &|_: &str| {});
        assert_eq!(order, vec!["financas"], "a core-satisfied contract is not an edge: {order:?}");
    }

    /// step 5: a dependency cycle leaves the plugins in it out (the
    /// house never falls)
    #[test]
    fn a_dependency_cycle_is_left_out() {
        let a = DiscoveredPlugin {
            dir: PathBuf::from("a"),
            name: "a".to_string(),
            manifest: PluginManifest {
                name: "a".into(),
                version: "1".into(),
                provides: vec![],
                requires: vec![],
                depends_on: vec!["b".into()],
            },
        };
        let b = DiscoveredPlugin {
            dir: PathBuf::from("b"),
            name: "b".to_string(),
            manifest: PluginManifest {
                name: "b".into(),
                version: "1".into(),
                provides: vec![],
                requires: vec![],
                depends_on: vec!["a".into()],
            },
        };
        let discovered = vec![a, b];
        let order = topo_order_plugins(&discovered, &[], &|_: &str| {});
        assert!(order.is_empty(), "a cycle is left out (the house never falls): {order:?}");
    }

    /// step 5: a hard dependency (depends_on by name) loads first
    #[test]
    fn a_hard_dependency_loads_first() {
        let base = DiscoveredPlugin {
            dir: PathBuf::from("base"),
            name: "base".to_string(),
            manifest: PluginManifest {
                name: "base".into(),
                version: "1".into(),
                provides: vec![],
                requires: vec![],
                depends_on: vec![],
            },
        };
        let app = DiscoveredPlugin {
            dir: PathBuf::from("app"),
            name: "app".to_string(),
            manifest: PluginManifest {
                name: "app".into(),
                version: "1".into(),
                provides: vec![],
                requires: vec![],
                depends_on: vec!["base".into()],
            },
        };
        let discovered = vec![app.clone(), base.clone()];
        let order = topo_order_plugins(&discovered, &[], &|_: &str| {});
        assert_eq!(order, vec!["base", "app"], "a hard dependency loads first: {order:?}");
    }

}
