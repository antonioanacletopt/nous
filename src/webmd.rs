//! The web extractor (the "our firecrawl", internal).
//!
//! Turns an HTML page into a STRUCTURED text the memory keeps:
//! real Markdown (headings, lists, code) and — the part the old
//! `extract_html_text` threw away — TABLES (as Markdown tables) and
//! JSON (script type=application/ld+json, and JSON in <pre>), each
//! kept as its own labelled block.
//!
//! Why a real parser: the old extractor stripped tags by hand and a
//! <table> came out as soup (the rows and columns lost their shape).
//! `scraper` (html5ever + css) walks the tree, so a table is a table.
//!
//! The public door: `extract_markdown(html) -> WebDoc`. Both callers
//! (the model's `web_fetch` tool and the user's `web <url>` door)
//! render the same `WebDoc`, so the brain and the memory see the
//! same page. The old `extract_html_text` stays as the fallback for a
//! page the tree parser rejects (it never panics).

use scraper::{ElementRef, Html, Selector};

/// The extracted page: body (Markdown, with tables) + the JSON blocks
/// found on the page (each kept verbatim, labelled).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebDoc {
    /// The page body as Markdown (tables as Markdown tables).
    pub body: String,
    /// JSON payloads found on the page (ld+json scripts, JSON in <pre>).
    /// Each item is the raw JSON text, trimmed.
    pub json_blocks: Vec<String>,
}

/// The tags whose content is never page content (never emitted).
const SKIP: &[&str] = &[
    "script", "style", "noscript", "template", "svg", "iframe",
];

/// The tags that are block boundaries: they carry their own children,
/// and the rendering descends into them.
const BLOCKS: &[&str] = &[
    "div", "section", "article", "main", "header", "footer", "aside",
    "blockquote", "figure", "details", "summary", "nav",
];

