/// Nous - P5 prototype of the Modelo Bebe project
///
/// Central loop (v3 + v6) without touching the weights yet:
///   ingest  -> RAW (append log)
///   sleep   -> extract, classify, contradict, preserve the false ones
///   ask     -> epistemic conversation (bench LLM + graph)
///   stats   -> the prototype's measurements
mod actionpol;
mod agentes;
mod anscache;
mod canary;
mod clip;
mod code_index;
mod comandos;
mod config;
mod copilot;
mod coremem;
mod daemon;
mod db;
mod diff;
mod eb;
mod fin;
pub mod plugin_scaffold;
pub mod plugins;
mod arbitration;
mod dedupe;
mod embed;
mod entities;
mod face;
mod evals;
mod feedback;
mod filter;
mod fstools;
mod gates;
mod graph;
mod graph_edges;
mod guardrails;
mod intent;
mod lang;
mod lint;
mod llm;
mod markdown;
mod metrics;
mod migrate;
mod mcp;
mod mcpcat;
mod modelrouter;
mod neverlose;
mod notify_channel;
mod pages;
mod providers;
mod raw;
mod rasto;
mod retrieval;
mod retrieval_tuning;
mod secrets;
mod sleep;
mod summaries;
mod subagents;
mod sysmon;
mod telemetry;
mod tasks;
mod taskrules;
mod tunnel;
mod text;
mod topics;
mod trabalhos;
mod tools;
mod tui;
mod verdict;
mod webauth;
mod webmd;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use crate::lang::{cf1, cf2, cf3, ct, fill, wire_state, wire_tag};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::io::Read as _;
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(
    name = "nous",
    version,
    about = "Nous - P5 prototype: a graph memory that classifies, contradicts and keeps the false"
)]
struct Cli {
    #[arg(long, global = true, default_value = "config.toml")]
    config: String,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create the graph, RAW and metrics
    Init,
    /// Register a source with its reliability score (0..1)
    AddSource {
        name: String,
        #[arg(long)]
        domain: Option<String>,
        #[arg(long, default_value_t = 0.5)]
        reliability: f64,
    },
    /// Put text in the RAW buffer (or read from stdin)
    Ingest {
        #[arg(long)]
        source: String,
        #[arg(long)]
        text: Option<String>,
        /// v8 (step 2): context of where the text comes from
        /// (e.g.: "project 'AI - Studies'")
        #[arg(long)]
        context: Option<String>,
    },
    /// Process the pending RAW (extract, classify, mark the false ones)
    Sleep,
    /// List the graph's claims
    Claims {
        #[arg(long)]
        status: Option<String>,
    },
    /// View a claim by id (full text, even outside the first
    /// 1000 of the list)
    Claim { id: String },
    /// Delete a claim from the graph (manual cleanup by the user)
    Forget { id: String },
    /// Graph dedupe by origin (neo4j_id from the migration): pure
    /// duplicates are deleted (the oldest stays), versions become
    /// superseded (the most recent stays). Idempotent, zero LLM. The
    /// daemon must be stopped (single writer)
    Dedupe {
        /// report only, no writing
        #[arg(long)]
        dry_run: bool,
    },
    /// Change a claim's status (manual correction; e.g.: restore a
    /// superseded one that sleep marked by mistake)
    SetStatus { id: String, status: String },
    /// Create a claim directly in the graph (manual curation by the
    /// user, deterministic, zero LLM — the complement of forget/
    /// set-status, which only deleted/changed). E.g.: consolidate a
    /// user rule that sleep's extraction had fragmented. The
    /// daemon must be stopped (single writer); after the add,
    /// run `embed-warm` so the claim has a vector on the semantic path
    #[command(name = "claim-add")]
    ClaimAdd {
        /// the claim's text
        text: String,
        /// domain (default "geral" = cross-cutting across projects)
        #[arg(long, default_value = "geral")]
        domain: String,
        /// type (fact|preference|decision|lesson|cost); default
        /// "preference" (user's rule/style)
        #[arg(long, default_value = "preference")]
        kind: String,
        /// source (default "user" — the owner's word)
        #[arg(long, default_value = "user")]
        source: String,
        /// status (default "verified" = enters the ranking right away)
        #[arg(long, default_value = "verified")]
        status: String,
        /// score 0..1 (default 1.0 — the user's word is maximal)
        #[arg(long, default_value_t = 1.0)]
        score: f64,
        /// attributes (JSON; default "{}") — for records that the
        /// system looks up by marker (e.g.: the identity
        /// record, attrs {"tipo":"identidade","username":"..."})
        #[arg(long, default_value = "{}")]
        attrs: String,
    },
    /// View a claim's relations (both directions, any type)
    Relates { id: String },
    /// List secrets (metadata only - the value is never shown)
    Secrets {
        #[arg(long)]
        status: Option<String>,
    },
    /// Rotate a secret: new value + SUPERSEDES (deterministic,
    /// no LLM). The old one becomes superseded and stays decryptable
    /// for questions about the past (v8: two temporalities)
    #[command(name = "secret-rotate")]
    SecretRotate { id: String, new: String },
    /// Destroy a secret's value in the vault (the claim remains; the
    /// value is no longer recoverable - "revoked")
    #[command(name = "secret-revoke")]
    SecretRevoke { id: String },
    /// 6.7: the vault's master passphrase:
    /// status | enable | unlock | rotate (the passphrase goes in
    /// --passphrase). enable is the one-way transition random ->
    /// passphrase (with the daemon stopped): creates the salt in the graph
    /// and re-encrypts everything. After that the daemon starts LOCKED
    /// and the 30min session opens with unlock
    #[command(name = "vault")]
    Vault {
        /// status | enable | unlock | rotate | list | get <id> | delete <id>
        op: String,
        #[arg(long)]
        passphrase: Option<String>,
        /// the secret's id (for the `get` op)
        #[arg(long)]
        id: Option<String>,
    },
    /// 5.67 (the decision 6): the WEB DOOR (user + password -> a
    /// revocable session). `set` writes the argon2id hash (the password
    /// never sits on disk) and kills every live session (a rotation);
    /// `status` shows the user and the live sessions (never the hash).
    /// Works with the daemon running (the file is the source of truth)
    #[command(name = "auth")]
    Auth {
        /// set | status
        op: String,
        /// the web user (for `set`)
        #[arg(long)]
        user: Option<String>,
        /// the web password (for `set` — never printed, never stored
        /// in the clear)
        #[arg(long)]
        pass: Option<String>,
    },
    /// 7: warmup of the embeds cache (the daemon runs in a background
    /// thread; resumable — what already went up is skipped)
    EmbedWarm,
    /// 7: migrate the RAG knowledge layer (Neo4j) into this
    /// graph: <path> is the export folder (neo4j_nodes.json,
    /// neo4j_supersedes.json, neo4j_entities.json). The daemon must be
    /// stopped (single writer). Deterministic, zero LLM
    Migrate { path: String },
    /// View the gates (v5): level 1 in config, level 2 in the graph
    Gates,
    /// 5.58: the topic focus per conversation (active / parked /
    /// resolved + the claims discovered under each). The graph keeps
    /// everything; this shows what is out of each conversation's context
    Topics,
    /// build 2 (g): the action policy — the exceptions in the graph
    /// (what stays auto-approved). By default EVERYTHING asks for
    /// authorization; exceptions only grow via the "sempre" (always)
    /// at approval time
    Rules,
    /// build 3: the upstream's model list fresh (GET /models
    /// from the provider, forced refresh) + declared capabilities +
    /// per-model metrics (success, failures, latency, breaker)
    Models,
    /// build 4: per-user installer (no administrators): copies the
    /// exe to %LOCALAPPDATA%\Programs\nous, adds the directory to the
    /// user's PATH, creates the default config in %LOCALAPPDATA%\Nous
    /// (from ./config.toml or config.example.toml) and registers the
    /// daemon's auto-start on logon (Task Scheduler; the daemon
    /// has the guard "one already exists = exit"). After that: `nous`
    /// works from any directory (no arguments = the chat)
    Install,
    /// Add a level 2 gate (behavior rule that the
    /// bebe follows; can add, never relaxes level 1).
    /// 4.5: born PROPOSED (outside the prompt) until `gate-approve`
    #[command(name = "gate-add")]
    GateAdd {
        text: String,
        /// bypass the anti-duplicate guard
        #[arg(long)]
        force: bool,
    },
    /// 4.5: approve a proposed gate (becomes verified and enters
    /// the bebe's prompt)
    #[command(name = "gate-approve")]
    GateApprove { id: String },
    /// 4.5: correct a gate — new version; the old one becomes
    /// superseded (never deleted)
    #[command(name = "gate-fix")]
    GateFix { id: String, text: String },
    /// 4.1: feedback on an ask (the key is the response's "nous_ask_id"):
    /// accept | reject | edit. reject/edit with --reason or --edited
    /// become an error log + a golden sample (4.2/4.3)
    #[command(name = "feedback")]
    Feedback {
        ask_id: String,
        /// accept | reject | edit
        action: String,
        /// reason for the rejection (the user's words; enters the prompt)
        #[arg(long)]
        reason: Option<String>,
        /// correction text (action=edit)
        #[arg(long)]
        edited: Option<String>,
    },
    /// 4.4: open contradictions (CONTRADICTS pairs) — "which one rules?"
    Conflicts,
    /// 4.4: resolve a contradiction (the user picks the winner; the
    /// loser becomes superseded, never deleted)
    Arbitrate {
        winner: String,
        loser: String,
        #[arg(long)]
        motivo: Option<String>,
    },
    /// List the registered sources (with the 0..1 reliability score
    /// that new claims inherit during sleep)
    Sources,
    /// View the prototype's metrics
    Stats,
    /// Graph lint at zero LLM (3.5, RAG plan): supersedes cycles,
    /// obsolete flags, orphaned provenance + reversible decay
    /// (3.6). With the house running it shows the last
    /// report (sleep runs the lint at the end); without the house, it
    /// runs now
    Lint,
    /// Run the golden set eval (phase 1, RAG plan): accuracy
    /// measurement, one real ask per sample. Only works with the
    /// house running (the eval is measurement, not conversation)
    Eval,
    /// 6.2: the core memory block (always first in the prompt):
    /// show | set | replace | rollback
    Core {
        /// show | set | replace | rollback
        op: String,
        /// full text (op=set; cap 2000 chars)
        #[arg(long)]
        text: Option<String>,
        /// substring to replace (op=replace; must be UNIQUE)
        #[arg(long)]
        old: Option<String>,
        /// replacement text (op=replace)
        #[arg(long)]
        new: Option<String>,
    },
    /// The house (P6): resident daemon with local API and autonomous sleep
    Daemon,
    /// track B: interactive REPL — the agent face-to-face with the
    /// user, in any directory (CWD -> project). Text + actions
    /// (command with authorization, canvas, browser); the daemon is
    /// the executor
    Chat,
}

/// 5.17 remote: the house's shared API token, read once at startup
/// (data/api-token, written by the daemon on its first start) and sent on
/// every daemon call. The house is public via the Cloudflare tunnel, so
/// the /v1/* gate is universal: the CLI presents the token exactly like
/// any other client (the browser uses the same token, via a cookie).
static HOUSE_TOKEN: std::sync::OnceLock<String> = std::sync::OnceLock::new();

fn house_token() -> Option<&'static str> {
    HOUSE_TOKEN.get().map(|s| s.as_str())
}

/// 5.17 remote / 5.65: read a door from the data dir (once, early in
/// main, before any daemon call). The per-boot ticket FIRST (the daemon
/// rewrites it on every start, and the CLI always runs after the
/// daemon); the migration-window master file as a fallback. A missing
/// daemon (never started) leaves it unset; the daemon issues the ticket
/// on its first start and the CLI picks it up on the next run.
fn load_house_token(data: &std::path::Path) {
    for name in ["boot-ticket", "api-token"] {
        let p = data.join(name);
        if let Ok(t) = std::fs::read_to_string(&p) {
            let t = t.trim().to_string();
            if t.len() >= 16 {
                let _ = HOUSE_TOKEN.set(t);
                return;
            }
        }
    }
}

/// 5.17 remote: the single client for the house API — the shared token is
/// baked in as a default header, so every call (the JSON helpers and the
/// one-liners) presents it. One client per process (a shared connection
/// pool); a wide default timeout (a real ask takes 15-25s on the 8B).
static HOUSE_CLIENT: std::sync::OnceLock<reqwest::blocking::Client> =
    std::sync::OnceLock::new();

/// 5.17 remote: the house's default headers (the shared token as a
/// Bearer). A small client that needs its OWN timeout profile (the
/// stream: connect-timeout only, no total) still carries the token this
/// way.
fn house_headers() -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    if let Some(tok) = house_token() {
        headers.insert(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {tok}").parse().expect("token header valido"),
        );
    }
    headers
}

fn house_client() -> &'static reqwest::blocking::Client {
    HOUSE_CLIENT.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .default_headers(house_headers())
            .timeout(std::time::Duration::from_secs(180))
            .build()
            .expect("house client")
    })
}

