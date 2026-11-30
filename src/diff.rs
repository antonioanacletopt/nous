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
}
