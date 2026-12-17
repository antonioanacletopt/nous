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

use std::path::Path;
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
