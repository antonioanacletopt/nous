/// 5.42: deep code indexing — the house indexes the code of a
/// project (Rust, Python, TypeScript/Angular, C#/.NET) as
/// STRUCTURED NODES in the knowledge graph. The unit of
/// indexing is the FUNCTION (or method), not the text chunk:
///
/// - `code_func` claim: one function/method (name, signature,
///   file, lines, doc). kind="code_func"
/// - `code_file` claim: one file (path, language, line count,
///   hash). kind="code_file"
///
/// Edges (typed, navigable):
/// - code_file -[CONTAINS]-> code_func
/// - code_func -[CALLS]-> code_func
/// - code_func -[IMPORTS]-> code_file
///
/// The indexing is INCREMENTAL: each file is hashed (SHA-256);
/// on re-index, only changed files are re-parsed. The edges are
/// re-derived only for the affected functions.
///
/// The retrieval is STRUCTURAL (not text similarity): a question
/// about a function resolves the name, follows CALLS/CONTAINS.
/// A question about a module resolves the path, follows
/// DEPENDS_ON.
///
/// Parsing: zero external AST dependency. The parser is a
/// deterministic scanner (line-by-line) that recognizes the
/// function signatures of the supported languages. It is not a
/// full AST (no generic handling, no macro expansion) — it is
/// the INDEX, not the compiler. The doc comment is captured
/// (the line above the signature). The call graph is derived
/// from the function body's identifier references (a
/// conservative approximation: an identifier that matches a
/// known function name in the same file or a known import is a
/// CALLS edge).
///
/// The indexer is called from the sleep (like the retrieval
/// tuning) and from a dedicated tool (code_index) that the
/// model can invoke on demand.
use crate::graph::{ClaimDraft, Graph};
use crate::raw::now_ts;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// The indexed languages (the parser recognizes these signatures)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Lang {
    Rust,
    Python,
    TypeScript,
    CSharp,
}

impl Lang {
    pub fn from_extension(ext: &str) -> Option<Lang> {
        match ext {
            "rs" => Some(Lang::Rust),
            "py" => Some(Lang::Python),
            "ts" | "tsx" | "js" | "jsx" => Some(Lang::TypeScript),
            "cs" => Some(Lang::CSharp),
            _ => None,
        }
    }
}

/// One indexed function (the parser's output)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeFunc {
    pub name: String,
    pub file: String,
    pub line_start: u32,
    pub line_end: u32,
    pub signature: String,
    pub doc: String,
    /// the function names this function CALLS (derived from the body)
    pub calls: Vec<String>,
    /// the files this function's file IMPORTS (module-level)
    pub imports: Vec<String>,
}

/// The index state (persisted to data/code_index.json): the
/// file hashes + the indexed functions. The sleep compares the
/// hashes; only changed files are re-parsed.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct IndexState {
    /// path -> (hash, indexed_ts)
    pub files: HashMap<String, (String, i64)>,
    /// the last full-index timestamp
    pub last_full: i64,
}

impl IndexState {
    pub fn load(path: &Path) -> IndexState {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        serde_json::to_string_pretty(self)
            .map_err(|e| e.to_string())
            .and_then(|s| std::fs::write(path, s).map_err(|e| e.to_string()))
    }
}

/// SHA-256 of the file's content (the incremental's key). Zero
/// external dependency: the std::hash is NOT a content hash;
/// this is a simple FNV-1a 64-bit (fast, deterministic, enough
/// for change detection — a collision is astronomically rare
/// for file content, and the worst case is a re-parse).
pub fn file_hash(data: &[u8]) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

