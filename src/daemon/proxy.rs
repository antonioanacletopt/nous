//! 5.52: the proxy's ask — the OpenAI's completions (the
//! /v1/chat/completions route: the external agents' door) —
//! extracted from daemon.rs (the modularization, see
//! docs/daemon-modularization.md). ZERO behavior change: the code
//! is byte-identical except `d` -> `d` (the daemon, the same
//! Arc the dispatch holds)
use super::{
    asks_for_drawing, asks_for_fin_report, asks_for_page_change,
    asks_for_real_image, approval_section, ask_once,
    caller_context, env_block, final_answer_content, gates_section,
    idiom_section, is_complex_question, is_degenerate_answer,
    language_rich, last_user_text, memory_records_section,
    mandatory_tools_section, plan_body, plan_steps,
    sse_message, sse_stream, session_messages, shared_tail_sections,
    tool_truth_section, todo_render, upstream_call, AskMode, AskParams,
    CODING_AGENT, Daemon, RouteHit, RouteRecord, StreamCtx, TAIL_TRUTH,
    ToolLoopParams,
};
use crate::feedback;
use crate::secrets;
use crate::telemetry::RequestTrace;
use crate::raw::now_ts;
use crate::tools;
use serde_json::{json, Value as J};
use std::sync::atomic::Ordering;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub(super) fn chat_completion(d: &Arc<Daemon>, hdr_context: Option<&str>, body: &J) -> (String, bool, String) {
        // returns (body, ok, content-type) — SSE or normal JSON
        // 8: routing by model — "nous" is the agent proxy
        // (memory + graph rules + configurable upstream);
        // "nous-oracle" is the local oracle (epistemic path,
        // what the golden set validates)
        let model = body.get("model").and_then(|m| m.as_str()).unwrap_or("nous");
        if model == "nous" {
            // 2026-12-20: the upstream is REQUIRED (the local kernel
            // was removed): the agent proxy is always the route
            // 5.18d: the external proxy has no response's canvas
            // (the artifact goes to the ask's response, not here)
            return d.agent_proxy(
                hdr_context,
                body,
                false,
                None,
                Arc::new(Mutex::new(None)),
            );
        }
        let messages = body
            .get("messages")
            .and_then(|m| m.as_array())
            .cloned()
            .unwrap_or_default();
        let client_system = messages
            .iter()
            .find(|m| m.get("role").and_then(|r| r.as_str()) == Some("system"))
            .and_then(|m| m.get("content").and_then(|c| c.as_str()));
        let user_text = match last_user_text(&messages) {
            Some(t) => t.to_string(),
            None => {
                return (
                    json!({"error": crate::lang::t(d.lang(), "sem_msg_utilizador")}).to_string(),
                    false,
                    "application/json".to_string(),
                )
            }
        };

        // v8 (step 2): where we are called from (header > "context" field >
        // working directory of the client's system prompt)
        let ctx = caller_context(hdr_context, body, client_system);

        // 7 (usage): the client's system prompt does NOT enter the
        // baby's prompt — it serves only to extract the caller's context.
        // An agent's prompt (OpenCode) is of thousands of tokens and
        // would keep the 8B stuck on the client's instructions instead of
        // the claims (the same kind of failure that rule 12 corrects for
        // the claims).
        let (answer, ok, _ids, rid, _status) =
            d.answer_internal(&user_text, &ctx.label, None, AskMode::User);
        if !ok {
            return (
                json!({"error": answer}).to_string(),
                false,
                "application/json".to_string(),
            );
        }
        // 7 (usage): stream=true (OpenCode always asks for it) -> SSE
        if body.get("stream").and_then(|s| s.as_bool()) == Some(true) {
            return (sse_stream(&rid, &answer), true, "text/event-stream".to_string());
        }
        (
            json!({
                "id": "chatcmpl-nous",
                "object": "chat.completion",
                "created": now_ts(),
                "model": "nous",
                // 4.1: the feedback key (POST /v1/feedback)
                "nous_ask_id": rid,
                "choices": [{
                    "index": 0,
                    "message": {"role": "assistant", "content": answer},
                    "finish_reason": "stop"
                }],
                "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0}
            })
            .to_string(),
            true,
            "application/json".to_string(),
        )
}

