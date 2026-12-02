// 5.10 (A4): diff por linhas (LCS) — puro, testavel, sem
// dependencias. O snapshot CoW usa-o para mostrar ao user o que o
// agente mudou (antes = o snapshot, depois = o ficheiro no disco).

/// uma linha do diff: o signo (+/-/espaco) e o texto da linha
/// (sem o \n; o desenho decide a cor e o prefixo)
pub struct DiffLine {
    pub signo: u8,
    pub texto: String,
}

impl DiffLine {
    pub fn mais(&self) -> bool {
        self.signo == b'+'
    }
    pub fn menos(&self) -> bool {
        self.signo == b'-'
    }
}

/// o teto do produto n*m da tabela LCS (acima, diff simples: tudo
/// menos + tudo mais — nao vale 400MB de tabela para um diff)
const LCS_TETO: usize = 25_000_000;

/// diff por linhas: o conjunto minimo de mudancas que transforma
/// `antes` em `depois`. Linhas iguais espacadas no meio mantem-se
/// (contexto)
pub fn diff_linhas(antes: &str, depois: &str) -> Vec<DiffLine> {
    let a: Vec<&str> = split(antes);
    let d: Vec<&str> = split(depois);
    let (n, m) = (a.len(), d.len());
    if n == 0 && m == 0 {
        return Vec::new();
    }
    // caso simples sem tabela: um lado vazio
    if n == 0 {
        return d
            .iter()
            .map(|l| DiffLine { signo: b'+', texto: l.to_string() })
            .collect();
    }
    if m == 0 {
        return a
            .iter()
            .map(|l| DiffLine { signo: b'-', texto: l.to_string() })
            .collect();
    }
    // tabela LCS (a[i..] x d[j..]) — bounded por LCS_TETO
    if n * m > LCS_TETO {
        let mut out: Vec<DiffLine> = a
            .iter()
            .map(|l| DiffLine { signo: b'-', texto: l.to_string() })
            .collect();
        out.extend(d.iter().map(|l| DiffLine {
            signo: b'+',
            texto: l.to_string(),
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
            out.push(DiffLine { signo: b' ', texto: a[i].to_string() });
            i += 1;
            j += 1;
        } else if t[i + 1][j] >= t[i][j + 1] {
            out.push(DiffLine { signo: b'-', texto: a[i].to_string() });
            i += 1;
        } else {
            out.push(DiffLine { signo: b'+', texto: d[j].to_string() });
            j += 1;
        }
    }
    while i < n {
        out.push(DiffLine { signo: b'-', texto: a[i].to_string() });
        i += 1;
    }
    while j < m {
        out.push(DiffLine { signo: b'+', texto: d[j].to_string() });
        j += 1;
    }
    out
}

/// o diff em texto (o que a TUI/CLI mostram): prefixo +/-/espaco +
/// linha
pub fn diff_texto(diff: &[DiffLine]) -> String {
    diff.iter()
        .map(|l| format!("{}{}", l.signo as char, l.texto))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 5.12 (P2.5): o preview da review de edicoes (o que a TUI mostra
/// ANTES de perguntar s/n): so as linhas MUDADAS (o contexto nao
/// ajuda a decidir), teto de 40 linhas mudadas (o resto vai na
/// contagem final) e de 200 chars por linha (uma linha gigante nao
/// e reviewavel). Puro, testavel
pub fn revisao_preview(diff: &[DiffLine]) -> String {
    const LINHAS_MUDADAS_MAX: usize = 40;
    const LINHA_MAX: usize = 200;
    let mut out = Vec::new();
    let mut mudadas = 0usize;
    let mut cortadas_linhas = 0usize;
    for l in diff {
        if l.signo == b' ' {
            continue; // contexto: fora do preview
        }
        if mudadas >= LINHAS_MUDADAS_MAX {
            cortadas_linhas += 1;
            continue;
        }
        mudadas += 1;
        let chars: Vec<char> = l.texto.chars().collect();
        let txt: String = if chars.len() > LINHA_MAX {
            let t: String = chars[..LINHA_MAX].iter().collect();
            format!("{t} ... ({} chars)", chars.len())
        } else {
            l.texto.trim_end_matches('\n').to_string()
        };
        out.push(format!("{}{}", l.signo as char, txt));
    }
    let (plus, minus) = contagem(diff);
    if out.is_empty() {
        return "(sem mudancas)".to_string();
    }
    let mut s = out.join("\n");
    s.push_str(&format!("\n[+{plus} -{minus} linhas]"));
    if cortadas_linhas > 0 {
        s.push_str(&format!(" ({} linhas cortadas)", cortadas_linhas));
    }
    s
}

/// conta as mudancas (a badge do diff: "+3 -1")
pub fn contagem(diff: &[DiffLine]) -> (usize, usize) {
    let (mut plus, mut minus) = (0usize, 0usize);
    for l in diff {
        if l.mais() {
            plus += 1;
        } else if l.menos() {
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
    fn identico_nao_tem_mudancas() {
        let d = diff_linhas("a\nb\nc\n", "a\nb\nc\n");
        let (_, minus) = contagem(&d);
        let (plus, _) = contagem(&d);
        assert_eq!(plus, 0);
        assert_eq!(minus, 0);
        assert_eq!(d.len(), 3);
    }

    #[test]
    fn adicionar_no_fim() {
        let d = diff_linhas("a\nb\n", "a\nb\nc\n");
        // 2 linhas de contexto + 1 mais (3 no total)
        assert_eq!(d.len(), 3);
        assert!(d[2].mais());
        assert_eq!(d[2].texto, "c\n");
    }

    #[test]
    fn remover_do_meio() {
        let d = diff_linhas("a\nb\nc\n", "a\nc\n");
        assert_eq!(contagem(&d), (0, 1));
        assert!(d.iter().any(|l| l.menos() && l.texto == "b\n"));
    }

    #[test]
    fn substituir_uma_linha() {
        let d = diff_linhas("a\nx\nc\n", "a\ny\nc\n");
        assert_eq!(contagem(&d), (1, 1));
    }

    #[test]
    fn vazio_para_cheio_e_o_inverso() {
        let d = diff_linhas("", "a\nb\n");
        assert_eq!(contagem(&d), (2, 0));
        let d = diff_linhas("a\nb\n", "");
        assert_eq!(contagem(&d), (0, 2));
    }

    #[test]
    fn move_de_linha_e_substitui_nao_duplica() {
        // a mesma linha a mudar de sitio: 1 menos + 1 mais (LCS
        // mantem a instancia comum)
        let d = diff_linhas("x\ny\nz\n", "y\nx\nz\n");
        assert_eq!(contagem(&d), (1, 1));
    }

    #[test]
    fn diff_texto_tem_prefixo() {
        let d = diff_linhas("a\n", "b\n");
        let t = diff_texto(&d);
        assert!(t.contains('-'));
        assert!(t.contains('+'));
        assert!(t.contains("a\n"));
        assert!(t.contains("b\n"));
    }

    #[test]
    fn p25_preview_so_as_mudadas_e_a_contagem() {
        let d = diff_linhas("a\nx\nc\n", "a\ny\nc\n");
        let p = revisao_preview(&d);
        // so as linhas mudadas (a e c, de contexto, nao aparecem)
        assert!(p.contains("-x"));
        assert!(p.contains("+y"));
        assert!(!p.contains(" c"));
        assert!(p.contains("[+1 -1 linhas]"));
        // sem mudancas: o aviso explicito
        assert_eq!(revisao_preview(&diff_linhas("a\n", "a\n")), "(sem mudancas)");
    }

    #[test]
    fn p25_preview_capita_linhas_e_tamanho() {
        // 60 linhas mudadas: 40 no preview + a contagem das cortadas
        let antes = (0..60).map(|i| format!("a{i}\n")).collect::<String>();
        let depois = (0..60).map(|i| format!("b{i}\n")).collect::<String>();
        let d = diff_linhas(&antes, &depois);
        let p = revisao_preview(&d);
        // 120 mudadas (60 menos + 60 mais): 40 no preview, o resto
        // na contagem
        assert!(p.contains("80 linhas cortadas"));
        assert!(p.contains("[+60 -60 linhas]"));
        // as primeiras mudadas aparecem (o diff emite as remocoes
        // antes das adicoes quando nao ha linha comum)
        assert!(p.contains("-a0"));
        assert!(!p.contains("+b0"));
        // uma linha gigante: cortada a 200 chars com o marcador
        let d = diff_linhas("x\n", &format!("y{}\n", "z".repeat(500)));
        let p = revisao_preview(&d);
        assert!(p.contains("... ("));
        let linha: Vec<&str> = p.lines().filter(|l| l.starts_with('+')).collect();
        assert!(linha.iter().all(|l| l.chars().count() < 230));
    }
}
