//! Phase 2 (RAG plan): deterministic text utilities — the foundation of the
//! keyword scorer and the grounding check. No LLM.
//!
//! norm_pt is shared with the evals (which used it privately): the
//! accuracy scoring and the relevance scoring must use the same
//! normalization, otherwise the numbers are not comparable.

/// Lowercase + no accents (pt). Term comparison across the whole
/// system goes through here.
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

/// Portuguese function words that carry no content for scoring.
/// CAUTION: no term that is a kind trigger (password, custo, prazo,
/// quando, ...) may appear here — triggers run over the tokens AFTER
/// this filter.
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

/// 6.4: tokens of a QUESTION for the cache matcher: norm_pt + split
/// into alphanumerics (>=2 chars), WITHOUT removing stopwords.
/// The question's identity also lives in the function words
/// ("where do I live" vs "where do I work"): the relevance scoring
/// (tokenize) discards them; the identity matching does not.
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

/// Content tokens of a text: norm_pt + split into alphanumerics
/// (>=2 chars) + strip stopwords. "32gb" is a token; "2025" is a
/// token (numbers carry weight: "in 2025" anchors the right claim).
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
    fn norm_pt_matches_evals() {
        assert_eq!(norm_pt("Trabalha na ACME?"), "trabalha na acme?");
        assert_eq!(norm_pt("ecrã"), "ecra");
        assert_eq!(norm_pt("açaõ"), "acao");
    }

    #[test]
    fn tokenize_filters_stopwords_keeps_numbers() {
        let t = tokenize("Qual é o custo mensal da Netflix agora?");
        assert_eq!(t, vec!["custo", "mensal", "netflix", "agora"]);
    }

    #[test]
    fn tokenize_does_not_filter_kind_triggers() {
        // "password", "preco", "prazo", "quando" are triggers: they must
        // survive the stopwords filter
        let t = tokenize("A password antiga era qual, quando?");
        assert!(t.contains(&"password".to_string()));
        assert!(t.contains(&"quando".to_string()));
        let t = tokenize("Que prazo tem?");
        assert!(t.contains(&"prazo".to_string()));
    }

    #[test]
    fn tokens_unique_and_order() {
        let t = tokenize("netflix e a netflix");
        assert_eq!(t, vec!["netflix"]);
    }
}