/// Is the house running? If so, the CLI operates THROUGH the API: the
/// graph store has a single writer (the daemon), so the CLI cannot open it.
/// 5.17: bounded retries — the probe can lose the race with the house
/// (the daemon binds the port only after the brain check, seconds
/// after start): a single shot turns a starting house into "no house"
/// and the CLI dies on the storage lock with a misleading error
fn daemon_base(cfg: &config::Config) -> Option<String> {
    // 127.0.0.1, not localhost: the daemon binds 127.0.0.1 (IPv4 only),
    // and localhost can resolve to ::1 first on some systems
    let base = format!("http://127.0.0.1:{}", cfg.api.port);
    let mut ok = false;
    for _ in 0..3 {
        ok = reqwest::blocking::get(format!("{base}/health"))
            .ok()
            .map(|r| r.status().is_success())
            .unwrap_or(false);
        if ok {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    if ok {
        Some(base)
    } else {
        None
    }
}

/// track B: POST JSON to the house (the REPL's native routes). Wide
/// timeout: a real ask takes 15-25s on the 8B.
fn post_json(base: &str, path: &str, body: &serde_json::Value) -> Result<serde_json::Value> {
    let v: serde_json::Value = house_client()
        .post(format!("{base}{path}"))
        .json(body)
        .send()?
        .error_for_status()?
        .json()?;
    Ok(v)
}

/// build 5.14: POST tolerant of the daemon's 4xx — the error body
/// ({"error": ...}) is returned as the value, so the client can show
/// the daemon's message (file not found, cap, usage) instead of the
/// generic reqwest error
fn post_json_soft(
    base: &str,
    path: &str,
    body: &serde_json::Value,
) -> Result<serde_json::Value> {
    let resp = house_client()
        .post(format!("{base}{path}"))
        .json(body)
        .send()?;
    let ok = resp.status().is_success();
    let v: serde_json::Value = resp.json()?;
    Ok(if ok {
        v
    } else {
        serde_json::json!({
            "error": v
                .get("error")
                .and_then(|e| e.as_str())
                .unwrap_or(ct("falha_no_daemon"))
        })
    })
}

/// build 5.7: simple GET (the listing of the brain's tools)
fn get_json(base: &str, path: &str) -> Result<serde_json::Value> {
    let v: serde_json::Value = house_client()
        .get(format!("{base}{path}"))
        .send()?
        .error_for_status()?
        .json()?;
    Ok(v)
}

/// 5.10 (A4/B): the rid of an ask, generated by the CLIENT. The TUI
/// needs it for Esc (/v1/cancel) and for the diff/revert later. The
/// format is what the daemon accepts (only alphanumeric + _ -)
fn new_rid() -> String {
    format!(
        "t{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    )
}

/// track B: CWD -> project — climbs the tree up to a deterministic
/// marker (zero LLM). Returns (name, marker); empty if
/// none. The name is the project root's directory.
fn detect_project(cwd: &std::path::Path) -> (String, String) {
    const MARKERS: [&str; 6] = [
        ".git",
        "Cargo.toml",
        "package.json",
        "pom.xml",
        "go.mod",
        "build.gradle",
    ];
    let mut dir: Option<&std::path::Path> = Some(cwd);
    while let Some(d) = dir {
        let name = d
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        for m in MARKERS {
            if d.join(m).exists() {
                return (name, m.to_string());
            }
        }
        let has_sln = d
            .read_dir()
            .map(|mut r| {
                r.any(|e| {
                    e.as_ref()
                        .ok()
                        .map(|e| e.file_name().to_string_lossy().ends_with(".sln"))
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false);
        if has_sln {
            return (name, "sln".to_string());
        }
        dir = d.parent();
    }
    (String::new(), String::new())
}

/// track B: user command in the REPL — the face of the policy (g):
/// by DEFAULT the Nous asks for authorization before acting. Not
/// authorized = nothing is executed (not even the daemon is consulted).
fn cmd_action(base: &str, face: &mut dyn face::Face, cmd: &str) -> Result<()> {
    if cmd.is_empty() {
        face.line(face::Tone::Meta, ct("uso_cmd"));
        return Ok(());
    }
    face.line(face::Tone::Meta, &cf1("shell_vai", cmd));
    let resp = face.question(ct("autorizar_sn"))?;
    if !matches!(
        resp.to_lowercase().as_str(),
        "s" | "sim" | "y" | "yes"
    ) {
        face.line(face::Tone::Meta, ct("nao_autorizado"));
        return Ok(());
    }
    let v = post_json(
        base,
        "/v1/run",
        &serde_json::json!({ "cmd": cmd, "approved": true }),
    )?;
    if v.get("ok") == Some(&serde_json::json!(true)) {
        face.line(face::Tone::Output, v["saida"].as_str().unwrap_or(""));
        line_exit(face, v["exit"].as_i64().unwrap_or(-1));
    } else if v.get("ok") == Some(&serde_json::json!(false)) {
        face.line(face::Tone::Output, v["saida"].as_str().unwrap_or(""));
    } else {
        face.line(
            face::Tone::Error,
            &cf1(
                "erro_2",
                v["error"].as_str().unwrap_or(ct("falha_executar"))
            ),
        );
    }
    Ok(())
}

/// build 5: the [exit N] line — green at 0, red otherwise
fn line_exit(face: &mut dyn face::Face, exit: i64) {
    let s = format!("[exit {exit}]");
    if exit == 0 {
        face.line(face::Tone::Ok, &s);
    } else {
        face.line(face::Tone::Error, &s);
    }
}

/// build 2: the agent loop in the REPL — the Nous receives the task
/// and decides the commands (1 call to the brain per step, in the
/// daemon); the action policy applies to each one: by default ask
/// (s=once, sempre, N=refuse). The "sempre" creates the exception
/// in the graph (action-rule claim, visible with `nous rules`); the
/// refused one goes back to the transcript and the model adapts.
/// Step cap = guard against doom-loop.
fn agent_task(base: &str, face: &mut dyn face::Face, ctx: &str, task: &str) -> Result<()> {
    const MAX_STEPS: usize = 5;
    // the command runs WHERE THE USER IS (the REPL is "in any
    // directory"); empty = the daemon's CWD
    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let mut task = task.to_string();
    'attempt: loop {
        let mut steps: Vec<serde_json::Value> = Vec::new();
        face.line(face::Tone::Title, &cf2("tarefa_max", &task, MAX_STEPS.to_string()));
        for step in 1..=MAX_STEPS {
        face.thinking(ct("a_pensar"));
        let v = post_json(
            base,
            "/v1/agent/step",
            &serde_json::json!({"tarefa": &task, "ctx": ctx, "passos": &steps}),
        )?;
        face.stop_thinking();
        let kind = v["tipo"].as_str().unwrap_or("fim");
        if kind == "fim" {
            let ans = v["resposta"].as_str().unwrap_or("").to_string();
            if !ans.trim().is_empty() {
                face.line(face::Tone::Body, &ans);
            }
            // build 3: the review panel only answers on heavy tasks
            // with execution (the daemon decides); the panel only
            // shows the doubts — the last word is the user's
            match review_final_word(base, face, &task, &steps, &ans)? {
                ReviewWord::Accept | ReviewWord::Abandon => return Ok(()),
                ReviewWord::AnotherWay(doubts) => {
                    task = format!(
                        "{task}\n\n{}",
                        cf1("painel_duvidas", doubts)
                    );
                    continue 'attempt;
                }
            }
        }
        // memory query: the graph responds (read, no
        // authorization); the question/answer pair goes to the transcript
        if kind == "memoria" {
            let q = v["pergunta"].as_str().unwrap_or("").to_string();
            let r = v["resposta"].as_str().unwrap_or("").to_string();
            face.line(face::Tone::Memory, &cf1("memoria_pref", &q));
            face.line(face::Tone::Body, &r);
            let cap = crate::daemon::AGENT_OUTPUT_CAP;
            let mut s = r;
            if s.chars().count() > cap {
                s = s.chars().take(cap).collect::<String>() + "...";
            }
            steps.push(serde_json::json!({
                "cmd": q, "memoria": true, "aprovado": true, "saida": s
            }));
            continue;
        }
        let cmd = v["cmd"].as_str().unwrap_or("").to_string();
        if cmd.is_empty() {
            face.line(face::Tone::Meta, ct("acao_vazia"));
            return Ok(());
        }
        face.line(face::Tone::Meta, &cf2("passo_quer", step.to_string(), MAX_STEPS.to_string()));
        face.line(face::Tone::Title, &cmd);
        let policy: serde_json::Value =
            post_json(base, "/v1/policy", &serde_json::json!({"cmd": cmd, "cwd": cwd}))?;
        // build 4: backup guard — a destructive command gets the
        // suggestion; the user decides (the system does it / I do it /
        // not now). Never blocks: "not now" lets the command proceed
        // (the authorization itself is the next question)
        if let Some(b) = policy.get("backup") {
            backup_dialog(base, face, &cmd, &cwd, b)?;
        }
        let mut approved = policy["autorizado"].as_bool().unwrap_or(false);
        if approved {
            face.line(
                face::Tone::Meta,
                &cf1(
                    "auto_aprovado",
                    policy["regra"].as_str().unwrap_or("?")
                ),
            );
        } else {
            let resp = face.question(ct("autorizar_loop"))?;
            match resp.to_lowercase().as_str() {
                "s" | "sim" | "y" | "yes" => approved = true,
                "sempre" | "a" | "always" => {
                    let r = post_json(
                        base,
                        "/v1/rules/add",
                        &serde_json::json!({"cmd": cmd}),
                    )?;
                    if r["ok"].as_bool().unwrap_or(false) {
                        face.line(
                            face::Tone::Ok,
                            &cf1(
                                "excecao_criada",
                                r["id"].as_str().unwrap_or("?")
                            ),
                        );
                        approved = true;
                    } else {
                        face.line(
                            face::Tone::Warning,
                            &cf1(
                                "excecao_falhou",
                                r["error"].as_str().unwrap_or(ct("duplicado_w"))
                            ),
                        );
                        approved = true;
                    }
                }
                _ => {
                    face.line(face::Tone::Meta, ct("recusado"));
                    steps.push(serde_json::json!({"cmd": cmd, "aprovado": false}));
                    continue;
                }
            }
        }
        let r = post_json(
            base,
            "/v1/run",
            &serde_json::json!({"cmd": cmd, "approved": approved, "cwd": cwd}),
        )?;
        let output = r["saida"].as_str().unwrap_or("").to_string();
        let exit = r["exit"].as_i64().unwrap_or(-1);
        if !output.is_empty() {
            face.line(face::Tone::Output, &output);
        }
        line_exit(face, exit);
        // the transcript cap (daemon::AGENT_OUTPUT_CAP) applies to the
        // prompt; the REPL only keeps what the daemon will use
        let cap = crate::daemon::AGENT_OUTPUT_CAP;
        let mut s = output;
        if s.chars().count() > cap {
            s = s.chars().take(cap).collect::<String>() + "...";
        }
        steps.push(serde_json::json!({
            "cmd": cmd, "aprovado": true, "exit": exit, "saida": s
        }));
        }
        face.line(face::Tone::Warning, &cf1("limite_passos", MAX_STEPS.to_string()));
        return Ok(());
    }
}

/// build 3: the user's final word after the review panel. The
/// panel NEVER corrects silently (the user is the one who gives the
/// last word): it shows the doubts and asks — accept, re-run with
/// the doubts ("outra via") or abandon. No review (light task,
/// no healthy reviewer) = accept, no question
enum ReviewWord {
    Accept,
    AnotherWay(String),
    Abandon,
}

fn review_final_word(
    base: &str,
    face: &mut dyn face::Face,
    task: &str,
    steps: &[serde_json::Value],
    ans: &str,
) -> Result<ReviewWord> {
    face.thinking(ct("painel_a_rever"));
    let rv: serde_json::Value = post_json(
        base,
        "/v1/agent/review",
        &serde_json::json!({"tarefa": task, "passos": steps, "resposta": ans}),
    )?;
    face.stop_thinking();
    if rv["review"].as_bool() != Some(true) {
        return Ok(ReviewWord::Accept);
    }
    face.line(
        face::Tone::Review,
        &cf1(
            "revisao_painel",
            rv["revisores"].as_array().map(|a| a.len()).unwrap_or(0).to_string()
        ),
    );
    let mut doubts: Vec<String> = Vec::new();
    if let Some(res) = rv["resultados"].as_array() {
        for r in res {
            let m = r["modelo"].as_str().unwrap_or("?");
            let d = r["duvidas"].as_array().cloned().unwrap_or_default();
            if d.is_empty() {
                face.line(face::Tone::Meta, &cf1("sem_duvidas", m));
            } else {
                for p in d {
                    let p = p.as_str().unwrap_or("").to_string();
                    face.line(face::Tone::Review, &format!("{m}: {p}"));
                    doubts.push(p);
                }
            }
        }
    }
    if doubts.is_empty() {
        face.line(face::Tone::Meta, ct("nenhuma_duvida"));
        return Ok(ReviewWord::Accept);
    }
    loop {
        let r = face.question(ct("palavra_final"))?;
        match r.to_lowercase().as_str() {
            "" | "aceitar" | "a" => return Ok(ReviewWord::Accept),
            "outra via" | "v" => return Ok(ReviewWord::AnotherWay(doubts.join("; "))),
            "abandonar" | "b" | "n" => return Ok(ReviewWord::Abandon),
            _ => face.line(face::Tone::Meta, ct("usa_aceitar")),
        }
    }
}

/// build 4: the backup guard's suggestion (the user's level 2 gate:
/// "the system may suggest and then I am the one who says").
/// Options: 1 = the system does it (/v1/backup: commit in git or
/// copy to temp), 2 = the user does it (the REPL waits for Enter),
/// 3 = not now (proceeds without backup). Never blocks: exit 3 is
/// always there and a backup failure warns and continues
fn backup_dialog(
    base: &str,
    face: &mut dyn face::Face,
    cmd: &str,
    cwd: &str,
    b: &serde_json::Value,
) -> Result<()> {
    match b["modo"].as_str().unwrap_or("") {
        "git" => face.line(
            face::Tone::Guard,
            &cf2(
                "guard_git",
                b["repo"].as_str().unwrap_or("?"),
                b["por_commitar"].as_u64().unwrap_or(0).to_string()
            ),
        ),
        _ => face.line(face::Tone::Guard, &cf1("guard_nao_git", cwd)),
    }
    face.line(face::Tone::Guard, ct("guard_backup_q"));
    loop {
        let r = face.question("[guard] ")?;
        match r.to_lowercase().as_str() {
            "1" | "s" | "sistema" => {
                face.thinking(ct("a_proteger"));
                let v = post_json(
                    base,
                    "/v1/backup",
                    &serde_json::json!({"cmd": cmd, "cwd": cwd}),
                )?;
                face.stop_thinking();
                if v["ok"].as_bool().unwrap_or(false) {
                    face.line(
                        face::Tone::Ok,
                        &cf1("guard_info", v["info"].as_str().unwrap_or(ct("backup_feito"))),
                    );
                } else {
                    face.line(
                        face::Tone::Guard,
                        &cf1(
                            "guard_falhou",
                            v["error"].as_str().unwrap_or(ct("erro_desconhecido"))
                        ),
                    );
                }
                return Ok(());
            }
            "2" | "e" | "eu" => {
                face.line(face::Tone::Guard, ct("guard_eu"));
                face.question("")?;
                return Ok(());
            }
            "3" | "n" | "nao" => {
                face.line(face::Tone::Meta, ct("guard_sem"));
                return Ok(());
            }
            _ => face.line(face::Tone::Meta, ct("guard_usa")),
        }
    }
}

/// 5.17 (not windows): copy a dir tree (the install's data copy on
/// the rest of the platforms). Recursive, fail-soft on a single file
/// (a lock on the SQLite is not fatal: the daemon re-opens it)
#[cfg(not(windows))]
fn copy_dir_all(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let ty = entry.file_type()?;
        if ty.is_dir() {
            copy_dir_all(&entry.path(), &dst.join(name))?;
        } else if ty.is_file() {
            let _ = std::fs::copy(entry.path(), dst.join(name));
        }
    }
    Ok(())
}

/// build 4: per-user installer (no administrators). The design:
/// everything in the per-user home — the exe in the installed dir
/// (%LOCALAPPDATA%\Programs\nous on Windows; ~/.local/bin on the
/// rest), the config and the data in the config home. The auto-start
/// is the .bat in the Startup folder (Windows) or a systemd USER
/// service (the rest); the daemon has its own guard (one is already
/// listening = exit cleanly), so the logon start never duplicates the
/// house
fn run_install(cfg: &config::Config, data: &Path) -> Result<()> {
    let exe = std::env::current_exe()?;
    let exe_dir = exe.parent().context(ct("exe_caminho"))?;

    // 1. the exe to the installed dir (%LOCALAPPDATA%\Programs\nous
    //    on Windows; ~/.local/bin on the rest). The binary name is
    //    platform-dependent (the .exe is Windows; on the rest it is
    //    just "nous")
    let dest_dir =
        config::installed_exe_dir().context(ct("localappdata"))?;
    std::fs::create_dir_all(&dest_dir)?;
    let bin_name = cfg!(windows).then_some("nous.exe").unwrap_or("nous");
    let dest_exe = dest_dir.join(bin_name);
    if dest_exe != exe {
        if dest_exe.exists() {
            // daemon running from here = locked exe: Windows allows
            // deleting an in-use exe; the copy goes on top
            std::fs::remove_file(&dest_exe).ok();
        }
        std::fs::copy(&exe, &dest_exe)
            .with_context(|| cf1("copia_exe", dest_exe.display().to_string()))?;
    }
    println!("{}", cf1("exe_instalado", dest_exe.display().to_string()));

    // 2. the default config to %LOCALAPPDATA%\Nous\config.toml
    //    (only if it does not exist yet: the installed one is the
    //    user's, never overwrite without asking)
    let home =
        config::installed_home().context(ct("localappdata"))?;
    std::fs::create_dir_all(&home)?;
    let dest_cfg = home.join("config.toml");
    if !dest_cfg.exists() {
        let src = ["config.toml", "config.example.toml"]
            .iter()
            .map(PathBuf::from)
            .find(|p| p.exists())
            .or_else(|| {
                let p = exe_dir.join("config.example.toml");
                p.exists().then_some(p)
            });
        let src = src.context(ct("config_sem_origem"))?;
        std::fs::copy(&src, &dest_cfg)?;
        println!("{}", cf2("config_criado", dest_cfg.display().to_string(), src.display().to_string()));
    } else {
        println!("{}", cf1("config_ja_existe", dest_cfg.display().to_string()));
    }

    // 2b. the data. Windows: a JUNCTION to the real source (a single
    //     source of truth — the graph, the RAW and the cache are never
    //     duplicated nor orphaned; the installed daemon sees the same
    //     graph as dev). The rest: a plain copy of the existing data
    //     (the installed daemon gets its own copy; a fresh install has
    //     no data yet and the daemon creates the dir on the first run).
    //     If the installed home already has its own data, don't touch it
    let data_abs = if data.is_absolute() {
        data.to_path_buf()
    } else {
        std::env::current_dir()?.join(data)
    };
    let data_link = home.join("data");
    if !data_link.exists() && data_abs.exists() {
        #[cfg(windows)]
        {
            let st = std::process::Command::new("cmd")
                .args([
                    "/C",
                    "mklink",
                    "/J",
                    &data_link.to_string_lossy(),
                    &data_abs.to_string_lossy(),
                ])
                .status()?;
            if st.success() {
                println!("{}", cf2("data_junction", data_link.display().to_string(), data.display().to_string()));
            } else {
                println!("{}", cf1("data_junction_falha", format!("{st}")));
            }
        }
        #[cfg(not(windows))]
        {
            copy_dir_all(&data_abs, &data_link)
                .with_context(|| cf1("copia_data", data_link.display().to_string()))?;
            println!("{}", cf2("data_copiada", data_link.display().to_string(), data.display().to_string()));
        }
    }

    // 3. the user's PATH (idempotent; valid in new terminals).
    //    Windows: pwsh sets the user's Path env var. The rest:
    //    ~/.local/bin is already on the PATH for a per-user install
    //    (the convention), so there is nothing to set — the install
    //    only prints where the binary went
    #[cfg(windows)]
    {
        let dir_s = dest_dir.to_string_lossy().replace('\'', "");
        let pwsh_cmd = format!(
            r#"$d='{dir}'; $p=[Environment]::GetEnvironmentVariable('Path','User'); if (-not $p) {{ $p='' }}; if ($p -split ';' -notcontains $d) {{ [Environment]::SetEnvironmentVariable('Path', ($p.TrimEnd(';') + ';' + $d), 'User') }}"#,
            dir = dir_s
        );
        let st = std::process::Command::new("pwsh")
            .args(["-NoProfile", "-Command", &pwsh_cmd])
            .status()?;
        if !st.success() {
            anyhow::bail!("{}", cf1("path_falhou", format!("{st}")));
        }
        println!("{}", cf1("path_ok", dir_s));
    }
    #[cfg(not(windows))]
    {
        println!("{}", cf1("path_ok", dest_dir.to_string_lossy()));
    }

    // 4. the auto-start on logon. Windows: the .bat in the user's
    //    Startup folder (no administrators — schtasks /sc onlogon
    //    requires elevation). The rest: a systemd USER service (the
    //    per-user daemon manager; no root needed). The daemon has its
    //    own guard (one is already listening = exit cleanly), so the
    //    logon start never duplicates the house
    #[cfg(windows)]
    {
        let startup = std::env::var_os("APPDATA")
            .map(|a| PathBuf::from(a).join("Microsoft\\Windows\\Start Menu\\Programs\\Startup"))
            .context(ct("appdata"))?;
        std::fs::create_dir_all(&startup)?;
        let bat = startup.join("nous-daemon.bat");
        let content = format!("@echo off\r\n\"{}\" daemon\r\n", dest_exe.to_string_lossy());
        std::fs::write(&bat, &content)?;
        println!("{}", cf1("arranque_ok", bat.display().to_string()));
    }
    #[cfg(not(windows))]
    {
        let unit_dir = std::env::var_os("HOME")
            .map(|h| PathBuf::from(h).join(".config").join("systemd").join("user"))
            .context(ct("home"))?;
        std::fs::create_dir_all(&unit_dir)?;
        let unit = unit_dir.join("nous-daemon.service");
        let content = format!(
            "[Unit]\nDescription=Nous daemon\nAfter=network.target\n\n[Service]\nExecStart={} daemon\nRestart=on-failure\nRestartSec=5\n\n[Install]\nWantedBy=default.target\n",
            dest_exe.to_string_lossy()
        );
        std::fs::write(&unit, &content)?;
        // enable it (best-effort: if systemctl is not available — a
        // minimal container — the install still finishes; the user can
        // start the daemon manually)
        let _ = std::process::Command::new("systemctl")
            .args(["--user", "enable", "nous-daemon.service"])
            .status();
        println!("{}", cf1("arranque_ok", unit.display().to_string()));
    }

    // 5. start the daemon now, if the house is not inhabited. The probe
    // is /health (public): a liveness check, no token needed
    let probe = format!("http://127.0.0.1:{}/health", cfg.api.port);
    if reqwest::blocking::get(&probe)
        .and_then(|r| r.error_for_status())
        .is_ok()
    {
        println!("{}", cf1("daemon_ja_corre", cfg.api.port.to_string()));
    } else {
        let mut c = std::process::Command::new(&dest_exe);
        c.arg("daemon");
        #[cfg(windows)]
        c.creation_flags(0x00000008 | 0x08000000); // DETACHED_PROCESS | CREATE_NO_WINDOW
        c.spawn()?;
        println!("{}", cf1("daemon_a_arrancar", cfg.api.port.to_string()));
    }
    println!("{}", ct("install_pronto"));
    Ok(())
}

/// track B: canvas on demand — the agent's visual surface
/// (the daemon generates the HTML with the user's name and opens the browser).
fn canvas_action(base: &str, face: &mut dyn face::Face, msg: &str) -> Result<()> {
    let v = post_json(base, "/v1/canvas", &serde_json::json!({ "msg": msg }))?;
    if v.get("ok") == Some(&serde_json::json!(true)) {
        face.line(face::Tone::Meta, ct("canvas_aberto"));
    } else {
        face.line(face::Tone::Error, &cf1("erro_canvas", v["error"].as_str().unwrap_or(ct("falha_w"))));
    }
    Ok(())
}

/// build 5.6: web <url> — the web as a memory source. The daemon
/// (which has internet; the model does not) fetches the page,
/// extracts the text and stores it in the graph as claims
/// [fonte: web]. The question about the topic is answered from
/// memory.
fn web_action(base: &str, face: &mut dyn face::Face, url: &str) -> Result<()> {
    face.thinking(ct("a_buscar"));
    let v = post_json(base, "/v1/web", &serde_json::json!({ "url": url }))?;
    face.stop_thinking();
    match v["claim_ids"].as_array() {
        Some(ids) => {
            let chars = v["chars"].as_u64().unwrap_or(0);
            let json = v["json"].as_u64().unwrap_or(0);
            face.line(
                face::Tone::Meta,
                &cf3(
                    "pagina_guardada",
                    chars.to_string(),
                    ids.len().to_string(),
                    json.to_string(),
                ),
            );
        }
        None => face.line(face::Tone::Error, &cf1("web_pref", v["error"].as_str().unwrap_or(ct("falha_busca")))),
    }
    Ok(())
}

/// build 5.14: memoria <file .md> / memoria (listing) — the
/// local file as a memory source. The daemon reads the file and
/// stores it in the graph as claims [fonte: ficheiro] with a hash
/// for freshness; re-running on the same file without changes = 0
/// new claims, it changed = re-ingest + supersede
fn memory_action(base: &str, face: &mut dyn face::Face, rest: &str) -> Result<()> {
    if rest.is_empty() {
        face.thinking(ct("a_listar_mem"));
        let v = get_json(base, "/v1/memoria/ficheiros")?;
        face.stop_thinking();
        match v["ficheiros"].as_array() {
            Some(fs) if !fs.is_empty() => {
                for f in fs {
                    let args: Vec<String> = vec![
                        f["caminho"].as_str().unwrap_or("?").to_string(),
                        f["hash"].as_str().unwrap_or("?").to_string(),
                        f["claims"].as_u64().unwrap_or(0).to_string(),
                        f["atualizado"].as_str().unwrap_or(ct("data_desconhecida")).to_string(),
                        if f["apagado"].as_bool().unwrap_or(false) {
                            ct("ficheiro_apagado").to_string()
                        } else {
                            String::new()
                        },
                    ];
                    face.line(
                        face::Tone::Meta,
                        &fill(ct("ficheiro_mem_linha"), &args.iter().map(|x| x.as_str()).collect::<Vec<_>>()),
                    );
                }
            }
            _ => face.line(face::Tone::Meta, ct("sem_fich_mem")),
        }
        return Ok(());
    }
    let path = rest.trim_matches('"').to_string();
    face.thinking(ct("a_ler_mem"));
    let v =
        post_json_soft(base, "/v1/memoria/ficheiro", &serde_json::json!({"caminho": path}))?;
    face.stop_thinking();
    if let Some(e) = v["error"].as_str() {
        face.line(face::Tone::Error, &cf1("memoria_erro", e));
        return Ok(());
    }
    if v["mudancas"].as_bool().unwrap_or(true) {
        let n = v["claim_ids"].as_array().map(|a| a.len()).unwrap_or(0);
        face.line(
            face::Tone::Ok,
            &cf2(
                "ficheiro_guardado",
                n.to_string(),
                v["hash"].as_str().unwrap_or("").chars().take(8).collect::<String>()
            ),
        );
    } else {
        face.line(face::Tone::Meta, &cf1("sem_mudancas", v["claims"].as_u64().unwrap_or(0).to_string()));
    }
    Ok(())
}

/// build 5.7: list the brain's tools (GET /v1/tools) — the
/// builtin (always) + those of the MCP servers and the state of
/// each server. It is the verification door for "the user connected
/// an MCP and the Nous recognized it".
/// 5.16t: the `tarefas` — the scheduled tasks (id, the
/// frequency, the last run, the last observation) + the pending
/// alerts. The read is this command: the alerts leave the queue
/// (the daemon's panel showed them in the meantime; when the TUI
/// was closed the canvas page already delivered them)
fn tarefas_action(base: &str, face: &mut dyn face::Face) -> Result<()> {
    let v = get_json(base, "/v1/tarefas")?;
    let tarefas = v["tarefas"].as_array().cloned().unwrap_or_default();
    if tarefas.is_empty() {
        face.line(face::Tone::Meta, ct("tarefas_sem"));
    }
    for t in &tarefas {
        let id = t["id"].as_str().unwrap_or("?");
        let freq = t["frequencia"].as_str().unwrap_or("?");
        let ultima = t["ultima"].as_i64().unwrap_or(0);
        let quando = if ultima > 0 {
            crate::tasks::hms(ultima)
        } else {
            ct("tarefa_nunca").to_string()
        };
        face.line(
            face::Tone::Meta,
            &cf3("tarefa_item", id, freq, &quando),
        );
        let obs = t["obs"].as_str().unwrap_or("");
        if let Some(linha) = obs.lines().next() {
            if !linha.trim().is_empty() {
                face.line(
                    face::Tone::Meta,
                    &cf1("tarefa_obs", linha.chars().take(80).collect::<String>()),
                );
            }
        }
    }
    let alertas = v["alertas"].as_array().cloned().unwrap_or_default();
    for a in &alertas {
        let ts = a["ts"].as_i64().unwrap_or(0);
        let texto = a["texto"].as_str().unwrap_or("");
        face.line(
            face::Tone::Meta,
            &cf2("alerta_item", crate::tasks::hms(ts), texto.chars().take(120).collect::<String>()),
        );
    }
    // the read is here: the queue clears (a silent failure is
    // fine — the alerts reappear at the next `tarefas`)
    if !alertas.is_empty() {
        let _ = post_json_soft(base, "/v1/tarefas", &serde_json::json!({"lido": true}));
    }
    Ok(())
}

/// 5.16t: the `tarefa parar <id>` — the task stops (it leaves the
/// tasks.json; the daemon's next tick no longer sees it). The
/// creation, by contrast, is the model's door (the user asks in
/// the chat; the schedule_task tool runs)
fn parar_tarefa_action(base: &str, face: &mut dyn face::Face, id: &str) -> Result<()> {
    // a connection error (the daemon is down) propagates like the
    // other actions; the daemon's 4xx comes back as its own message
    let v = post_json_soft(base, "/v1/tarefas", &serde_json::json!({"parar": id}))?;
    if v.get("ok").and_then(|x| x.as_bool()) == Some(true) {
        face.line(face::Tone::Meta, &cf1("tarefa_parada", id));
    } else {
        face.line(
            face::Tone::Error,
            v.get("error")
                .and_then(|e| e.as_str())
                .unwrap_or(ct("falha_no_daemon")),
        );
    }
    Ok(())
}

/// 5.17e: the `financas` door (the TUI) — the month's SHORT summary
/// (the code's numbers, through the house's API; `financas
/// YYYY-MM` = that month). The full report is the model's door
/// (fin_report: the user asks in the chat and the browser opens)
fn financas_action(base: &str, face: &mut dyn face::Face, mes: Option<&str>) -> Result<()> {
    let path = match mes {
        Some(m) => format!("/v1/financas?mes={m}"),
        None => "/v1/financas".to_string(),
    };
    let v = get_json(base, &path)?;
    if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
        face.line(face::Tone::Error, &cf1("fin_erro", err));
        return Ok(());
    }
    let mes = v["mes"].as_str().unwrap_or("?");
    face.line(face::Tone::Title, &cf1("fin_mes", mes));
    face.line(
        face::Tone::Meta,
        &cf1("fin_receitas", v["receitas_eur"].as_str().unwrap_or("0.00")),
    );
    face.line(
        face::Tone::Meta,
        &cf1("fin_despesas", v["despesas_eur"].as_str().unwrap_or("0.00")),
    );
    let orc = &v["orcamento"];
    let plano = orc["plano_eur"].as_str().unwrap_or("0.00");
    let real = orc["real_eur"].as_str().unwrap_or("0.00");
    if plano == "0.00" {
        face.line(face::Tone::Meta, &cf1("fin_orc_sem", real));
    } else {
        face.line(
            face::Tone::Meta,
            &cf3(
                "fin_orc",
                plano,
                real,
                orc["resta_eur"].as_str().unwrap_or("0.00"),
            ),
        );
    }
    let n = v["creditos_n"].as_u64().unwrap_or(0);
    if n == 0 {
        face.line(face::Tone::Meta, ct("fin_creditos_sem"));
    } else {
        face.line(
            face::Tone::Meta,
            &cf3(
                "fin_creditos",
                v["saldo_creditos_eur"].as_str().unwrap_or("0.00"),
                n.to_string(),
                v["proximo_vencimento"].as_str().unwrap_or("-"),
            ),
        );
    }
    face.line(
        face::Tone::Meta,
        &cf2(
            "fin_linhas",
            v["linhas_mes"].as_u64().unwrap_or(0).to_string(),
            v["contas_mes"].as_u64().unwrap_or(0).to_string(),
        ),
    );
    Ok(())
}

fn tools_action(base: &str, face: &mut dyn face::Face) -> Result<()> {
    let v = get_json(base, "/v1/tools")?;
    match v["ferramentas"].as_array() {
        Some(fs) if !fs.is_empty() => {
            for f in fs {
                face.line(
                    face::Tone::Meta,
                    &format!(
                        "{}: {}",
                        f["nome"].as_str().unwrap_or("?"),
                        f["descricao"].as_str().unwrap_or("")
                    ),
                );
            }
        }
        _ => face.line(face::Tone::Meta, ct("sem_ferramentas")),
    }
    // the state of the MCP servers (empty = none declared)
    if let Some(ms) = v["mcp"].as_array() {
        if ms.is_empty() {
            face.line(face::Tone::Meta, ct("mcp_nenhum"));
        } else {
            for m in ms {
                let state = if m["ativo"].as_bool().unwrap_or(false) {
                    ct("mcp_ativo")
                } else {
                    ct("mcp_caido")
                };
                face.line(
                    face::Tone::Meta,
                    &cf3(
                        "mcp_linha",
                        m["nome"].as_str().unwrap_or("?"),
                        m["ferramentas"].as_u64().unwrap_or(0).to_string(),
                        state
                    ),
                );
            }
        }
    }
    Ok(())
}

/// build 5.16: /mcps — the connected servers (the state + the last
/// reason when one is down) + the curated catalog; /mcps add <key>
/// [arg] writes the [[mcp.server]] section to the config (a
/// backup first, a restart after). The second argument means what
/// the entry says: the google OAuth entries take the client id,
/// the gitlab entry takes the instance url. The catalog shows
/// even when the daemon is not answering (the list is the point).
fn mcps_action(base: &str, face: &mut dyn face::Face, cfg_file: &str, line: &str) -> Result<()> {
    let lang = crate::lang::cli();
    // "mcps", "/mcps", "mcps add <key>", "/mcps add <key>"
    let rest = line
        .strip_prefix('/')
        .unwrap_or(line)
        .strip_prefix("mcps")
        .unwrap_or_default()
        .trim();
    if rest.is_empty() {
        let state = get_json(base, "/v1/tools")
            .ok()
            .and_then(|v| v["mcp"].as_array().cloned());
        for l in crate::mcpcat::list_lines(state.as_ref(), lang) {
            face.line(face::Tone::Meta, &l);
        }
        return Ok(());
    }
    match rest.strip_prefix("add") {
        Some(key) => {
            let key = key.trim_start();
            if key.is_empty() {
                face.line(face::Tone::Meta, ct("mcps_uso"));
                return Ok(());
            }
            // 5.16c: "add <key> [client_id]" (the OAuth catalog
            // entries need the client id; the rest ignore it)
            let mut w = key.split_whitespace();
            let k = w.next().unwrap_or("");
            let cid = w.next().unwrap_or("");
            // the tokens dir: %LOCALAPPDATA%\Nous\tokens (the
            // daemon re-reads the file per request)
            let tokens = config::installed_home().map(|h| h.join("tokens"));
            match crate::mcpcat::add(cfg_file, k, lang, tokens.as_deref(), cid) {
                Ok(lines) => {
                    for l in lines {
                        face.line(face::Tone::Ok, &l);
                    }
                }
                Err(e) => face.line(face::Tone::Error, &e),
            }
            Ok(())
        }
        None => {
            face.line(face::Tone::Meta, ct("mcps_uso"));
            Ok(())
        }
    }
}

/// track B: REPL question — native ask (status + answer). The
/// conversation stays in the RAW (sleep consolidates it later).
/// build 5.4: detection of image paths in the input (pure
/// function). The user pastes or drags the path of a screenshot; a
/// token is a candidate if it ends in a known image extension
/// (with something before the dot). URLs are not local paths
/// (out of scope: files only). The final filter is
/// EXISTENCE in images_from — text that only looks like a path
/// (e.g.: "a extensao .png") stays in place
const IMG_EXTS: [&str; 6] = ["png", "jpg", "jpeg", "gif", "webp", "bmp"];

fn is_image_path(t: &str) -> bool {
    let tl = t.to_lowercase();
    if tl.starts_with("http://") || tl.starts_with("https://") {
        return false;
    }
    match tl.rsplit_once('.') {
        Some((prefix, ext)) => !prefix.is_empty() && IMG_EXTS.contains(&ext),
        None => false,
    }
}

/// tokenizes respecting double quotes (Windows Terminal
/// drags the path quoted when it has spaces)
fn image_candidates(input: &str) -> Vec<String> {
    let chars: Vec<char> = input.chars().collect();
    let mut out = Vec::new();
    // build 5.6.1: the terminal pastes the path WITHOUT quotes;
    // with spaces ("AI - Studies") the tokenization below splits it
    // into pieces that no longer look like a path. Simple rule:
    // within each line, the suffix that starts at a drive unit (X:\),
    // UNC (\\), or a / after a word boundary (an absolute Unix path
    // like /home/x/a b.png, possibly preceded by "olha ") and ends in
    // an image extension IS the whole path. The / only qualifies at
    // the start of the line or AFTER a space: a slash INSIDE a token
    // (https://, a/b.png, C:/x) is NOT a unit start (it would capture
    // URLs and split relative paths)
    for line in input.lines() {
        let l = line.trim_end();
        let c: Vec<char> = l.chars().collect();
        let mut j = 0;
        while j < c.len() {
            let is_unit = (c[j] == '\\' && j + 1 < c.len() && c[j + 1] == '\\')
                || (c[j].is_ascii_alphabetic()
                    && j + 2 < c.len()
                    && c[j + 1] == ':'
                    && c[j + 2] == '\\')
                || (c[j] == '/' && (j == 0 || c[j - 1].is_whitespace()));
            if is_unit {
                let rest: String = c[j..].iter().collect();
                // the path may be followed by text on the same
                // line: the candidate is the longest prefix that
                // ends in a known extension at a word
                // boundary (space, quote or end)
                let mut best: Option<String> = None;
                for ext in IMG_EXTS {
                    let m = format!(".{ext}");
                    if let Some(pos) = rest.rfind(&m) {
                        let end = pos + m.len();
                        let boundary = rest[end..]
                            .chars()
                            .next()
                            .map(|ch| ch.is_whitespace() || ch == '"')
                            .unwrap_or(true);
                        if boundary {
                            // end is a byte index (rfind returns bytes),
                            // so rest[..end] is byte-safe here
                            let candidate = rest[..end].to_string();
                            if is_image_path(&candidate)
                                && best
                                    .as_ref()
                                    .map(|x| x.len() < candidate.len())
                                    .unwrap_or(true)
                            {
                                best = Some(candidate);
                            }
                        }
                    }
                }
                if let Some(candidate) = best {
                    out.push(candidate);
                }
                break;
            }
            j += 1;
        }
    }
    let mut i = 0;
    while i < chars.len() {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        let start = i;
        if chars[i] == '"' {
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                i += 1;
            }
            if i < chars.len() {
                i += 1;
            }
        } else {
            while i < chars.len() && !chars[i].is_whitespace() {
                i += 1;
            }
        }
        let tok: String = chars[start..i].iter().collect();
        let clean = tok.trim_matches('"').to_string();
        if is_image_path(&clean) {
            out.push(clean);
        }
    }
    // the two ways (joined + tokenized) may catch the same
    // path: keep the order and drop duplicates
    let mut v = Vec::new();
    for x in out {
        if !v.contains(&x) {
            v.push(x);
        }
    }
    v
}

/// build 5.4: splits the input into (clean text, valid image
/// paths). A path only leaves the text if the file EXISTS
/// (relative ones resolve in the user's CWD; absolute ones as-is).
/// No remaining text = default question (the user only dragged the
/// image)
fn images_from(cwd: &Path, input: &str) -> (String, Vec<String>) {
    let mut text = input.to_string();
    let mut ok: Vec<String> = Vec::new();
    for c in image_candidates(input) {
        let p = if Path::new(&c).is_absolute() {
            PathBuf::from(&c)
        } else {
            cwd.join(&c)
        };
        if p.is_file() {
            ok.push(p.to_string_lossy().to_string());
            // removes the path from the text (the first occurrence)
            if let Some(pos) = text.find(&c) {
                let mut updated = String::new();
                updated.push_str(&text[..pos]);
                updated.push(' ');
                updated.push_str(&text[pos + c.len()..]);
                text = updated;
            }
        }
    }
    if !ok.is_empty() {
        // the quotes of the dragged path left isolated leftovers
        text = text.replace('"', " ");
    }
    let text: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let question = if text.trim().is_empty() {
        ct("analisa_img").to_string()
    } else {
        text
    };
    (question, ok)
}

/// 5.10 (B): the ask IN STREAM (JSON lines from /v1/ask-stream).
/// The text deltas go to the face AS they arrive; tool events
/// appear as meta lines; an auth request (shell) blocks at
/// face.pergunta and the answer comes back via /v1/auth.
/// Returns the final payload (the "f" event). Any failure (network,
/// HTTP, stream cut off without "f") = Err — the caller falls back
/// to the buffered path (the stream is an addition, not a
/// dependency). The `rid` is from the caller (the body already has
/// it; the TUI's Esc uses it)
fn ask_stream(
    base: &str,
    face: &mut dyn face::Face,
    body: &serde_json::Value,
    rid: &str,
) -> Result<serde_json::Value> {
    face.stream_rid(Some(rid));
    let b = body.clone(); // already has the rid (the caller set it)
    // (final payload, partial text) — payload None = the stream
    // failed before the "f" (the caller falls back to buffered)
    let (payload, acc) = (|| -> (Option<serde_json::Value>, String) {
        let mut acc = String::new();
        let client = match reqwest::blocking::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(5))
            // 5.17 remote: the shared token (the gate is universal)
            .default_headers(house_headers())
            // NO total timeout: the stream lives until the answer
            // ends (Esc cuts it in the daemon, not here)
            .build()
        {
            Ok(c) => c,
            Err(_) => return (None, acc),
        };
        let resp = match client.post(format!("{base}/v1/ask-stream")).json(&b).send() {
            Ok(r) => r,
            Err(_) => return (None, acc),
        };
        if !resp.status().is_success() {
            return (None, acc);
        }
        use std::io::BufRead;
        let mut reader = std::io::BufReader::new(resp);
        let mut line = String::new();
        loop {
            line.clear();
            let n = match reader.read_line(&mut line) {
                Ok(n) => n,
                Err(_) => return (None, acc),
            };
            if n == 0 {
                return (None, acc);
            }
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let ev: serde_json::Value =
                serde_json::from_str(line).unwrap_or_else(|_| serde_json::json!({}));
            match ev.get("t").and_then(|t| t.as_str()) {
                Some("d") => {
                    if let Some(s) = ev.get("s").and_then(|s| s.as_str()) {
                        acc.push_str(s);
                        face.delta(s);
                    }
                }
                Some("tool") => {
                    if let Some(nm) = ev.get("name").and_then(|n| n.as_str()) {
                        // 5.11 (S7): the target (the file/command)
                        // when the daemon sends it — the user sees
                        // what the agent is doing
                        let target = ev
                            .get("alvo")
                            .and_then(|a| a.as_str())
                            .unwrap_or("");
                        // 2026-12-20: the repeated call (the daemon sends
                        // "repetida (nao executada)" as the target)
                        let s = if target.starts_with("repetida") {
                            cf1("ferramenta_repetida", nm)
                        } else if target.is_empty() {
                            cf1("ferramenta", nm)
                        } else {
                            cf2("ferramenta_alvo", nm, target)
                        };
                        face.line(face::Tone::Meta, &s);
                    }
                }
                // 5.70: the tool ENDED (the user sees the RESULT as it
                // arrives — the OpenCode style: the state, the output's
                // head, the file's diff). The FULL output is the
                // /rasto's door (the entry keeps the 1500)
                Some("tool_fim") => {
                    let nm = ev.get("name").and_then(|n| n.as_str()).unwrap_or("");
                    let estado = match ev.get("estado").and_then(|e| e.as_str()).unwrap_or("") {
                        "erro" => ct("rasto_est_erro"),
                        "repetida" => ct("rasto_est_rep"),
                        _ => ct("rasto_est_ok"),
                    };
                    let dur = ev.get("dur_ms").and_then(|d| d.as_u64()).unwrap_or(0);
                    // 5.75: the ACCORDION (the OpenCode style, the
                    // user's measured request): the tool's result is
                    // a collapsible block — the summary is always
                    // visible, the full content (saida_full + the
                    // full diff) on demand (a click or 'e'). Small
                    // results (<=2 lines) stay plain lines (an
                    // accordion of one line is noise)
                    let full = ev
                        .get("saida_full")
                        .or_else(|| ev.get("saida"))
                        .and_then(|s| s.as_str())
                        .unwrap_or("");
                    let diff = ev.get("diff").and_then(|d| d.as_str()).unwrap_or("");
                    let mut content = full.to_string();
                    if !diff.is_empty() {
                        if !content.is_empty() {
                            content.push('\n');
                        }
                        content.push_str(diff);
                    }
                    let n = content.lines().count();
                    let summary = cf2("tool_fim", nm, format!("{estado} ({dur}ms)"));
                    if n <= 2 {
                        face.line(face::Tone::Meta, &summary);
                        for l in content.lines() {
                            let tone = if l.starts_with('+') || l.starts_with('-') {
                                face::Tone::Diff
                            } else {
                                face::Tone::Meta
                            };
                            face.line(tone, l);
                        }
                    } else {
                        face.block(face::Tone::Meta, &summary, &content);
                    }
                }
                // 5.12 (P1.1): a background process changed
                // state (started / finished / killed) — the meta
                // line in the TUI (the user sees the build running/finishing)
                Some("proc") => {
                    let id = ev.get("id").and_then(|i| i.as_str()).unwrap_or("");
                    let state = ev.get("estado").and_then(|e| e.as_str()).unwrap_or("");
                    if !id.is_empty() && !state.is_empty() {
                        let cmd = ev
                            .get("cmd")
                            .and_then(|c| c.as_str())
                            .unwrap_or("");
                        let s = if state == "arrancado" && !cmd.is_empty() {
                            cf2("proc_arrancado_l", id, cmd)
                        } else {
                            let code = ev.get("codigo").and_then(|c| c.as_i64());
                            cf3(
                                "proc_fim_l",
                                id,
                                wire_state(state),
                                code.unwrap_or(-1).to_string()
                            )
                        };
                        face.line(face::Tone::Meta, &s);
                    }
                }
                // the stage and its model (plan, answer) — the meta
                // line: the user follows who does what
                Some("modelo") => {
                    let stage = ev.get("etapa").and_then(|t| t.as_str()).unwrap_or("");
                    let model = ev.get("modelo").and_then(|m| m.as_str()).unwrap_or("");
                    if !stage.is_empty() && !model.is_empty() {
                        face.line(face::Tone::Meta, &cf2("modelo_l", stage, model));
                    }
                }
                // 5.12 (P1.4): a sub-agent started/finished — the
                // meta line in the TUI (the sub's internal work is
                // invisible; the summary comes back in the tool result)
                Some("subagente") => {
                    let kind = ev.get("tipo").and_then(|t| t.as_str()).unwrap_or("");
                    let state = ev.get("estado").and_then(|e| e.as_str()).unwrap_or("");
                    if !kind.is_empty() && !state.is_empty() {
                        let request = ev
                            .get("pedido")
                            .and_then(|p| p.as_str())
                            .unwrap_or("");
                        let s = if state == "arrancado" && !request.is_empty() {
                            cf2("subagente_l", wire_tag(kind), request)
                        } else {
                            cf2("subagente_l", wire_tag(kind), wire_state(state))
                        };
                        face.line(face::Tone::Meta, &s);
                    }
                }
                // the continuous task (the auto-continue): the daemon
                // is advancing the plan (the user sees the daemon
                // working between steps, without having to say
                // "continue")
                Some("status") => {
                    if let Some(m) = ev.get("msg").and_then(|m| m.as_str()) {
                        face.line(face::Tone::Meta, &format!("nous: {m}"));
                    }
                }
                // 2026-12-20: the model is thinking (the user sees the
                // model working — like OpenCode's real-time feedback)
                Some("thinking") => {
                    if let Some(m) = ev.get("msg").and_then(|m| m.as_str()) {
                        face.thinking(m);
                    }
                }
                // 5.12 (P1.2): the conversation plan changed (the
                // agent's tool) — the TUI's fixed block (the text
                // face draws the lines)
                Some("todo") => {
                    let tasks: Vec<(String, String)> = ev
                        .get("tasks")
                        .and_then(|t| t.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|t| {
                                    Some((
                                        t["text"].as_str()?.to_string(),
                                        t["state"].as_str()?.to_string(),
                                    ))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    face.todo(&tasks);
                }
                // 5.12 (P2.5): the edit review (optional) — the
                // diff on the screen (the TUI's color by sign) and
                // the s/n question; the answer comes back via /v1/auth
                // (the SAME endpoint as the shell, the id is unique)
                Some("revisao") => {
                    let id = ev
                        .get("id")
                        .and_then(|i| i.as_str())
                        .unwrap_or("")
                        .to_string();
                    let file = ev
                        .get("ficheiro")
                        .and_then(|f| f.as_str())
                        .unwrap_or("")
                        .to_string();
                    let diff = ev
                        .get("diff")
                        .and_then(|d| d.as_str())
                        .unwrap_or("")
                        .to_string();
                    face.line(face::Tone::Title, &cf1("review_pref", &file));
                    for l in diff.lines() {
                        face.line(face::Tone::Diff, l);
                    }
                    // 5.16m: the decision is a CARD (the OpenCode
                    // style: the options on the screen, arrows +
                    // enter) — the daemon keeps the old answer values
                    let opts = [
                        ct("review_op_sim").to_string(),
                        ct("review_op_nao").to_string(),
                    ];
                    let r = face
                        .select(&cf1("review_pref", file), "", &opts, crate::tui::SELECT_BODY_MAX)
                        .unwrap_or(None);
                    let norm = match r {
                        Some(0) => "s",
                        _ => "n",
                    };
                    let _ = post_json(
                        base,
                        "/v1/auth",
                        &serde_json::json!({ "id": id, "resposta": norm }),
                    );
                }
                Some("auth") => {
                    let id = ev
                        .get("id")
                        .and_then(|i| i.as_str())
                        .unwrap_or("")
                        .to_string();
                    let cmd = ev
                        .get("cmd")
                        .and_then(|c| c.as_str())
                        .unwrap_or("")
                        .to_string();
                    // 5.13 (T2): the user chooses the SCOPE of the
                    // authorization (the Nous only informed when the
                    // stream fell — fixed)
                    // 5.16m: the decision is a CARD (the OpenCode
                    // style: the options on the screen, arrows +
                    // enter — it can no longer be lost in the
                    // stream, the 5.13 measured failure). The
                    // daemon keeps the old answer values
                    // 5.69 (the measured TUI defect): the card is
                    // SELF-CONTAINED — the FULL command (wrapped,
                    // never cut) + the REASONS of the ask, so the
                    // user approves what they can read. The
                    // "sempre" that does not count (inline code)
                    // says so, with the way out (script in a file)
                    let motivos: Vec<serde_json::Value> = ev
                        .get("motivos")
                        .and_then(|m| m.as_array())
                        .map(|a| {
                            a.iter()
                                .filter(|v| v.get("tipo").is_some())
                                .cloned()
                                .collect()
                        })
                        .unwrap_or_default();
                    // 5.74: the model's intent at the TOP of the card
                    // (MEASURED 2026-12-23, Lysis: the card showed the
                    // command + the policy reasons, but the user
                    // couldn't tell WHAT THE MODEL WANTS TO DO — "I
                    // don't know what you're asking me to authorize")
                    let motivo = ev
                        .get("motivo")
                        .and_then(|m| m.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    // 5.77: WHAT THE COMMAND DOES (plain words, the
                    // user's language) — the card's FIRST line.
                    // MEASURED 2026-12-23 (the user): the project is
                    // SHARED, "for me it is not necessary, but the
                    // people must know what they are authorizing" —
                    // the raw command below is meaningless to a
                    // stranger; the resumo is not (motivo says WHY
                    // the model needs it; resumo says WHAT it does)
                    let resumo = ev
                        .get("resumo")
                        .and_then(|m| m.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    let mut body = String::new();
                    let mut has_inline = false;
                    if !resumo.is_empty() {
                        body.push_str(&cf1("auth_resumo_cmd", &resumo));
                        body.push('\n');
                        body.push('\n');
                    }
                    if !motivo.is_empty() {
                        body.push_str(&cf1("auth_motivo_modelo", &motivo));
                        body.push('\n');
                        body.push('\n');
                    }
                    for m in &motivos {
                        let tipo = m.get("tipo").and_then(|t| t.as_str()).unwrap_or("");
                        let det = m.get("detalhe").and_then(|t| t.as_str()).unwrap_or("");
                        let line = match tipo {
                            "fora_lista" => cf1("auth_motivo_fora", det),
                            "codigo_inline" => {
                                has_inline = true;
                                cf1("auth_motivo_inline", det)
                            }
                            "git_destructivo" => cf1("auth_motivo_git", det),
                            _ => continue,
                        };
                        body.push_str(&line);
                        body.push('\n');
                    }
                    if has_inline {
                        body.push_str(ct("auth_motivo_inline_dica"));
                        body.push('\n');
                    }
                    body.push_str("```\n");
                    body.push_str(&cmd);
                    body.push_str("\n```");
                    let title = if motivos.is_empty() {
                        ct("auth_titulo").to_string()
                    } else {
                        ct("auth_titulo_shell").to_string()
                    };
                    let opts = [
                        ct("shell_op_s").to_string(),
                        ct("shell_op_sessao").to_string(),
                        ct("shell_op_projeto").to_string(),
                        ct("shell_op_global").to_string(),
                        ct("shell_op_n").to_string(),
                    ];
                    let r = face
                        .select(&title, &body, &opts, 18)
                        .unwrap_or(None);
                    let norm = match r {
                        Some(0) => "s",
                        Some(1) => "sessao",
                        Some(2) => "projeto",
                        Some(3) => "global",
                        _ => "n",
                    };
                    let _ = post_json(
                        base,
                        "/v1/auth",
                        &serde_json::json!({ "id": id, "resposta": norm }),
                    );
                }
                // 5.16l: a paused tool call (the form elicitation) —
                // the SERVER's card: the action preview (markdown,
                // in the user's language), the question, the
                // choices (the server's labels). The user picks
                // one (or cancels); the daemon retries the
                // identical call with the choice
                Some("aprovacao") => {
                    let id = ev
                        .get("id")
                        .and_then(|i| i.as_str())
                        .unwrap_or("")
                        .to_string();
                    let server = ev
                        .get("server")
                        .and_then(|s| s.as_str())
                        .unwrap_or("")
                        .to_string();
                    let tool = ev
                        .get("tool")
                        .and_then(|t| t.as_str())
                        .unwrap_or("")
                        .to_string();
                    let titulo = ev
                        .get("titulo")
                        .and_then(|t| t.as_str())
                        .unwrap_or("")
                        .to_string();
                    let mensagem = ev
                        .get("mensagem")
                        .and_then(|m| m.as_str())
                        .unwrap_or("")
                        .to_string();
                    let escolhas: Vec<String> = ev
                        .get("escolhas")
                        .and_then(|e| e.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|c| c.get("n").and_then(|n| n.as_str()).map(String::from))
                                .collect()
                        })
                        .unwrap_or_default();
                    // 5.16m: the decision is a CARD (the OpenCode
                    // style): the server's question + preview as
                    // the body (the server localizes them), the
                    // server's labels as the options
                    let title = cf2("aprovacao_pref", &server, &tool);
                    let body = if titulo.is_empty() {
                        mensagem
                    } else if mensagem.is_empty() {
                        titulo
                    } else {
                        format!("{titulo}\n\n{mensagem}")
                    };
                    // the answer is the CHOICE'S INDEX (the values
                    // are the server's — the code never names
                    // them); None = the user canceled ("-1")
                    let r = face
                        // 5.69: the action preview is READ before the
                        // pick (the server's markdown, not a list)
                        .select(&title, &body, &escolhas, 12)
                        .unwrap_or(None);
                    let escolha = match r {
                        Some(i) => i.to_string(),
                        None => "-1".to_string(),
                    };
                    let _ = post_json(
                        base,
                        "/v1/approval",
                        &serde_json::json!({ "id": id, "escolha": escolha }),
                    );
                }
                Some("f") => {
                    let payload = ev
                        .get("payload")
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!({}));
                    // the final text is authoritative (secrets
                    // resolved): it replaces the one in stream. No
                    // answer (error/cancelled): finalize the
                    // partial (the user sees how far it got)
                    match payload.get("resposta").and_then(|r| r.as_str()) {
                        Some(ans) => face.delta_end(ans),
                        None => {
                            if !acc.is_empty() {
                                face.delta_end(&acc);
                            }
                        }
                    }
                    return (Some(payload), acc);
                }
                _ => {}
            }
        }
    })();
    face.stream_rid(None);
    match payload {
        Some(p) => Ok(p),
        None => {
            // the stream fell before the end: finalize the partial
            // (if any) so as not to contaminate the next message,
            // and return the error (the caller falls back to buffered)
            if !acc.is_empty() {
                face.delta_end(&acc);
            }
            anyhow::bail!("{}", ct("stream_caiu"))
        }
    }
}

/// The REPL ask's parameters (5.40c: the struct replaces the 8 args)
struct ReplAskParams<'a> {
    base: &'a str,
    face: &'a mut dyn face::Face,
    ctx: &'a str,
    line: &'a str,
    images: &'a [String],
    cwd: &'a std::path::Path,
    rid: &'a str,
    agent: Option<&'a str>,
}

fn repl_ask(p: ReplAskParams) -> Result<()> {
    let ReplAskParams {
        base, face, ctx, line, images, cwd, rid, agent,
    } = p;
    face.thinking(ct("a_pensar"));
    // 5.16s: the answer's wall time (the diagnostic line under the
    // reply, like opencode: the user sees at a glance whether the
    // cost is the LLM or the rest). The daemon also logs "proxy Xms"
    let t0 = std::time::Instant::now();
    let mut body = serde_json::json!({ "pergunta": line, "ctx": ctx });
    if !images.is_empty() {
        body["imagens"] = serde_json::json!(images);
    }
    // 5.12 (P2.4): the conversation's agent (instructions + model +
    // tools in place of the default coding agent)
    if let Some(a) = agent {
        body["agente"] = serde_json::json!(a);
    }
    // 5.10: the user's CWD (the file/shell tools operate here and
    // the prompt's <env> block also uses it); the rid is ours (Esc =
    // cancel; diff/revert later); snap requests the CoW snapshot (A4)
    body["cwd"] = serde_json::json!(cwd.display().to_string());
    body["rid"] = serde_json::json!(rid);
    body["snap"] = serde_json::json!(true);
    // 5.10 (B): the chat goes in stream (the model speaks as it
    // arrives; Esc cancels). Any failure = the buffered path (byte
    // for byte the old one). Vision stays buffered (the image
    // upstream is not the one from the stream)
    let (v, streamed) = if images.is_empty() {
        match ask_stream(base, face, &body, rid) {
            Ok(p) => (p, true),
            Err(_) => (post_json(base, "/v1/ask", &body)?, false),
        }
    } else {
        (post_json(base, "/v1/ask", &body)?, false)
    };
    face.stop_thinking();
    match v["resposta"].as_str() {
        Some(ans) => {
            if let Some(st) = v["status"].as_str() {
                if st != "ok" {
                    face.line(face::Tone::Warning, &format!("[status: {st}]"));
                }
            }
            // build 5.8: which brain answered (the daemon decides:
            // local / upstream:modelo / visao:modelo) — the
            // transparency of the agents' proxy, now in the chat
            if let Some(cb) = v["cerebro"].as_str() {
                face.line(face::Tone::Meta, &cf1("cerebro_pref", cb));
            }
            // in stream the answer already went out (the final
            // DeltaFim replaced the partial) — only buffered shows it
            if !streamed {
                face.line(face::Tone::Body, ans);
            }
            // 5.16s: "resposta em Xs" — after the reply, in both
            // the stream and the buffered path
            face.line(
                face::Tone::Meta,
                &cf1(
                    "resposta_em",
                    format!("{:.1}s", t0.elapsed().as_secs_f64()),
                ),
            );
        }
        None => face.line(face::Tone::Error, &cf1("erro_2", v["error"].as_str().unwrap_or(ct("falha_no_ask")))),
    }
    Ok(())
}

/// 5.10 (A4): `diff` — show what the last ask changed (snapshot
/// vs disk). The TUI colors per line (Tomo::Diff); the text face
/// shows the text as-is (the +/- prefix already carries the meaning)
fn diff_action(
    base: &str,
    face: &mut dyn face::Face,
    cwd: &std::path::Path,
    last_rid: Option<&str>,
) -> Result<()> {
    let Some(rid) = last_rid else {
        face.line(face::Tone::Meta, ct("sem_ask"));
        return Ok(());
    };
    let body = serde_json::json!({ "rid": rid, "cwd": cwd.display().to_string() });
    let v = post_json(base, "/v1/diff", &body)?;
    if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
        face.line(face::Tone::Error, &format!("diff: {err}"));
        return Ok(());
    }
    if v.get("vazio").and_then(|x| x.as_bool()) == Some(true) {
        face.line(
            face::Tone::Meta,
            v["nota"].as_str().unwrap_or(ct("sem_snapshots_cli")),
        );
        return Ok(());
    }
    let mut total = 0usize;
    if let Some(fs) = v.get("ficheiros").and_then(|f| f.as_array()) {
        for f in fs {
            let path = f["path"].as_str().unwrap_or("?");
            let added = f["mais"].as_u64().unwrap_or(0);
            let removed = f["menos"].as_u64().unwrap_or(0);
            // 5.11 (S6): file CREATED by the ask (revert deletes it)
            let is_new = f["novo"].as_bool().unwrap_or(false);
            total += 1;
            let args: Vec<String> = vec![
                path.to_string(),
                added.to_string(),
                removed.to_string(),
                if is_new {
                    ct("novo_revert").to_string()
                } else {
                    String::new()
                },
            ];
            face.line(
                face::Tone::Title,
                &fill(ct("diff_linha"), &args.iter().map(|x| x.as_str()).collect::<Vec<_>>()),
            );
            if let Some(txt) = f["texto"].as_str() {
                for l in txt.lines() {
                    face.line(face::Tone::Diff, l);
                }
            }
        }
    }
    if total == 0 {
        face.line(face::Tone::Meta, ct("sem_fich_diff"));
    } else {
        face.line(face::Tone::Meta, ct("revert_desfaz"));
    }
    Ok(())
}

