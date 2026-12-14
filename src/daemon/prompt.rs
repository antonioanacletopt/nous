//! 5.42: the pure prompt/detection helpers — extracted from
//! daemon.rs for the modularization (docs/daemon-modularization.md,
//! step 1: prompt.rs). Zero Daemon state: every function is pure
//! (the same input gives the same output, always). The callers
//! in daemon.rs re-export these (the behavior is byte-for-byte
//! identical; the 610 tests protect it).

/// 5.42: the question asks for the FINANCIAL REPORT (the lexical
/// signal: "relatorio financeiro" / "financial report"). Pure
/// (testable).
pub fn asks_for_fin_report(q: &str) -> bool {
    let low = q.to_lowercase();
    (low.contains("relat") && low.contains("financ"))
        || low.contains("financial report")
}

/// 5.42: the question asks for a REAL IMAGE (a photo, a picture —
/// not a drawing). The signal is lexical: the object is an image
/// word AND the verb is "show/give me" (not "draw/desenha"). A
/// drawing request ("desenha uma flor") goes to canvas_draw, not
/// canvas_image. Pure (testable); the same pattern as
/// asks_for_fin_report.
pub fn asks_for_real_image(q: &str) -> bool {
    let low = q.to_lowercase();
    let image_word = [
        "foto", "fotografia", "imagem real", "picture", "photo",
        "imagem de", "photo of", "picture of", "imagem da",
        "imagem do", "imagem de cabo", "imagem de portugal",
    ]
    .iter()
    .any(|w| low.contains(w));
    // "mostra uma imagem" / "show me a photo" / "dá-me uma foto"
    let show_verb = [
        "mostra", "mostrar", "dá", "dar", "dai", "diz", "show",
        "give", "put a", "put", "quero ver", "show me",
    ]
    .iter()
    .any(|w| low.contains(w));
    // NOT a drawing request: "desenha" / "draw" / "ilustra"
    let is_drawing = [
        "desenha", "desenhar", "desenho", "draw", "ilustra",
        "ilustração", "ilustracao", "sketch",
    ]
    .iter()
    .any(|w| low.contains(w));
    image_word && show_verb && !is_drawing
}

/// 5.38: the question asks to CREATE or CHANGE a page (a page, a
/// report, a template + a verb of change). Pure (testable); the
/// signal is lexical, like asks_for_fin_report
pub fn asks_for_page_change(q: &str) -> bool {
    let low = crate::text::norm_pt(q);
    let object = ["pagina", "page", "relatorio", "report", "template"]
        .iter()
        .any(|w| low.contains(w));
    let change = [
        "cria", "criar", "crie", "muda", "mudar", "altera", "alterar", "acrescenta",
        "acrescentar", "adiciona", "adicionar", "remove", "remover", "tira", "tirar",
        "coloca", "edita", "editar", "corrige", "corrigir", "troca",
        "trocar", "create", "change", "add ", "edit", "rename", "fix ",
    ]
    .iter()
    .any(|w| low.contains(w));
    object && change
}

/// 5.12 (P2.1): the CWD embedded in the RAW's context. The TUI/REPL writes
/// "CWD: <path>" in the context; the oracle (no CWD) sends a free
/// context. The CWD is the session's key (the per-project
/// conversation) and the tools' working directory
pub fn ctx_with_cwd(ctx: &str, cwd: Option<&str>) -> String {
    match cwd {
        Some(c) if !c.trim().is_empty() && !ctx.contains("CWD: ") => {
            format!("{ctx}. CWD: {c}")
        }
        _ => ctx.to_string(),
    }
}

/// 5.12 (P2.1): extract the CWD from the RAW's context. There is
/// no single format (the context is free text of the caller), so
/// the parser only recognizes the two markers that Nous
/// itself produces; any other = None (outside the filtered session).
pub fn cwd_from_context(ctx: &str) -> Option<String> {
    if let Some(i) = ctx.find("CWD: ") {
        let rest = &ctx[i + "CWD: ".len()..];
        // the path goes until the project marker (the path may
        // contain spaces and dots; the ". Projeto atual:" is the end)
        let end = rest.find(". Projeto atual:").unwrap_or(rest.len());
        let c = rest[..end].trim();
        if !c.is_empty() {
            return Some(c.to_string());
        }
    }
    if let Some(i) = ctx.find("(directoria ") {
        let rest = &ctx[i + "(directoria ".len()..];
        let end = rest.find(')').unwrap_or(rest.len());
        let c = rest[..end].trim();
        if !c.is_empty() {
            return Some(c.to_string());
        }
    }
    None
}

/// 5.12 (P2.1): normalization to compare CWDs (case-insensitive,
/// without trailing separators) — the same folder written in
/// slightly different forms is the same project
pub fn cwd_norm(c: &str) -> String {
    c.trim()
        .trim_end_matches(['/', '\\'])
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fin_report_is_detected() {
        assert!(asks_for_fin_report("mostra o relatorio financeiro"));
        assert!(asks_for_fin_report("show the financial report"));
        assert!(!asks_for_fin_report("mostra o relatorio"));
    }

    #[test]
    fn real_image_is_detected() {
        assert!(asks_for_real_image("mostra-me uma foto de lisboa"));
        assert!(asks_for_real_image("show me a photo of paris"));
        assert!(!asks_for_real_image("desenha uma flor"));
        assert!(!asks_for_real_image("mostra o relatorio"));
    }

    #[test]
    fn page_change_is_detected() {
        assert!(asks_for_page_change("cria uma pagina nova"));
        assert!(asks_for_page_change("edita o relatorio"));
        assert!(!asks_for_page_change("mostra a pagina"));
    }

    #[test]
    fn ctx_cwd_roundtrip() {
        let ctx = "projeto teste";
        let with = ctx_with_cwd(ctx, Some("C:\\proj\\x"));
        assert!(with.contains("CWD: C:\\proj\\x"));
        assert_eq!(cwd_from_context(&with).unwrap(), "C:\\proj\\x");
        let no_cwd = ctx_with_cwd(ctx, None);
        assert_eq!(no_cwd, ctx);
        assert_eq!(cwd_from_context(&no_cwd), None);
    }

    #[test]
    fn cwd_norm_is_deterministic() {
        assert_eq!(cwd_norm("C:\\a\\b\\"), cwd_norm("C:\\a\\b"));
        assert_eq!(cwd_norm("  C:\\a  "), cwd_norm("C:\\a"));
    }
}
