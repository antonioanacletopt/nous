//! 5.52: the HTTP dispatch (the server loop's big if/else chain)
//! — extracted from daemon.rs (the modularization, see
//! docs/daemon-modularization.md). ZERO behavior change: the
//! routes and their order are byte-identical, the Daemon's
//! methods stay on the impl (the dispatch only calls them; the
//! private fields are visible to the child module). The route
//! handlers themselves (handle_stats, handle_login, ...) stay on
//! the Daemon impl for now (a later extraction, if needed)
use super::web;
use super::Daemon;
use crate::graph::claim_line_full;
use crate::raw::now_ts;
use crate::{arbitration, evals};
use serde_json::{json, Value as J};
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// The whole dispatch: the auth gate, the routes, the responses.
/// `d` is the daemon (the same Arc the server loop holds)
pub(super) fn dispatch(d: &Arc<Daemon>, mut request: tiny_http::Request) {
        let url = request.url().to_string();
        let path = url.split('?').next().unwrap_or("").to_string();
        let is_post = request.method().to_string() == "POST";
        // 5.17 remote: the API gate. The house is now reachable from the
        // internet (the Cloudflare tunnel forwards to 127.0.0.1), so every
        // /v1/* route demands the shared token — by `Authorization: Bearer
        // <token>` (the CLI, any API client) or the `nous_token` cookie
        // (the browser, set at /login). No exceptions, no heuristics: the
        // same rule applies to the owner on this machine and to the phone
        // over the tunnel. Only the login door (/, /login, /logout) and
        // the public /health probe are ungated (a health endpoint is
        // conventionally open; it exposes no secret and allows no action).
        if path.starts_with("/v1/") && !d.api_auth_ok(&request) {
            Daemon::respond_json(
                request,
                json!({"error": crate::lang::t(d.lang(), "token_necessario")}),
                401,
            );
            return;
        }
        if url.starts_with("/v1/lint") {
            d.handle_lint(request);
            return;
        }
        // 5.17 remote: the browser door (the phone opens the hostname).
        // These are not /v1/* routes, so they are never gated.
        if !is_post && path == "/" {
            d.handle_root(request);
            return;
        }
        if is_post && path == "/login" {
            d.handle_login(request);
            return;
        }
        if !is_post && path == "/logout" {
            d.handle_logout(request);
            return;
        }
        // the public pages (data/public/<name>.html): the links of the
        // Google OAuth consent screen, reached through the tunnel.
        // 5.67: the strict CSP (no scripts — they were sanitized on
        // write, and the policy keeps it that way)
        if !is_post && path.starts_with("/public/") {
            let name = &path["/public/".len()..];
            let r = match crate::pages::public_page(&d.data_dir, name) {
                Some(html) => Daemon::html_response(html, 200, Some(crate::webauth::CSP_STRICT)),
                None => Daemon::html_response("not found".to_string(), 404, None),
            };
            request.respond(r).ok();
            return;
        }
        // the chat's diagram library (a static file, no secret: the
        // page loads it only when an answer has a diagram)
        if !is_post && path == "/static/mermaid.js" {
            let mut r = tiny_http::Response::from_data(web::MERMAID_JS.to_vec());
            for (k, v) in [
                ("Content-Type", "application/javascript; charset=utf-8"),
                ("Cache-Control", "public, max-age=604800, immutable"),
            ] {
                if let Ok(h) = tiny_http::Header::from_bytes(k.as_bytes(), v.as_bytes()) {
                    r = r.with_header(h);
                }
            }
            request.respond(r).ok();
            return;
        }
        if is_post && url == "/v1/chat/completions" {
            // v8 (step 2): the context can come in a header before reading
            // the body (reading the body consumes the reader)
            let hdr_context = request
                .headers()
                .iter()
                .find(|h| h.field.as_str().to_ascii_lowercase() == "x-nous-context")
                .map(|h| h.value.as_str().to_string());
            let mut body = String::new();
            if request.as_reader().read_to_string(&mut body).is_err() {
                return;
            }
            match serde_json::from_str::<J>(&body) {
                Ok(j) => {
                    // 7 (usage): the content-type follows the response
                    // (SSE when stream=true, otherwise JSON)
                    let (payload, ok, ctype) =
                        d.chat_completion(hdr_context.as_deref(), &j);
                    let status = if ok { 200 } else { 500 };
                    let header = tiny_http::Header::from_bytes(
                        &b"Content-Type"[..],
                        ctype.as_bytes(),
                    )
                    .expect("header estatico valido");
                    request
                        .respond(
                            tiny_http::Response::from_string(payload)
                                .with_status_code(status)
                                .with_header(header),
                        )
                        .ok();
                }
                Err(e) => {
                    let payload = json!({"error": crate::lang::tf1(d.lang(), "json_invalido", e.to_string())});
                    request
                        .respond(
                            tiny_http::Response::from_string(payload.to_string())
                                .with_status_code(400),
                        )
                        .ok();
                }
            }
        } else if url == "/v1/models" {
            // 8: "nous" = agent proxy (upstream + memory);
            // "nous-oracle" = the oracle (epistemic path)
            let payload = json!({
                "object": "list",
                "data": [
                    {"id": "nous", "object": "model", "owned_by": "nous"},
                    {"id": "nous-oracle", "object": "model", "owned_by": "nous"}
                ]
            });
            request.respond(tiny_http::Response::from_string(payload.to_string())).ok();
        } else if url == "/v1/status" {
            // the mobile/tablet's door: "how is the task running? does
            // it need my decision or authorization?" (the user's
            // standard: the user leaves the house, takes the phone,
            // and wants to know the status + authorize from the web).
            // GET: the status (asks active, tasks running, auths
            // pending with the reason)
            // 5.59: each pending item carries the REQUEST'S content
            // (the kind "t" + the payload: the cmd, the diff, the
            // choices) — the web renders the same card it would
            // have rendered in the stream, and answers from there
            // (POST /v1/auth or /v1/approval)
            let auths = d.pending_auths();
            let asks_active = d.asks_active.load(std::sync::atomic::Ordering::Relaxed);
            let task_running = d
                .task_running
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .map(|(id, _start)| json!({"id": id}));
            let payload = json!({
                "asks_activos": asks_active,
                "task_a_correr": task_running,
                // 5.80: autonomous mode (live flag) — the user's "I'm
                // going to sleep, decide for me". When on, commands
                // that would ask the user fail soft instead of blocking
                "autonomo": d.autonomous.load(std::sync::atomic::Ordering::Relaxed),
                "autorizacoes_pendentes": auths,
                // 5.71: the command running RIGHT NOW (the phone's
                // door: "is it working, or is it stuck since when?")
                "comandos_em_curso": d.cmd_now_json(),
                // 5.71b: the user's messages waiting to be injected
                // into the running work ("it arrived, read at the
                // next step" — the input is not lost)
                "na_fila": d.user_queue
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .len(),
                "resumo": if auths.is_empty() {
                    "no pending authorizations — the task is running".to_string()
                } else {
                    format!("{} authorization(s) pending — respond to continue", auths.len())
                }
            });
            request.respond(tiny_http::Response::from_string(payload.to_string())).ok();
        } else if is_post && url == "/v1/autonomous" {
            // 5.80: toggle AUTONOMOUS mode (the user's "I'm going to
            // sleep, decide for me"). Body optional: {"on": true|false};
            // no body / no field = TOGGLE. Live (no restart). The safe
            // direction: autonomous only changes how a WOULD-ASK
            // command is handled (fail soft, not block) — it never
            // auto-runs an unauthorized command
            let body = Daemon::read_body(&mut request);
            let current = d
                .autonomous
                .load(std::sync::atomic::Ordering::Relaxed);
            let new_val = match body {
                Some(b) => {
                    let v: serde_json::Value =
                        serde_json::from_str(&b).unwrap_or(serde_json::Value::Null);
                    v.get("on")
                        .and_then(|x| x.as_bool())
                        .unwrap_or(!current)
                }
                None => !current,
            };
            d.autonomous.store(new_val, std::sync::atomic::Ordering::Relaxed);
            d.log(&format!(
                "autonomous mode: {} (set via /v1/autonomous)",
                if new_val { "ON" } else { "OFF" }
            ));
            let payload = json!({
                "autonomo": new_val,
                "resumo": if new_val {
                    "modo autonomo LIGADO: comandos que pediam autorizacao falham suave (nao bloqueiam); o trabalho continua, o modelo adapta"
                } else {
                    "modo autonomo DESLIGADO: o fluxo normal (pede ao user) volta"
                }
            });
            let header = tiny_http::Header::from_bytes(
                &b"Content-Type"[..],
                &b"application/json"[..],
            )
            .expect("header estatico valido");
            request
                .respond(
                    tiny_http::Response::from_string(payload.to_string())
                        .with_header(header),
                )
                .ok();
        } else if is_post && url == "/v1/sleep" {
            // on-demand sleep: the daemon is the single writer of the graph,
            // so the CLI (and any client) dreams HERE. It returns
            // immediately (202) and the sleep runs on a background thread -
            // the state follows at /v1/stats ("a_dormir", "ultimo_sono").
            let (payload, status) = d.start_sleep_on_demand();
            let header = tiny_http::Header::from_bytes(
                &b"Content-Type"[..],
                &b"application/json"[..],
            )
            .expect("header estatico valido");
            request
                .respond(
                    tiny_http::Response::from_string(payload.to_string())
                        .with_status_code(status)
                        .with_header(header),
                )
                .ok();
        } else if is_post && url == "/v1/embed-warm" {
            // 7: fill the embed cache on a background thread (202)
            let (payload, status) = d.start_embed_warm();
            let header = tiny_http::Header::from_bytes(
                &b"Content-Type"[..],
                &b"application/json"[..],
            )
            .expect("header estatico valido");
            request
                .respond(
                    tiny_http::Response::from_string(payload.to_string())
                        .with_status_code(status)
                        .with_header(header),
                )
                .ok();
        } else if is_post && url == "/v1/ask" {
            // trail B: native CLI ask (status + answer + ids)
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_ask(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            // 5.17: the buffered ask's outcome in one line (status +
            // payload head) — the 5.17 500 came back as an ORPHAN (an
            // empty body from a dropped request, not from this handler):
            // when this line is absent for a request that got a 500,
            // the answer died BEFORE reaching the response (PANIC line
            // in the log)
            let dbg = payload.to_string();
            d.log(&format!(
                "v1/ask: status={status} len={} head={}",
                dbg.len(),
                dbg.chars().take(120).collect::<String>()
            ));
            Daemon::respond_json(request, payload, status);
        } else if is_post && path == "/v1/upload" {
            // 5.17.1: the phone's PDF door (the raw bytes in the body,
            // the name in ?nome=)
            d.handle_upload(request, &url);
        } else if is_post && url == "/v1/ask-stream" {
            // 5.10 (B): the ask IN STREAM (the TUI's door) — JSON
            // lines: {"t":"d","s"} (delta), {"t":"tool","name"},
            // {"t":"auth","id","cmd"}, {"t":"f","payload"} (end)
            let body = match Daemon::read_body(&mut request) {
                Some(b) => b,
                None => {
                    Daemon::respond_json(
                        request,
                        json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}),
                        400,
                    );
                    return;
                }
            };
            d.handle_ask_stream(request, &body);
        } else if url == "/v1/tarefas" {
            // 5.16t: the scheduled tasks — GET = the list (the TUI's
            // panel + the `tarefas` command); POST = management
            // ({"lido": true} / {"parar": "<id>"}). Any poll marks
            // the UI as open (the alerts' delivery uses this)
            d.ui_seen.store(now_ts(), Ordering::SeqCst);
            let (payload, status) = if is_post {
                match Daemon::read_body(&mut request) {
                    Some(b) => d.handle_tarefas_post(&b),
                    None => {
                        (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400)
                    }
                }
            } else {
                d.handle_tarefas_list()
            };
            Daemon::respond_json(request, payload, status);
        } else if is_post && url == "/v1/auth" {
            // 5.10 (A3): the user's answer to a shell authorization
            // request ({"id", "resposta": "s"|"sempre"|"n"})
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_auth(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if is_post && url == "/v1/approval" {
            // 5.16l: the user's answer to a paused tool call ({"id",
            // "escolha": "<index>" | "-1"=cancel}) — unblocks the
            // resolve_approval that retries with the choice
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_approval(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if is_post && url == "/v1/cancel" {
            // 5.10 (B): the TUI's Esc — stop the streaming ask
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_cancel(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if is_post && url == "/v1/queue" {
            // 2026-12-20: the TUI's queue — the user's messages sent while
            // the brain is busy. The daemon reads them when the model is
            // "thinking" (making tool-calls) and injects corrections/hints
            // into the prompt immediately (without waiting for the task to
            // finish)
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_queue(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if is_post && url == "/v1/proc" {
            // 5.12 (P1.1): the table of background processes
            // ({"id"} — no id = table; with id = state + output)
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_proc(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if is_post && url == "/v1/proc/kill" {
            // 5.12 (P1.1): kill a background process
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_proc_kill(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if is_post && url == "/v1/diff" {
            // 5.10 (A4): what the ask changed (snapshot vs disk)
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_diff(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if is_post && url == "/v1/revert" {
            // 5.10 (A4): undo the ask's changes (restore the
            // snapshots; deletes the rid's directory)
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_revert(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if is_post && url == "/v1/web" {
            // build 5.6: the web as a source of memory
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_web(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if is_post && url == "/v1/memoria/ficheiro" {
            // build 5.14: the local file as a source of memory
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_memory_file(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if !is_post && url == "/v1/memoria/ficheiros" {
            // build 5.14: the .md files in memory (the `memoria` command)
            let payload = d.handle_memory_files();
            request
                .respond(tiny_http::Response::from_string(payload.to_string()))
                .ok();
        } else if is_post && url == "/v1/canvas" {
            // trail B: on-demand canvas (smiley + greeting)
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_canvas(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if is_post && url == "/v1/run" {
            // trail B: run command (only with approved=true)
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_run(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if is_post && url == "/v1/backup" {
            // build 4: the guard's backup (the user chose
            // "the system does it")
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_backup(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if is_post && url == "/v1/policy" {
            // build 2 (g): the action policy — does the command have
            // an exception in the graph? Deterministic (zero LLM) and
            // fail-closed: graph error = not authorized (ask)
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_policy(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if is_post && url == "/v1/rules/add" {
            // build 2 (g): the user's "always" at the moment of
            // approving creates the exception (claim in the graph)
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_rule_add(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if is_post && url == "/v1/agent/step" {
            // build 2: one step of the agent loop — 1 call to the
            // brain with the task + transcript; returns the
            // decision (action | end) already parsed in code
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_agent_step(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if is_post && url == "/v1/agent/review" {
            // build 3: the review panel (heavy tasks) — two models
            // different from the author, in parallel, only show the
            // doubts (the last word is the user's)
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_agent_review(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if url.starts_with("/v1/claims") {
            // detailed line for the user (sensitivity + times);
            // the LLM prompt uses the slim claim_line. `?id=` = one claim
            // by id (the list only reaches the most recent); `?limit=`
            // widens the list (max 100k = everything).
            let q = url.split('?').nth(1).unwrap_or_default();
            let id = q
                .split('&')
                .find_map(|kv| kv.strip_prefix("id="))
                .map(str::to_string);
            let limit: usize = q
                .split('&')
                .find_map(|kv| kv.strip_prefix("limit="))
                .and_then(|v| v.parse().ok())
                .unwrap_or(1000)
                .min(100_000);
            let payload = match id.as_deref().filter(|s| !s.is_empty()) {
                Some(cid) => match d.graph.claim(cid) {
                    Ok(Some(c)) => json!({"object": "item", "claim": claim_line_full(&c)}),
                    Ok(None) => json!({"error": crate::lang::t(d.lang(), "claim_nao_encontrada")}),
                    Err(e) => json!({"error": crate::lang::tf1(d.lang(), "grafo_erro", e.to_string())}),
                },
                None => {
                    let claims = d.graph.list_claims(limit).unwrap_or_default();
                    let lines: Vec<String> =
                        claims.iter().map(claim_line_full).collect();
                    json!({"object": "list", "claims": lines})
                }
            };
            request.respond(tiny_http::Response::from_string(payload.to_string())).ok();
        } else if url == "/v1/sources" {
            // the registered sources with the reliability score (0..1):
            // it is the score that new claims inherit in sleep
            let sources = d.graph.list_sources().unwrap_or_default();
            let payload = json!({
                "sources": sources.iter().map(|s| json!({
                    "name": s.name,
                    "domain": s.domain,
                    "reliability": s.reliability
                })).collect::<Vec<_>>()
            });
            request.respond(tiny_http::Response::from_string(payload.to_string())).ok();
        } else if url.starts_with("/v1/relations") {
            // step 3: a claim's relations (both directions)
            let id = url
                .split('?')
                .nth(1)
                .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("id=")))
                .map(str::to_string)
                .unwrap_or_default();
            let payload = if id.is_empty() {
                json!({"error": crate::lang::t(d.lang(), "sem_id")})
            } else {
                match d.graph.relations(&id) {
                    Ok(v) => json!({
                        "id": id,
                        "relations": v.iter().map(|(o, k, rr)| {
                            json!({"claim": o, "tipo": k, "motivo": rr})
                        }).collect::<Vec<_>>()
                    }),
                    Err(e) => json!({"error": crate::lang::tf1(d.lang(), "grafo_erro", e.to_string())}),
                }
            };
            request.respond(tiny_http::Response::from_string(payload.to_string())).ok();
        } else if url == "/v1/model-catalog" {
            // build 3: the PROVIDER's model catalog fresh
            // (forced refresh of GET /models). Do not confuse with
            // the OpenAI contract /v1/models (which lists "nous").
            // No upstream = explicit error
            let payload = match d.models.as_ref() {
                Some(r) => {
                    let rres = r.refresh();
                    if let Err(e) = &rres {
                        d.log(&format!("models: refresh failed: {e}"));
                    }
                    let mut v = r.json();
                    v["renovacao_ok"] = json!(rres.is_ok());
                    if let Err(e) = rres {
                        v["erro_renovacao"] = json!(e.to_string());
                    }
                    v
                }
                None => json!({"erro": crate::lang::t(d.lang(), "sem_upstream_config")}),
            };
            request
                .respond(tiny_http::Response::from_string(payload.to_string()))
                .ok();
        } else if !is_post && path == "/v1/financas" {
            // 5.17e: the month's finances (the TUI's `financas` door +
            // any API client, e.g. the phone over the tunnel): the
            // SHORT summary. `?mes=YYYY-MM` (without it, the current
            // month). The numbers are the code's (the db), never the
            // model's
            let q = url.split('?').nth(1).unwrap_or_default();
            let mes = q
                .split('&')
                .find_map(|kv| kv.strip_prefix("mes="))
                .map(str::to_string)
                .filter(|m| !m.is_empty());
            // 6.2: the summary lives in the financas plugin
            let (payload, status) = {
                let reg = d.plugins.lock().unwrap_or_else(|x| x.into_inner());
                match reg.find_plugin("financas") {
                    Some(lp) => {
                        let db_ffi = reg.db_ffi();
                        let penv = crate::plugins::PluginEnv {
                            data_dir: &d.data_dir,
                            db: db_ffi.as_ref(),
                            log: &|s| d.log(s),
                            vault: None,
                        };
                        let mut a = serde_json::Map::new();
                        if let Some(m) = &mes {
                            a.insert("mes".to_string(), json!(m));
                        }
                        let res = lp.call("fin_summary", &serde_json::Value::Object(a), &penv);
                        match res {
                            crate::plugins::PluginResult::Material(t) | crate::plugins::PluginResult::Empty(t) => {
                                match serde_json::from_str::<serde_json::Value>(&t) {
                                    Ok(v) => (v, 200),
                                    Err(e) => (json!({"error": format!("plugin parse: {e}")}), 500),
                                }
                            }
                            crate::plugins::PluginResult::Error(t) => (json!({"error": t}), 400),
                        }
                    }
                    None => (
                        json!({"error": "the financas plugin is not loaded"}),
                        503,
                    ),
                }
            };
            Daemon::respond_json(request, payload, status);
        } else if !is_post
            && (path == "/v1/financas/relatorio" || path.starts_with("/v1/paginas/"))
        {
            // 5.38: the GENERIC page door — any tipo renders from its
            // files (data/templates/<tipo>/): the template, the data
            // sources (the toml) and the page's query parameters. A new
            // kind of page is a new folder; this door never changes.
            // /v1/financas/relatorio is the financial report's alias
            let tipo = if path == "/v1/financas/relatorio" {
                "relatorio_financeiro".to_string()
            } else {
                path.trim_start_matches("/v1/paginas/").to_string()
            };
            let params = crate::pages::parse_query(url.split('?').nth(1).unwrap_or_default());
            // the house's live state (the weekly report's data): the
            // daemon's own stats_payload, built per request (the page
            // is DYNAMIC — it reflects the house AS IT IS now)
            let house = d.stats_payload_pub();
            // 6.2: the fin.report/fin.summary sources resolve through the plugin
            let fin_source: Option<Box<crate::pages::FinSourceFn<'_>>> = {
                let f: Box<crate::pages::FinSourceFn<'_>> =
                    Box::new(|source: &str, p: &std::collections::BTreeMap<String, String>, now: &str| -> anyhow::Result<serde_json::Value> {
                    let reg = d.plugins.lock().unwrap_or_else(|x| x.into_inner());
                    let lp = reg.find_plugin("financas")
                        .ok_or_else(|| anyhow::anyhow!("the financas plugin is not loaded"))?;
                    let db_ffi = reg.db_ffi();
                    let penv = crate::plugins::PluginEnv {
                        data_dir: &d.data_dir,
                        db: db_ffi.as_ref(),
                        log: &|s| d.log(s),
                        vault: None,
                    };
                    let tool = if source == "fin.report" { "fin_report_data" } else { "fin_summary" };
                    let mut a = serde_json::Map::new();
                    if let Some(m) = p.get("mes").filter(|m| !m.is_empty()) {
                        a.insert("mes".to_string(), serde_json::json!(m));
                    }
                    if source == "fin.report" {
                        a.insert("now".to_string(), serde_json::json!(now));
                    }
                    let res = lp.call(tool, &serde_json::Value::Object(a), &penv);
                    match res {
                        crate::plugins::PluginResult::Material(t) | crate::plugins::PluginResult::Empty(t) => {
                            serde_json::from_str(&t).map_err(|e| anyhow::anyhow!("plugin parse: {e}"))
                        }
                        crate::plugins::PluginResult::Error(t) => Err(anyhow::anyhow!("{t}")),
                    }
                    });
                Some(f)
            };
            match crate::pages::render_house(&d.data_dir, d.db.as_ref(), &tipo, &params, Some(&house), fin_source.as_deref()) {
                Ok((html, ctx, nonce)) => {
                    // 5.30: the delivery log — what the client RECEIVED
                    d.log(&format!(
                        "pagina: {tipo} {} ({} bytes){}",
                        params
                            .iter()
                            .filter(|(k, _)| k.as_str() != "t" && k.as_str() != "r")
                            .map(|(k, v)| format!("{k}={v}"))
                            .collect::<Vec<_>>()
                            .join(" "),
                        html.len(),
                        ctx.pointer("/fin/mes_aberto")
                            .and_then(|m| m.as_str())
                            .map(|m| format!(" aberto={m}"))
                            .unwrap_or_default()
                    ));
                    // 5.67: the CSP with the render's nonce (empty on
                    // the sanitize path — then the page has no scripts
                    // to bless, and the policy still closes the rest)
                    let csp = crate::webauth::csp_header(
                        &nonce,
                    );
                    request.respond(Daemon::html_response(html, 200, Some(&csp))).ok();
                }
                Err(e) => {
                    let msg = format!("{e:#}");
                    let status = if msg.starts_with("template not found") || !crate::pages::valid_tipo(&tipo) {
                        404
                    } else {
                        500
                    };
                    d.log(&format!("pagina: {tipo} failed ({msg})"));
                    Daemon::respond_json(request, json!({"error": msg}), status);
                }
            }
        } else if url == "/v1/stats" {
            // 5.16t: the TUI's panel polls this every 10s - the
            // poll is the "the UI is open" signal (the alerts'
            // delivery delivers by canvas page only when no poll
            // came in the last 30s). 5.18d: the payload is built by
            // stats_payload() - /v1/painel reuses the same
            // construction (one payload, two doors)
            d.ui_seen.store(now_ts(), Ordering::SeqCst);
            let payload = d.stats_payload();
            request.respond(tiny_http::Response::from_string(payload.to_string())).ok();
        } else if url == "/v1/painel" {
            // 5.18d: the web's sidebar - the SAME panel lines as
            // the TUI: one render (tui::info_lines_from_data) fed
            // with the same payloads the TUI polls (/v1/stats +
            // /v1/tools). The web has no project/cwd (the global
            // session)
            let stats = d.stats_payload();
            let tools = json!({ "mcp": d.mcp.server_status() });
            let linhas = crate::tui::info_lines_from_data(&stats, &tools, "", "");
            // 5.19e: the styled rows (the web's sidebar draws the
            // label dim + the value in the state's color — the SAME
            // decision the TUI draws, panel_row). "linhas" stays
            // for the old clients (plain text)
            let linhas_stil: Vec<J> = linhas
                .iter()
                .filter(|l| !l.is_empty())
                .map(|l| {
                    let (lb, v, t) = crate::tui::panel_row(l);
                    json!({ "l": lb, "v": v, "t": t })
                })
                .collect();
            Daemon::respond_json(
                request,
                json!({ "linhas": linhas, "linhas_stil": linhas_stil }),
                200,
            );
        } else if url == "/v1/secrets" {
            // step 8: list secrets (metadata only - the value NEVER
            // leaves here; the invariant is the same as the LLM context's)
            let status = url
                .split('?')
                .nth(1)
                .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("status=")))
                .unwrap_or("");
            let secrets: Vec<_> = d
                .graph
                .list_claims(1000)
                .unwrap_or_default()
                .into_iter()
                .filter(|c| c.kind == "secret")
                .filter(|c| status.is_empty() || c.status == status)
                .collect();
            // 6.7: the vault's scope + audit (read WITHOUT decrypting —
            // works even with the vault locked; the value NEVER)
            let vmeta: std::collections::HashMap<String, crate::secrets::SecretMeta> = d
                .secrets
                .metadata()
                .unwrap_or_default()
                .into_iter()
                .map(|m| (m.id.clone(), m))
                .collect();
            let payload = json!({
                "secrets": secrets.iter()
                    .map(|c| {
                        let extra = vmeta.get(&c.id);
                        json!({
                            "id": c.id,
                            "estado": c.status,
                            "dominio": c.domain,
                            "texto": c.text,
                            "escopo": extra.map(|e| e.domain.clone()).unwrap_or_default(),
                            "ultimo_acesso": extra.map(|e| e.last_access).unwrap_or(0),
                            "acessos": extra.map(|e| e.access_count).unwrap_or(0)
                        })
                    })
                    .collect::<Vec<_>>()
            });
            request.respond(tiny_http::Response::from_string(payload.to_string())).ok();
        } else if url == "/v1/vault" {
            // 6.7: vault state (STATE ONLY — no values, no
            // secret count: zero info-leak before authenticating)
            let payload = json!({
                "modo": if d.secrets.mode() == crate::secrets::VaultMode::Passphrase { "passphrase" } else { crate::lang::t(d.lang(), "modo_aleatorio_v") },
                "bloqueado": d.secrets.is_locked(),
                "sessao_expira_em": d.secrets.session_expires_in()
            });
            request.respond(tiny_http::Response::from_string(payload.to_string())).ok();
        } else if is_post && url == "/v1/vault/unlock" {
            // 6.7: unlock (30min session). The error is generic:
            // it says neither whether there are secrets, how many, nor which ones.
            let (payload, status) = match Daemon::read_body(&mut request)
                .and_then(|b| serde_json::from_str::<J>(&b).ok())
            {
                Some(bj) => {
                    let pp = bj
                        .get("passphrase")
                        .and_then(|p| p.as_str())
                        .unwrap_or("")
                        .to_string();
                    if d.secrets.mode() != crate::secrets::VaultMode::Passphrase {
                        (json!({"erro": crate::lang::t(d.lang(), "cofre_sem_passphrase")}), 400)
                    } else if let Some(salt) =
                        crate::secrets::SecretStore::read_salt(&d.graph)
                    {
                        match d.secrets.unlock(&pp, &salt) {
                            // 5.65: the master's takeover (vault ->
                            // memory) + the migration of data/api-token
                            // (deleted only when verified equal)
                            Ok(()) => {
                                d.on_vault_unlocked();
                                (
                                    json!({
                                        "desbloqueado": true,
                                        "sessao_segundos": crate::secrets::SESSION_TTL_SECS
                                    }),
                                    200,
                                )
                            }
                            Err(e) => (json!({"erro": e.to_string()}), 401),
                        }
                    } else {
                        (
                            json!({"erro": crate::lang::t(d.lang(), "sem_salt")}),
                            409,
                        )
                    }
                }
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if is_post && url == "/v1/vault/rotate" {
            // 6.7: rotation = re-encrypt EVERYTHING. Random mode: new
            // key in the file. Passphrase mode: new salt in the graph
            // (the body has to bring the passphrase).
            let pp = Daemon::read_body(&mut request)
                .and_then(|b| serde_json::from_str::<J>(&b).ok())
                .and_then(|bj| bj.get("passphrase").and_then(|p| p.as_str()).map(String::from))
                .unwrap_or_default();
            let (payload, status) = match d.secrets.mode() {
                crate::secrets::VaultMode::Random => match d.secrets.rotate(None, None) {
                    Ok(()) => (
                        json!({"rotacionado": true, "modo": crate::lang::t(d.lang(), "rotacao_aleatorio")}),
                        200,
                    ),
                    Err(e) => (json!({"erro": e.to_string()}), 500),
                },
                crate::secrets::VaultMode::Passphrase => {
                    if pp.is_empty() {
                        (
                            json!({"erro": crate::lang::t(d.lang(), "rotacao_passphrase")}),
                            400,
                        )
                    } else {
                        match crate::secrets::rotate_passphrase(&d.graph, &d.secrets, &pp) {
                            Ok(()) => (
                                json!({"rotacionado": true, "modo": crate::lang::t(d.lang(), "rotacao_passphrase_v")}),
                                200,
                            ),
                            Err(e) => (json!({"erro": e.to_string()}), 401),
                        }
                    }
                }
            };
            Daemon::respond_json(request, payload, status);
        } else if is_post && url == "/v1/api-token/rotate" {
            // 5.65: rotate the house master (the owner's door; the
            // vault must be unlocked). The NEW value is returned ONCE
            // (the owner needs it to re-login the phone) — a
            // deliberate, logged exception to the values-never-leave
            // rule; the old value dies
            let (payload, status) = d.rotate_api_token();
            Daemon::respond_json(request, payload, status);
        } else if url == "/v1/gates" {
            // v5 + 4.5: level 1 gates (config) + level 2 (graph)
            // with the lifecycle state (proposed doxa / verified /
            // superseded)
            let l2: Vec<J> = d
                .graph
                .list_claims(400)
                .unwrap_or_default()
                .into_iter()
                .filter(|c| c.kind == "gate")
                .map(|c| json!({"id": c.id, "estado": c.status, "texto": c.text}))
                .collect();
            let payload = json!({
                "level1": d.gates.list_level1().iter()
                    .map(|(id, desc, on)| json!({"id": id, "descricao": desc, "ativo": on}))
                    .collect::<Vec<_>>(),
                "level2": l2
            });
            request.respond(tiny_http::Response::from_string(payload.to_string())).ok();
        } else if url.starts_with("/v1/traces") {
            // phase 1.2: last requests with the ids of the claims that
            // entered the prompt — "why it grounded (or not)"
            let limit = url
                .split('?')
                .nth(1)
                .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("limit=")))
                .and_then(|n| n.parse::<usize>().ok())
                .unwrap_or(20)
                .min(200);
            let payload = json!({"traces": d.traces.recent(limit)});
            request.respond(tiny_http::Response::from_string(payload.to_string())).ok();
        } else if !is_post && (path == "/v1/rasto" || path == "/v1/rasto.json") {
            // 5.70: the action trail (the tools the agent used, the
            // targets, the states, the outputs, the diffs of the
            // edits) — the user SEES what the agent did (the TUI's
            // /rasto + the web's canvas). The rasto's ring (the
            // daemon's memory: a restart clears it — the permanent
            // record is the daemon.log)
            let limit = url
                .split('?')
                .nth(1)
                .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("limit=")))
                .and_then(|n| n.parse::<usize>().ok())
                .unwrap_or(50)
                .min(crate::rasto::RASTO_KEEP);
            if path == "/v1/rasto.json" {
                let r = d.rasto.recent(limit);
                Daemon::respond_json(request, json!({"rasto": r}), 200);
            } else {
                // the HTML door (the web's canvas: the page's script
                // is re-blessed with the main page's nonce;
                // standalone: the nonce's CSP). A fixed page of the
                // house (in the binary, never the model's text)
                let nonce = crate::webauth::new_nonce();
                let csp = crate::webauth::csp_header(&nonce);
                let html = web::rasto_page(d.lang(), &nonce);
                request
                    .respond(Daemon::html_response(html, 200, Some(&csp)))
                    .ok();
            }
        } else if url.starts_with("/v1/debug/select") {
            // 7 (calibration): the retrieval WITHOUT the LLM — components per
            // candidate to see the margins (Daemon::debug_select)
            let q = url
                .split('?')
                .nth(1)
                .and_then(|s| s.split('&').find_map(|kv| kv.strip_prefix("pergunta=")))
                .map(url_decode)
                .unwrap_or_default();
            let limit = url
                .split('?')
                .nth(1)
                .and_then(|s| s.split('&').find_map(|kv| kv.strip_prefix("limit=")))
                .and_then(|n| n.parse::<usize>().ok())
                .unwrap_or(30)
                .min(100);
            let payload = if q.is_empty() {
                json!({"error": crate::lang::t(d.lang(), "falta_pergunta_param")})
            } else {
                d.debug_select(&q, limit)
            };
            request.respond(tiny_http::Response::from_string(payload.to_string())).ok();
        } else if url.starts_with("/v1/debug/semmax") {
            // 10 (calibration): raw semantic coverage (Daemon::
            // debug_semmax) — the gate threshold calibrates against this
            let q = url
                .split('?')
                .nth(1)
                .and_then(|s| s.split('&').find_map(|kv| kv.strip_prefix("pergunta=")))
                .map(url_decode)
                .unwrap_or_default();
            let payload = if q.is_empty() {
                json!({"error": crate::lang::t(d.lang(), "falta_pergunta_param")})
            } else {
                d.debug_semmax(&q)
            };
            request.respond(tiny_http::Response::from_string(payload.to_string())).ok();
        } else if url.starts_with("/v1/debug/ask") {
            // 7 (calibration): real ask to the brain with the eval's
            // parameters — reproduces a sample and returns the text
            // (Daemon::debug_ask). ctx default = the eval's.
            let q = url
                .split('?')
                .nth(1)
                .and_then(|s| s.split('&').find_map(|kv| kv.strip_prefix("pergunta=")))
                .map(url_decode)
                .unwrap_or_default();
            let ctx = url
                .split('?')
                .nth(1)
                .and_then(|s| s.split('&').find_map(|kv| kv.strip_prefix("ctx=")))
                .map(url_decode)
                .unwrap_or_else(|| "eval (golden set)".to_string());
            let payload = if q.is_empty() {
                json!({"error": crate::lang::t(d.lang(), "falta_pergunta_param")})
            } else {
                d.debug_ask(&q, &ctx)
            };
            request.respond(tiny_http::Response::from_string(payload.to_string())).ok();
        } else if url.starts_with("/v1/debug/cosine") {
            // 10f (calibration): cosine between two claim embeds
            // (Daemon::debug_cosine)
            let qs = url.split('?').nth(1).unwrap_or_default();
            let get = |k: &str| {
                qs.split('&')
                    .find_map(|kv| kv.strip_prefix(k))
                    .unwrap_or_default()
                    .to_string()
            };
            let (ida, idb) = (get("id_a="), get("id_b="));
            let payload = if ida.is_empty() || idb.is_empty() {
                json!({"error": crate::lang::t(d.lang(), "faltam_ids")})
            } else {
                d.debug_cosine(&ida, &idb)
            };
            request.respond(tiny_http::Response::from_string(payload.to_string())).ok();
        } else if url == "/v1/evals/golden" {
            // phase 1.3: the golden set (for the user to review/approve)
            let samples = evals::load_golden(&d.golden);
            let payload = json!({
                "path": d.golden.display().to_string(),
                "amostras": samples
            });
            request.respond(tiny_http::Response::from_string(payload.to_string())).ok();
        } else if is_post && url == "/v1/evals/run" {
            // phase 1.3: run the eval (background thread, like the sleep):
            // each sample is a real ask to the brain; the state follows
            // at /v1/evals/stats
            if !d.spawn_eval() {
                request
                    .respond(
                        tiny_http::Response::from_string(json!({"status": "a_correr"}).to_string())
                            .with_status_code(409),
                    )
                    .ok();
                return;
            }
            {
                let header = tiny_http::Header::from_bytes(
                    &b"Content-Type"[..],
                    &b"application/json"[..],
                )
                .expect("header estatico valido");
                request
                    .respond(
                        tiny_http::Response::from_string(json!({"status": "started"}).to_string())
                            .with_status_code(202)
                            .with_header(header),
                    )
                    .ok();
            }
        } else if url == "/v1/evals/stats" {
            let running = *d.eval_running.lock().unwrap_or_else(|e| e.into_inner());
            let last = d.last_eval.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let hist = d.graph.list_eval_runs(20).unwrap_or_default();
            let payload = json!({
                "a_correr": running,
                "ultimo": last,
                "historico": hist
                    .iter()
                    .map(|(id, ts, p, t, pr, ao)| {
                        json!({"id": id, "ts": ts, "passed": p, "total": t, "pass_rate": pr, "avg_overall": ao})
                    })
                    .collect::<Vec<_>>()
            });
            request.respond(tiny_http::Response::from_string(payload.to_string())).ok();
        } else if !is_post && url.starts_with("/v1/feedback") {
            // 4.1: recent feedback (Feedback nodes in the graph); with
            // ?ask_id=r12 only that ask's
            let ask_id = url
                .split('?')
                .nth(1)
                .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("ask_id=")))
                .map(str::to_string);
            let payload = match ask_id {
                Some(a) => match d.graph.find_feedback(&a) {
                    Ok(Some(f)) => json!({
                        "feedback": json!({
                            "id": f.id, "ask_id": f.ask_id, "ts": f.ts,
                            "action": f.action, "reason": f.reason, "edited": f.edited
                        })
                    }),
                    Ok(None) => json!({"feedback": null, "ask_id": a}),
                    Err(e) => json!({"error": crate::lang::tf1(d.lang(), "grafo_erro", e.to_string())}),
                },
                None => {
                    let fbs = d.graph.list_feedback(20).unwrap_or_default();
                    json!({
                        "feedback": fbs.iter().map(|f| json!({
                            "id": f.id, "ask_id": f.ask_id, "ts": f.ts,
                            "action": f.action, "reason": f.reason, "edited": f.edited
                        })).collect::<Vec<_>>()
                    })
                }
            };
            request.respond(tiny_http::Response::from_string(payload.to_string())).ok();
        } else if is_post && url == "/v1/feedback" {
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_feedback(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if !is_post && url == "/v1/sessoes" {
            // 5.19c: the GLOBAL session's list (the web's /sessoes) —
            // the segments between the saved markers (the /novo's
            // history). BEFORE the /v1/sessao's branch (it would
            // swallow this url as a history's query)
            Daemon::respond_json(request, d.handle_sessoes(), 200);
        } else if is_post && url == "/v1/sessao" {
            // 5.19c: the web's "back to a previous conversation" —
            // the marker moves to the segment's start (the session
            // that ends is saved for the next time)
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_sessao_restore(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if !is_post && url.starts_with("/v1/sessao") {
            // 5.12 (P2.2): the project's last turns — the TUI
            // RESTORES the conversation at startup (the user doesn't lose the
            // conversation if the TUI closes/crashes). ?cwd= filters by
            // project (the SAME criterion as the session); absent = the
            // last global ones. Read-only; cap of 20 turns
            let cwd = url
                .split('?')
                .nth(1)
                .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("cwd=")))
                .map(url_decode);
            let turns = d.session_history(cwd.as_deref(), 20);
            let payload = json!({
                "trocas": turns.iter().map(|(q, a)| json!({
                    "pergunta": q, "resposta": a
                })).collect::<Vec<_>>()
            });
            request.respond(tiny_http::Response::from_string(payload.to_string())).ok();
        } else if is_post && url == "/v1/sessao/nova" {
            // 5.13 (new session): the /novo — restarts the conversation of the
            // project (the CWD). The marker goes into the graph's meta;
            // the previous turns leave the model's context and the
            // TUI restore. Memory (claims) is untouched: the
            // session is the conversation, memory is the graph
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_session_new(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if url == "/v1/conflicts" {
            // 4.4: open CONTRADICTS pairs (deterministic scan,
            // zero LLM) — "which one rules?" for the user
            let payload = match arbitration::open_pairs(&d.graph) {
                Ok(pairs) => json!({
                    "abertos": pairs.iter().map(|p| json!({
                        "a": json!({"id": p.a.id, "texto": p.a.text, "estado": p.a.status, "score": p.a.score, "fonte": p.a.source}),
                        "b": json!({"id": p.b.id, "texto": p.b.text, "estado": p.b.status, "score": p.b.score, "fonte": p.b.source}),
                        "pergunta": arbitration::question(p)
                    })).collect::<Vec<_>>()
                }),
                Err(e) => json!({"error": crate::lang::tf1(d.lang(), "grafo_erro", e.to_string())}),
            };
            request.respond(tiny_http::Response::from_string(payload.to_string())).ok();
        } else if is_post && url == "/v1/conflicts/resolve" {
            // 4.4: the user picks the winner (full operation)
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_conflict_resolve(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if is_post && url.starts_with("/v1/gates/") {
            // 4.5: lifecycle of the level 2 gates (add/approve/fix)
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_gate_op(&url, &b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if !is_post && url == "/v1/core_memory" {
            // 6.2: the core memory block (text + version +
            // history for rollback)
            let m = d.core.load().unwrap_or_default();
            let payload = json!({
                "texto": m.text,
                "versao": m.version,
                "atualizado": m.updated,
                "historico": m.history.iter().map(|h| json!({
                    "versao": h.version, "ts": h.ts,
                    "chars": h.text.chars().count() as u64
                })).collect::<Vec<_>>()
            });
            request.respond(tiny_http::Response::from_string(payload.to_string())).ok();
        } else if is_post && url == "/v1/core_memory" {
            // 6.2: set | replace | rollback (single writer = the home;
            // the sleep refills the empty block between operations)
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_core_op(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if !is_post && url == "/v1/entities" {
            // 6.3: the alias table (read-only; writing = POST)
            let ents = d.entities.load().unwrap_or_default();
            let payload = json!({
                "total": ents.len(),
                "entidades": ents.iter().map(|e| json!({
                    "canonical": e.canonical, "aliases": e.aliases, "ts": e.ts
                })).collect::<Vec<_>>()
            });
            request.respond(tiny_http::Response::from_string(payload.to_string())).ok();
        } else if is_post && url == "/v1/entities" {
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_entities_op(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if !is_post && url == "/v1/cache" {
            // 6.4: view the cache (answers in the token version — the
            // secret value never leaves here, as in the whole system)
            let cf = d.cache.load().unwrap_or_default();
            let payload = json!({
                "geracao": cf.gen,
                "total": cf.entries.len(),
                "entradas": cf.entries.iter().map(|e| json!({
                    "pergunta": e.question,
                    "resposta": e.answer,
                    "claim_ids": e.claim_ids,
                    "ts": e.ts,
                    "hits": e.hits
                })).collect::<Vec<_>>()
            });
            request.respond(tiny_http::Response::from_string(payload.to_string())).ok();
        } else if is_post && url == "/v1/cache" {
            // 6.4: clear the cache (derived: regenerates on the next asks)
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => {
                    let op = serde_json::from_str::<J>(&b)
                        .ok()
                        .and_then(|v| {
                            v.get("op").and_then(|x| x.as_str()).map(|s| s.to_string())
                        })
                        .unwrap_or_default();
                    if op == "clear" {
                        let cleared = d.cache.load().map(|c| c.entries.len()).unwrap_or(0);
                        d.cache.clear();
                        (json!({"ok": true, "limpas": cleared}), 200)
                    } else {
                        (json!({"error": crate::lang::t(d.lang(), "op_clear_desconhecida")}), 400)
                    }
                }
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if !is_post && url == "/v1/tools" {
            // build 5.7: the brain's tools (builtin + MCP) + the
            // state of the MCP servers — read-only, the user sees what
            // the brain has at its disposal
            let defs = d.tool_defs();
            // 5.64: the MCP tools' readOnlyHint (the server's own
            // declaration — the data the 5.64 default-deny gate uses)
            // is visible to the user: the panel shows which tools run
            // free and which ask. Builtins are absent from the map
            // (their own gates govern them)
            let ro: std::collections::HashMap<&str, Option<bool>> = d
                .mcp
                .tools()
                .iter()
                .map(|t| (t.name.as_str(), t.read_only_hint))
                .collect();
            let payload = json!({
                "ferramentas": defs.iter().map(|dd| {
                    let f = &dd["function"];
                    let nome = f["name"].as_str().unwrap_or("");
                    json!({
                        "nome": nome,
                        "descricao": f["description"],
                        "so_leitura": ro.get(nome).cloned().flatten()
                    })
                }).collect::<Vec<_>>(),
                "mcp": d.mcp.server_status()
            });
            Daemon::respond_json(request, payload, 200);
        } else if !is_post && url == "/v1/mcp" {
            // 5.19c: the MCP's servers' state (the web's /mcp) —
            // the same data as /v1/tools (the user's door, shorter)
            Daemon::respond_json(request, json!({"mcp": d.mcp.server_status()}), 200);
        } else if !is_post && url == "/v1/subagents" {
            // 5.54: the sub-agents (the 2 fixed + the configurable from
            // data/subagents/). The web's /subagents panel lists them
            let reg = d.subagents.lock();
            let subs: Vec<J> = reg
                .all()
                .iter()
                .map(|s| {
                    json!({
                        "nome": s.name,
                        "descricao": s.description,
                        "ferramentas": s.tools,
                        "fixo": s.fixed,
                        "rodadas": s.max_rounds,
                        "modelo": s.model,
                    })
                })
                .collect();
            Daemon::respond_json(request, json!({"subagents": subs}), 200);
        } else if !is_post && url == "/v1/terminais" {
            // 5.54: the terminal's panel (READ-ONLY). The user SEES
            // what is running (the background processes: the command,
            // the live output, the state, the elapsed) — like the
            // OpenCode's "Terminals". No kill, no interact: the panel
            // is read-only (a bug there cannot kill a process)
            let procs = d.procs.list();
            Daemon::respond_json(request, json!({"terminais": procs}), 200);
        } else if is_post && url == "/v1/mcp" {
            // 5.19c: the runtime switch (the web's /mcp on|off)
            let (payload, status) = match Daemon::read_body(&mut request) {
                Some(b) => d.handle_mcp_op(&b),
                None => (json!({"error": crate::lang::t(d.lang(), "corpo_ilegivel")}), 400),
            };
            Daemon::respond_json(request, payload, status);
        } else if url == "/health" || url.starts_with("/health?") {
            // 5.5: health is COMPOSITION, not a boolean — each component
            // has its state (ok|degraded); the top one is the worst of them.
            // ?probe=1 also does the live probe on the brain (reaches the
            // upstream and checks the model; takes a few seconds).
            let pending = d
                .raw
                .total()
                .unwrap_or(0)
                .saturating_sub(d.graph.meta_value("raw_cursor").unwrap_or(0) as u64);
            let claims = d.graph.total_claims().unwrap_or(0);
            let graph_c = if d.graph.total_claims().is_ok() { "ok" } else { "degraded" };
            let raw = if d.raw.total().is_ok() { "ok" } else { "degraded" };
            // disk: write (and delete) a small file in the data
            // dir — a disk failure is only caught by touching the disk
            let disk_c = match std::fs::write(d.mpath.with_file_name(".health_check"), b"ok") {
                Ok(()) => {
                    std::fs::remove_file(d.mpath.with_file_name(".health_check")).ok();
                    "ok"
                }
                Err(_) => "degraded",
            };
            // llm (the brain): the state comes from the breaker (5.1)
            // and the per-operation tracker (phase 1) — without spending
            // a call per health check; the live probe is optional (?probe=1)
            let mut llm_c = "ok".to_string();
            let open = d.upstream.breaker().open_stages();
            let brain_dead = ["extract", "classify", "answer"]
                .iter()
                .any(|s| d.ops.is_unhealthy(s));
            if !open.is_empty() || brain_dead {
                llm_c = "degraded".to_string();
            }
            if url.contains("probe=1") {
                match d.upstream.ping() {
                    Ok(()) => {}
                    Err(e) => {
                        llm_c = "degraded".to_string();
                        d.log(&format!("health probe: brain (upstream): {e}"));
                    }
                }
            }
            // 6.6: the embed is shown as a component but does NOT count
            // toward all_ok: it is an OPPORTUNISTIC path (the retrieval does a
            // full lexical fallback); the embed dies without degrading the
            // ask, and the home doesn't turn red because of it
            let embed_c = d
                .embed
                .as_deref()
                .map(|e| if e.breaker().is_open("embed") { "degraded" } else { "ok" })
                .unwrap_or("ok");
            // 6.7: the locked vault is shown (the user sees why
            // the asks fail) but does NOT count toward all_ok: it is a
            // state CHOSEN by the owner (fail-closed), not a fault
            let vault_c = if d.secrets.is_locked() { "degraded" } else { "ok" };
            let all_ok = [graph_c, raw, disk_c, llm_c.as_str()]
                .iter()
                .all(|c| *c == "ok");
            let payload = json!({
                "status": if all_ok { "ok" } else { "degraded" },
                "components": {
                    "grafo": graph_c,
                    "raw": raw,
                    "disco": disk_c,
                    "llm": llm_c,
                    "embed": embed_c,
                    "vault": vault_c
                },
                "breaker": {
                    "abertos": open,
                    "aberturas_totais": d.upstream.breaker().opens_total()
                },
                "model": d.upstream.model.clone(),
                "pending_raw": pending,
                "claims": claims
            });
            request.respond(tiny_http::Response::from_string(payload.to_string())).ok();
        } else {
            request
                .respond(
                    tiny_http::Response::from_string(json!({"error": crate::lang::t(d.lang(), "rota_desconhecida")}).to_string())
                        .with_status_code(404),
                )
                .ok();
        }
}
/// 7 (debug): minimal percent-decode of the query params
/// (PT accents, spaces) — only what the browser/PowerShell send
pub fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                match ((b[i + 1] as char).to_digit(16), (b[i + 2] as char).to_digit(16)) {
                    (Some(hi), Some(lo)) => {
                        out.push((hi * 16 + lo) as u8);
                        i += 2;
                    }
                    _ => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
