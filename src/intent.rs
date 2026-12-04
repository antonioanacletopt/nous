/// 6.5 (RAG plan): intent classification → prompt layers.
///
/// Deterministic (norm_pt + triggers/regex), NO LLM: the intent
/// decides (1) which context layers the baby sees (auto_context:
/// full/compact/minimal) and (2) which extra instruction enters the
/// prompt.
///
/// Layers (auto_context):
/// - full: primary claims + expanded (2.5) + gates + core — the
///   pre-6.5 default; the golden set protects this identity
/// - compact: only primary claims, no expanded — used in the 6.1 maps
///   (one domain at a time)
/// - minimal: no claims — greeting (deterministic reply, no LLM)
///
/// [A: intent_classifier.py, auto_context_service.py full/compact/minimal]
use crate::text::{norm_pt, tokenize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intent {
    /// Short greeting → deterministic reply (no LLM, no claims)
    Greeting,
    /// "por que" → evidence-first (the evidence BEFORE the explanation)
    Why,
    How,
    When,
    Cost,
    /// gate regex → the gate rule is forced into the instruction
    Gate,
    /// "o que sabes sobre X" → panoramic reply (6.1 does the map-reduce)
    Panorama,
    Neutral,
}

impl Intent {
    pub fn as_str(&self) -> &'static str {
        match self {
            Intent::Greeting => "greeting",
            Intent::Why => "why",
            Intent::How => "how",
            Intent::When => "when",
            Intent::Cost => "cost",
            Intent::Gate => "gate",
            Intent::Panorama => "panorama",
            Intent::Neutral => "neutral",
        }
    }
}

/// Greeting phrases (searched in the full normalized text).
const GREETINGS: &[&str] = &[
    "bom dia", "boa tarde", "boa noite", "obrigado", "obrigada",
    "tchau", "adeus", "hey", "ola", "oi",
];
/// build 5.15 (phase 4): the EN greetings (the reply is in the config
/// language; the classification accepts both)
const GREETINGS_EN: &[&str] = &[
    "hi", "hello", "good morning", "good afternoon", "good evening",
    "thanks", "thank you", "bye", "goodbye", "see you",
];
/// 6.5: "por que" → evidence-first (the reference uses
/// r"\bporqu(e|ê)\b|\bpor\s+que\b")
const WHY: &[&str] = &["por que", "porque", "porquê", "por que motivo", "qual o motivo"];
/// 6.5: sensitive terms — the vocabulary that activates the kind in
/// gate claims. ONLY a sensitive term is NOT a gate intent: "qual e
/// a password?" is a SECRET question (the prompt must be the
/// baseline one — the golden set protects this); gate is a question
/// about the RULE ("posso partilhar a password?").
const GATE_TRIGGERS: &[&str] = &[
    "password", "pass", "pin", "segredo", "acesso", "chave", "token",
];
/// 6.5: rule words — the FORCED gate instruction only enters with a
/// sensitive term + one of these (gate claims always enter the prompt
/// via select()).
const GATE_RULE_WORDS: &[&str] = &[
    "regra", "devo", "devia", "posso", "pode", "permite", "proibid",
    "autorizad",
];
/// 6.5: panorama → broad reply (6.1 consumes this intent)
const PANORAMA: &[&str] = &[
    "o que sabes", "o que sais", "fala-me", "conta-me", "resumo",
    "panorama", "lista", "sobre tudo", "o que tens",
];
const COST: &[&str] = &["custo", "custa", "preco", "mensalidade", "quanto"];
const WHEN: &[&str] = &["quando"];
const HOW: &[&str] = &["como"];

/// 6.5: classify the intent. Order = priority: greeting only in
/// short phrases; gate wins (rules rank above the reading intent);
/// por que > custo > quando > como > panorama.
pub fn classify(text: &str) -> Intent {
    let n = norm_pt(text);
    let content = tokenize(&n);
    // greeting: short phrase (<=2 content tokens) with a greeting
    // word. "bom dia, qual e o custo da netflix" has content > 2
    // and falls into Cost — the baby greets and answers.
    let is_greet = |w: &str| {
        n == *w || n.ends_with(&format!(" {w}")) || n.starts_with(&format!("{w} "))
    };
    if content.len() <= 2
        && (GREETINGS.iter().any(|g| is_greet(*g))
            || GREETINGS_EN.iter().any(|g| is_greet(*g)))
    {
        return Intent::Greeting;
    }
    let has = |ws: &[&str]| ws.iter().any(|w| n.contains(w));
    // gate = rule + sensitive term. Only the sensitive term is a
    // secret question (the claim line already says "valor encriptado"
    // and the epistemic prompt already explains the token — nothing
    // to add).
    if has(GATE_TRIGGERS) && has(GATE_RULE_WORDS) {
        return Intent::Gate;
    }
    if has(WHY) {
        return Intent::Why;
    }
    if has(COST) {
        return Intent::Cost;
    }
    if has(WHEN) {
        return Intent::When;
    }
    if has(HOW) {
        return Intent::How;
    }
    if has(PANORAMA) {
        return Intent::Panorama;
    }
    Intent::Neutral
}

