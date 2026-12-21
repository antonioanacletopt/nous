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

/// 5.55 (A/B, 2026-12-21): the EN word "report" is a VERB too
/// ("report a short summary") — the A/B's coding task
/// false-triggered the page's guard through it ("then report a
/// short summary of the changes" + "edit code": both the object
/// and the change were present, and the guard bounced the valid
/// final answer). It counts as the page's OBJECT only in the
/// NOUN'S FORM: the whole word with a determiner/preposition in
/// front ("the report", "a report", "do relatório" — and one
/// adjective in between: "the monthly reports"). The PT
/// "relatorio" has no verb's form (the verb is "relatar") and
/// stays as the plain substring, like the other objects
/// (MEASURED: the A/B's task text must not trigger — "then report
/// a short summary" has no determiner before the verb; "add a
/// column to the report" must still trigger — the existing test)
fn report_as_object(low: &str) -> bool {
    const DET: &[&str] = &[
        "the", "a", "an", "this", "that", "these", "those", "my",
        "your", "our", "his", "her", "its", "their", "um", "uma",
        "uns", "umas", "do", "da", "dos", "das", "de", "esse",
        "essa", "esses", "essas",
    ];
    let tokens: Vec<&str> = low
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|t| !t.is_empty())
        .collect();
    tokens.iter().enumerate().any(|(i, t)| {
        if *t != "report" && *t != "reports" {
            return false;
        }
        // a determiner in the 3 tokens in front (the 1 = the
        // plain noun; the 2-3 = one adjective in between)
        (1usize..=3)
            .filter(|d| i >= *d)
            .any(|d| DET.iter().any(|x| tokens[i - d] == *x))
    })
}

/// 5.38: the question asks to CREATE or CHANGE a page (a page, a
/// report, a template + a verb of change). Pure (testable); the
/// signal is lexical, like asks_for_fin_report
pub fn asks_for_page_change(q: &str) -> bool {
    let low = crate::text::norm_pt(q);
    let object = ["pagina", "page", "relatorio", "template"]
        .iter()
        .any(|w| low.contains(w))
        // 5.55: the EN "report" needs the noun's form (the verb
        // "report X" is not a page — see report_as_object)
        || report_as_object(&low);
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
/// without trailing separators, separators unified to '/') — the same
/// folder written in slightly different forms is the same project.
///
/// MEASURED 2026-12-18 (the user: "I interrupt the conversation, come
/// back, I see it in the TUI but the model ignores it"): the same
/// project written with backslashes (C:\a\b, the Windows
/// current_dir().display()) and with slashes (C:/a/b, a pasted path,
/// a symlink, another caller) did NOT match (session_matches compared
/// the two normalized forms and they differed) — the session dropped
/// out of the model's context while the TUI still restored it. Now the
/// separators are unified (all to '/') before the comparison, so the
/// two forms are the same project
pub fn cwd_norm(c: &str) -> String {
    c.trim()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_lowercase()
        .to_string()
}

/// 5.15 (phase 4): the plain-text language few-shot (the local
/// oracle and the external agents keep the plain-text section; the
/// golden set protects the PT's exact bytes). The web chat uses the
/// rich variant (language_rich, still in daemon.rs)
pub const LANGUAGE_FEW_SHOT_PT: &str = "\nLINGUAGEM: a tua resposta e em \
portugues de Portugal (pt-PT), nunca em pt-BR; texto simples, sem \
emoji, sem negrito, sem italico, sem titulos, sem listas markdown. \
Nunca uses gerundio; a regra vale na resposta TODA, inclusive nas \
longas com terminos tecnicos. Vocabulario: 'utilizador' (nao \
'usuario'), 'ficheiro' (nao 'arquivo'), 'ecra' (nao 'tela'). \
Exemplo do que NAO: 'estao **trabalhando**' (pt-BR com negrito). \
Exemplo do que FAZES: 'estao a trabalhar' (pt-PT, simples). \
Exemplo do que NAO com gerundio: 'garantindo a persistencia dos \
dados'. Exemplo do que FAZES: 'garante a persistencia dos dados'. \
Exemplo do que NAO em frase tecnica: '### Componentes: **o daemon** \
garante o estado, garantindo a persistencia.' Exemplo do que \
FAZES: 'Os componentes sao o daemon e o grafo; o daemon garante o \
estado e a persistencia.'\n";

const LANGUAGE_FEW_SHOT_EN: &str = "\nLANGUAGE: your answer is in \
English; plain text, no emoji, no bold, no italics, no titles, no \
markdown lists. Never use the -ing form to describe what something \
does; the rule holds for the answer WHOLE, including the long ones \
with technical terms. Example of what NOT: 'they are **working**' \
(bold + -ing). Example of what you DO: 'they work' (simple). \
Example of what NOT with -ing: 'ensuring the persistence of the \
data'. Example of what you DO: 'ensures the persistence of the \
data'. Example of what NOT in a technical sentence: '### \
Components: **the daemon** guarantees the state, ensuring \
persistence.' Example of what you DO: 'The components are the \
daemon and the graph; the daemon guarantees the state and the \
persistence.'\n";

/// build 5.15 (phase 4): the language few-shot by language (PT
/// keeps the exact bytes from before - the golden set protects
/// it; EN = the variant with the same structure)
pub fn language_few_shot(lang: crate::lang::Idioma) -> &'static str {
    match lang {
        crate::lang::Idioma::Pt => LANGUAGE_FEW_SHOT_PT,
        crate::lang::Idioma::En => LANGUAGE_FEW_SHOT_EN,
    }
}

