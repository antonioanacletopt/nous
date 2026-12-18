//! The HELLO toy plugin (docs/plugins.md, step 1+2). It proves the
//! dylib loader end-to-end: the core discovers this crate in
//! data/plugins/hello/, compiles it (cargo build --release), loads it
//! (libloading), reads the vtable, and dispatches its tool.
//!
//! The plugin gives ONE tool (hello) that returns a greeting. It takes
//! an optional "nome" argument (the name to greet).
//!
//! The vtable (the FFI's contract): the first field is `name` (a
//! NUL-terminated C string). The core reads it to validate the vtable
//! before trusting the rest.

/// the plugin's vtable (the FFI's shape). The core reads this from the
/// pointer the `nous_plugin_vtable` symbol returns. The fields are
/// extern "C" fns (the ABI is stable across the dylib boundary)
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

/// the plugin's name (a 'static NUL-terminated C string)
extern "C" fn plugin_name() -> *const u8 {
    static NAME: [u8; 6] = *b"hello\0";
    NAME.as_ptr()
}

/// the number of tools the plugin gives
extern "C" fn tools_count() -> usize {
    1
}

/// the tool's name (a 'static NUL-terminated C string)
extern "C" fn tool_name(_i: usize) -> *const u8 {
    static NAME: [u8; 6] = *b"hello\0";
    NAME.as_ptr()
}

/// the tool's description (a 'static NUL-terminated C string)
extern "C" fn tool_description(_i: usize) -> *const u8 {
    static DESC: &[u8] = b"The plugin's HELLO (the toy that proves the dylib loader). Returns a greeting. Use it to confirm that the plugin system is alive end-to-end (docs/plugins.md, step 1+2).\0";
    DESC.as_ptr()
}

/// the tool's parameters (a 'static NUL-terminated JSON string)
extern "C" fn tool_parameters(_i: usize) -> *const u8 {
    static PARAMS: &[u8] = b"{\"type\":\"object\",\"properties\":{\"nome\":{\"type\":\"string\",\"description\":\"the name to greet (optional)\"}}}\0";
    PARAMS.as_ptr()
}

/// the tool is read-only (it does not modify state)
extern "C" fn tool_read_only(_i: usize) -> bool {
    true
}

/// the plugin's call (the core dispatches the tool here). Returns a
/// heap-allocated NUL-terminated C string. The first byte is the kind:
/// 0 = Material, 1 = Empty, 2 = Error; the rest is the text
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
    // read the tool's name
    let tool = unsafe {
        let b = std::slice::from_raw_parts(name, name_len);
        String::from_utf8_lossy(b).to_string()
    };
    if tool != "hello" {
        let msg = format!("2error: unknown tool '{tool}'");
        return allocate_result(&msg);
    }
    // read the args
    let args: serde_json::Value = {
        let b = unsafe { std::slice::from_raw_parts(args_json, args_len) };
        let s = String::from_utf8_lossy(b);
        serde_json::from_str(&s).unwrap_or_else(|_| serde_json::json!({}))
    };
    let nome = args
        .get("nome")
        .and_then(|n| n.as_str())
        .unwrap_or("mundo");
    // the greeting (Material: kind byte '0' + the text)
    let msg = format!(
        "0Hello, {nome}! The dylib plugin system is alive end-to-end \
(discover + compile + libloading + dispatch all worked). \
This is the toy hello plugin from docs/plugins.md."
    );
    allocate_result(&msg)
}

/// free a result (the core calls this after reading the result string)
extern "C" fn free_result(p: *mut u8) {
    if p.is_null() {
        return;
    }
    // the result is a raw allocation (std::alloc::Layout). The first
    // 8 bytes are the length of the data (the NUL-terminated byte
    // string). The total allocation size is 8 + length. The core
    // reads the data and frees it here (same allocator)
    // SAFETY: p is a valid pointer to an allocation made by
    // allocate_result with the correct Layout
    unsafe {
        use std::alloc::{dealloc, Layout};
        let len = *(p as *const usize);
        let total = std::mem::size_of::<usize>() + len;
        let layout = Layout::from_size_align(total, 1).unwrap();
        dealloc(p, layout);
    }
}

/// the plugin has no tick
extern "C" fn has_tick() -> bool {
    false
}

/// the tick's frequency (unused: has_tick is false)
extern "C" fn tick_secs() -> u64 {
    0
}

/// the tick (unused: has_tick is false)
extern "C" fn tick(
    _data_dir: *const u8,
    _data_dir_len: usize,
    _db_query_fn: *mut u8,
    _db_exec_fn: *mut u8,
    _db_free_fn: *mut u8,
    _db_ptr: *mut u8,
) {}

/// allocate a result string (a NUL-terminated C string on the heap).
/// The format: a (len, data) pair where len is a usize and data is a
/// NUL-terminated byte string. The core reads the data and frees it
/// through free_result (same allocator, std::alloc)
fn allocate_result(msg: &str) -> *mut u8 {
    use std::alloc::{alloc_zeroed, Layout};
    let data_len = msg.len() + 1; // +1 for NUL
    let total = std::mem::size_of::<usize>() + data_len;
    let layout = Layout::from_size_align(total, 1).unwrap();
    // SAFETY: the layout is valid (non-zero size, valid alignment)
    let ptr = unsafe { alloc_zeroed(layout) };
    if ptr.is_null() {
        std::alloc::handle_alloc_error(layout);
    }
    // write the length
    unsafe {
        (ptr as *mut usize).write(msg.len() + 1); // data length (incl NUL)
        ptr.add(std::mem::size_of::<usize>())
            .copy_from_nonoverlapping(msg.as_ptr(), msg.len());
        *ptr.add(std::mem::size_of::<usize>() + msg.len()) = 0; // NUL
    }
    ptr
}

/// the vtable (the FFI's contract). The core reads this from the
/// `nous_plugin_vtable` symbol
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

/// the export symbol the core's loader looks for. Returns a pointer
/// to the vtable (cast to *const u8 for FFI safety)
#[no_mangle]
pub extern "C" fn nous_plugin_vtable() -> *const u8 {
    std::ptr::addr_of!(VTABLE).cast::<u8>()
}
