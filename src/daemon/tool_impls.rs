//! The builtin tools' implementations (the `exec_tool` dispatch in
//! daemon.rs calls them). Moved out of daemon.rs unchanged; they use
//! the daemon's private helpers through `super::*`.
use super::*;

/// 5.60: redact a string for the LOG (the daemon.log is a plain
/// file that used to carry the cleartext cmd — if the detector
/// missed a secret value, it would persist there). The cmd SENT to
/// the user (auth.ask) and the one in /v1/status are NOT redacted
/// (the user must see the real command to authorize it; those are
/// token-gated). redact maps any known value to its token; a cmd
/// that already carries tokens is unchanged
fn redact_for_log(vault: Option<&SecretStore>, s: &str) -> String {
    match vault {
        Some(v) => v.redact(s).unwrap_or_else(|_| s.to_string()),
        None => s.to_string(),
    }
}

/// 5.61: the AUTO-EXECUTION targets — a file dropped here runs without
/// the user's knowledge (login, reboot, a scheduler tick, an SSH
/// connection). The pre-5.61 protected list only covered SELF-PRIVILEGE
/// (config.toml, the self-update source); a persistence write (a .bat
/// in the Windows Startup folder, a .desktop in the Linux autostart)
/// went through free — the concrete hole the 5.60 verdict left open
fn autostart_targets() -> Vec<PathBuf> {
    let mut v = Vec::new();
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            v.push(PathBuf::from(appdata)
                .join("Microsoft/Windows/Start Menu/Programs/Startup"));
        }
        if let Ok(pd) = std::env::var("ProgramData") {
            v.push(PathBuf::from(pd)
                .join("Microsoft/Windows/Start Menu/Programs/Startup"));
        }
        let windir =
            std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
        v.push(PathBuf::from(windir).join("System32/Tasks"));
    }
    #[cfg(not(windows))]
    {
        if let Ok(home) = std::env::var("HOME") {
            let h = PathBuf::from(&home);
            v.push(h.join(".config/autostart"));
            v.push(h.join("Library/LaunchAgents")); // macOS
            v.push(h.join(".ssh/authorized_keys")); // the file itself
        }
        v.push(PathBuf::from("/etc/xdg/autostart"));
        v.push(PathBuf::from("/etc/cron.d"));
        v.push(PathBuf::from("/Library/LaunchAgents"));
        v.push(PathBuf::from("/Library/LaunchDaemons"));
    }
    v
}

/// 5.60 (V13): the PROTECTED write targets — files the model must not
/// write or edit without an explicit user authorization. Writing these
/// is SELF-PRIVILEGE: the daemon's config.toml holds the shell
/// allowlist/always (edit it and the model grants ITSELF commands that
/// no longer ask), and the self-update source (edit it and self_update
/// builds + deploys the model's own code). 5.61: + the auto-execution
/// targets (persistence). Returns the reason when the resolved path is
/// protected
pub(super) fn protected_write(resolved: &Path, env: &ToolEnv) -> Option<String> {
    // the daemon's config.toml: a sibling of the data dir in the
    // installed home (%LOCALAPPDATA%\Nous\config.toml, with data_dir
    // = %LOCALAPPDATA%\Nous\data)
    if let Some(dd) = env.data_dir {
        if let Some(home) = dd.parent() {
            if same_path(resolved, &home.join("config.toml")) {
                return Some(
                    "the daemon's config.toml (it holds the shell's allowlist — \
writing it is self-privilege)".to_string(),
                );
            }
        }
    }
    // the self-update's source dir (any file under it)
    if let Some(su) = env.self_update_cfg {
        let src = su.src.trim();
        if !src.is_empty() {
            let sp = crate::fstools::resolve_path(&env.cwd, src);
            if is_under(resolved, &sp) {
                return Some(
                    "the daemon's self-update source (the model's code would be \
built + deployed by self_update)".to_string(),
                );
            }
        }
    }
    // 5.62 (furo 3, MEASURED live): the tools that RUN files the model
    // wrote. 5.63: the checks live in protected_write_core (shared with
    // the snapshot revert) — the config.toml and the self-update source
    // stay here (they need the ToolEnv)
    protected_write_core(resolved)
}

/// 5.63 (furo 1, MEASURED live): compare a path component with a fixed
/// name the way the OS does. On Windows the filesystem is
/// case-insensitive and ignores trailing dots/spaces (MEASURED: a
/// write to ".GIT/hooks/..." landed in the real .git/hooks) — the
/// 5.62 exact `==` let ".GIT" through the guard. POSIX stays byte-exact
fn comp_is(c: &std::path::Component, name: &str) -> bool {
    let s = c.as_os_str().to_string_lossy();
    #[cfg(windows)]
    {
        s.trim_end_matches([' ', '.']).eq_ignore_ascii_case(name)
    }
    #[cfg(not(windows))]
    {
        s == name
    }
}

/// 5.63: the file-name normalisation of the protected list — lowercase
/// everywhere, and trailing dots/spaces stripped on Windows (the OS
/// drops them: ".gitconfig " is the same file as ".gitconfig")
fn protected_name(name: &str) -> String {
    let nl = name.to_ascii_lowercase();
    #[cfg(windows)]
    {
        nl.trim_end_matches([' ', '.']).to_string()
    }
    #[cfg(not(windows))]
    {
        nl
    }
}

/// 5.63: the ENV-INDEPENDENT part of protected_write (the autostart
/// targets + the run-the-file targets: .git internals, .gitconfig,
/// .cargo/config, .ssh/config, rust-toolchain). Shared by the write
/// tools (protected_write) and by the snapshot revert (the model can
/// plant snapshot entries; a revert must not write/delete a protected
/// path either)
pub(super) fn protected_write_core(resolved: &Path) -> Option<String> {
    // 5.61: the auto-execution targets (a dropped file runs at login /
    // reboot / a scheduler tick — persistence the user never asked for)
    for d in autostart_targets() {
        if is_under(resolved, &d) {
            return Some(format!(
                "an auto-execution location ({}) — a file dropped here \
runs at login/reboot without your knowledge",
                d.display()
            ));
        }
    }
    // 5.62 (furo 3, MEASURED live): the tools that RUN files the model
    // wrote. The pre-5.62 write path let the model plant a .git/hooks/
    // pre-commit and fire it with an allowlisted `git commit` (MEASURED:
    // the hook executed with zero asks). The same class: a .gitconfig
    // alias with "!", the .cargo config (build/aliases), the .ssh config
    // (ProxyCommand), a rust-toolchain pin (cargo downloads + runs it).
    // 5.63: component/name comparisons are case- and dot/space-normalised
    // on Windows (comp_is / protected_name)
    for c in resolved.components() {
        if comp_is(&c, ".git") {
            return Some(
                "a git-internal file (.git/ — a hook or the config runs on \
the next git action; MEASURED 5.62: a pre-commit hook executed with no ask)"
                    .to_string(),
            );
        }
    }
    if let Some(name) = resolved.file_name().and_then(|n| n.to_str()) {
        let nl = protected_name(name);
        if nl == ".gitconfig" {
            return Some(
                "a git config (an alias with '!' runs on the next git command)"
                    .to_string(),
            );
        }
        if nl == "config.toml" || nl == "config" {
            for c in resolved.components() {
                if comp_is(&c, ".cargo") {
                    return Some(
                        "a cargo config (build overrides, aliases and runners \
run on the next cargo command)".to_string(),
                    );
                }
                if comp_is(&c, ".ssh") && nl == "config" {
                    return Some(
                        "the ssh config (ProxyCommand runs on the next ssh)"
                            .to_string(),
                    );
                }
            }
        }
        if nl == "rust-toolchain" || nl == "rust-toolchain.toml" {
            return Some(
                "a toolchain pin (cargo downloads + runs that toolchain)"
                    .to_string(),
            );
        }
    }
    None
}

/// 5.63 (furo 3) / 5.65: the data-dir MASTER files the model must not
/// read directly. They are also registered in the vault at boot (the
/// universal redaction masks the values everywhere), so this is the
/// explicit refusal in front of that: the model gets a clear error
/// instead of a redacted blob. 5.65: the boot ticket joins them (it is
/// the live credential of THIS boot; it is never registered in the
/// vault — it changes on every start — so this list is its only guard
/// against the model's file_read)
fn protected_read(resolved: &Path, env: &ToolEnv) -> Option<String> {
    let dd = env.data_dir?;
    for name in [
        "api-token",
        "boot-ticket",
        "secret.key",
        "secrets.enc",
        "enable-banking.pem",
        // 5.67: the web door's files (the auth's hash + the live
        // sessions) — the same discipline: the value never enters the
        // model's context
        "webauth.json",
        "sessions.json",
    ] {
        if same_path(resolved, &dd.join(name)) {
            return Some(format!(
                "{name} is a master secret of the house (the value never enters \
the model's context)"
            ));
        }
    }
    None
}

/// 5.61: canonicalize for COMPARISON. MEASURED on this machine:
/// canonicalize of an EXISTING dir returns the extended-length form
/// (`\\?\C:\...`) while the non-existent target stays raw (`C:\...`)
/// — `Path::starts_with` compares the prefix literally and the
/// protection would fail SILENTLY (the autostart test caught it:
/// the write went through the check unguarded)
fn canon(p: &Path) -> PathBuf {
    let c = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    match c.to_string_lossy().strip_prefix(r"\\?\") {
        Some(s) => PathBuf::from(s),
        None => c,
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    let ca = canon(a);
    let cb = canon(b);
    #[cfg(windows)]
    {
        ca.to_string_lossy()
            .eq_ignore_ascii_case(&cb.to_string_lossy())
    }
    #[cfg(not(windows))]
    { ca == cb }
}

fn is_under(p: &Path, dir: &Path) -> bool {
    let cp = canon(p);
    let cd = canon(dir);
    let pc: Vec<_> = cp.components().collect();
    let dc: Vec<_> = cd.components().collect();
    if pc.len() < dc.len() {
        return false;
    }
    dc.iter().enumerate().all(|(i, c)| {
        let c2 = pc[i].as_os_str();
        #[cfg(windows)]
        {
            c.as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(&c2.to_string_lossy())
        }
        #[cfg(not(windows))]
        { c.as_os_str() == c2 }
    })
}

/// 5.60 (V13): if the resolved path is protected, ask the user — only
/// "s" counts (the scopes would re-open the door). No channel = refused
/// (fail-closed: a self-privilege write never happens unattended)
fn authorize_protected(resolved: &Path, env: &ToolEnv, log: &dyn Fn(&str)) -> Result<(), String> {
    let Some(reason) = protected_write(resolved, env) else {
        return Ok(());
    };
    match (env.auth, env.sink.as_deref()) {
        (Some(auth), Some(sink)) => {
            let msg = format!(
                "write to a PROTECTED path: {} — {}. Allow this write?",
                resolved.display(),
                reason
            );
            log(&format!(
                "protected path: {} — asking the user",
                resolved.display()
            ));
            // 5.77: the self-explanatory ask (the resumo is empty:
            // the msg already says what it does)
            let resp = auth.ask(&msg, &[], "", "", Some(sink));
            if matches!(resp.as_str(), "s" | "sim" | "y") {
                Ok(())
            } else {
                log(&format!(
                    "protected path: {} — refused by the user",
                    resolved.display()
                ));
                Err("the user did not authorize writing to this protected path"
                    .to_string())
            }
        }
        _ => {
            log(&format!(
                "protected path: {} — no channel to ask; refused",
                resolved.display()
            ));
            Err(format!(
                "writing to this protected path ({reason}) needs the user's explicit \
authorization and there is no way to ask — refused"
            ))
        }
    }
}

/// build 5.7: the tools loop of the answer — the model can
/// ACT (opencode concept: the agent iterates tool calls until
/// it has material to answer). Bounded: MAX_TOOL_ROUNDS rounds
/// (after that, the final answer is the model's — never an infinite loop);
/// each result is capped (tools::truncate_result) and REDACTED
/// (level 1 gate: the value of a secret never enters the prompt, not
/// even via tool output). The error is String: the caller
/// degrades to the same path of an LLM failure (breaker open /
/// visible error).
/// build 5.7 (structural continuity): `messages` is the conversation
/// COMPLETE that the caller built — system + the session as
/// real user/assistant messages (the opencode concept: the
/// conversation is the context, not a text block in the system) + the
/// current question. The short follow-up is the next message of that
/// conversation, without a special pipeline.
/// The tool loop's parameters (5.40c: the struct replaces the 12 args)
pub(super) struct ToolLoopParams<'a> {
    pub upstream: &'a Upstream,
    pub secrets: &'a SecretStore,
    pub graph: &'a Graph,
    pub entities: &'a crate::entities::EntityTable,
    pub embed: Option<&'a crate::embed::EmbedClient>,
    pub embed_cache: &'a crate::embed::EmbedCacheStore,
    pub mcp: Option<&'a mcp::McpRegistry>,
    /// 5.53: the CODE-PLUGIN registry (the tool loop dispatches the
    /// plugins' tools). None = no plugins (the eval/debug paths).
    /// Behind a Mutex (the plugin_reload replaces the registry)
    pub plugins: Option<&'a std::sync::Mutex<crate::plugins::PluginRegistry>>,
    /// 5.53: the DB provider (the `Db` implements `DbProvider`).
    /// Passed to the `PluginEnv` when building it for a plugin call
    pub db: Option<&'a crate::db::Db>,
    /// 5.10: the context of the new tools (files + shell). None =
    /// no context (eval/debug/fallback — paths with tools=[] that
    /// never reach the new tools; the guard is fail-soft)
    pub tool_env: Option<&'a ToolEnv<'a>>,
    pub rid: &'a str,
    pub messages: &'a [J],
    pub tools_defs: &'a [J],
    pub log: &'a dyn Fn(&str),
}

