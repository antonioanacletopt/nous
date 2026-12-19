/// BUILD 5.10 (A2): the file tools of the coding agent —
/// the user is a developer (80% code) and the agent has to SEE and
/// CHANGE that code.
///
/// Design (same as the builtin tools: simple and robust):
/// - pure functions over the filesystem, testable without network
/// - `base` is the CALLER's CWD (the user works here; the daemon may
///   be in any CWD). Relative paths resolve against `base`
/// - errors are TEXT for the model (the loop continues; the model can
///   fix the path or the call)
/// - everything bounded (lines, bytes, files, matches): the result
///   goes into the next round's prompt, it is not a dump
use std::path::{Path, PathBuf};

/// read: cap of lines returned per call (the model asks for
/// the rest with offset/limit — same criteria as opencode's read)
pub const READ_MAX_LINES: usize = 2000;
/// read/grep: cap of bytes of a file (above that it is binary
/// or huge; the user does not want the agent reading a whole .git).
/// 5.12 (P1.4): MEASURED — the old cap (512KB) left the agent BLIND
/// to its own daemon.rs (542KB): the grep skipped the file
/// silently and the model concluded the symbols did not exist. A
/// 4MB code file is already abnormal; read pages (2000
/// lines per call), so reading up to 4MB in memory is cheap
pub const READ_MAX_BYTES: u64 = 4 * 1024 * 1024;
/// grep: cap of result lines (the model refines the pattern)
pub const GREP_MAX_LINES: usize = 100;
/// grep: cap of chars per line in the result (the line stays legible)
pub const GREP_LINE_CAP: usize = 200;
/// grep/glob: cap of files scanned (bounded: do not scan the
/// whole machine)
pub const WALK_MAX_FILES: usize = 5000;
/// glob: cap of matches returned (a broad pattern does not return 10k)
pub const GLOB_MAX_MATCHES: usize = 200;

/// the directories grep/glob does NOT walk (noisy and no value
/// for the user: dependencies, artifacts, git itself)
const GREP_SKIP_DIRS: &[&str] = &[
    "node_modules", ".git", "target", "dist", "build", "out", ".venv", "venv",
    "__pycache__",
    // 5.10 (A4): the ask snapshots (not the user's code)
    ".nous",
];

/// resolve a path against `base` (the caller's CWD).
/// Absolute passes through as-is; relative resolves against base. There is no
/// sandbox (the machine is the user's; the shell already runs anything) —
/// we just do not let an empty CWD turn into an error: empty = "."
/// 5.38: write a state file ATOMICALLY — a temporary sibling, then a
/// rename over the target. A reader sees the old content or the new
/// one, never a half-written file; a crash mid-write leaves the old
/// file intact (MEASURED: procs.json read empty during a save)
pub fn write_atomic(path: &Path, content: impl AsRef<[u8]>) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let tmp = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

pub fn resolve_path(base: &Path, p: &str) -> PathBuf {
    let t = p.trim();
    let pb = Path::new(if t.is_empty() { "." } else { t });
    if pb.is_absolute() {
        pb.to_path_buf()
    } else {
        base.join(pb)
    }
}

/// the text of a file, if it is readable text. None = binary,
/// huge, missing or read error (the caller decides the error)
fn read_text(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > READ_MAX_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.iter().take(8192).any(|&b| b == 0) {
        return None; // NUL in the first 8KB = binary
    }
    Some(String::from_utf8_lossy(&bytes).to_string())
}

