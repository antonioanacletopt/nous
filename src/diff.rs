// 5.10 (A4): line-based diff (LCS) — pure, testable, no
// dependencies. The CoW snapshot uses it to show the user what the
// agent changed (before = the snapshot, after = the file on disk).

/// A diff line: the sign (+/-/space) and the line text
/// (no \n; rendering decides the color and the prefix)
pub struct DiffLine {
    pub sign: u8,
    pub text: String,
}

impl DiffLine {
    pub fn added(&self) -> bool {
        self.sign == b'+'
    }
    pub fn removed(&self) -> bool {
        self.sign == b'-'
    }
}

/// Cap on the n*m product of the LCS table (above it, simple diff:
/// everything removed + everything added — not worth a 400MB table
/// for a diff)
const LCS_CAP: usize = 25_000_000;

/// Line-based diff: the minimum set of changes that transforms
/// `before` into `after`. Equal lines spaced in the middle stay
/// (context)
pub fn diff_lines(before: &str, after: &str) -> Vec<DiffLine> {
    let a: Vec<&str> = split(before);
    let d: Vec<&str> = split(after);
    let (n, m) = (a.len(), d.len());
    if n == 0 && m == 0 {
        return Vec::new();
    }
    // simple case without a table: one side is empty
    if n == 0 {
        return d
            .iter()
            .map(|l| DiffLine { sign: b'+', text: l.to_string() })
            .collect();
    }
    if m == 0 {
        return a
            .iter()
            .map(|l| DiffLine { sign: b'-', text: l.to_string() })
            .collect();
    }
    // LCS table (a[i..] x d[j..]) — bounded by LCS_CAP
    if n * m > LCS_CAP {
        let mut out: Vec<DiffLine> = a
            .iter()
            .map(|l| DiffLine { sign: b'-', text: l.to_string() })
            .collect();
        out.extend(d.iter().map(|l| DiffLine {
            sign: b'+',
            text: l.to_string(),
        }));
        return out;
    }
    let mut t = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        let ai = a[i];
        for j in (0..m).rev() {
            t[i][j] = if ai == d[j] {
                t[i + 1][j + 1] + 1
            } else {
                t[i + 1][j].max(t[i][j + 1])
            };
        }
    }
    let mut out = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < n && j < m {
        if a[i] == d[j] {
            out.push(DiffLine { sign: b' ', text: a[i].to_string() });
            i += 1;
            j += 1;
        } else if t[i + 1][j] >= t[i][j + 1] {
            out.push(DiffLine { sign: b'-', text: a[i].to_string() });
            i += 1;
        } else {
            out.push(DiffLine { sign: b'+', text: d[j].to_string() });
            j += 1;
        }
    }
    while i < n {
        out.push(DiffLine { sign: b'-', text: a[i].to_string() });
        i += 1;
    }
    while j < m {
        out.push(DiffLine { sign: b'+', text: d[j].to_string() });
        j += 1;
    }
    out
}