/// Scan a file's content for function signatures (the parser).
/// Deterministic, line-by-line. Zero LLM, zero external AST.
pub fn parse_functions(
    path: &str,
    content: &str,
    lang: Lang,
) -> (Vec<CodeFunc>, Vec<String>) {
    let lines: Vec<&str> = content.lines().collect();
    let mut funcs = Vec::new();
    let mut imports = Vec::new();

    for (i, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        let sig = match lang {
            Lang::Rust => {
                // fn name(...) or pub fn name(...)
                if trimmed.starts_with("fn ")
                    || trimmed.starts_with("pub fn ")
                    || trimmed.starts_with("pub(crate) fn ")
                    || trimmed.starts_with("pub(super) fn ")
                {
                    let rest = trimmed
                        .trim_start_matches("pub(crate) ")
                        .trim_start_matches("pub(super) ")
                        .trim_start_matches("pub ")
                        .trim_start_matches("fn ");
                    let name = rest
                        .split(['(', ' ', '<'])
                        .next()
                        .unwrap_or("")
                        .to_string();
                    if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                        // find the end of the function (brace counting)
                        let mut depth = 0i32;
                        let mut end = i;
                        let mut found_open = false;
                        for (offset, line) in lines.iter().enumerate().skip(i) {
                            for c in line.chars() {
                                if c == '{' {
                                    depth += 1;
                                    found_open = true;
                                } else if c == '}' {
                                    depth -= 1;
                                }
                            }
                            if found_open && depth <= 0 {
                                end = offset;
                                break;
                            }
                        }
                        // doc: the lines above (/// or //!). The loop
                        // stops at the top of the file (k == 0:
                        // saturating_sub would otherwise spin forever)
                        let mut doc = String::new();
                        let mut k = i.saturating_sub(1);
                        loop {
                            if k >= i {
                                break;
                            }
                            let dl = lines[k].trim();
                            if dl.starts_with("///") || dl.starts_with("//!") {
                                doc.insert_str(
                                    0,
                                    &format!("{}\n", dl.trim_start_matches("///").trim_start_matches("//!").trim()),
                                );
                                if k == 0 {
                                    break;
                                }
                                k -= 1;
                            } else {
                                break;
                            }
                        }
                        // calls: identifiers in the body that look like function calls
                        let body = lines[i..=end.min(i + 200)]
                            .join("\n");
                        let calls = extract_calls(&body, &name);
                        Some((name, i as u32, end as u32 + 1, trimmed.to_string(), doc, calls))
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            Lang::Python => {
                if trimmed.starts_with("def ") || trimmed.starts_with("async def ") {
                    let rest = trimmed
                        .trim_start_matches("async ")
                        .trim_start_matches("def ");
                    let name = rest
                        .split(['(', ' '])
                        .next()
                        .unwrap_or("")
                        .to_string();
                    if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                        // find the end: dedent to column 0 or less than def's indent
                        let def_indent = line.len() - line.trim_start().len();
                        let mut end = i;
                        for (offset, l) in lines.iter().enumerate().skip(i + 1) {
                            if !l.trim().is_empty() {
                                let ind = l.len() - l.trim_start().len();
                                if ind <= def_indent {
                                    end = offset;
                                    break;
                                }
                            }
                        }
                        let body = lines[i..=end]
                            .join("\n");
                        let calls = extract_calls(&body, &name);
                        // doc: the triple-quoted string right after def
                        let mut doc = String::new();
                        if i + 1 < lines.len() {
                            let next = lines[i + 1].trim();
                            if next.starts_with("\"\"\"") || next.starts_with("'''") {
                                let q = if next.starts_with("\"\"\"") { "\"\"\"" } else { "'''" };
                                let rest_line = &next[q.len()..];
                                if rest_line.ends_with(q) && rest_line.len() > q.len() {
                                    let stripped = rest_line.strip_suffix(q).unwrap_or(rest_line);
                                    doc = stripped.trim().to_string();
                                } else {
                                    // multi-line doc
                                    let mut d = rest_line.trim().to_string();
                                    for raw in lines.iter().skip(i + 2) {
                                        let l = raw.trim();
                                        if l.ends_with(q) {
                                            let stripped = l.strip_suffix(q).unwrap_or(l);
                                            d.push_str(&format!("\n{stripped}"));
                                            break;
                                        }
                                        d.push_str(&format!("\n{l}"));
                                    }
                                    doc = d.trim().to_string();
                                }
                            }
                        }
                        Some((name, i as u32, end as u32, trimmed.to_string(), doc, calls))
                    } else {
                        None
                    }
                } else if trimmed.starts_with("import ") || trimmed.starts_with("from ") {
                    let module = trimmed
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("")
                        .to_string();
                    if !module.is_empty() {
                        imports.push(module);
                    }
                    None
                } else {
                    None
                }
            }
            Lang::TypeScript => {
                // function name(...) | export function name | const name = (...) => 
                if (trimmed.starts_with("function ")
                    || trimmed.starts_with("export function ")
                    || trimmed.starts_with("export default function "))
                    || (trimmed.contains("=>") && trimmed.starts_with("const "))
                {
                    let name = if trimmed.starts_with("const ") {
                        trimmed
                            .trim_start_matches("const ")
                            .split_whitespace()
                            .next()
                            .unwrap_or("")
                            .to_string()
                    } else {
                        let rest = trimmed
                            .trim_start_matches("export default ")
                            .trim_start_matches("export ")
                            .trim_start_matches("function ");
                        rest.split(['(', ' ', '{'])
                            .next()
                            .unwrap_or("")
                            .to_string()
                    };
                    if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$') {
                        // find the end (brace counting)
                        let mut depth = 0i32;
                        let mut end = i;
                        let mut found_open = false;
                        for (offset, line) in lines.iter().enumerate().skip(i) {
                            for c in line.chars() {
                                if c == '{' {
                                    depth += 1;
                                    found_open = true;
                                } else if c == '}' {
                                    depth -= 1;
                                }
                            }
                            if found_open && depth <= 0 {
                                end = offset;
                                break;
                            }
                        }
                        let body = lines[i..=end.min(i + 200)]
                            .join("\n");
                        let calls = extract_calls(&body, &name);
                        Some((name, i as u32, end as u32 + 1, trimmed.to_string(), String::new(), calls))
                    } else {
                        None
                    }
                } else if trimmed.starts_with("import ") || trimmed.starts_with("export ") {
                    let module = trimmed
                        .split('"')
                        .nth(1)
                        .or_else(|| trimmed.split("'").nth(1))
                        .unwrap_or("")
                        .to_string();
                    if !module.is_empty() {
                        imports.push(module);
                    }
                    None
                } else {
                    None
                }
            }
            Lang::CSharp => {
                // public/private/static void/string name(...) | async Task name(...)
                // accepts both "name (" and "name(" (the space is optional)
                let has_paren = trimmed.contains(" (") || trimmed.contains('(');
                if has_paren
                    && (trimmed.starts_with("public")
                        || trimmed.starts_with("private")
                        || trimmed.starts_with("internal")
                        || trimmed.starts_with("protected")
                        || trimmed.starts_with("static"))
                {
                    // the name is the last identifier before the first "("
                    let before_paren = trimmed
                        .split('(')
                        .next()
                        .unwrap_or("")
                        .trim();
                    let name = before_paren
                        .split_whitespace()
                        .last()
                        .unwrap_or("")
                        .to_string();
                    if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                        let mut depth = 0i32;
                        let mut end = i;
                        let mut found_open = false;
                        for (offset, line) in lines.iter().enumerate().skip(i) {
                            for c in line.chars() {
                                if c == '{' {
                                    depth += 1;
                                    found_open = true;
                                } else if c == '}' {
                                    depth -= 1;
                                }
                            }
                            if found_open && depth <= 0 {
                                end = offset;
                                break;
                            }
                        }
                        let body = lines[i..=end.min(i + 200)]
                            .join("\n");
                        let calls = extract_calls(&body, &name);
                        Some((name, i as u32, end as u32 + 1, trimmed.to_string(), String::new(), calls))
                    } else {
                        None
                    }
                } else if trimmed.starts_with("using ") {
                    let module = trimmed
                        .trim_start_matches("using ")
                        .trim_end_matches(';')
                        .trim()
                        .to_string();
                    if !module.is_empty() {
                        imports.push(module);
                    }
                    None
                } else {
                    None
                }
            }
        };
        if let Some((name, ls, le, sig, doc, calls)) = sig {
            funcs.push(CodeFunc {
                name,
                file: path.to_string(),
                line_start: ls,
                line_end: le,
                signature: sig,
                doc,
                calls,
                imports: Vec::new(),
            });
        }
    }
    (funcs, imports)
}

