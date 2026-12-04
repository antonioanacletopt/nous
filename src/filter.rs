/// 3.1 (RAG plan): deterministic pre-filter on RAW — only durable
/// knowledge reaches the extractor (zero LLM). Small-talk,
/// fragments, advice and progress narration drop BEFORE spending
/// the kernel.
///
/// Decisions (faithful to the plan, adapted to the baby):
/// - plans ("vou X", "decidi X") do NOT drop: for the baby this is
///   the durable decision, not narration
/// - step 2: the filter decides on what the USER SAID (the input's
///   text); the reply (answer field, when present) enters the
///   extractor without its own filter (sleep::extract_base)
use crate::text::{norm_pt, tokenize};

/// Small-talk openings (pt, already normalized). Single-word
/// phrases match the whole word, not the prefix ("sim, o preco e X"
/// must survive).
const SMALL_TALK: &[&str] = &[
    "ola", "oi", "bom dia", "boa tarde", "boa noite", "tudo bem",
    "obrigado", "obrigada", "obrigad", "valeu", "combinado",
    "beleza", "perfeito", "entendido", "entendi", "show", "top",
    "ok", "tchau", "falamos", "ate mais", "de nada",
];

/// Advice: "NO advice" — momentary direction, not the user's
/// durable knowledge.
const ADVICE: &[&str] = &[
    "deverias", "deves", "aconselho", "sugiro", "poderias", "tenta",
];

/// Progress narration: transient state ("acabei de X").
/// "NO plans, NO progress narration" (the durable decision is
/// another class: 3.3 catches it).
const NARRATION: &[&str] = &[
    "acabei de", "ja fiz", "ja terminei", "so isso", "isto e tudo",
    "nada mais", "era so isso",
];

/// "ola, tudo bem" -> "ola tudo bem": punctuation must not block
/// the match ("Ola," is small-talk just like "Ola").
fn strip_punct(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect()
}

fn starts_with_phrase(n: &str, p: &str) -> bool {
    if p.contains(' ') {
        n.starts_with(p)
    } else {
        n == p || n.starts_with(&format!("{p} "))
    }
}

/// Signal that justifies a short input: number (a price, a
/// measure, a year), date, email, url, path — exactly the
/// raw material the small extractor loses (3.3).
fn has_signal(t: &str) -> bool {
    t.chars().any(|c| c.is_ascii_digit())
        || t.contains('@')
        || t.contains("http")
        || t.contains('\\')
        || t.contains("~/")
}

/// Does the input advance to extraction? (true = kept).
pub fn keep(raw: &str) -> bool {
    let t = raw.trim();
    if t.len() < 25 {
        return false;
    }
    // normalize and strip punctuation: "Ola," is small-talk just
    // like "Ola" (the comma must not block the prefix match)
    let n = strip_punct(&norm_pt(t));
    for p in SMALL_TALK {
        if starts_with_phrase(&n, p) {
            return false;
        }
    }
    for p in ADVICE {
        if n.contains(p) {
            return false;
        }
    }
    for p in NARRATION {
        if n.contains(p) {
            return false;
        }
    }
    // short input only survives with signal; without signal, <6
    // tokens of content = conversation, not memory
    if tokenize(t).len() < 6 && !has_signal(t) {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_talk_drops() {
        assert!(!keep("ola tudo bem?"));
        assert!(!keep("Obrigado pela ajuda com o projeto!"));
        assert!(!keep("ok"));
        assert!(!keep("tchau ate mais"));
    }

    #[test]
    fn small_talk_with_punctuation_also_drops() {
        // the comma after the opening must not get through the filter
        assert!(!keep("Ola, tudo bem? So estava a passar para dizer ola."));
        assert!(!keep("Oi! Como vai tudo por ai?"));
    }

    #[test]
    fn sim_with_fact_survives() {
        // "sim" as an opening must not kill a fact
        assert!(keep("sim, o preco da Netflix passou a ser 15,99 EUR"));
    }

    #[test]
    fn short_fact_with_signal_survives() {
        assert!(keep("O custo mensal passou para 15,99"));
        assert!(keep("A password nova e Xk9#mP2"));
        assert!(keep("O prazo do contrato e ate 2027-03-01"));
    }

    #[test]
    fn short_fact_without_signal_drops() {
        assert!(!keep("Mudei a password"));
        assert!(!keep("Estou bem, obrigado"));
    }

    #[test]
    fn advice_drops_and_decision_survives() {
        assert!(!keep("Deverias fazer backup do projeto todas as semanas"));
        assert!(keep("Decidi que o projeto vai usar Neo4j para o grafo"));
    }

    #[test]
    fn narration_drops() {
        assert!(!keep("Acabei de fazer o deploy e tudo a correr bem agora"));
    }
}