/// The diff as text (what the TUI/CLI show): +/-/space prefix +
/// line
pub fn diff_text(diff: &[DiffLine]) -> String {
    diff.iter()
        .map(|l| format!("{}{}", l.sign as char, l.text))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 5.12 (P2.5): preview of the edit review (what the TUI shows
/// BEFORE asking y/n): only the CHANGED lines (context doesn't help
/// decide), cap of 40 changed lines (the rest goes in the final
/// count) and of 200 chars per line (a giant line is not
/// reviewable). Pure, testable
pub fn review_preview(diff: &[DiffLine]) -> String {
    const CHANGED_LINES_MAX: usize = 40;
    const LINE_MAX: usize = 200;
    let mut out = Vec::new();
    let mut changed = 0usize;
    let mut cut_lines = 0usize;
    for l in diff {
        if l.sign == b' ' {
            continue; // context: out of the preview
        }
        if changed >= CHANGED_LINES_MAX {
            cut_lines += 1;
            continue;
        }
        changed += 1;
        let chars: Vec<char> = l.text.chars().collect();
        let txt: String = if chars.len() > LINE_MAX {
            let t: String = chars[..LINE_MAX].iter().collect();
            format!("{t} ... ({} chars)", chars.len())
        } else {
            l.text.trim_end_matches('\n').to_string()
        };
        out.push(format!("{}{}", l.sign as char, txt));
    }
    let (plus, minus) = count(diff);
    if out.is_empty() {
        return "(sem mudancas)".to_string();
    }
    let mut s = out.join("\n");
    s.push_str(&format!("\n[+{plus} -{minus} linhas]"));
    if cut_lines > 0 {
        s.push_str(&format!(" ({} linhas cortadas)", cut_lines));
    }
    s
}

/// Counts the changes (the diff badge: "+3 -1")
pub fn count(diff: &[DiffLine]) -> (usize, usize) {
    let (mut plus, mut minus) = (0usize, 0usize);
    for l in diff {
        if l.added() {
            plus += 1;
        } else if l.removed() {
            minus += 1;
        }
    }
    (plus, minus)
}

fn split(s: &str) -> Vec<&str> {
    s.split_inclusive('\n').collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_has_no_changes() {
        let d = diff_lines("a\nb\nc\n", "a\nb\nc\n");
        let (_, minus) = count(&d);
        let (plus, _) = count(&d);
        assert_eq!(plus, 0);
        assert_eq!(minus, 0);
        assert_eq!(d.len(), 3);
    }

    #[test]
    fn append_at_end() {
        let d = diff_lines("a\nb\n", "a\nb\nc\n");
        // 2 context lines + 1 more (3 in total)
        assert_eq!(d.len(), 3);
        assert!(d[2].added());
        assert_eq!(d[2].text, "c\n");
    }

    #[test]
    fn remove_from_middle() {
        let d = diff_lines("a\nb\nc\n", "a\nc\n");
        assert_eq!(count(&d), (0, 1));
        assert!(d.iter().any(|l| l.removed() && l.text == "b\n"));
    }

    #[test]
    fn replace_one_line() {
        let d = diff_lines("a\nx\nc\n", "a\ny\nc\n");
        assert_eq!(count(&d), (1, 1));
    }

    #[test]
    fn empty_to_full_and_the_inverse() {
        let d = diff_lines("", "a\nb\n");
        assert_eq!(count(&d), (2, 0));
        let d = diff_lines("a\nb\n", "");
        assert_eq!(count(&d), (0, 2));
    }

    #[test]
    fn moving_a_line_replaces_not_duplicates() {
        // the same line moving of position: 1 less + 1 more (LCS
        // keeps the common instance)
        let d = diff_lines("x\ny\nz\n", "y\nx\nz\n");
        assert_eq!(count(&d), (1, 1));
    }

    #[test]
    fn diff_text_has_prefix() {
        let d = diff_lines("a\n", "b\n");
        let t = diff_text(&d);
        assert!(t.contains('-'));
        assert!(t.contains('+'));
        assert!(t.contains("a\n"));
        assert!(t.contains("b\n"));
    }

    #[test]
    fn p25_preview_only_changed_and_the_count() {
        let d = diff_lines("a\nx\nc\n", "a\ny\nc\n");
        let p = review_preview(&d);
        // only the changed lines (a and c, context, do not appear)
        assert!(p.contains("-x"));
        assert!(p.contains("+y"));
        assert!(!p.contains(" c"));
        assert!(p.contains("[+1 -1 linhas]"));
        // no changes: the explicit notice
        assert_eq!(review_preview(&diff_lines("a\n", "a\n")), "(sem mudancas)");
    }

    #[test]
    fn p25_preview_caps_lines_and_size() {
        // 60 changed lines: 40 in the preview + the count of the cut ones
        let before = (0..60).map(|i| format!("a{i}\n")).collect::<String>();
        let after = (0..60).map(|i| format!("b{i}\n")).collect::<String>();
        let d = diff_lines(&before, &after);
        let p = review_preview(&d);
        // 120 changed (60 less + 60 more): 40 in the preview, the
        // rest in the count
        assert!(p.contains("80 linhas cortadas"));
        assert!(p.contains("[+60 -60 linhas]"));
        // the first changes appear (the diff emits the removals
        // before the additions when there is no common line)
        assert!(p.contains("-a0"));
        assert!(!p.contains("+b0"));
        // a giant line: cut at 200 chars with the marker
        let d = diff_lines("x\n", &format!("y{}\n", "z".repeat(500)));
        let p = review_preview(&d);
        assert!(p.contains("... ("));
        let line: Vec<&str> = p.lines().filter(|l| l.starts_with('+')).collect();
        assert!(line.iter().all(|l| l.chars().count() < 230));
    }
}