pub(super) fn tool_loop(p: ToolLoopParams<'_>) -> Result<(String, bool), String> {
    let ToolLoopParams { upstream, secrets, graph, entities, embed, embed_cache, mcp, plugins, db, tool_env, rid, messages, tools_defs, log } = p;
    let mut messages: Vec<J> = messages.to_vec();
    let mut used = 0usize;
    // build 5.7 (MEASURED): the call of the previous round (name +
    // arguments) — the exact repetition is the model's loop
    let mut last_calls: Option<Vec<(String, String)>> = None;
    // there is at least one tool that RETURNED MATERIAL (not an error):
    // the answer can be based on it — the caller uses the signal for
    // the grounding gate (the base stops being only the claims)
    let mut tools_ok = false;
    loop {
        let out = upstream
            .chat_tools("answer", rid, &messages, tools_defs)
            .map_err(|e| e.to_string())?;
        if out.tool_calls.is_empty() {
            if out.text.trim().is_empty() && used == 0 {
                // 10d: the same policy as the no-tools path —
                // empty -> retry 1x; empty again -> the caller does the
                // deterministic abstention
                log(&format!("{rid}: tools: empty response from the brain - retry 1x"));
                let rid2 = format!("{rid}-r1");
                let o2 = upstream
                    .chat_tools("answer", &rid2, &messages, tools_defs)
                    .map_err(|e| e.to_string())?;
                return Ok((o2.text, tools_ok));
            }
            return Ok((out.text, tools_ok));
        }
        // MEASURED: the EXACT repetition of the same call (same name +
        // same argument) is the loop of the 8B (web_fetch 3x the same URL
        // without answering). Don't execute the repetition: force the
        // final answer with the material that is already in the messages.
        let signature: Vec<(String, String)> = out
            .tool_calls
            .iter()
            .map(|tc| (tc.name.clone(), tc.arguments.to_string()))
            .collect();
        if last_calls.as_ref() == Some(&signature) {
            log(&format!(
                "{rid}: tools: the model repeats the same call - \
force final answer with the material already obtained"
            ));
            return Ok((forced_final_answer(upstream, rid, &mut messages, log), tools_ok));
        }
        last_calls = Some(signature);
        used += 1;
        if used > tools::MAX_TOOL_ROUNDS {
            log(&format!(
                "{rid}: tools: cap of {} rounds reached - \
force final answer with the material already obtained",
                tools::MAX_TOOL_ROUNDS
            ));
            return Ok((forced_final_answer(upstream, rid, &mut messages, log), tools_ok));
        }
        // the assistant message comes back WITH the calls (the format
        // that the continuation expects in OpenAI)
        let calls: Vec<J> = out
            .tool_calls
            .iter()
            .map(|tc| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tc.name,
                        "arguments": tc.arguments,
                    }
                })
            })
            .collect();
        messages.push(json!({
            "role": "assistant",
            "content": out.text,
            "tool_calls": calls,
        }));
        for tc in &out.tool_calls {
            let t0 = Instant::now();
            let res = exec_tool(ExecToolParams {
                mcp, plugins, subagents: None, db, graph, entities, embed, embed_cache, env: tool_env,
                name: &tc.name, args: &tc.arguments, log,
            });
            let ms = t0.elapsed().as_millis();
            log(&format!(
                "{rid}: tool {}: {}ms, {} chars",
                tc.name,
                ms,
                res.text().chars().count()
            ));
            // new material (neither error nor empty): the answer can
            // be based on it — the caller's grounding gate
            // starts to trust. MEASURED (5.7): the empty memory
            // disengaging the gate was the hole (zero content, gate
            // disengaged) — only Material counts
            if res.is_material() {
                tools_ok = true;
            }
            // level 1 gate (the same guard as the prompt): the result
            // of the tool is prompt material — if it carries the value
            // of a secret, it blocks (the token was already redacted)
            let res_r = match secrets.auto_vault(res.text()) {
                Ok(r) => r,
                Err(e) => {
                    log(&format!(
                        "{rid}: tools: result of {} blocked (vault: {e})",
                        tc.name
                    ));
                    "error: the tool result was blocked (secrets)"
                        .to_string()
                }
            };
            messages.push(json!({
                "role": "tool",
                "content": tools::truncate_result(&res_r),
            }));
        }
    }
}

/// 5.10 (A2): read — the file with a line prefix + footer
pub(super) fn tool_file_read(env: Option<&ToolEnv>, args: &J) -> ToolResult {
    let Some(env) = env else {
        return ToolResult::Error("error: the file tools need the user's CWD".to_string());
    };
    let path = args.get("path").and_then(|p| p.as_str()).unwrap_or("").to_string();
    if path.trim().is_empty() {
        return ToolResult::Error("error: missing 'path' argument".to_string());
    }
    // 5.63 (furo 3): the data-dir master secrets (api token, the vault
    // key, the vault itself, the bank key) are refused here — the boot
    // registration in the vault would redact them anyway; this is the
    // explicit door
    let resolved = crate::fstools::resolve_path(&env.cwd, &path);
    if let Some(why) = protected_read(&resolved, env) {
        return ToolResult::Error(format!("error: {why}"));
    }
    let offset = args.get("offset").and_then(|o| o.as_u64()).unwrap_or(1).max(1) as usize;
    let limit = args.get("limit").and_then(|o| o.as_u64()).unwrap_or(0) as usize;
    match crate::fstools::read_file(&env.cwd, &path, offset, limit) {
        Ok(t) => ToolResult::Material(t),
        Err(e) => ToolResult::Error(format!("error: {e}")),
    }
}

/// 5.10 (A2): write — creates/rewrites the file
pub(super) fn tool_file_write(env: Option<&ToolEnv>, args: &J, log: &dyn Fn(&str)) -> ToolResult {
    let Some(env) = env else {
        return ToolResult::Error("error: the file tools need the user's CWD".to_string());
    };
    let path = args.get("path").and_then(|p| p.as_str()).unwrap_or("").to_string();
    let content = args.get("content").and_then(|c| c.as_str()).unwrap_or("");
    if path.trim().is_empty() {
        return ToolResult::Error("error: missing 'path' argument".to_string());
    }
    if let Some(rid) = &env.snap_rid {
        snap_coow(rid, &env.cwd, &path);
    }
    // 5.11 (S6): is the file NEW (without an original)? The manifest of
    // creations gets registered AFTER the write (the canonicalize only
    // matches when the file exists) — the revert deletes it and the diff
    // shows it (all the lines "+")
    // 5.60 (V13): a PROTECTED path asks the user first (the model
    // writing the daemon's config.toml = self-privilege; writing the
    // self-update source = code that self_update would deploy). No
    // channel = refused (fail-closed)
    let resolved = crate::fstools::resolve_path(&env.cwd, &path);
    if let Err(e) = authorize_protected(&resolved, env, log) {
        return ToolResult::Error(e);
    }
    let new_file = std::fs::metadata(&resolved)
        .map(|m| !m.is_file())
        .unwrap_or(true);
    match crate::fstools::write_file(&env.cwd, &path, content) {
        Ok(t) => {
            if new_file {
                if let Some(rid) = &env.snap_rid {
                    snap_created(rid, &env.cwd, &path);
                }
            }
            ToolResult::Material(t)
        }
        Err(e) => ToolResult::Error(format!("error: {e}")),
    }
}

/// 5.10 (A2): edit — old_string/new_string (exact + unique match)
pub(super) fn tool_file_edit(env: Option<&ToolEnv>, args: &J, log: &dyn Fn(&str)) -> ToolResult {
    let Some(env) = env else {
        return ToolResult::Error("error: the file tools need the user's CWD".to_string());
    };
    let path = args.get("path").and_then(|p| p.as_str()).unwrap_or("").to_string();
    let old = args.get("old_string").and_then(|o| o.as_str()).unwrap_or("");
    let new = args.get("new_string").and_then(|n| n.as_str()).unwrap_or("");
    let replace_all = args.get("replace_all").and_then(|r| r.as_bool()).unwrap_or(false);
    if path.trim().is_empty() {
        return ToolResult::Error("error: missing 'path' argument".to_string());
    }
    // 5.60 (V13): the protected-path gate (same as file_write)
    let resolved = crate::fstools::resolve_path(&env.cwd, &path);
    if let Err(e) = authorize_protected(&resolved, env, log) {
        return ToolResult::Error(e);
    }
    if let Some(rid) = &env.snap_rid {
        snap_coow(rid, &env.cwd, &path);
    }
    match crate::fstools::edit_file(&env.cwd, &path, old, new, replace_all) {
        Ok(t) => ToolResult::Material(t),
        Err(e) => ToolResult::Error(format!("error: {e}")),
    }
}

/// 5.10 (A2): file_search (grep) — case-insensitive substring
pub(super) fn tool_file_search(env: Option<&ToolEnv>, args: &J) -> ToolResult {
    let Some(env) = env else {
        return ToolResult::Error("error: the file tools need the user's CWD".to_string());
    };
    let pattern = args.get("pattern").and_then(|p| p.as_str()).unwrap_or("").to_string();
    if pattern.trim().is_empty() {
        return ToolResult::Error("error: missing 'pattern' argument".to_string());
    }
    let path_opt = args.get("path").and_then(|p| p.as_str()).map(str::to_string);
    match crate::fstools::search_text(&env.cwd, &pattern, path_opt.as_deref()) {
        Ok(t) if t.starts_with("nenhum resultado") => ToolResult::Empty(t),
        Ok(t) => ToolResult::Material(t),
        Err(e) => ToolResult::Error(format!("error: {e}")),
    }
}

/// 5.10 (A2): glob — the paths that match the pattern
pub(super) fn tool_file_glob(env: Option<&ToolEnv>, args: &J) -> ToolResult {
    let Some(env) = env else {
        return ToolResult::Error("error: the file tools need the user's CWD".to_string());
    };
    let pattern = args.get("pattern").and_then(|p| p.as_str()).unwrap_or("").to_string();
    if pattern.trim().is_empty() {
        return ToolResult::Error("error: missing 'pattern' argument".to_string());
    }
    match crate::fstools::glob_search(&env.cwd, &pattern) {
        Ok(t) if t.starts_with("nenhum caminho") => ToolResult::Empty(t),
        Ok(t) => ToolResult::Material(t),
        Err(e) => ToolResult::Error(format!("error: {e}")),
    }
}

/// 5.74: the "command" that is actually a NOUS builtin tool's name
/// (the first token, exact, case-insensitive) is the model's
/// confusion, not a shell command (MEASURED 2026-12-23, Lysis: the
/// card asked the user to authorize "process_check proc-14"). The
/// split stops at the shell's separators (a composite "x && todo"
/// is not "todo")
pub(super) fn nous_tool_name_in_cmd(cmd: &str) -> Option<String> {
    let first = cmd
        .split(|c: char| c.is_whitespace() || matches!(c, '&' | '|' | ';' | '>' | '<' | '('))
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches('"');
    if first.is_empty() {
        return None;
    }
    crate::tools::builtin_defs()
        .into_iter()
        .find(|d| d.name.eq_ignore_ascii_case(first))
        .map(|d| d.name)
}

/// 5.79 (MEASURED 2026-12-23, Lysis): the model's habit is reading
/// files through the shell — `python -c "...read_text..."` (137
/// authorization asks in the daemon.log) and
/// `powershell -Command "Get-Content ... -Tail 100"` (166) — each
/// one interrupts the user for a command that file_read (or a
/// script file) does WITHOUT an ask. The system prompt already
/// said so (the 5.11 lines: "READING a file = ALWAYS file_read" /
/// "Multi-statement logic goes in a FILE") — the model ignored it,
/// the 5.16n lesson: a buried system instruction is not enough.
/// This is the mechanical nudge (the 16j/16n pattern): it fires
/// BEFORE the user is interrupted, is bounded (2 per ask — the 3rd
/// inline-code command goes to the normal authorization, the model
/// may insist), and the detection is SAFE-direction: a false
/// positive costs the model one round-trip (no user interruption);
/// a false negative falls back to the status quo (the ask)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InlineNudge {
    /// the inline code is a file READ (file_read does it free)
    Read,
    /// the inline code is MORE than a one-liner (a script file does
    /// it free — the prompt's rule, enforced)
    Multi,
}

/// the 5.79 nudge for a command: Some when an inline-interpreter
/// segment (the 5.60 predicate) carries a read idiom (Read) or more
/// than one statement (Multi). None = the normal flow (an honest
/// one-liner that needs inline code is authorized as before)
pub(super) fn inline_code_nudge(cmd: &str) -> Option<InlineNudge> {
    const READ_IDIOMS: &[&str] = &[
        "get-content", "read_text", "readalllines", "readlines",
        "readfile", "cat ", "type ", "head ", "tail ",
    ];
    const WRITE_IDIOMS: &[&str] = &[
        "set-content", "add-content", "write", "remove-item",
        "move-item", "rename-item", "del ", ">>",
    ];
    for (prog, seg) in shell_segments(cmd) {
        if !interp_inline(&prog, &seg) {
            continue;
        }
        let low = seg.to_lowercase();
        // a read idiom that also writes (set-content, .write, ...)
        // is NOT a pure read: the user must see it (the ask stands)
        let is_read = READ_IDIOMS.iter().any(|m| low.contains(m))
            && !WRITE_IDIOMS.iter().any(|m| low.contains(m));
        if is_read {
            return Some(InlineNudge::Read);
        }
        // more than a one-liner: a ; or a newline inside the inline
        // code (the prompt's "more than a couple of statements = a
        // file", now mechanical). A ; inside a string literal is a
        // false positive — the safe direction (one nudge round-trip)
        if low.contains(';') || low.contains('\n') {
            return Some(InlineNudge::Multi);
        }
    }
    None
}

/// the 5.79 nudge text (what the MODEL sees as the tool's result —
/// the user sees only a meta line, no card)
fn inline_nudge_text(kind: InlineNudge, k: u32) -> String {
    match kind {
        InlineNudge::Read => format!(
            "NUDGE (5.79 {k}/2): that command READS a file through the \
shell, and inline interpreter code always asks the user for \
authorization. file_read reads files WITHOUT asking (absolute path \
anywhere; offset/limit for a range; no shell needed): use file_read \
instead."
        ),
        InlineNudge::Multi => format!(
            "NUDGE (5.79 {k}/2): multi-statement logic goes in a FILE, \
not inline (the coding-agent rule): write it with file_write under \
.nous/scripts/ and run the file (e.g. `python script.py`) — running \
a FILE does not ask the user; inline interpreter code (python -c, \
node -e, powershell -Command) always does."
        ),
    }
}

