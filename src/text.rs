/// Fase 2 (plano RAG): ferramentas de texto deterministico — a base do
/// scorer de keywords e do check de grounding. Sem LLM.
///
/// norm_pt e partilhada com os evals (que a usavam em privado): o
/// scoring da acuracia e o scoring da relevancia tem de usar a mesma
/// normalizacao, senao os numeros nao se comparam.

/// Minusculas + sem acentos (pt). A comparacao de termos em todo o
/// sistema passa por aqui.
pub fn norm_pt(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.to_lowercase().chars() {
        match c {
            'á' | 'à' | 'ã' | 'â' => out.push('a'),
            'é' | 'ê' => out.push('e'),
            'í' => out.push('i'),
            'ó' | 'õ' | 'ô' => out.push('o'),
            'ú' => out.push('u'),
            'ç' => out.push('c'),
            _ => out.push(c),
        }
    }
    out
}

/// Palavras de funcao do pt que nao carregam conteudo para o scoring.
/// ATENCAO: nao pode haver aqui nenhum termo que seja trigger de kind
/// (password, custo, prazo, quando, ...) — os triggers correm sobre os
/// tokens DEPOIS deste filtro.
const STOPWORDS: &[&str] = &[
    "que", "e", "a", "o", "as", "os", "de", "da", "do", "das", "dos",
    "em", "no", "na", "nos", "nas", "ao", "aos", "pelo", "pela", "por",
    "com", "sem", "para", "pra", "sob", "sobre", "contra", "entre",
    "como", "qual", "quais", "onde", "quanto", "quanta", "quantos",
    "quantas", "quem", "cujo", "cuja", "seu", "sua", "seus", "suas",
    "meu", "minha", "meus", "minhas", "teu", "tua", "teus", "tuas",
    "dele", "dela", "deles", "delas", "eu", "tu", "ele", "ela", "eles",
    "elas", "voce", "voces", "ha", "ter", "tem", "estao", "esta", "foi",
    "foram", "ser", "sao", "se", "ja", "ainda", "so", "mais", "menos",
    "muito", "muita", "muitos", "muitas", "tambem", "nao", "sim",
    "entao", "mas", "ou", "porque", "posso", "pode", "sei",
];

/// 6.4: tokens de uma PERGUNTA para o matcher da cache: norm_pt +
/// separar em alfanumericos (>=2 chars), SEM retirar stopwords.
/// A identidade da pergunta tambem mora nas palavras de funcao
/// ("onde e que eu moro" vs "onde e que eu trabalho"): o scoring de
/// relevancia (tokenize) descarta-as; o matching de identidade nao.
pub fn question_tokens(s: &str) -> Vec<String> {
    let n = norm_pt(s);
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for c in n.chars() {
        if c.is_ascii_alphanumeric() {
            cur.push(c);
        } else if !cur.is_empty() {
            if cur.len() >= 2 {
                out.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
    }
    if cur.len() >= 2 {
        out.push(cur);
    }
    out
}

/// Tokens de conteudo de um texto: norm_pt + separar em alfanumericos
/// (>=2 chars) + retirar stopwords. "32gb" e um token; "2025" e um
/// token (os numeros carregam: "em 2025" ancora a claim certa).
pub fn tokenize(s: &str) -> Vec<String> {
    let n = norm_pt(s);
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in n.chars() {
        if c.is_ascii_alphanumeric() {
            cur.push(c);
        } else if !cur.is_empty() {
            push_token(&mut out, &cur);
            cur.clear();
        }
    }
    if !cur.is_empty() {
        push_token(&mut out, &cur);
    }
    out
}

fn push_token(out: &mut Vec<String>, t: &str) {
    if t.len() < 2 {
        return;
    }
    if STOPWORDS.contains(&t) {
        return;
    }
    if !out.contains(&t.to_string()) {
        out.push(t.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn norm_pt_igual_ao_dos_evals() {
        assert_eq!(norm_pt("Trabalha na ACME?"), "trabalha na acme?");
        assert_eq!(norm_pt("ecrã"), "ecra");
        assert_eq!(norm_pt("açaõ"), "acao");
    }

    #[test]
    fn tokenize_filtra_stopwords_e_mantem_numeros() {
        let t = tokenize("Qual é o custo mensal da Netflix agora?");
        assert_eq!(t, vec!["custo", "mensal", "netflix", "agora"]);
    }

    #[test]
    fn tokenize_nao_filtr_triggers_de_kind() {
        // "password", "preco", "prazo", "quando" sao triggers: tem de
        // sobreviver ao filtro de stopwords
        let t = tokenize("A password antiga era qual, quando?");
        assert!(t.contains(&"password".to_string()));
        assert!(t.contains(&"quando".to_string()));
        let t = tokenize("Que prazo tem?");
        assert!(t.contains(&"prazo".to_string()));
    }

    #[test]
    fn tokens_unicos_e_ordem() {
        let t = tokenize("netflix e a netflix");
        assert_eq!(t, vec!["netflix"]);
    }
}