/// 5.10 (A4): `revert` — undo the last ask's changes (restore the
/// snapshots to disk and delete the rid's directory)
fn revert_action(
    base: &str,
    face: &mut dyn face::Face,
    cwd: &std::path::Path,
    last_rid: Option<&str>,
) -> Result<()> {
    let Some(rid) = last_rid else {
        face.line(face::Tone::Meta, ct("sem_ask_rev"));
        return Ok(());
    };
    let body = serde_json::json!({ "rid": rid, "cwd": cwd.display().to_string() });
    let v = post_json(base, "/v1/revert", &body)?;
    if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
        face.line(face::Tone::Error, &format!("revert: {err}"));
        return Ok(());
    }
    if v.get("vazio").and_then(|x| x.as_bool()) == Some(true) {
        face.line(
            face::Tone::Meta,
            v["nota"].as_str().unwrap_or(ct("nada_reverter")),
        );
        return Ok(());
    }
    if let Some(rest) = v.get("restaurados").and_then(|r| r.as_array()) {
        let names: Vec<&str> =
            rest.iter().filter_map(|x| x.as_str()).collect();
        if !names.is_empty() {
            face.line(
                face::Tone::Ok,
                &cf1("restaurados", names.join(", ")),
            );
        }
    }
    // 5.11 (S6): the ask's creations were deleted by the revert
    if let Some(ap) = v.get("apagados").and_then(|a| a.as_array()) {
        let names: Vec<&str> = ap.iter().filter_map(|x| x.as_str()).collect();
        if !names.is_empty() {
            face.line(
                face::Tone::Ok,
                &cf1("apagados_ask", names.join(", ")),
            );
        }
    }
    Ok(())
}

