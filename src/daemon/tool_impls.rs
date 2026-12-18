//! The builtin tools' implementations (the `exec_tool` dispatch in
//! daemon.rs calls them). Moved out of daemon.rs unchanged; they use
//! the daemon's private helpers through `super::*`.
use super::*;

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
    pub llm: &'a Llm,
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
    let ToolLoopParams { llm, secrets, graph, entities, embed, embed_cache, mcp, plugins, db, tool_env, rid, messages, tools_defs, log } = p;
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
        let out = llm
            .chat_tools("answer", rid, &messages, tools_defs)
            .map_err(|e| e.to_string())?;
        if out.tool_calls.is_empty() {
            if out.text.trim().is_empty() && used == 0 {
                // 10d: the same policy as the no-tools path —
                // empty -> retry 1x; empty again -> the caller does the
                // deterministic abstention
                log(&format!("{rid}: tools: empty response from the kernel - retry 1x"));
                let rid2 = format!("{rid}-r1");
                let o2 = llm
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
            return Ok((forced_final_answer(llm, rid, &mut messages, log), tools_ok));
        }
        last_calls = Some(signature);
        used += 1;
        if used > tools::MAX_TOOL_ROUNDS {
            log(&format!(
                "{rid}: tools: cap of {} rounds reached - \
force final answer with the material already obtained",
                tools::MAX_TOOL_ROUNDS
            ));
            return Ok((forced_final_answer(llm, rid, &mut messages, log), tools_ok));
        }
        // the assistant message comes back WITH the calls (the format
        // that the continuation expects in Ollama)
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
                mcp, plugins, db, graph, entities, embed, embed_cache, env: tool_env,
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
    let offset = args.get("offset").and_then(|o| o.as_u64()).unwrap_or(1).max(1) as usize;
    let limit = args.get("limit").and_then(|o| o.as_u64()).unwrap_or(0) as usize;
    match crate::fstools::read_file(&env.cwd, &path, offset, limit) {
        Ok(t) => ToolResult::Material(t),
        Err(e) => ToolResult::Error(format!("error: {e}")),
    }
}

