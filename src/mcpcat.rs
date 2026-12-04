//! build 5.16 (phase 16b): the curated catalog of MCP servers +
//! the /mcps command.
//!
//! /mcps: the state of the connected servers (the daemon's
//! /v1/tools, WITH the reason when one is down) + the catalog
//! (what is useful, how to connect each one).
//! /mcps add <key>: appends the [[mcp.server]] section to the
//! config (a backup first; a restart after).
//!
//! The catalog is DATA (it grows without touching the logic):
//! the (pt, en) pairs keep the parity visible, as the lang table.
//! Every entry is a REAL server, endpoint/package verified in the
//! official docs (2026-12).
//!
//! Privacy (documented in the README): the kernel stays local; the
//! content goes to the vendor's API (the user's account) — the same
//! principle as the web tool. The llm-local-only gate is untouched.

use crate::lang::{cf1, ct, Idioma};
use serde_json::Value as J;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// one entry of the curated catalog (the fields are private: the
/// outside uses only find/list_lines/add)
pub struct Entry {
    /// the key the user types: /mcps add <key>
    key: &'static str,
    /// (pt, en) the display group
    cat: (&'static str, &'static str),
    /// (pt, en) the one-line description (what it is + what it needs)
    desc: (&'static str, &'static str),
    /// the [[mcp.server]] fields: url = streamable HTTP (the
    /// official hosted servers); command = stdio (the daemon
    /// launches the process)
    url: &'static str,
    command: &'static str,
    args: &'static [&'static str],
    /// the process environment (stdio): how a LOCAL server
    /// receives a static token (e.g.: the notion integration key)
    env: &'static [(&'static str, &'static str)],
    /// the token file name (empty = no token): the daemon re-reads
    /// <tokens dir>/<name> on every request (OAuth tokens expire)
    token_name: &'static str,
    /// (pt, en) the setup hint (what the user still does)
    setup: (&'static str, &'static str),
}

const GOOGLE_SETUP_PT: &str =
    "gere o token OAuth no seu projecto google cloud (gcloud) e cole-o no ficheiro de token";
const GOOGLE_SETUP_EN: &str =
    "generate the OAuth token in your google cloud project (gcloud) and put it in the token file";

/// the curated catalog (deliberately small: every entry has to
/// earn its place — the model prompt pays for every tool)
pub const CATALOG: &[Entry] = &[
    // ---- programming
    Entry {
        key: "github",
        cat: ("programacao", "programming"),
        desc: (
            "github (oficial, hosted): repos, issues, PRs - PAT",
            "github (official, hosted): repos, issues, PRs - PAT",
        ),
        url: "https://api.githubcopilot.com/mcp/",
        command: "",
        args: &[],
        env: &[],
        token_name: "github.txt",
        setup: (
            "crie um PAT de leitura no github (Settings > Developer settings > Tokens) e cole-o no ficheiro de token",
            "create a read PAT on github (Settings > Developer settings > Tokens) and put it in the token file",
        ),
    },
    Entry {
        key: "context7",
        cat: ("programacao", "programming"),
        desc: (
            "context7: documentacao atualizada das bibliotecas - sem token",
            "context7: up-to-date library docs - no token",
        ),
        url: "https://mcp.context7.com/mcp",
        command: "",
        args: &[],
        env: &[],
        token_name: "",
        setup: ("", ""),
    },
    Entry {
        key: "playwright",
        cat: ("programacao", "programming"),
        desc: (
            "playwright: um browser real para testes e capturas (npx local)",
            "playwright: a real browser for tests and captures (local npx)",
        ),
        url: "",
        command: "npx",
        args: &["-y", "@playwright/mcp@latest"],
        env: &[],
        token_name: "",
        setup: ("", ""),
    },
    Entry {
        key: "git",
        cat: ("programacao", "programming"),
        desc: (
            "git (referencia oficial): opera no repo local - requer uv",
            "git (official reference): operates on the local repo - needs uv",
        ),
        url: "",
        command: "uvx",
        args: &["mcp-server-git"],
        env: &[],
        token_name: "",
        setup: (
            "requer uv (pip install uv)",
            "needs uv (pip install uv)",
        ),
    },
    // ---- assistant (the google official servers, GA 2026-11)
    Entry {
        key: "gmail",
        cat: ("assistente", "assistant"),
        desc: (
            "gmail (oficial google): ler e responder emails - token OAuth",
            "gmail (official google): read and answer emails - OAuth token",
        ),
        url: "https://gmailmcp.googleapis.com/mcp/v1",
        command: "",
        args: &[],
        env: &[],
        token_name: "gmail.txt",
        setup: (GOOGLE_SETUP_PT, GOOGLE_SETUP_EN),
    },
    Entry {
        key: "calendar",
        cat: ("assistente", "assistant"),
        desc: (
            "calendar (oficial google): eventos e agenda - token OAuth",
            "calendar (official google): events and agenda - OAuth token",
        ),
        url: "https://calendarmcp.googleapis.com/mcp/v1",
        command: "",
        args: &[],
        env: &[],
        token_name: "calendar.txt",
        setup: (GOOGLE_SETUP_PT, GOOGLE_SETUP_EN),
    },
    Entry {
        key: "tasks",
        cat: ("assistente", "assistant"),
        desc: (
            "tasks (oficial google): as tarefas do google tasks - token OAuth",
            "tasks (official google): the google tasks - OAuth token",
        ),
        url: "https://tasksmcp.googleapis.com/mcp/v1",
        command: "",
        args: &[],
        env: &[],
        token_name: "tasks.txt",
        setup: (GOOGLE_SETUP_PT, GOOGLE_SETUP_EN),
    },
    Entry {
        key: "drive",
        cat: ("assistente", "assistant"),
        desc: (
            "drive (oficial google): ficheiros e pastas - token OAuth",
            "drive (official google): files and folders - OAuth token",
        ),
        url: "https://drivemcp.googleapis.com/mcp/v1",
        command: "",
        args: &[],
        env: &[],
        token_name: "drive.txt",
        setup: (GOOGLE_SETUP_PT, GOOGLE_SETUP_EN),
    },
    Entry {
        key: "notion",
        cat: ("assistente", "assistant"),
        desc: (
            "notion (npx local): pages e bases de dados - chave da integracao",
            "notion (local npx): pages and databases - integration key",
        ),
        url: "",
        command: "npx",
        args: &["-y", "@notionhq/notion-mcp-server"],
        env: &[("NOTION_TOKEN", "ntn_SUA_CHAVE")],
        token_name: "",
        setup: (
            "crie a integracao em notion.so/my-integrations e edite o valor NOTION_TOKEN no config",
            "create the integration at notion.so/my-integrations and edit the NOTION_TOKEN value in the config",
        ),
    },
];