/// 5.12 (P1.1): `processos` — the table of background processes
/// (the daemon keeps them; the "matar <id>" command stops them)
fn processes_action(base: &str, face: &mut dyn face::Face) -> Result<()> {
    let v = post_json(base, "/v1/proc", &serde_json::json!({}))?;
    if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
        face.line(face::Tone::Error, &cf1("processos_pref", err));
        return Ok(());
    }
    if v.get("vazio").and_then(|x| x.as_bool()) == Some(true) {
        face.line(face::Tone::Meta, ct("sem_processos"));
        return Ok(());
    }
    if let Some(ps) = v.get("processos").and_then(|p| p.as_array()) {
        for p in ps {
            face.line(
                face::Tone::Meta,
                p.as_str().unwrap_or("").trim(),
            );
        }
    }
    face.line(face::Tone::Meta, ct("matar_dica"));
    Ok(())
}

/// build 5: the text face — the REPL of always, for pipe, ssh,
/// log and as a fallback when the TUI does not run. The logic does
/// not live here: it lives in conversation() (the brain), shared
/// with the TUI.
fn repl(base: &str, cfg_file: &str) -> Result<()> {
    let cwd = std::env::current_dir().unwrap_or_default();
    let (project, marker) = detect_project(&cwd);
    let ctx = format!(
        "CLI interativa (REPL). CWD: {}{}",
        cwd.display(),
        if project.is_empty() {
            String::new()
        } else {
            format!(
                ". Projeto atual: {projeto} (detetado por {marker})",
                projeto = project,
                marker = marker
            )
        }
    );
    println!("{}", ct("banner"));
    println!("{}", cf1("estamos_em", cwd.display().to_string()));
    if project.is_empty() {
        println!("{}", ct("projeto_nenhum"));
    } else {
        println!("{}", cf2("projeto_por", project, marker));
    }
    println!("{}", ct("ajuda_dica"));
    let mut face = face::Text;
    conversation(base, &mut face, &ctx, &cwd, cfg_file)
}

const HELP_PT: &str = "comandos:\n  (em ingles tambem: /new, open, memory, /agent, kill, processes, tasks, task stop)\n  <pergunta>     pergunta a memoria (via grafo)\n  <pergunta> + caminho de imagem (png/jpg/...)\n                 visao: o daemon le o ficheiro e manda ao\n                 modelo de visao (ex.: analisa C:\\a\\b\\erro.png);\n                 arrasta o ficheiro ou cola o caminho (Ctrl+V);\n                 screenshot no clipboard: F8 ou Ctrl+V (anexa\n                 [img]; esc remove; sem texto eu pergunto o que\n                 fazer com ela)\n  ! <cmd>        executa no shell (pede autorizacao)\n  @ <tarefa>     loop de agente: o Nous decide os comandos e pede cada um (por defeito tudo pede; 'sempre' cria a excecao no grafo)\n  /nome [args]   comando personalizado: o corpo do .md vira o\n                 pedido ($ARGUMENTOS = o que vai depois do /nome).\n                 Ficheiros em .nous\\commands (projeto) e\n                 %LOCALAPPDATA%\\Nous\\commands (casa); o projeto\n                 vence\n  /agente [nome] troca o agente da conversa (instrucoes + modelo +\n                 tools em .md, nos mesmos sitios); /agente = a\n                 lista; /agente none = volta ao padrao\n  /novo          nova sessao neste projeto: a conversa recomeca do\n                 zero (o contexto velho sai); a memoria do grafo\n                 nao e tocada\n  /sessoes       lista as conversas (os segmentos globais)\n  /sessao <n>    reabre a conversa n (o contexto volta a esse\n                 ponto; a conversa actual fica guardada)\n  canvas [msg]   abre o canvas (superficie visual)\n  abrir <url>    abre no browser\n  web <url>      busca a pagina e guarda na memoria (depois eu\n                 respondo sobre ela — o acesso a internet e este)\n  tarefas      as tarefas agendadas (a lista + os alertas\n                 pendentes; ler aqui marca-os lidos); a criacao\n                 e minha: pede no chat (ex.: 'fica atento ao X a\n                 cada 15 min e avisa-me'); eu corro-as mesmo sem\n                 a janela aberta\n  tarefa parar <id>   para uma tarefa agendada\n  memoria [fich] o ficheiro .md local na memoria:\n                 memoria <ficheiro .md> ingere (re-executar\n                 atualiza; hash igual = sem mudancas); memoria sem\n                 args = a lista (apagado do disco = aviso)\n  tools          as ferramentas que eu tenho (builtin + MCP) e o\n                 estado dos servidores MCP\n  mcps           os servidores MCP ligados (estado + motivo se\n                 caido) + o catalogo de servidores uteis; mcps add\n                 <chave> [client_id] liga um novo (backup do\n                 config; reinicia o daemon; o google pede o\n                 client_id)\n  diff           o que o ultimo ask mudou (ficheiro a ficheiro)\n  revert         desfaz as mudancas do ultimo ask\n  processos      os comandos em segundo plano (o Nous lanca builds\n                 longos assim; matar <id> para um)\n  ajuda          esta ajuda\n  sair           encerra";
const HELP_EN: &str = "commands:\n  <question>     ask the memory (via graph)\n  <question> + path to an image (png/jpg/...)\n                 vision: the daemon reads the file and sends it to\n                 the vision model (e.g.: analyze C:\\a\\b\\error.png);\n                 drag the file or paste the path (Ctrl+V);\n                 screenshot in the clipboard: F8 or Ctrl+V (attaches\n                 [img]; esc removes it; without text I ask what to\n                 do with it)\n  ! <cmd>        run in the shell (asks for authorization)\n  @ <task>       agent loop: Nous decides the commands and asks for\n                 each one (by default everything asks; 'always' creates\n                 the exception in the graph)\n  /name [args]   custom command: the body of the .md becomes the\n                 request ($ARGUMENTOS = what comes after /name).\n                 Files in .nous\\commands (project) and\n                 %LOCALAPPDATA%\\Nous\\commands (house); the project\n                 wins\n  /agent [name]  switch the conversation agent (instructions + model +\n                 tools in .md, in the same places); /agent = the\n                 list; /agent none = back to the default\n  /new           new session in this project: the conversation\n                 starts from zero (the old context leaves); the\n                 graph's memory is not touched\n  /sessions      list the conversations (the global segments)\n  /session <n>   reopen conversation n (the context returns\n                 to that point; the current conversation is saved)\n  canvas [msg]   open the canvas (visual surface)\n  open <url>     open in the browser\n  web <url>      fetch the page and store it in memory (then I\n                 answer about it - the internet access is this one)\n  tasks          the scheduled tasks (the list + the pending\n                 alerts; reading here marks them read); the\n                 creation is mine: ask in the chat (e.g. 'watch X\n                 every 15 min and alert me'); I run them even with\n                 the window closed\n  task stop <id> stop a scheduled task\n  memory [file]  the local .md file in memory:\n                 memory <file .md> ingests (re-running updates;\n                 same hash = no changes); memory with no args =\n                 the list (deleted from disk = warning)\n  tools          the tools I have (builtin + MCP) and the state of\n                 the MCP servers\n  mcps           the connected MCP servers (state + the reason\n                 when down) + the catalog of useful ones; mcps add\n                 <key> [client_id] connects a new one (config\n                 backup; daemon restart; google needs the\n                 client_id)\n  diff           what the last ask changed (file by file)\n  revert         undo the last ask's changes\n  processes      the commands in the background (Nous starts long\n                 builds this way; kill <id> for one)\n  help           this help\n  exit           close (sair works too)";

/// the REPL's help in the UI's language. The commands are
/// bilingual (EN base, PT alias — the original commands already
/// worked this way: sair|exit, ajuda|help); the help shows the
/// names of its own language first
fn ajuda() -> &'static str {
    match crate::lang::cli() {
        crate::lang::Idioma::Pt => HELP_PT,
        crate::lang::Idioma::En => HELP_EN,
    }
}

/// 5.16h: a built-in command in both languages (EN base, PT
/// translation). The keyword matches whole (end of line or a
/// following space — "openstreetmap" is not "open") and returns
/// the trimmed rest (empty = the bare command). None = not a
/// command (the line goes on as a normal question)
fn cmd_bil(line: &str, en: &str, pt: &str) -> Option<String> {
    for k in [en, pt] {
        if line == k {
            return Some(String::new());
        }
        if let Some(r) = line.strip_prefix(k) {
            // a keyword that ends in a space already carries the
            // boundary; one without it must end on a whole word
            // ("openstreetmap" is not "open")
            if k.ends_with(' ') || r.is_empty() || r.starts_with(' ') {
                return Some(r.trim().to_string());
            }
        }
    }
    None
}

