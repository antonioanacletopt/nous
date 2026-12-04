//! build 5.15 (phase 4): the UI's language (pt/en), selectable in the
//! config ([linguagem] lingua). The code, the logs and the DATA do not
//! change — only what the USER sees (TUI, REPL, the daemon's messages).
//! The PT/EN tables live in the SAME place (the parity is visible in
//! the review: one line per message, both columns side by side).

/// the two supported languages (closed scope: another language = a new
/// build)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Idioma {
    Pt,
    En,
}

impl Idioma {
    /// "en" => En; everything else ("pt", missing, unknown) => Pt —
    /// the default keeps the owner in Portuguese
    pub fn parse(s: &str) -> Self {
        if s.trim().eq_ignore_ascii_case("en") {
            Idioma::En
        } else {
            Idioma::Pt
        }
    }
}

/// (key, pt, en) — the complete table, one line per message. The key
/// is the stable identifier (the code side); the two columns are the
/// templates. Format holes ({}) stay in both columns at the same
/// position (the caller does the format!). The PT column must stay
/// byte for byte the message from before 5.15 (the golden set and the
/// users already know that wording).
pub const TABLE: &[(&str, &str, &str)] = &[
    // daemon: startup + sleep/lint
    ("up_env_nao_def", "variavel de ambiente {} nao definida (chave do upstream)", "environment variable {} not set (the upstream key)"),
    ("vigia_falha", "falha ao arrancar o vigia do sono: {}", "failed to start the sleep watcher: {}"),
    ("a_dormir", "a_dormir: o sono esta a correr o lint", "asleep: the sleep is running the lint"),
    ("lint_guardar", "lint correu mas falhou ao guardar: {}", "lint ran but failed to save: {}"),
    ("lint_erro", "lint: {}", "lint: {}"),
    ("sem_relatorio", "sem relatorio ainda: o sono grava o lint no fim (ou: GET /v1/lint?run=1)", "no report yet: the sleep writes the lint at the end (or: GET /v1/lint?run=1)"),
    // daemon: HTTP (the shared errors)
    ("json_invalido", "JSON invalido: {}", "invalid JSON: {}"),
    ("corpo_ilegivel", "corpo ilegivel", "unreadable body"),
    ("rota_desconhecida", "rota desconhecida", "unknown route"),
    ("claim_ou_embed_ausente", "claim ou embed ausente (id_a ou id_b)", "claim or embed missing (id_a or id_b)"),
    ("sem_id", "sem id (ex.: /v1/relations?id=c38)", "missing id (e.g.: /v1/relations?id=c38)"),
    ("faltam_ids", "faltam os parametros id_a= e id_b=", "missing the id_a= and id_b= parameters"),
    ("claim_nao_encontrada", "claim nao encontrada", "claim not found"),
    ("sem_salt", "sem salt no grafo (claim vault-salt) — ativar primeiro com `nous vault enable`", "no salt in the graph (vault-salt claim) - enable it first with `nous vault enable`"),
    ("op_clear_desconhecida", "op desconhecida (clear)", "unknown op (clear)"),
    ("sem_upstream_config", "sem upstream configurado no config", "no upstream configured in the config"),
    ("cofre_sem_passphrase", "o cofre nao usa passphrase (modo aleatorio)", "the vault does not use a passphrase (random mode)"),
    ("rotacao_passphrase", "rotacao em modo passphrase exige o campo 'passphrase'", "rotation in passphrase mode requires the 'passphrase' field"),
    // daemon: processes + diffs
    ("proc_nao_encontrado", "processo nao encontrado: {}", "process not found: {}"),
    ("falta_id", "falta o 'id'", "missing 'id'"),
    ("falta_rid", "falta o 'rid' (ou esta no formato errado)", "missing 'rid' (or in the wrong format)"),
    ("sem_snapshots", "nada para mostrar: o ask nao deixou snapshots (sem mudancas, ou sem o campo snap)", "nothing to show: the ask left no snapshots (no changes, or no snap field)"),
    ("op_snap_desconhecida", "op desconhecida (set|replace|rollback)", "unknown op (set|replace|rollback)"),
    // daemon: vision + canvas + web + memory
    ("visao_upstream_nao_config", "visao: o upstream nao esta configurado ([upstream])", "vision: the upstream is not configured ([upstream])"),
    ("visao_nenhum_modelo", "visao: nenhum modelo aceitou a imagem (ultimo erro: {})", "vision: no model accepted the image (last error: {})"),
    ("canvas_escrever", "nao escrevi o canvas: {}", "could not write the canvas: {}"),
    ("uso_web", "uso: web <url http ou https>", "usage: web <url http or https>"),
    ("http_status", "http: status {} no servidor", "http: server status {}"),
    ("pagina_teto", "pagina acima do teto (5 MB)", "page above the cap (5 MB)"),
    ("sem_texto_pagina", "sem texto extraiivel na pagina (so JS?)", "no extractable text on the page (JS only?)"),
    ("uso_memoria", "uso: memoria <ficheiro .md>", "usage: memory <file .md>"),
    ("ficheiro_nao_encontrado", "ficheiro nao encontrado: {} (apagado ou caminho errado)", "file not found: {} (deleted or wrong path)"),
    ("leitura_erro", "leitura: {}", "read: {}"),
    ("ficheiro_teto", "ficheiro acima do teto (512 KB)", "file above the cap (512 KB)"),
    ("ficheiro_sem_texto", "ficheiro sem texto para ingerir (demasiado pequeno?)", "file has no text to ingest (too small?)"),
    // daemon: shell + backup + session
    ("lancar_comando", "falha ao lancar o comando: {}", "failed to launch the command: {}"),
    ("timeout_fundo", "timeout 120s (o comando continua em fundo)", "timeout 120s (the command keeps running in the background)"),
    ("falta_campo_cmd", "falta o campo cmd", "missing the cmd field"),
    ("auth_necessaria", "autorizacao necessaria (approved=true)", "authorization required (approved=true)"),
    ("checkpoint_ok", "checkpoint commit no repo {} (o trabalho pendente fica protegido)", "checkpoint commit in repo {} (pending work is now protected)"),
    ("copiados", "{} ficheiros copiados para {}", "{} files copied to {}"),
    ("sem_backup", "sem modo de backup (cwd desconhecido)", "no backup mode (unknown cwd)"),
    ("uso_sessao", "uso: {\"cwd\": \"<pasta do projeto>\"}", "usage: {\"cwd\": \"<project folder>\"}"),
    // daemon: the agent (steps + review)
    ("user_recusou", "O user recusou os ultimos comandos; a tarefa fica em suspenso ate o user autorizar algo.", "The user refused the last commands; the task is on hold until the user authorizes something."),
    ("falta_campo_tarefa", "falta o campo tarefa", "missing the tarefa field"),
    ("tarefa_leve", "tarefa leve ou sem execucao", "light task or no execution"),
    ("sem_router", "sem upstream ou router de modelos", "no upstream or model router"),
    ("revisor_indisponivel", "revisor indisponivel: {}", "reviewer unavailable: {}"),
    ("faltam_tarefa_ou_resposta", "faltam tarefa ou resposta", "missing tarefa or resposta"),
    // daemon: feedback + gates + entities
    ("falta_ask_id", "falta ask_id e/ou action invalida (accept|reject|edit)", "missing ask_id and/or invalid action (accept|reject|edit)"),
    ("ask_desconhecido", "ask '{}' desconhecido (fora do log ou rotacionado)", "ask '{}' unknown (out of the log or rotated)"),
    ("edit_sem_texto", "action=edit sem o texto 'edited'", "action=edit without the 'edited' text"),
    ("operacao_desconhecida", "operacao desconhecida", "unknown operation"),
    ("op_ent_obrig", "op (grow|alias) + name / canonical+alias obrigatorios", "op (grow|alias) + name / canonical+alias required"),
    // daemon: the ask
    ("falta_pergunta_param", "falta o parametro pergunta=", "missing the pergunta= parameter"),
    ("falta_campo_pergunta", "falta o campo pergunta", "missing the pergunta field"),
    ("upstream_vazio", "upstream: resposta vazia", "upstream: empty response"),
    ("local_falhou", "local (o {} falhou)", "local ({} failed)"),
    ("falha_no_upstream", "falha no upstream", "upstream failure"),
    ("falha_no_ask", "falha no ask", "ask failure"),
    ("pedido_cancelado", "pedido cancelado", "request cancelled"),
    ("aviso_degradado", "[aviso] O LLM principal ({}) falhou: {}. Esta resposta e do modelo local 8B (modo degradado).\n\n", "[warning] The main LLM ({}) failed: {}. This answer is from the local 8B model (degraded mode).\n\n"),
    ("aviso_fallback", "[aviso] O modelo {} falhou: {}. Esta resposta e do modelo {} (fallback automatico).\n\n", "[warning] The model {} failed: {}. This answer is from model {} (automatic fallback).\n\n"),
    // daemon: authorization
    ("auth_desconhecida", "autorizacao desconhecida (ja respondeu ou expirou)", "unknown authorization (already answered or expired)"),
    // daemon: gates (level 1) + proxy
    ("gate_violar_pergunta", "gate nivel 1 'secrets-never-in-prompt' VIOLADO: valores {} na pergunta", "level-1 gate 'secrets-never-in-prompt' VIOLATED: values {} in the question"),
    ("gate_violar_prompt", "gate nivel 1 'secrets-never-in-prompt' VIOLADO: valores {} no prompt (bug de codigo)", "level-1 gate 'secrets-never-in-prompt' VIOLATED: values {} in the prompt (code bug)"),
    ("agente_nao_encontrado", "agente '{}' nao encontrado (.nous\\agents do projeto + %LOCALAPPDATA%\\Nous\\agents)", "agent '{}' not found (project .nous\\agents + %LOCALAPPDATA%\\Nous\\agents)"),
    ("memoria_erro", "memoria: {}", "memory: {}"),
    ("grafo_erro", "grafo: {}", "graph: {}"),
];