/// A cell's text, whitespace-collapsed (a cell is one line in a table).
fn cell_text(node: ElementRef) -> String {
    let raw: String = node.text().collect();
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Escape a single Markdown table cell (pipe -> backslash-pipe).
fn esc_cell(s: &str) -> String {
    s.replace('|', "\\|")
}

/// Escape inline Markdown text (the line breaks are gone upstream —
/// they became block boundaries).
fn esc_inline(s: &str) -> String {
    s.replace('\\', "\\\\")
}

/// One <table> -> a Markdown table (header row + body). An empty table
/// yields "". Nested tables are flattened to their cell text (the rare
/// case; the shape is preserved for the common one-table-per-region).
fn table_to_md(table: ElementRef) -> String {
    let tr_sel = Selector::parse("tr").unwrap();
    let th_sel = Selector::parse("th").unwrap();

    let mut rows: Vec<Vec<String>> = Vec::new();
    for tr in table.select(&tr_sel) {
        let mut cells: Vec<String> = Vec::new();
        for child in tr.children() {
            if let Some(el) = ElementRef::wrap(child) {
                let n = el.value().name();
                if n == "th" || n == "td" {
                    cells.push(cell_text(el));
                }
            }
        }
        if !cells.is_empty() {
            rows.push(cells);
        }
    }
    if rows.is_empty() {
        return String::new();
    }

    // header = first row if it has any <th>
    let first_has_th = table
        .select(&tr_sel)
        .next()
        .map(|tr| tr.select(&th_sel).count() > 0)
        .unwrap_or(false);
    let (header, body): (Vec<String>, Vec<Vec<String>>) = if first_has_th {
        let mut b = rows;
        let h = b.remove(0);
        (h, b)
    } else {
        (Vec::new(), rows)
    };

    let ncols = header
        .len()
        .max(body.iter().map(|r| r.len()).max().unwrap_or(0));
    if ncols == 0 {
        return String::new();
    }
    let mut out = String::new();
    if !header.is_empty() {
        let mut line = String::from("|");
        for i in 0..ncols {
            let c = header.get(i).map(|s| s.as_str()).unwrap_or("");
            line.push_str(&format!(" {} |", esc_cell(c)));
        }
        out.push_str(&line);
        out.push('\n');
        out.push_str(&format!("|{}|\n", " --- |".repeat(ncols)));
    }
    for r in &body {
        let mut line = String::from("|");
        for i in 0..ncols {
            let c = r.get(i).map(|s| s.as_str()).unwrap_or("");
            line.push_str(&format!(" {} |", esc_cell(c)));
        }
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// Inline text of an element, whitespace-collapsed.
fn inline_text(node: ElementRef) -> String {
    node.text()
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Render the CHILDREN of `node` to Markdown, descending into block
/// structure. The node's own opening tag is not emitted (the caller
/// decides the block boundary).
fn render_children(node: ElementRef) -> String {
    let mut out = String::new();
    let li_sel = Selector::parse("li").unwrap();
    for child in node.children() {
        let el = match ElementRef::wrap(child) {
            Some(e) => e,
            None => {
                if let Some(t) = child.value().as_text() {
                    let s = t.to_string().split_whitespace().collect::<Vec<_>>().join(" ");
                    if !s.is_empty() {
                        out.push_str(&esc_inline(&s));
                        out.push(' ');
                    }
                }
                continue;
            }
        };
        let tag = el.value().name();
        if SKIP.contains(&tag) {
            continue;
        }
        match tag {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let lvl = tag[1..].parse::<usize>().unwrap_or(1).max(1);
                let txt = inline_text(el);
                if !txt.is_empty() {
                    out.push_str(&format!(
                        "{} {}\n\n",
                        "#".repeat(lvl),
                        esc_inline(&txt)
                    ));
                }
            }
            "p" => {
                let txt = inline_text(el);
                if !txt.is_empty() {
                    out.push_str(&format!("{}\n\n", esc_inline(&txt)));
                }
            }
            "pre" => {
                let raw: String = el.text().collect();
                let t = raw.trim();
                if t.is_empty() {
                    continue;
                }
                if looks_like_json(t) {
                    // the data is in json_blocks; in the body keep a
                    // pointer, not the raw dump
                    out.push_str("<data: json block>\n\n");
                } else {
                    out.push_str(&format!("```\n{}\n```\n\n", t));
                }
            }
            "table" => {
                let m = table_to_md(el);
                if !m.is_empty() {
                    out.push_str(&m);
                    out.push('\n');
                }
            }
            "ul" | "ol" => {
                let ordered = tag == "ol";
                for (i, li) in el.select(&li_sel).enumerate() {
                    let txt = inline_text(li);
                    if txt.is_empty() {
                        continue;
                    }
                    if ordered {
                        out.push_str(&format!("{}. {}\n", i + 1, esc_inline(&txt)));
                    } else {
                        out.push_str(&format!("- {}\n", esc_inline(&txt)));
                    }
                }
                out.push('\n');
            }
            "br" => out.push('\n'),
            t if BLOCKS.contains(&t) => {
                let inner = render_children(el);
                out.push_str(&inner);
                if !inner.is_empty() && !inner.ends_with("\n\n") {
                    out.push('\n');
                }
            }
            "span" | "a" | "strong" | "b" | "em" | "i" | "code" | "small"
            | "sub" | "sup" | "u" | "mark" | "abbr" | "label" | "time"
            | "button" | "select" | "option" | "input" | "textarea" => {
                let t = inline_text(el);
                if !t.is_empty() {
                    out.push_str(&esc_inline(&t));
                    out.push(' ');
                }
            }
            // anything else: recurse (unknown/foreign tags)
            _ => {
                let inner = render_children(el);
                out.push_str(&inner);
            }
        }
    }
    out
}

/// True when `s` parses as a JSON object/array.
fn looks_like_json(s: &str) -> bool {
    let t = s.trim();
    if !(t.starts_with('{') || t.starts_with('[')) {
        return false;
    }
    serde_json::from_str::<serde_json::Value>(t).is_ok()
}

/// Collect the JSON payloads of a page:
/// - <script type="application/ld+json"> (schema.org),
/// - any <pre> whose content parses as JSON.
/// Deduplicated (the same object in a script and a <pre> is one block).
pub fn collect_json(doc: &Html) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let push = |out: &mut Vec<String>, s: &str| {
        let t = s.trim();
        if t.is_empty() || !looks_like_json(t) {
            return;
        }
        if !out.iter().any(|x| x == t) {
            out.push(t.to_string());
        }
    };
    let script_sel = Selector::parse("script").unwrap();
    let pre_sel = Selector::parse("pre").unwrap();
    for s in doc.select(&script_sel) {
        let typ = s.attr("type").unwrap_or("").to_ascii_lowercase();
        if typ.contains("json") {
            let txt: String = s.text().collect();
            push(&mut out, &txt);
        }
    }
    for p in doc.select(&pre_sel) {
        let txt: String = p.text().collect();
        push(&mut out, &txt);
    }
    out
}

/// The public door: HTML -> WebDoc (Markdown body + JSON blocks).
///
/// Never panics on bad input: if the tree parser yields nothing
/// sensible, the caller falls back to `extract_html_text`. The body is
/// the rendered content area (`<main>`, `<article>` or `<body>`); the
/// chrome (the site nav/header/footer) is dropped when a content area
/// exists.
pub fn extract_markdown(html: &str) -> WebDoc {
    let doc = Html::parse_fragment(html);

    // the content area: main > article > body. This IS the
    // chrome-dropping mechanism: when the page has a <main> or
    // <article> we render only that (the site's nav/header/footer live
    // outside it). When there is none we render the whole body — a
    // <nav>'s menu words then come through as harmless prose (the
    // content-area preference is what keeps the common case clean).
    let main_sel = Selector::parse("main").unwrap();
    let article_sel = Selector::parse("article").unwrap();
    let body_sel = Selector::parse("body").unwrap();
    let root = doc
        .select(&main_sel)
        .next()
        .or_else(|| doc.select(&article_sel).next())
        .or_else(|| doc.select(&body_sel).next())
        .unwrap_or_else(|| doc.root_element());

    let body = collapse_blank(&render_children(root));
    let json_blocks = collect_json(&doc);

    if body.trim().is_empty() && json_blocks.is_empty() {
        // nothing the tree gave us: signal "use the fallback"
        return WebDoc {
            body: String::new(),
            json_blocks,
        };
    }

    WebDoc { body, json_blocks }
}

/// The WebDoc rendered as a single text for a PROMPT (the model's
/// web_fetch) or for the memory (the user's `web` door): the Markdown
/// body, then each JSON block as a labelled fenced block. The label
/// tells the brain "this is structured data on the page", not prose.
pub fn render_for_prompt(doc: &WebDoc) -> String {
    let mut out = doc.body.trim().to_string();
    for (i, j) in doc.json_blocks.iter().enumerate() {
        out.push_str("\n\n<json block ");
        out.push_str(&(i + 1).to_string());
        out.push_str(">\n");
        out.push_str(j);
        out.push_str("\n</json block>");
    }
    out
}

/// The WebDoc rendered for MEMORY (the user's `web <url>` door): the
/// Markdown body (its inline `<data: json block>` pointers removed —
/// they are provenance, not content), then each JSON block as a
/// labelled fenced block. The caller keeps the body and the JSON
/// blocks SEPARATE so a JSON payload is never split by the chunker.
pub fn render_for_memory(doc: &WebDoc) -> (String, Vec<String>) {
    let body = strip_data_pointers(&doc.body);
    (body, doc.json_blocks.clone())
}

/// Remove the inline `<data: json block>` pointers (the body's stand-in
/// for a JSON that is stored on its own). They carry no content.
fn strip_data_pointers(s: &str) -> String {
    s.lines()
        .filter(|l| !l.trim_start().starts_with("<data: json block"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Collapse 3+ newlines to 2 and trim trailing spaces per line.
fn collapse_blank(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut blank = 0usize;
    for ch in s.chars() {
        if ch == '\n' {
            blank += 1;
            if blank <= 2 {
                out.push('\n');
            }
        } else {
            blank = 0;
            out.push(ch);
        }
    }
    out.lines()
        .map(|l| l.trim_end())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headings_and_paragraphs_become_markdown() {
        let d = extract_markdown(
            "<body><h1>Título</h1><p>parágrafo um</p><h2>Sub</h2><p>parágrafo dois</p></body>",
        );
        assert!(d.body.contains("# Título"), "{:?}", d.body);
        assert!(d.body.contains("## Sub"), "{:?}", d.body);
        assert!(d.body.contains("parágrafo um"), "{:?}", d.body);
        assert!(d.body.contains("parágrafo dois"), "{:?}", d.body);
    }

    #[test]
    fn script_and_style_are_dropped() {
        let d = extract_markdown(
            "<body><style>body{color:red}</style><script>var x=1</script><p>ok</p></body>",
        );
        assert!(!d.body.contains("color:red"), "{:?}", d.body);
        assert!(!d.body.contains("var x=1"), "{:?}", d.body);
        assert!(d.body.contains("ok"), "{:?}", d.body);
    }

    #[test]
    fn a_table_becomes_a_markdown_table_with_rows_and_columns() {
        let html = "<body><table>\
            <tr><th>nome</th><th>valor</th></tr>\
            <tr><td>alpha</td><td>1</td></tr>\
            <tr><td>beta</td><td>2</td></tr>\
            </table></body>";
        let d = extract_markdown(html);
        assert!(d.body.contains("| nome | valor |"), "{:?}", d.body);
        assert!(d.body.contains("| --- | --- |"), "{:?}", d.body);
        assert!(d.body.contains("| alpha | 1 |"), "{:?}", d.body);
        assert!(d.body.contains("| beta | 2 |"), "{:?}", d.body);
    }

    #[test]
    fn a_pipe_inside_a_cell_is_escaped() {
        let html = "<body><table><tr><th>a</th></tr><tr><td>x|y</td></tr></table></body>";
        let d = extract_markdown(html);
        assert!(d.body.contains("x\\|y"), "{:?}", d.body);
    }

    #[test]
    fn lists_become_markdown_lists() {
        let d = extract_markdown("<body><ul><li>um</li><li>dois</li></ul></body>");
        assert!(d.body.contains("- um"), "{:?}", d.body);
        assert!(d.body.contains("- dois"), "{:?}", d.body);
    }

    #[test]
    fn ld_json_is_captured_as_a_block_and_not_prose() {
        let json = r#"{ "@context": "https://schema.org", "name": "X", "price": 13.99 }"#;
        let html = format!(
            "<body><p>texto</p><script type=\"application/ld+json\">{json}</script></body>"
        );
        let d = extract_markdown(&html);
        assert_eq!(d.json_blocks.len(), 1, "{:?}", d.json_blocks);
        assert!(d.json_blocks[0].contains("\"price\": 13.99"));
        assert!(!d.body.contains("\"@context\""), "{:?}", d.body);
    }

    #[test]
    fn json_in_a_pre_is_captured() {
        let html = "<body><p>dados</p><pre>{\"a\": 1, \"b\": [2,3]}</pre></body>";
        let d = extract_markdown(html);
        assert_eq!(d.json_blocks.len(), 1, "{:?}", d.json_blocks);
        assert!(d.json_blocks[0].contains("\"b\": [2,3]"));
    }

    #[test]
    fn non_json_pre_stays_a_code_block() {
        let html = "<body><pre>def f():\n    return 1</pre></body>";
        let d = extract_markdown(html);
        assert!(d.body.contains("```"), "{:?}", d.body);
        assert!(d.body.contains("def f()"), "{:?}", d.body);
        assert!(d.json_blocks.is_empty());
    }

    #[test]
    fn entities_are_decoded() {
        let d = extract_markdown("<body><p>a&nbsp;b &amp; c</p></body>");
        assert!(d.body.contains("a b & c"), "{:?}", d.body);
    }

    #[test]
    fn empty_page_yields_empty_doc() {
        let d = extract_markdown("<html><head></head><body></body></html>");
        assert!(d.body.trim().is_empty(), "{:?}", d.body);
        assert!(d.json_blocks.is_empty());
    }

    #[test]
    fn memory_render_keeps_json_blocks_separate_and_strips_pointers() {
        let json = r#"{ "nome": "X", "valor": 42 }"#;
        let html = format!(
            "<body><p>prosa da pagina</p><pre>{json}</pre></body>"
        );
        let d = extract_markdown(&html);
        let (body, blocks) = render_for_memory(&d);
        // the body has the prose, not the raw JSON dump
        assert!(body.contains("prosa da pagina"), "{:?}", body);
        assert!(!body.contains("\"valor\": 42"), "{:?}", body);
        // the inline <data: json block> pointer is removed
        assert!(!body.contains("<data: json block"), "{:?}", body);
        // the JSON is kept WHOLE, in its own block
        assert_eq!(blocks.len(), 1, "{:?}", blocks);
        assert!(blocks[0].contains("\"valor\": 42"));
    }

    #[test]
    fn the_main_content_area_drops_the_site_nav() {
        let html = "<html><body>\
            <nav>menu casa sobre</nav>\
            <main><h1>artigo</h1><p>o corpo do artigo</p></main>\
            <footer>2024</footer>\
            </body></html>";
        let d = extract_markdown(html);
        assert!(d.body.contains("# artigo"), "{:?}", d.body);
        assert!(d.body.contains("o corpo do artigo"), "{:?}", d.body);
        // the site nav and footer are OUTSIDE <main> -> not rendered
        assert!(!d.body.contains("menu casa sobre"), "{:?}", d.body);
        assert!(!d.body.contains("2024"), "{:?}", d.body);
    }
}