/// build 5: the conversation's brain — the single logic, used by
/// the two faces (text and TUI). The input and the output pass
/// through the face; the daemon continues to be the executor of
/// everything.
/// build 5.4: cwd comes in to resolve relative image paths
/// (the user is here; the daemon may be in any CWD)
fn conversation(
    base: &str,
    face: &mut dyn face::Face,
    ctx: &str,
    cwd: &Path,
    cfg_file: &str,
) -> Result<()> {
    // 5.10 (A4): the rid of the last ask (the diff/revert commands
    // point to it; the user sees what the Nous changed and undoes)
    let mut last_rid: Option<String> = None;
    // 5.12 (P2.4): the conversation's agent (None = the default
    // coding agent; /agente <name> switches, /agente none goes back)
    let mut current_agent: Option<String> = None;
    loop {
        let line = match face.pending_input()? {
            Some(l) => l,
            None => break, // EOF (text face: Ctrl+D)
        };
        if line.is_empty() {
            continue;
        }
        match line.as_str() {
            "sair" | "exit" | "quit" | "q" => break,
            "ajuda" | "help" | "?" => {
                face.line(face::Tone::Meta, ajuda());
                // 5.12 (P2.3): the available custom commands
                // (project + house; the project wins)
                for (name, path) in comandos::list(cwd) {
                    face.line(
                        face::Tone::Meta,
                        &format!("/{}  ({})", name, path.display()),
                    );
                }
                continue;
            }
            // 5.10 (A4): see what the last ask changed / undo
            "diff" => {
                diff_action(base, face, cwd, last_rid.as_deref())?;
                continue;
            }
            "revert" => {
                revert_action(base, face, cwd, last_rid.as_deref())?;
                continue;
            }
            // 5.12 (P1.1): the background processes (5.16h: the EN
            // name too — the base language)
            "processos" | "proc" | "processes" => {
                processes_action(base, face)?;
                continue;
            }
            _ => {}
        }
        // 5.12 (P1.1): kill a background process (5.16h: kill|matar)
        if let Some(id) = cmd_bil(&line, "kill ", "matar ") {
            if id.is_empty() {
                face.line(face::Tone::Meta, ct("uso_matar"));
            } else {
                let v = post_json(base, "/v1/proc/kill", &serde_json::json!({ "id": id }))?;
                if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
                    face.line(face::Tone::Error, &cf1("matar_erro", err));
                } else {
                    face.line(face::Tone::Ok, &cf1("matar_ok", &id));
                }
            }
            continue;
        }
        // direct user actions (the user asked for them = they are authorized)
        if let Some(cmd) = line.strip_prefix('!') {
            cmd_action(base, face, cmd.trim())?;
            continue;
        }
        // build 2: task for the agent loop — the Nous decides the
        // commands; the policy applies to each one (by default asks)
        if let Some(task) = line.strip_prefix('@') {
            let task = task.trim();
            if task.is_empty() {
                face.line(face::Tone::Meta, ct("uso_task"));
            } else {
                agent_task(base, face, ctx, task)?;
            }
            continue;
        }
        if line == "canvas" || line.starts_with("canvas ") {
            let msg = line.strip_prefix("canvas").unwrap().trim().to_string();
            canvas_action(
                base,
                face,
                if msg.is_empty() { ct("canvas_pergunta") } else { &msg },
            )?;
            continue;
        }
        // 5.16h: open|abrir (EN base)
        if let Some(url) = cmd_bil(&line, "open ", "abrir ") {
            if url.is_empty() {
                face.line(face::Tone::Meta, ct("uso_abrir"));
            } else if let Err(e) = crate::daemon::open_in_browser(&url) {
                face.line(face::Tone::Error, &cf1("erro_2", format!("{e}")));
            } else {
                face.line(face::Tone::Meta, &cf1("aberto_browser", &url));
            }
            continue;
        }
        // build 5.6: the web as a memory source — the daemon fetches
        // the page and stores it in the graph; then memory answers
        if let Some(u) = line.strip_prefix("web ") {
            let url = u.trim();
            if url.is_empty() {
                face.line(face::Tone::Meta, ct("uso_web_cli"));
            } else {
                web_action(base, face, url)?;
            }
            continue;
        }
        // build 5.14: the local file as a memory source.
        // `memoria` = list; `memoria <ficheiro .md>` = ingest. Only
        // intercepts if the argument ends in .md (otherwise the
        // line is a normal question to the model — zero surprise,
        // the discipline of the custom commands)
        // 5.16h: memory|memoria (EN base)
        if let Some(rest) = cmd_bil(&line, "memory", "memoria") {
            if rest.is_empty() || rest.to_lowercase().ends_with(".md") {
                memory_action(base, face, &rest)?;
                continue;
            }
        }
        // build 5.7: the brain's tools (builtin + MCP) — the
        // user sees what the Nous has at its disposal (and the
        // state of the MCP servers; the "recognize" of the servers
        // is measurable)
        if line == "tools" {
            tools_action(base, face)?;
            continue;
        }
        // build 5.16: /mcps — the connected MCP servers (state +
        // the last reason) + the curated catalog; /mcps add <key>
        // connects a new one (config backup; daemon restart)
        if line == "mcps"
            || line.starts_with("mcps ")
            || line == "/mcps"
            || line.starts_with("/mcps ")
        {
            mcps_action(base, face, cfg_file, &line)?;
            continue;
        }
        // 5.12 (P2.4): /agente — the conversation's agent (no name =
        // the list; none = go back to the default coding agent)
        // 5.16h: /agent|/agente (EN base)
        if let Some(rest) = cmd_bil(&line, "/agent", "/agente") {
            agent_action(face, cwd, &rest, &mut current_agent);
            continue;
        }
        // 5.13 (new session): /novo — this project's conversation
        // restarts (the daemon marks the session start; the previous
        // exchanges leave the context and the TUI restore). The
        // memory (the graph) is not touched. 5.16h: /new too (the
        // EN base)
        if line == "/new" || line == "/novo" {
            new_session_action(base, face, cwd);
            continue;
        }
        // 5.70: /rasto — the action trail (what the agent did: the
        // tools, the targets, the state, the output, the diffs).
        // /rasto <n> = the last n (max 200). The web has the same
        // door as an HTML canvas (/v1/rasto, the nav's button)
        if let Some(rest) = cmd_bil(&line, "/trace", "/rasto")
            .or_else(|| cmd_bil(&line, "trace", "rasto"))
        {
            let n = rest
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|v| *v > 0)
                .unwrap_or(25)
                .min(200);
            rasto_action(base, face, n)?;
            continue;
        }
        // 5.42: /sessoes — list the conversations; /sessao <n>
        // reopens conversation n (the global session's segments)
        if let Some(rest) = cmd_bil(&line, "/sessions", "/sessoes") {
            sessoes_action(base, face, &rest);
            continue;
        }
        if let Some(rest) = cmd_bil(&line, "/session", "/sessao") {
            sessoes_action(base, face, &rest);
            continue;
        }
        // 5.16t: the scheduled tasks (the daemon runs them even
        // with the window closed): `tarefas`/`tasks` = the list
        // (the tasks + the pending alerts, which are marked read)
        // and `tarefa parar <id>`/`task stop <id>` = stop. The
        // creation is the model's door (the schedule_task tool,
        // when the user asks for a recurring task) — a line with
        // anything after the keyword is a normal question
        if let Some(rest) = cmd_bil(&line, "tasks", "tarefas") {
            if rest.is_empty() {
                tarefas_action(base, face)?;
                continue;
            }
        }
        if let Some(rest) = cmd_bil(&line, "task", "tarefa") {
            let r = rest.trim();
            if let Some(id) = r
                .strip_prefix("parar ")
                .or_else(|| r.strip_prefix("stop "))
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                parar_tarefa_action(base, face, id)?;
                continue;
            }
        }
        // 5.17e: the month's finances (the short summary — the full
        // report is the model's door: ask in the chat). `financas` =
        // the current month; `financas YYYY-MM` = that month; any
        // other argument = a normal question (zero surprise)
        if let Some(rest) = cmd_bil(&line, "finances", "financas") {
            if rest.is_empty() {
                financas_action(base, face, None)?;
                continue;
            }
            if crate::fin::valid_mes(&rest) {
                financas_action(base, face, Some(&rest))?;
                continue;
            }
        }
        // 5.12 (P2.3): custom commands /nome [args] — the
        // body of the .md becomes the request ($ARGUMENTOS = the
        // arguments; the project beats the house). Invalid name =
        // the line goes to the model as a normal question (zero
        // surprise)
        if let Some(rest) = line.strip_prefix('/') {
            if !rest.starts_with('/') {
                let mut parts = rest.splitn(2, ' ');
                let name = parts.next().unwrap_or("").trim().to_lowercase();
                let args = parts.next().unwrap_or("").trim();
                if comandos::valid_name(&name) {
                    match comandos::find(cwd, &name) {
                        Some((body, path)) => {
                            let expanded = comandos::expand(&body, args);
                            face.line(face::Tone::Meta, &cf2("comando_exp", name, path.display().to_string()));
                            let rid = new_rid();
                            last_rid = Some(rid.clone());
                            repl_ask(ReplAskParams {
                                base, face, ctx,
                                line: &expanded, images: &[],
                                cwd, rid: &rid,
                                agent: current_agent.as_deref(),
                            })?;
                        }
                        None => {
                            let (proj, home) = comandos::dirs(cwd);
                            face.line(
                                face::Tone::Meta,
                                &cf3(
                                    "comando_nao_existe",
                                    name,
                                    proj.display().to_string(),
                                    home
                                        .map(|c| c.display().to_string())
                                        .unwrap_or_else(|| ct("sem_dir_user").to_string())
                                ),
                            );
                        }
                    }
                    continue;
                }
            }
        }
        // build 5.4: the line may have image paths (pasted or
        // dragged). Splits into text + valid paths; the clean
        // text goes to the model and the paths to the daemon (which
        // reads and encodes). A line with an image is NOT a
        // greeting nor a command: it is vision. No image = the
        // exact path of before
        let (question, imgs) = images_from(cwd, &line);
        if !imgs.is_empty() {
            face.line(
                face::Tone::Meta,
                &cf1("a_enviar_imgs", imgs.len().to_string()),
            );
            let rid = new_rid();
            last_rid = Some(rid.clone());
            repl_ask(ReplAskParams { base, face, ctx, line: &question, images: &imgs, cwd, rid: &rid, agent: current_agent.as_deref() })?;
            continue;
        }
        // greeting: the acceptance scenario ("ola" -> canvas with
        // a smile). The ask is deterministic (no LLM) and leaves
        // the conversation in the RAW; the canvas only on greeting
        // (not on tchau nor on obrigado).
        if intent::classify(&line) == intent::Intent::Greeting {
            let rid = new_rid();
            last_rid = Some(rid.clone());
            repl_ask(ReplAskParams { base, face, ctx, line: &line, images: &[], cwd, rid: &rid, agent: current_agent.as_deref() })?;
            let n = crate::text::norm_pt(&line);
            let farewell = n.contains("tchau") || n.contains("adeus");
            let thanks = n.contains("obrigado") || n.contains("obrigada") || n.contains("valeu");
            if !farewell && !thanks {
                canvas_action(base, face, ct("canvas_pergunta"))?;
            }
            continue;
        }
        let rid = new_rid();
        last_rid = Some(rid.clone());
        repl_ask(ReplAskParams { base, face, ctx, line: &line, images: &[], cwd, rid: &rid, agent: current_agent.as_deref() })?;
    }
    face.line(face::Tone::Meta, ct("ate_proxima"));
    Ok(())
}

/// 5.12 (P2.4): the /agente command — no name = the list of the
/// available ones (project + house) + the current one; /agente <name>
/// switches the conversation's agent (instructions + model + subset
/// of tools); /agente none goes back to the default coding agent
fn agent_action(
    face: &mut dyn face::Face,
    cwd: &Path,
    rest: &str,
    current: &mut Option<String>,
) {
    let name = rest.trim();
    if name.is_empty() {
        let list = agentes::list(cwd);
        if list.is_empty() {
            face.line(
                face::Tone::Meta,
                "sem agentes personalizados (ficheiros .md em .nous\\agents \
 do projeto ou %LOCALAPPDATA%\\Nous\\agents; /agente <nome> para \
 usar, /agente none para voltar ao padrao)",
            );
        } else {
            for a in &list {
                face.line(
                    face::Tone::Meta,
                    &format!(
                        "/agente {}  ({})  {}{}",
                        a.name,
                        a.origin,
                        a.model.as_deref().unwrap_or("router escolhe o modelo"),
                        if a.tools.is_empty() {
                            String::new()
                        } else {
                            format!("  [tools: {}]", a.tools.join(", "))
                        }
                    ),
                );
                if let Some(p) = a.instructions.lines().next() {
                    face.line(face::Tone::Meta, &format!("    {p}"));
                }
            }
        }
        face.line(
            face::Tone::Meta,
            &format!(
                "agente atual: {}",
                current.as_deref().unwrap_or("padrao (coding agent)")
            ),
        );
        return;
    }
    if name == "none" || name == "padrao" {
        *current = None;
        face.line(face::Tone::Ok, "agente: voltou ao padrao (coding agent)");
        return;
    }
    match agentes::find(cwd, name) {
        Some(a) => {
            *current = Some(a.name.clone());
            let tools_s = if a.tools.is_empty() {
                "todas".to_string()
            } else {
                a.tools.join(", ")
            };
            face.line(
                face::Tone::Ok,
                &format!(
                    "agente {}: modelo {} | tools {tools_s}",
                    a.name,
                    a.model.as_deref().unwrap_or("router escolhe")
                ),
            );
            if let Some(p) = a.instructions.lines().next() {
                face.line(face::Tone::Meta, &format!("instrucoes: {p}"));
            }
        }
        None => {
            face.line(
                face::Tone::Meta,
                &format!(
                    "agente '{nome}' nao encontrado (.nous\\agents do \
projeto + %LOCALAPPDATA%\\Nous\\agents; /agente para a lista)",
                    nome = name
                ),
            );
        }
    }
}

/// 5.13 (new session): the /novo command — this project's
/// conversation restarts. The daemon writes the session start
/// marker (by CWD: only this conversation restarts); the previous
/// exchanges leave the model's context and the TUI restore. The
/// memory (the graph) is NOT touched — the session is the
/// conversation, the memory is the graph. The area clears BEFORE
/// the confirmation (the TUI's Limpar deletes everything that
/// comes before)
fn new_session_action(base: &str, face: &mut dyn face::Face, cwd: &Path) {
    match post_json(
        base,
        "/v1/sessao/nova",
        &serde_json::json!({"cwd": cwd.display().to_string()}),
    ) {
        Ok(_) => {
            face.clear();
            face.line(face::Tone::Ok, ct("nova_sessao_ok"));
        }
        Err(e) => face.line(face::Tone::Error, &cf1("nova_sessao_falha", e.to_string())),
    }
}

/// 5.70: /rasto — the trail of the agent's actions (what it did:
/// the tools, the targets, the state, the output, the diffs). The
/// data is the daemon's /v1/rasto.json (the SAME ring the web's
/// /v1/rasto reads); the TUI and the text face (the REPL) draw the
/// same lines (the logic is shared — the face is the canvas)
fn rasto_action(base: &str, face: &mut dyn face::Face, n: usize) -> Result<()> {
    let v = match get_json(base, &format!("/v1/rasto.json?limit={n}")) {
        Ok(v) => v,
        Err(e) => {
            face.line(face::Tone::Error, &cf1("nova_sessao_falha", e.to_string()));
            return Ok(());
        }
    };
    let list = v
        .get("rasto")
        .and_then(|r| r.as_array())
        .cloned()
        .unwrap_or_default();
    if list.is_empty() {
        face.line(face::Tone::Meta, ct("rasto_vazio"));
        return Ok(());
    }
    face.line(
        face::Tone::Title,
        &cf1("rasto_titulo", list.len().to_string()),
    );
    // recent = newest first: flip it to a chronological timeline
    for e in list.iter().rev() {
        let ts = e.get("ts").and_then(|x| x.as_i64()).unwrap_or(0);
        let quando = chrono::DateTime::from_timestamp(ts, 0)
            .map(|d| d.with_timezone(&chrono::Local).format("%H:%M:%S").to_string())
            .unwrap_or_default();
        let f = e.get("ferramenta").and_then(|x| x.as_str()).unwrap_or("?");
        let alvo = e.get("alvo").and_then(|x| x.as_str()).unwrap_or("");
        let estado = match e.get("estado").and_then(|x| x.as_str()).unwrap_or("") {
            "erro" => ct("rasto_est_erro"),
            "repetida" => ct("rasto_est_rep"),
            "recusada" => ct("rasto_est_rec"),
            _ => ct("rasto_est_ok"),
        };
        let dur = e.get("dur_ms").and_then(|x| x.as_u64()).unwrap_or(0);
        let rid = e.get("rid").and_then(|x| x.as_str()).unwrap_or("");
        let saida = e.get("saida").and_then(|x| x.as_str()).unwrap_or("");
        let diff = e.get("diff").and_then(|x| x.as_str()).unwrap_or("");
        face.line(
            face::Tone::Meta,
            &format!("[{quando}] {f} — {estado} ({dur}ms)  {rid}"),
        );
        if !alvo.is_empty() {
            face.line(face::Tone::Meta, &format!("    {}: {alvo}", ct("rasto_alvo")));
        }
        if !saida.is_empty() {
            face.line(face::Tone::Meta, &format!("    {}", ct("rasto_saida")));
            let mut k = 0usize;
            for l in saida.lines() {
                k += 1;
                if k > 8 {
                    break;
                }
                let c: String = l.chars().take(200).collect();
                face.line(face::Tone::Meta, &format!("    | {c}"));
            }
        }
        if !diff.is_empty() {
            face.line(face::Tone::Meta, &format!("    {}", ct("rasto_diff")));
            for l in diff.lines() {
                face.line(face::Tone::Diff, l);
            }
        }
    }
    Ok(())
}

/// 5.42: /sessoes — list the conversations (the global session's
/// segments between the saved markers). /sessao <n> reopens
/// conversation n (the marker moves to the segment's start)
fn sessoes_action(base: &str, face: &mut dyn face::Face, arg: &str) {
    let arg = arg.trim();
    if arg.is_empty() {
        match get_json(base, "/v1/sessoes") {
            Ok(v) => {
                face.line(face::Tone::Meta, ct("wb_sessoes_lista"));
                if let Some(list) = v.get("sessoes").and_then(|s| s.as_array()) {
                    for s in list {
                        let idx = s.get("idx").and_then(|x| x.as_i64()).unwrap_or(0);
                        let n = s.get("n").and_then(|x| x.as_u64()).unwrap_or(0);
                        let atual = s.get("atual").and_then(|x| x.as_bool()).unwrap_or(false);
                        let primeira = s.get("primeira").and_then(|x| x.as_str()).unwrap_or("");
                        let mark = if atual { " *" } else { "" };
                        face.line(
                            face::Tone::Body,
                            &format!("  {idx}. ({n}) {primeira}{mark}"),
                        );
                    }
                } else {
                    face.line(face::Tone::Meta, "  (nenhuma)");
                }
                face.line(face::Tone::Meta, "  * = atual | /sessao <n> reabre");
            }
            Err(e) => face.line(face::Tone::Error, &cf1("nova_sessao_falha", e.to_string())),
        }
    } else if let Ok(n) = arg.parse::<i64>() {
        match post_json(
            base,
            "/v1/sessao",
            &serde_json::json!({"idx": n}),
        ) {
            Ok(v) => {
                if v.get("ok").and_then(|x| x.as_bool()) == Some(true) {
                    face.line(
                        face::Tone::Ok,
                        &cf1("wb_sessao_reaberta", n.to_string()),
                    );
                } else if let Some(e) = v.get("error").and_then(|x| x.as_str()) {
                    face.line(face::Tone::Error, e);
                }
            }
            Err(e) => face.line(face::Tone::Error, &cf1("nova_sessao_falha", e.to_string())),
        }
    } else {
        face.line(face::Tone::Meta, ct("wb_cmd_sessoes"));
    }
}

