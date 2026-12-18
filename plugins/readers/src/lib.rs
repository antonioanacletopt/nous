//! The READERS plugin (docs/plugins.md, step 7). The PDF reading
//! (the read_pdf tool's door). The code is PURE RUST (pdf-extract):
//! no external process, no Windows-only API — the same code runs on
//! Windows and Linux.
//!
//! The plugin provides the `read_pdf` tool: the model's eyes on any
//! PDF (the statements, the contracts, the invoices). The result is
//! the text (capped by the core: the prompt is not a dump).

use serde_json::{json, Value as J};

// ------------------------------------------------------------------
// The PDF reading (moved from the core's src/pdf.rs)
// ------------------------------------------------------------------

/// the text of a PDF, page by page. The layout order of the
/// statements (the columns' lines) survives the extraction —
/// that is what the parser eats.
fn extract_pages(path: &str) -> anyhow::Result<Vec<String>> {
    // 5.17 (500 fix): pdf-extract can PANIC on unusual PDFs instead of
    // returning an error — MEASURED: a bank statement with the legacy
    // "StandardEncoding" encoding aborts the reader's thread. The
    // panic is caught and turned into a readable error: the tool
    // reports it, the model tells the user, the ask survives
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        pdf_extract::extract_text_by_pages(path)
    })) {
        Ok(r) => r.map_err(|e| anyhow::anyhow!("pdf: {e}")),
        Err(_) => Err(anyhow::anyhow!(
            "pdf: o formato deste ficheiro e invulgar e o leitor falhou \
sem recuperar ({path}) — converte para um PDF normal e tenta de novo"
        )),
    }
}

/// the whole file's text (the pages joined by a blank line).
fn extract_text(path: &str) -> anyhow::Result<String> {
    Ok(extract_pages(path)?.join("\n\n"))
}

/// the read_pdf tool: the model's eyes on any PDF. The result is
/// the text (the core caps it: READ_PDF_CAP = 20_000 chars). The
/// path is ABSOLUTE (the core resolves the relative path before
/// calling the plugin)
fn read_pdf(path: &str) -> anyhow::Result<J> {
    let text = extract_text(path)?;
    Ok(json!({
        "path": path,
        "text": text,
        "chars": text.len()
    }))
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
    static NAME: [u8; 8] = *b"readers\0";
    NAME.as_ptr()
}

const TOOLS: &[(&str, &str, &str, bool)] = &[
    (
        "read_pdf",
        "Extracts the TEXT of a PDF file (bank statements, contracts, invoices, any document). Use when you need to READ a .pdf; the path may be absolute. The result is capped (long statements are cut at the end). To IMPORT a statement's lines into the finances use fin_ingest (it stores everything in the database); use this tool to read the document with your own eyes.",
        r#"{"type":"object","properties":{"path":{"type":"string","description":"the path of the .pdf file (absolute or relative to the working directory)"}},"required":["path"]}"#,
        true,
    ),
];

extern "C" fn tools_count() -> usize {
    TOOLS.len()
}

extern "C" fn tool_name(i: usize) -> *const u8 {
    static NAMES: &[&[u8]] = &[b"read_pdf\0"];
    NAMES[i.min(NAMES.len() - 1)].as_ptr()
}

extern "C" fn tool_description(i: usize) -> *const u8 {
    static DESCS: &[&[u8]] = &[
        b"Extracts the TEXT of a PDF file.\0",
    ];
    DESCS[i.min(DESCS.len() - 1)].as_ptr()
}

extern "C" fn tool_parameters(i: usize) -> *const u8 {
    static PARAMS: &[&[u8]] = &[
        br#"{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}\0"#,
    ];
    PARAMS[i.min(PARAMS.len() - 1)].as_ptr()
}

extern "C" fn tool_read_only(i: usize) -> bool {
    TOOLS[i.min(TOOLS.len() - 1)].3
}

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
    let opt = |k: &str| -> Option<String> {
        args.get(k)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    let result: anyhow::Result<J> = match tool.as_str() {
        "read_pdf" => read_pdf(&opt("path").unwrap_or_default()),
        _ => Err(anyhow::anyhow!("unknown tool '{tool}'")),
    };
    match result {
        Ok(v) => allocate_result(&format!("0{v}")),
        Err(e) => allocate_result(&format!("2error: {e}")),
    }
}

extern "C" fn free_result(p: *mut u8) {
    if p.is_null() {
        return;
    }
    unsafe {
        use std::alloc::{dealloc, Layout};
        let len = *(p as *const usize);
        let total = std::mem::size_of::<usize>() + len;
        let layout = Layout::from_size_align(total, 1).unwrap();
        dealloc(p, layout);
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
) {}

extern "C" fn tick_result(
    _data_dir: *const u8,
    _data_dir_len: usize,
    _db_query_fn: *mut u8,
    _db_exec_fn: *mut u8,
    _db_free_fn: *mut u8,
    _db_ptr: *mut u8,
) -> *mut u8 {
    std::ptr::null_mut()
}

fn allocate_result(msg: &str) -> *mut u8 {
    use std::alloc::{alloc_zeroed, Layout};
    let data_len = msg.len() + 1;
    let total = std::mem::size_of::<usize>() + data_len;
    let layout = Layout::from_size_align(total, 1).unwrap();
    let ptr = unsafe { alloc_zeroed(layout) };
    if ptr.is_null() {
        std::alloc::handle_alloc_error(layout);
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_pdf(name: &str, lines: &[&str]) -> std::path::PathBuf {
        // a minimal valid pdf (1 page, one line of text per item).
        // The xref offsets are computed, so the file is valid by
        // construction
        let mut content = String::from("BT /F1 10 Tf 40 760 Td 12 TL\n");
        for t in lines {
            let e: String = t
                .chars()
                .map(|c| match c {
                    '(' => "\\(".to_string(),
                    ')' => "\\)".to_string(),
                    '\\' => "\\\\".to_string(),
                    _ => c.to_string(),
                })
                .collect();
            content.push_str(&format!("({e}) Tj T*\n"));
        }
        content.push_str("ET");
        let font = "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>";
        let objects: Vec<String> = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
               /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>"
                .to_string(),
            format!("<< /Length {} >>\nstream\n{}\nendstream", content.len(), content),
            font.to_string(),
        ];
        let mut out: Vec<u8> = b"%PDF-1.4\n".to_vec();
        let mut offsets: Vec<usize> = vec![0];
        for (i, obj) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", i + 1, obj).as_bytes());
        }
        let xref_pos = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for o in &offsets[1..] {
            out.extend_from_slice(format!("{:010} 00000 n \n", o).as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
                objects.len() + 1,
                xref_pos
            )
            .as_bytes(),
        );
        let p = std::env::temp_dir()
            .join(format!("nous-readers-{name}-{}", std::process::id()))
            .with_extension("pdf");
        std::fs::write(&p, &out).expect("write");
        p
    }

    #[test]
    fn extract_reads_a_valid_pdf() {
        let p = tmp_pdf("read", &["linha um", "linha dois"]);
        let pages = extract_pages(p.to_str().unwrap()).expect("extract");
        assert_eq!(pages.len(), 1);
        let t = pages[0].to_lowercase();
        assert!(t.contains("linha um"), "faltou a 1a linha: {t}");
        assert!(t.contains("linha dois"), "faltou a 2a linha: {t}");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn a_missing_file_is_an_error() {
        let p = std::env::temp_dir().join(format!("nous-readers-naoexiste-{}", std::process::id()));
        assert!(extract_pages(p.to_str().unwrap()).is_err());
    }
}