/// 5.12 (P2.6): the read error with GUIDANCE — the error tells the
/// model what to do next, not just that it failed (the
/// opencode/codex pattern: the error is the next action). Pure, testable
fn read_error_path(path: &Path) -> String {
    if !path.exists() {
        // the glob hint with the file name: the wrong path
        // is the classic failure (the model guessed the name)
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        if name.is_empty() {
            format!("file does not exist: {}", path.display())
        } else {
            format!(
                "file does not exist: {}. Check the path (use \
file_glob, ex.: '**/{name}')",
                path.display()
            )
        }
    } else if path.is_dir() {
        format!(
            "{} is a directory, not a file: use file_glob \
to list it",
            path.display()
        )
    } else if std::fs::metadata(path)
        .map(|m| m.len() > READ_MAX_BYTES)
        .unwrap_or(false)
    {
        format!(
            "{} is over the cap ({} KB): use file_search to \
locate the content and read windows with offset/limit",
            path.display(),
            READ_MAX_BYTES / 1024
        )
    } else {
        format!(
            "{} is binary (not readable text): not readable by \
this tool",
            path.display()
        )
    }
}

/// A: READ — the file with line prefix ("N: "), offset/limit
/// 1-based (the same format the agent already knows from read). Returns
/// (text, (start, end, total)) so the caller builds the footer
pub fn read_file(base: &Path, p: &str, offset: usize, limit: usize) -> Result<String, String> {
    let path = resolve_path(base, p);
    let text = match read_text(&path) {
        Some(t) => t,
        None => return Err(read_error_path(&path)),
    };
    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len();
    let off = offset.saturating_sub(1); // 1-based
    if total == 0 {
        return Ok(format!("(empty file: {})\n", path.display()));
    }
    if off >= total {
        return Err(format!(
            "offset {} beyond the end of the file ({} lines)",
            offset,
            total
        ));
    }
    let cap = if limit == 0 { READ_MAX_LINES } else { limit.min(READ_MAX_LINES) };
    let end = (off + cap).min(total);
    let mut out = String::new();
    for (i, l) in lines[off..end].iter().enumerate() {
        out.push_str(&format!("{}: {}\n", off + i + 1, l));
    }
    out.push_str(&format!("(lines {}-{} of {})\n", off + 1, end, total));
    Ok(out)
}

/// E: WRITE — creates the parent directories and writes (overwrite). The
/// result is short: the model knows what it did
pub fn write_file(base: &Path, p: &str, content: &str) -> Result<String, String> {
    let path = resolve_path(base, p);
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create the parent directories ({e}): {}", path.display()))?;
        }
    }
    std::fs::write(&path, content)
        .map_err(|e| format!("cannot write {} ({e})", path.display()))?;
    Ok(format!(
        "wrote {} ({} chars, {} lines)",
        path.display(),
        content.chars().count(),
        content.lines().count()
    ))
}

/// D: EDIT — the oldString/newString of opencode. EXACT and
/// UNIQUE match by default (a call without enough context is the
/// classic failure: the model gets the indent or the line wrong); replaceAll swaps
/// all. CRLF: if the file uses \r\n, old/new align to it
/// (the match and the write stay on the dominant line ending)
pub fn edit_file(
    base: &Path,
    p: &str,
    old: &str,
    new: &str,
    replace_all: bool,
) -> Result<String, String> {
    let path = resolve_path(base, p);
    if !path.is_file() {
        return Err(format!(
            "file does not exist: {}. Check the path (use \
file_glob, ex.: '**/{}')",
            path.display(),
            path.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default()
        ));
    }
    let text = match read_text(&path) {
        Some(t) => t,
        None => {
            return Err(format!(
                "{} is binary or over the cap ({} KB) — use file_write to rewrite",
                path.display(),
                READ_MAX_BYTES / 1024
            ))
        }
    };
    if old.trim().is_empty() {
        return Err("old_string is empty (nothing to locate)".to_string());
    }
    let crlf = text.contains("\r\n");
    let old_norm = if crlf { old.replace('\n', "\r\n") } else { old.to_string() };
    let new_norm = if crlf { new.replace('\n', "\r\n") } else { new.to_string() };
    if old_norm == new_norm {
        return Err("old_string and new_string are identical (nothing to change)".to_string());
    }
    let count = text.matches(&old_norm).count();
    if count == 0 {
        return Err(edit_error_not_found(&text, &old_norm));
    }
    if count > 1 && !replace_all {
        return Err(format!(
            "old_string appears {} times; make it unique (more context in \
the surrounding lines) or use replace_all=true",
            count
        ));
    }
    let new_text = if replace_all {
        text.replace(&old_norm, &new_norm)
    } else {
        text.replacen(&old_norm, &new_norm, 1)
    };
    std::fs::write(&path, new_text)
        .map_err(|e| format!("cannot write {} ({e})", path.display()))?;
    Ok(format!(
        "edited {} ({} occurrence(s))",
        path.display(),
        if replace_all { count } else { 1 }
    ))
}

