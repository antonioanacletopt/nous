//! The chat's Markdown, rendered to SAFE HTML on the server.
//!
//! The model writes Markdown; the browser only receives HTML that this
//! module produced and then cleaned:
//! - raw HTML written by the model is shown as text, never as markup;
//! - a ```mermaid block becomes `<pre class="mermaid">` (the escaped
//!   source; the page renders it with the Mermaid library the daemon
//!   serves, in strict mode);
//! - a ```svg block passes the canvas's sanitizer and becomes an
//!   `<img>` with a data URL (an SVG inside an <img> never runs
//!   scripts); a rejected one stays as code;
//! - ammonia cleans the result (allowlist of tags and attributes;
//!   links get rel="noopener noreferrer"; data URLs only for those
//!   SVG images).
use base64::Engine as _;
use pulldown_cmark::{html, CodeBlockKind, CowStr, Event, Options, Parser, Tag, TagEnd};

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// the fenced blocks with their own rendering
fn special(lang: &str) -> Option<String> {
    let l = lang.trim().to_ascii_lowercase();
    matches!(l.as_str(), "mermaid" | "svg").then_some(l)
}

/// the standard namespaces: the canvas's sanitizer refuses any http
/// in a drawing, but an SVG shown as an <img> needs its xmlns. They
/// are taken out before the check and the SVG one is put back
const SVG_NS: &str = "xmlns=\"http://www.w3.org/2000/svg\"";
const XLINK_NS: &str = "xmlns:xlink=\"http://www.w3.org/1999/xlink\"";

fn svg_image(src: &str) -> Option<String> {
    let bare = src.replace(SVG_NS, "").replace(XLINK_NS, "");
    let svg = crate::tools::sanitize_svg(&bare).ok()?;
    let at = svg.to_ascii_lowercase().find("<svg")? + "<svg".len();
    let with_ns = format!("{} {SVG_NS}{}", &svg[..at], &svg[at..]);
    Some(format!(
        "<img class=\"svg\" alt=\"svg\" src=\"data:image/svg+xml;base64,{}\">",
        base64::engine::general_purpose::STANDARD.encode(with_ns.as_bytes())
    ))
}

fn special_html(lang: &str, src: &str) -> String {
    match lang {
        "mermaid" => format!("<pre class=\"mermaid\">{}</pre>", escape(src)),
        _ => svg_image(src).unwrap_or_else(|| format!("<pre><code>{}</code></pre>", escape(src))),
    }
}

/// Markdown -> sanitized HTML
pub fn to_html(md: &str) -> String {
    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut events: Vec<Event> = Vec::new();
    let mut block: Option<(String, String)> = None;
    for ev in Parser::new_ext(md, opts) {
        match ev {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(ref lang))) if special(lang).is_some() => {
                block = special(lang).map(|l| (l, String::new()));
            }
            Event::Text(ref t) if block.is_some() => {
                if let Some((_, src)) = block.as_mut() {
                    src.push_str(t);
                }
            }
            Event::End(TagEnd::CodeBlock) if block.is_some() => {
                if let Some((lang, src)) = block.take() {
                    events.push(Event::Html(CowStr::from(special_html(&lang, &src))));
                }
            }
            // the model's raw HTML is text, never markup
            Event::Html(h) | Event::InlineHtml(h) => events.push(Event::Text(h)),
            other => events.push(other),
        }
    }
    let mut out = String::new();
    html::push_html(&mut out, events.into_iter());
    clean(&out)
}

fn clean(html: &str) -> String {
    ammonia::Builder::default()
        .add_tags(&["input"])
        .add_tag_attributes("input", &["type", "checked", "disabled"])
        .add_tag_attributes("img", &["alt", "src"])
        .add_allowed_classes("pre", &["mermaid"])
        .add_allowed_classes("img", &["svg"])
        .add_url_schemes(&["data"])
        .attribute_filter(|el, attr, val| {
            if val.trim_start().to_ascii_lowercase().starts_with("data:")
                && !(el == "img" && attr == "src" && val.starts_with("data:image/svg+xml;base64,"))
            {
                return None;
            }
            Some(val.into())
        })
        .link_rel(Some("noopener noreferrer"))
        .clean(html)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_becomes_html() {
        let h = to_html("## Titulo\n\n**forte** e *leve*\n\n- a\n- b\n\n| x | y |\n|---|---|\n| 1 | 2 |\n\n`c`");
        for t in ["<h2>Titulo</h2>", "<strong>forte</strong>", "<em>leve</em>", "<li>a</li>", "<table>", "<td>2</td>", "<code>c</code>"] {
            assert!(h.contains(t), "{t} in {h}");
        }
    }

    #[test]
    fn the_models_html_and_bad_links_never_become_markup() {
        let h = to_html("<script>alert(1)</script>\n\nola <img src=x onerror=alert(1)>\n\n[x](javascript:alert(1)) ![i](data:text/html;base64,AAAA)");
        assert!(!h.contains("<script") && !h.contains("<img src"), "{h}");
        assert!(h.contains("&lt;img src=x onerror"), "the model's tag is text: {h}");
        assert!(h.contains("&lt;script&gt;"), "{h}");
        assert!(!h.contains("javascript:") && !h.contains("data:text/html"), "{h}");
    }

    #[test]
    fn links_are_kept_with_a_safe_rel() {
        let h = to_html("[site](https://example.com)");
        assert!(h.contains("href=\"https://example.com\"") && h.contains("rel=\"noopener noreferrer\""), "{h}");
    }

    #[test]
    fn a_mermaid_block_is_left_for_the_page_escaped() {
        let h = to_html("```mermaid\ngraph TD\n  A-->B[\"<b>x</b>\"]\n```");
        assert!(h.contains("<pre class=\"mermaid\">graph TD"), "{h}");
        assert!(h.contains("A--&gt;B") && !h.contains("<b>"), "{h}");
    }

    #[test]
    fn a_clean_svg_is_an_image_and_a_dirty_one_stays_code() {
        let ok = to_html("```svg\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"10\"><circle cx=\"5\" cy=\"5\" r=\"4\"/></svg>\n```");
        assert!(ok.contains("<img class=\"svg\"") && ok.contains("src=\"data:image/svg+xml;base64,"), "{ok}");
        let bad = to_html("```svg\n<svg><script>alert(1)</script></svg>\n```");
        assert!(!bad.contains("<img") && bad.contains("&lt;script&gt;"), "{bad}");
    }

    #[test]
    fn other_code_blocks_stay_code() {
        let h = to_html("```rust\nfn main() { let a = 1 < 2; }\n```");
        assert!(h.contains("<pre><code") && h.contains("1 &lt; 2"), "{h}");
    }
}
