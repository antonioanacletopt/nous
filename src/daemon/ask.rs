//! 5.52: the ask's core (the chat's door: /v1/ask and
//! /v1/ask-stream share this function) — extracted from daemon.rs
//! (the modularization, see docs/daemon-modularization.md). ZERO
//! behavior change: the code is byte-identical except `self` -> `d`
//! (the daemon, the same Arc the caller holds)
use super::{
    append_log, ask_once, ctx_with_cwd, is_degenerate_answer, plan_done_count, plan_for,
    plan_has_pending, plan_next_task, shell_always_load, AskGuard, AskParams,
    AUTO_CONTINUE_MAX_STEPS, AUTO_CONTINUE_NO_PROGRESS_DONE_STEPS, Daemon, ToolEnv,
};
use std::path::PathBuf;
use std::sync::Mutex;
use crate::raw::now_ts;
use serde_json::{json, Value as J};
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// the ask's core (the signature's `d` is the daemon)
pub(super) fn handle_ask_core(d: &Arc<Daemon>, v: &J, rid: &str, stream: Option<&super::StreamCtx>, continuation: bool) -> (J, u16) {
        // 5.17.2: the heartbeat (the panel shows when the house
        // last moved; one stamp, at the single entry of every ask) +
        // the in-flight count (the guard un-counts on every return)
        d.last_activity.store(now_ts(), Ordering::Relaxed);
        // 5.80 (MEASURED 2026-12-24, Lysis): only TOP-LEVEL asks count
        // as in-flight. The auto-continue steps are the SAME logical
        // ask, recursed (line ~551) — counting them made asks_active
        // equal the RECURSION DEPTH (MEASURED: the panel said "35 asks
        // ativos" for ONE task at step 35, and the count only ever
        // rose: 20 -> 35 in 2h, never down). Now a continuation step
        // neither adds nor is guarded: the single top-level guard
        // covers the whole chain and drops when it unwinds
        let _in_flight: Option<AskGuard> = if continuation {
            None
        } else {
            d.asks_active.fetch_add(1, Ordering::Relaxed);
            Some(AskGuard(d.asks_active.clone()))
        };
        let raw_q = v.get("pergunta").and_then(|x| x.as_str()).unwrap_or("").to_string();
        // 5.50: the house rule (the user's standard): every secret in
        // the question goes to the vault WITHOUT being asked, and the
        // question continues with the tokens only — the LLM, the RAW,
        // the session and the notify never hold the value. Fail-closed
        // (the 6.7 contract): a locked vault = the ask refuses with a
        // clear message
        let q = match d.secrets.auto_vault(&raw_q) {
            Ok(r) => r,
            Err(e) => {
                d.log(&format!("auto-vault (ask): {e}"));
                return (
                    json!({"error": format!("cofre: {e}")}),
                    500,
                );
            }
        };
        // build 5.4: attached images (local paths; the client already
        // verified their existence). These do NOT go through ask_once
        // — the request goes to the upstream (the models' channel,
        // phase 8) in OpenAI multimodal format
        let images: Vec<String> = v
            .get("imagens")
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .filter(|s| !s.trim().is_empty())
                    .collect()
            })
            .unwrap_or_default();
        // build 5.7: 400 only when there is NEITHER text NOR image.
        // No text + image = vision: the model asks what to do
        // with it (the user's design) — before 5.7 this case died
        // at the guard (400) without reaching the vision body
        if q.trim().is_empty() && images.is_empty() {
            return (json!({"error": crate::lang::t(d.lang(), "falta_campo_pergunta")}), 400);
        }
        let ctx = v
            .get("ctx")
            .and_then(|x| x.as_str())
            .unwrap_or("desconhecido")
            .to_string();
        // 5.10: the caller's CWD (the TUI/CLI sends where the user is)
        // — the file tools resolve relative paths here and
        // the shell tool runs here. Empty = the daemon's CWD
        let cwd = v
            .get("cwd")
            .and_then(|x| x.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string);
        // 5.10 (A4): client opt-in snapshot (the chat sends true;
        // the eval/smoke doesn't — no snapshots scattered in the tests)
        let snap = v.get("snap").and_then(|x| x.as_bool()).unwrap_or(false);
        // the RAW stores the image paths next to the question
        // (the session memory knows there was an image; the model
        // receives only the clean text). 5.23: the web's data-URLs
        // never enter the RAW (an 8 MB base64 is not memory) — only
        // a marker of what was attached
        let raw_q = if images.is_empty() {
            q.clone()
        } else {
            let nomes: Vec<String> = images
                .iter()
                .map(|i| {
                    if let Some(rest) = i.strip_prefix("data:image/") {
                        let ext = rest.split(';').next().unwrap_or("");
                        format!("[imagem {ext}, inline]")
                    } else {
                        i.clone()
                    }
                })
                .collect();
            format!("{q} (com imagens: {})", nomes.join(", "))
        };
        // 5.18d: the ask's CANVAS (the response's artifact) — the
        // tools stash here what the response should render (the
        // report's pointer). The Arc is shared between the tool's
        // loops (the local's and the proxy's) and the response's
        // construction. Declared BEFORE the routing's if: the
        // response (below it) reads it
        let canvas = Arc::new(Mutex::new(None::<J>));
        // 2026-12-20: the proxy's authoritative DEGENERATE flag (the
        // <15 non-ws-chars detection that also demotes the model and
        // blocks the cache). The RAW capture uses it so a truncated
        // answer is stored as a failed ask, not imitated by the next
        // turn (MEASURED: the repeat of "e a Website, para que serve?"
        // kept returning "A pasta Website" because the session carried
        // that truncated answer). The non-proxy (oracle) path leaves it
        // false and falls back to is_degenerate_answer at the capture
        let mut proxy_degenerate = false;
        // (answer, raw version for the RAW, ok, ids, status, error,
        // brain that answered — the TUI shows it)
        let (ans, raw, ok, ids, status, error, brain):
            (String, String, bool, Vec<String>, String, Option<String>, String) =
            if images.is_empty() {
                // Trail B (h): session memory — the unprocessed
                // tail of the RAW is the conversation in progress (it enters the
                // prompt; the oracle remembers what was said in this
                // session)
                // 5.12 (P2.1): the session is per PROJECT — the tail only
                // from the SAME CWD (the user switches projects in the same TUI
                // without carrying the other's context). No CWD = global
                let session_entries = d.session_for(cwd.as_deref());
                // build 5.7 (compaction): the rolling summary of the part
                // of the conversation that aged beyond the
                // verbatim window (opencode's timing: lazy, before the
                // request). Fail-soft: any failure = None
                let conv_summary = d.compact_session(&session_entries);
                // build 5.8 (pivot, MEASURED in the TUI by the user): the
                // quality of the 8B in the chat fell below the bar
                // (irrelevant answer to the poem; narration in
                // the third person in the follow-up). The user's decision:
                // "use only the LLM". The chat is ALWAYS the proxy's route
                // (the same as the agents' — one proxy, N
                // consumers): the auto_model routes by activity
                // (greeting -> fast model, work ->
                // preferred one with the deep variant), the memory + the
                // graph's rules enter injected and the session is
                // visible. The brain (the upstream) stays as: the
                // golden set (eval), the fallback when the proxy fails
                // (visible warning), the sleep and the core of the
                // memory. routing OFF in the config ([chat]) = the
                // direct ask to the brain (memory + claims)
                let route_upstream = d.chat_routing;
                if route_upstream {
                    // the chat's context goes in the "context" field of
                    // the body (the same mechanism of the proxy:
                    // caller_context) — the upstream sees the user's project
                    // as the agent
                    let mut b = json!({
                        "model": "nous",
                        "stream": false,
                        "context": &ctx,
                        "messages": [{"role": "user", "content": &q}]
                    });
                    // 5.10: the user's CWD goes to the proxy (the tools of
                    // file + shell operate here; the <env> block of the
                    // prompt also uses it)
                    if let Some(c) = &cwd {
                        b["cwd"] = json!(c);
                    }
                    // 5.12 (P2.4): the conversation's agent (the TUI asks
                    // with /agente <name>; the proxy uses its instructions
                    // in place of CODING_AGENT)
                    if let Some(a) = v
                        .get("agente")
                        .and_then(|x| x.as_str())
                        .filter(|s| !s.trim().is_empty())
                    {
                        b["agente"] = json!(a);
                    }
                    // 5.10 (A4): the snapshot (diff/revert later) + the
                    // ASK'S RID (the snapshot is keyed by it; the proxy's rid
                    // a{seq} is only for logging) — the TUI does the
                    // diff/revert with the ask's rid
                    if snap {
                        b["snap"] = json!(true);
                        b["rid"] = json!(rid);
                    }
                    let (payload, okp, _ct) =
                        d.agent_proxy(None, &b, true, stream, canvas.clone());
                    if okp {
                        let v: J =
                            serde_json::from_str(&payload).unwrap_or_else(|_| json!({}));
                        let model = v
                            .get("nous_model")
                            .and_then(|m| m.as_str())
                            .unwrap_or("upstream")
                            .to_string();
                        let degraded = v
                            .get("nous_degraded")
                            .and_then(|m| m.as_bool())
                            .unwrap_or(false);
                        // the proxy's degenerate flag (the authoritative
                        // one — it also demoted the model and blocked
                        // the cache for this turn)
                        proxy_degenerate = v
                            .get("nous_degenerate")
                            .and_then(|m| m.as_bool())
                            .unwrap_or(false);
                        // the RAW stores the WITH-TOKEN version (the value
                        // never touches the plain file); the user sees
                        // the resolved answer (+ degraded warning)
                        let raw0 = v
                            .get("nous_content_raw")
                            .and_then(|c| c.as_str())
                            .unwrap_or("")
                            .to_string();
                        let content = v
                            .get("choices")
                            .and_then(|c| c.get(0))
                            .and_then(|c| c.get("message"))
                            .and_then(|m| m.get("content"))
                            .and_then(|c| c.as_str())
                            .unwrap_or("")
                            .to_string();
                        if degraded {
                            d.routing_upstream_fallback
                                .fetch_add(1, Ordering::SeqCst);
                        } else {
                            d.routing_upstream
                                .fetch_add(1, Ordering::SeqCst);
                        }
                        d.log(&format!(
                            "{rid}: routing: upstream ({model}, \
degraded={degraded})"
                        ));
                        if content.trim().is_empty() {
                            let msg = crate::lang::t(d.lang(), "upstream_vazio").to_string();
                            (
                                msg.clone(),
                                msg.clone(),
                                false,
                                Vec::new(),
                                "error".to_string(),
                                Some(msg),
                                model,
                            )
                        } else {
                            // the badge shows WHO answered (not who
                            // was destined to): when degraded, the brain's
                            // memory path answered (the visible warning
                            // is already in the content)
                            (
                                content,
                                raw0,
                                true,
                                Vec::new(),
                                "upstream".to_string(),
                                None,
                                if degraded {
                                    crate::lang::tf1(d.lang(), "memoria_falhou", model)
                                } else {
                                    format!("upstream: {model}")
                                },
                            )
                        }
                    } else {
                        let msg = serde_json::from_str::<J>(&payload)
                            .ok()
                            .and_then(|v| {
                                v.get("error")
                                    .and_then(|e| e.as_str())
                                    .map(str::to_string)
                            })
                            .unwrap_or_else(|| crate::lang::t(d.lang(), "falha_no_upstream").to_string());
                        (
                            msg.clone(),
                            msg.clone(),
                            false,
                            Vec::new(),
                            "error".to_string(),
                            Some(msg),
                            "upstream".to_string(),
                        )
                    }
                } else {
                    d.routing_direct.fetch_add(1, Ordering::SeqCst);
                    // 6.4: cache ACTIVE on the CLI's ask (it is a real ask,
                    // like the proxy's ones): resending the same question =
                    // same answer, without a second LLM (idempotency;
                    // the eval is the one that bypasses)
                    // 5.10: context of the new tools (files +
                    // shell) — no stream here, only the allowlist runs
                    let cwd_p = cwd
                        .clone()
                        .map(PathBuf::from)
                        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
                    let proj_always =
                        cwd_p.join(".nous").join("shell-always.json");
                    // 5.53: the self_update's rollback path (a binding that
                    // outlives the env)
                    let self_exe = std::env::current_exe().ok();
                    let env = ToolEnv {
                        cwd: cwd_p,
                        allow: d.shell_allow.clone(),
                        always: shell_always_load(&d.shell_always_path),
                        always_path: Some(d.shell_always_path.clone()),
                        always_proj: shell_always_load(&proj_always),
                        always_proj_path: Some(proj_always),
                        session: d.shell_session.clone(),
                        // 5.79: the non-stream path's nudge counter
                        // (the fail-soft refusal is also nudged — the
                        // model adapts without a user in the loop)
                        inline_nudges: std::sync::Arc::new(
                            std::sync::atomic::AtomicU32::new(0),
                        ),
                        // 5.80: autonomous mode (live flag)
                        autonomous: d.autonomous.clone(),
                        auth: None,
                        sink: None,
                        snap_rid: snap.then(|| rid.to_string()),
                        cancel: None, // no stream: no Esc, no cancel
                        procs: None, // no stream: no background
                        // 5.71: the visibility slot (the status's
                        // door sees the command running)
                        cmd_now: Some(&d.cmd_now),
                        // 5.71b: the smart limits (the [shell] config)
                        shell_stall_secs: d.cfg.shell.stall_secs,
                        shell_cap_secs: d.cfg.shell.cap_secs,
                        todos: None, // only in the chat
                        todo_key: None,
                        todos_path: None,
                        // 5.16t: the user's door has the tasks' tools
                        tasks: Some(&d.tasks),
                        alerts: Some(&d.alerts),
                        db: d.db.as_ref(),
                        // 5.17.3: the bank's door
                        data_dir: Some(&d.data_dir),
                        eb_guard: Some(&d.eb_guard),
                        // 5.18d: the ask's canvas
                        artifact: canvas.clone(),
                        // 5.22: the knowledge graph (the page's requirements)
                        graph: Some(d.graph.as_ref()),
                        notify: d.cfg.notify.as_ref(),
                        vault: Some(d.secrets.as_ref()),
                        // 5.53: the self_update's rollback path
                        exe: self_exe.as_deref(),
                        self_update_cfg: Some(&d.cfg.self_update),
                        api_port: d.cfg.api.port,
                        // 6.2: the plugins (the fin_report's sources)
                        plugins: Some(d.plugins.as_ref()),
                    };
                    let (ans0, raw0, ok0, ids0, _pc, status0, error0) = ask_once(AskParams {
                        graph: &d.graph, upstream: d.upstream.as_ref(), secrets: &d.secrets,
                        gates: &d.gates, ops: &d.ops, core: &d.core,
                        entities: &d.entities, cache: Some(&d.cache),
                        embed: d.embed.as_deref(), embed_cache: &d.embed_cache,
                        rid, client_system: None,
                        user_text: &q, ctx_label: &ctx, errors: &[],
                        session: Some(&session_entries),
                        tools_defs: &d.tool_defs(), mcp: Some(&d.mcp),
                        // 5.53: the plugins' tools (the chat dispatches
                        // them) + the DB provider
                        plugins: Some(d.plugins.as_ref()),
                        db: d.db.as_ref(),
                        tool_env: Some(&env),
                        conv_summary: conv_summary.as_deref(),
                        lang: d.lang(),
                        log: &|msg| append_log(&d.log_path, msg),
                        nav_params: d.nav_params(),
                    });
                    // build 5.7: the continuity is STRUCTURAL (the
                    // opencode concept): the session enters the ask
                    // as real messages (user/assistant) inside
                    // the tool loop — the short follow-up is the
                    // next message of a real conversation,
                    // not a special case. The action is in ask_once
                    // (real messages + coverage gates
                    // respect the conversation + grounding accepts the
                    // conversation as a base + the tools recover what
                    // the one-shot retrieval missed).
                    (
                        ans0,
                        raw0,
                        ok0,
                        ids0,
                        status0,
                        error0,
                        "local".to_string(),
                    )
                }
            } else {
                // build 5.4: vision (user's design, approved)
                // 5.16u: the vision ask is part of the SAME
                // conversation — it carries the session (before it
                // ran with NO context at all: the model had no
                // memory of the chat and said so, measured in the
                // TUI: "não tenho memória entre conversas separadas")
                let session_entries = d.session_for(cwd.as_deref());
                let (ans, ok, ids, status, error, model) =
                    d.ask_vision(&q, &images, rid, &session_entries);
                if ok {
                    d.routing_vision.fetch_add(1, Ordering::SeqCst);
                }
                (
                    ans.clone(),
                    ans,
                    ok,
                    ids,
                    status,
                    error,
                    crate::lang::tf1(d.lang(), "cerebro_visao", model),
                )
            };
        // Trail B (h): store the exchange WITH the answer (the
        // session in the RAW); a failed ask stays with just the
        // question — but MARKED (status "error"): the session block
        // shows the model the question was asked and NOT answered
        // (5.16u: before the mark, a failed ask VANISHED from the
        // model's context — the next follow-up only knew the last
        // successful answer and "lost the thread", measured in the
        // TUI: the user asked to evaluate the project, the upstream
        // returned empty, and "continua" was answered as if the
        // project question never happened)
        // step 2: the answer is the WITH-TOKEN version (the value
        // never touches the plain file, nor enters the prompt of the
        // following sessions via the session block)
        // 5.10 (B): a CANCELLED ask (Esc) is not stored — the user did
        // not receive the conversation, it should not enter the session
        let cancelled = stream
            .map(|s| s.cancel.load(Ordering::SeqCst))
            .unwrap_or(false);
        // 5.12 (P2.1): the CWD in the RAW's context — the per-
        // project session filters by it (the TUI/REPL already write "CWD: ...";
        // a free ctx is filtered out when the ask has a CWD)
        let ctx_raw = ctx_with_cwd(&ctx, cwd.as_deref());
        if cancelled {
            // nothing
        } else if ok {
            // 5.42e: a DEGENERATE answer (a lone "|" from a truncated
            // upstream) is not a usable answer — storing it would put
            // "assistant: |" in the conversation (session_messages) and
            // the model would imitate its own broken pattern (the table
            // stayed broken even AFTER the prompt was fixed, MEASURED).
            // Store it LIKE A FAILED ASK (5.16u): the question with
            // "error", no answer — the model re-answers instead of
            // imitating the junk. The user still SEES the short answer
            // (transparency); only the session record is corrected.
            // 2026-12-20: the proxy's flag is authoritative (it demoted
            // the model for the same answer) — OR the content heuristic
            // for the non-proxy (oracle) path
            if proxy_degenerate || is_degenerate_answer(&raw) {
                d.log(&format!(
                    "{rid}: session: degenerate answer ({} non-ws chars) stored as a failed ask — the model would imitate its own junk",
                    raw.chars().filter(|c| !c.is_whitespace()).count()
                ));
                // 5.60: a failed RAW capture is LOGGED (the pre-5.60
                // `.ok()` swallowed it: the feedback dataset lost turns
                // silently, and no one could tell why)
                if let Err(e) = d.raw
                    .append_answer("cli", Some(&ctx_raw), &raw_q, None, Some("error"))
                {
                    d.log(&format!("{rid}: RAW capture failed: {e}"));
                }
            } else {
                // 5.60: logged (see above)
                if let Err(e) = d.raw
                    .append_answer("cli", Some(&ctx_raw), &raw_q, Some(&raw), Some(&status))
                {
                    d.log(&format!("{rid}: RAW capture failed: {e}"));
                }
            }
        } else {
            // 5.60: logged (see above)
            if let Err(e) = d.raw
                .append_answer("cli", Some(&ctx_raw), &raw_q, None, Some("error"))
            {
                d.log(&format!("{rid}: RAW capture failed: {e}"));
            }
        }
        if ok {
            // the CONTINUOUS TASK (the user's standard: "make it to the
            // end", even a task that runs for hours or days): when this
            // ask finished but the plan still has sub-tasks that are not
            // done, the daemon CONTINUES on its own — it fires the next
            // step (a new internal ask with a continuation prompt) and
            // repeats until the plan is complete, the user cancels (Esc),
            // or the safety limits are hit. The user does not have to
            // say "continue" between steps. Each step is a SHORT ask (the
            // context never grows unbounded, a crash loses one step not
            // the whole task, and the user sees the feedback between
            // steps). MEASURED 2026-12-18: before this, a big task
            // stopped at every step ("para a cada passo") — the cap of
            // rounds forced the final answer and the user had to say
            // "continue" to go on. Now the daemon drives the task to the
            // end on its own.
            let mut final_ans = ans;
            let mut final_status = status;
            let mut final_ids = ids;
            let mut steps = 0usize;
            // the NO-PROGRESS guard (the continuous task's safety net
            // against a model that "mols"): the plan's signature before
            // each step. If a step finishes and the plan is UNCHANGED
            // (the model did not update it — no sub-task moved to done,
            // no text changed), the model is not making real progress.
            // Two such steps in a row = the continuation STOPS and the
            // answer says the task is stuck (the user decides what to
            // do). This prevents a stuck model from burning 200 steps
            // without moving the plan.
            //
            // 5.80 (MEASURED 2026-12-24, Lysis): the signature guard
            // alone was DEFEATED — the model REPHRASES the in_progress
            // sub-task every step (MEASURED: "(makeDb, crypto, r
            // implicit any)" -> "(remove makeDb/db2, r: Record)"), so
            // the signature changed every step, the guard reset, and
            // the task spun 35+ steps without completing anything.
            // The second guard tracks the DONE COUNT (a sub-task that
            // actually moved to done): N consecutive steps with the
            // same done count = not finishing anything -> stop. The
            // done count cannot be rephrased
            let mut prev_sig: Option<String> = None;
            let mut no_progress = 0usize;
            let mut prev_done: Option<usize> = None;
            let mut no_done_progress = 0usize;
            while let Some(c) = &cwd {
                // read the plan ONCE (the progress + the next sub-task
                // the user sees in the feedback)
                let plan = plan_for(d, c).unwrap_or_default();
                if cancelled
                    || steps >= AUTO_CONTINUE_MAX_STEPS
                    || !plan_has_pending(&plan)
                {
                    break;
                }
                steps += 1;
                // the user sees WHAT the daemon is doing (the sub-task)
                // and the PROGRESS (done/total), not just "passo N"
                let done = plan_done_count(&plan);
                let total = plan.len();
                let next = plan_next_task(&plan).unwrap_or("?");
                d.log(&format!(
                    "{rid}: auto-continue: step {steps} — {next} ({done}/{total} done, {c})"
                ));
                if let Some(s) = stream {
                    let _ = s.sink.event(json!({
                        "t": "status",
                        "msg": format!("passo {steps}: {next}  ({done}/{total})")
                    }));
                }
                // the next step: a NEW ask (the same path as the chat:
                // tools, routes, session, plan). The continuation prompt
                // tells the model to keep working on the next pending
                // sub-task and only answer when the WHOLE task is done.
                //
                // IMPORTANT (the continuous task, option 1): the prompt
                // is written to be classified as COMPLEX by the router
                // (is_complex_question: >300 chars + keywords like
                // "analisar", "plano", "arquitetura"). With auto_model
                // ON, a SIMPLE prompt would be routed to the FAST model
                // (the cheap one) — which cannot carry a big task. The
                // continuation step MUST go to the preferred (the
                // remote, in the user's normal case), not the fast one.
                let cont_v = json!({
                    "pergunta": "CONTINUE the task: analisar e executar a próxima sub-tarefa pendente do CURRENT PLAN (no teu contexto). Atualiza o plano com a tool todo a cada passo (marca in_progress ao começar, done só depois de verificado com uma tool). Esta é uma tarefa complexa multi-passo com arquitetura definida pelo plano: continua o trabalho, não resumas, e só dá a resposta final quando a tarefa INTEIRA estiver completa. Verifica o progresso: o que já foi feito, o que falta, e executa o próximo passo pendente.",
                    "ctx": ctx_raw.clone(),
                    "cwd": c
                });
                // 5.80: continuation step (continuation=true) — does NOT
                // add to asks_active (the single top-level guard covers
                // the whole chain; see the counter's comment at entry)
                let (cont_payload, cont_status) =
                    handle_ask_core(d, &cont_v, rid, stream, true);
                if cont_status != 200 {
                    d.log(&format!(
                        "{rid}: auto-continue: step {steps} failed ({cont_status}) — stopping the continuation"
                    ));
                    break;
                }
                // the NO-PROGRESS check: did the step change the plan?
                // (the model updated a sub-task, or at least touched the
                // plan). If the plan is byte-for-byte the same as before
                // the step, the model did not make real progress
                let plan_after = plan_for(d, c).unwrap_or_default();
                let sig: String = plan_after
                    .iter()
                    .map(|t| format!("{:?}|{:?}", t.text, t.state))
                    .collect::<Vec<_>>()
                    .join("\n");
                if Some(sig.as_str()) == prev_sig.as_deref() {
                    no_progress += 1;
                    d.log(&format!(
                        "{rid}: auto-continue: step {steps} — NO PLAN PROGRESS ({no_progress} in a row)"
                    ));
                    if no_progress >= 2 {
                        // the model is moling: two steps in a row with
                        // the plan unchanged. Stop and say so (the user
                        // decides: give more context, change the model,
                        // or stop)
                        d.log(&format!(
                            "{rid}: auto-continue: STUCK (2 steps, no plan progress) — stopping the continuation, the user decides"
                        ));
                        if let Some(s) = stream {
                            let _ = s.sink.event(json!({
                                "t": "status",
                                "msg": "sem progresso no plano (2 passos seguidos) — parei. Diz-me como continuar (mais contexto, outro modelo, ou parar)"
                            }));
                        }
                        final_ans = format!(
                            "{}\n\n[O Nous parou a continuação automática: 2 passos seguidos sem progresso no plano. O modelo não actualizou as subtarefas. Diz-me como quer continuar — mais contexto, outro modelo, ou parar.]",
                            final_ans
                        );
                        break;
                    }
                } else {
                    no_progress = 0;
                }
                prev_sig = Some(sig);
                // 5.80: the DONE-COUNT no-progress guard (the
                // rephrase-proof one): did the step COMPLETE any
                // sub-task? Track the done count across steps. N
                // consecutive steps with the same done count = the
                // model is touching the plan (rephrasing the in_progress
                // text) but not FINISHING anything -> stop and say so.
                // The signature guard above resets on rephrase; this
                // one does not (the done count cannot be rephrased)
                let done_now = plan_done_count(&plan_after);
                if let Some(pd) = prev_done {
                    if done_now > pd {
                        no_done_progress = 0;
                    } else {
                        no_done_progress += 1;
                        d.log(&format!(
                            "{rid}: auto-continue: step {steps} — NO DONE PROGRESS ({no_done_progress}/{AUTO_CONTINUE_NO_PROGRESS_DONE_STEPS} in a row, done={done_now})"
                        ));
                        if no_done_progress >= AUTO_CONTINUE_NO_PROGRESS_DONE_STEPS {
                            d.log(&format!(
                                "{rid}: auto-continue: STUCK ({no_done_progress} steps, no sub-task completed) — stopping the continuation, the user decides"
                            ));
                            if let Some(s) = stream {
                                let _ = s.sink.event(json!({
                                    "t": "status",
                                    "msg": format!("sem subtarefas concluídas em {no_done_progress} passos — parei. Diz-me como continuar (mais contexto, outro modelo, ou parar)")
                                }));
                            }
                            final_ans = format!(
                                "{}\n\n[O Nous parou a continuação automática: {no_done_progress} passos seguidos sem concluir nenhuma subtarefa (o modelo actualiza o plano mas não termina nada). Diz-me como quer continuar — mais contexto, outro modelo, ou parar.]",
                                final_ans
                            );
                            break;
                        }
                    }
                }
                prev_done = Some(done_now);
                // accumulate the step's answer (the user sees ALL steps, not
                // just the last one — the complete history of the task)
                if let Some(a) = cont_payload.get("resposta").and_then(|x| x.as_str()) {
                    if final_ans.is_empty() {
                        final_ans = a.to_string();
                    } else {
                        final_ans = format!("{}\n\n{}", final_ans, a);
                    }
                }
                final_status = cont_payload
                    .get("status")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                final_ids = cont_payload
                    .get("claim_ids")
                    .and_then(|x| x.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|c| c.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
            }
            (
                // build 5.8: the TUI shows which brain answered
                // (transparency, like in the agents' proxy)
                // 5.18d: the canvas (the tool's artifact: the report's
                // pointer) — Null when the ask rendered nothing
                json!({
                    "resposta": final_ans,
                    // the chat's Markdown as sanitized HTML (the web
                    // shows this; the TUI keeps the text)
                    "resposta_html": crate::markdown::to_html(&final_ans),
                    "status": final_status,
                    "claim_ids": final_ids,
                    "cerebro": brain,
                    // the number of auto-continuation steps (0 = the
                    // task finished in the first ask; the TUI/panel can
                    // show "N steps")
                    "passos": steps,
                    "canvas": canvas.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or(J::Null)
                }),
                200,
            )
        } else {
            (
                json!({"error": error.unwrap_or_else(|| crate::lang::t(d.lang(), "falha_no_ask").to_string())}),
                500,
            )
        }
}