/// the pt or en template of the key. Unknown key = the key itself
/// (fail-soft: the UI never breaks on a missing translation — the
/// developer sees the key and fixes the table)
pub fn t(lang: Idioma, key: &str) -> &str {
    match TABLE.iter().find(|(k, _, _)| *k == key) {
        Some((_, pt, en)) => match lang {
            Idioma::Pt => pt,
            Idioma::En => en,
        },
        None => key,
    }
}

/// fill the plain {} holes of a template (left to right; a missing
/// hole = the rest of the template verbatim — fail-soft, no panic).
/// The TABLE's templates only use plain holes (no width/precision)
fn fill(tmpl: &str, args: &[&str]) -> String {
    let mut out = String::with_capacity(tmpl.len() + 64);
    let mut rest = tmpl;
    for a in args {
        match rest.find("{}") {
            Some(i) => {
                out.push_str(&rest[..i]);
                out.push_str(a);
                rest = &rest[i + 2..];
            }
            None => break,
        }
    }
    out.push_str(rest);
    out
}

/// build 5.15 (phase 4): the key's template with its holes filled.
/// format!/anyhow! only accept LITERAL format strings, so the
/// language-aware path goes through these helpers (1/2/3 args)
pub fn tf1(lang: Idioma, key: &str, a: impl AsRef<str>) -> String {
    fill(t(lang, key), &[a.as_ref()])
}