/// 5.12 (P2.6): the "oldString not found" with GUIDANCE — it
/// probes the closest hit (the first line of the oldString in the
/// file = "closer: line N") and, if even that misses, tells the
/// model to read the file to copy the exact text. Pure, testable
fn edit_error_not_found(text: &str, old: &str) -> String {
    let base_msg = "old_string not found in the file (confirm the EXACT \
text, with the right indentation and lines)";
    // the first non-empty line of the oldString (the most
    // likely fragment to hit a line of the file)
    let first_line = old
        .lines()
        .map(|l| l.trim().to_string())
        .find(|l| !l.is_empty());
    match first_line {
        Some(p) => {
            let snippet: String = p.chars().take(120).collect();
            let line = text
                .lines()
                .position(|l| l.trim().contains(&snippet));
            match line {
                Some(n) => {
                    let context: String =
                        text.lines().nth(n).unwrap_or("").chars().take(160).collect();
                    // 1-based (the user counts lines as read shows them)
                    format!(
                        "{base_msg} — closer: line {} has \
'{context}' (matches the 1st line of old_string). Check the \
surrounding context, the indentation and the line breaks; if it still \
does not match, read the file (file_read) to copy the exact text",
                        n + 1
                    )
                }
                None => format!(
                    "{base_msg} — no line of old_string appears in the \
file: read the file (file_read) to copy the exact text"
                ),
            }
        }
        None => format!("{base_msg} — read the file (file_read) to see it"),
    }
}

/// the lines of a file that contain the pattern (case-insensitive),
/// "path:line: text", up to the global cap (the caller splits it)
fn grep_file(path: &Path, pattern: &str, cap: &mut usize) -> String {
    if *cap == 0 {
        return String::new();
    }
    let text = match read_text(path) {
        Some(t) => t,
        None => return String::new(),
    };
    let low_pattern = pattern.to_lowercase();
    let mut out = String::new();
    for (i, l) in text.lines().enumerate() {
        if *cap == 0 {
            break;
        }
        if l.to_lowercase().contains(&low_pattern) {
            let snippet: String = l.chars().take(GREP_LINE_CAP).collect();
            out.push_str(&format!(
                "{}:{}: {}\n",
                path.display(),
                i + 1,
                snippet.trim_end()
            ));
            *cap -= 1;
        }
    }
    out
}

/// walk a directory recursively (bounded: WALK_MAX_FILES, without the
/// noisy directories). The callback receives each file
fn walk(d: &Path, limit: &mut usize, f: &mut impl FnMut(&Path)) {
    if *limit == 0 {
        return;
    }
    let rd = match std::fs::read_dir(d) {
        Ok(r) => r,
        Err(_) => return,
    };
    for e in rd.flatten() {
        if *limit == 0 {
            return;
        }
        let p = e.path();
        if p.is_dir() {
            let name = e.file_name().to_string_lossy().to_string();
            if !GREP_SKIP_DIRS.contains(&name.as_str()) {
                walk(&p, limit, f);
            }
        } else if p.is_file() {
            *limit -= 1;
            f(&p);
        }
    }
}

