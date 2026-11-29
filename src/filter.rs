/// 3.1 (plano RAG): pre-filtro deterministico do RAW — so o
/// conhecimento duravel chega ao extrator (zero LLM). Small-talk,
/// fragmentos, conselhos e narracao de progresso caem ANTES de
/// gastar o kernel.
///
/// Decisoes (fiéis ao plano, adaptadas ao bebe):
/// - planos ("vou X", "decidi X") NAO caem: para o bebe isso e a
///   decisao duravel, nao narracao
/// - passo 2: o filtro decide sobre o que o USER DISSE (o text da
///   entrada); a resposta (campo answer, quando ha) entra no
///   extrator sem filtro proprio (sleep::extract_base)
use crate::text::{norm_pt, tokenize};

/// Aberturas de small-talk (pt, ja normalizadas). Frases de uma
/// palavra so batem a palavra inteira, nao o prefixo ("sim, o preco
/// e X" tem de sobreviver).
const SMALL_TALK: &[&str] = &[
    "ola", "oi", "bom dia", "boa tarde", "boa noite", "tudo bem",
    "obrigado", "obrigada", "obrigad", "valeu", "combinado",
    "beleza", "perfeito", "entendido", "entendi", "show", "top",
    "ok", "tchau", "falamos", "ate mais", "de nada",
];

/// Conselhos: "NO advice" — direcao momentanea, nao conhecimento
/// duravel do user.
const ADVICE: &[&str] = &[
    "deverias", "deves", "aconselho", "sugiro", "poderias", "tenta",
];

/// Narracao de progresso: estado passageiro ("acabei de X").
/// "NO plans, NO progress narration" (a decisao dura e outra
/// classe: 3.3 apanha-a).
const NARRATION: &[&str] = &[
    "acabei de", "ja fiz", "ja terminei", "so isso", "isto e tudo",
    "nada mais", "era so isso",
];

/// "ola, tudo bem" -> "ola tudo bem": a pontuacao nao pode bloquear
/// o casamento ("Ola," e small-talk tanto quanto "Ola").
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

/// Sinal que justifica uma entrada curta: numero (um preco, uma
/// medida, um ano), data, email, url, caminho — exatamente a
/// materia-prima que o extrator pequeno perde (3.3).
fn has_signal(t: &str) -> bool {
    t.chars().any(|c| c.is_ascii_digit())
        || t.contains('@')
        || t.contains("http")
        || t.contains('\\')
        || t.contains("~/")
}

/// A entrada avanca para extracao? (true = fica).
pub fn keep(raw: &str) -> bool {
    let t = raw.trim();
    if t.len() < 25 {
        return false;
    }
    // normaliza e retira pontuacao: "Ola," e small-talk tanto quanto
    // "Ola" (a virgula nao pode bloquear o casamento de prefixo)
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
    // entrada curta so vive com sinal; sem sinal, <6 tokens de
    // conteudo = conversa, nao memoria
    if tokenize(t).len() < 6 && !has_signal(t) {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_talk_ca() {
        assert!(!keep("ola tudo bem?"));
        assert!(!keep("Obrigado pela ajuda com o projeto!"));
        assert!(!keep("ok"));
        assert!(!keep("tchau ate mais"));
    }

    #[test]
    fn small_talk_com_pontuacao_tambem_ca() {
        // a virgula apos a abertura nao pode passar o filtro
        assert!(!keep("Ola, tudo bem? So estava a passar para dizer ola."));
        assert!(!keep("Oi! Como vai tudo por ai?"));
    }

    #[test]
    fn sim_com_facto_sobrevive() {
        // "sim" como abertura nao pode matar um facto
        assert!(keep("sim, o preco da Netflix passou a ser 15,99 EUR"));
    }

    #[test]
    fn facto_curto_com_sinal_sobrevive() {
        assert!(keep("O custo mensal passou para 15,99"));
        assert!(keep("A password nova e Xk9#mP2"));
        assert!(keep("O prazo do contrato e ate 2027-03-01"));
    }

    #[test]
    fn facto_curto_sem_sinal_ca() {
        assert!(!keep("Mudei a password"));
        assert!(!keep("Estou bem, obrigado"));
    }

    #[test]
    fn conselho_ca_e_decisao_sobrevive() {
        assert!(!keep("Deverias fazer backup do projeto todas as semanas"));
        assert!(keep("Decidi que o projeto vai usar Neo4j para o grafo"));
    }

    #[test]
    fn narracao_ca() {
        assert!(!keep("Acabei de fazer o deploy e tudo a correr bem agora"));
    }
}