/// 6.5: the deterministic greeting reply (the minimal layer doesn't
/// even reach the LLM: greeting doesn't spend the kernel).
pub fn greeting_reply(text: &str, lang: crate::lang::Idioma) -> String {
    let n = norm_pt(text);
    let thanks = n.contains("obrigado")
        || n.contains("obrigada")
        || n.contains("valeu")
        || n.contains("thank");
    let bye = n.contains("tchau")
        || n.contains("adeus")
        || n.contains("bye")
        || n.contains("see you");
    match lang {
        crate::lang::Idioma::Pt => {
            if thanks {
                "De nada. Em que mais te posso ajudar?".to_string()
            } else if bye {
                "Ate logo!".to_string()
            } else {
                "Ola! Em que te posso ajudar?".to_string()
            }
        }
        crate::lang::Idioma::En => {
            if thanks {
                "You're welcome. What else can I help you with?".to_string()
            } else if bye {
                "See you soon!".to_string()
            } else {
                "Hi! How can I help you?".to_string()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greeting_only_short_phrases() {
        assert_eq!(classify("bom dia"), Intent::Greeting);
        assert_eq!(classify("Olá"), Intent::Greeting);
        assert_eq!(classify("obrigado"), Intent::Greeting);
        assert_eq!(classify("tchau"), Intent::Greeting);
        // phase 4: the EN greetings are classified too
        assert_eq!(classify("hello"), Intent::Greeting);
        assert_eq!(classify("good morning"), Intent::Greeting);
        // with content > 2 tokens it's not a greeting
        assert_eq!(
            classify("bom dia, qual e o custo da netflix"),
            Intent::Cost
        );
        // "oi" only inside another word doesn't count ("oi" is its
        // own token; "oito" is not a greeting)
        assert_eq!(classify("oito"), Intent::Neutral);
    }

    #[test]
    fn gate_only_in_rule_questions() {
        // rule + sensitive term = gate (the forced instruction applies)
        assert_eq!(classify("posso partilhar a password do banco?"), Intent::Gate);
        assert_eq!(classify("que regra ha para os segredos?"), Intent::Gate);
        assert_eq!(classify("devo partilhar o pin?"), Intent::Gate);
        // only the sensitive term is a SECRET question: baseline
        // prompt (the golden set protects this)
        assert_eq!(classify("qual e a password da netflix"), Intent::Neutral);
        assert_eq!(classify("qual e o PIN do banco"), Intent::Neutral);
        // "quando expira a password" is a time question, not a rule
        // question
        assert_eq!(classify("quando expira a password"), Intent::When);
    }

    #[test]
    fn why_is_evidence_first() {
        assert_eq!(classify("por que a netflix subiu de preco?"), Intent::Why);
        assert_eq!(classify("porque mudei de trabalho"), Intent::Why);
    }

    #[test]
    fn cost_when_how_neutral() {
        assert_eq!(classify("qual e o custo da netflix"), Intent::Cost);
        assert_eq!(classify("quanto custa a mensalidade"), Intent::Cost);
        assert_eq!(classify("quando e o prazo do projeto"), Intent::When);
        assert_eq!(classify("como funciona o sono do bebe"), Intent::How);
        assert_eq!(classify("onde e que eu moro"), Intent::Neutral);
        assert_eq!(classify("o que e o canario"), Intent::Neutral);
    }

    #[test]
    fn panorama_only_broad_phrases() {
        assert_eq!(classify("o que sabes sobre o meu trabalho"), Intent::Panorama);
        assert_eq!(classify("fala-me do projeto canario"), Intent::Panorama);
        // definition is NOT panorama
        assert_eq!(classify("o que e o canario"), Intent::Neutral);
        // listing secrets is not a rule: it's panorama (the 6.1 layer)
        assert_eq!(classify("lista das minhas passwords"), Intent::Panorama);
    }

    #[test]
    fn greeting_replies() {
        use crate::lang::Idioma;
        assert!(greeting_reply("bom dia", Idioma::Pt).starts_with("Ola"));
        assert!(greeting_reply("obrigado", Idioma::Pt).starts_with("De nada"));
        assert!(greeting_reply("tchau", Idioma::Pt).starts_with("Ate"));
        // phase 4: the EN variant
        assert!(greeting_reply("hello", Idioma::En).starts_with("Hi"));
        assert!(greeting_reply("thank you", Idioma::En).starts_with("You're"));
        assert!(greeting_reply("bye", Idioma::En).starts_with("See you"));
    }
}
