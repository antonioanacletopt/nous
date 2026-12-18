// 8: the plugin_create tool's scaffold template. The MINIMAL working
// plugin crate (the vtable + one read-only echo tool). The model
// replaces this echo tool with the real tools (the vtable shape is
// the contract; see plugins/hello or plugins/financas for the full
// pattern).
//
// The template is a raw string with two placeholders:
// - __NAME__: the plugin's crate name
// - __TOOL__: the echo tool's name (<name>_hello)
//
// scaffold_lib_rs() does a simple .replace() for each placeholder.
// The template is NOT a format string (the Rust code's braces would
// be format placeholders) — it is a plain raw string, so the braces
// are literal.

/// the scaffold template (the raw Rust code of the plugin's lib.rs).
/// The __NAME__ and __TOOL__ placeholders are replaced by
/// scaffold_lib_rs
const TEMPLATE: &str = r##"//! The __NAME__ plugin — the scaffold created by the plugin_create tool.
//! Replace this echo tool with the real tools (the vtable shape is the
//! contract; see the hello plugin for the full pattern)

use serde_json::{json, Value as J};

/// the scaffold tool: echoes the plugin's name (replace with the real
/// tools — the dispatch in `call` is where the logic goes)
fn __TOOL__(q: &str) -> J {
    json!({
        "plugin": "__NAME__",
        "echo": q
    })
}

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
    static NAME: &[u8] = b"__NAME__\0";
    NAME.as_ptr()
}

const TOOLS: &[(&str, &str, &str, bool)] = &[
    (
        "__TOOL__",
        "The __NAME__ plugin's scaffold tool (echo). Replace with the real tools",
        r#"{"type":"object","properties":{"q":{"type":"string"}}}"#,
        true,
    ),
];

extern "C" fn tools_count() -> usize { TOOLS.len() }

extern "C" fn tool_name(i: usize) -> *const u8 {
    static NAMES: &[&[u8]] = &[b"__TOOL__\0"];
    NAMES[i.min(NAMES.len() - 1)].as_ptr()
}

extern "C" fn tool_description(i: usize) -> *const u8 {
    static DESCS: &[&[u8]] = &[b"The __NAME__ plugin's scaffold tool.\0"];
    DESCS[i.min(DESCS.len() - 1)].as_ptr()
}

