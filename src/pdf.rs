/// BUILD 5.17: PDF reading.
///
/// Pure Rust (pdf-extract): no external process, no Windows-only
/// API — the same code runs on Windows and Linux. The statement
/// parser (stmt) works on the extracted text; this module only
/// does the extraction.
use anyhow::{Context, Result};
use std::path::Path;

/// the text of a PDF, page by page. The layout order of the
/// statements (the columns' lines) survives the extraction —
/// that is what the parser eats.
pub fn extract_pages(path: &Path) -> Result<Vec<String>> {
    let s = path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("pdf: caminho invalido: {}", path.display()))?;
    // 5.17 (500 fix): pdf-extract can PANIC on unusual PDFs instead of
    // returning an error — MEASURED: a bank statement with the legacy
    // "StandardEncoding" encoding aborts the reader's thread (lib.rs
    // 359), and a panic in a request thread dies as an orphan EMPTY 500.
    // The panic is caught and turned into a readable error: the tool
    // reports it, the model tells the user, the ask survives
    let s_owned = s.to_string();
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        pdf_extract::extract_text_by_pages(&s_owned)
    })) {
        Ok(r) => r
            .map_err(|e| anyhow::anyhow!("pdf: {e}"))
            .with_context(|| format!("pdf: nao consegui ler {}", path.display())),
        Err(_) => Err(anyhow::anyhow!(
            "pdf: o formato deste ficheiro e invulgar e o leitor falhou \
sem recuperar ({}) — converte para um PDF normal e tenta de novo",
            path.display()
        )),
    }
}

/// the whole file's text (the pages joined by a blank line).
pub fn extract_text(path: &Path) -> Result<String> {
    Ok(extract_pages(path)?.join("\n\n"))
}

/// a MINIMAL VALID pdf (1 page, one line of text per item). The
/// test fixtures must be REAL pdfs (a hand-written text file would
/// not test the extraction): the xref offsets are computed, so the
/// file is valid by construction. Test-only (the fin's tests build
/// their synthetic statements with it)
#[cfg(test)]
pub(crate) fn build_pdf(lines: &[&str]) -> Vec<u8> {
    build_pdf_encoding(lines, None)
}

/// build_pdf with an explicit /Encoding on the font. 5.17 regression
/// fixture: the legacy "StandardEncoding" (real bank statements use it)
/// made pdf-extract panic instead of erroring
#[cfg(test)]
pub(crate) fn build_pdf_encoding(lines: &[&str], encoding: Option<&str>) -> Vec<u8> {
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
        let font = match encoding {
            Some(e) => format!(
                "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /{e} >>"
            ),
            None => "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        };
        let objects: Vec<String> = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
               /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>"
                .to_string(),
            format!(
                "<< /Length {} >>\nstream\n{}\nendstream",
                content.len(),
                content
            ),
            font,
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
        out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_pdf(name: &str, lines: &[&str]) -> std::path::PathBuf {
        let p = std::env::temp_dir()
            .join(format!("nous-pdf-{name}-{}", std::process::id()))
            .with_extension("pdf");
        std::fs::write(&p, build_pdf(lines)).expect("write");
        p
    }

    #[test]
    fn extract_reads_a_valid_pdf() {
        let p = tmp_pdf("read", &["linha um", "linha dois"]);
        let pages = extract_pages(&p).expect("extract");
        assert_eq!(pages.len(), 1);
        let t = pages[0].to_lowercase();
        assert!(t.contains("linha um"), "faltou a 1a linha: {t}");
        assert!(t.contains("linha dois"), "faltou a 2a linha: {t}");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn a_missing_file_is_an_error() {
        let p = std::env::temp_dir().join(format!("nous-pdf-naoexiste-{}", std::process::id()));
        assert!(extract_pages(&p).is_err());
    }

    #[test]
    fn a_legacy_encoding_is_extracted_not_a_panic() {
        // 5.17 (500 fix): MEASURED live — a real bank statement with
        // the legacy "StandardEncoding" made pdf-extract PANIC inside
        // fin_ingest: the request thread died and the client got an
        // orphan EMPTY 500 (tiny_http answers a dropped request that
        // way). The vendored patch maps the encoding (the table
        // already existed in the crate): the statement is readable
        let p = std::env::temp_dir()
            .join(format!("nous-pdf-stdenc-{}", std::process::id()))
            .with_extension("pdf");
        std::fs::write(&p, build_pdf_encoding(&["linha um"], Some("StandardEncoding")))
            .expect("write");
        let pages = extract_pages(&p).expect("o encoding legado e leivel (patch 5.17)");
        let t = pages[0].to_lowercase();
        assert!(t.contains("linha um"), "faltou o texto: {t}");
        let _ = std::fs::remove_file(&p);
    }
}