fn main() -> Result<()> {
// build 4: `nous` with no arguments = the chat (the user's face).
    // clap does not accept a default on the subcommand; the
    // pre-processing only in the exact case of zero arguments (flags
    // never trigger)
    let mut args: Vec<String> = std::env::args().collect();
    if args.len() == 1 {
        args.push("chat".to_string());
    }
let cli = Cli::parse_from(args);
let cfg = config::Config::load(&cli.config)?;
// build 5.15 (phase 4c): the UI language (pt/en from the
    // config [linguagem]); every user-visible string below
    // reads it (the daemon keeps its own lang(): same value)
crate::lang::set_cli(crate::lang::Idioma::parse(&cfg.linguagem.lingua));
// relative data_dir = relative to the config file (not the CWD), so
    // the executable works from any location. Resolved EARLY (before the
    // daemon guard): the 5.17 remote token lives in the data dir, and
    // every daemon call must present it
let mut data = cfg.data_dir.clone();
    if !data.is_absolute() {
        if let Some(parent) = std::path::Path::new(&cli.config).parent() {
            if !parent.as_os_str().is_empty() {
                data = parent.join(data);
            }
        }
    }
std::fs::create_dir_all(&data)?;
// 5.17 remote: the shared API token (data/api-token), read once before
    // any daemon call. The house is public via the Cloudflare tunnel and
    // the /v1/* gate is universal, so the CLI presents the token exactly
    // like any other client
    load_house_token(&data);
// build 4: guard against a duplicated daemon start REMOVED (2026-12-20):
    // the reqwest::blocking::get was blocking forever (the timeout was not
    // being respected), so the daemon never started. The daemon has its own
    // internal guard (the storage lock), so this external probe is not needed.
let raw = raw::RawLog::open(data.join("raw.jsonl"));
    let mpath = data.join("metrics.json");
    // The house running = it holds the store (single writer). The CLI
    // only opens the graph for commands that need it and that the
    // house does not do via the API (add-source, forget, daemon);
    // the others go through the API.
    let house = daemon_base(&cfg);
    let graph: Option<graph::Graph> = match &cli.cmd {
        // the eval is measurement only (does not open the graph; it
        // runs inside the house); the install does not open the
        // graph (the house may be inhabited: the .rl would be locked)
        Cmd::Init | Cmd::Ingest { .. } | Cmd::Eval | Cmd::Install => None,
        Cmd::Daemon
        | Cmd::AddSource { .. }
        | Cmd::Forget { .. }
        | Cmd::Dedupe { .. }
        | Cmd::SetStatus { .. }
        | Cmd::ClaimAdd { .. }
        | Cmd::SecretRotate { .. }
        | Cmd::SecretRevoke { .. }
        | Cmd::Migrate { .. } => Some(graph::Graph::open(
            &data.join("nous.rl").to_string_lossy(),
        )?),
        _ => {
            if house.is_some() {
                None
            } else {
                // 5.17: the probe and the store can disagree for an
                // instant (the house holds the store but the probe just
                // failed — MEASURED: the user's TUI died on "storage
                // locked" while the house was up). When the store is
                // locked, the house owns it: re-probe and go through
                // the API instead of dying with a misleading error
                match graph::Graph::open(&data.join("nous.rl").to_string_lossy()) {
                    Ok(g) => Some(g),
                    Err(e) if e.to_string().contains("storage locked") => {
                        if daemon_base(&cfg).is_some() {
                            None
                        } else {
                            return Err(anyhow::anyhow!(
                                cf1("casa_a_arrancar", e.to_string())
                            ))
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
        }
    };
    // v8: secret vault (key created on first use). 6.7: if the
    // master passphrase is active (the vault-salt claim exists in
    // the graph), the process opens LOCKED (fail-closed): the daemon
    // only unlocks with `nous vault unlock --passphrase <pp>` (a
    // 30min session) and the CLI fails loudly instead of decrypting
    // with the wrong key.
    let vault = match &graph {
        Some(g) if secrets::SecretStore::read_salt(g).is_some() => {
            secrets::SecretStore::open_locked(&data)?
        }
        _ => secrets::SecretStore::open(&data)?,
    };

    match cli.cmd {
        Cmd::Init => {
            let m = metrics::Metrics::load(&mpath);
            m.save(&mpath)?;
            println!("{}", ct("inicializado"));
            println!("{}", cf1("init_grafo", data.join("nous.rl").display().to_string()));
            println!("{}", cf1("init_raw", data.join("raw.jsonl").display().to_string()));
            println!("{}", cf1("init_metricas", mpath.display().to_string()));
            println!("{}", ct("init_proximo"));
        }
        Cmd::AddSource { name, domain, reliability } => {
            let domain = domain.unwrap_or_else(|| "desconhecido".into());
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_casa")));
            g.add_source(&name, &domain, reliability)?;
            println!("{}", cf3("fonte_registada", &name, &domain, reliability.to_string()));
        }
        Cmd::Ingest { source, text, context } => {
            let text = match text {
                Some(t) => t,
                None => {
                    let mut s = String::new();
                    std::io::stdin().read_to_string(&mut s)?;
                    s
                }
            };
            let n = raw.append(&source, context.as_deref(), &text)?;
            println!("{}", cf2("raw_buffer", n.to_string(), &source));
        }
        Cmd::Sleep => {
            if let Some(base) = daemon_base(&cfg) {
                // the house sleeps in a background thread and answers
                // right away (202); the CLI follows the sleep via
                // /v1/stats until the end. The ts of the last sleep
                // is read BEFORE the POST: the new sleep (or the one
                // already in progress) will always have a higher ts.
                let stats_client = reqwest::blocking::Client::builder()
                    .timeout(std::time::Duration::from_secs(30))
                    // 5.17 remote: the shared token (the gate is universal)
                    .default_headers(house_headers())
                    .build()?;
                let prev = stats_client
                    .get(format!("{base}/v1/stats"))
                    .send()
                    .ok()
                    .and_then(|r| r.json::<serde_json::Value>().ok());
                let prev_ts = prev
                    .as_ref()
                    .and_then(|s| s["ultimo_sono"]["ts"].as_u64())
                    .unwrap_or(0);
                let v: serde_json::Value = stats_client
                    .post(format!("{base}/v1/sleep"))
                    .send()?
                    .error_for_status()?
                    .json()?;
                if v["status"].as_str() == Some("nada_para_dormir") {
                    println!("{}", ct("nada_dormir"));
                    return Ok(());
                }
                println!("{}", ct("bebe_dormir"));
                // max ~30min: 180 probes at 10s. Ends when ultimo_sono
                // is newer than the one before the POST OR when the
                // buffer emptied without a sleep in progress (coverage
                // for the race where the sleep ends before the 1st probe)
                let mut done: Option<serde_json::Value> = None;
                for _ in 0..180 {
                    std::thread::sleep(std::time::Duration::from_secs(10));
                    let s: serde_json::Value = stats_client
                        .get(format!("{base}/v1/stats"))
                        .send()?
                        .error_for_status()?
                        .json()?;
                    let ts = s["ultimo_sono"]["ts"].as_u64().unwrap_or(0);
                    let sleeping = s["a_dormir"].as_bool().unwrap_or(false);
                    let pending = s["pending_raw"].as_u64().unwrap_or(u64::MAX);
                    if !sleeping && (ts > prev_ts || pending == 0) {
                        done = Some(s["ultimo_sono"].clone());
                        break;
                    }
                }
                let ls = match done {
                    Some(l) => l,
                    None => anyhow::bail!("{}", ct("timeout_sono")),
                };
                if let Some(err) = ls["erro"].as_str() {
                    anyhow::bail!("{}", cf1("sono_falhou", err));
                }
                let args: Vec<String> = vec![
                    ls["entries"].to_string(),
                    ls["claims_extracted"].to_string(),
                    ls["created"].to_string(),
                    ls["duplicates"].to_string(),
                    ls["supports"].to_string(),
                    ls["contradictions"].to_string(),
                    ls["marked_false"].to_string(),
                    ls["secrets"].to_string(),
                    ls["related"].to_string(),
                    ls["superseded"].to_string(),
                ];
                println!("{}", fill(ct("sono_casa"), &args.iter().map(|x| x.as_str()).collect::<Vec<_>>()));
                return Ok(());
            }
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_casa")));
            // 2026-12-20: the sleep's brain is the UPSTREAM (the
            // local kernel was removed): it comes from the REQUIRED
            // [upstream] section (build_upstream refuses to start
            // without a resolvable model — the same rule as the daemon)
            let idioma = crate::lang::Idioma::parse(&cfg.linguagem.lingua);
            let (_providers, up) = daemon::build_upstream(&cfg, &data, idioma)?;
            let gates = gates::Gates::from_config(&cfg.gates);
            let mut m = metrics::Metrics::load(&mpath);
            // phase 1: outside the house, sleep does not record
            // telemetry (empty tracker = never "unstable"); it only
            // serves the CLI
            let ops = telemetry::OpTracker::new();
            // 5.40: the CLI's sleep does not have the daemon's traces
            // (empty ring: the tuner sees only the verdicts)
            let traces = telemetry::TraceRing::new();
            let lint_path = data.join("lint.jsonl");
            // 5.60: the CLI's sleep logs its per-claim diagnostics to a
            // file too (the console stays clean; the daemon uses its own
            // log path) — the same append_log format, a separate file so
            // the two writers do not interleave
            let sleep_log = data.join("sleep.log");
            let rep = sleep::run(&mut sleep::SleepParams {
                cfg: &cfg, g, raw: &raw, upstream: &up,
                m: &mut m, max_entries: None,
                secrets: &vault, gates: &gates, ops: &ops,
                lint_path: &lint_path, traces: &traces, log_path: &sleep_log,
            })?;
            m.raw_entries = raw.total()?;
            m.save(&mpath)?;
            let args: Vec<String> = vec![
                rep.entries.to_string(),
                rep.claims_extracted.to_string(),
                rep.created.to_string(),
                rep.duplicates.to_string(),
                rep.supports.to_string(),
                rep.contradictions.to_string(),
                rep.marked_false.to_string(),
                rep.secrets.to_string(),
                rep.related.to_string(),
                rep.superseded.to_string(),
                rep.filtered.to_string(),
                rep.deduped.to_string(),
                rep.llm_calls.to_string(),
                rep.lint_issues.to_string(),
                rep.doom_loops.to_string(),
            ];
            println!("{}", fill(ct("sono_local"), &args.iter().map(|x| x.as_str()).collect::<Vec<_>>()));
        }
        Cmd::Claims { status } => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value =
                    house_client().get(format!("{base}/v1/claims")).send()?
                        .error_for_status()?
                        .json()?;
                for line in v["claims"].as_array().cloned().unwrap_or_default() {
                    let l = line.as_str().unwrap_or_default();
                    let keep = status
                        .as_deref()
                        .map(|s| l.contains(&format!("] [{s}] [score")))
                        .unwrap_or(true);
                    if keep {
                        println!("{l}");
                    }
                }
                return Ok(());
            }
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_casa")));
            let claims = g.list_claims(10000)?;
            // detailed line (sensitivity + created/updated); only the
            // LLM prompt uses the lean version
            for c in claims
                .into_iter()
                .filter(|c| status.as_deref().map(|s| c.status == s).unwrap_or(true))
            {
                println!("{}", graph::claim_line_full(&c));
            }
        }
        Cmd::Claim { id } => {
            // a claim by id (the list only reaches the most recent)
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value =
                    house_client().get(format!("{base}/v1/claims?id={id}")).send()?
                        .error_for_status()?
                        .json()?;
                if let Some(e) = v["error"].as_str() {
                    anyhow::bail!("{e}");
                }
                println!("{}", v["claim"].as_str().unwrap_or_default());
                return Ok(());
            }
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_casa")));
            match g.claim(&id)? {
                Some(c) => println!("{}", graph::claim_line_full(&c)),
                None => anyhow::bail!("{}", cf1("claim_nao_existe", &id)),
            }
        }
        Cmd::Sources => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value =
                    house_client().get(format!("{base}/v1/sources")).send()?
                        .error_for_status()?
                        .json()?;
                let items = v["sources"].as_array().cloned().unwrap_or_default();
                if items.is_empty() {
                    println!("(nenhuma fonte)");
                }
                for s in &items {
                    println!(
                        "[{}] [dominio: {}] [reliability {:.2}]",
                        s["name"].as_str().unwrap_or("?"),
                        s["domain"].as_str().unwrap_or("?"),
                        s["reliability"].as_f64().unwrap_or(0.0),
                    );
                }
                return Ok(());
            }
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_casa")));
            let items = g.list_sources()?;
            if items.is_empty() {
                println!("(nenhuma fonte)");
            }
            for s in &items {
                println!("[{}] [dominio: {}] [reliability {:.2}]", s.name, s.domain, s.reliability);
            }
        }
        Cmd::Forget { id } => {
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_casa")));
            if g.claim(&id)?.is_none() {
                anyhow::bail!("{}", cf1("claim_nao_existe", &id));
            }
            g.delete_claim(&id)?;
            // if it was a secret, the value does not get orphaned in the vault
            vault.delete(&id).ok();
            println!("{}", cf1("claim_apagada", &id));
        }
        Cmd::SetStatus { id, status } => {
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_casa")));
            if g.claim(&id)?.is_none() {
                anyhow::bail!("{}", cf1("claim_nao_existe", &id));
            }
            g.update_claim(&id, Some(&status), None)?;
            println!("{}", cf2("claim_status", &id, &status));
        }
        Cmd::ClaimAdd { text, domain, kind, source, status, score, attrs } => {
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_casa")));
            if text.trim().is_empty() {
                anyhow::bail!("{}", ct("texto_vazio"));
            }
            if !(0.0..=1.0).contains(&score) {
                anyhow::bail!("{}", cf1("score_fora", score.to_string()));
            }
            if serde_json::from_str::<serde_json::Value>(&attrs).is_err() {
                anyhow::bail!("{}", cf1("attrs_invalido", &attrs));
            }
            let id = g.next_claim_id()?;
            let draft = graph::ClaimDraft {
                text: text.clone(),
                status: status.clone(),
                score,
                source: source.clone(),
                domain: domain.clone(),
                kind: kind.clone(),
                sensitivity: "personal".to_string(),
                attrs,
                event_time: 0,
            };
            g.create_claim(&id, &draft)?;
            println!("{}", cf3("claim_criada", &id, &kind, &domain));
        }
        Cmd::Relates { id } => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value =
                    house_client().get(format!("{base}/v1/relations?id={id}")).send()?
                        .error_for_status()?
                        .json()?;
                for r in v["relations"].as_array().cloned().unwrap_or_default() {
                    println!(
                        "[{id} -{}-> {}] {}",
                        r["tipo"], r["claim"], r["motivo"]
                    );
                }
                return Ok(());
            }
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_casa")));
            for (o, k, rr) in g.relations(&id)? {
                println!("[{id} -{k}-> {o}] {rr}");
            }
        }
        Cmd::Secrets { status } => {
            if let Some(base) = daemon_base(&cfg) {
                let url = if status.is_none() {
                    format!("{base}/v1/secrets")
                } else {
                    format!("{base}/v1/secrets?status={}", status.as_deref().unwrap_or(""))
                };
                let v: serde_json::Value =
                    house_client().get(url).send()?.error_for_status()?.json()?;
                let items = v["secrets"].as_array().cloned().unwrap_or_default();
                if items.is_empty() {
                    println!("{}", ct("nenhum_segredo"));
                }
                for s in &items {
                    let args: Vec<String> = vec![
                        s["id"].as_str().unwrap_or("?").to_string(),
                        s["estado"].as_str().unwrap_or("?").to_string(),
                        s["dominio"].as_str().unwrap_or("?").to_string(),
                        s["texto"].as_str().unwrap_or("").to_string(),
                    ];
                    println!("{}", fill(ct("segredo_linha"), &args.iter().map(|x| x.as_str()).collect::<Vec<_>>()));
                }
                println!("{}", ct("segredos_nunca"));
                return Ok(());
            }
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_casa")));
            let items: Vec<_> = g
                .list_claims(1000)?
                .into_iter()
                .filter(|c| c.kind == "secret")
                .filter(|c| status.as_deref().is_none_or(|s| c.status == s))
                .collect();
            if items.is_empty() {
                println!("{}", ct("nenhum_segredo"));
            }
            for c in &items {
                let args: Vec<String> = vec![
                    c.id.to_string(),
                    c.status.to_string(),
                    c.domain.to_string(),
                    c.text.to_string(),
                ];
                println!("{}", fill(ct("segredo_linha"), &args.iter().map(|x| x.as_str()).collect::<Vec<_>>()));
            }
            println!("{}", ct("segredos_nunca"));
        }
        Cmd::SecretRotate { id, new } => {
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_casa")));
            let old = g
                .claim(&id)?
                .ok_or_else(|| anyhow::anyhow!("claim '{id}' nao existe"))?;
            if old.kind != "secret" {
                anyhow::bail!("{}", cf2("nao_e_segredo", &id, &old.kind));
            }
            // deterministic rotation (no LLM): new claim with the same
            // metadata + new value + SUPERSEDES (new -> old)
            let nid = g.next_claim_id()?;
            let draft = graph::ClaimDraft {
                text: old.text.clone(),
                status: "verified".into(),
                score: 1.0,
                source: "user".into(),
                domain: old.domain.clone(),
                kind: "secret".into(),
                sensitivity: "secret".into(),
                attrs: old.attrs.clone(),
                event_time: raw::now_ts(),
            };
            g.create_claim(&nid, &draft)?;
            // 6.7: the scope (domain) of the old secret carries over to the new one
            vault.store_scoped(&nid, &old.domain, &new)?;
            g.add_edge(&nid, &id, "SUPERSEDES", "rotacao de segredo (valor novo substitui o antigo)")?;
            g.update_claim(&id, Some("superseded"), None)?;
            let mut m = metrics::Metrics::load(&mpath);
            m.superseded += 1;
            m.secrets += 1;
            m.save(&mpath).ok();
            println!("{}", cf2("segredo_rotacionado", &id, &nid));
            println!("{}", ct("antiga_descifravel"));
        }
        Cmd::SecretRevoke { id } => {
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_casa")));
            let c = g
                .claim(&id)?
                .ok_or_else(|| anyhow::anyhow!("claim '{id}' nao existe"))?;
            if c.kind != "secret" {
                anyhow::bail!("{}", cf2("nao_e_segredo", &id, &c.kind));
            }
            vault.delete(&id)?;
            println!("{}", cf1("segredo_destruido", &id));
            println!("{}", ct("claim_permanece"));
        }
        // 5.67 (the decision 6): the web door. `data` is already the
        // resolved data dir (in scope); no graph / vault needed — the
        // webauth.json + sessions.json files are the whole state, and
        // they are the source of truth even with the daemon running
        Cmd::Auth { op, user, pass } => {
            use webauth::{AuthFile, SessionStore};
            match op.as_str() {
                "set" => {
                    let u = user
                        .as_deref()
                        .ok_or_else(|| anyhow::anyhow!("falta --user"))?;
                    let pw = pass
                        .as_deref()
                        .ok_or_else(|| anyhow::anyhow!("falta --pass"))?;
                    let f = AuthFile::set(&data, u, pw)?;
                    // a rotation kills every live session (all browsers
                    // re-login) — the 10-year cookie's disease.
                    // 5.67a: the atomic path (the write lock)
                    SessionStore::kill_all_sessions(&data);
                    println!("porta web: user {u} (a password fica so em hash argon2id)");
                    println!("todas as sessoes antigas morreram (re-login em todos os browsers)");
                    let _ = f;
                }
                "status" => match AuthFile::load(&data) {
                    Some(f) => {
                        let s = SessionStore::load(&data);
                        println!("user: {}", f.user);
                        println!("sessoes vivas: {}", s.len());
                    }
                    None => println!("a porta web nao esta configurada (nous auth set --user X --pass Y)"),
                },
                other => anyhow::bail!("op desconhecida: {other} (set | status)"),
            }
            return Ok(());
        }
        Cmd::Vault { op, passphrase, id } => {
            match op.as_str() {
                // 5.50: the ids only (never the values) — the audit
                // trail of what the vault holds. Metadata reads the
                // map without decrypting: works locked too
                "list" => {
                    for m in vault.metadata()? {
                        let dom = if m.domain.is_empty() {
                            String::new()
                        } else {
                            format!(" [{}]", m.domain)
                        };
                        println!("{}{} (acessos: {})", m.id, dom, m.access_count);
                    }
                    return Ok(());
                }
                // 5.50: the value, to the USER'S TERMINAL only (never
                // the LLM, never a log). In passphrase mode the vault
                // is locked: the CLI unlocks in-process with
                // --passphrase (the daemon's session is its own)
                "get" => {
                    let want = id.as_deref().ok_or_else(|| {
                        anyhow::anyhow!("{}", ct("falta_id_get"))
                    })?;
                    // 5.57: with the daemon running the CLI cannot read
                    // the salt (the daemon owns the graph's storage
                    // lock) and would silently fall to the Random key
                    // and die with a misleading aead error — the
                    // failure is measured and now names the cause
                    if graph.is_none() {
                        anyhow::bail!("{}", ct("vault_daemon_ligado"));
                    }
                    if vault.is_locked() {
                        // 6.7b: no flag = prompt in the terminal
                        let pp = match passphrase.as_deref().filter(|s| !s.trim().is_empty()) {
                            Some(p) => p.to_string(),
                            None => {
                                let p = face::secret_prompt(ct("pp_prompt"))?;
                                if p.is_empty() {
                                    println!("{}", ct("pp_cancelada"));
                                    return Ok(());
                                }
                                p
                            }
                        };
                        let salt = graph
                            .as_ref()
                            .and_then(secrets::SecretStore::read_salt)
                            .unwrap_or_default();
                        vault.unlock(&pp, &salt)?;
                    }
                    match vault.retrieve(want)? {
                        Some(v) => println!("{v}"),
                        None => anyhow::bail!("{}", cf1("cofre_sem_id", want)),
                    }
                    return Ok(());
                }
                // 5.57: delete an entry (the data cleanup of the
                // poisoned auto_vault entries had no command: the
                // method existed (SecretStore::delete) but only
                // `forget` exposed it, and `forget` needs a claim)
                "delete" => {
                    let want = id.as_deref().ok_or_else(|| {
                        anyhow::anyhow!("{}", ct("falta_id_get"))
                    })?;
                    if graph.is_none() {
                        anyhow::bail!("{}", ct("vault_daemon_ligado"));
                    }
                    if vault.is_locked() {
                        // 6.7b: no flag = prompt in the terminal
                        let pp = match passphrase.as_deref().filter(|s| !s.trim().is_empty()) {
                            Some(p) => p.to_string(),
                            None => {
                                let p = face::secret_prompt(ct("pp_prompt"))?;
                                if p.is_empty() {
                                    println!("{}", ct("pp_cancelada"));
                                    return Ok(());
                                }
                                p
                            }
                        };
                        let salt = graph
                            .as_ref()
                            .and_then(secrets::SecretStore::read_salt)
                            .unwrap_or_default();
                        vault.unlock(&pp, &salt)?;
                    }
                    vault.delete(want)?;
                    println!("{}", cf1("vault_apagado", want));
                    return Ok(());
                }
                "status" => {
                    if let Some(base) = daemon_base(&cfg) {
                        let v: serde_json::Value =
                            house_client().get(format!("{base}/v1/vault")).send()?
                                .error_for_status()?
                                .json()?;
                        println!("{}", cf1("modo_lbl", v["modo"].as_str().unwrap_or("?")));
                        println!("{}", cf1("bloqueado_lbl", v["bloqueado"].as_bool().unwrap_or(false).to_string()));
                        if let Some(s) = v["sessao_expira_em"].as_u64() {
                            if s > 0 {
                                println!("{}", cf1("sessao_expira", s.to_string()));
                            }
                        }
                        return Ok(());
                    }
                    let g = graph.as_ref().unwrap_or_else(|| panic!("{}", ct("grafo_short")));
                    if secrets::SecretStore::read_salt(g).is_some() {
                        println!("{}", ct("modo_passphrase"));
                        println!("{}", ct("bloqueado_sim"));
                        println!("{}", ct("desbloquear_cmd"));
                    } else {
                        println!("{}", ct("modo_aleatorio_full"));
                        println!("{}", ct("bloqueado_nao"));
                        println!("{}", ct("proteger_cofre"));
                    }
                }
                "enable" => {
                    if daemon_base(&cfg).is_some() {
                        anyhow::bail!("{}", ct("para_daemon"));
                    }
                    // 6.7b: no flag = prompt in the terminal (hidden input)
                    let pp = match passphrase.as_deref().filter(|s| !s.trim().is_empty()) {
                        Some(p) => p.to_string(),
                        None => {
                            let p = face::secret_prompt(ct("pp_prompt"))?;
                            if p.is_empty() {
                                println!("{}", ct("pp_cancelada"));
                                return Ok(());
                            }
                            p
                        }
                    };
                    let g = graph.as_ref().unwrap_or_else(|| panic!("{}", ct("grafo_short")));
                    secrets::enable_passphrase(g, &vault, &pp)?;
                    println!("{}", ct("pp_ativada"));
                    println!("{}", ct("reboot_bloqueado"));
                    println!("{}", ct("unlock_30min"));
                }
                "unlock" => {
                    let base = daemon_base(&cfg).ok_or_else(|| {
                        anyhow::anyhow!("{}", ct("daemon_para_sessao"))
                    })?;
                    // 6.7b: no flag = prompt in the terminal (hidden input)
                    let pp = match passphrase.as_deref().filter(|s| !s.trim().is_empty()) {
                        Some(p) => p.to_string(),
                        None => {
                            let p = face::secret_prompt(ct("pp_prompt"))?;
                            if p.is_empty() {
                                println!("{}", ct("pp_cancelada"));
                                return Ok(());
                            }
                            p
                        }
                    };
                    let v: serde_json::Value = house_client()
                        .post(format!("{base}/v1/vault/unlock"))
                        .json(&serde_json::json!({"passphrase": pp}))
                        .send()?
                        .error_for_status()?
                        .json()?;
                    println!("{}", cf1("cofre_desbloqueado", v["sessao_segundos"].as_u64().unwrap_or(secrets::SESSION_TTL_SECS as u64).to_string()));
                }
                "rotate" => {
                    // 6.7b: no flag = prompt in the terminal (hidden input).
                    // Only asked when the vault actually uses a passphrase.
                    let pp_rotate: Option<String> = match passphrase
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                    {
                        Some(p) => Some(p.to_string()),
                        None => {
                            let is_pp_mode = daemon_base(&cfg).is_some()
                                || graph
                                    .as_ref()
                                    .and_then(secrets::SecretStore::read_salt)
                                    .is_some();
                            if is_pp_mode {
                                let p = face::secret_prompt(ct("pp_prompt"))?;
                                if p.is_empty() {
                                    println!("{}", ct("pp_cancelada"));
                                    return Ok(());
                                }
                                Some(p)
                            } else {
                                None
                            }
                        }
                    };
                    if let Some(base) = daemon_base(&cfg) {
                        // the house re-encrypts (single writer of the vault)
                        let v: serde_json::Value = house_client()
                            .post(format!("{base}/v1/vault/rotate"))
                            .json(&serde_json::json!({
                                "passphrase": pp_rotate.as_deref().unwrap_or("")
                            }))
                            .send()?
                            .error_for_status()?
                            .json()?;
                        println!("{}", cf1("rotacao_lbl", v["modo"].as_str().unwrap_or(ct("cofre_reencryptado"))));
                        return Ok(());
                    }
                    let g = graph.as_ref().unwrap_or_else(|| panic!("{}", ct("grafo_short")));
                    if secrets::SecretStore::read_salt(g).is_some() {
                        // 6.7b: the prompt already ran above (pp_rotate)
                        let pp = pp_rotate
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .ok_or_else(|| {
                                anyhow::anyhow!("{}", ct("falta_pp_rotate"))
                            })?;
                        secrets::rotate_passphrase(g, &vault, pp)?;
                        println!("{}", ct("rotacao_salt"));
                    } else {
                        vault.rotate(None, None)?;
                        println!("{}", ct("rotacao_chave"));
                    }
                }
                other => {
                    anyhow::bail!("{}", cf1("vault_op", other))
                }
            }
        }
        Cmd::EmbedWarm => {
            let base = daemon_base(&cfg).ok_or_else(|| {
                anyhow::anyhow!("{}", ct("daemon_para_warm"))
            })?;
            let v: serde_json::Value = house_client()
                .post(format!("{base}/v1/embed-warm"))
                .send()?
                .error_for_status()?
                .json()?;
            match v["status"].as_str().unwrap_or(ct("desconhecido_w")) {
                "started" => println!("{}", ct("warm_iniciado")),
                "em_curso" => println!("{}", ct("warm_curso")),
                other => println!("{}", cf1("embed_warm_outro", other)),
            }
        }
        Cmd::Migrate { path } => {
            if house.is_some() {
                anyhow::bail!("{}", ct("daemon_para_migra"));
            }
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_daemon")));
            let dir = std::path::Path::new(&path);
            let nodes: Vec<migrate::ExportNode> = serde_json::from_str(
                &std::fs::read_to_string(dir.join("neo4j_nodes.json"))
                    .map_err(|e| anyhow::anyhow!("neo4j_nodes.json: {e}"))?,
            )?;
            // supersedes and entities are optional (partial export)
            let read_opt = |name: &str| -> String {
                std::fs::read_to_string(dir.join(name)).unwrap_or_default()
            };
            let supers: Vec<migrate::SupPair> =
                serde_json::from_str(&read_opt("neo4j_supersedes.json")).unwrap_or_default();
            let ents: Vec<migrate::EntName> =
                serde_json::from_str(&read_opt("neo4j_entities.json")).unwrap_or_default();
            let rep = migrate::run(g, &nodes, &supers, &ents, &data)?;
            let args: Vec<String> = vec![
                rep.nodes.to_string(),
                rep.created.to_string(),
                rep.deduped.to_string(),
                rep.skipped_no_text.to_string(),
                rep.superseded.to_string(),
                rep.entities_added.to_string(),
                rep.gates.to_string(),
                rep.decisions.to_string(),
                rep.preferences.to_string(),
                rep.facts.to_string(),
            ];
            println!("{}", fill(ct("migracao"), &args.iter().map(|x| x.as_str()).collect::<Vec<_>>()));
        }
        Cmd::Dedupe { dry_run } => {
            // the dry-run only reads (may run with the daemon up);
            // the apply writes (single writer — like the migrate)
            if !dry_run && house.is_some() {
                anyhow::bail!("{}", ct("daemon_para_dedupe"));
            }
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_daemon")));
            let rep = dedupe::run(g, dry_run)?;
            let args: Vec<String> = vec![
                if dry_run { " [dry-run]".to_string() } else { String::new() },
                rep.total.to_string(),
                rep.groups.to_string(),
                rep.pure.to_string(),
                rep.deleted.to_string(),
                rep.versioned.to_string(),
                rep.superseded.to_string(),
                rep.skipped_secret.to_string(),
            ];
            println!("{}", fill(ct("dedupe"), &args.iter().map(|x| x.as_str()).collect::<Vec<_>>()));
            if dry_run {
                println!("{}", ct("dry_aplicar"));
            }
        }
        Cmd::Gates => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value =
                    house_client().get(format!("{base}/v1/gates")).send()?
                        .error_for_status()?
                        .json()?;
                println!("{}", ct("gates_n1"));
                for item in v["level1"].as_array().cloned().unwrap_or_default() {
                    let on = item["ativo"].as_bool().unwrap_or(false);
                    println!("  [{}] {}", if on { "ON" } else { "off" }, item["id"].as_str().unwrap_or("?"));
                    println!("      {}", item["descricao"].as_str().unwrap_or(""));
                }
                println!("{}", ct("gates_n2"));
                let l2 = v["level2"].as_array().cloned().unwrap_or_default();
                if l2.is_empty() {
                    println!("{}", ct("gates_nenhum"));
                }
                for g in &l2 {
                    let st = g["estado"].as_str().unwrap_or("?");
                    let state = match st {
                        "doxa" => ct("gate_proposed"),
                        "verified" => ct("gate_ativo"),
                        other => other,
                    };
                    println!("  - [{}] {} {}", g["id"].as_str().unwrap_or("?"), state, g["texto"].as_str().unwrap_or(""));
                }
                return Ok(());
            }
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_casa")));
            let gates = gates::Gates::from_config(&cfg.gates);
            println!("{}", ct("gates_n1"));
            for (id, desc, on) in gates.list_level1() {
                println!("  [{}] {id}", if on { "ON" } else { "off" });
                println!("      {desc}");
            }
            println!("{}", ct("gates_n2"));
            let l2: Vec<_> = g.list_claims(400)?.into_iter().filter(|c| c.kind == "gate").collect();
            if l2.is_empty() {
                println!("{}", ct("gates_nenhum"));
            }
            for c in l2 {
                let state = match c.status.as_str() {
                    "doxa" => ct("gate_proposed"),
                    "verified" => ct("gate_ativo"),
                    other => other,
                };
                println!("  - [{}] {} {}", c.id, state, c.text);
            }
        }
        Cmd::Rules => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value =
                    house_client().get(format!("{base}/v1/claims?limit=100000")).send()?
                        .error_for_status()?
                        .json()?;
                let claims: Vec<serde_json::Value> = v["claims"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let l: Vec<&str> = claims
                    .iter()
                    .filter_map(|x| x.as_str())
                    .filter(|l| l.contains("[tipo: action-rule]"))
                    .collect();
                if l.is_empty() {
                    println!("{}", ct("sem_excecoes"));
                }
                for line in l {
                    println!("{line}");
                }
                return Ok(());
            }
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_casa")));
            let items: Vec<_> = g
                .list_claims(100_000)?
                .into_iter()
                .filter(|c| c.kind == actionpol::KIND)
                .collect();
            if items.is_empty() {
                println!("{}", ct("sem_excecoes"));
            }
            for c in items {
                println!("{}", graph::claim_line_full(&c));
            }
        }
        Cmd::Topics => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value =
                    house_client().get(format!("{base}/v1/claims?limit=100000")).send()?
                        .error_for_status()?
                        .json()?;
                let claims: Vec<serde_json::Value> = v["claims"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let l: Vec<&str> = claims
                    .iter()
                    .filter_map(|x| x.as_str())
                    .filter(|l| l.contains("[tipo: topico]"))
                    .collect();
                if l.is_empty() {
                    println!("{}", ct("topics_nenhum"));
                }
                for line in l {
                    println!("{line}");
                }
                return Ok(());
            }
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_casa")));
            let regs: Vec<_> = g
                .list_claims(100_000)?
                .into_iter()
                .filter(|c| c.kind == crate::graph::TOPICO_KIND)
                .collect();
            if regs.is_empty() {
                println!("{}", ct("topics_nenhum"));
            }
            for c in regs {
                println!("{}", graph::claim_line_full(&c));
            }
        }
        Cmd::Models => {
            let base = daemon_base(&cfg).ok_or_else(|| {
                anyhow::anyhow!(
                    "daemon em curso nao encontrado (arranca com `nous daemon`)"
                )
            })?;
            let v: serde_json::Value =
                house_client().get(format!("{base}/v1/model-catalog")).send()?
                    .error_for_status()?
                    .json()?;
            if let Some(e) = v.get("erro") {
                anyhow::bail!("{e}");
            }
            let ok = v["renovacao_ok"].as_bool().unwrap_or(false);
            println!(
                "{}",
                cf2(
                    "catalogo",
                    if ok { ct("renovado") } else { ct("cache_falhou") },
                    v["catalogo"].as_array().map(|a| a.len()).unwrap_or(0).to_string()
                )
            );
            if let Some(e) = v["erro_renovacao"].as_str() {
                println!("{}", cf1("erro_renovacao", e));
            }
            if let Some(p) = v["preferred"].as_str() {
                println!("{}", cf1("preferido", p));
            }
            let caps = v["capacidades"].clone();
            if let Some(a) = caps["visao"].as_array() {
                if !a.is_empty() {
                    println!("{}", cf1("visao_lbl", a.iter().map(|x| x.as_str().unwrap_or_default()).collect::<Vec<_>>().join(", ")));
                }
            }
            if let Some(a) = caps["rapido"].as_array() {
                if !a.is_empty() {
                    println!("{}", cf1("rapido_lbl", a.iter().map(|x| x.as_str().unwrap_or_default()).collect::<Vec<_>>().join(", ")));
                }
            }
            if let Some(ms) = v["metricas"].as_object() {
                if !ms.is_empty() {
                    println!("{}", ct("metricas_modelo"));
                    for (id, s) in ms {
                        let args: Vec<String> = vec![
                            id.to_string(),
                            s["n"].to_string(),
                            s["falhas"].to_string(),
                            format!("{:.2}", s["taxa_falhas"].as_f64().unwrap_or(0.0)),
                            s["media_ms_sucesso"].as_u64().unwrap_or(0).to_string(),
                            s["breaker"].as_bool().unwrap_or(false).to_string(),
                        ];
                        println!("{}", fill(ct("modelo_linha"), &args.iter().map(|x| x.as_str()).collect::<Vec<_>>()));
                    }
                }
            }
        }
        Cmd::GateAdd { text, force } => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value = house_client()
                    .post(format!("{base}/v1/gates/add"))
                    .json(&serde_json::json!({"text": text, "force": force}))
                    .send()?
                    .json()?;
                if let Some(err) = v.get("error") {
                    anyhow::bail!("{err}");
                }
                println!("{}", cf1("gate_proposto", v["id"].to_string()));
                println!("{}", cf1("gate_aprovar", v["id"].to_string()));
                return Ok(());
            }
            // 4.5: born proposed (doxa) — only the explicit approval
            // (gate-approve) makes it active in the prompt
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_casa")));
            let c = taskrules::propose(g, &text, force)?;
            println!("{}", cf1("gate_proposto", &c.id));
            println!("{}", cf1("gate_aprovar", &c.id));
        }
        Cmd::GateApprove { id } => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value = house_client()
                    .post(format!("{base}/v1/gates/approve"))
                    .json(&serde_json::json!({"id": id}))
                    .send()?
                    .json()?;
                if let Some(err) = v.get("error") {
                    anyhow::bail!("{err}");
                }
                println!("{}", cf1("gate_aprovado", &id));
                return Ok(());
            }
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_casa")));
            taskrules::approve(g, &id)?;
            println!("{}", cf1("gate_aprovado", &id));
        }
        Cmd::GateFix { id, text } => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value = house_client()
                    .post(format!("{base}/v1/gates/fix"))
                    .json(&serde_json::json!({"id": id, "text": text}))
                    .send()?
                    .json()?;
                if let Some(err) = v.get("error") {
                    anyhow::bail!("{err}");
                }
                println!("{}", cf2("gate_versao", v["id"].to_string(), id));
                return Ok(());
            }
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_casa")));
            let c = taskrules::correct(g, &id, &text)?;
            println!("{}", cf2("gate_versao", c.id, &id));
        }
        Cmd::Feedback { ask_id, action, reason, edited } => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value = house_client()
                    .post(format!("{base}/v1/feedback"))
                    .json(&serde_json::json!({
                        "ask_id": ask_id,
                        "action": action,
                        "reason": reason,
                        "edited": edited,
                    }))
                    .send()?
                    .error_for_status()?
                    .json()?;
                println!("{}", cf2("feedback_guardado", v["action"].to_string(), &ask_id));
                return Ok(());
            }
            // without the house: the same path, locally (the files
            // of the learning loop are in the data_dir)
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_casa")));
            let ask_log = feedback::AskLog::open(data.join("ask_log.jsonl"));
            let error_log = feedback::ErrorLog::open(data.join("error_log.jsonl"));
            let record = ask_log.lookup(&ask_id).ok_or_else(|| {
                anyhow::anyhow!("ask '{ask_id}' desconhecido (fora do log ou rotacionado)")
            })?;
            let reason = reason.unwrap_or_default();
            let edited = edited.unwrap_or_default();
            if action == "edit" && edited.trim().is_empty() {
                anyhow::bail!("{}", ct("action_edit"));
            }
            if !["accept", "reject", "edit"].contains(&action.as_str()) {
                anyhow::bail!("{}", ct("action_invalida"));
            }
            let ts = raw::now_ts();
            g.store_feedback(&format!("fb-{ask_id}"), &ask_id, ts, &action, &reason, &edited)?;
            {
                let mut m = metrics::Metrics::load(&mpath);
                m.feedback_total += 1;
                match action.as_str() {
                    "accept" => m.feedback_accept += 1,
                    "reject" => m.feedback_reject += 1,
                    "edit" => m.feedback_edit += 1,
                    _ => {}
                }
                m.save(&mpath).ok();
            }
            let delta = match action.as_str() {
                "accept" => 0.05,
                "reject" => -0.05,
                _ => -0.025,
            };
            for cid in &record.claim_ids {
                if let Ok(Some(c)) = g.claim(cid) {
                    if c.source != "user" {
                        let cur = g.source_reliability(&c.source).unwrap_or(0.5);
                        g.set_source_reliability(&c.source, cur + delta).ok();
                    }
                }
            }
            if action == "accept" {
                let gids: Vec<String> = record
                    .claim_ids
                    .iter()
                    .filter_map(|cid| g.claim(cid).ok().flatten())
                    .filter(|c| c.kind == "gate" && c.status == "verified")
                    .map(|c| c.id)
                    .collect();
                taskrules::on_accept(g, &gids).ok();
            }
            let correction = if action == "edit" { edited.as_str() } else { reason.as_str() };
            if action != "accept" && !correction.trim().is_empty() {
                error_log.append(&feedback::ErrorEntry {
                    key: ask_id.clone(),
                    ts,
                    question: record.question.clone(),
                    correction: correction.trim().to_string(),
                }).ok();
                if let Some(s) = feedback::golden_sample(&record, correction) {
                    feedback::upsert_golden(&data.join("golden.json"), &s).ok();
                    println!("{}", cf1("golden_criada", &s.id));
                }
            }
            println!("{}", cf2("feedback_guardado", &action, &ask_id));
        }
        Cmd::Conflicts => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value =
                    house_client().get(format!("{base}/v1/conflicts")).send()?
                        .error_for_status()?
                        .json()?;
                let open = v["abertos"].as_array().cloned().unwrap_or_default();
                if open.is_empty() {
                    println!("{}", ct("sem_contradicoes"));
                    return Ok(());
                }
                for p in &open {
                    println!("{}", p["pergunta"].as_str().unwrap_or(""));
                    println!("  A: [{}] {} ({}, score {})", p["a"]["id"], p["a"]["texto"], p["a"]["fonte"], p["a"]["score"]);
                    println!("  B: [{}] {} ({}, score {})", p["b"]["id"], p["b"]["texto"], p["b"]["fonte"], p["b"]["score"]);
                    println!("{}", ct("resolver_cmd"));
                }
                return Ok(());
            }
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_casa")));
            let pairs = arbitration::open_pairs(g)?;
            if pairs.is_empty() {
                println!("{}", ct("sem_contradicoes"));
                return Ok(());
            }
            for p in &pairs {
                println!("{}", arbitration::question(p));
                println!("  A: [{}] {} ({}, score {})", p.a.id, p.a.text, p.a.source, p.a.score);
                println!("  B: [{}] {} ({}, score {})", p.b.id, p.b.text, p.b.source, p.b.score);
                println!("{}", ct("resolver_cmd"));
            }
        }
        Cmd::Arbitrate { winner, loser, motivo } => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value = house_client()
                    .post(format!("{base}/v1/conflicts/resolve"))
                    .json(&serde_json::json!({
                        "winner": winner, "loser": loser,
                        "motivo": motivo,
                    }))
                    .send()?
                    .json()?;
                if let Some(err) = v.get("error") {
                    anyhow::bail!("{err}");
                }
                println!("{}", cf3("decisao_registada", v["decisao"].to_string(), &winner, &loser));
                return Ok(());
            }
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_casa")));
            let c = arbitration::resolve(g, &winner, &loser, &motivo.unwrap_or_default(), "user")?;
            println!("{}", cf3("decisao_registada", c.id, &winner, &loser));
        }
        Cmd::Stats => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value =
                    house_client().get(format!("{base}/v1/stats")).send()?
                        .error_for_status()?
                        .json()?;
                println!("{}", cf1("st_raw", v["raw_entries"].to_string()));
                println!("{}", cf1("st_sonos", v["sleep_runs"].to_string()));
                println!("{}", cf1("st_claims", v["claims_total"].to_string()));
                println!("  doxa:       {}", v["by_status"]["doxa"]);
                println!("  verified:   {}", v["by_status"]["verified"]);
                println!("  disputed:   {}", v["by_status"]["disputed"]);
                println!("  false:      {}", v["by_status"]["false"]);
                println!("  superseded: {}", v["by_status"]["superseded"]);
                println!("  deprecated: {}", v["by_status"]["deprecated"]);
                println!("{}", cf1("st_pendentes", v["pending_raw"].to_string()));
                println!("{}", cf1("st_perguntas", v["asks"].to_string()));
                println!("{}", cf1("st_naosei", v["dont_know"].to_string()));
                println!("{}", cf1("st_segredos", v["secrets"].to_string()));
                println!("{}", cf1("st_ligacoes", v["related"].to_string()));
                println!("{}", cf1("st_substit", v["superseded"].to_string()));
                let args: Vec<String> = vec![
                    v["feedback_total"].to_string(),
                    v["feedback_accept"].to_string(),
                    v["feedback_reject"].to_string(),
                    v["feedback_edit"].to_string(),
                ];
                println!("{}", fill(ct("st_feedback"), &args.iter().map(|x| x.as_str()).collect::<Vec<_>>()));
                return Ok(());
            }
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_casa")));
            let m = metrics::Metrics::load(&mpath);
            let total = g.total_claims()?;
            let raw_total = raw.total()?;
            println!("{}", cf1("st_raw", raw_total.to_string()));
            println!("{}", cf1("st_sonos", m.sleep_runs.to_string()));
            println!("{}", cf1("st_claims", total.to_string()));
            println!("  doxa:       {}", g.count_by_status("doxa")?);
            println!("  verified:   {}", g.count_by_status("verified")?);
            println!("  disputed:   {}", g.count_by_status("disputed")?);
            println!("  false:      {}", g.count_by_status("false")?);
            println!("  superseded: {}", g.count_by_status("superseded")?);
            println!("  deprecated: {}", g.count_by_status("deprecated")?);
            println!("{}", cf1("st_criadas", m.claims_new.to_string()));
            println!("{}", cf1("st_dup", m.duplicates.to_string()));
            println!("{}", cf1("st_suportes", m.supports.to_string()));
            println!("{}", cf1("st_contra", m.contradictions.to_string()));
            println!("{}", cf1("st_marcadas", m.marked_false.to_string()));
            println!("{}", cf1("st_perguntas", m.asks.to_string()));
            println!("{}", cf1("st_naosei", m.dont_know.to_string()));
            println!("{}", cf1("st_segredos", m.secrets.to_string()));
            println!("{}", cf1("st_ligacoes", m.related.to_string()));
            println!("{}", cf1("st_substit", m.superseded.to_string()));
            // warning (P6): buffer waiting to sleep for too long
            let cursor = g.meta_value("raw_cursor")?;
            let pending = raw_total.saturating_sub(cursor as u64);
            let last_sleep = g.meta_value("last_sleep_ts")?;
            let now = raw::now_ts();
            let stale = (cfg.idle.warn_stale_hours * 3600) as i64;
            if pending > 0 && last_sleep > 0 && (now - last_sleep) > stale {
                let args: Vec<String> = vec![
                    pending.to_string(),
                    ((now - last_sleep) / 3600).to_string(),
                ];
                println!("{}", fill(ct("st_stale"), &args.iter().map(|x| x.as_str()).collect::<Vec<_>>()));
            }
        }
        Cmd::Lint => {
            if let Some(base) = daemon_base(&cfg) {
                // the house is the graph's writer: the lint runs at the
                // end of each sleep; here the last report is shown
                let v: serde_json::Value = house_client().get(format!("{base}/v1/lint")).send()?
                    .error_for_status()?
                    .json()?;
                print_lint_report(&v);
                return Ok(());
            }
            let g = graph
                .as_ref()
                .unwrap_or_else(|| panic!("{}", ct("grafo_casa")));
            let r = lint::run(g)?;
            let path = data.join("lint.jsonl");
            lint::store(&path, &r)?;
            let v = serde_json::to_value(&r)?;
            print_lint_report(&v);
        }
        Cmd::Eval => {
            let Some(base) = daemon_base(&cfg) else {
                anyhow::bail!("{}", ct("eval_casa"));
            };
            let client = reqwest::blocking::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                // 5.17 remote: the shared token (the gate is universal)
                .default_headers(house_headers())
                .build()?;
            // the ts of the last eval before the POST: the new run (or
            // the one already in progress) will always have a higher ts
            let prev_ts = client
                .get(format!("{base}/v1/evals/stats"))
                .send()
                .ok()
                .and_then(|r| r.json::<serde_json::Value>().ok())
                .and_then(|s| s["ultimo"]["ts"].as_u64())
                .unwrap_or(0);
            let resp = client.post(format!("{base}/v1/evals/run")).send()?;
            let code = resp.status().as_u16();
            if code == 409 {
                println!("{}", ct("eval_curso"));
            } else {
                println!("{}", ct("eval_arrancado"));
            }
            // max ~20min: 120 probes at 10s
            let mut done: Option<serde_json::Value> = None;
            for _ in 0..120 {
                std::thread::sleep(std::time::Duration::from_secs(10));
                let s: serde_json::Value = client
                    .get(format!("{base}/v1/evals/stats"))
                    .send()?
                    .error_for_status()?
                    .json()?;
                let running = s["a_correr"].as_bool().unwrap_or(false);
                let ts = s["ultimo"]["ts"].as_u64().unwrap_or(0);
                if !running && ts > prev_ts {
                    done = Some(s["ultimo"].clone());
                    break;
                }
            }
            let r = match done {
                Some(r) => r,
                None => anyhow::bail!("{}", ct("timeout_eval")),
            };
            if let Some(err) = r["erro"].as_str() {
                anyhow::bail!("{}", cf1("eval_falhou", err));
            }
            let args: Vec<String> = vec![
                r["passed"].as_u64().unwrap_or(0).to_string(),
                r["total"].as_u64().unwrap_or(0).to_string(),
                format!("{:.1}%", r["pass_rate"].as_f64().unwrap_or(0.0) * 100.0),
                format!("{:.2}", r["avg_overall"].as_f64().unwrap_or(0.0)),
                format!("{:.2}", r["avg_recall"].as_f64().unwrap_or(0.0)),
            ];
            println!("{}", fill(ct("eval_resumo"), &args.iter().map(|x| x.as_str()).collect::<Vec<_>>()));
            for s in r["samples"].as_array().cloned().unwrap_or_default() {
                let mark = if s["passed"].as_bool().unwrap_or(false) { ct("eval_mark_ok") } else { ct("eval_mark_fail") };
                let args: Vec<String> = vec![
                    mark.to_string(),
                    s["id"].as_str().unwrap_or("?").to_string(),
                    format!("{:.2}", s["overall"].as_f64().unwrap_or(0.0)),
                    format!("{:.1}", s["recall"].as_f64().unwrap_or(0.0)),
                    // lenient: old runs in the graph use the pt key
                    format!(
                        "{:.1}",
                        s.get("dont_know")
                            .or_else(|| s.get("naosei"))
                            .and_then(|x| x.as_f64())
                            .unwrap_or(0.0)
                    ),
                ];
                println!("{}", fill(ct("eval_linha"), &args.iter().map(|x| x.as_str()).collect::<Vec<_>>()));
            }
        }
        Cmd::Core { op, text, old, new } => {
            // 6.2: core memory block. Writing: only the daemon (the
            // sleep also writes on the restock — single writer);
            // without the house, the CLI touches the file directly.
            if op == "show" {
                if let Some(base) = daemon_base(&cfg) {
                    let v: serde_json::Value =
                        house_client().get(format!("{base}/v1/core_memory")).send()?
                            .error_for_status()?
                            .json()?;
                    print_core_view(
                        v["texto"].as_str().unwrap_or(""),
                        v["versao"].as_u64().unwrap_or(0),
                    );
                } else {
                    let m = coremem::CoreStore::open(&data).load()?;
                    print_core_view(&m.text, m.version as u64);
                }
                return Ok(());
            }
            if let Some(base) = daemon_base(&cfg) {
                let body = serde_json::json!({
                    "op": op,
                    "texto": text,
                    "old": old,
                    "new": new,
                });
                let v: serde_json::Value = house_client()
                    .post(format!("{base}/v1/core_memory"))
                    .json(&body)
                    .send()?
                    .json()?;
                if let Some(err) = v.get("error") {
                    anyhow::bail!("{err}");
                }
                println!("{}", cf2("bloco_atualizado", v["versao"].as_u64().unwrap_or(0).to_string(), v["texto"].as_str().unwrap_or("").chars().count().to_string()));
            } else {
                let store = coremem::CoreStore::open(&data);
                let ts = crate::raw::now_ts();
                let m = match op.as_str() {
                    "set" => {
                        let t = text
                            .ok_or_else(|| anyhow::anyhow!("{}", ct("falta_text")))?;
                        store.set(&t, ts)?
                    }
                    "replace" => {
                        let o = old
                            .ok_or_else(|| anyhow::anyhow!("{}", ct("falta_old")))?;
                        let n = new
                            .ok_or_else(|| anyhow::anyhow!("{}", ct("falta_new")))?;
                        store.replace(&o, &n, ts)?
                    }
                    "rollback" => store.rollback(ts)?,
                    other => anyhow::bail!("{}", cf1("core_op", other)),
                };
                println!("{}", cf2("bloco_atualizado", m.version.to_string(), m.text.chars().count().to_string()));
            }
        }
        Cmd::Install => {
            // build 4: the installer (does not touch the graph: the
            // house may be inhabited or being installed for the first
            // time)
            run_install(&cfg, &data)?;
        }
        Cmd::Chat => {
            // track B: the chat operates THROUGH the house (the daemon
            // is the single writer of the graph and the executor of
            // the actions). build 5: two faces — the TUI when there
            // is a real terminal (the user is in front); the text
            // face for the rest (pipe, ssh, log). The TUI fails to
            // start = clean fallback to text
            let base = daemon_base(&cfg).ok_or_else(|| {
                anyhow::anyhow!("{}", ct("casa_nao_corre"))
            })?;
            // 5.16: the config file the /mcps add writes (the same
            // resolution load used: CWD wins, then the installed
            // home)
            let cfg_file = config::Config::resolve(&cli.config)
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            use std::io::IsTerminal;
            if std::io::stdout().is_terminal() {
                let cwd = std::env::current_dir().unwrap_or_default();
                let (project, marker) = detect_project(&cwd);
                if let Err(e) = tui::run(
                    &base,
                    &cwd.display().to_string(),
                    &project,
                    &marker,
                    &cfg_file,
                ) {
                    println!("{}", cf1("tui_fallback", e.to_string()));
                    repl(&base, &cfg_file)?;
                }
            } else {
                repl(&base, &cfg_file)?;
            }
        }
        Cmd::Daemon => {
// build 4: the guard against a duplicated start lives in
            // main, BEFORE the opening of the graph (a second opening
            // dies on the storage lock with a misleading error;
            // MEASURED: two houses running at the same time with a
            // single probe)
            let g = graph.unwrap_or_else(|| panic!("{}", ct("daemon_grafo")));
// 5.50: the vault's auto-unlock (the user's standard: the
            // system must work). With the passphrase mode active the
            // vault opens LOCKED (fail-closed); the env
            // NOUS_VAULT_PASSPHRASE (the house's pattern: the secrets
            // live in the environment, never on disk) unlocks it for
            // the WHOLE run (the daemon is not interactive: the
            // 30-min session would lock the MCPs mid-run). A wrong
            // passphrase = stays locked: the MCPs/notify die with
            // clean errors (the house keeps running; the log names
            // the cause). Missing env = the same (the user chose
            // fail-closed; the unlock is then manual: nous vault
            // unlock --passphrase)
            if vault.is_locked() {
                match std::env::var("NOUS_VAULT_PASSPHRASE") {
                    Ok(pp) if !pp.trim().is_empty() => {
                        let salt = secrets::SecretStore::read_salt(&g).unwrap_or_default();
                        match vault.unlock(pp.trim(), &salt) {
                            Ok(()) => {
                                vault.extend_session(DAEMON_VAULT_SESSION_SECS);
                                let msg = cf1(
                                    "vault_auto_unlock",
                                    DAEMON_VAULT_SESSION_SECS.to_string(),
                                );
                                // the log too: the daemon's stdout is
                                // DEVNULL in the detached start — the
                                // security state must be visible in
                                // daemon.log (the docs promise it)
                                crate::daemon::append_log(
                                    &data.join("daemon.log"),
                                    &msg,
                                );
                                println!("{msg}");
                            }
                            Err(e) => {
                                let msg = cf1("vault_auto_unlock_falhou", e.to_string());
                                crate::daemon::append_log(
                                    &data.join("daemon.log"),
                                    &msg,
                                );
                                eprintln!("{msg}");
                            }
                        }
                    }
                    _ => {
                        let msg = ct("vault_sem_env").to_string();
                        crate::daemon::append_log(&data.join("daemon.log"), &msg);
                        eprintln!("{msg}");
                    }
                }
            }
            // 2026-12-20: the brain (the upstream) is built INSIDE
            // Daemon::new (build_upstream) — the daemon refuses to
            // start without a resolvable model (loud error)
            // 5.56: which config was loaded (CWD wins over the installed
            // home) — the daemon logs it at start. The A/B trap
            // (2026-12-21) was exactly a stale dev config.toml in the
            // CWD winning silently over the installed one
            let cfg_file = config::Config::resolve(&cli.config)
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            let d = daemon::Daemon::new(&cfg, g, raw, &data, vault, &cfg_file)?;
            d.run()?;
        }
    }
    Ok(())
}