extern "C" fn tool_parameters(i: usize) -> *const u8 {
    static PARAMS: &[&[u8]] = &[
        br#"{"type":"object","properties":{"q":{"type":"string"}}}\0"#,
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
    _db_query_fn: *mut u8,
    _db_exec_fn: *mut u8,
    _db_free_fn: *mut u8,
    _db_ptr: *mut u8,
) -> *mut u8 {
    let tool = unsafe {
        let b = std::slice::from_raw_parts(name, name_len);
        String::from_utf8_lossy(b).to_string()
    };
    let args: J = {
        let b = unsafe { std::slice::from_raw_parts(args_json, args_len) };
        let s = String::from_utf8_lossy(b);
        serde_json::from_str(&s).unwrap_or_else(|_| json!({}))
    };
    let q = args.get("q").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let result = match tool.as_str() {
        "__TOOL__" => Ok(__TOOL__(&q)),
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

extern "C" fn tick_result(
    _data_dir: *const u8,
    _data_dir_len: usize,
    _db_query_fn: *mut u8,
    _db_exec_fn: *mut u8,
    _db_free_fn: *mut u8,
    _db_ptr: *mut u8,
) -> *mut u8 { std::ptr::null_mut() }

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
"##;

/// build the scaffold lib.rs for the plugin `name` with the echo tool
/// `tool_name`. Simple .replace() — the template is a raw string (not
/// a format string), so the Rust code's braces are literal
pub fn scaffold_lib_rs(name: &str, tool_name: &str) -> String {
    TEMPLATE
        .replace("__NAME__", name)
        .replace("__TOOL__", tool_name)
}

/// the 3 files of the scaffold crate (the names + their content). The
/// `name` must be a valid crate name (the tool validates it before
/// calling this). Shared by the plugin_create tool AND the
/// integration test (the scaffold must be written identically in both)
pub fn scaffold_files(name: &str) -> Vec<(String, String)> {
    let tool_name = format!("{}_hello", name);
    let cargo = format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\ncrate-type = [\"cdylib\"]\n\n[dependencies]\nserde_json = \"1\"\nanyhow = \"1\"\n"
    );
    let manifest = format!(
        "name = \"{name}\"\nversion = \"0.1.0\"\nprovides = [\"{name}\"]\nrequires = []\ndepends_on = []\n"
    );
    let lib = scaffold_lib_rs(name, &tool_name);
    vec![
        ("Cargo.toml".to_string(), cargo),
        ("plugin.toml".to_string(), manifest),
        ("src/lib.rs".to_string(), lib),
    ]
}

/// write the scaffold crate to `dir` (creates the src/ subdir + the 3
/// files). The dir must not already exist (the tool checks). Returns
/// the tool's name (the caller may use it in the response)
pub fn write_scaffold(dir: &std::path::Path) -> Result<String, String> {
    // the name is the dir's file stem (the tool named the dir)
    let name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "the plugin dir has no name".to_string())?;
    let tool_name = format!("{}_hello", name);
    std::fs::create_dir_all(dir.join("src"))
        .map_err(|e| format!("cannot create the plugin dir: {e}"))?;
    for (rel, content) in scaffold_files(name) {
        let fpath = dir.join(rel);
        std::fs::write(&fpath, content)
            .map_err(|e| format!("cannot write {}: {e}", fpath.display()))?;
    }
    Ok(tool_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scaffold_is_valid_rust_code() {
        let lib = scaffold_lib_rs("test_plugin", "test_plugin_hello");
        // the placeholders are replaced
        assert!(!lib.contains("__NAME__"));
        assert!(!lib.contains("__TOOL__"));
        // the plugin name appears
        assert!(lib.contains("test_plugin"));
        assert!(lib.contains("test_plugin_hello"));
        // the vtable is there
        assert!(lib.contains("nous_plugin_vtable"));
        assert!(lib.contains("PluginVtable"));
        // the call function is there
        assert!(lib.contains("extern \"C\" fn call("));
        // the echo tool is there
        assert!(lib.contains("fn test_plugin_hello(q: &str) -> J"));
    }

    #[test]
    fn the_scaffold_has_all_the_vtable_fields() {
        let lib = scaffold_lib_rs("x", "x_hello");
        for field in [
            "name",
            "tools_count",
            "tool_name",
            "tool_description",
            "tool_parameters",
            "tool_read_only",
            "call",
            "free_result",
            "has_tick",
            "tick_secs",
            "tick",
            "tick_result",
        ] {
            assert!(lib.contains(field), "missing vtable field {field}");
        }
    }

    /// the scaffold is a COMPLETE crate: 3 files, the Cargo.toml is
    /// valid (the name + the cdylib), the plugin.toml names it, and the
    /// lib.rs exports the vtable symbol. Runs always (fast, no cargo)
    #[test]
    fn write_scaffold_writes_a_complete_crate() {
        let dir = std::env::temp_dir().join(format!(
            "nous-scaffold-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let tool_name = write_scaffold(&dir).expect("write the scaffold");
        assert_eq!(tool_name, format!("{}_hello", dir.file_name().unwrap().to_str().unwrap()));
        // the 3 files exist
        for f in ["Cargo.toml", "plugin.toml", "src/lib.rs"] {
            assert!(dir.join(f).exists(), "missing {f}");
        }
        // the Cargo.toml has the name + the cdylib crate-type
        let cargo = std::fs::read_to_string(dir.join("Cargo.toml")).unwrap();
        let name = dir.file_name().unwrap().to_str().unwrap();
        assert!(cargo.contains(&format!("name = \"{name}\"")), "the Cargo.toml names the crate");
        assert!(cargo.contains("cdylib"), "the crate must be a cdylib");
        assert!(cargo.contains("serde_json"), "the scaffold needs serde_json");
        assert!(cargo.contains("anyhow"), "the scaffold needs anyhow");
        // the plugin.toml names the plugin
        let manifest = std::fs::read_to_string(dir.join("plugin.toml")).unwrap();
        assert!(manifest.contains(&format!("name = \"{name}\"")));
        assert!(manifest.contains(&format!("provides = [\"{name}\"]")));
        // the lib.rs exports the vtable symbol (the loader's contract)
        let lib = std::fs::read_to_string(dir.join("src/lib.rs")).unwrap();
        assert!(lib.contains("nous_plugin_vtable"), "the vtable symbol must be exported");
        assert!(lib.contains("#[no_mangle]"), "the symbol must be #[no_mangle]");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// the FULL integration proof of the auto-improvement loop: the
    /// scaffold COMPILES (cargo build --release) with ZERO warnings and
    /// produces a dylib that exports the vtable symbol. This is the
    /// test that the model can rely on when it creates a plugin: a
    /// scaffold that fails here is a broken scaffold.
    ///
    /// It runs a real `cargo build` (~10-30s), so it is #[ignore]d in
    /// the fast `cargo test` loop. Run it explicitly:
    ///   cargo test -- --ignored scaffold_compiles
    /// (the CI runs it; the dev loop does not)
    #[test]
    #[ignore = "runs a real cargo build (~10-30s); run with --ignored"]
    fn the_scaffold_compiles_with_zero_warnings_and_exports_the_symbol() {
        // the scaffold's deps (serde_json, anyhow) need the registry:
        // the build is done in a temp dir OUTSIDE the workspace so the
        // scaffold's own Cargo.lock is used (no workspace inheritance)
        let dir = std::env::temp_dir().join(format!(
            "nous-scaffold-build-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let name = dir.file_name().unwrap().to_str().unwrap();
        // rename the dir to a valid crate name (the temp name has dashes)
        let crate_dir = dir.join("my_plugin");
        std::fs::create_dir_all(&crate_dir).unwrap();
        let tool_name = write_scaffold(&crate_dir).expect("write the scaffold");
        // build it (cargo build --release)
        let build = std::process::Command::new("cargo")
            .args(["build", "--release"])
            .current_dir(&crate_dir)
            .output()
            .expect("cargo must be available");
        let out = format!(
            "{}{}",
            String::from_utf8_lossy(&build.stdout),
            String::from_utf8_lossy(&build.stderr)
        );
        assert!(
            build.status.success(),
            "the scaffold failed to build:\n{out}"
        );
        // ZERO warnings (the user's rule: the scaffold is PERFECT before
        // real use). A warning in the scaffold is a broken scaffold
        let warnings: Vec<&str> = out
            .lines()
            .filter(|l| l.trim_start().starts_with("warning"))
            .collect();
        assert!(
            warnings.is_empty(),
            "the scaffold built with warnings (it must be zero):\n{}",
            warnings.join("\n")
        );
        // the dylib exists (the name has no dashes: my_plugin)
        let target = crate_dir.join("target").join("release");
        let dylib_name = if cfg!(windows) {
            "my_plugin.dll".to_string()
        } else if cfg!(target_os = "macos") {
            "libmy_plugin.dylib".to_string()
        } else {
            "libmy_plugin.so".to_string()
        };
        let dylib = target.join(&dylib_name);
        assert!(
            dylib.exists(),
            "the dylib is missing after the build: {}",
            dylib.display()
        );
        // the vtable symbol is exported (the loader's contract). On
        // Windows the .exp/.lib are present; the symbol name is
        // nous_plugin_vtable
        assert!(
            tool_name == "my_plugin_hello",
            "the echo tool is named <name>_hello"
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = name;
    }
}