pub(super) fn agent_proxy<'a>(
        d: &'a Arc<Daemon>,
        hdr_context: Option<&'a str>,
        body: &'a J,
        from_chat: bool,
        stream: Option<&'a StreamCtx>,
        canvas: Arc<Mutex<Option<J>>>,
    ) -> (String, bool, &'a str) {
        let up = d.upstream.clone();
        let t0 = Instant::now();
        let rid = format!("a{}", d.req_seq.fetch_add(1, Ordering::SeqCst));
        let messages = body
            .get("messages")
            .and_then(|m| m.as_array())
            .cloned()
            .unwrap_or_default();
        let last_user = last_user_text(&messages).map(str::to_string);
        let client_system = messages
            .iter()
            .find(|m| m.get("role").and_then(|r| r.as_str()) == Some("system"))
            .and_then(|m| m.get("content").and_then(|c| c.as_str()));
        let ctx = caller_context(hdr_context, body, client_system);
        // 5.12 (P2.1): the CHAT's session is per project (the CWD of
        // the body matches that of the turn's context). The EXTERNAL agent
        // brings its own context: the global tail goes on, byte
        // for byte (their system doesn't change)
        let cwd_ask = if from_chat {
            body
                .get("cwd")
                .and_then(|c| c.as_str())
                .filter(|s| !s.trim().is_empty())
        } else {
            None
        };
        let session_entries = d.session_for(cwd_ask);
        // 2026-12-20 (the context budget): a conversational follow-up
        // in an active session goes with the LITE memory (top claims
        // only) — the answer lives in the conversation, not in a
        // memory dump (MEASURED: 31k chars of RAG for "estás pronto?"
        // -> the 27b returned "Sim, agora" and never acted).
        // 5.68: the CONTINUATION is the exception — "consegues
        // continuar???", "o que falta" are topically empty: the
        // answer lives in the WORKS (the project's fronts, kept in
        // the graph) and in the claims of the work, not in the
        // conversation's tail. They go FULL (MEASURED 2026-12-22:
        // the LITE window + the archived RAW -> "nao sei")
        let lite = from_chat
            && !session_entries.is_empty()
            && last_user.as_deref().is_some_and(
                |q| !q.trim().is_empty()
                    && super::is_followup(q)
                    && !crate::trabalhos::is_continuation(q),
            );
        // 5.12 (P2.4): the personalized agent of the conversation (chat
        // only: the TUI asks for it in the body; external agents carry
        // their own context). The project (the ask's cwd) beats the house.
        // Not found = explicit error (the user asked for this
        // agent; guessing another would be worse)
        let root = body
            .get("cwd")
            .and_then(|c| c.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
        let agent = match body
            .get("agente")
            .and_then(|a| a.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            Some(nome) if from_chat => match crate::agentes::find(&root, &nome) {
                Some(a) => {
                    let tools_s = if a.tools.is_empty() {
                        "todas".to_string()
                    } else {
                        a.tools.join(",")
                    };
                    d.log(&format!(
                        "{rid}: proxy: agent={} (origin={}, model={}, \
tools={tools_s})",
                        a.name,
                        a.origin,
                        a.model.as_deref().unwrap_or("router")
                    ));
                    Some(a)
                }
                None => {
                    let msg = crate::lang::tf1(d.lang(), "agente_nao_encontrado", nome);
                    d.log(&format!("{rid}: proxy: {msg}"));
                    return (
                        json!({"error": msg}).to_string(),
                        false,
                        "application/json",
                    );
                }
            },
            _ => None,
        };
        // 5.58: the TOPIC FOCUS — the fixed phrases move the topics
        // of this conversation (deterministic, zero LLM): "ok, esta
        // parte ja esta bem" closes the active topic; "deixa esta por
        // enquanto" parks it (the problem is NOT resolved) and opens a
        // new one; "voltamos ao X" resumes a topic. The state lives in
        // the graph; what changes is the context injected HERE
        if let Some(last) = last_user.as_deref() {
            if let Some(intent) = crate::topics::detect(last) {
                let mut temas = crate::topics::load(&d.graph, &ctx.label);
                if let Some(desc) = crate::topics::apply_intent(&mut temas, &intent) {
                    if let Err(e) = crate::topics::save(&d.graph, &ctx.label, &temas) {
                        d.log(&format!("{rid}: topicos: save falhou: {e}"));
                    }
                    d.log(&format!("{rid}: topicos: {desc}"));
                }
            }
        }
        let (sections, dropped) = match d.agent_sections(
            &ctx.label,
            last_user.as_deref(),
            lite,
        ) {
            Ok(s) => s,
            Err(e) => {
                let msg = crate::lang::tf1(d.lang(), "memoria_erro", e.to_string());
                d.log(&format!("{rid}: proxy: {msg}"));
                return (json!({"error": msg}).to_string(), false, "application/json");
            }
        };
        // 2026-12-20: the context budget is transparent — the user
        // (and the tuner) see what the house left out of the context
        if lite {
            d.log(&format!("{rid}: proxy: follow-up conversacional — memoria LITE"));
        }
        if !dropped.is_empty() {
            d.log(&format!(
                "{rid}: proxy: orçamento de contexto — fora: {}",
                dropped.join("; ")
            ));
        }
        // step 2: the sections shared with the oracle (session +
        // language) — the upstream also speaks pt-PT and sees the
        // conversation in progress (the RAW is shared by the surfaces: REPL, api,
        // proxy; the sleep consolidates)
        // 5.11 (S1): in chat (from_chat) the session is REAL MESSAGES
        // (the brain's pattern, an opencode concept): the short follow-up
        // ("agora muda a outra linha") is the next message of
        // the conversation, not text in the system. The drafting is fail-soft
        // (session_messages): if ANY part leaks a secret, the
        // history is discarded (one-shot, the conservative path).
        // The session's text block leaves the system only on from_chat
        // (the same window, duplicated, is not worth it); external agents
        // stay byte for byte (the block stays in the system)
        let (tail, sess_msgs) = if from_chat {
            (
                language_rich(d.lang()).to_string(),
                session_messages(&d.secrets, Some(&session_entries)),
            )
        } else {
            (
                shared_tail_sections(d.lang(), Some(&session_entries)),
                Vec::new(),
            )
        };
        // 5.16q: the servers EXPOSED in this CHAT conversation — the
        // union of mentioned_servers over the user's messages (the
        // question in the body + the session). The request keeps only
        // the builtins + these servers (before: every ask carried all
        // the MCP — 111 tools in the live config — prefill cost in
        // each LLM round; measured: 20-60s per question). The answer
        // still goes through the model (nothing is bypassed); zero
        // vocabulary in the code (name + aliases from the config)
        let mut exposed: Vec<(String, Vec<String>)> = if from_chat {
            let mut user_msgs: Vec<String> = Vec::new();
            for m in messages.iter().chain(sess_msgs.iter()) {
                if m.get("role").and_then(|r| r.as_str()) != Some("user") {
                    continue;
                }
                if let Some(c) = m.get("content").and_then(|c| c.as_str()) {
                    if !c.trim().is_empty() {
                        user_msgs.push(c.to_string());
                    }
                }
            }
            let refs: Vec<&str> = user_msgs.iter().map(|s| s.as_str()).collect();
            d.mcp.exposed_servers(&refs)
        } else {
            Vec::new()
        };
        if !exposed.is_empty() {
            d.log(&format!(
                "{rid}: exposed servers: {}",
                exposed.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ")
            ));
        }
        // 5.16r (1): the LEARNED ROUTE extends the exposed set
        // beyond the aliases (the graph's record of how a similar
        // question was routed — zero LLM; the record's servers
        // that the conversation did not name by alias). The
        // 16j mandatory rule (the question names the server) is
        // computed next and always wins on top: it is never
        // weakened by the learned route
        let route: Option<RouteHit> = if from_chat {
            d.route_hint(last_user.as_deref().unwrap_or(""))
        } else {
            None
        };
        if let Some(h) = &route {
            for name in &h.servers {
                if !exposed.iter().any(|(n, _)| n == name) {
                    // the same shape as mentioned_servers: the
                    // server's name + its tool names
                    let names: Vec<String> = d
                        .mcp
                        .tools_for(name)
                        .iter()
                        .map(|d| d.name.clone())
                        .collect();
                    exposed.push((name.clone(), names));
                }
            }
        }
        // injection into the system message (created if the client doesn't have one);
        // the rest of the body (tools, chat_template_kwargs, ...) passes
        // intact to the upstream
        let mut b2 = body.clone();
        let sections_chars = sections.chars().count() + tail.chars().count();
        let sys_text = match client_system {
            Some(cs) => format!("{cs}\n\n{sections}{tail}"),
            None => format!("{sections}{tail}"),
        };
        // 5.10 (A1): the user's environment in the system (chat only — external
        // agents bring their own context)
        let sys_text = format!(
            "{sys_text}{}",
            env_block(body.get("cwd").and_then(|c| c.as_str()))
        );
        // 5.11 (S3): the coding agent's discipline (chat only — the
        // oracle and external agents don't change, byte for byte).
        // 5.12 (P2.4): with a personalized agent, the agent's instructions
        // enter IN PLACE OF CODING_AGENT (the rest of
        // the system doesn't change)
        // 5.16j: the MCP servers the question mentions (the name
        // or the user's alias — both from the config, zero
        // vocabulary in the code). Two mechanical uses: (1) the
        // MANDATORY TOOL CALLS section of the system prompt;
        // (2) the loop — a final answer WITHOUT a tool call from
        // one of these servers is bounced (2 nudges, then an
        // honest warning; the house never hides)
        let mut mandatory: Vec<(String, Vec<String>)> = if from_chat {
            last_user
                .as_deref()
                .filter(|q| !q.trim().is_empty())
                .map(|q| d.mcp.mentioned_servers(q))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        // 5.31: the question asks for the FINANCIAL REPORT — the
        // builtin fin_report joins the MANDATORY set (the 16j
        // discipline: the system's section, the loop's bounce — an
        // answer without the tool call is discarded and nudged, 2
        // times — and the deep variant, thinking ON, the measured
        // "with thinking OFF the model refused the tool"). The
        // MEASURED failure it guards: "mostra-me o relatório
        // financeiro" answered from the conversation's context
        // (the wrong month, an invented url, fin_report never
        // called)
        // 5.38: a request to CREATE or CHANGE a page must WRITE it
        // (page_set / page_edit). MEASURED (2026-12-13, "cria uma
        // pagina nova chamada teste_contas ..."): the model answered
        // "the page is created and open" without a single tool call —
        // no file existed. Reading alone does not count. It takes the
        // place of the report's rule (a change to the report is an
        // edit, not a render)
        let q_now = last_user.as_deref().filter(|q| !q.trim().is_empty());
        let page_change = from_chat && q_now.is_some_and(asks_for_page_change);
        if page_change {
            mandatory.push((
                "paginas".to_string(),
                vec!["page_edit".to_string(), "page_set".to_string()],
            ));
            d.log(&format!(
                "{rid}: mandatory tools: the question asks to create or change a page (page_edit / page_set)"
            ));
        }
        if from_chat
            && !page_change
            && q_now.is_some_and(asks_for_fin_report)
        {
            mandatory.push((
                "financas".to_string(),
                vec!["fin_report".to_string()],
            ));
            d.log(&format!(
                "{rid}: mandatory tools: the question asks for the financial report (fin_report)"
            ));
        }
        // 5.42: the question asks for a REAL IMAGE (a photo, a
        // picture) — the builtin canvas_image joins the MANDATORY
        // set. MEASURED (2026-12-14, "mostra-me uma imagem de
        // cabo verde"): the model answered "a foto está no canvas"
        // without a single tool call — the user saw nothing. The
        // mandatory discipline (system section + loop bounce +
        // deep variant) forces the actual tool call.
        if from_chat && q_now.is_some_and(asks_for_real_image) {
            mandatory.push((
                "imagens".to_string(),
                vec!["canvas_image".to_string()],
            ));
            d.log(&format!(
                "{rid}: mandatory tools: the question asks for a real image (canvas_image)"
            ));
        }
        if !mandatory.is_empty() {
            for (name, _) in &mandatory {
                // the 5.31 report's entry is not an MCP server (it
                // has its own log line above)
                if name == "financas" || name == "paginas" {
                    continue;
                }
                d.log(&format!(
                    "{rid}: mandatory tools: the question mentions the MCP server '{name}'"
                ));
            }
        }
        let sys_text = if from_chat {
            let mut s = match &agent {
                Some(a) => format!(
                    "{sys_text}\n\nPERSONALIZED AGENT (the user's \
instructions for this conversation):\n{}",
                    a.instructions
                ),
                None => format!("{sys_text}{CODING_AGENT}"),
            };
            // 5.12 (P1.2): the CURRENT plan (when it exists for this
            // CWD) — the model sees it on every ask and updates it with the
            // tool (the discipline is in CODING_AGENT); the key is the
            // SAME string of the body that the tool uses. With an agent, only
            // injected if the agent has the todo tool (empty subset =
            // all of them)
            let has_todo = match &agent {
                Some(a) => a.tools.is_empty()
                    || a.tools.iter().any(|t| t == "todo"),
                None => true,
            };
            if has_todo {
                if let Some(cwd) = body.get("cwd").and_then(|c| c.as_str()) {
                    if let Some(list) = d.todos.lock().unwrap_or_else(|e| e.into_inner()).get(cwd) {
                        if !list.is_empty() {
                            s.push_str("\n\nCURRENT PLAN (update it with the todo \
tool; always send the complete list):\n");
                            s.push_str(&todo_render(list));
                        }
                    }
                }
            }
            // 5.16j: the MANDATORY TOOL CALLS section (the loop
            // enforces it mechanically — see chat_tool_loop)
            if !mandatory.is_empty() {
                s.push_str(&mandatory_tools_section(&mandatory));
            }
            // 5.16l: the TOOL APPROVALS section — only when a
            // connected server can pause a call for a human (the
            // stateless wire; the config decides, not the code)
            if d.mcp.has_elicitation() {
                s.push_str(&approval_section());
            }
            // 5.16n (16q): the TOOL TRUTH section (always, chat only) —
            // the function list is the ONLY source of truth about
            // what exists. 16q: the servers listed are the EXPOSED
            // ones (the conversation's touches) — the SAME set the
            // tools field carries (text and field can never
            // disagree; the 16n9 lie was a builtin, and the builtins
            // stay listed permanently)
            let builtin_names: Vec<String> = tools::builtin_defs()
                .iter()
                .map(|d| d.name.clone())
                .collect();
            s.push_str(&tool_truth_section(&builtin_names, &exposed));
            // 5.16n: the GATES section (always, chat only) — the
            // user's promises/prohibitions are registered with
            // the gate_add tool (the measured "I cannot store
            // behavior rules": the tool did not exist)
            s.push_str(&gates_section());
            // 5.16n: the MEMORY RECORDS section (always, chat
            // only) — durable information is recorded with the
            // memory_record tool (the measured "I cannot write to
            // memory": the tool did not exist)
            s.push_str(&memory_records_section());
            // 5.16o: the IDIOM section (always, chat only) — the
            // model learns how THIS user says things (the measured
            // "I don't understand" then the user clarifies; next
            // time it should already know)
            s.push_str(&idiom_section());
            // the date, always in the chat: without it the model
            // guesses (MEASURED 2026-12-13: "hoje e 17 de dezembro,
            // sexta" on Sunday the 13th; the web chat sends no CWD, so
            // the <env> block with the date was absent). The day only:
            // the chat cache keeps working within the day
            s.push_str(&format!(
                "\n\nTODAY: {}",
                chrono::Local::now().format("%Y-%m-%d (%A)")
            ));
            // 5.81: the TRUTH TAIL — the LAST rule of the prompt (the
            // end is what the model follows, measured). The user's
            // "never invent" rule at the very end, after the date
            s.push_str(TAIL_TRUTH);
            s
        } else {
            sys_text
        };
        if let Some(ms) = b2.get_mut("messages").and_then(|m| m.as_array_mut()) {
            if ms.iter().any(|m| {
                m.get("role").and_then(|r| r.as_str()) == Some("system")
            }) {
                for m in ms.iter_mut() {
                    if m.get("role").and_then(|r| r.as_str()) == Some("system") {
                        m["content"] = json!(sys_text);
                        break;
                    }
                }
            } else {
                ms.insert(0, json!({"role": "system", "content": sys_text}));
            }
            // 5.11 (S1): the session enters BEFORE the current question —
            // system at [0] (already guaranteed above), then the
            // K turns, finally the question in progress
            if from_chat && !sess_msgs.is_empty() {
                for (i, m) in sess_msgs.iter().enumerate() {
                    ms.insert(1 + i, m.clone());
                }
            }
        }
        // build 3: model selection (auto mode). With auto OFF the
        // selection returns the preferred one without fallback: behavior
        // identical to before, byte for byte. The user sees the model that
        // answered (transparency: "who answered and why").
        let has_image = crate::modelrouter::has_image_content(&b2);
        let complex = last_user.as_deref().is_some_and(is_complex_question);
        let auto = up.config.auto_model;
        let (mut model, fb) = d
            .models
            .as_ref()
            .map(|r| r.select(auto, has_image, complex))
            .unwrap_or((up.model.clone(), None));
        if auto {
            d.log(&format!(
                "{rid}: proxy: auto: model={model} (image={has_image} \
complex={complex} fallback={})",
                fb.as_deref().unwrap_or("nenhum")
            ));
        }
        // build 5.8: the question references a URL and only the tools
        // loop handles it (web_fetch) — the model only has it if
        // it has the "tools" capability. A short phrase with a URL is NOT
        // "complex" and auto was picking the fast one (no tools): the swap
        // is deterministic (the signal is unambiguous, zero LLM).
        // Fail-soft: no healthy model with tools = the route continues
        // (the model answers without the tool)
        if from_chat
            && last_user
                .as_deref()
                .is_some_and(|q| q.contains("http"))
        {
            if let Some(r) = d.models.as_ref() {
                if let Some(m) = r.first_tools_healthy().filter(|m| m != &model) {
                    d.log(&format!(
                        "{rid}: proxy: auto: URL in the question — {model} \
has no tools; the route passes to {m}"
                    ));
                    model = m;
                }
            }
        }
        // build 5.9: the question asks for something to SEE (canvas/drawing)
        // and only the tools loop handles it (canvas_draw).
        // MEASURED: without the swap, auto was picking the fast one (no tools)
        // for "mostra-me uma flor desenhada" and the model was pasting
        // the HTML into the chat — the SAME mechanism as the URL: deterministic
        // (the signal is unambiguous, zero LLM), fail-soft (no
        // healthy model with tools = the route continues without the tool)
        if from_chat
            && last_user
                .as_deref()
                .is_some_and(asks_for_drawing)
        {
            if let Some(r) = d.models.as_ref() {
                if let Some(m) = r.first_tools_healthy().filter(|m| m != &model) {
                    d.log(&format!(
                        "{rid}: proxy: auto: drawing in the question — {model} \
has no tools; the route passes to {m}"
                    ));
                    model = m;
                }
            }
        }
        // 5.12 (P2.4): the agent pins the model (the user chose it
        // explicitly in the frontmatter). The tools swap below
        // anchors the pin: if the pinned model has no tools, the route
        // passes to a healthy one with tools
        if let Some(ag) = &agent {
            if let Some(m) = &ag.model {
                if !m.trim().is_empty() && *m != model {
                    d.log(&format!(
                        "{rid}: proxy: agent '{}': fixed model \
{m} (the router had chosen {model})",
                        ag.name
                    ));
                    model = m.clone();
                }
            }
        }
        // 5.10: Nous is a coding agent (80% of the user's time is
        // code) and the user wants "always the best result". The
        // tools (file/shell/canvas/web) only exist in the
        // model with the "tools" capability — and the auto-routing sends
        // the "simple" coding task (no complexity keyword)
        // to the fast one (no tools): the tools become UNREACHABLE.
        // Deterministic fix (zero LLM): the chat's ask goes to the
        // model with tools when there is a healthy one. It subsumes the URL/canvas swaps
        // (those only fire before for the specific log).
        // Fail-soft: no healthy model with tools = the route continues.
        if from_chat {
            if let Some(r) = d.models.as_ref() {
                if !r.tools_capable(&model) {
                    if let Some(m) = r.first_tools_healthy().filter(|m| m != &model) {
                        d.log(&format!(
                            "{rid}: proxy: auto: chat without tools — {model} \
has no tools; the route passes to {m} (coding agent)"
                        ));
                        model = m;
                    }
                }
            }
        }
        b2["model"] = json!(&model);
        // buffered: the upstream answers without a stream. The
        // client's stream_options (usage in the stream) is only valid
        // with stream=true — the upstream responds with 400 if it
        // stays (fix
        // for coexistence: OpenCode always sends it)
        b2["stream"] = json!(false);
        if let Some(o) = b2.as_object_mut() {
            o.remove("stream_options");
        }
        // 8: model variants (e.g. "deep" = thinking on).
        // OpenCode sends the "variant" field and the proxy maps it to the
        // corresponding body (replaces the config's fixed body).
        // Automatic detection: if auto_variant=true and the question is
        // long/complex, use the "deep" variant (if it exists)
        let variant = body.get("variant").and_then(|v| v.as_str());
        // 5.16j-3: a question that touches a connected MCP server
        // (mandatory) gets the "deep" variant (thinking ON) —
        // MEASURED: with thinking OFF this model refused the tool
        // even after the 2 mechanical nudges; with thinking ON it
        // calls the tool. A variant the client sent is never
        // overridden
        // 5.16r (1): the learned route can also force the deep —
        // the stored orchestration decision (a similar question
        // ran tools; without the discipline the model may skip
        // them, the measured "nao sei" gap). The 16j mechanical
        // rule (the question names the server) keeps its
        // priority: when both fire, its log is the one
        let route_deep = from_chat
            && route.as_ref().is_some_and(|r| !r.tools.is_empty())
            && variant.is_none()
            && up.config
                .variants
                .as_ref()
                .is_some_and(|v| v.contains_key("deep"));
        let mandatory_deep = from_chat
            && (!mandatory.is_empty() || route_deep)
            && variant.is_none()
            && up.config
                .variants
                .as_ref()
                .is_some_and(|v| v.contains_key("deep"));
        let auto_variant =
            up.config.auto_variant && variant.is_none() && (complex || mandatory_deep);
        let effective_variant = variant.or(if auto_variant {
            Some("deep")
        } else {
            None
        });
        if mandatory_deep {
            if !mandatory.is_empty() {
                d.log(&format!(
                    "{rid}: mandatory tools: the deep variant is forced (thinking ON — the tool discipline)"
                ));
            } else {
                d.log(&format!(
                    "{rid}: route 16r: the deep variant is forced (the learned route ran tools — thinking ON)"
                ));
            }
        }
        if let (Some(target), Some(variants)) =
            (b2.as_object_mut(), up.config.variants.as_ref())
        {
            let body_to_use = effective_variant
                .and_then(|v| variants.get(v))
                .or(up.config.body.as_ref());
            if let Some(obj) = body_to_use.and_then(|v| v.as_object()) {
                for (k, v) in obj {
                    target.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
        }
        // build 5.8: the brain's tools (and MCP) are exposed
        // to the upstream in CHAT — the agent loop runs in the daemon
        // (exec_tool). External agents execute their own tools:
        // only from_chat receives the daemon's tools. Only for
        // models with the "tools" capability (config; empty = the
        // preferred — the vision criterion): MEASURED in the deploy,
        // Mistral-Small-24B (vLLM) returns 400 on "auto" tool choice
        // and the fallback was opening on every greeting
        if from_chat {
            let supported = match &d.models {
                Some(r) => r.tools_capable(&model),
                None => model == up.model,
            };
            if supported {
                // 5.12 (P2.4): the agent brings its own subset of tools
                // (empty = all; a typo in a name is ignored — the
                // agent keeps what exists). 5.16q: the pool is the
                // EXPOSED set (builtins + the conversation's servers),
                // never all the MCP (the request's prefill)
                let pool = d.exposed_defs(&exposed);
                b2["tools"] = json!(match &agent {
                    Some(a) => crate::agentes::filter_tools(&a.tools, &pool),
                    None => pool,
                });
            }
        }
        // the task the router learns from (per model): the tool loop,
        // an image, a complex or a simple question
        let task = crate::modelrouter::task_of(
            has_image,
            b2.get("tools").and_then(|t| t.as_array()).is_some_and(|t| !t.is_empty()),
            complex,
        );
        // 5.16r (2): chat answer cache (the ask's 6.4 pattern in the
        // upstream path). Generation = fingerprint of the EXACT prompt
        // minus the conversation (messages reduced to the system): any
        // change in sections/tools/model/variant invalidates; the
        // matcher decides the equivalent question (the question is not
        // in the generation — the ask's same trade-off: a paraphrase
        // still hits). Images are NOT cached (the picture rides in the
        // user's message, outside the generation: the same text with and
        // without an image would otherwise hit).
        let chat_cache_gen: Option<String> = if from_chat && !has_image && mandatory.is_empty() {
            last_user
                .as_deref()
                .filter(|q| !q.trim().is_empty())
                .map(|_| {
                    let mut v = b2.clone();
                    if let Some(ms) = v.get_mut("messages").and_then(|m| m.as_array_mut()) {
                        ms.retain(|m| {
                            m.get("role").and_then(|r| r.as_str()) == Some("system")
                        });
                    }
                    crate::anscache::sha_text(&v.to_string())
                })
        } else {
            None
        };
        let chat_cache_hit: Option<crate::anscache::CacheEntry> =
            match (&last_user, &chat_cache_gen) {
                (Some(q), Some(gen)) if !q.trim().is_empty() => d.chat_cache.get(q, gen),
                _ => None,
            };
        let chat_cached = chat_cache_hit.is_some();
        let cache_resp: Option<J> = match chat_cache_hit {
            Some(hit) => {
                d.log(&format!(
                    "{rid}: cache 16r: chat hit (hits {} in total) - no LLM",
                    hit.hits
                ));
                Some(json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": hit.answer
                        },
                        "finish_reason": "stop"
                    }]
                }))
            }
            None => None,
        };
        // the stages of this answer and the model of each (the chat
        // shows them: the user follows who did what)
        let mut stages: Vec<(String, String)> = Vec::new();
        // the same stages as (model, task): the user's verdict on this
        // answer (verdict.rs) counts for each of them
        let mut turn_models: Vec<(String, String)> = Vec::new();
        // the planning stage (capabilities.plan): a complex chat
        // request is first analyzed by a robust model, then carried
        // out by the executor (the tools model, usually a free one).
        // The planner gets only the question and the recent turns -
        // never the memory sections (they stay with the executor).
        // Fail-soft: no planner, or it failed = the executor alone
        if cache_resp.is_none() && from_chat && complex && !has_image {
            if let (Some(r), Some(q)) = (d.models.as_ref(), last_user.as_deref()) {
                if q.chars().count() >= r.plan_min_chars() {
                    if let Some(pm) = r.select_planner(&model) {
                        if let Some(sc) = stream {
                            sc.sink.event(json!({"t": "modelo", "etapa": crate::lang::t(d.lang(), "etapa_plano"), "modelo": &pm}));
                        }
                        let tp = Instant::now();
                        let pb = plan_body(&pm, q, &sess_msgs, d.lang());
                        match upstream_call(&up, "plano", &rid, &pb, None) {
                            Ok(pr) => {
                                let plan = final_answer_content(&pr);
                                if plan.trim().is_empty() {
                                    r.on_failure(&pm, crate::modelrouter::TASK_PLAN, "empty plan");
                                    d.log(&format!("{rid}: plan: {pm} returned nothing - the executor answers alone"));
                                } else {
                                    r.on_success(&pm, crate::modelrouter::TASK_PLAN, tp.elapsed().as_millis() as u64);
                                    r.observe_usage(&pm, &pr);
                                    // the router learns: a plan without
                                    // numbered steps counts against it
                                    r.quality(&pm, crate::modelrouter::TASK_PLAN, plan_steps(&plan) >= 2);
                                    d.log(&format!(
                                        "{rid}: plan: {pm} wrote the plan ({} chars, {}ms); {model} carries it out",
                                        plan.chars().count(),
                                        tp.elapsed().as_millis()
                                    ));
                                    let note = crate::lang::tf2(d.lang(), "plano_injetado", &pm, plan.trim());
                                    if let Some(ms) = b2.get_mut("messages").and_then(|m| m.as_array_mut()) {
                                        if let Some(sys) = ms.iter_mut().find(|m| {
                                            m.get("role").and_then(|r| r.as_str()) == Some("system")
                                        }) {
                                            let cur = sys.get("content").and_then(|c| c.as_str()).unwrap_or("").to_string();
                                            sys["content"] = json!(format!("{cur}\n\n{note}"));
                                        }
                                    }
                                    stages.push((crate::lang::t(d.lang(), "etapa_plano").to_string(), pm.clone()));
                                    turn_models.push((pm, crate::modelrouter::TASK_PLAN.to_string()));
                                }
                            }
                            Err(e) => {
                                r.on_failure(&pm, crate::modelrouter::TASK_PLAN, &e.to_string());
                                d.log(&format!("{rid}: plan: {pm} failed ({e}) - the executor answers alone"));
                            }
                        }
                    }
                }
            }
        }
        if let (Some(sc), false) = (stream, chat_cached) {
            sc.sink.event(json!({"t": "modelo", "etapa": crate::lang::t(d.lang(), "etapa_resposta"), "modelo": &model}));
        }
        // 5.10 (B): with stream, the call goes in stream (the deltas
        // of the final text go to the TUI as they arrive); without,
        // the buffered `call` (byte for byte as before)
        // 2026-12-20: the gated prompt dump (NOUS_DEBUG_PROMPT=<dir>)
        // writes the EXACT body sent to the upstream (system +
        // messages + tools) to <dir>/<rid>-prompt.json. It is a
        // transparency diagnostic (the user sees what the model sees);
        // inert when the env is absent (zero behavior change)
        if cache_resp.is_none() {
            if let Ok(dp) = std::env::var("NOUS_DEBUG_PROMPT") {
                if !dp.trim().is_empty() {
                    let _ = std::fs::create_dir_all(dp.trim());
                    let _ = std::fs::write(
                        format!("{}/{}-prompt.json", dp.trim(), rid),
                        b2.to_string(),
                    );
                }
            }
        }
        let (mut resp, degraded, upstream_err, used_model) = match cache_resp {
            // 5.16r (2): hit — no LLM round. The answer is the
            // with-tokens version; the tail (secret resolution,
            // payload, stream) is byte for byte the one of a miss
            Some(r) => (r, false, None, model.clone()),
            None => match upstream_call(&up, "proxy", &rid, &b2, stream.map(|sc| sc.sink.as_ref())) {
            Ok(r) => {
                if let Some(m) = &d.models {
                    m.on_success(&model, task, t0.elapsed().as_millis() as u64);
                    m.observe_usage(&model, &r);
                }
                (r, false, None, model.clone())
            }
            Err(e) => {
                if let Some(m) = &d.models {
                    m.on_failure(&model, task, &e.to_string());
                }
                // 5.10 (B): the client already left (Esc/cancel) — no one
                // is listening: no fallback, no oracle, stop now
                if stream
                    .as_ref()
                    .is_some_and(|s| s.cancel.load(Ordering::SeqCst))
                {
                    return (
                        json!({"error": crate::lang::t(d.lang(), "pedido_cancelado")}).to_string(),
                        false,
                        "application/json",
                    );
                }
                // build 3: 1 second attempt on the fallback model
                // (different and healthy) BEFORE the local oracle — the user
                // never receives an answer from someone who keeps failing
                let fb_hit = if auto {
                    if let (Some(fb), Some(m)) = (fb.as_deref(), d.models.as_ref()) {
                        if fb != model {
                            let mut b3 = b2.clone();
                            b3["model"] = json!(fb);
                            // the fallback may be a model without the
                            // "tools" capability (e.g. the fast one) —
                            // only the support decides (otherwise the 400
                            // repeats in the fallback, MEASURED)
                            if !m.tools_capable(fb) {
                                if let Some(o) = b3.as_object_mut() {
                                    o.remove("tools");
                                }
                            }
                            upstream_call(&up, "proxy-fallback", &rid, &b3, stream.map(|sc| sc.sink.as_ref()))
                                .ok()
                                .map(|r| {
                                    m.on_success(fb, task, t0.elapsed().as_millis() as u64);
                                    m.observe_usage(fb, &r);
                                    (r, fb.to_string())
                                })
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some((r, fb_m)) = fb_hit {
                    d.log(&format!(
                        "{rid}: proxy: auto: {model} failed ({e}) — fallback {fb_m} responded"
                    ));
                    (r, false, Some(format!("{model}: {e}")), fb_m)
                } else {
                d.log(&format!(
                    "{rid}: proxy: upstream failed ({e}) — fallback oracle \
(the brain with the memory)"
                ));
                // 8: the fallback uses the COMPLETE path of the oracle
                // (retrieval + epistemic prompt + abstinence +
                // local resolution of secrets), not a simple pass-through.
                // The memory enters through the same door that the
                // golden set validates; the brain answers as the oracle,
                // not as an LLM without context.
                let user_text = last_user
                    .clone()
                    .unwrap_or_else(|| "answer".to_string());
                let (raw, _resolved, ok, _ids, _pc, _status, err) = ask_once(AskParams {
                    graph: &d.graph, upstream: d.upstream.as_ref(), secrets: &d.secrets,
                    gates: &d.gates, ops: &d.ops, core: &d.core,
                    entities: &d.entities, cache: None,
                    embed: d.embed.as_deref(), embed_cache: &d.embed_cache,
                    rid: rid.as_str(), client_system,
                    user_text: &user_text, ctx_label: &ctx.label,
                    errors: &d.error_log.recent(feedback::ERRORS_RECENT),
                    session: Some(&session_entries),
                    tools_defs: &[], mcp: None, plugins: None, db: None, tool_env: None,
                    conv_summary: None,
                    lang: d.lang(),
                    log: &|s| d.log(s),
                    nav_params: d.nav_params(),
                });
                if !ok {
                    let msg = format!(
                        "upstream and the oracle failed: {e} / {err:?}"
                    );
                    d.log(&format!("{rid}: proxy: {msg}"));
                    return (
                        json!({"error": msg}).to_string(),
                        false,
                        "application/json",
                    );
                }
                let r = json!({
                    "choices": [{
                        "message": {
                            "role": "assistant",
                            "content": raw
                        },
                        "finish_reason": "stop"
                    }]
                });
                (r, true, Some(e.to_string()), model.clone())
                }
            }
            }
        };
        // 5.16r (2): answer of the PRIMARY model (captured before the
        // degraded warning block moves upstream_err)
        let upstream_ok = upstream_err.is_none();
        // build 5.8: if the upstream asked for tools, the DAEMON
        // executes them and the loop closes on the final answer (the TUI doesn't
        // execute tools; the external agent executes its own — the proxy
        // returns the tool_calls as-is, OpenAI protocol)
        // 5.16r (2): a cache hit is ALREADY the final text (a hit never
        // carries tool_calls) — the loop would only waste an LLM round
        // 5.16r (1): the loop returns the tools that RAN in the ask
        // (the route's record of what the question needed)
        let mut loop_metrics: (u32, u64) = (0, 0);
        let tools_called: Vec<String> = if from_chat && !chat_cached {
            d.chat_tool_loop(ToolLoopParams {
                up: &up, b2: &mut b2, resp: &mut resp,
                rid: &rid, stream, sub: None,
                mandatory: &mandatory,
                canvas,
                metrics: &mut loop_metrics,
            })
        } else {
            Vec::new()
        };
        // an empty final answer counts against the model on its task
        if from_chat && !chat_cached && !degraded && final_answer_content(&resp).trim().is_empty() {
            if let Some(r) = d.models.as_ref() {
                r.quality(&used_model, task, false);
            }
        }
        // real usage of the upstream (the fallback's brain call also
        // returns it); without it, zeros
        let usage = resp
            .get("usage")
            .cloned()
            .unwrap_or_else(|| {
                json!({"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0})
            });
        // the message comes back as-is (content and/or tool_calls)
        let mut message = resp
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("message"))
            .cloned()
            .unwrap_or_else(|| json!({"role": "assistant", "content": ""}));
        let finish = resp
            .get("choices")
            .and_then(|c| c.get(0))
            .and_then(|c| c.get("finish_reason"))
            .and_then(|f| f.as_str())
            .unwrap_or("stop")
            .to_string();
        // step 2: the captured conversation is the WITH-TOKEN version —
        // before the local resolution of secrets (the value never touches
        // the plain file) and before the degraded warning (the
        // transcript is what the model said, not the plumbing)
        let content_raw = message
            .get("content")
            .and_then(|c| c.as_str())
            .map(str::to_string);
        // 5.42: the DEGENERATE response guard — the external model
        // (Copilot, Ollama) can return an empty or near-empty answer
        // with finish="stop" (a silent rate-limit, a stream that
        // ended early). MEASURED (2026-12-14, "faz uma tabela com
        // 20 linhas"): the model returned "|" (a single pipe) with
        // finish=stop; the user saw a broken table. The guard does
        // NOT retry (the retry would double the cost and the root
        // cause is the upstream, not our code): it LOGS the event
        // with the model name and the char count so the tuner can
        // see the pattern and the router can demote the model. The
        // user receives the short answer (better than nothing) and
        // the transparency note tells them who answered.
        // 2026-12-20: the router DEMOTES the model (on_failure) so the
        // next request uses a different model (the degenerate response
        // is a failure — the model didn't answer properly)
        // the degenerate flag: the answer is not a real response (a
        // fragment: too short and no terminal punctuation, or pure
        // structure junk). One definition (is_degenerate_answer), three
        // doors: (1) the router DEMOTES the model; (2) the answer is
        // NEVER cached (a degenerate answer cached would poison every
        // repeat of the same question); (3) the chat's RAW capture
        // stores the turn as a FAILED ask (not the junk) — otherwise the
        // model's own truncated answer re-enters the session and the
        // next identical follow-up imitates it.
        // MEASURED 2026-12-20: "e a Website, para que serve?" kept
        // returning "A pasta Website"; the backtick variant "A pasta
        // `Website`" (15 raw chars) escaped the old <15 bound, so the
        // detection now ignores the markdown ticks and the fragment's
        // missing terminal punctuation
        let degenerate =
            !degraded && is_degenerate_answer(content_raw.as_deref().unwrap_or(""));
        if degenerate {
            let cr = content_raw.as_deref().unwrap_or("");
            let non_ws = cr.chars().filter(|c| !c.is_whitespace()).count();
            d.log(&format!(
                "{rid}: proxy: DEGENERATE response from {used_model} ({} non-ws chars, finish={finish}): {:?} — the upstream returned too little; demoting the model (and NOT caching)",
                non_ws,
                cr.chars().take(40).collect::<String>()
            ));
            // demote the model (the router will use a different model
            // for the next request)
            if let Some(router) = d.models.as_ref() {
                router.on_failure(
                    &used_model,
                    crate::modelrouter::TASK_TOOLS,
                    &format!("degenerate response ({} non-ws chars)", non_ws),
                );
            }
        }
        // hard guard in code: if the model wrote the secret's
        // token, the resolution is LOCAL (the value never goes to the
        // upstream — only the token was in the prompt)
        if let Some(c) = message.get("content").and_then(|c| c.as_str()) {
            if c.contains("[[SEGREDO:") {
                let resolved = secrets::resolve_tokens(&d.secrets, c, &ctx.label);
                message["content"] = json!(resolved);
            }
        }
        // the degraded-mode warning is always visible to the user
        if degraded {
            let warn = crate::lang::tf2(d.lang(), "aviso_degradado", &up.model, upstream_err.unwrap_or_default());
            let c = message
                .get("content")
                .and_then(|c| c.as_str())
                .unwrap_or("")
                .to_string();
            message["content"] = json!(warn + &c);
        } else if used_model != model {
            // build 3: model fallback — same transparency (the
            // user knows WHO answered and why)
            let warn = crate::lang::tf3(d.lang(), "aviso_fallback", &model, upstream_err.unwrap_or_default(), &used_model);
            let c = message
                .get("content")
                .and_then(|c| c.as_str())
                .unwrap_or("")
                .to_string();
            message["content"] = json!(warn + &c);
        }
        // the answer's stage: who wrote it (the cache, the brain of
        // the degraded mode, the fallback or the chosen model)
        let answer_by = if chat_cached {
            "cache".to_string()
        } else if degraded {
            d.upstream.model.clone()
        } else {
            used_model.clone()
        };
        let answer_stage = if used_model != model && !degraded {
            crate::lang::t(d.lang(), "etapa_fallback")
        } else {
            crate::lang::t(d.lang(), "etapa_resposta")
        };
        stages.push((answer_stage.to_string(), answer_by.clone()));
        // the turn for the user's verdict (verdict.rs): the next
        // message of this conversation will be its reaction (and this
        // question is the previous turn's). A cache hit has no model
        // to judge, but it still is a reaction
        if !chat_cached {
            turn_models.push((answer_by, task.to_string()));
        }
        if let (Some(q), Some(a)) = (last_user.as_deref(), content_raw.as_deref()) {
            let turn = crate::verdict::Turn {
                ts: now_ts(),
                rid: rid.to_string(),
                ctx: ctx.label.clone(),
                question: q.to_string(),
                answer: a.to_string(),
                models: turn_models,
                ..Default::default()
            };
            if let Err(e) = crate::verdict::record_turn(&d.data_dir, turn) {
                d.log(&format!("{rid}: verdict: turn not recorded ({e})"));
            }
        }
        if from_chat {
            let line = stages
                .iter()
                .map(|(s, m)| format!("{s} {m}"))
                .collect::<Vec<_>>()
                .join("; ");
            let c = message.get("content").and_then(|c| c.as_str()).unwrap_or("").to_string();
            if !c.trim().is_empty() {
                message["content"] = json!(format!(
                    "{}\n\n[{}]",
                    c.trim_end(),
                    crate::lang::tf1(d.lang(), "modelos_usados", line)
                ));
            }
        }
        // capture (agreed option A): user messages >= 120 chars
        // enter the RAW as a structured turn (question +
        // answer + status); the sleep (the brain) consolidates into the graph
        // and archive_processed keeps the buffer from growing — the
        // archive is the complete trace for "where to continue".
        // "upstream" = answer from ANOTHER model (external source: the
        // sleep extracts from it too); "degraded" = answer from the baby
        // itself (circular: the sleep extracts only the question).
        // build 5.8: from_chat does NOT capture here — handle_ask
        // stores the same turn with the ctx and the chat's status
        // (two captures = the conversation duplicated in the RAW)
        if !from_chat {
        if let Some(q) = &last_user {
            if q.chars().count() >= 120 {
                let status = if degraded { "degraded" } else { "upstream" };
                // 5.42e: a degenerate answer (a lone "|") is not content —
                // storing it would put "assistant: |" in the global
                // session and the model would imitate its own broken
                // pattern (the chat's measured bug). Save the question
                // with no answer; the status is unchanged (the sleep's
                // extraction is untouched — a "|" has nothing to learn)
                let ans = content_raw
                    .as_deref()
                    .filter(|c| !c.trim().is_empty())
                    .filter(|c| !is_degenerate_answer(c));
                if let Err(e) =
                    d.raw.append_answer("opencode", Some(&ctx.label), q, ans, Some(status))
                {
                    d.log(&format!("{rid}: proxy: RAW capture failed: {e}"));
                }
            }
        }
        }
        d.log(&format!(
            "{rid}: proxy {}ms ctx='{}' sections={}chars degraded={} finish={}",
            t0.elapsed().as_millis(),
            ctx.label,
            sections_chars,
            degraded,
            finish
        ));
        let payload = json!({
            "id": "chatcmpl-nous",
            "object": "chat.completion",
            "created": now_ts(),
            "model": "nous",
            "nous_ask_id": rid,
            // build 3: transparency — the model that actually
            // answered (identical to the requested "model" when everything went
            // through the primary)
            "nous_model": used_model,
            "nous_degraded": degraded,
            // 2026-12-20: the authoritative DEGENERATE flag (the <15
            // non-ws-chars detection that also demotes the model and
            // blocks the cache). The chat's RAW capture uses it to store
            // the turn as a FAILED ask (not the junk answer) — otherwise
            // the model's own truncated answer re-enters the session and
            // the next identical follow-up imitates it (MEASURED: the
            // repeat of "e a Website, para que serve?" kept returning
            // "A pasta Website" because the session carried that answer)
            "nous_degenerate": degenerate,
            // the stages and the model of each (plan, answer, fallback)
            "nous_stages": stages
                .iter()
                .map(|(s, m)| json!({"etapa": s, "modelo": m}))
                .collect::<Vec<_>>(),
            // build 5.8: the WITH-TOKEN version (before the local
            // resolution of secrets and the degraded warning) — the chat
            // stores THIS text in the RAW (the value never touches
            // the plain file). Extra field in the payload: OpenAI clients
            // ignore fields they don't know
            "nous_content_raw": content_raw.clone().unwrap_or_default(),
            // 5.42: the chat's Markdown as sanitized HTML (the web
            // shows this; the TUI keeps the text). Without it the
            // phone falls to plain text (the \n stay visible)
            "resposta_html": crate::markdown::to_html(
                message.get("content").and_then(|c| c.as_str()).unwrap_or("")
            ),
            "choices": [{"index": 0, "message": message, "finish_reason": finish}],
            "usage": usage,
        });
        // 5.16r (2): store the chat's answer — only the OK answer of
        // the PRIMARY (a degraded/fallback answer is never stored: the
        // user never receives a degraded answer twice). The WITH-TOKEN
        // version: the value never touches the file (the secrets
        // invariant) and a hit re-resolves it locally, as the tail does
        // 5.38: a question with MANDATORY tools (a live state, or an
        // ACTION such as creating a page) is never stored — MEASURED:
        // "cria uma pagina ..." was answered without the tool, stored,
        // and the same request got "created" again with nothing done
        if from_chat
            && !has_image
            && !chat_cached
            && !degraded
            && !degenerate
            && upstream_ok
            && finish == "stop"
            && mandatory.is_empty()
        {
            if let (Some(q), Some(gen), Some(c)) =
                (&last_user, &chat_cache_gen, &content_raw)
            {
                if !q.trim().is_empty() && !c.trim().is_empty() {
                    if let Err(e) = d.chat_cache.put(q, c, &[], gen, now_ts()) {
                        d.log(&format!("{rid}: cache 16r: store failed: {e}"));
                    }
                }
            }
        }
        // 5.16r (1): record the ROUTE — the same guard as the
        // cache (only the OK answer of the primary: a degraded
        // answer never poisons the next consult; a hit is not
        // re-recorded: the original ask already recorded it).
        // A route with nothing to reuse (no server, no tool)
        // teaches the next consult nothing — it does not spend a
        // slot of the window
        if from_chat
            && !has_image
            && !chat_cached
            && !degraded
            && !degenerate
            && upstream_ok
            && finish == "stop"
            && !(exposed.is_empty() && tools_called.is_empty())
        {
            if let Some(q) = &last_user {
                if !q.trim().is_empty() {
                    if let Err(e) = d.record_route(&RouteRecord {
                        rid: &rid, q,
                        exposed: &exposed,
                        tools: &tools_called,
                        model: &used_model,
                        deep: effective_variant == Some("deep"),
                        ms: t0.elapsed().as_millis(),
                    }) {
                        d.log(&format!("{rid}: route 16r: store failed: {e}"));
                    }
                }
            }
        }
        // 5.41: the trace with the tool loop's measurement
        d.traces.push(RequestTrace {
            id: rid.clone(),
            kind: "ask".to_string(),
            ts: now_ts(),
            total_ms: t0.elapsed().as_millis() as u64,
            status: "ok".to_string(),
            claim_ids: Vec::new(),
            prompt_chars: 0,
            user_chars: 0,
            tool_rounds: loop_metrics.0,
            tool_llm_ms: loop_metrics.1,
            error: None,
        });
        if body.get("stream").and_then(|s| s.as_bool()) == Some(true) {
            (
                sse_message(&rid, &message, &finish, &usage),
                true,
                "text/event-stream",
            )
        } else {
            (payload.to_string(), true, "application/json")
        }
    }