pub fn tf2(
    lang: Idioma,
    key: &str,
    a: impl AsRef<str>,
    b: impl AsRef<str>,
) -> String {
    fill(t(lang, key), &[a.as_ref(), b.as_ref()])
}

pub fn tf3(
    lang: Idioma,
    key: &str,
    a: impl AsRef<str>,
    b: impl AsRef<str>,
    c: impl AsRef<str>,
) -> String {
    fill(t(lang, key), &[a.as_ref(), b.as_ref(), c.as_ref()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_en_and_default_pt() {
        assert_eq!(Idioma::parse("en"), Idioma::En);
        assert_eq!(Idioma::parse("EN"), Idioma::En);
        assert_eq!(Idioma::parse(" en "), Idioma::En);
        assert_eq!(Idioma::parse("pt"), Idioma::Pt);
        assert_eq!(Idioma::parse(""), Idioma::Pt);
        assert_eq!(Idioma::parse("fr"), Idioma::Pt); // unknown = pt (the default)
    }

    #[test]
    fn unknown_key_returns_the_key_itself() {
        assert_eq!(t(Idioma::Pt, "no-such-key"), "no-such-key");
        assert_eq!(t(Idioma::En, "no-such-key"), "no-such-key");
    }

    #[test]
    fn table_keys_are_unique() {
        let mut keys: Vec<&str> = TABLE.iter().map(|(k, _, _)| *k).collect();
        let n = keys.len();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), n, "duplicate keys in the TABLE");
    }

    #[test]
    fn pt_column_keeps_the_wording() {
        // the golden set + the users know the PT wording: spot-check
        // that the PT column is the exact old message
        assert_eq!(t(Idioma::Pt, "corpo_ilegivel"), "corpo ilegivel");
        assert_eq!(t(Idioma::Pt, "pedido_cancelado"), "pedido cancelado");
        assert!(t(Idioma::Pt, "aviso_degradado").starts_with("[aviso] O LLM principal ("));
    }

    #[test]
    fn en_column_is_present() {
        assert_eq!(t(Idioma::En, "corpo_ilegivel"), "unreadable body");
        assert!(t(Idioma::En, "aviso_degradado").starts_with("[warning] The main LLM ("));
        // format holes in the same position (pt and en)
        let pt = t(Idioma::Pt, "copiados");
        let en = t(Idioma::En, "copiados");
        assert_eq!(pt.matches("{}").count(), en.matches("{}").count());
    }

    #[test]
    fn tf_fills_the_holes() {
        assert_eq!(
            tf1(Idioma::Pt, "json_invalido", "x"),
            "JSON invalido: x"
        );
        assert_eq!(tf1(Idioma::En, "json_invalido", "x"), "invalid JSON: x");
        assert_eq!(
            tf2(Idioma::Pt, "copiados", "3", "C:\\x"),
            "3 ficheiros copiados para C:\\x"
        );
        assert_eq!(
            tf3(
                Idioma::Pt,
                "aviso_fallback",
                "m1",
                "e",
                "m2"
            )
            .trim(),
            "[aviso] O modelo m1 falhou: e. Esta resposta e do modelo m2 (fallback automatico)."
        );
        // a template without holes keeps the args out (fail-soft)
        assert_eq!(tf1(Idioma::Pt, "corpo_ilegivel", "x"), "corpo ilegivel");
    }
}
