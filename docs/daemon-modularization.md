# Daemon.rs Modularization — Design

## Current state
- daemon.rs: 15,500 lines, 284 functions
- Already extracted: web.rs (38k), tool_impls.rs (83k), tests.rs (157k)
- Remaining in daemon.rs: the Daemon struct, its impl blocks,
  and ~100 free functions (pure helpers + HTTP handlers)

## Status (5.52)

- DONE: daemon/sessions.rs (the pure session functions)
- DONE: daemon/prompt.rs (the prompt's pieces)
- DONE: daemon/http.rs (the dispatch: the server loop's if/else chain;
  the routes are byte-identical; the url_decode moved with it)
- DONE: daemon/ask.rs (the ask's core: handle_ask_core — the chat's
  door, /v1/ask and /v1/ask-stream; byte-identical, self->d)
- DONE: daemon/proxy.rs (the proxy's ask: chat_completion +
  agent_proxy — the /v1/chat/completions path; the free functions
  stay in the daemon)
- the modularization is DONE (the plan's 3 extractions: http.rs,
  ask.rs, proxy.rs)

## Proposed extraction (safe, no behavior change)

### 1. daemon/sessions.rs (~300 lines)
The pure session functions:
- session_recent_block
- session_matches
- session_active
- sessoes_listar
- session_messages
- SESSION_HEADER, SESSION_RECENT_LIMIT
- shared_tail_sections
- ctx_with_cwd
- compact_session (the method on Daemon, moved to an
  associated function that takes &Daemon)

Dependency: crate::raw::RawEntry, crate::secrets::SecretStore,
crate::lang. Zero Daemon state beyond what's passed as args.

### 2. daemon/http.rs (~400 lines)
The HTTP request dispatch (the big if/else chain in the
server loop) + the route handlers that are thin wrappers:
- handle_stats, handle_feedback, handle_sessoes,
  handle_sessao_restore, handle_web, handle_canvas,
  handle_alerts, handle_painel, handle_logout,
  handle_login, handle_static, handle_mermaid
- respond_json, read_body, rid_safe, url_decode

Dependency: tiny_http, serde_json, the Daemon methods
(called via &Arc<Daemon>).

### 3. daemon/prompt.rs (~400 lines)
The prompt builders (pure functions):
- prompt_template, epistemic_api, language_few_shot
- TAIL_INTERNET, SESSION_HEADER
- mandatory_tools_section, mandatory_nudge_text
- tool_truth_section
- asks_for_fin_report, asks_for_page_change,
  asks_for_real_image
- plain_truncate, cwd_from_context, cwd_norm

Dependency: crate::lang, crate::text. Zero Daemon state.

### 4. daemon/ask.rs (~600 lines)
The ask pipeline:
- handle_ask, handle_ask_core, handle_ask_stream
- AskParams, the ask_once function
- the upstream routing logic (route_upstream)
- the vision path (ask_vision)

Dependency: the Daemon state (graph, llm, secrets, gates,
ops, core, entities, cache, embed, etc.). This is the
hardest to extract because it touches the most state.

### 5. daemon/proxy.rs (~800 lines)
The agent proxy:
- agent_proxy, chat_tool_loop, finish_tool_call
- subagents_launch, subagent_run, subagent_loop
- upstream_call, stream_cancelled, env_block
- ToolLoopParams, SubCtx, StreamCtx, StreamSink, HttpSink,
  ValidatedSink
- the trace push, the route record, the quality feedback

Dependency: the Daemon state + the LLM upstream + the MCP.

## Order of extraction
1. prompt.rs (pure, zero state — safest)
2. sessions.rs (pure, zero state)
3. http.rs (thin wrappers, &Arc<Daemon>)
4. proxy.rs (the tool loop + the agent proxy)
5. ask.rs (the ask pipeline — last, most coupled)

## Invariants
- Zero behavior change (the tests must stay 610 pass)
- Zero warnings (build + clippy)
- Each extraction is a SEPARATE commit (bisectable)
- The pub use re-exports in daemon.rs stay (the callers
  don't change)
- CRLF on all .rs files