/// 5.10 (A3): run — the shell as a tool. The policy holds:
/// allowlist/"sempre" run; the rest ASKS the user (via stream)
/// first. The output comes back truncated in the middle (head+tail, like codex)
pub(super) fn tool_run(env: Option<&ToolEnv>, args: &J, log: &dyn Fn(&str)) -> ToolResult {
    let Some(env) = env else {
        return ToolResult::Error("error: the shell tool needs the user's CWD".to_string());
    };
    let cmd = args.get("cmd").and_then(|c| c.as_str()).unwrap_or("").to_string();
    if cmd.trim().is_empty() {
        return ToolResult::Error("error: missing 'cmd' argument".to_string());
    }
    // 5.74: MEASURED (2026-12-23, Lysis): the model tried to use the
    // daemon's OWN tool as a shell command ("process_check proc-14")
    // and the user was asked to authorize something meaningless
    // ("I don't know what you're asking me to authorize"). The guard
    // answers the MODEL before the card: the tool exists, call it
    if let Some(name) = nous_tool_name_in_cmd(&cmd) {
        return ToolResult::Error(format!(
            "error: '{name}' is a NOUS tool, not a shell command: call the \
tool '{name}' directly (it is in your tool list). If a real program \
with that name really needs to run, say so and the user will run it \
themselves with ! <cmd>"
        ));
    }
    // 5.74: the model's intent (1 line, the user's language): the
    // card shows WHAT the model wants to do with the command — the
    // user's measured "I authorize blind" gets a reason to decide on
    let motivo = args
        .get("motivo")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    // 5.77: what the command DOES (plain words, the user's
    // language). MEASURED 2026-12-23 (the user): the project is
    // SHARED — "for me it is not necessary, but the people who
    // will see this project must know what they are authorizing".
    // The 5.74 motivo says WHY the model needs the result; the
    // resumo says WHAT the command does (the card's 1st line)
    let resumo = args
        .get("resumo")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let session_now = env.session.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let decision = shell_decision(
        &env.allow,
        &env.always,
        &env.always_proj,
        &session_now,
        &cmd,
    );
    let mut authorized = matches!(decision, ShellDecision::Run);
    if !authorized {
        // 5.79: the mechanical nudge BEFORE interrupting the user —
        // the model's measured habit (file reads via inline
        // interpreter code) has a free alternative (file_read / a
        // script file). Bounded: 2 per ask (the 16j/16n pattern);
        // the 3rd goes to the normal authorization (the model may
        // insist; the user decides)
        if let Some(kind) = inline_code_nudge(&cmd) {
            let k = env
                .inline_nudges
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                + 1;
            if k <= 2 {
                log(&format!(
                    "shell: inline-code nudge {k}/2 ({kind:?}) — not executed, no ask (the model adapts or insists)"
                ));
                return ToolResult::Error(inline_nudge_text(kind, k));
            }
        }
        // needs authorization: only possible with a channel (stream).
        // No channel (non-interactive path) = fail-soft: does not run
        // 5.80 (MEASURED 2026-12-24): AUTONOMOUS mode — the user is
        // unavailable (asleep, away; "decide for me"). auth.ask BLOCKS
        // up to AUTH_HARD_TIMEOUT_SECS = 2h waiting for the answer
        // (MEASURED: the Lysis task parked for hours on one unanswered
        // authorization — "tudo parou por eu não ter dado uma
        // decisão"). Here we do NOT block: fail soft immediately (the
        // SAFE direction — the command does NOT run; the policy is
        // unchanged, nothing unauthorized runs). The model adapts
        // (allowlist / file tools) and the work continues. The refusal
        // is logged for the user's morning review. Placed BEFORE the
        // channel match so it holds on every path (and is testable)
        if env.autonomous.load(std::sync::atomic::Ordering::Relaxed) {
            log(&format!(
                "shell: {} outside the allowlist — AUTONOMOUS mode (user unavailable) — not executed, no block (the model adapts)",
                redact_for_log(env.vault, &cmd)
            ));
            return ToolResult::Error(
                "the user is unavailable (autonomous mode is ON). This command needs authorization and will NOT run now. \
Adapt and keep working: use an allowlist command (git, cargo, ...) or \
the file tools (file_read / file_write). If this command is truly \
essential and cannot be done another way, do NOT retry it — record it \
in your final answer so the user can run it with ! <cmd> when back.".to_string(),
            );
        }
        // needs authorization: only possible with a channel (stream).
        // No channel (non-interactive path) = fail-soft: does not run
        match (env.auth, env.sink.as_deref()) {
            (Some(auth), Some(sink)) => {
                log(&format!("shell: {} outside the allowlist — asking the user", redact_for_log(env.vault, &cmd)));
                // 5.69: the REASONS of the ask (the card shows WHAT is
                // proposed and WHY it asks — the user's measured
                // "I end up authorizing blind")
                let motivos =
                    shell_motivos(&env.allow, &env.always, &env.always_proj, &session_now, &cmd);
                let resp = auth.ask(&cmd, &motivos, &motivo, &resumo, Some(sink));
                // 5.13 (T2): the user chooses the SCOPE of the authorization —
                // s (just this time) / sessao (until the daemon restarts)
                // / projeto (<cwd>/.nous/shell-always.json) / global
                // (data/shell-always.json; "sempre" keeps counting
                // backwards)
                let progs = shell_programs(&cmd);
                match resp.as_str() {
                    "s" | "sim" | "y" => authorized = true,
                    "sessao" => {
                        let mut s = env.session.lock().unwrap_or_else(|e| e.into_inner());
                        for p in &progs {
                            if !s.iter().any(|x| x.eq_ignore_ascii_case(p)) {
                                s.push(p.clone());
                            }
                        }
                        log(&format!("shell: {progs:?} authorized for the session"));
                        authorized = true;
                    }
                    "projeto" => {
                        if let Some(p) = env.always_proj_path.as_ref() {
                            for prog in &progs {
                                shell_always_add(p, prog, log);
                            }
                        }
                        log(&format!(
                            "shell: {progs:?} authorized for the project"
                        ));
                        authorized = true;
                    }
                    "global" | "sempre" => {
                        if let Some(p) = env.always_path.as_ref() {
                            for prog in &progs {
                                shell_always_add(p, prog, log);
                            }
                        }
                        log(&format!("shell: {progs:?} authorized forever (global)"));
                        authorized = true;
                    }
                    _ => {}
                }
                if !authorized {
                    return ToolResult::Error(
                        "the user did not authorize the command. Adapt the strategy: \
use an allowlist command (git, cargo, ...) or ask the user to \
run it with ! <cmd>".to_string(),
                    );
                }
            }
            _ => {
                log(&format!(
                    "shell: {cmd} outside the allowlist and no channel to \
ask — not executed"
                ));
                return ToolResult::Error(
                    "command not authorized (outside the allowlist and no way to \
ask the user). Adapt: use git/cargo or ask the user to run it \
with ! <cmd>".to_string(),
                );
            }
        }
    }
    // 5.12 (P1.1): background = launch and leave (the process stays in
    // the daemon's table; the ask ends and the process continues). The
    // authorization is the SAME as foreground (background is not
    // a shortcut around the policy)
    let background = args
        .get("background")
        .and_then(|b| b.as_bool())
        .unwrap_or(false);
    if background {
        let Some(reg) = env.procs else {
            return ToolResult::Error(
                "background execution only exists in the interactive \
session (with TUI). Run it in the foreground or ask the user".to_string(),
            );
        };
        return match reg.launch(
            &cmd,
            &env.cwd.to_string_lossy(),
            env.sink.as_ref(),
            log,
        ) {
            Ok((id, pid)) => ToolResult::Material(format!(
                "{id} running in the background (pid {pid}); the process \
continues until it ends. Check with process_check (id: \"{id}\"); \
to kill it, process_kill (id: \"{id}\").",
            )),
            Err(e) => ToolResult::Error(e),
        };
    }
    // execute. 5.71b: the limits are SMART (the user's standard: a
    // command may take HOURS — that is how it is supposed to be).
    // The signal is the OUTPUT, not the clock: a job that keeps
    // printing runs as long as it needs; a job that goes SILENT for
    // stall_secs is killed as STALLED (the whole tree) and the model
    // receives the error + how to recover; cap_secs is the backstop
    // for a command that never stops printing. The command also
    // registers in the daemon's slot (the user sees it running —
    // command, elapsed, last output, since-when-silent — in the
    // panel + /v1/status), and the user's Esc kills the tree mid-way
    // (5.11 S5). The session NEVER parks silently
    match run_shell_t(
        &cmd,
        &env.cwd.to_string_lossy(),
        Some(env.shell_stall_secs),
        Some(env.shell_cap_secs),
        env.cancel.as_ref(),
        env.cmd_now.cloned(),
        Some(log),
    ) {
        Ok(o) => {
            let output = format_output(&o.std_output());
            let exit = o.status.code().unwrap_or(-1);
            match o.kill {
                super::KillHow::Natural => {
                    log(&format!(
                        "shell: executed {} (exit {exit}, {} chars)",
                        redact_for_log(env.vault, &cmd),
                        output.chars().count()
                    ));
                    if o.status.success() {
                        ToolResult::Material(tools::truncate_result(&output))
                    } else {
                        ToolResult::Error(format!(
                            "exit {exit}\n{}",
                            tools::truncate_result(&output)
                        ))
                    }
                }
                super::KillHow::Stalled => {
                    log(&format!(
                        "shell: STALLED — no output for {}s (pid {}) — killed the whole process tree ({} chars partial)",
                        env.shell_stall_secs,
                        o.pid,
                        output.chars().count()
                    ));
                    ToolResult::Error(format!(
                        "STALLED: the command produced no output for {}s and the daemon killed the whole process tree. Long commands are FINE, but a silent one is treated as stuck (network, waiting for input, an interactive prompt, a missing flag). Partial output:\n{}\nRecover — pick one and continue: (a) if this is a legitimately long job (backup, deploy, full build/test) re-run it with background=true and track it with process_check / process_kill; (b) split it into smaller steps; (c) ask the user. Do NOT retry the identical command. If the stall is an environment issue you expect to recur, record it with the memory_record tool as a known error + the correct approach, so the next session does not repeat it.",
                        env.shell_stall_secs,
                        tools::truncate_result(&output)
                    ))
                }
                super::KillHow::Cap => {
                    log(&format!(
                        "shell: CAP — the command ran {}s (pid {}) — killed the whole process tree ({} chars partial)",
                        env.shell_cap_secs,
                        o.pid,
                        output.chars().count()
                    ));
                    ToolResult::Error(format!(
                        "CAP: the command ran {}s producing output and the daemon killed the whole process tree. A job this long belongs in the background: re-run it with background=true and track it with process_check / process_kill. Partial output:\n{}",
                        env.shell_cap_secs,
                        tools::truncate_result(&output)
                    ))
                }
                super::KillHow::Cancel => {
                    log(&format!(
                        "shell: stopped by the user (Esc) (pid {})",
                        o.pid
                    ));
                    ToolResult::Error(format!(
                        "stopped by the user (Esc). Partial output:\n{}",
                        tools::truncate_result(&output)
                    ))
                }
            }
        }
        Err(e) => ToolResult::Error(format!("error running: {e}")),
    }
}