/// 5.50: the daemon's vault session (the auto-unlock's duration).
/// The interactive unlock is 30 min (the security posture of a
/// human session); the daemon's is one day (a compromise: the MCPs
/// keep working without a human re-unlocking, and a reboot starts
/// a fresh unlock from the env — the passphrase is never stored
const DAEMON_VAULT_SESSION_SECS: i64 = 24 * 3600;

/// 6.2: show the core memory block (the API and the direct CLI use
/// the same shape)
fn print_core_view(text: &str, version: u64) {
    if text.is_empty() {
        println!("{}", ct("bloco_vazio_dica"));
        return;
    }
    println!("{}", cf1("versao_lbl", version.to_string()));
    println!("{text}");
}

/// 3.5 (RAG plan): show the lint report (JSON identical to what
/// stays in data/lint.jsonl and in the GET /v1/lint)
fn print_lint_report(v: &serde_json::Value) {
    let args: Vec<String> = vec![
        v["claims"].to_string(),
        v["issues"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0)
            .to_string(),
        v["open_contradictions"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0)
            .to_string(),
        v["demoted"].to_string(),
        v["deprecated"].to_string(),
    ];
    println!("{}", fill(ct("lint_linha"), &args.iter().map(|x| x.as_str()).collect::<Vec<_>>()));
    for i in v["issues"].as_array().cloned().unwrap_or_default() {
        println!(
            "  [{}] {} ({}x): {}",
            i["severity"],
            i["code"],
            i["count"],
            i["samples"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|s| s.as_str().unwrap_or_default().to_string())
                .collect::<Vec<_>>()
                .join(" | ")
        );
    }
    for q in v["open_contradictions"].as_array().cloned().unwrap_or_default() {
        println!("{}", cf1("contra_aberta", q.as_str().unwrap_or_default()));
    }
}