/// P: SEARCH (grep) — case-insensitive substring in a file or
/// in a directory (walked, bounded). `path` empty = the base (the
/// user's CWD)
pub fn search_text(base: &Path, pattern: &str, path: Option<&str>) -> Result<String, String> {
    if pattern.trim().is_empty() {
        return Err("empty search pattern".to_string());
    }
    let target = match path {
        Some(c) if !c.trim().is_empty() => resolve_path(base, c),
        _ => base.to_path_buf(),
    };
    if !target.exists() {
        return Err(format!(
            "path does not exist: {}. Check the path (use \
file_glob, ex.: '**/{}')",
            target.display(),
            target.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default()
        ));
    }
    let mut cap = GREP_MAX_LINES;
    let mut out = String::new();
    if target.is_file() {
        out = grep_file(&target, pattern, &mut cap);
    } else {
        let mut files = WALK_MAX_FILES;
        walk(&target, &mut files, &mut |f| {
            out.push_str(&grep_file(f, pattern, &mut cap));
        });
    }
    if out.trim().is_empty() {
        // 5.12 (P2.6): no results are also guidance (the
        // model refines instead of repeating the same search)
        Ok(format!(
            "no results for {pattern:?} in {}. The search is case-insensitive; \
try a shorter fragment or check the spelling",
            target.display()
        ))
    } else {
        Ok(out)
    }
}

/// G: GLOB — the path pattern (*, **, ?) against the base. Returns
/// the relative paths, one per line, up to GLOB_MAX_MATCHES
pub fn glob_search(base: &Path, pattern: &str) -> Result<String, String> {
    if pattern.trim().is_empty() {
        return Err("empty glob pattern".to_string());
    }
    let pats: Vec<String> = pattern
        .split(['/', '\\'])
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let mut matches: Vec<String> = Vec::new();
    let mut files = WALK_MAX_FILES;
    walk(base, &mut files, &mut |f| {
        if matches.len() >= GLOB_MAX_MATCHES {
            return;
        }
        let rel = f.strip_prefix(base).unwrap_or(f);
        let comps: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_string())
            .collect();
        if rec_glob(&pats, &comps) {
            matches.push(rel.to_string_lossy().to_string());
        }
    });
    if matches.is_empty() {
        // 5.12 (P2.6): no matches is also guidance (the pattern is the
        // classic variable: the folder may not exist)
        Ok(format!(
            "no paths for {pattern:?} in {}. Check the pattern \
(ex.: 'src/**/*.rs') and that the folder exists",
            base.display()
        ))
    } else {
        Ok(matches.join("\n"))
    }
}

/// glob match by segments: "**" = zero or more segments, the
/// rest is simple wildcards (* = any sequence, ? = one char)
fn rec_glob(pat: &[String], comps: &[String]) -> bool {
    match (pat.first(), comps.first()) {
        (None, None) => true,
        (Some(p), _) if p == "**" => {
            if rec_glob(&pat[1..], comps) {
                return true;
            }
            !comps.is_empty() && rec_glob(pat, &comps[1..])
        }
        (Some(p), Some(c)) => seg_match(p, c) && rec_glob(&pat[1..], &comps[1..]),
        _ => false,
    }
}