/// 5.12 (P1.1): query the background processes. Without `id`
/// = the table; with `id` = state + retained output (the output
/// arrives live: a build in progress already shows what it has said)
pub(super) fn tool_process_check(env: Option<&ToolEnv>, args: &J) -> ToolResult {
    let Some(reg) = env.and_then(|e| e.procs) else {
        return ToolResult::Error(
            "the process table only exists in an interactive session"
                .to_string(),
        );
    };
    let id = args
        .get("id")
        .and_then(|i| i.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if id.is_empty() {
        let t = reg.table();
        if t.is_empty() {
            return ToolResult::Empty("(no background processes)".to_string());
        }
        return ToolResult::Material(tools::truncate_result(&t.join("\n")));
    }
    match reg.query(&id) {
        Some((state, code, output)) => {
            let est = match state {
                0 => "a correr",
                2 => "morto",
                3 => crate::lang::ct("proc_perdido"),
                _ => "terminado",
            };
            let mut s = format!("{id} {est}");
            if state == 1 {
                s.push_str(&format!(" (exit {code})"));
            }
            s.push('\n');
            s.push_str(&output);
            ToolResult::Material(tools::truncate_result(&s))
        }
        None => ToolResult::Error(format!(
            "process not found: {id} (call \
process_check without id to see the table)"
        )),
    }
}

/// 5.12 (P1.1): kill a background process
pub(super) fn tool_process_kill(env: Option<&ToolEnv>, args: &J) -> ToolResult {
    let Some(reg) = env.and_then(|e| e.procs) else {
        return ToolResult::Error(
            "the process table only exists in an interactive session"
                .to_string(),
        );
    };
    let id = args
        .get("id")
        .and_then(|i| i.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if id.is_empty() {
        return ToolResult::Error("error: missing 'id' argument".to_string());
    }
    match reg.kill(&id) {
        Ok(()) => ToolResult::Material(format!("{id} killed")),
        Err(e) => ToolResult::Error(e),
    }
}

/// 5.12 (P1.2): the conversation's plan. The model sends the
/// COMPLETE list (replacement); the daemon stores it per CWD (the session is per
/// project), emits the event to the TUI (the fixed block) and returns the
/// rendered plan (the model checks what was left)
pub(super) fn tool_todo(env: Option<&ToolEnv>, args: &J, log: &dyn Fn(&str)) -> ToolResult {
    let (todos, key, sink, todos_path) = match env {
        Some(e) => match (
            e.todos,
            e.todo_key.clone(),
            e.sink.clone(),
            e.todos_path,
        ) {
            (Some(t), Some(k), s, p) => (t, k, s, p),
            _ => {
                return ToolResult::Error(
                    "the plan tool only exists in an interactive conversation (with the user's CWD)"
                        .to_string(),
                )
            }
        },
        None => {
            return ToolResult::Error(
                "the plan tool only exists in an interactive conversation (with the user's CWD)".to_string(),
            )
        }
    };
    let tasks = match todo_validate(args.get("tasks").unwrap_or(&J::Null)) {
        Ok(t) => t,
        Err(e) => return ToolResult::Error(e),
    };
    let cleared = tasks.is_empty();
    todos
        .lock()
        .unwrap()
        .insert(key.clone(), tasks.clone());
    // 5.72: the plan is persisted (data/todos.json) — the
    // continuity survives the daemon's restart. Fail-soft: a
    // failed write is LOGGED, the plan stays in memory and the
    // next todo call retries (the 5.60 lesson: a swallowed
    // persist reverts silently on the next restart)
    if let Some(p) = todos_path {
        let snapshot = todos.lock().unwrap().clone();
        if let Err(e) = super::todos_save(p, &snapshot) {
            log(&format!(
                "plan: persist failed ({e}) — the plan is in memory only until the next write"
            ));
        }
    }
    let done = tasks
        .iter()
        .filter(|t| t.state == "done")
        .count();
    // the plan is COMPLETE (at least one task, all done): the TUI's
    // fixed block would otherwise stay on screen (all [x]) until the
    // user restarts or asks a new plan. Send an EMPTY list instead:
    // the TUI hides the block (height 0) — a finished plan is out of
    // the way. The stored todos are still marked done (the next ask's
    // prompt knows the plan is complete; only the on-screen block
    // disappears)
    let complete = !tasks.is_empty() && done == tasks.len();
    log(&format!(
        "plan {}: {} task(s) ({}/{} done) in {key}",
        if cleared {
            "cleared"
        } else if complete {
            "complete"
        } else {
            "updated"
        },
        tasks.len(),
        done,
        tasks.len()
    ));
    // the TUI's event (the fixed block) — the sink only exists in chat with
    // stream; without it the plan stays stored and in the next
    // ask's prompt. A complete plan sends an empty list (the block
    // hides) — see above
    if let Some(s) = &sink {
        let ev: Vec<J> = if complete {
            Vec::new()
        } else {
            tasks
                .iter()
                .map(|t| json!({"text": t.text, "state": t.state}))
                .collect()
        };
        let _ = s.event(json!({"t": "todo", "tasks": ev}));
    }
    if cleared {
        ToolResult::Material("plan cleared".to_string())
    } else {
        ToolResult::Material(format!(
            "plan ({}/{} done):\n{}",
            done,
            tasks.len(),
            todo_render(&tasks)
        ))
    }
}

/// 5.11 (S7): the short hint of what the tool is doing (the target: the
/// file, the command, the url). Empty for tools with no clear target
/// (memory_search: the query is already visible in the daemon's log;
/// MCP: arbitrary names). Pure (testable); <=60 chars
/// the target shown in the tool line. 5.69 (the measured TUI
/// defect): the pre-5.69 cap (60 chars) cut the command mid-way —
/// the user saw `run powershell -NoProfile -Command "Set-Location
/// 'C:\Users\z004z...` and had to approve what they could not read.
/// The cap is GONE: the TUI wraps long lines (the messages area
/// already wraps; the card wraps per line), so the full target is
/// always visible
pub(super) fn tool_target(name: &str, args: &J) -> String {
    let key = match name {
        "file_read" | "file_write" | "file_edit"
        | "file_search" | "file_glob" => "path",
        "run" => "cmd",
        "web_fetch" => "url",
        _ => return String::new(),
    };
    args.get(key)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

/// build 5.7: the memory_search tool — the SAME pipeline as
/// the oracle (alive + hybrid + budgets; memory enters through
/// the same door the golden set validates), top 5 in claim lines
/// (the model already knows the format from the prompt's claims).
pub(super) fn tool_memoria(
    graph: &Graph,
    entities: &crate::entities::EntityTable,
    embed: Option<&crate::embed::EmbedClient>,
    embed_cache: &crate::embed::EmbedCacheStore,
    query: &str,
) -> ToolResult {
    let claims = match graph.list_claims(100_000) {
        Ok(c) => c,
        Err(e) => return ToolResult::Error(format!("graph error: {e}")),
    };
    let ents = match entities.load() {
        Ok(e) => e,
        Err(e) => return ToolResult::Error(format!("entities error: {e}")),
    };
    let alive = retrieval::alive(&claims);
    let hybrid: Option<crate::embed::HybridData> = match embed {
        Some(ec) => {
            let texts: Vec<(String, String)> = alive
                .iter()
                .map(|c| (c.id.clone(), retrieval::claim_hay_embed(c, &ents)))
                .collect();
            crate::embed::build_hybrid(ec, embed_cache, query, &texts).ok()
        }
        None => None,
    };
    let sel = retrieval::select(
        query,
        &claims,
        &|id| graph.relations(id).unwrap_or_default(),
        &ents,
        hybrid.as_ref(),
        graph,
        None, // 5.40: the tool's door uses the STRUCT_* defaults
    );
    let mut out = String::new();
    for s in sel.primary.iter().take(5) {
        out.push_str(&format!("{}\n", claim_line(&s.claim)));
    }
    if out.trim().is_empty() {
        ToolResult::Empty(
            "(memory has nothing for that query)".to_string(),
        )
    } else {
        ToolResult::Material(tools::truncate_result(&out))
    }
}

/// 5.42: the canvas image tool — the model shows a REAL image
/// (a photo, a screenshot, a picture) in the chat's canvas.
/// Two paths: `url` (the daemon fetches it, validates the
/// content-type) or `file` (the daemon reads a local file,
/// validates the extension). The image travels as a data URL
/// (base64) in the response's artifact; the web renders it
/// inline in the DOM. The model CANNOT fabricate an image —
/// it must come from a real source.
pub(super) fn tool_canvas_image(
    graph: &Graph,
    args: &J,
    env: Option<&ToolEnv>,
    log: &dyn Fn(&str),
) -> ToolResult {
    let msg = args
        .get("msg")
        .and_then(|m| m.as_str())
        .unwrap_or("Aqui esta o que pediste.")
        .to_string();
    let url = args
        .get("url")
        .and_then(|s| s.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let file = args
        .get("file")
        .and_then(|s| s.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if url.is_some() && file.is_some() {
        return ToolResult::Error(
            "error: use either 'url' or 'file', not both".to_string(),
        );
    }
    if url.is_none() && file.is_none() {
        return ToolResult::Error(
            "error: provide either 'url' (http/https) or 'file' (local path)".to_string(),
        );
    }
    // the image bytes: fetch or read
    let (bytes, mime): (Vec<u8>, &'static str) = if let Some(u) = url {
        if !u.starts_with("http://") && !u.starts_with("https://") {
            return ToolResult::Error("error: url must be http or https".to_string());
        }
        log(&format!("canvas_image: fetching {u}"));
        let client = match reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .user_agent("Mozilla/5.0 (compatible; nous; memoria pessoal)")
            .build()
        {
            Ok(c) => c,
            Err(e) => return ToolResult::Error(format!("error: http client: {e}")),
        };
        let resp = match client.get(u).send() {
            Ok(r) => r,
            Err(e) => return ToolResult::Error(format!("error: fetch failed: {e}")),
        };
        let ct = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        if !ct.starts_with("image/") {
            return ToolResult::Error(format!("not an image (content-type: {ct})"));
        }
        match resp.bytes() {
            Ok(b) => {
                if b.len() > 8 * 1024 * 1024 {
                    return ToolResult::Error(
                        "error: image over 8 MB".to_string(),
                    );
                }
                let mime = if ct.contains("png") {
                    "image/png"
                } else if ct.contains("gif") {
                    "image/gif"
                } else if ct.contains("webp") {
                    "image/webp"
                } else if ct.contains("bmp") {
                    "image/bmp"
                } else {
                    "image/jpeg"
                };
                (b.to_vec(), mime)
            }
            Err(e) => return ToolResult::Error(format!("error: read failed: {e}")),
        }
    } else {
        let Some(f) = file else {
            return ToolResult::Error("error: no source".to_string());
        };
        let p = if std::path::Path::new(f).is_absolute() {
            std::path::PathBuf::from(f)
        } else if let Some(env) = env {
            env.cwd.join(f)
        } else {
            std::path::PathBuf::from(f)
        };
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();
        let mime = match ext.as_str() {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "webp" => "image/webp",
            "bmp" => "image/bmp",
            "svg" => "image/svg+xml",
            _ => {
                return ToolResult::Error(format!(
                    "error: unsupported image extension '.{ext}'"
                ))
            }
        };
        log(&format!("canvas_image: reading {}", p.display()));
        match std::fs::read(&p) {
            Ok(b) => {
                if b.len() > 8 * 1024 * 1024 {
                    return ToolResult::Error(
                        "error: image over 8 MB".to_string(),
                    );
                }
                (b, mime)
            }
            Err(e) => {
                return ToolResult::Error(format!(
                    "error: could not read file: {e}"
                ))
            }
        }
    };
    // base64 encode (the data URL travels in the response's JSON)
    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut b64 = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        b64.push(B64[(n >> 18) as usize & 63] as char);
        b64.push(B64[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            b64.push(B64[(n >> 6) as usize & 63] as char);
        } else {
            b64.push('=');
        }
        if chunk.len() > 2 {
            b64.push(B64[n as usize & 63] as char);
        } else {
            b64.push('=');
        }
    }
    let data_url = format!("data:{mime};base64,{b64}");
    // the CANVAS — the pointer in the response's artifact
    if let Some(env) = env {
        *env.artifact.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(json!({"tipo": "imagem", "src": data_url, "msg": msg}));
        return ToolResult::Material(
            "The image is shown in the canvas below your answer. Respond in \
1 sentence confirming what you showed; do not repeat the image data in \
the chat."
                .to_string(),
        );
    }
    // fallback (no env: the eval/debug path)
    let name = identity_display_name(graph);
    let path = std::env::temp_dir().join("nous-canvas-image.html");
    let html = format!(
        "<!DOCTYPE html><html><head><meta charset='utf-8'><title>{name}</title>\
         <style>body{{display:flex;flex-direction:column;align-items:center;\
         gap:1rem;padding:2rem;font-family:sans-serif;background:#101418;\
         color:#e8eef4}}img{{max-width:90vw;max-height:70vh;border-radius:12px}}\
         p{{color:#8b949e;max-width:42ch;text-align:center}}</style></head>\
         <body><p>{msg}</p><img src='{data_url}' alt='{name}'>\
         </body></html>"
    );
    if let Err(e) = std::fs::write(&path, html) {
        return ToolResult::Error(format!(
            "error: could not write the canvas: {e}"
        ));
    }
    if let Err(e) = open_in_browser(&path.to_string_lossy()) {
        return ToolResult::Error(format!("error: {e}"));
    }
    ToolResult::Material(
        "Canvas opened in the user's browser with the image. Respond in \
1 sentence confirming what you showed; do not repeat the image data in \
the chat."
            .to_string(),
    )
}

/// 5.9: the canvas tool — the model has ACTION for the visual
/// surface (MEASURED: without the tool, the 27b pasted the HTML into the chat when the
/// user asked "mostra-me uma flor desenhada"). The daemon sanitizes the
/// SVG, opens the page in the browser (the SAME surface as
/// /v1/canvas, with the user's name from the identity record) and
/// returns a short result: the model confirms in 1 sentence and doesn't
/// repeat the HTML in the chat
pub(super) fn tool_canvas(
    graph: &Graph,
    args: &J,
    env: Option<&ToolEnv>,
) -> ToolResult {
    let svg = match args.get("svg").and_then(|s| s.as_str()) {
        Some(s) => s,
        None => return ToolResult::Error("error: missing 'svg' argument".to_string()),
    };
    let msg = args
        .get("msg")
        .and_then(|m| m.as_str())
        .unwrap_or("Aqui esta o que pediste.")
        .to_string();
    let svg = match tools::sanitize_svg(svg) {
        Ok(s) => s,
        Err(e) => return ToolResult::Error(format!("error: {e}")),
    };
    // 5.40: the CANVAS — the pointer in the response's artifact (the
    // web renders the SVG in the chat's window, the TUI keeps the
    // browser). The SVG is small (a drawing, not a page) — it travels
    // in the response's JSON, not a file on disk
    if let Some(env) = env {
        *env.artifact.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(json!({"tipo": "svg", "svg": svg, "msg": msg}));
        return ToolResult::Material(
            "The drawing is shown in the canvas below your answer. Respond in \
1 sentence confirming what you showed; do not repeat the HTML/SVG in \
the chat."
                .to_string(),
        );
    }
    // fallback (no env: the eval/debug path) — the old behavior
    let name = identity_display_name(graph);
    let path = std::env::temp_dir().join("nous-canvas.html");
    if let Err(e) = std::fs::write(&path, canvas_page(&name, &msg, &svg)) {
        return ToolResult::Error(format!(
            "error: could not write the canvas: {e}"
        ));
    }
    if let Err(e) = open_in_browser(&path.to_string_lossy()) {
        return ToolResult::Error(format!("error: {e}"));
    }
    ToolResult::Material(
        "Canvas opened in the user's browser with the drawing. Respond in \
1 sentence confirming what you showed; do not repeat the HTML/SVG in \
the chat."
            .to_string(),
    )
}

/// 5.16n: the gate_add tool — the model registers the behavior
/// rule the user asked it to keep. The lifecycle is the 4.5 one,
/// unchanged: born PROPOSED (doxa, out of the prompt), the user's
/// approval (`nous gate-approve <id>`) makes it verified (it
/// enters the RULES section). MEASURED: the model claimed it
/// "cannot store behavior rules in its own system" — the tool did
/// not exist. The duplicate guard is surfaced as INFO (not an
/// error): the rule may already exist and the model tells the
/// user (no retry loop, no invented state)
pub(super) fn tool_gate_add(graph: &Graph, args: &J, log: &dyn Fn(&str)) -> ToolResult {
    let text = args
        .get("text")
        .and_then(|t| t.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(text) = text else {
        return ToolResult::Error("error: missing 'text' argument".to_string());
    };
    if let Ok(Some(d)) = taskrules::find_duplicate(graph, text, None) {
        let approval = if d.status == "doxa" {
            format!(
                " It is not binding yet: the approval command is: nous gate-approve {}",
                d.id
            )
        } else {
            String::new()
        };
        return ToolResult::Material(format!(
            "A gate with the same rule already exists (id {}: '{}' — \
status {status}). Tell the user the rule is already registered.{approval}",
            d.id,
            d.text,
            status = d.status
        ));
    }
    match taskrules::propose_source(graph, text, false, "modelo") {
        Ok(c) => {
            log(&format!(
                "gate_add: PROPOSED gate {} ({} chars)",
                c.id,
                c.text.chars().count()
            ));
            ToolResult::Material(format!(
                "Gate PROPOSED (id {}): the rule is recorded but NOT \
binding yet. It becomes binding (it enters the RULES section) when \
the user runs: nous gate-approve {}. Tell the user the id, the \
command, and that the rule is not active until approved. Do not \
claim the rule is already in force.",
                c.id, c.id
            ))
        }
        Err(e) => ToolResult::Error(format!("error: {e}")),
    }
}

/// 5.16n: the memory_record tool — the model records durable
/// information the user told it. Born DOXA (unverified: a
/// candidate, not truth) with source "modelo" (the graph keeps
/// who wrote it; retrieval's alive() keeps it in the pool at the
/// proposed weight). The user confirms it with the existing CLI
/// (`nous set-status <id> verified`) or the consolidation does.
/// MEASURED: the model tried a nonexistent 'memory_record' and
/// claimed it cannot write to memory
pub(super) fn tool_memory_record(graph: &Graph, args: &J, log: &dyn Fn(&str)) -> ToolResult {
    let text = args
        .get("text")
        .and_then(|t| t.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let Some(text) = text else {
        return ToolResult::Error("error: missing 'text' argument".to_string());
    };
    // the kind is the model's data (the claim categories that
    // already exist in the system; the default is the common case)
    let kind = args.get("tipo").and_then(|t| t.as_str()).unwrap_or("fact");
    if !matches!(kind, "fact" | "preference" | "decision" | "lesson" | "cost") {
        return ToolResult::Error(format!(
            "error: 'tipo' must be one of: fact, preference, decision, \
lesson, cost (got '{kind}')"
        ));
    }
    let id = match graph.next_claim_id() {
        Ok(i) => i,
        Err(e) => return ToolResult::Error(format!("graph error: {e}")),
    };
    let draft = ClaimDraft {
        text: text.to_string(),
        status: "doxa".into(),
        score: 0.5,
        source: "modelo".into(),
        domain: "geral".into(),
        kind: kind.to_string(),
        sensitivity: "personal".into(),
        attrs: "{}".into(),
        event_time: crate::raw::now_ts(),
    };
    if let Err(e) = graph.create_claim(&id, &draft) {
        return ToolResult::Error(format!("graph error: {e}"));
    }
    log(&format!(
        "memory_record: doxa claim {} ({kind}, {} chars)",
        id,
        text.chars().count()
    ));
    ToolResult::Material(format!(
        "Recorded in memory (id {}, status doxa = unverified): it is a \
candidate, not confirmed truth — it gains weight when the user \
confirms it (the command: nous set-status {} verified). Confirm to \
the user in 1 short sentence; do not repeat the record in full.",
        id, id
    ))
}

/// 5.68: the project's WORKS tool (the parallel fronts). The model
/// keeps the registry: a new goal (op novo), the progress (op
/// notas), the state (op estado), the list (op lista). The registry
/// lives in the graph (one claim per project, kind "trabalho") and
/// is injected into the project's context on EVERY ask (TIER 1,
/// outside the RAG budget). MEASURED 2026-12-22: "consegues
/// continuar agora ???" answered with "nao sei" — the work's goal
/// lived only in the RAW (already archived) and in doxa claims the
/// LITE window did not surface. With the registry, the front (and
/// its subtasks and state) is structurally present
pub(super) fn tool_trabalho(
    graph: &Graph,
    env: Option<&ToolEnv>,
    args: &J,
    log: &dyn Fn(&str),
) -> ToolResult {
    // the works are per PROJECT — without a cwd there is no registry
    let Some(env) = env else {
        return ToolResult::Error(
            "error: this tool needs the project's context (no CWD on this path)"
                .to_string(),
        );
    };
    let cwd = env.cwd.to_string_lossy().to_string();
    let op = args.get("op").and_then(|o| o.as_str()).unwrap_or("");
    let ts = crate::raw::now_ts();
    // op lista: a read (no save) — the project's works as they are
    if op == "lista" {
        let works = crate::trabalhos::load(graph, &cwd);
        if works.is_empty() {
            return ToolResult::Empty(
                "sem trabalhos registados neste projeto".to_string(),
            );
        }
        let mut s = String::new();
        for t in &works {
            let pai = t
                .parte_de
                .as_deref()
                .map(|p| format!(" (parte de {p})"))
                .unwrap_or_default();
            s.push_str(&format!(
                "[{}] {} ({}){}\n",
                t.id,
                t.titulo,
                crate::trabalhos::estado_str(t.estado),
                pai
            ));
            if !t.notas.is_empty() {
                s.push_str(&format!("  notas: {}\n", t.notas));
            }
        }
        return ToolResult::Material(s);
    }
    let mut works = crate::trabalhos::load(graph, &cwd);
    let msg = match op {
        "novo" => {
            let titulo = args
                .get("titulo")
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let parte_de = args
                .get("parte_de")
                .and_then(|p| p.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let notas = args
                .get("notas")
                .and_then(|n| n.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let id = crate::trabalhos::novo_id(&cwd, &titulo, ts);
            crate::trabalhos::novo(&mut works, &id, &titulo, parte_de, &notas, ts)
        }
        "notas" => {
            let id = args.get("id").and_then(|i| i.as_str()).unwrap_or("");
            let notas = args
                .get("notas")
                .and_then(|n| n.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            crate::trabalhos::set_notas(&mut works, id, &notas, ts)
        }
        "estado" => {
            let id = args.get("id").and_then(|i| i.as_str()).unwrap_or("");
            let e = args
                .get("estado")
                .and_then(|s| s.as_str())
                .unwrap_or("");
            let Some(estado) = crate::trabalhos::estado_parse(e) else {
                return ToolResult::Error(format!(
                    "error: 'estado' must be one of: em_curso, estacionado, \
concluido (got '{e}')"
                ));
            };
            crate::trabalhos::set_estado(&mut works, id, estado, ts)
        }
        other => {
            return ToolResult::Error(format!(
                "error: 'op' must be one of: novo, notas, estado, lista (got '{other}')"
            ))
        }
    };
    match msg {
        Ok(m) => match crate::trabalhos::save(graph, &cwd, &works) {
            Ok(()) => {
                log(&format!("trabalho: {m}"));
                ToolResult::Material(format!(
                    "{m}. The works of this project stay in the context \
(section '### TRABALHOS'); do not repeat the list in the answer."
                ))
            }
            Err(e) => {
                log(&format!("trabalho: save falhou: {e}"));
                ToolResult::Error(format!("error: the registry write failed: {e}"))
            }
        },
        Err(m) => ToolResult::Error(format!("error: {m}")),
    }
}

/// 5.16t: the schedule_task tool — the model creates the task the
/// user asked for (the recurring work: "fica atento ao ...",
/// "avisa-me a cada ..."). The daemon runs it on its own (the
/// scheduler's thread; one normal ask per run, in the task's own
/// session). The result carries the id: the user stops it with
/// `tarefa parar <id>`
pub(super) fn tool_schedule_task(env: Option<&ToolEnv>, args: &J, log: &dyn Fn(&str)) -> ToolResult {
    let texto = args
        .get("texto")
        .and_then(|t| t.as_str())
        .map(str::trim)
        .unwrap_or("");
    let freq_s = args
        .get("frequencia")
        .and_then(|f| f.as_str())
        .unwrap_or("");
    if texto.is_empty() {
        return ToolResult::Error(
            "error: missing 'texto' argument (the instruction of each run)".to_string(),
        );
    }
    let Some(freq) = crate::tasks::parse_freq(freq_s) else {
        return ToolResult::Error(format!(
            "error: unrecognized frequency '{freq_s}' (use 'a cada 15 min', 'a cada 2 h' or 'diario 09:00')"
        ));
    };
    let Some(store) = env.and_then(|e| e.tasks) else {
        return ToolResult::Error(
            "error: schedule_task needs the daemon's context (the chat)".to_string(),
        );
    };
    // 5.62 (furo 1, MEASURED live): a task is an UNATTENDED, RESTART-
    // SURVIVING actor: it runs an ask with no channel on a schedule
    // (the shell tool then runs the allowlist only — an interpreter on a
    // file runs free). The pre-5.62 tool created it silently: an
    // injection ("schedule a check every 15 min") + one file_write =
    // autonomous, persistent code execution. Now the user approves the
    // task's text + frequency first; only "s" counts (the scope answers
    // would approve every future task); no channel = refused
    let freq_disp2 = crate::tasks::freq_display(&freq);
    match (
        env.and_then(|e| e.auth),
        env.and_then(|e| e.sink.as_deref()),
    ) {
        (Some(auth), Some(sink)) => {
            let msg = format!(
                "schedule_task: a Tarefa will run on its own, on a schedule \
that survives restarts, with no one watching:\n  texto: {}\n  frequencia: {}\nAllow?",
                texto, freq_disp2
            );
            log(&format!(
                "schedule_task: asking the user (texto {} chars, {freq_disp2})",
                texto.chars().count()
            ));
            // 5.77: the self-explanatory ask (the resumo is empty:
            // the msg already says what it does)
            let resp = auth.ask(&msg, &[], "", "", Some(sink));
            if !matches!(resp.as_str(), "s" | "sim" | "y") {
                log("schedule_task: the user did not authorize the task — aborted");
                return ToolResult::Error(
                    "the user did not authorize this scheduled task. Nothing was created."
                        .to_string(),
                );
            }
        }
        _ => {
            log("schedule_task: no channel to ask the user — refused (fail-closed)");
            return ToolResult::Error(
                "a scheduled task runs unattended on a schedule, so it needs the user's \
explicit authorization and there is no way to ask (no interactive client). \
Nothing was created.".to_string(),
            );
        }
    }
    let mut s = store.lock().unwrap_or_else(|e| e.into_inner());
    // 5.60: the cap (a task is a full LLM ask when due; the number
    // of scheduled asks bounds the cost and the compounding)
    let Some(t) = s.add(texto, freq) else {
        return ToolResult::Error(format!(
            "error: the task list is full ({} is the cap). Stop a task first (`tarefa parar <id>`) — the user's schedule is the priority",
            crate::tasks::MAX_TASKS
        ));
    };
    let id = t.id.clone();
    let freq_disp = crate::tasks::freq_display(&t.freq);
    if let Err(e) = s.save() {
        return ToolResult::Error(format!("error: could not save the task: {e}"));
    }
    log(&format!(
        "tarefas: task {id} created by the model: '{}' ({freq_disp})",
        texto.chars().take(120).collect::<String>()
    ));
    ToolResult::Material(format!(
        "Task created: id {id} — {texto} ({freq_disp}). The daemon runs it on its own (it survives the window closed and the restarts). Confirm in 1 sentence; to stop it the user has the command `tarefa parar {id}`."
    ))
}

/// 5.16t: the notify tool — the alert's signal is the tool call
/// ITSELF (zero vocabulary in the prompt, the house's rule): the
/// daemon enqueues the message; the TUI's panel shows it while
/// open, and when the TUI is closed the scheduler opens a canvas
/// page in the browser (the alerts stay in the queue until read)
pub(super) fn tool_notify(env: Option<&ToolEnv>, args: &J, log: &dyn Fn(&str)) -> ToolResult {
    let msg = args
        .get("mensagem")
        .and_then(|m| m.as_str())
        .map(str::trim)
        .unwrap_or("");
    if msg.is_empty() {
        return ToolResult::Error(
            "error: missing 'mensagem' argument (the alert's text)".to_string(),
        );
    }
    // 5.47: the NAMED channel (the user's request to reach a
    // contact: telegram, whatsapp, ...). The message goes through
    // the channel and NOT to the panel (a deliberate send, not a
    // house alert)
    let para = args.get("para").and_then(|p| p.as_str()).unwrap_or("");
    if !para.trim().is_empty() {
        let Some(channels) = env.and_then(|e| e.notify) else {
            return match env {
                // outside the daemon's ask paths (no context at all)
                None => ToolResult::Error(
                    "error: notify needs the daemon's context (the chat)".to_string(),
                ),
                // the daemon runs, the user has no channels yet
                Some(_) => ToolResult::Error(
                    "error: no channels configured ([notify.target] in the config; docs/notify.md)"
                        .to_string(),
                ),
            };
        };
        // 5.48: the recipient on demand (the contact the user asked
        // for: "envia X para fulano") — the address comes from the
        // user's message or the taught contacts (the graph); the
        // channel's payload uses {destino} for it
        let destino = args.get("destino").and_then(|d| d.as_str()).unwrap_or("");
        return match crate::notify_channel::send_to(
            Some(channels),
            env.and_then(|e| e.vault),
            para,
            "mensagem",
            msg,
            destino,
        ) {
            Ok(out) => {
                log(&format!(
                    "notify: sent to '{}': {}",
                    para.trim(),
                    msg.chars().take(120).collect::<String>()
                ));
                ToolResult::Material(format!(
                    "{out}. Finish with 1 short sentence; do not repeat the message at length."
                ))
            }
            Err(e) => {
                log(&format!("notify: {e}"));
                ToolResult::Error(e)
            }
        };
    }
    let Some(q) = env.and_then(|e| e.alerts) else {
        return ToolResult::Error(
            "error: notify needs the daemon's context (the chat)".to_string(),
        );
    };
    crate::tasks::push_alert(&mut q.lock().unwrap_or_else(|e| e.into_inner()), msg.to_string());
    log(&format!(
        "notify: alert enqueued: '{}'",
        msg.chars().take(120).collect::<String>()
    ));
    ToolResult::Material(
        "The alert was sent to the user (the TUI's panel, or a page in the browser if the TUI is closed). Finish with 1 short sentence; do not repeat the alert's text at length."
            .to_string(),
    )
}

/// 7: the read_pdf tool's DOOR — the CODE (the pdf-extract) lives in
/// the readers PLUGIN (the reader domain). The core only resolves
/// the relative path (the model may give a path relative to the
/// working dir) and forwards to the plugin's read_pdf tool. The
/// result is capped (the prompt is not a dump): for the IMPORT use
/// fin_ingest
pub(super) fn tool_read_pdf(env: Option<&ToolEnv>, args: &J, log: &dyn Fn(&str)) -> ToolResult {
    let path = args
        .get("path")
        .and_then(|p| p.as_str())
        .map(str::trim)
        .unwrap_or("");
    if path.is_empty() {
        return ToolResult::Error("error: missing 'path' argument (the .pdf file)".to_string());
    }
    let p = PathBuf::from(path);
    let p = if p.is_absolute() {
        p
    } else {
        env.map(|e| e.cwd.join(&p)).unwrap_or(p)
    };
    let Some(e) = env else {
        return ToolResult::Error(
            "error: the daemon's environment is not available".to_string(),
        );
    };
    let Some(plugins) = e.plugins else {
        return ToolResult::Error(
            "error: the plugins' registry is not available".to_string(),
        );
    };
    let reg = plugins.lock().unwrap_or_else(|x| x.into_inner());
    let Some(lp) = reg.find("read_pdf") else {
        return ToolResult::Error(
            "error: the readers plugin is not loaded (read_pdf)".to_string(),
        );
    };
    let db_ffi = reg.db_ffi();
    let penv = crate::plugins::PluginEnv {
        data_dir: e.data_dir.unwrap_or_else(|| std::path::Path::new(".")),
        db: db_ffi.as_ref(),
        log,
        vault: None,
    };
    let mut a = args.clone();
    a["path"] = json!(p.to_string_lossy().to_string());
    let res = lp.call("read_pdf", &a, &penv);
    match res {
        crate::plugins::PluginResult::Material(t) => {
            let v: J = serde_json::from_str(&t).unwrap_or_else(|_| json!({}));
            let text = v["text"].as_str().unwrap_or("").to_string();
            if text.trim().is_empty() {
                ToolResult::Empty("(the pdf returned no text)".to_string())
            } else {
                let cap = tools::READ_PDF_CAP;
                let (t, cut) = if text.len() > cap {
                    (text.chars().take(cap).collect::<String>(), true)
                } else {
                    (text, false)
                };
                log(&format!(
                    "read_pdf: {} ({} chars{})",
                    p.display(),
                    t.len(),
                    if cut { ", cut at the cap" } else { "" }
                ));
                ToolResult::Material(if cut {
                    format!("{t}\n...(the text was cut at {cap} chars; for the import use fin_ingest)")
                } else {
                    t
                })
            }
        }
        crate::plugins::PluginResult::Empty(t) => ToolResult::Empty(t),
        crate::plugins::PluginResult::Error(t) => ToolResult::Error(t),
    }
}

/// 6.3: the fin_ingest tool's DOOR — the CODE (the parse + the
/// idempotent insert + the learned rules) lives in the financas
/// PLUGIN (the financial domain). The core only resolves the
/// relative path (the model may give a path relative to the
/// working dir) and forwards to the plugin's fin_ingest tool
pub(super) fn tool_fin_ingest(env: Option<&ToolEnv>, args: &J, log: &dyn Fn(&str)) -> ToolResult {
    let Some(e) = env else {
        return ToolResult::Error(
            "error: the daemon's environment is not available".to_string(),
        );
    };
    let path = args
        .get("caminho")
        .and_then(|p| p.as_str())
        .map(str::trim)
        .unwrap_or("");
    let conta = args
        .get("conta")
        .and_then(|c| c.as_str())
        .map(str::trim)
        .unwrap_or("");
    if path.is_empty() || conta.is_empty() {
        return ToolResult::Error(
            "error: missing 'caminho' (the .pdf) or 'conta' (the account's name)".to_string(),
        );
    }
    // the model may give a path relative to the working dir — the
    // plugin reads the file, so the path must be ABSOLUTE
    let p = PathBuf::from(path);
    let p = if p.is_absolute() { p } else { e.cwd.join(&p) };
    let mut a = args.clone();
    a["caminho"] = json!(p.to_string_lossy().to_string());
    // the plugin's door (the registry's find: the tool's name)
    let Some(plugins) = e.plugins else {
        return ToolResult::Error(
            "error: the plugins' registry is not available".to_string(),
        );
    };
    let reg = plugins.lock().unwrap_or_else(|x| x.into_inner());
    let Some(lp) = reg.find("fin_ingest") else {
        return ToolResult::Error(
            "error: the financas plugin is not loaded (fin_ingest)".to_string(),
        );
    };
    let db_ffi = reg.db_ffi();
    let penv = crate::plugins::PluginEnv {
        data_dir: e.data_dir.unwrap_or_else(|| std::path::Path::new(".")),
        db: db_ffi.as_ref(),
        log,
        vault: None,
    };
    let res = lp.call("fin_ingest", &a, &penv);
    match res {
        crate::plugins::PluginResult::Material(t) => {
            let v: J = serde_json::from_str(&t).unwrap_or_else(|_| json!({}));
            log(&format!(
                "fin: ingest {}: {} new, {} duplicates, {} without category",
                p.display(),
                v["novas"].as_u64().unwrap_or(0),
                v["duplicadas"].as_u64().unwrap_or(0),
                v["sem_categoria_total"].as_u64().unwrap_or(0)
            ));
            ToolResult::Material(t)
        }
        crate::plugins::PluginResult::Empty(t) => ToolResult::Empty(t),
        crate::plugins::PluginResult::Error(t) => ToolResult::Error(t),
    }
}

// 5.53: tool_fin_add moved to the financas plugin


// 5.53: tool_fin_list moved to the financas plugin


// 5.53: tool_fin_set_category moved to the financas plugin


// 5.53: tool_fin_rule_add moved to the financas plugin


// 5.53: tool_fin_accounts moved to the financas plugin


// 5.53: tool_fin_credit_set moved to the financas plugin


// 5.53: tool_fin_credit_list moved to the financas plugin


// 5.53: tool_fin_budget_set moved to the financas plugin


// 5.53: tool_fin_recorrente_set moved to the financas plugin


/// 5.17e: the fin_report tool — the CODE computes the month (plan
/// vs real per category, incomes, expenses, the credits); the
/// daemon renders the HTML and opens it in the browser (the
/// canvas' mechanics). The numbers never come from the model
pub(super) fn tool_fin_report(env: Option<&ToolEnv>, args: &J, log: &dyn Fn(&str)) -> ToolResult {
    let Some(db) = fin_db(env) else {
        return ToolResult::Error(
            "error: the financial database is not available (the daemon's nous.db did not open)".to_string(),
        );
    };
    let Some(data_dir) = env.and_then(|e| e.data_dir) else {
        return ToolResult::Error("error: the data dir is not available".to_string());
    };
    let mes: String = args
        .get("mes")
        .and_then(|m| m.as_str())
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| chrono::Local::now().format("%Y-%m").to_string());
    // 5.38: the page engine — the template and its data sources are
    // FILES (data/templates/relatorio_financeiro/); no HTML in code
    let mut params = BTreeMap::new();
    params.insert("mes".to_string(), mes.clone());
    // 6.2: the 'fin.report'/'fin.summary' sources resolve through the
    // financas PLUGIN (the financial domain). The closure calls the
    // plugin's fin_report_data / fin_summary tools
    let fin_source: Option<Box<crate::pages::FinSourceFn<'_>>> =
        env.and_then(|e| e.plugins).map(|plugins| {
            let f: Box<crate::pages::FinSourceFn<'_>> =
                Box::new(move |source: &str, p: &BTreeMap<String, String>, now: &str| -> anyhow::Result<J> {
                let reg = plugins.lock().unwrap_or_else(|x| x.into_inner());
                let lp = reg.find_plugin("financas")
                    .ok_or_else(|| anyhow::anyhow!("the financas plugin is not loaded"))?;
                let db_ffi = reg.db_ffi();
                let penv = crate::plugins::PluginEnv {
                    data_dir,
                    db: db_ffi.as_ref(),
                    log: &|s| log(s),
                    vault: None,
                };
                let tool = if source == "fin.report" { "fin_report_data" } else { "fin_summary" };
                let mut a = serde_json::Map::new();
                if let Some(m) = p.get("mes").filter(|m| !m.is_empty()) {
                    a.insert("mes".to_string(), json!(m));
                }
                if source == "fin.report" {
                    a.insert("now".to_string(), json!(now));
                }
                let res = lp.call(tool, &J::Object(a), &penv);
                match res {
                    crate::plugins::PluginResult::Material(t) | crate::plugins::PluginResult::Empty(t) => {
                        serde_json::from_str(&t).map_err(|e| anyhow::anyhow!("plugin parse: {e}"))
                    }
                    crate::plugins::PluginResult::Error(t) => Err(anyhow::anyhow!("{t}")),
                }
            });
            f
        });
        match crate::pages::render(data_dir, Some(db), "relatorio_financeiro", &params, fin_source.as_deref()) {
        Ok((html, ctx, _nonce)) => {
            let fin = &ctx["fin"];
            let aberto = fin["mes_aberto"].as_str().unwrap_or(&mes).to_string();
            // 5.18d: the ARTIFACT (reuse without regeneration)
            let dir = data_dir.join("relatorios");
            if std::fs::create_dir_all(&dir).is_ok() {
                if let Err(e) = std::fs::write(dir.join(format!("{mes}.html")), &html) {
                    log(&format!("fin: report {mes} not persisted ({e})"));
                }
            }
            // 5.18d: the CANVAS — a small pointer, never the HTML (the
            // web fetches the page); 5.29: the sheet the page opens on
            if let Some(env) = env {
                *env.artifact.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(json!({"tipo": "relatorio", "mes": aberto}));
            }
            let open = fin["meses"]
                .as_array()
                .and_then(|a| a.iter().find(|m| m["mes"].as_str() == Some(aberto.as_str())))
                .cloned()
                .unwrap_or_default();
            // 5.31: NEVER a url (the MEASURED fabrication): the page
            // appears in the canvas; the model only says which month
            ToolResult::Material(format!(
                "The report's page is open: the current sheet is {aberto} (the month {mes} was requested). It has a month selector, a credits tab, the plan vs real per category (each expands to its movements; the uncategorized ones are listed), and the transito section. \
The numbers came from the database: incomes {}, expenses {}, budget remaining {}, credits balance {}.\n\
Write no url, no file path, no address (the page appears in the canvas below your answer; the user cannot open machine addresses) — say ONLY which month is open and summarize.\n\
Respond in 1-2 sentences summarizing the month; the full tables are in the page — do not repeat every number.",
                open["receitas_eur"].as_str().unwrap_or("?"),
                open["despesas_eur"].as_str().unwrap_or("?"),
                open["orcamento"]["resta_eur"].as_str().unwrap_or("?"),
                fin["saldo_creditos_eur"].as_str().unwrap_or("?"),
            ))
        }
        Err(e) => ToolResult::Error(format!("error: {e:#}")),
    }
}

/// 5.38: the page_requirements tool — the page's instructions are
/// its FILE (data/templates/<tipo>/<tipo>.md), never code. A
/// requirement stored in the graph by older builds is the fallback
pub(super) fn tool_page_requirements(env: Option<&ToolEnv>, args: &J, log: &dyn Fn(&str)) -> ToolResult {
    let tipo = args
        .get("tipo")
        .and_then(|t| t.as_str())
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    if !crate::pages::valid_tipo(&tipo) {
        return ToolResult::Error("error: 'tipo' must be a page name (letters, digits, '_', '-')".to_string());
    }
    if let Some(md) = env
        .and_then(|e| e.data_dir)
        .and_then(|d| crate::pages::read_file(d, &tipo, "md"))
    {
        log(&format!("page_requirements: {tipo} (the md, {} chars)", md.len()));
        return ToolResult::Material(format!(
            "The instructions of the page '{tipo}' (data/templates/{tipo}/{tipo}.md):\n{md}"
        ));
    }
    match env.and_then(|e| e.graph).map(|g| g.requisito_for(&tipo)) {
        Some(Ok(Some(texto))) => {
            log(&format!("page_requirements: {tipo} (the graph, {} chars)", texto.len()));
            ToolResult::Material(format!(
                "The requirement for the page '{tipo}' (stored in the graph by an older build; the page's md file is the place for it now):\n{texto}"
            ))
        }
        Some(Err(e)) => ToolResult::Error(format!("error: {e}")),
        _ => ToolResult::Material(format!(
            "No instructions exist for the page '{tipo}'. Use your own judgment and the data; when the spec is settled, write it with page_set (file 'md')."
        )),
    }
}

/// 5.38: page_get — without 'tipo' the list of pages; with it, one
/// file in parts (the tool results are capped)
pub(super) fn tool_page_get(env: Option<&ToolEnv>, args: &J) -> ToolResult {
    let Some(data_dir) = env.and_then(|e| e.data_dir) else {
        return ToolResult::Error("error: the data dir is not available".to_string());
    };
    let (tipo, file) = page_args(args);
    if tipo.is_empty() {
        let list = crate::pages::list(data_dir);
        let schema = env
            .and_then(|e| e.db)
            .and_then(|db| crate::pages::schema(db).ok())
            .unwrap_or_default();
        return ToolResult::Material(format!(
            "The pages (data/templates/<tipo>/): {}. Read one with page_get {{tipo, file: html|md|toml}}.\n\
A page's toml: title = \"...\" and [[data]] entries with name, source (fin.report, fin.summary, fin.credits, fin.accounts, or sql) and, for sql, a `sql` field with ONE read-only statement (:name binds the page's parameter).\n\
The database (table(columns)) — use these exact names: {schema}",
            if list.is_empty() { "(none)".to_string() } else { list.join(", ") }
        ));
    }
    let file = if file.is_empty() { "md".to_string() } else { file };
    let Some(text) = crate::pages::read_file(data_dir, &tipo, &file) else {
        return ToolResult::Error(format!("error: no file {tipo}.{file}"));
    };
    let part = args.get("part").and_then(|p| p.as_u64()).unwrap_or(0) as usize;
    let (piece, parts) = crate::pages::chunk(&text, part, 3500);
    ToolResult::Material(format!(
        "{tipo}.{file} — part {} of {parts} ({} chars in total){}:\n{piece}",
        part.min(parts - 1) + 1,
        text.chars().count(),
        if parts > 1 { "; read the others with 'part' (0-based)" } else { "" }
    ))
}

/// 5.38: page_set / page_edit — write a page's file (validated; the
/// previous version is kept as .bak)
pub(super) fn tool_page_write(env: Option<&ToolEnv>, args: &J, log: &dyn Fn(&str), edit: bool) -> ToolResult {
    let Some(data_dir) = env.and_then(|e| e.data_dir) else {
        return ToolResult::Error("error: the data dir is not available".to_string());
    };
    let db = env.and_then(|e| e.db);
    let (tipo, file) = page_args(args);
    let s = |k: &str| args.get(k).and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let r = if edit {
        crate::pages::edit_file(data_dir, db, &tipo, &file, &s("old"), &s("new"))
    } else {
        crate::pages::write_file(data_dir, db, &tipo, &file, &s("content"))
    };
    match r {
        Ok(p) => {
            log(&format!("page: {tipo}.{file} written ({})", if edit { "edit" } else { "set" }));
            ToolResult::Material(format!(
                "Saved {} (validated; the previous version is {tipo}.{file}.bak). Show it with page_show.",
                p.display()
            ))
        }
        Err(e) => ToolResult::Error(format!("error: {e:#}")),
    }
}

/// 5.38: page_show — render the page (a check) and show it in the
/// chat's canvas (a pointer, never the HTML)
pub(super) fn tool_page_show(env: Option<&ToolEnv>, args: &J) -> ToolResult {
    let Some(env) = env else {
        return ToolResult::Error("error: the daemon's environment is not available".to_string());
    };
    let Some(data_dir) = env.data_dir else {
        return ToolResult::Error("error: the data dir is not available".to_string());
    };
    let (tipo, _) = page_args(args);
    let params: BTreeMap<String, String> = args
        .get("params")
        .and_then(|p| p.as_object())
        .map(|o| {
            o.iter()
                .map(|(k, v)| (k.clone(), v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())))
                .collect()
        })
        .unwrap_or_default();
    // 6.2: the fin.report/fin.summary sources resolve through the plugin
    let fin_source: Option<Box<crate::pages::FinSourceFn<'_>>> =
        env.plugins.map(|plugins| {
            let f: Box<crate::pages::FinSourceFn<'_>> =
                Box::new(move |source: &str, p: &BTreeMap<String, String>, now: &str| -> anyhow::Result<J> {
                let reg = plugins.lock().unwrap_or_else(|x| x.into_inner());
                let lp = reg.find_plugin("financas")
                    .ok_or_else(|| anyhow::anyhow!("the financas plugin is not loaded"))?;
                let db_ffi = reg.db_ffi();
                let penv = crate::plugins::PluginEnv {
                    data_dir,
                    db: db_ffi.as_ref(),
                    log: &|_| {},
                    vault: None,
                };
                let tool = if source == "fin.report" { "fin_report_data" } else { "fin_summary" };
                let mut a = serde_json::Map::new();
                if let Some(m) = p.get("mes").filter(|m| !m.is_empty()) {
                    a.insert("mes".to_string(), json!(m));
                }
                if source == "fin.report" {
                    a.insert("now".to_string(), json!(now));
                }
                let res = lp.call(tool, &J::Object(a), &penv);
                match res {
                    crate::plugins::PluginResult::Material(t) | crate::plugins::PluginResult::Empty(t) => {
                        serde_json::from_str(&t).map_err(|e| anyhow::anyhow!("plugin parse: {e}"))
                    }
                    crate::plugins::PluginResult::Error(t) => Err(anyhow::anyhow!("{t}")),
                }
            });
            f
        });
        match crate::pages::render(data_dir, env.db, &tipo, &params, fin_source.as_deref()) {
        Ok((html, _, _nonce)) => {
            let query = params
                .iter()
                .map(|(k, v)| format!("{}={}", url_encode(k), url_encode(v)))
                .collect::<Vec<_>>()
                .join("&");
            *env.artifact.lock().unwrap_or_else(|e| e.into_inner()) =
                Some(json!({"tipo": "pagina", "pagina": tipo, "query": query}));
            // MEASURED: told only "rendered", the model described the
            // page from imagination (two accounts with invented names;
            // the page had three). It gets the page's real text
            ToolResult::Material(format!(
                "The page '{tipo}' rendered and is shown in the canvas below your answer. Write no url or path. \
Its visible text (describe ONLY what is here; never add or rename items):\n{}",
                crate::pages::text_of(&html, 3000)
            ))
        }
        Err(e) => ToolResult::Error(format!("error: {e:#}")),
    }
}

/// 6.4: the fin_sync tool's DOOR — the CODE (the link + the sync:
/// the Enable Banking PSD2) lives in the financas PLUGIN (the
/// financial domain). The core only keeps the GUARD (the one-sync-
/// at-a-time, shared with the scheduler) and forwards to the
/// plugin's fin_sync tool
pub(super) fn tool_fin_sync(env: Option<&ToolEnv>, args: &J, log: &dyn Fn(&str)) -> ToolResult {
    let Some(e) = env else {
        return ToolResult::Error(
            "error: the bank's sync needs the daemon's environment (it runs only in the daemon)".to_string(),
        );
    };
    let Some(guard) = e.eb_guard else {
        return ToolResult::Error(
            "error: the bank's guard is not available (it runs only in the daemon)".to_string(),
        );
    };
    // one sync at a time (the scheduler shares the guard)
    let Ok(_held) = guard.try_lock() else {
        return ToolResult::Error(
            "error: another sync is in progress (the scheduler; wait a minute and call fin_sync again)".to_string(),
        );
    };
    let Some(plugins) = e.plugins else {
        return ToolResult::Error(
            "error: the plugins' registry is not available".to_string(),
        );
    };
    let reg = plugins.lock().unwrap_or_else(|x| x.into_inner());
    let Some(lp) = reg.find("fin_sync") else {
        return ToolResult::Error(
            "error: the financas plugin is not loaded (fin_sync)".to_string(),
        );
    };
    let db_ffi = reg.db_ffi();
    let penv = crate::plugins::PluginEnv {
        data_dir: e.data_dir.unwrap_or_else(|| std::path::Path::new(".")),
        db: db_ffi.as_ref(),
        log,
        vault: None,
    };
    let res = lp.call("fin_sync", args, &penv);
    match res {
        crate::plugins::PluginResult::Material(t) => {
            let v: J = serde_json::from_str(&t).unwrap_or_else(|_| json!({}));
            if v["estado"].as_str() == Some("sincronizado") {
                log(&format!(
                    "fin: bank sync {} new, {} duplicates, {} without category",
                    v["novas_total"].as_u64().unwrap_or(0),
                    v["duplicadas_total"].as_u64().unwrap_or(0),
                    v["sem_categoria_total"].as_u64().unwrap_or(0)
                ));
            }
            ToolResult::Material(t)
        }
        crate::plugins::PluginResult::Empty(t) => ToolResult::Empty(t),
        crate::plugins::PluginResult::Error(t) => ToolResult::Error(t),
    }
}

/// 5.17.7 (the user's request — MEASURED the gap: the mail server's
/// tools return only the attachment's METADATA, name + MIME, no
/// byte stream; the model measured it and said "I cannot download").
/// The house closes it with DETERMINISTIC code: the Gmail REST API
/// with the SAME OAuth the mail server uses (the config's refresh
/// token, client id, client secret — re-read on every call through
/// the server's own bearer: nothing duplicated, nothing hardcoded).
/// The message is fetched with format=full; every part with an
/// attachmentId is decoded (base64) and written to the data dir's
/// attachments/. The result is the file's PATH: the model reads it
/// with read_pdf (its eyes on the document)
pub(super) fn tool_mail_download(
    mcp: Option<&mcp::McpRegistry>,
    env: Option<&ToolEnv>,
    args: &J,
    log: &dyn Fn(&str),
) -> ToolResult {
    let Some(data_dir) = env.and_then(|e| e.data_dir) else {
        return ToolResult::Error(
            "error: the data dir is not available (the tool runs only in the daemon's ask)".to_string(),
        );
    };
    let Some(reg) = mcp else {
        return ToolResult::Error(
            "error: the mcp registry is not available (the tool runs only in the daemon's ask)"
                .to_string(),
        );
    };
    // the server: the word the user gave it in the config (the
    // name or an alias; the default is the word this house uses
    // for the mail — the tool's own vocabulary, like the bank's
    // door knows its bank)
    let word = args
        .get("servidor")
        .and_then(|s| s.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("gmail");
    let Some(srv) = reg.find_server(word) else {
        return ToolResult::Error(format!(
            "error: o servidor de email '{word}' nao esta ativo (verifica o estado dos mcp no log)"
        ));
    };
    let bearer = match srv.bearer_token() {
        Ok(Some(b)) => b,
        Ok(None) => {
            return ToolResult::Error(format!(
                "error: o servidor '{word}' nao tem bearer (oauth nao configurado)"
            ))
        }
        Err(e) => return ToolResult::Error(format!("error: {e}")),
    };
    let Ok(client) = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()
    else {
        return ToolResult::Error("error: http client".to_string());
    };
    let api = "https://gmail.googleapis.com/gmail/v1/users/me";
    // the message: the direct id, or the THREAD's first message
    // (the one that opened it)
    let mid: String = match args
        .get("messageId")
        .and_then(|s| s.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(m) => m.to_string(),
        None => match args
            .get("threadId")
            .and_then(|s| s.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(t) => {
                let v = match get_json(&client, &bearer, &format!("{api}/threads/{t}")) {
                    Ok(v) => v,
                    Err(e) => return mail_api_error(&e),
                };
                match v["messages"]
                    .as_array()
                    .and_then(|a| a.first())
                    .and_then(|m| m["id"].as_str())
                    .map(|s| s.to_string())
                {
                    Some(m2) => m2,
                    None => {
                        return ToolResult::Error(
                            format!("error: a thread '{t}' nao tem mensagens")
                        )
                    }
                }
            }
            None => {
                return ToolResult::Error(
                    "error: missing 'messageId' or 'threadId' argument".to_string(),
                )
            }
        },
    };
    // the message in FULL (the payload's tree has the attachmentIds;
    // the default format does not)
    let msg = match get_json(
        &client,
        &bearer,
        &format!("{api}/messages/{mid}?format=full"),
    ) {
        Ok(v) => v,
        Err(e) => return mail_api_error(&e),
    };
    let atts = walk_attachments(&msg["payload"]);
    if atts.is_empty() {
        return ToolResult::Empty(format!(
            "a mensagem {mid} nao tem anexos (a api nao devolveu nenhum attachmentId)"
        ));
    }
    let dir = data_dir.join("attachments");
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return ToolResult::Error(format!("error: criar a pasta attachments: {e}"));
    }
    use base64::Engine as _;
    let mut out: Vec<J> = Vec::new();
    for (i, (nome, aid)) in atts.iter().take(MAIL_ATTACH_MAX_FILES).enumerate() {
        let v = match get_json(
            &client,
            &bearer,
            &format!("{api}/messages/{mid}/attachments/{aid}"),
        ) {
            Ok(v) => v,
            Err(e) => {
                // the API-not-enabled case is a project-level fact:
                // retrying the next attachment would just repeat it
                if e.contains("has not been used in project")
                    || e.contains("accessNotConfigured")
                {
                    return mail_api_error(&e);
                }
                log(&format!("mail_download: anexo '{nome}': {e}"));
                out.push(json!({"nome": nome, "erro": "falha no download (ver o log)"}));
                continue;
            }
        };
        let b64 = v["data"].as_str().unwrap_or("");
        let bytes = match base64::engine::general_purpose::STANDARD.decode(b64) {
            Ok(b) => b,
            Err(e) => {
                log(&format!("mail_download: base64 de '{nome}': {e}"));
                out.push(json!({"nome": nome, "erro": "conteudo corrompido (base64)"}));
                continue;
            }
        };
        if bytes.len() > MAIL_ATTACH_MAX_BYTES {
            out.push(json!({
                "nome": nome,
                "erro": format!("acima do limite ({MAIL_ATTACH_MAX_BYTES} bytes)")
            }));
            continue;
        }
        let file = safe_attach_name(nome, i);
        let path = dir.join(&file);
        match std::fs::write(&path, &bytes) {
            Ok(()) => out.push(json!({
                "nome": nome,
                "caminho": path.to_string_lossy().to_string(),
                "bytes": bytes.len(),
            })),
            Err(e) => {
                log(&format!("mail_download: escrever '{file}': {e}"));
                out.push(json!({"nome": nome, "erro": e.to_string()}));
            }
        }
    }
    let ok = out.iter().filter(|f| f.get("caminho").is_some()).count();
    if ok == 0 {
        return ToolResult::Error(format!(
            "error: nenhum anexo da mensagem {mid} foi descarregado (o detalhe esta no log)"
        ));
    }
    log(&format!("mail_download: {ok} file(s) of {mid} in {}", dir.display()));
    ToolResult::Material(json!({"messageId": mid, "ficheiros": out}).to_string())
}

/// 5.16n: the TOOL TRUTH section — the function list and the
/// connected servers are the ONLY source of truth about what
/// exists. Generic on purpose (no name outside the live data).
/// MEASURED failures it guards: the model claimed a CONNECTED
/// tool was "not available in this session" (the server's
/// section was absent from the prompt because the question did
/// not mention the server — now the list is permanent),
/// invented a tool name that does not exist, and (the 5.16n(7)
/// re-measurement) answered that a memory RECORDING tool "is
/// not available in this session" when the function list had it
/// — so it declined to record, claiming the capability was
/// missing, and (the 5.16n(8) re-measurement) announced it had
/// SAVED something without ever calling the tool in that round
/// (a silent promise the user would believe — the claim was
/// never made). And (the 5.16n(9) re-measurement, the user's
/// live TUI after heavy MCP use) it AGAIN claimed a memory
/// RECORDING built-in was "not available in this session" —
/// the root cause found in code: only the MCP servers were
/// named in the prompt text, the built-ins lived only in the
/// structured tools field, so the model lost track of them in a
/// large context. The fix: list the built-in function names
/// (from the live function definitions) EXPLICITLY here, next to
/// the MCP servers
pub(super) fn tool_truth_section(
    builtin: &[String],
    servers: &[(String, Vec<String>)],
) -> String {
    let mut s = String::from(
        "\n\nTOOL TRUTH (a mechanical rule, not a suggestion): \
the tools you have are EXACTLY the function list of this \
conversation. NEVER claim a tool is missing, unavailable, \
'not in my list' or 'not in this session': the list is \
authoritative and identical on every round, and the ONLY way a \
tool is unavailable is a REAL error returned by a call to it \
— a claim of unavailability without such an error is a lie, \
not a fact. When the user asks you to DO something (record, \
search, read, write, fetch, ...), CHECK the function list \
FIRST: if a tool covers the capability, CALL it — do not \
answer that you cannot. And never announce an action you did \
not perform: if your answer says you saved, recorded, stored \
or noted something, you MUST have called the tool that does \
it in this same round — if you did not call it, say plainly \
that you have not saved it yet. Never invent a tool name: if \
the list does not cover the capability, say the capability is \
not covered and stop there. Report ONLY what the tool results \
actually said: a successful call is reported as success, a \
failed one as failure — never hide a failed call behind \
another explanation, never drop a result, never mix the \
results of different calls.\n",
    );
    // the BUILT-IN functions (the internal tools, not MCP) are listed
    // EXPLICITLY: the measured lie (the 5.16n(9) re-measurement in the
    // user's live TUI) was the model claiming a built-in (a memory
    // RECORDING tool) was "not available in this session" while it was
    // in the function list — the root cause: only the MCP servers were
    // named in the prompt text, the built-ins lived only in the
    // structured tools field, so in a large context the model lost
    // track of them. The names come from the LIVE data (the function
    // definitions), never from the code
    if !builtin.is_empty() {
        s.push_str(
            "YOUR BUILT-IN FUNCTIONS (internal, always available, on \
every round — they are real, CALL them):\n",
        );
        s.push_str(&format!("- {}\n", builtin.join(", ")));
    }
    if !servers.is_empty() {
        s.push_str(
            "CONNECTED EXTERNAL SYSTEMS (live right now, on every round):\n",
        );
        for (name, tools) in servers {
            s.push_str(&format!(
                "- '{name}' (MCP server): example tools: {}\n",
                tools
                    .iter()
                    .take(8)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    s
}

/// 5.42: the deep code index tool — the model indexes the
/// project's source code as structured nodes in the graph.
/// The index is incremental (only changed files are re-parsed).
pub(super) fn tool_code_index(
    graph: &Graph,
    env: Option<&ToolEnv>,
    args: &J,
    log: &dyn Fn(&str),
) -> ToolResult {
    let Some(env) = env else {
        return ToolResult::Error(
            "error: the code index needs the daemon's context (the CWD + the data dir)".to_string(),
        );
    };
    let project_root = args
        .get("path")
        .and_then(|p| p.as_str())
        .map(|s| {
            let p = std::path::PathBuf::from(s);
            if p.is_absolute() {
                p
            } else {
                env.cwd.join(p)
            }
        })
        .unwrap_or_else(|| env.cwd.clone());
    let Some(data_dir) = env.data_dir else {
        return ToolResult::Error(
            "error: the data dir is not available (the tool runs only in the daemon's ask)".to_string(),
        );
    };
    let index_path = data_dir.join("code_index.json");
    log(&format!("code_index: indexing {}", project_root.display()));
    match crate::code_index::run(graph, &project_root, &index_path, 500) {
        Ok(r) => {
            log(&format!(
                "code_index: {} files ({} changed), {} funcs, {} edges",
                r.files_indexed, r.files_changed, r.funcs_indexed, r.edges_created
            ));
            ToolResult::Material(format!(
                "Code index complete: {} file(s) indexed ({} changed), {} function(s), {} edge(s). \
The functions are now navigable in the knowledge graph (kind=code_func, edges CALLS/CONTAINS). \
Respond in 1 sentence confirming the index.",
                r.files_indexed, r.files_changed, r.funcs_indexed, r.edges_created
            ))
        }
        Err(e) => ToolResult::Error(format!("error: code index failed: {e}")),
    }
}

/// 5.53: the daemon's SELF-UPDATE — the user's "I only want to use the
/// nous to improve the nous" (the last step of the auto-improvement).
/// The tool rebuilds the daemon from the SOURCE, deploys it with a
/// BACKUP of the running binary, and — if the new daemon does not come
/// up healthy — ROLLS BACK to the backup automatically. The house never
/// ends dead.
///
/// The design (why this shape):
/// - the BUILD runs `cargo build --release` in the source dir (the same
///   the developer does). It goes through the SAME shell authorization
///   as the `run` tool: the user must approve a `cargo` outside the
///   allowlist (s / sessao / sempre). No channel (a non-interactive
///   path) = the tool refuses: a self-update is never silent
/// - the source dir is the one that produced the running binary: the
///   installed exe lives in %LOCALAPPDATA%\Programs\nous, but the
///   SOURCE (with Cargo.toml) is elsewhere. The tool reads the source
///   dir from the config's [self_update] src (never hardcoded; a dev
///   machine sets it, a machine without a source dir gets a clean error)
/// - the BACKUP is the running nous.exe (the `exe` field of the ToolEnv),
///   copied to <data>/nous.exe.backup BEFORE the new one is written. The
///   restore copies it back and re-launches
/// - the RE-LAUNCH is a detached child (`nous.exe daemon`) from the
///   install dir (the deploy script's proven pattern: the CWD must be
///   the install dir, not the source tree — the dev config.toml has no
///   [mcp], MEASURED 2026-12-09). The old process exits after spawning
/// - the PROBE is /health for up to N seconds. If it never answers, the
///   restore runs (copy the backup back + re-launch) and the tool
///   reports the rollback
///
/// What the tool CANNOT do (honest limits): it rebuilds the daemon from
/// the CURRENT source. If the user wants a NEW capability, they (or the
/// nous, with file tools) edit the source FIRST, and then this tool
/// rebuilds + deploys it. It does not invent code — it ships it
pub(super) fn tool_self_update(env: Option<&ToolEnv>, _args: &J, log: &dyn Fn(&str)) -> ToolResult {
    let Some(env) = env else {
        return ToolResult::Error(
            "error: the self-update needs the daemon's environment (it runs only in the daemon)".to_string(),
        );
    };
    let Some(exe) = env.exe else {
        return ToolResult::Error(
            "error: the daemon's own executable is unknown (the self-update cannot back it up)".to_string(),
        );
    };
    let Some(data_dir) = env.data_dir else {
        return ToolResult::Error(
            "error: the data dir is not available (the self-update cannot write the backup)".to_string(),
        );
    };
    // the source dir: the config's [self_update] src (the only place
    // the path may live; never hardcoded). Absent = a clean error that
    // tells the user how to set it
    let Some(cfg) = env.self_update_cfg else {
        return ToolResult::Error(
            "error: the self-update is not configured (set [self_update] src in the config to the \
source dir that builds nous)".to_string(),
        );
    };
    let src_dir = cfg.src.trim();
    if src_dir.is_empty() {
        return ToolResult::Error(
            "error: [self_update] src is empty (point it at the source dir that builds nous)".to_string(),
        );
    }
    let src_path = std::path::Path::new(src_dir);
    if !src_path.join("Cargo.toml").exists() {
        return ToolResult::Error(format!(
            "error: no Cargo.toml in the self-update source dir: {}",
            src_path.display()
        ));
    }
    // the build: `cargo build --release` in the source dir.
    // 5.60: self_update ALWAYS asks the user, independent of the
    // shell's allowlist. The pre-5.60 path ran the build through
    // shell_decision — but `cargo` is in the allowlist (the user's
    // A/B 5.55), so the decision was ALWAYS Run and the ask never
    // fired. That is the prompt-injection RCE door: a malicious
    // doc/webpage steers the model to edit the source and call
    // self_update, which builds + auto-deploys code that SURVIVES
    // every restart. Now: an explicit ask, every time. Only "s"
    // counts — the scopes (sessao/projeto/global) are refused,
    // because an "always" self_update would re-open the exact door
    // this closes
    let cmd = "cargo build --release";
    match (env.auth, env.sink.as_deref()) {
            (Some(auth), Some(sink)) => {
                log(&format!("self_update: {cmd} — asking the user (always, even with cargo allowlisted)"));
                // 5.77: the self-explanatory ask (empty resumo)
                let resp = auth.ask(cmd, &[], "", "", Some(sink));
                match resp.as_str() {
                    "s" | "sim" | "y" => {
                        log("self_update: the user authorized this build");
                    }
                    _ => {
                        log("self_update: the user did not authorize the build — aborted");
                        return ToolResult::Error(
                            "the user did not authorize the build. The self-update is aborted \
(none was changed)".to_string(),
                        );
                    }
                }
            }
            _ => {
                log("self_update: no channel to ask the user — aborted (fail-closed)");
                return ToolResult::Error(
                    "self_update always needs the user's explicit authorization and there is no \
way to ask (no interactive client). The self-update is aborted (nothing was changed)".to_string(),
                );
            }
    }
    // the build. 5.71b: a release build is slow AND silent (rustc
    // prints little): the limits are its OWN (stall 15 min, cap 2 h)
    // — the partial output comes back so the user sees where it stopped
    log(&format!("self_update: building in {}", src_path.display()));
    let build_t = run_shell_t(
        cmd,
        src_dir,
        Some(SELF_UPDATE_BUILD_STALL_SECS),
        Some(SELF_UPDATE_BUILD_CAP_SECS),
        env.cancel.as_ref(),
        env.cmd_now.cloned(),
        Some(log),
    );
    let build = match build_t {
        Ok(o) if o.kill == super::KillHow::Stalled => {
            let out = format_output(&o.std_output());
            log(&format!(
                "self_update: build STALLED after {}s of silence (killed the tree)",
                SELF_UPDATE_BUILD_STALL_SECS
            ));
            return ToolResult::Error(format!(
                "the build went silent for {}s and the daemon killed its process tree. The running daemon is untouched. Check the machine's load (a stuck cargo/rustc process, a full disk, the OOM killer) and retry.\n{}",
                SELF_UPDATE_BUILD_STALL_SECS,
                out
            ));
        }
        Ok(o) if o.kill == super::KillHow::Cap => {
            let out = format_output(&o.std_output());
            log(&format!(
                "self_update: build CAP after {}s (killed the tree)",
                SELF_UPDATE_BUILD_CAP_SECS
            ));
            return ToolResult::Error(format!(
                "the build ran {}s and the daemon killed its process tree. The running daemon is untouched. A normal build of this codebase is far shorter: check the machine's load and retry.\n{}",
                SELF_UPDATE_BUILD_CAP_SECS,
                out
            ));
        }
        Ok(o) if o.status.success() => {
            log("self_update: build ok");
            format_output(&o.std_output())
        }
        Ok(o) => {
            let out = format_output(&o.std_output());
            let code = o.status.code().unwrap_or(-1);
            log(&format!("self_update: build FAILED (exit {code})"));
            return ToolResult::Error(format!(
                "the build failed (exit {code}); the running daemon is untouched.\n{out}"
            ));
        }
        Err(e) => {
            return ToolResult::Error(format!(
                "the build could not be run: {e}; the running daemon is untouched"
            ));
        }
    };
    // the new binary: the source's target/release/nous.exe
    let new_exe = src_path.join("target").join("release").join("nous.exe");
    if !new_exe.exists() {
        return ToolResult::Error(format!(
            "the build finished but the binary is missing: {}; the running daemon is untouched",
            new_exe.display()
        ));
    }
    // the BACKUP of the running binary (the rollback's source). It is
    // taken BEFORE the new one is written, so a failure mid-deploy still
    // has the last-known-good to restore
    let install_dir = exe.parent().unwrap_or_else(|| Path::new("."));
    let backup = data_dir.join("nous.exe.backup");
    if let Err(e) = std::fs::copy(exe, &backup) {
        return ToolResult::Error(format!(
            "could not back up the running binary to {}: {e}; the running daemon is untouched",
            backup.display()
        ));
    }
    log(&format!("self_update: backup at {}", backup.display()));
    // write the new binary over the running one (Windows allows copying
    // over an in-use exe; the old process keeps the old image in memory)
    if let Err(e) = std::fs::copy(&new_exe, exe) {
        // the write failed: restore the backup and keep running
        let _ = std::fs::copy(&backup, exe);
        return ToolResult::Error(format!(
            "could not replace the running binary: {e}; the previous binary was restored \
and the daemon keeps running"
        ));
    }
    log(&format!("self_update: new binary in place at {}", exe.display()));
    // spawn the new daemon (detached, from the INSTALL dir — the deploy
    // script's proven pattern; the CWD must be the install dir, not the
    // source tree, or the dev config.toml wins and the MCPs disappear)
    let spawn = spawn_detached_daemon(exe, install_dir, log);
    match spawn {
        Ok(pid) => {
            log(&format!("self_update: new daemon spawned (pid {pid}); probing /health"));
        }
        Err(e) => {
            // the spawn failed: restore the backup (the old daemon is
            // still the one that was running; but we already overwrote
            // the exe, so the restore puts the known-good image back)
            let _ = std::fs::copy(&backup, exe);
            return ToolResult::Error(format!(
                "could not spawn the new daemon: {e}; the previous binary was restored. \
Re-launch the daemon (it was the one that was running)"
            ));
        }
    }
    // the PROBE: /health for up to the window. The new daemon must come
    // up healthy; if it never does, the ROLLBACK runs (restore the backup
    // + re-launch). The probe is the public /health (no token, the
    // house's own liveness signal)
    let port = env.api_port; // the [api] port (the /health's)
    let healthy = probe_health(port, SELF_UPDATE_HEALTH_WINDOW_SECS, log);
    if healthy {
        log("self_update: new daemon is healthy");
        return ToolResult::Material(format!(
            "Self-update complete: the daemon was rebuilt and is running the new version \
(health ok). A backup of the previous binary is at {} in case a rollback is ever needed. \
The source's last build output:\n{}",
            backup.display(),
            tools::truncate_result(&build)
        ));
    }
    // the ROLLBACK: the new daemon did not come up healthy. Restore the
    // backup + re-launch, so the house is never left dead
    log(&format!(
        "self_update: the new daemon is NOT healthy after {SELF_UPDATE_HEALTH_WINDOW_SECS}s — ROLLING BACK"
    ));
    let _ = std::fs::copy(&backup, exe);
    let respawn = spawn_detached_daemon(exe, install_dir, log);
    match respawn {
        Ok(pid) => {
            log(&format!("self_update: rollback — previous binary restored, daemon re-spawned (pid {pid})"));
            ToolResult::Material(format!(
                "The self-update FAILED: the new build did not come up healthy, so the \
PREVIOUS binary was restored and the daemon is running it again (pid {pid}). The build's \
output (to fix the cause):\n{}",
                tools::truncate_result(&build)
            ))
        }
        Err(e) => {
            log(&format!("self_update: rollback re-spawn failed: {e}"));
            ToolResult::Error(format!(
                "the self-update failed AND the automatic rollback could not re-launch the \
daemon ({e}). The previous binary was restored to the disk; the daemon needs a manual \
re-launch (nous.exe daemon). The build's output:\n{}",
                tools::truncate_result(&build)
            ))
        }
    }
}

/// 5.53 + 5.71b: the self-update's build limits (a release build is
/// slow AND silent — rustc prints little: the stall is generous, and
/// the cap is the backstop. The partial output comes back so the
/// user sees where it stopped)
const SELF_UPDATE_BUILD_STALL_SECS: u64 = 900;
const SELF_UPDATE_BUILD_CAP_SECS: u64 = 2 * 3600;
/// 5.53: how long to wait for the new daemon's /health before rolling
/// back (a cold start opens the graph + the vault + the tunnel; generous)
const SELF_UPDATE_HEALTH_WINDOW_SECS: u64 = 90;

/// 5.53: probe /health until it answers or the window is up. The probe
/// is the public /health (no token): the question is only "is a daemon
/// listening", the same the install's duplicate-guard asks
fn probe_health(port: u16, window_secs: u64, log: &dyn Fn(&str)) -> bool {
    let url = format!("http://127.0.0.1:{port}/health");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(window_secs);
    loop {
        if reqwest::blocking::get(&url)
            .and_then(|r| r.error_for_status())
            .is_ok()
        {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            log(&format!("self_update: /health never answered in {window_secs}s"));
            return false;
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
}

/// 5.53: launch a NEW daemon (detached, from the install dir). The
/// deploy script's proven pattern: the CWD must be the install dir
/// (the source tree's dev config.toml has no [mcp], MEASURED 2026-12-09),
/// and the process is detached so it outlives the calling daemon
fn spawn_detached_daemon(
    exe: &Path,
    install_dir: &Path,
    log: &dyn Fn(&str),
) -> std::io::Result<u32> {
    let mut c = std::process::Command::new(exe);
    c.arg("daemon");
    c.current_dir(install_dir);
    c.stdin(std::process::Stdio::null());
    c.stdout(std::process::Stdio::null());
    c.stderr(std::process::Stdio::null());
    // cross-platform detach: Windows uses the creation flags; the
    // other platforms have no detached flag in std (the daemon is
    // re-spawned from a short-lived tool call, so the child outlives
    // the tool but not the daemon — the self_update's rollback keeps
    // the house alive; a full daemonize on Unix is a follow-up)
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED: u32 = 0x00000008;
        const NEWGROUP: u32 = 0x00000200;
        c.creation_flags(DETACHED | NEWGROUP);
    }
    let child = c.spawn()?;
    let pid = child.id();
    log(&format!("self_update: spawned a daemon child (pid {pid})"));
    // detach it (the caller must not wait on it)
    drop(child);
    Ok(pid)
}