#[cfg(test)]
mod tests {
    use super::{cmd_bil, image_candidates, detect_project, images_from};

    /// unique temp dir with the given files
    fn tmp_project(name: &str, files: &[&str]) -> std::path::PathBuf {
        let base = std::env::temp_dir().join(format!(
            "nous_repl_test_{}_{nome}",
            std::process::id(),
            nome = name
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        for f in files {
            std::fs::write(base.join(f), "").unwrap();
        }
        base
    }

    // 5.16h: the built-in commands in both languages (EN base, PT
    // alias) — the keyword matches whole and keeps the rest
    #[test]
    fn cmd_bil_both_languages_whole_keyword_and_rest() {
        assert_eq!(cmd_bil("/new", "/new", "/novo"), Some("".into()));
        assert_eq!(cmd_bil("/novo", "/new", "/novo"), Some("".into()));
        // a longer word with the same prefix is NOT the command
        assert_eq!(cmd_bil("/novofoo", "/new", "/novo"), None);
        assert_eq!(
            cmd_bil("openstreetmap x", "open ", "abrir "),
            None
        );
        // prefix + rest (both languages, trimmed)
        assert_eq!(
            cmd_bil("open http://a", "open ", "abrir "),
            Some("http://a".into())
        );
        assert_eq!(
            cmd_bil("abrir http://a", "open ", "abrir "),
            Some("http://a".into())
        );
        assert_eq!(
            cmd_bil("memory a.md", "memory", "memoria"),
            Some("a.md".into())
        );
        assert_eq!(
            cmd_bil("memoria a.md", "memory", "memoria"),
            Some("a.md".into())
        );
        // /agent vs /agente: the shorter EN keyword must not eat
        // the PT one
        assert_eq!(cmd_bil("/agente x", "/agent", "/agente"), Some("x".into()));
        assert_eq!(cmd_bil("/agent x", "/agent", "/agente"), Some("x".into()));
        assert_eq!(cmd_bil("/agent", "/agent", "/agente"), Some("".into()));
        assert_eq!(cmd_bil("kill 3", "kill ", "matar "), Some("3".into()));
        assert_eq!(cmd_bil("matar 3", "kill ", "matar "), Some("3".into()));
        // nothing matches: not a command
        assert_eq!(cmd_bil("pergunta normal", "memory", "memoria"), None);
    }

    #[test]
    fn detect_project_finds_cargotoml() {
        let dir = tmp_project("cargo", &["Cargo.toml"]);
        let (name, marker) = detect_project(&dir);
        assert!(name.ends_with("_cargo"), "nome errado: {nome}", nome = name);
        assert_eq!(marker, "Cargo.toml");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detect_project_climbs_to_project_root() {
        // the CWD may be a subdirectory; the detection climbs up to
        // the marker (the project root)
        let dir = tmp_project("sobe", &["Cargo.toml"]);
        let sub = dir.join("src").join("modules");
        std::fs::create_dir_all(&sub).unwrap();
        let (name, marker) = detect_project(&sub);
        assert_eq!(marker, "Cargo.toml");
        // the name is the one from the root (where the marker lives), not the CWD's
        assert!(name.ends_with("sobe"), "nome errado: {nome}", nome = name);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detect_project_no_marker_returns_empty() {
        let dir = tmp_project("vazio", &["leia-me.txt"]);
        let (name, marker) = detect_project(&dir);
        assert!(name.is_empty(), "nao deveria achar projeto: {nome}", nome = name);
        assert!(marker.is_empty(), "nao deveria achar marcador: {marker}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ===== build 5.4: image path detection =====

    #[test]
    fn image_candidates_recognizes_extensions_and_ignores_the_rest() {
        assert_eq!(
            image_candidates("analisa C:\\a\\b\\erro.png"),
            vec!["C:\\a\\b\\erro.png".to_string()]
        );
        // uppercase extension: the same path
        assert_eq!(
            image_candidates("olha foto.JPG"),
            vec!["foto.JPG".to_string()]
        );
        // no image extension: none
        assert!(image_candidates("ver o ficheiro C:\\a\\b\\x.txt").is_empty());
        // a URL is not a local path
        assert!(image_candidates("ver https://x.com/a.png").is_empty());
        // ".png" alone (nothing before the dot): not a path
        assert!(image_candidates("a extensao .png").is_empty());
        // no image: empty
        assert!(image_candidates("ola como estas").is_empty());
    }

    #[test]
    fn image_candidates_respects_the_drag_quotes() {
        // Windows Terminal drags the path with spaces
        assert_eq!(
            image_candidates(r#"olha "C:\meu dir\foto.png" aqui"#),
            vec!["C:\\meu dir\\foto.png".to_string()]
        );
        // build 5.6.1: no quotes and with spaces — the terminal
        // pastes the raw path; the "joined" way catches the whole
        // (the rest only counts if it exists — the filter of
        // images_from is what protects)
        assert_eq!(
            image_candidates("ver C:\\a b\\x.png"),
            vec!["C:\\a b\\x.png".to_string(), "b\\x.png".to_string()]
        );
    }

    #[test]
    fn images_from_separates_text_and_valid_paths() {
        let d = tmp_project("img", &["erro.png", "nota.txt"]);
        // absolute path that exists: leaves the text, enters the list
        let p = d.join("erro.png").to_string_lossy().to_string();
        let (q, imgs) = images_from(&d, &format!("analisa {p} por favor"));
        assert_eq!(q, "analisa por favor");
        assert_eq!(imgs, vec![p.clone()]);
        // relative to the CWD: resolves
        let (q2, imgs2) = images_from(&d, "olha erro.png");
        assert_eq!(q2, "olha");
        assert_eq!(imgs2, vec![d.join("erro.png").to_string_lossy().to_string()]);
        // path that does NOT exist: stays in the text (we do not invent)
        // (a non-existent absolute path, built with the OS separator,
        // so the test passes on both platforms)
        let missing = d.join("nao-existe.png");
        let (q3, imgs3) = images_from(&d, &format!("ver {} ok", missing.to_string_lossy()));
        assert_eq!(q3, format!("ver {} ok", missing.to_string_lossy()));
        assert!(imgs3.is_empty());
        // only the image: default question
        let (q4, _i4) = images_from(&d, &p);
        assert_eq!(q4, "analisa esta imagem");
        // build 5.6.1: path pasted WITHOUT quotes and WITH spaces
        // (the terminal's paste): the whole is the image
        let fp = d.join("meu shot.png");
        std::fs::write(&fp, b"x").unwrap();
        let (q5, i5) = images_from(&d, &format!("olha {} pf", fp.to_string_lossy()));
        assert_eq!(i5, vec![fp.to_string_lossy().to_string()]);
        assert_eq!(q5, "olha pf");
        let _ = std::fs::remove_dir_all(&d);
    }
}