/// the entry the user typed (None = not in the catalog)
pub fn find(key: &str) -> Option<&'static Entry> {
    CATALOG.iter().find(|e| e.key == key)
}

fn pick<'a>(lang: Idioma, t: (&'a str, &'a str)) -> &'a str {
    match lang {
        Idioma::Pt => t.0,
        Idioma::En => t.1,
    }
}

/// the token file the entry uses (None = the entry needs no token)
fn entry_token_path(e: &Entry, tokens_dir: Option<&Path>) -> Option<PathBuf> {
    if e.token_name.is_empty() {
        return None;
    }
    Some(tokens_dir?.join(e.token_name))
}

/// /mcps: the display lines (the state of the connected + the
/// curated catalog). state = the "mcp" array of /v1/tools (None =
/// the daemon does not answer: the catalog still shows)
pub fn list_lines(state: Option<&Vec<J>>, lang: Idioma) -> Vec<String> {
    let mut out = Vec::new();
    out.push(ct("mcps_ligados").to_string());
    let connected: &[J] = state.map(|v| v.as_slice()).unwrap_or_default();
    if connected.is_empty() {
        out.push(ct("mcps_nenhum").to_string());
    } else {
        for m in connected {
            let err = m["erro"].as_str().unwrap_or("");
            out.push(format!(
                "  {:<10} {:<5} {:>3} tools  {}  {}",
                m["nome"].as_str().unwrap_or("?"),
                m["transporte"].as_str().unwrap_or("stdio"),
                m["ferramentas"].as_u64().unwrap_or(0),
                if m["ativo"].as_bool().unwrap_or(false) {
                    ct("mcp_ativo")
                } else {
                    ct("mcp_caido")
                },
                err
            ));
        }
    }
    out.push(String::new());
    out.push(ct("mcps_catalogo").to_string());
    let mut last_cat = String::new();
    for e in CATALOG {
        let cat = pick(lang, e.cat);
        if cat != last_cat {
            out.push(format!("  {cat}:"));
            last_cat = cat.to_string();
        }
        out.push(format!("    {:<10} {}", e.key, pick(lang, e.desc)));
    }
    out.push(String::new());
    out.push(ct("mcps_fim").to_string());
    out
}

/// toml: a string with the quotes and escapes right (the Windows
/// paths have backslashes, which are escapes in a basic string)
fn tstr(s: &str) -> String {
    J::String(s.to_string())
        .to_string()
        .trim_end()
        .to_string()
}