/// 5.10 (A2): write — creates/rewrites the file
pub(super) fn tool_file_write(env: Option<&ToolEnv>, args: &J) -> ToolResult {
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
    let new_file = std::fs::metadata(crate::fstools::resolve_path(
        &env.cwd,
        &path,
    ))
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
pub(super) fn tool_file_edit(env: Option<&ToolEnv>, args: &J) -> ToolResult {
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
        // needs authorization: only possible with a channel (stream).
        // No channel (non-interactive path) = fail-soft: does not run
        match (env.auth, env.sink.as_deref()) {
            (Some(auth), Some(sink)) => {
                log(&format!("shell: {cmd} outside the allowlist — asking the user"));
                let resp = auth.ask(&cmd, Some(sink));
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
    // execute (bounded timeout; the output goes truncated in the middle;
    // the user's Esc kills the child mid-way — 5.11 S5)
    match run_shell_t(
        &cmd,
        &env.cwd.to_string_lossy(),
        Some(SHELL_TIMEOUT_SECS),
        env.cancel.as_ref(),
    ) {
        Ok(o) => {
            let output = format_output(&o);
            let exit = o.status.code().unwrap_or(-1);
            log(&format!(
                "shell: executed {cmd} (exit {exit}, {} chars)",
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
    let (todos, key, sink) = match env {
        Some(e) => match (e.todos, e.todo_key.clone(), e.sink.clone()) {
            (Some(t), Some(k), s) => (t, k, s),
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
    let done = tasks
        .iter()
        .filter(|t| t.state == "done")
        .count();
    log(&format!(
        "plan {}: {} task(s) ({}/{} done) in {key}",
        if cleared { "cleared" } else { "updated" },
        tasks.len(),
        done,
        tasks.len()
    ));
    // the TUI's event (the fixed block) — the sink only exists in chat with
    // stream; without it the plan stays stored and in the next
    // ask's prompt
    if let Some(s) = &sink {
        let ev: Vec<J> = tasks
            .iter()
            .map(|t| json!({"text": t.text, "state": t.state}))
            .collect();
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
        .chars()
        .take(60)
        .collect()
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
    let mut s = store.lock().unwrap_or_else(|e| e.into_inner());
    let t = s.add(texto, freq);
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
    q.lock()
        .unwrap()
        .push(crate::tasks::Alert { ts: now_ts(), texto: msg.to_string() });
    log(&format!(
        "notify: alert enqueued: '{}'",
        msg.chars().take(120).collect::<String>()
    ));
    ToolResult::Material(
        "The alert was sent to the user (the TUI's panel, or a page in the browser if the TUI is closed). Finish with 1 short sentence; do not repeat the alert's text at length."
            .to_string(),
    )
}

/// 5.17: the read_pdf tool — the model's eyes on any PDF (the
/// statements, the contracts). The result is capped (the prompt is
/// not a dump): for the IMPORT use fin_ingest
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
    match crate::pdf::extract_text(&p) {
        Ok(t) if t.trim().is_empty() => {
            ToolResult::Empty("(the pdf returned no text)".to_string())
        }
        Ok(t) => {
            let cap = tools::READ_PDF_CAP;
            let (t, cut) = if t.len() > cap {
                (t.chars().take(cap).collect::<String>(), true)
            } else {
                (t, false)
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
        Err(e) => ToolResult::Error(format!("error: {e}")),
    }
}

/// 5.17: the fin_ingest tool — imports a statement's PDF (the
/// code's parse + the idempotent insert + the learned rules). The
/// result says what arrived and what is still WITHOUT a category
/// (the model's part: fin_set_category + fin_rule_add)
pub(super) fn tool_fin_ingest(env: Option<&ToolEnv>, args: &J, log: &dyn Fn(&str)) -> ToolResult {
    let Some(db) = fin_db(env) else {
        return ToolResult::Error(
            "error: the financial database is not available (the daemon's nous.db did not open)".to_string(),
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
    let tipo = args
        .get("tipo")
        .and_then(|t| t.as_str())
        .unwrap_or("");
    if path.is_empty() || conta.is_empty() {
        return ToolResult::Error(
            "error: missing 'caminho' (the .pdf) or 'conta' (the account's name)".to_string(),
        );
    }
    let p = PathBuf::from(path);
    let p = if p.is_absolute() {
        p
    } else {
        env.map(|e| e.cwd.join(&p)).unwrap_or(p)
    };
    let iban = args
        .get("iban")
        .and_then(|i| i.as_str())
        .map(str::trim)
        .filter(|i| !i.is_empty())
        .map(str::to_string);
    match crate::fin::ingest(db, &p, conta, tipo, iban.as_deref()) {
        Ok(v) => {
            log(&format!(
                "fin: ingest {}: {} new, {} duplicates, {} without category",
                p.display(),
                v["novas"].as_u64().unwrap_or(0),
                v["duplicadas"].as_u64().unwrap_or(0),
                v["sem_categoria_total"].as_u64().unwrap_or(0)
            ));
            ToolResult::Material(v.to_string())
        }
        Err(e) => ToolResult::Error(format!("error: {e}")),
    }
}

/// 5.17: the fin_add tool — one line by hand (the model's fallback
/// for a line the parse did not see)
pub(super) fn tool_fin_add(env: Option<&ToolEnv>, args: &J, _log: &dyn Fn(&str)) -> ToolResult {
    let Some(db) = fin_db(env) else {
        return ToolResult::Error(
            "error: the financial database is not available (the daemon's nous.db did not open)".to_string(),
        );
    };
    let conta = args.get("conta").and_then(|c| c.as_str()).unwrap_or("");
    let tipo = args.get("tipo").and_then(|t| t.as_str()).unwrap_or("");
    let data = args.get("data").and_then(|d| d.as_str()).unwrap_or("");
    let descricao = args.get("descricao").and_then(|d| d.as_str()).unwrap_or("");
    let montante = args.get("montante").and_then(|m| m.as_i64());
    if conta.is_empty() || data.is_empty() || descricao.is_empty() || montante.is_none() {
        return ToolResult::Error(
            "error: missing 'conta', 'data' (YYYY-MM-DD), 'descricao' or 'montante' (cents)".to_string(),
        );
    }
    let categoria = args
        .get("categoria")
        .and_then(|c| c.as_str())
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_string);
    match crate::fin::add_row(
        db,
        conta,
        tipo,
        data,
        descricao,
        montante.unwrap(),
        categoria.as_deref(),
    ) {
        Ok(v) => ToolResult::Material(v.to_string()),
        Err(e) => ToolResult::Error(format!("error: {e}")),
    }
}

/// 5.17: the fin_list tool — the registered lines (the filters are
/// optional) + the totals + the categories
pub(super) fn tool_fin_list(env: Option<&ToolEnv>, args: &J, _log: &dyn Fn(&str)) -> ToolResult {
    let Some(db) = fin_db(env) else {
        return ToolResult::Error(
            "error: the financial database is not available (the daemon's nous.db did not open)".to_string(),
        );
    };
    let opt = |k: &str| -> Option<String> {
        args.get(k)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    let (conta, mes, categoria) = (opt("conta"), opt("mes"), opt("categoria"));
    match crate::fin::list_rows(db, conta.as_deref(), mes.as_deref(), categoria.as_deref()) {
        Ok(v) => ToolResult::Material(v.to_string()),
        Err(e) => ToolResult::Error(format!("error: {e}")),
    }
}

/// 5.17: the fin_set_category tool — assigns a category to the
/// lines (by the ids of fin_ingest/fin_list)
pub(super) fn tool_fin_set_category(env: Option<&ToolEnv>, args: &J, _log: &dyn Fn(&str)) -> ToolResult {
    let Some(db) = fin_db(env) else {
        return ToolResult::Error(
            "error: the financial database is not available (the daemon's nous.db did not open)".to_string(),
        );
    };
    let ids: Vec<i64> = args
        .get("ids")
        .and_then(|i| i.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_i64()).collect())
        .unwrap_or_default();
    let categoria = args
        .get("categoria")
        .and_then(|c| c.as_str())
        .map(str::trim)
        .unwrap_or("");
    let tipo = args.get("tipo").and_then(|t| t.as_str()).unwrap_or("");
    if ids.is_empty() || categoria.is_empty() {
        return ToolResult::Error(
            "error: missing 'ids' (the lines' ids) or 'categoria'".to_string(),
        );
    }
    match crate::fin::set_category(db, &ids, categoria, tipo) {
        Ok(v) => ToolResult::Material(v.to_string()),
        Err(e) => ToolResult::Error(format!("error: {e}")),
    }
}

/// 5.17: the fin_rule_add tool — teaches a classification rule (a
/// description's fragment -> the category): the next imports
/// classify themselves
pub(super) fn tool_fin_rule_add(env: Option<&ToolEnv>, args: &J, _log: &dyn Fn(&str)) -> ToolResult {
    let Some(db) = fin_db(env) else {
        return ToolResult::Error(
            "error: the financial database is not available (the daemon's nous.db did not open)".to_string(),
        );
    };
    let padrao = args.get("padrao").and_then(|p| p.as_str()).unwrap_or("");
    let categoria = args
        .get("categoria")
        .and_then(|c| c.as_str())
        .map(str::trim)
        .unwrap_or("");
    let tipo = args.get("tipo").and_then(|t| t.as_str()).unwrap_or("");
    if padrao.is_empty() || categoria.is_empty() {
        return ToolResult::Error(
            "error: missing 'padrao' (a fragment of the description) or 'categoria'".to_string(),
        );
    }
    let conta = args
        .get("conta")
        .and_then(|c| c.as_str())
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_string);
    match crate::fin::add_rule(db, padrao, categoria, tipo, conta.as_deref()) {
        Ok(v) => ToolResult::Material(v.to_string()),
        Err(e) => ToolResult::Error(format!("error: {e}")),
    }
}

/// 5.17: the fin_accounts tool — the registered accounts
pub(super) fn tool_fin_accounts(env: Option<&ToolEnv>, _args: &J, _log: &dyn Fn(&str)) -> ToolResult {
    let Some(db) = fin_db(env) else {
        return ToolResult::Error(
            "error: the financial database is not available (the daemon's nous.db did not open)".to_string(),
        );
    };
    match crate::fin::accounts(db) {
        Ok(v) => ToolResult::Material(v.to_string()),
        Err(e) => ToolResult::Error(format!("error: {e}")),
    }
}

/// 5.17d: the fin_credit_set tool — the model's registration of a
/// credit from its statement (it read the pdf with read_pdf). The
/// amounts arrive in CENTS; the dates in ISO (the validation is the
/// code's)
pub(super) fn tool_fin_credit_set(env: Option<&ToolEnv>, args: &J, log: &dyn Fn(&str)) -> ToolResult {
    let Some(db) = fin_db(env) else {
        return ToolResult::Error(
            "error: the financial database is not available (the daemon's nous.db did not open)".to_string(),
        );
    };
    let opt_s = |k: &str| -> Option<String> {
        args.get(k)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    let instituicao = args
        .get("instituicao")
        .and_then(|i| i.as_str())
        .map(str::trim)
        .unwrap_or("");
    let saldo = args.get("saldo").and_then(|s| s.as_i64());
    let prestacao = args.get("prestacao").and_then(|s| s.as_i64());
    if instituicao.is_empty() || saldo.is_none() || prestacao.is_none() {
        return ToolResult::Error(
            "error: missing 'instituicao', 'saldo' or 'prestacao' (the amounts, in cents)".to_string(),
        );
    }
    let v = crate::fin::credit_set(&crate::fin::CreditSetParams {
        db,
        instituicao,
        contrato: opt_s("contrato").as_deref(),
        produto: opt_s("produto").as_deref(),
        saldo_cents: saldo.unwrap(),
        prestacao_cents: prestacao.unwrap(),
        taxa: opt_s("taxa").as_deref(),
        vencimento: opt_s("vencimento").as_deref(),
        fim_contrato: opt_s("fim_contrato").as_deref(),
        data_extrato: opt_s("data_extrato").as_deref(),
        pago_cents: args.get("pago").and_then(|p| p.as_i64()),
        amortizado_cents: args.get("amortizado").and_then(|p| p.as_i64()),
    });
    match v {
        Ok(j) => {
            log(&format!(
                "fin: credit {} ({}), saldo {} EUR",
                j["instituicao"].as_str().unwrap_or("?"),
                if j["criado"].as_bool().unwrap_or(false) {
                    "criado"
                } else {
                    "atualizado"
                },
                j["saldo_eur"].as_str().unwrap_or("?")
            ));
            ToolResult::Material(j.to_string())
        }
        Err(e) => ToolResult::Error(format!("error: {e}")),
    }
}

/// 5.17d: the fin_credit_list tool — the registered credits
pub(super) fn tool_fin_credit_list(env: Option<&ToolEnv>, _args: &J, _log: &dyn Fn(&str)) -> ToolResult {
    let Some(db) = fin_db(env) else {
        return ToolResult::Error(
            "error: the financial database is not available (the daemon's nous.db did not open)".to_string(),
        );
    };
    match crate::fin::credit_list(db) {
        Ok(v) => ToolResult::Material(v.to_string()),
        Err(e) => ToolResult::Error(format!("error: {e}")),
    }
}

/// 5.17e: the fin_budget_set tool — the monthly plan of a category
/// (the budget; the report compares it with the real spending)
pub(super) fn tool_fin_budget_set(env: Option<&ToolEnv>, args: &J, log: &dyn Fn(&str)) -> ToolResult {
    let Some(db) = fin_db(env) else {
        return ToolResult::Error(
            "error: the financial database is not available (the daemon's nous.db did not open)".to_string(),
        );
    };
    let mes = args.get("mes").and_then(|m| m.as_str()).map(str::trim).unwrap_or("");
    let categoria = args.get("categoria").and_then(|c| c.as_str()).map(str::trim).unwrap_or("");
    let valor = args.get("valor").and_then(|v| v.as_i64());
    if mes.is_empty() || categoria.is_empty() || valor.is_none() {
        return ToolResult::Error(
            "error: missing 'mes' (YYYY-MM), 'categoria' or 'valor' (the plan, in cents)".to_string(),
        );
    }
    match crate::fin::budget_set(db, mes, categoria, valor.unwrap()) {
        Ok(v) => {
            log(&format!(
                "fin: budget {} {} = {} EUR",
                v["mes"].as_str().unwrap_or("?"),
                v["categoria"].as_str().unwrap_or("?"),
                v["valor_eur"].as_str().unwrap_or("?")
            ));
            ToolResult::Material(v.to_string())
        }
        Err(e) => ToolResult::Error(format!("error: {e}")),
    }
}

/// 5.21: the fin_recorrente_set tool — the CONTRACTED values that
/// enter the plan automatically (the rent, the ATL, the utilities).
/// A value WITHOUT 'valor' follows the real (the varying bill)
pub(super) fn tool_fin_recorrente_set(env: Option<&ToolEnv>, args: &J, log: &dyn Fn(&str)) -> ToolResult {
    let Some(db) = fin_db(env) else {
        return ToolResult::Error(
            "error: the financial database is not available (the daemon's nous.db did not open)".to_string(),
        );
    };
    let nome = args.get("nome").and_then(|m| m.as_str()).map(str::trim).unwrap_or("");
    let categoria = args.get("categoria").and_then(|c| c.as_str()).map(str::trim).unwrap_or("");
    let desde = args.get("desde").and_then(|m| m.as_str()).map(str::trim).unwrap_or("");
    let ate = args
        .get("ate")
        .and_then(|m| m.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let valor = args.get("valor").and_then(|v| v.as_i64());
    let nota = args
        .get("nota")
        .and_then(|m| m.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if nome.is_empty() || categoria.is_empty() || desde.is_empty() {
        return ToolResult::Error(
            "error: missing 'nome', 'categoria' or 'desde' (YYYY-MM)".to_string(),
        );
    }
    match crate::fin::recorrente_set(
        db,
        nome,
        categoria,
        valor,
        desde,
        ate,
        nota,
    ) {
        Ok(v) => {
            log(&format!(
                "fin: recorrente {} -> {} ({})",
                v["id"].as_str().unwrap_or("?"),
                categoria,
                v["resumo"].as_str().unwrap_or("?")
            ));
            ToolResult::Material(v.to_string())
        }
        Err(e) => ToolResult::Error(format!("error: {e}")),
    }
}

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
    match crate::pages::render(data_dir, Some(db), "relatorio_financeiro", &params) {
        Ok((html, ctx)) => {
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
    match crate::pages::render(data_dir, env.db, &tipo, &params) {
        Ok((html, _)) => {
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

/// 5.17.3: the fin_sync tool — the bank's automatic door (Enable
/// Banking, PSD2). Three states: no code + no link = the link's
/// step 1 (the approval's URL, the browser opens); the code = the
/// link's step 2 (the session) + the first sync; no code + link =
/// the sync now. The sync is the SAME code the scheduler runs
/// (deterministic; the model only decides WHEN to call it)
pub(super) fn tool_fin_sync(env: Option<&ToolEnv>, args: &J, log: &dyn Fn(&str)) -> ToolResult {
    let Some(env) = env else {
        return ToolResult::Error(
            "error: the bank's sync needs the daemon's environment (it runs only in the daemon)".to_string(),
        );
    };
    let Some(db) = env.db else {
        return ToolResult::Error(
            "error: the financial database is not available (the daemon's nous.db did not open)".to_string(),
        );
    };
    let Some(data_dir) = env.data_dir else {
        return ToolResult::Error(
            "error: the bank's data dir is not available (it runs only in the daemon)".to_string(),
        );
    };
    let Some(guard) = env.eb_guard else {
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
    let codigo = args
        .get("codigo")
        .and_then(|c| c.as_str())
        .map(str::trim)
        .unwrap_or("");
    let aspsp_choice = args
        .get("aspsp")
        .and_then(|c| c.as_str())
        .map(str::trim)
        .unwrap_or("");
    match crate::eb::link_or_sync(db, data_dir, codigo, aspsp_choice, log, &|url| {
        // fail-soft: a browser failure does not kill the link — the
        // URL is in the reply (the user opens it where they are)
        if let Err(e) = open_in_browser(url) {
            log(&format!("eb: could not open the browser: {e} (the URL is in the tool's reply)"));
        }
    }) {
        Ok(v) => {
            if v["estado"].as_str() == Some("sincronizado") {
                log(&format!(
                    "fin: bank sync {} new, {} duplicates, {} without category",
                    v["novas_total"].as_u64().unwrap_or(0),
                    v["duplicadas_total"].as_u64().unwrap_or(0),
                    v["sem_categoria_total"].as_u64().unwrap_or(0)
                ));
            }
            ToolResult::Material(v.to_string())
        }
        Err(e) => ToolResult::Error(format!("error: {e}")),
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
    // the build: `cargo build --release` in the source dir. The command
    // goes through the shell's policy exactly like the `run` tool would:
    // a `cargo` outside the allowlist asks the user (s / sessao / sempre)
    let cmd = "cargo build --release";
    let session_now = env.session.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let decision = shell_decision(&env.allow, &env.always, &env.always_proj, &session_now, cmd);
    let mut authorized = matches!(decision, ShellDecision::Run);
    if !authorized {
        match (env.auth, env.sink.as_deref()) {
            (Some(auth), Some(sink)) => {
                log(&format!("self_update: {cmd} outside the allowlist — asking the user"));
                let resp = auth.ask(cmd, Some(sink));
                let progs = shell_programs(cmd);
                match resp.as_str() {
                    "s" | "sim" | "y" => authorized = true,
                    "sessao" => {
                        let mut s = env.session.lock().unwrap_or_else(|e| e.into_inner());
                        for p in &progs {
                            if !s.iter().any(|x| x.eq_ignore_ascii_case(p)) {
                                s.push(p.clone());
                            }
                        }
                        log(&format!("self_update: {progs:?} authorized for the session"));
                        authorized = true;
                    }
                    "projeto" => {
                        if let Some(p) = env.always_proj_path.as_ref() {
                            for prog in &progs {
                                shell_always_add(p, prog, log);
                            }
                        }
                        log(&format!("self_update: {progs:?} authorized for the project"));
                        authorized = true;
                    }
                    "global" | "sempre" => {
                        if let Some(p) = env.always_path.as_ref() {
                            for prog in &progs {
                                shell_always_add(p, prog, log);
                            }
                        }
                        log(&format!("self_update: {progs:?} authorized forever (global)"));
                        authorized = true;
                    }
                    _ => {}
                }
                if !authorized {
                    return ToolResult::Error(
                        "the user did not authorize the build. The self-update is aborted \
(nothing was changed)".to_string(),
                    );
                }
            }
            _ => {
                log("self_update: the build is outside the allowlist and no channel to ask — aborted");
                return ToolResult::Error(
                    "the build needs the user's authorization and there is no way to ask \
(no interactive client). The self-update is aborted (nothing was changed)".to_string(),
                );
            }
        }
    }
    // the build (a release build is slow: a generous timeout; the partial
    // output comes back so the user sees where it stalled)
    log(&format!("self_update: building in {}", src_path.display()));
    let build_t = run_shell_t(cmd, src_dir, Some(SELF_UPDATE_BUILD_TIMEOUT_SECS), env.cancel.as_ref());
    let build = match build_t {
        Ok(o) if o.status.success() => {
            log("self_update: build ok");
            format_output(&o)
        }
        Ok(o) => {
            let out = format_output(&o);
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

/// 5.53: the self-update's build window (a release build is slow; the
/// partial output comes back so the user sees where it stalled)
const SELF_UPDATE_BUILD_TIMEOUT_SECS: u64 = 900;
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
    use std::os::windows::process::CommandExt;
    const DETACHED: u32 = 0x00000008;
    const NEWGROUP: u32 = 0x00000200;
    let child = std::process::Command::new(exe)
        .arg("daemon")
        .current_dir(install_dir)
        .creation_flags(DETACHED | NEWGROUP)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    let pid = child.id();
    log(&format!("self_update: spawned a daemon child (pid {pid})"));
    // detach it (the caller must not wait on it)
    drop(child);
    Ok(pid)
}