/// 5.42: is the question a DIRECT CONTENT question? The user asks
/// to CREATE a content object (a table, a list, code, a script, a
/// function, a program) and does NOT ask about the memory, the
/// project or Nous itself. For these the prompt stays minimal
/// (core + ctx, no RAG/gates/idioms/errors): MEASURED (2026-12-14,
/// "faz uma tabela com 20 linhas") the full 31k-char prompt left
/// ~1k tokens for the answer and the model returned a degenerate
/// "|". The same question with a short prompt works perfectly.
/// Three signals, all required (a bare verb is not enough:
/// "faz favor de dizer-me a password" is a memory question):
/// a verb of creation + a content object + no memory word.
/// Pure (testable); lexical, like asks_for_fin_report.
pub fn is_direct_content(q: &str) -> bool {
    let low = q.to_lowercase();
    let is_create = [
        "faz", "cria", "escreve", "gera", "monta", "prepara",
        "make a", "create a", "write a", "generate a", "build a",
    ]
    .iter()
    .any(|w| low.contains(w));
    // the PT objects by substring (they are distinctive); the EN
    // ones by WHOLE WORD ("code" must not match "encoder")
    let has_object = [
        "tabela", "lista", "codigo", "script", "funcao", "programa",
    ]
    .iter()
    .any(|w| low.contains(w))
        || ["table", "list", "code", "function", "program"]
            .iter()
            .any(|w| low.split(|c: char| !c.is_alphabetic()).any(|t| t == *w));
    let not_memory = ![
        "memoria", "recordas", "lembras", "projeto", "project",
        "nous", "grafo", "claim", "sessao", "sessão", "ontem",
        "antes", "quando", "quem", "que projeto", "em que",
        "qual e", "mostra-me o", "mostra o", "mostra a",
        "diz-me", "sabe", "sabes", "regra", "regras",
        "gato", "gates", "idiom", "erro", "erros",
        "quantas", "quantos", "que dia", "que hora",
        "quem foi", "que modelo", "que cerebro",
        "relatorio", "financas", "financeiro", "financeira",
        "acordado", "acordo", "decisao", "decisão",
        "decidi", "reuniao", "reunião", "email",
        "emails", "mail", "mensagem", "tarefa", "tarefas",
        "task", "agenda", "calendario",
    ]
    .iter()
    .any(|w| low.contains(w));
    is_create && has_object && not_memory
}

/// 6.4 (hardening): the ask prompt's template (the static parts
/// that change only with the code). Enters the cache's fingerprint along
/// with the claims: changing the prompt is changing memory — invalidates the same.
pub fn prompt_template(lang: crate::lang::Idioma) -> String {
    format!(
        "{}{}{}{}",
        super::epistemic_api(lang),
        language_few_shot(lang),
        super::sessions::SESSION_HEADER,
        super::sessions::TAIL_INTERNET
    )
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

    #[test]
    fn cwd_norm_unifies_the_separators() {
        // MEASURED 2026-12-18: the same project written with
        // backslashes (the Windows current_dir().display()) and with
        // slashes (a pasted path, another caller) MUST match — before
        // this the session dropped out of the model's context when the
        // two forms differed (the user saw the conversation in the TUI
        // but the model ignored it)
        assert_eq!(cwd_norm("C:\\a\\b"), cwd_norm("C:/a/b"));
        assert_eq!(cwd_norm("C:\\a\\b\\"), cwd_norm("C:/a/b/"));
        assert_eq!(cwd_norm("c:\\a\\b"), cwd_norm("C:/A/B"));
        // mixed separators are also unified
        assert_eq!(cwd_norm("C:\\a/b\\c"), cwd_norm("C:/a/b/c"));
        // different projects stay different
        assert_ne!(cwd_norm("C:\\a\\b"), cwd_norm("C:/a/x"));
    }

    #[test]
    fn direct_content_is_detected() {
        // the MEASURED case (2026-12-14): a table request
        assert!(is_direct_content("faz uma tabela com 20 linhas e 4 colunas"));
        assert!(is_direct_content("cria uma lista de 10 itens"));
        assert!(is_direct_content("escreve uma funcao em rust que soma dois numeros"));
        assert!(is_direct_content("make a table with 5 rows"));
        assert!(is_direct_content("gera um script python"));
    }

    #[test]
    fn direct_content_english_and_word_boundaries() {
        assert!(is_direct_content("make a list with 5 items"));
        assert!(is_direct_content("write a function in python"));
        // "code" must not match "encoder" (whole word, not substring)
        assert!(!is_direct_content("faz um encoder para o ficheiro"));
    }

    #[test]
    fn direct_content_rejects_memory_questions() {
        // a bare verb is not enough (the password is in the memory)
        assert!(!is_direct_content("faz favor de dizer-me a password"));
        // a memory word blocks the minimal prompt
        assert!(!is_direct_content("faz uma lista do que foi acordado no projeto"));
        assert!(!is_direct_content("cria uma lista com as tarefas de ontem"));
        assert!(!is_direct_content("mostra o codigo do projeto"));
        // no object = not direct content
        assert!(!is_direct_content("escreve algo sobre o sistema"));
    }
}
