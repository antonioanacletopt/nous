/// 6.5 (plano RAG): classificacao de intencao → camadas de prompt.
///
/// Deterministica (norm_pt + triggers/regex), SEM LLM: a intencao
/// decide (1) que camadas de contexto o bebe ve (auto_context:
/// full/compact/minimal) e (2) que instrucao extra entra no prompt.
///
/// Camadas (auto_context):
/// - full: claims primarias + expandido (2.5) + gates + core — o
///   padrao de antes do 6.5; o golden set protege esta identidade
/// - compact: so claims primarias, sem expandido — usada nos maps do
///   6.1 (um dominio por vez)
/// - minimal: sem claims — greeting (resposta deterministica, sem LLM)
///
/// [A: intent_classifier.py, auto_context_service.py full/compact/minimal]
use crate::text::{norm_pt, tokenize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intent {
    /// Saudacao curta → resposta deterministica (sem LLM, sem claims)
    Greeting,
    /// "por que" → evidence-first (a evidencia ANTES da explicacao)
    Why,
    How,
    When,
    Cost,
    /// regex de gate → a regra de gate e forcada na instrucao
    Gate,
    /// "o que sabes sobre X" → resposta panoramica (o 6.1 faz o map-reduce)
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

/// Frases de saudacao (procuradas no texto inteiro normalizado).
const GREETINGS: &[&str] = &[
    "bom dia", "boa tarde", "boa noite", "obrigado", "obrigada",
    "tchau", "adeus", "hey", "ola", "oi",
];
/// 6.5: "por que" → evidence-first (a referencia usa
/// r"\bporqu(e|ê)\b|\bpor\s+que\b")
const WHY: &[&str] = &["por que", "porque", "porquê", "por que motivo", "qual o motivo"];
/// 6.5: termos sensiveis — o vocabulario que ativa o kind nas claims
/// de gate. SO um termo sensivel NAO e intencao gate: "qual e a
/// password?" e uma pergunta de SEGREDO (o prompt tem de ser o da
/// baseline — o golden set protege isto); gate e pergunta sobre a
/// REGRA ("posso partilhar a password?").
const GATE_TRIGGERS: &[&str] = &[
    "password", "pass", "pin", "segredo", "acesso", "chave", "token",
];
/// 6.5: palavras de regra — a instrucao FORCADA de gate so entra com
/// um termo sensivel + uma destas (as claims de gate ja entram sempre
/// no prompt via select()).
const GATE_RULE_WORDS: &[&str] = &[
    "regra", "devo", "devia", "posso", "pode", "permite", "proibid",
    "autorizad",
];
/// 6.5: panorama → resposta ampla (o 6.1 consome esta intencao)
const PANORAMA: &[&str] = &[
    "o que sabes", "o que sais", "fala-me", "conta-me", "resumo",
    "panorama", "lista", "sobre tudo", "o que tens",
];
const COST: &[&str] = &["custo", "custa", "preco", "mensalidade", "quanto"];
const WHEN: &[&str] = &["quando"];
const HOW: &[&str] = &["como"];

/// 6.5: classificar a intencao. Ordem = prioridade: greeting so em
/// frases curtas; gate manda (regras valem acima da intencao de
/// leitura); por que > custo > quando > como > panorama.
pub fn classify(text: &str) -> Intent {
    let n = norm_pt(text);
    let content = tokenize(&n);
    // greeting: frase curta (<=2 tokens de conteudo) com palavra de
    // saudacao. "bom dia, qual e o custo da netflix" tem conteudo > 2
    // e cai em Cost — o bebe sauda e responde.
    if content.len() <= 2
        && GREETINGS
            .iter()
            .any(|g| n == *g || n.ends_with(&format!(" {g}")) || n.starts_with(&format!("{g} ")))
    {
        return Intent::Greeting;
    }
    let has = |ws: &[&str]| ws.iter().any(|w| n.contains(w));
    // gate = regra + termo sensivel. So o termo sensivel e uma
    // pergunta de segredo (a linha da claim ja diz "valor encriptado"
    // e o prompt epistemico ja explica o token — nada a acrescentar).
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

/// 6.5: a resposta deterministica do greeting (a camada minimal nem
/// chega ao LLM: saudar nao gasta o kernel).
pub fn greeting_reply(text: &str) -> String {
    let n = norm_pt(text);
    if n.contains("obrigado") || n.contains("obrigada") || n.contains("valeu") {
        "De nada. Em que mais te posso ajudar?".to_string()
    } else if n.contains("tchau") || n.contains("adeus") {
        "Ate logo!".to_string()
    } else {
        "Ola! Em que te posso ajudar?".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greeting_apenas_frases_curtas() {
        assert_eq!(classify("bom dia"), Intent::Greeting);
        assert_eq!(classify("Olá"), Intent::Greeting);
        assert_eq!(classify("obrigado"), Intent::Greeting);
        assert_eq!(classify("tchau"), Intent::Greeting);
        // com conteudo > 2 tokens nao e greeting
        assert_eq!(
            classify("bom dia, qual e o custo da netflix"),
            Intent::Cost
        );
        // "oi" so dentro de outra palavra nao conta ("oi" e token
        // proprio; "oito" nao e saudacao)
        assert_eq!(classify("oito"), Intent::Neutral);
    }

    #[test]
    fn gate_so_em_perguntas_de_regra() {
        // regra + termo sensivel = gate (a instrucao forcada vale)
        assert_eq!(classify("posso partilhar a password do banco?"), Intent::Gate);
        assert_eq!(classify("que regra ha para os segredos?"), Intent::Gate);
        assert_eq!(classify("devo partilhar o pin?"), Intent::Gate);
        // so o termo sensivel e uma pergunta de SEGREDO: prompt de
        // baseline (o golden set protege isto)
        assert_eq!(classify("qual e a password da netflix"), Intent::Neutral);
        assert_eq!(classify("qual e o PIN do banco"), Intent::Neutral);
        // "quando expira a password" e uma pergunta de tempo, nao de
        // regra
        assert_eq!(classify("quando expira a password"), Intent::When);
    }

    #[test]
    fn why_e_evidence_first() {
        assert_eq!(classify("por que a netflix subiu de preco?"), Intent::Why);
        assert_eq!(classify("porque mudei de trabalho"), Intent::Why);
    }

    #[test]
    fn custo_quando_como_neutro() {
        assert_eq!(classify("qual e o custo da netflix"), Intent::Cost);
        assert_eq!(classify("quanto custa a mensalidade"), Intent::Cost);
        assert_eq!(classify("quando e o prazo do projeto"), Intent::When);
        assert_eq!(classify("como funciona o sono do bebe"), Intent::How);
        assert_eq!(classify("onde e que eu moro"), Intent::Neutral);
        assert_eq!(classify("o que e o canario"), Intent::Neutral);
    }

    #[test]
    fn panorama_so_frases_amplas() {
        assert_eq!(classify("o que sabes sobre o meu trabalho"), Intent::Panorama);
        assert_eq!(classify("fala-me do projeto canario"), Intent::Panorama);
        // definicao NAO e panorama
        assert_eq!(classify("o que e o canario"), Intent::Neutral);
        // listar segredos nao e uma regra: e panorama (a camada 6.1)
        assert_eq!(classify("lista das minhas passwords"), Intent::Panorama);
    }

    #[test]
    fn respostas_do_greeting() {
        assert!(greeting_reply("bom dia").starts_with("Ola"));
        assert!(greeting_reply("obrigado").starts_with("De nada"));
        assert!(greeting_reply("tchau").starts_with("Ate"));
    }
}
