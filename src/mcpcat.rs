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
    /// 5.16c: the server uses the OAuth auto-refresh (the daemon
    /// mints the access token from the refresh token; the google
    /// ones)
    oauth: bool,
    /// 5.16e: what the second argument of `add <key> <arg>` means
    /// for this entry: "client_id" (the google OAuth ones),
    /// "instance_url" (gitlab: the user's instance, the catalog
    /// keeps no fixed url — every instance differs), "" = the
    /// entry takes no second argument
    arg: &'static str,
    /// 5.16f: the static extra headers of the http section (the
    /// gitlab one carries the official tool-name prefix: the
    /// tools come out as gitlab_* and never collide with the
    /// same-named tools of another provider in the prompt)
    headers: &'static [(&'static str, &'static str)],
    /// (pt, en) the setup hint (what the user still does)
    setup: (&'static str, &'static str),
}

const GOOGLE_SETUP_PT: &str = "falta o login no google (uma vez): pede ao nous \
'fazer o login google' (abre o browser, tu autorizas, e o daemon \
renova o token sozinho para sempre)";
const GOOGLE_SETUP_EN: &str = "the google login is missing (once): ask nous \
'do the google login' (it opens the browser, you authorize, and \
the daemon refreshes the token on its own forever)";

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
        oauth: false,
        arg: "",
        headers: &[],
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
        oauth: false,
        arg: "",
        headers: &[],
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
        oauth: false,
        arg: "",
        headers: &[],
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
        oauth: false,
        arg: "",
        headers: &[],
        setup: (
            "requer uv (pip install uv)",
            "needs uv (pip install uv)",
        ),
    },
    // 5.16e: the gitlab official server, BUILT INTO the instance
    // (GA, all tiers): the url depends on the instance (the
    // catalog keeps none: the add takes it as the second argument
    // and normalizes it to the /api/v4/mcp endpoint). Auth: a
    // fine-grained PAT (the "MCP tool" resource, Execute) in the
    // token file — a static token, re-read per request, like the
    // github PAT. Legacy PATs are refused by the server (403
    // insufficient_scope)
    Entry {
        key: "gitlab",
        cat: ("programacao", "programming"),
        desc: (
            "gitlab (oficial, na instancia): projetos, issues, MRs, pipelines - FGPAT c/ MCP tool",
            "gitlab (official, in the instance): projects, issues, MRs, pipelines - FGPAT with the MCP tool",
        ),
        url: "",
        command: "",
        args: &[],
        env: &[],
        token_name: "gitlab.txt",
        oauth: false,
        arg: "instance_url",
        headers: &[("X-Gitlab-Mcp-Server-Tool-Name-Prefix", "gitlab_")],
        setup: (
            "cria um fine-grained personal access token no gitlab (User Settings > Access Tokens) com o recurso 'MCP tool' = Execute + o que o nous deve tocar (ex.: Projects, Read) e cola-o no ficheiro de token; o acesso ao MCP precisa de estar permitido no grupo/instancia (gitlab.com: ligado por defeito)",
            "create a fine-grained personal access token in gitlab (User Settings > Access Tokens) with the resource 'MCP tool' = Execute + what nous should touch (e.g.: Projects, Read) and put it in the token file; MCP access must be allowed on the group/instance (gitlab.com: on by default)",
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
        oauth: true,
        arg: "client_id",
        headers: &[],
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
        oauth: true,
        arg: "client_id",
        headers: &[],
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
        oauth: true,
        arg: "client_id",
        headers: &[],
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
        oauth: true,
        arg: "client_id",
        headers: &[],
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
        oauth: false,
        arg: "",
        headers: &[],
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
            // 5.16j: the user's words that trigger the server
            // (the question mentions any of them => the server's
            // tools become mandatory before the answer)
            let aliases = m["aliases"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str())
                        .collect::<Vec<_>>()
                        .join(",")
                })
                .unwrap_or_default();
            let alias_s = if aliases.is_empty() {
                String::new()
            } else {
                format!("  [{}]", aliases)
            };
            out.push(format!(
                "  {:<10} {:<5} {:>3} tools  {}  {}{}",
                m["nome"].as_str().unwrap_or("?"),
                m["transporte"].as_str().unwrap_or("stdio"),
                m["ferramentas"].as_u64().unwrap_or(0),
                if m["ativo"].as_bool().unwrap_or(false) {
                    ct("mcp_ativo")
                } else {
                    ct("mcp_caido")
                },
                alias_s,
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

/// 5.60: keep only the 3 NEWEST `.bak-mcp-*` backups of the config.
/// The pre-5.60 path kept every backup forever (measured 18 on disk,
/// some carrying api_key lines in cleartext). The backups are named
/// `<cfg>.bak-mcp-<ts>[-<n>]`; the ts is the sort key (newer last).
/// Best-effort: a read_dir failure is ignored (the backup itself
/// already happened)
fn prune_mcp_backups(cfg_file: &Path) {
    let Some(dir) = cfg_file.parent() else {
        return;
    };
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    const MARKER: &str = ".bak-mcp-";
    let mut baks: Vec<(u64, PathBuf)> = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Some(pos) = name.find(MARKER) else {
            continue;
        };
        // the ts is the digits right after the marker
        let ts_s = &name[pos + MARKER.len()..];
        let ts: u64 = ts_s
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse()
            .unwrap_or(0);
        baks.push((ts, e.path()));
    }
    if baks.len() <= 3 {
        return;
    }
    baks.sort_by_key(|(ts, _)| *ts);
    let drop = baks.len() - 3;
    for (_, p) in baks.into_iter().take(drop) {
        let _ = std::fs::remove_file(p);
    }
}

/// /mcps add <key> [arg]: appends the [[mcp.server]] section to
/// the config. `arg` (the second word) means what the entry says
/// (the `arg` field): "client_id" (the google OAuth ones —
/// 5.16c), "instance_url" (gitlab — 5.16e: the user's instance,
/// normalized to the /api/v4/mcp endpoint), "" = no argument.
/// The steps, in order (each safe on its own):
/// 1. the key exists in the catalog (and the argument the entry
///    asks for is present and valid)
/// 2. the config is valid and does NOT already have the server
/// 3. the generated section is valid TOML (verified before writing)
/// 4. the backup (config.toml.bak-mcp-<ts>)
/// 5. the write
///
///   The returned lines are the instructions the user follows (the
///   token file, the restart).
pub fn add(
    cfg_file: &str,
    key: &str,
    lang: Idioma,
    tokens_dir: Option<&Path>,
    arg: &str,
) -> Result<Vec<String>, String> {
    let e = find(key)
        .ok_or_else(|| cf1("mcps_chave_nao", key))?;
    let arg = arg.trim();
    if e.arg == "client_id" && arg.is_empty() {
        return Err(cf1("mcps_client_id_obrig", e.key));
    }
    // the section's url: fixed by the catalog, or the user's
    // instance (gitlab) — the base url (a trailing slash is
    // trimmed; a url that already carries the /api/v4/mcp
    // endpoint is used as-is)
    let url = if e.arg == "instance_url" {
        if arg.is_empty() {
            return Err(cf1("mcps_url_obrig", e.key));
        }
        let base = arg.trim_end_matches('/');
        if !base.starts_with("http://") && !base.starts_with("https://") {
            return Err(cf1("mcps_url_ilegal", arg));
        }
        if base.ends_with("/api/v4/mcp") {
            base.to_string()
        } else {
            format!("{base}/api/v4/mcp")
        }
    } else {
        e.url.to_string()
    };
    let path = Path::new(cfg_file);
    let text = std::fs::read_to_string(path)
        .map_err(|err| cf1("mcps_config_erro", format!("ilegivel: {err}")))?;
    // idempotence: the same name already in the config = nothing to do
    let parsed: J = toml::from_str(&text)
        .map_err(|err| cf1("mcps_config_erro", format!("invalido: {err}")))?;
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
    if names.contains(&e.key) {
        return Err(cf1("mcps_ja_ligado", e.key));
    }
    let token = entry_token_path(e, tokens_dir);
    // 5.16c: the refresh token file. SHARED by the google entries
    // (google.refresh): google's refresh tokens are single-use
    // and rotate — one live RT per account, and the daemon writes
    // the rotated one back to this file
    let refresh = (e.oauth && token.is_some())
        .then(|| tokens_dir.unwrap().join("google.refresh"));
    // the client secret file (shared too: one secret per client):
    // the google clients with a registered secret make the
    // provider require it in every grant
    let secret = (e.oauth && token.is_some())
        .then(|| tokens_dir.unwrap().join("google.client_secret"));
    // the section to append (the toml escapes the strings: the
    // Windows paths have backslashes)
    let mut sec = format!("\n# /mcps add {}\n[[mcp.server]]\nname = {}\n", e.key, tstr(e.key));
    if !url.is_empty() {
        sec += &format!("url = {}\n", tstr(&url));
        if let Some(t) = &token {
            sec += &format!("token_file = {}\n", tstr(&t.display().to_string()));
        }
        if let Some(r) = &refresh {
            sec += &format!("client_id = {}\n", tstr(arg));
            sec += &format!("refresh_file = {}\n", tstr(&r.display().to_string()));
            if let Some(sf) = &secret {
                sec += &format!(
                    "client_secret_file = {}\n",
                    tstr(&sf.display().to_string())
                );
            }
        }
        // 5.16f: the static extra headers (the gitlab tool-name
        // prefix) — an inline table, the keys quoted (always a
        // valid TOML key)
        if !e.headers.is_empty() {
            let h: Vec<String> = e
                .headers
                .iter()
                .map(|(k, v)| format!("{} = {}", tstr(k), tstr(v)))
                .collect();
            sec += &format!("headers = {{{}}}\n", h.join(", "));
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
        .map_err(|err| cf1("mcps_config_erro", format!("seccao gerada invalida: {err}")))?;
    // the token/refresh files (created empty when missing; an
    // EXISTING one is never touched — it may already hold a live
    // token)
    for f in token.iter().chain(refresh.iter()).chain(secret.iter()) {
        if !f.exists() {
            if let Some(parent) = f.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|err| cf1("mcps_config_erro", format!("pasta de tokens: {err}")))?;
            }
            std::fs::File::create(f)
                .map_err(|err| cf1("mcps_config_erro", format!("ficheiro de token: {err}")))?;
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
        .map_err(|err| cf1("mcps_config_erro", format!("backup: {err}")))?;
    // 5.60: the backup CAP — keep only the 3 newest .bak-mcp-* (the
    // pre-5.60 path kept every one forever: measured 18 on disk, some
    // carrying api_key lines in cleartext). The oldest are dropped
    prune_mcp_backups(path);
    std::fs::write(path, &novo)
        .map_err(|err| cf1("mcps_config_erro", format!("escrita: {err}")))?;
    // the instructions the user follows
    let mut out = Vec::new();
    out.push(cf1("mcps_adicionado", cfg_file));
    out.push(cf1("mcps_backup", &bak));
    if let Some(t) = &token {
        out.push(cf1("mcps_token_para", t.display().to_string()));
    }
    if let Some(r) = &refresh {
        out.push(cf1("mcps_refresh_para", r.display().to_string()));
    }
    if let Some(sf) = &secret {
        out.push(cf1("mcps_secret_para", sf.display().to_string()));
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
            "gitlab",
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
            "123-cid.apps.googleusercontent.com",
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
        // 5.16c: the OAuth section (the client id in the config —
        // it is public — and the refresh file alongside the
        // token file)
        assert!(
            text.contains("client_id = \"123-cid.apps.googleusercontent.com\""),
            "{text}"
        );
        assert!(
            text.contains("refresh_file = ") && text.contains("google.refresh"),
            "{text}"
        );
        let rtf = tokens.join("google.refresh");
        assert!(rtf.is_file());
        assert_eq!(std::fs::read_to_string(&rtf).unwrap().len(), 0);
        // the instructions name the refresh file
        assert!(out.iter().any(|l| l.contains("refresh")));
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
        let e = add(
            &cfg.display().to_string(),
            "gmail",
            Idioma::Pt,
            Some(tokens.as_path()),
            "123-cid.apps.googleusercontent.com",
        )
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
            "",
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
    fn add_oauth_entry_requires_the_client_id() {
        let (dir_s, cfg, tokens) = temp_cfg("clientid");
        std::fs::write(&cfg, "a = 1\n").unwrap();
        // the google entries are the OAuth ones: without the
        // client id the add is refused (before touching anything)
        let e = add(
            &cfg.display().to_string(),
            "tasks",
            Idioma::Pt,
            Some(tokens.as_path()),
            "",
        )
        .unwrap_err();
        assert!(e.contains("client id"), "{e}");
        // the config is untouched
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), "a = 1\n");
        let _ = std::fs::remove_dir_all(&dir_s);
    }

    // 5.16e: gitlab is instance-specific — the catalog keeps no
    // fixed url; the add takes the user's instance as the second
    // argument and normalizes it to the /api/v4/mcp endpoint
    #[test]
    fn add_gitlab_requires_and_normalizes_the_instance_url() {
        let (dir_s, cfg, tokens) = temp_cfg("gitlab");
        std::fs::write(&cfg, "a = 1\n").unwrap();
        // missing url: a clean error that names the cause, and
        // the config is untouched
        let e = add(&cfg.display().to_string(), "gitlab", Idioma::Pt, Some(tokens.as_path()), "")
            .unwrap_err();
        assert!(e.contains("url"), "{e}");
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), "a = 1\n");
        // an illegal url (no scheme): refused, config untouched
        let e = add(&cfg.display().to_string(), "gitlab", Idioma::Pt, Some(tokens.as_path()), "gitlab.example.com")
            .unwrap_err();
        assert!(e.contains("http"), "{e}");
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), "a = 1\n");
        // the base url: normalized to the /api/v4/mcp endpoint,
        // the token file is created, the backup is written
        let out = add(
            &cfg.display().to_string(),
            "gitlab",
            Idioma::Pt,
            Some(tokens.as_path()),
            "https://gitlab.example.com/",
        )
        .unwrap();
        let text = std::fs::read_to_string(&cfg).unwrap();
        assert!(
            text.contains("url = \"https://gitlab.example.com/api/v4/mcp\""),
            "{text}"
        );
        assert!(text.contains("name = \"gitlab\""), "{text}");
        // 5.16f: the tool-name prefix header (the gitlab tools come
        // out as gitlab_* and never collide with another
        // provider's same-named tools)
        assert!(
            text.contains(
                "headers = {\"X-Gitlab-Mcp-Server-Tool-Name-Prefix\" = \"gitlab_\"}"
            ),
            "{text}"
        );
        let tok = tokens.join("gitlab.txt");
        assert!(tok.is_file(), "the token file is created");
        assert_eq!(std::fs::read_to_string(&tok).unwrap().len(), 0);
        // the gitlab token is STATIC (a fine-grained PAT): no
        // refresh/secret files, no client id in the section
        assert!(!text.contains("refresh_file"), "{text}");
        assert!(!text.contains("client_id"), "{text}");
        assert!(!text.contains("client_secret_file"), "{text}");
        // a url that ALREADY carries the endpoint is used as-is
        // (no double suffix)
        let (dir2, cfg2, _tok2) = temp_cfg("gitlab2");
        std::fs::write(&cfg2, "").unwrap();
        let _ = add(
            &cfg2.display().to_string(),
            "gitlab",
            Idioma::En,
            None,
            "https://gitlab.example.com/api/v4/mcp",
        )
        .unwrap();
        let text2 = std::fs::read_to_string(&cfg2).unwrap();
        assert!(
            text2.contains("url = \"https://gitlab.example.com/api/v4/mcp\""),
            "{text2}"
        );
        assert!(!text2.contains("/api/v4/mcp/api/v4/mcp"), "{text2}");
        // the instructions name the token file
        assert!(out.iter().any(|l| l.contains("gitlab.txt")));
        let _ = std::fs::remove_dir_all(&dir_s);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[test]
    fn add_unknown_key_is_a_clean_error() {
        let (dir_s, cfg, _tokens) = temp_cfg("erro");
        std::fs::write(&cfg, "a = 1\n").unwrap();
        let e = add(&cfg.display().to_string(), "zap", Idioma::Pt, None, "").unwrap_err();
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