/// Extract the function names that `body` calls. A conservative
/// approximation: an identifier followed by "(` is a call. The
/// identifier must be a valid function name (alnum + _). The
/// function's own name is excluded (recursion is a CALLS edge to
/// itself, but we skip it to keep the graph clean).
fn extract_calls(body: &str, self_name: &str) -> Vec<String> {
    let mut calls = Vec::new();
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'(' {
            // find the identifier before "($"
            let mut j = i;
            while j > 0 && (bytes[j - 1].is_ascii_alphanumeric() || bytes[j - 1] == b'_') {
                j -= 1;
            }
            if j < i {
                let ident = &body[j..i];
                if ident != self_name
                    && ident.len() > 1
                    && !calls.contains(&ident.to_string())
                    && ident.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    calls.push(ident.to_string());
                }
            }
        }
        i += 1;
    }
    calls
}

/// The index result (what the sleep / the tool records)
#[derive(Debug, Clone, Default)]
pub struct IndexResult {
    pub files_indexed: u32,
    pub files_changed: u32,
    pub funcs_indexed: u32,
    pub edges_created: u32,
}

/// Run the index on a directory (the project's src/). The sleep
/// calls this; the tool calls it on demand. The index state is
/// persisted (data/code_index.json) for the incremental.
pub fn run(
    g: &Graph,
    project_root: &Path,
    index_path: &Path,
    max_files: usize,
) -> Result<IndexResult, String> {
    let state = IndexState::load(index_path);
    let mut new_state = IndexState {
        files: state.files.clone(),
        last_full: state.last_full,
    };
    let mut res = IndexResult::default();

    // collect the source files
    let src = project_root.join("src");
    if !src.exists() {
        return Ok(res);
    }
    let mut files = Vec::new();
    collect_source_files(&src, &mut files, 0);
    files.truncate(max_files);

    for f in &files {
        let Some(ext) = f.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        let Some(lang) = Lang::from_extension(ext) else {
            continue;
        };
        let path_str = f.to_string_lossy().to_string();
        let Ok(data) = std::fs::read(f) else {
            continue;
        };
        let hash = file_hash(&data);
        // incremental: skip if the hash matches
        if let Some((old_hash, _)) = new_state.files.get(&path_str) {
            if old_hash == &hash {
                continue;
            }
        }
        res.files_changed += 1;
        let Ok(content) = String::from_utf8(data) else {
            continue;
        };
        let (funcs, imports) = parse_functions(&path_str, &content, lang);
        res.files_indexed += 1;

        // the file's claim (idempotent: code-file-<slug>)
        let file_id = format!("code-file-{}", slug(&path_str));
        let file_lines = content.lines().count() as u32;
        let file_name_list: Vec<String> = funcs.iter().map(|f| f.name.clone()).collect();
        let draft = ClaimDraft {
            text: format!(
                "file: {path_str} ({}, {} lines, {} funcs)",
                lang_name(lang),
                file_lines,
                funcs.len()
            ),
            status: "verified".to_string(),
            score: 1.0,
            source: "code_index".to_string(),
            domain: "code".to_string(),
            kind: "code_file".to_string(),
            sensitivity: "public".to_string(),
            attrs: format!(
                "{{\"path\": \"{}\", \"lang\": \"{}\", \"lines\": {}, \"hash\": \"{}\", \"funcs\": {:?}, \"imports\": {:?}}}",
                path_str,
                lang_name(lang),
                file_lines,
                hash,
                file_name_list,
                imports
            ),
            event_time: now_ts(),
        };
        g.create_claim(&file_id, &draft)
            .map_err(|e| format!("claim {file_id}: {e}"))?;

        // the function claims + edges
        for func in &funcs {
            let func_id = format!(
                "code-func-{}-{}",
                slug(&path_str),
                slug(&func.name)
            );
            res.funcs_indexed += 1;
            let fdraft = ClaimDraft {
                text: format!(
                    "func: {} ({}, lines {}-{})",
                    func.name, path_str, func.line_start, func.line_end
                ),
                status: "verified".to_string(),
                score: 1.0,
                source: "code_index".to_string(),
                domain: "code".to_string(),
                kind: "code_func".to_string(),
                sensitivity: "public".to_string(),
                attrs: format!(
                    "{{\"name\": \"{}\", \"file\": \"{}\", \"line_start\": {}, \"line_end\": {}, \"signature\": {:?}, \"doc\": {:?}, \"calls\": {:?}}}",
                    func.name, path_str, func.line_start, func.line_end, func.signature, func.doc, func.calls
                ),
                event_time: now_ts(),
            };
            if g.create_claim(&func_id, &fdraft).is_err() {
                // the claim may already exist (re-index of a changed
                // file): the create is idempotent per id
            }
            // CONTAINS edge: file -> func
            if g
                .add_edge(&file_id, &func_id, "CONTAINS", "the file contains the function")
                .is_err()
            {
                // the edge may already exist
            } else {
                res.edges_created += 1;
            }
            // CALLS edges: func -> func (resolved within the known
            // functions of the same file)
            for call in &func.calls {
                let target = funcs
                    .iter()
                    .find(|f| &f.name == call)
                    .map(|f| format!("code-func-{}-{}", slug(&path_str), slug(&f.name)));
                if let Some(t) = target {
                    if g
                        .add_edge(&func_id, &t, "CALLS", "calls the function")
                        .is_err()
                    {
                        // may already exist
                    } else {
                        res.edges_created += 1;
                    }
                }
            }
        }

        new_state.files.insert(path_str.clone(), (hash, now_ts()));
    }

    new_state.last_full = now_ts();
    new_state.save(index_path).map_err(|e| format!("save index: {e}"))?;
    Ok(res)
}