/// one segment: wildcard (* / ?) over the file/directory name
fn seg_match(pat: &str, name: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let n: Vec<char> = name.chars().collect();
    let (mut i, mut j, mut star, mut m) = (0usize, 0usize, None::<usize>, 0usize);
    while j < n.len() {
        if i < p.len() && (p[i] == n[j] || p[i] == '?') {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == '*' {
            star = Some(i);
            m = j;
            i += 1;
        } else if let Some(s) = star {
            i = s + 1;
            m += 1;
            j = m;
        } else {
            return false;
        }
    }
    while i < p.len() && p[i] == '*' {
        i += 1;
    }
    i == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        // unique per call: the tests run in parallel in the same
        // process and a shared directory contaminates the walks
        // (a .txt from another test hits a glob of this one)
        static N: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let d = std::env::temp_dir().join(format!(
            "nous-fstools-{}-{}",
            std::process::id(),
            n
        ));
        let _ = std::fs::create_dir_all(&d);
        d
    }

    #[test]
    fn resolve_joins_relative_and_passes_absolute() {
        // the test uses ABSOLUTE paths built with Path (the OS picks
        // the separator), so it passes on BOTH platforms. The old
        // hard-coded `C:\...` was never absolute on Linux, so the
        // whole thing joined under base and the assertion failed.
        // resolve_path's contract: absolute in = returned as-is;
        // relative in = joined under base; empty in = base itself
        let base = std::env::temp_dir().join("nous-resolve-test");
        let rel = "src/a.rs";
        assert_eq!(resolve_path(&base, rel), base.join("src").join("a.rs"));
        let abs = std::env::temp_dir().join("outro/b.rs");
        assert_eq!(resolve_path(&base, abs.to_str().unwrap()), abs);
        // empty = the base itself (".")
        assert!(resolve_path(&base, "").to_string_lossy().contains("nous-resolve-test"));
    }

    #[test]
    fn read_shows_lines_with_prefix_and_footer() {
        let d = dir();
        let p = d.join("a.txt");
        std::fs::write(&p, "alpha\nbravo\ncarola\ndelta\n").unwrap();
        let out = read_file(&d, "a.txt", 1, 0).unwrap();
        assert!(out.contains("1: alpha"));
        assert!(out.contains("4: delta"));
        assert!(out.contains("(lines 1-4 of 4)"));
        // offset 2, limit 2 = only the middle
        let out = read_file(&d, "a.txt", 2, 2).unwrap();
        assert!(out.contains("2: bravo"));
        assert!(out.contains("3: carola"));
        assert!(!out.contains("alpha"));
        assert!(out.contains("(lines 2-3 of 4)"));
    }

    #[test]
    fn read_rejects_missing_and_offset_beyond_end() {
        let d = dir();
        assert!(read_file(&d, "nao-existe.txt", 1, 0).is_err());
        std::fs::write(d.join("b.txt"), "x\n").unwrap();
        assert!(read_file(&d, "b.txt", 5, 0).is_err());
    }

    #[test]
    fn write_creates_parents_and_saves() {
        let d = dir();
        let out = write_file(&d, "sub\\novo\\c.txt", "ola\n").unwrap();
        assert!(out.contains("wrote"));
        assert_eq!(std::fs::read_to_string(d.join("sub\\novo\\c.txt")).unwrap(), "ola\n");
    }

    #[test]
    fn edit_replaces_unique_and_rejects_ambiguous() {
        let d = dir();
        let p = d.join("e.txt");
        std::fs::write(&p, "let a = 1;\nlet b = 2;\nlet a = 3;\n").unwrap();
        // unique
        edit_file(&d, "e.txt", "let b = 2;", "let b = 20;", false).unwrap();
        assert!(std::fs::read_to_string(&p).unwrap().contains("let b = 20;"));
        // ambiguous (two "let a =") without replaceAll = error
        assert!(edit_file(&d, "e.txt", "let a", "let z", false).is_err());
        // replaceAll swaps everything
        edit_file(&d, "e.txt", "let a", "let z", true).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert_eq!(text.matches("let z").count(), 2);
        assert!(!text.contains("let a"));
        // old not found = error
        assert!(edit_file(&d, "e.txt", "nao-ha", "x", false).is_err());
        // identical = error
        assert!(edit_file(&d, "e.txt", "let z", "let z", false).is_err());
    }

    #[test]
    fn edit_aligns_file_crlf() {
        let d = dir();
        let p = d.join("c.txt");
        std::fs::write(&p, "linha1\r\nalvo\r\nlinha3\r\n").unwrap();
        // the old sends \n; the file is \r\n — it must match
        edit_file(&d, "c.txt", "alvo", "TROCA", false).unwrap();
        let data = std::fs::read(&p).unwrap();
        let s = String::from_utf8_lossy(&data).to_string();
        assert!(s.contains("linha1\r\nTROCA\r\nlinha3\r\n"));
    }

    #[test]
    fn search_finds_in_file_and_directory() {
        let d = dir();
        std::fs::write(d.join("x.rs"), "fn main() {\n  // alvo aqui\n}\n").unwrap();
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("sub\\y.rs"), "pub struct Alvo;\n").unwrap();
        // in a file
        let out = search_text(&d, "alvo", Some("x.rs")).unwrap();
        assert!(out.contains("x.rs"));
        assert!(out.contains("alvo aqui"));
        // in the directory (walks sub)
        let out = search_text(&d, "alvo", None).unwrap();
        assert!(out.contains("x.rs"));
        assert!(out.contains("y.rs"));
        // no results
        let out = search_text(&d, "zzz-nao-ha", None).unwrap();
        assert!(out.contains("no results"));
    }

    #[test]
    fn search_finds_in_large_file_above_old_cap() {
        // 5.12 (P1.4): regression of the MEASURED — the old cap (512KB)
        // left the grep blind to daemon.rs (542KB): it skipped
        // silently and the model concluded the symbols did not exist.
        // A ~600KB file (above the old cap, below the
        // new one) must be searchable
        let d = dir();
        let p = d.join("grande.rs");
        let mut s = String::new();
        // ~600KB of filler lines + the symbol at the end (the
        // daemon.rs case: the symbol exists, only the file is big)
        while s.len() < 600 * 1024 {
            s.push_str("fn recheio() { /* linha de recheio do arquivo */ }\n");
        }
        s.push_str("fn simbolo_escondido_no_fim() {}\n");
        std::fs::write(&p, s).unwrap();
        let out = search_text(&d, "simbolo_escondido", None).unwrap();
        assert!(out.contains("grande.rs"), "{out}");
        assert!(out.contains("simbolo_escondido_no_fim"), "{out}");
    }

    #[test]
    fn glob_matches_patterns() {
        let d = dir();
        // the separators are platform-native: Path::join uses `\` on
        // Windows and `/` on Unix. The old hard-coded `src\deeper`
        // was a single literal name on Linux (no directory created).
        let sep = std::path::MAIN_SEPARATOR.to_string();
        let src = d.join("src");
        let deeper = src.join("deeper");
        std::fs::create_dir_all(&deeper).unwrap();
        let a = src.join("a.rs");
        let b = deeper.join("b.rs");
        let c = src.join("c.txt");
        std::fs::write(&a, "").unwrap();
        std::fs::write(&b, "").unwrap();
        std::fs::write(&c, "").unwrap();
        let out = glob_search(&d, "**/*.rs").unwrap();
        assert!(out.contains(&format!("src{sep}a.rs")), "{out}");
        assert!(out.contains(&format!("src{sep}deeper{sep}b.rs")), "{out}");
        assert!(!out.contains("c.txt"));
        let out = glob_search(&d, "src/*.rs").unwrap();
        assert!(out.contains(&format!("src{sep}a.rs")), "{out}");
        assert!(!out.contains("deeper"));
        // root only; c.txt is in src = no match (the
        // "none" message echoes the pattern — the marker is the proof)
        let out = glob_search(&d, "*.txt").unwrap();
        assert!(out.contains("no paths"));
        assert!(glob_search(&d, "src/c.txt").unwrap().contains("c.txt"));
    }

    // --- 5.12 (P2.6): the errors guide the model (the next action) ---

    #[test]
    fn p26_read_distinguishes_error_causes() {
        let d = dir();
        // missing: the glob hint with the file name
        let e = read_file(&d, "nao-ha.txt", 1, 0).unwrap_err();
        assert!(e.contains("file does not exist"), "{e}");
        assert!(e.contains("file_glob"), "{e}");
        assert!(e.contains("**/nao-ha.txt"), "{e}");
        // directory: sends to the glob
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let e = read_file(&d, "sub", 1, 0).unwrap_err();
        assert!(e.contains("is a directory"), "{e}");
        assert!(e.contains("file_glob"), "{e}");
        // binary (NUL in the first bytes)
        std::fs::write(d.join("b.bin"), [0u8, 1, 2, 3]).unwrap();
        let e = read_file(&d, "b.bin", 1, 0).unwrap_err();
        assert!(e.contains("binary"), "{e}");
        // above the cap (4MB): sends to search + windows
        std::fs::write(
            d.join("grande.txt"),
            "x".repeat((READ_MAX_BYTES as usize) + 16),
        )
        .unwrap();
        let e = read_file(&d, "grande.txt", 1, 0).unwrap_err();
        assert!(e.contains("over the cap"), "{e}");
        assert!(e.contains("file_search"), "{e}");
    }

    #[test]
    fn p26_edit_says_what_to_do_when_no_match() {
        let d = dir();
        let p = d.join("e.rs");
        // missing: the glob hint
        let e = edit_file(&d, "nao-ha.rs", "a", "b", false).unwrap_err();
        assert!(e.contains("file does not exist"), "{e}");
        assert!(e.contains("file_glob"), "{e}");
        // oldString does not match, but the 1st line hits a line =
        // "closer: line N"
        std::fs::write(
            &p,
            "fn main() {\n    let x = 1;\n    // comentario\n}\n",
        )
        .unwrap();
        // the WHOLE old does not match (the 2nd line is without the
        // right indentation), but the 1st line hits a line of the file
        let e = edit_file(
            &d,
            "e.rs",
            "let x = 1;\n// comentario",
            "let x = 2;\n// comentario",
            false,
        )
        .unwrap_err();
        assert!(e.contains("not found"), "{e}");
        assert!(e.contains("closer"), "{e}");
        assert!(e.contains("line 2"), "{e}");
        // not even the 1st line hits = tells to read the file
        let e = edit_file(&d, "e.rs", "let z = 999;", "y", false).unwrap_err();
        assert!(e.contains("no line of old_string"), "{e}");
        assert!(e.contains("file_read"), "{e}");
        // ambiguous: the guidance already existed (more context / replaceAll)
        std::fs::write(&p, "let a = 1;\nlet a = 2;\n").unwrap();
        let e = edit_file(&d, "e.rs", "let a", "let b", false).unwrap_err();
        assert!(e.contains("2 times"), "{e}");
        assert!(e.contains("replace_all"), "{e}");
    }

    #[test]
    fn p26_search_and_glob_guide_when_no_results() {
        let d = dir();
        // search: missing path = glob hint
        let e = search_text(&d, "x", Some("pasta-nao-ha")).unwrap_err();
        assert!(e.contains("path does not exist"), "{e}");
        assert!(e.contains("file_glob"), "{e}");
        // search: no results = refine (shorter fragment)
        std::fs::write(d.join("a.rs"), "fn main() {}\n").unwrap();
        let out = search_text(&d, "zzz-nao-ha", None).unwrap();
        assert!(out.contains("no results"), "{out}");
        assert!(out.contains("try a shorter fragment"), "{out}");
        // glob: no matches = check the pattern
        let out = glob_search(&d, "*.nao-ha").unwrap();
        assert!(out.contains("no paths"), "{out}");
        assert!(out.contains("Check the pattern"), "{out}");
    }

    #[test]
    fn seg_match_does_wildcard() {
        assert!(seg_match("*.rs", "a.rs"));
        assert!(seg_match("*.rs", "ab.rs"));
        assert!(!seg_match("*.rs", "a.txt"));
        assert!(seg_match("a?c", "abc"));
        assert!(!seg_match("a?c", "abbc"));
        assert!(seg_match("abc", "abc"));
        assert!(seg_match("a*c*e", "axxxcyyyze"));
        assert!(!seg_match("a*c*e", "axxxc"));
    }
}