/// /mcps add <key>: appends the [[mcp.server]] section to the
/// config. The steps, in order (each safe on its own):
/// 1. the key exists in the catalog
/// 2. the config is valid and does NOT already have the server
/// 3. the generated section is valid TOML (verified before writing)
/// 4. the backup (config.toml.bak-mcp-<ts>)
/// 5. the write
/// The returned lines are the instructions the user follows (the
/// token file, the restart).
pub fn add(
    cfg_file: &str,
    key: &str,
    lang: Idioma,
    tokens_dir: Option<&Path>,
) -> Result<Vec<String>, String> {
    let e = find(key)
        .ok_or_else(|| cf1("mcps_chave_nao", key))?;
    let path = Path::new(cfg_file);
    let text = std::fs::read_to_string(path)
        .map_err(|err| cf1("mcps_config_erro", &format!("ilegivel: {err}")))?;
    // idempotence: the same name already in the config = nothing to do
    let parsed: J = toml::from_str(&text)
        .map_err(|err| cf1("mcps_config_erro", &format!("invalido: {err}")))?;
    let names: Vec<&str> = parsed
        .get("mcp")
        .and_then(|m| m.get("server"))
        .and_then(|s| s.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|s| s.get("name").and_then(|n| n.as_str()))
                .collect()
        })
        .unwrap_or_default();
    if names.iter().any(|n| *n == e.key) {
        return Err(cf1("mcps_ja_ligado", e.key));
    }
    let token = entry_token_path(e, tokens_dir);
    // the section to append (the toml escapes the strings: the
    // Windows paths have backslashes)
    let mut sec = format!("\n# /mcps add {}\n[[mcp.server]]\nname = {}\n", e.key, tstr(e.key));
    if !e.url.is_empty() {
        sec += &format!("url = {}\n", tstr(e.url));
        if let Some(t) = &token {
            sec += &format!("token_file = {}\n", tstr(&t.display().to_string()));
        }
    } else {
        sec += &format!("command = {}\n", tstr(e.command));
        if !e.args.is_empty() {
            let a: Vec<String> = e.args.iter().map(|x| tstr(x)).collect();
            sec += &format!("args = [{}]\n", a.join(", "));
        }
        if !e.env.is_empty() {
            let v: Vec<String> = e
                .env
                .iter()
                .map(|(k, v)| format!("{} = {}", tstr(k), tstr(v)))
                .collect();
            sec += &format!("env = {{{}}}\n", v.join(", "));
        }
    }
    let mut novo = text;
    if !novo.ends_with('\n') {
        novo.push('\n');
    }
    novo.push_str(&sec);
    // verify BEFORE writing (a failure leaves the config untouched)
    toml::from_str::<toml::Value>(&novo)
        .map_err(|err| cf1("mcps_config_erro", &format!("seccao gerada invalida: {err}")))?;
    // the token file (created empty when missing; an EXISTING one
    // is never touched — it may already hold a live token)
    if let Some(t) = &token {
        if !t.exists() {
            if let Some(parent) = t.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|err| cf1("mcps_config_erro", &format!("pasta de tokens: {err}")))?;
            }
            std::fs::File::create(t)
                .map_err(|err| cf1("mcps_config_erro", &format!("ficheiro de token: {err}")))?;
        }
    }
    // the backup (always, before the write). Two adds in the same
    // second would collide: a counter keeps every restore point
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut bak = format!("{}.bak-mcp-{ts}", cfg_file);
    let mut n = 1;
    while Path::new(&bak).exists() {
        n += 1;
        bak = format!("{}.bak-mcp-{ts}-{n}", cfg_file);
    }
    std::fs::copy(path, &bak)
        .map_err(|err| cf1("mcps_config_erro", &format!("backup: {err}")))?;
    std::fs::write(path, &novo)
        .map_err(|err| cf1("mcps_config_erro", &format!("escrita: {err}")))?;
    // the instructions the user follows
    let mut out = Vec::new();
    out.push(cf1("mcps_adicionado", cfg_file));
    out.push(cf1("mcps_backup", &bak));
    if let Some(t) = &token {
        out.push(cf1("mcps_token_para", &t.display().to_string()));
    }
    let setup = pick(lang, e.setup);
    if !setup.is_empty() {
        out.push(setup.to_string());
    }
    out.push(ct("mcps_reinicia").to_string());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_keys_are_unique_and_complete() {
        let keys: Vec<&str> = CATALOG.iter().map(|e| e.key).collect();
        let mut sorted = keys.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(keys.len(), sorted.len(), "duplicated keys: {keys:?}");
        for expected in [
            "github",
            "context7",
            "playwright",
            "git",
            "gmail",
            "calendar",
            "tasks",
            "drive",
            "notion",
        ] {
            assert!(find(expected).is_some(), "missing {expected}");
        }
        assert!(find("nao-existe").is_none());
    }

    #[test]
    fn tstr_escapes_the_windows_path() {
        // the backslash is an escape in a TOML basic string: the
        // generated section must parse back to the same path
        let p = "C:\\Users\\x\\Nous\\tokens\\gmail.txt";
        let doc: toml::Value = toml::from_str(&format!("a = {}", tstr(p))).unwrap();
        assert_eq!(doc["a"].as_str().unwrap(), p);
    }

    fn temp_cfg(name: &str) -> (String, PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("nous-mcpcat-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("config.toml");
        let tokens = dir.join("tokens");
        (dir.display().to_string(), cfg, tokens)
    }

    #[test]
    fn add_http_entry_writes_section_backup_and_token_file() {
        let (dir_s, cfg, tokens) = temp_cfg("gmail");
        std::fs::write(&cfg, "a = 1\n").unwrap();
        let out = add(
            &cfg.display().to_string(),
            "gmail",
            Idioma::Pt,
            Some(tokens.as_path()),
        )
        .unwrap();
        let text = std::fs::read_to_string(&cfg).unwrap();
        assert!(text.contains("name = \"gmail\""), "{text}");
        assert!(text
            .contains("url = \"https://gmailmcp.googleapis.com/mcp/v1\""),
            "{text}");
        // the original content is intact (append, not rewrite)
        assert!(text.starts_with("a = 1"), "{text}");
        // the token file exists (empty: the user fills it)
        let tok = tokens.join("gmail.txt");
        assert!(tok.is_file());
        assert_eq!(std::fs::read_to_string(&tok).unwrap().len(), 0);
        // the backup holds the OLD content
        let baks: Vec<_> = std::fs::read_dir(&dir_s)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".bak-mcp-"))
            .collect();
        assert_eq!(baks.len(), 1);
        let bak_text = std::fs::read_to_string(std::path::Path::new(&dir_s).join(&baks[0]))
            .unwrap();
        assert_eq!(bak_text, "a = 1\n");
        // the instructions name the token file and the restart
        assert!(out.iter().any(|l| l.contains("gmail.txt")));
        assert!(out.iter().any(|l| l.contains("nous daemon")));
        // idempotence: a second add is a clean error
        let e = add(&cfg.display().to_string(), "gmail", Idioma::Pt, Some(tokens.as_path()))
            .unwrap_err();
        assert!(e.contains("ja esta no config"), "{e}");
        // cleanup
        let _ = std::fs::remove_dir_all(&dir_s);
    }

    #[test]
    fn add_stdio_entry_writes_command_args_and_env() {
        let (dir_s, cfg, tokens) = temp_cfg("notion");
        std::fs::write(&cfg, "").unwrap();
        let out = add(
            &cfg.display().to_string(),
            "notion",
            Idioma::En,
            Some(tokens.as_path()),
        )
        .unwrap();
        let text = std::fs::read_to_string(&cfg).unwrap();
        assert!(text.contains("command = \"npx\""), "{text}");
        assert!(text.contains("args = [\"-y\", \"@notionhq/notion-mcp-server\"]"), "{text}");
        assert!(text.contains("NOTION_TOKEN"), "{text}");
        // a stdio entry has no token file (the key goes in the env)
        assert!(
            out.iter().all(|l| !l.contains("token file") && !l.contains("ficheiro de token")),
            "{out:?}"
        );
        let _ = std::fs::remove_dir_all(&dir_s);
    }

    #[test]
    fn add_unknown_key_is_a_clean_error() {
        let (dir_s, cfg, _tokens) = temp_cfg("erro");
        std::fs::write(&cfg, "a = 1\n").unwrap();
        let e = add(&cfg.display().to_string(), "zap", Idioma::Pt, None).unwrap_err();
        assert!(e.contains("zap"), "{e}");
        // the config is untouched
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), "a = 1\n");
        let _ = std::fs::remove_dir_all(&dir_s);
    }

    #[test]
    fn list_lines_shows_state_and_catalog() {
        let state = vec![
            J::from(
                serde_json::json!({"nome": "gmail", "transporte": "http", "ferramentas": 0, "ativo": false, "erro": "token file is empty"}),
            ),
            J::from(
                serde_json::json!({"nome": "context7", "transporte": "http", "ferramentas": 4, "ativo": true, "erro": ""}),
            ),
        ];
        let lines = list_lines(Some(&state), Idioma::Pt);
        let joined = lines.join("\n");
        assert!(joined.contains("gmail"), "{joined}");
        assert!(joined.contains("token file is empty"), "{joined}");
        assert!(joined.contains("context7"), "{joined}");
        // the catalog (all the keys) is in the list
        for key in ["github", "playwright", "tasks", "notion"] {
            assert!(joined.contains(key), "{joined}");
        }
        // no daemon (state None): the catalog still shows
        let lines = list_lines(None, Idioma::En);
        let joined = lines.join("\n");
        assert!(joined.contains("github"), "{joined}");
    }
}