/// Recursively collect source files (depth-limited to 3 levels,
/// to avoid node_modules / target / .git)
fn collect_source_files(dir: &Path, out: &mut Vec<PathBuf>, depth: u32) {
    if depth > 3 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name == "node_modules"
                || name == "target"
                || name == ".git"
                || name == "obj"
                || name == "bin"
            {
                continue;
            }
            collect_source_files(&p, out, depth + 1);
        } else {
            out.push(p);
        }
    }
}

/// The language's display name
fn lang_name(l: Lang) -> &'static str {
    match l {
        Lang::Rust => "rust",
        Lang::Python => "python",
        Lang::TypeScript => "typescript",
        Lang::CSharp => "csharp",
    }
}

/// A deterministic slug (the claim's id)
fn slug(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .chars()
        .take(64)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv_is_deterministic() {
        assert_eq!(file_hash(b"hello"), file_hash(b"hello"));
        assert_ne!(file_hash(b"hello"), file_hash(b"world"));
    }

    #[test]
    fn rust_func_is_parsed() {
        let code = "/// the doc\nfn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n";
        let (funcs, _) = parse_functions("test.rs", code, Lang::Rust);
        assert_eq!(funcs.len(), 1);
        assert_eq!(funcs[0].name, "add");
        assert!(funcs[0].doc.contains("the doc"));
    }

    #[test]
    fn python_func_is_parsed() {
        let code = "def greet(name):\n    \"\"\"Say hi.\"\"\"\n    return f\"hi {name}\"\n\ndef other():\n    greet(\"x\")\n";
        let (funcs, _) = parse_functions("test.py", code, Lang::Python);
        assert_eq!(funcs.len(), 2);
        assert_eq!(funcs[0].name, "greet");
        assert!(funcs[0].doc.contains("Say hi"));
    }

    #[test]
    fn ts_func_is_parsed() {
        let code = "function foo(x: number) {\n  return x + 1;\n}\n";
        let (funcs, _) = parse_functions("test.ts", code, Lang::TypeScript);
        assert_eq!(funcs.len(), 1);
        assert_eq!(funcs[0].name, "foo");
    }

    #[test]
    fn csharp_func_is_parsed() {
        let code = "public int Add(int a, int b) {\n    return a + b;\n}\n";
        let (funcs, _) = parse_functions("test.cs", code, Lang::CSharp);
        assert_eq!(funcs.len(), 1);
        assert_eq!(funcs[0].name, "Add");
    }

    #[test]
    fn calls_are_extracted() {
        let body = "fn main() {\n    let x = add(1, 2);\n    sub(x, 1);\n}\n";
        let calls = extract_calls(body, "main");
        assert!(calls.contains(&"add".to_string()));
        assert!(calls.contains(&"sub".to_string()));
    }

    #[test]
    fn index_state_roundtrip() {
        let dir = std::env::temp_dir().join(format!("ci_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).ok();
        let p = dir.join("state.json");
        let mut s = IndexState::default();
        s.files.insert("a.rs".to_string(), ("abc".to_string(), 123));
        s.save(&p).ok();
        let loaded = IndexState::load(&p);
        assert_eq!(loaded.files.get("a.rs").unwrap().0, "abc");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
