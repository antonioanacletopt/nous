/// "Sleep" (v6): filters the day's RAW log, extracts claims, classifies them
/// against the graph, assigns scores per source, and stores the false
/// one as a record.
///
/// P5 rules (simple and explicit; will be tightened in later versions):
/// - new claim: score = source reliability; "verified" if >= threshold
/// - duplicate:  reinforcement +0.10 on the existing claim
/// - supports:   reinforcement +0.05 on the existing claim
/// - contradicts a strong existing claim (verified or >= threshold):
///   the new one is stored as FALSE (negative memory, v3)
/// - contradicts a weak existing one: both become "disputed"
///
/// Phase 3 (RAG plan) — hardening:
/// - 3.1 deterministic pre-filter + dedupe BEFORE any call;
///   per-run caps (LLM calls, merges, invalidations); the cursor
///   only advances over the prefix of fully processed entries
/// - 3.2 sanity checks on the 8B verdicts (minimum overlap,
///   no SUPERSEDE of something newer, no SUPPORTS on a false,
///   secrets never by text; low confidence -> strict re-ask;
///   disagreement -> disputed, no guessing)
/// - 3.3 never-lose: standard pattern classes with quotas run over
///   the RAW and are merged into the 8B's extraction (the 8B
///   paraphrases prose, it is never the owner of the numbers)
/// - 3.5/3.6: graph lint + reversible decay at the end of sleep
///
/// Phase 5 (RAG plan) — mechanical guardrails:
/// - 5.1 breaker open on 'extract' -> sleep deferred (a dead
///   dependency is not pounded on; the entries stay pending)
/// - 5.3 doom loop (window 5, threshold 3, hash of the full input):
///   same identical call 3x -> abort + entry in the error log
/// - 5.4 minimum pace between calls within the run
use crate::config::Config;
use crate::feedback::{self, ErrorEntry};
use crate::gates::{self, Gates};
use crate::guardrails::{call_signature, Pace};
use crate::daemon::Upstream;
use crate::graph::{Claim, ClaimDraft, Graph};
use crate::metrics::Metrics;
use crate::raw::{now_ts, parse_date, RawEntry, RawLog};
use crate::secrets::SecretStore;
use crate::text::{norm_pt, tokenize};
use anyhow::Result;
use serde::Deserialize;
use std::collections::HashSet;
use std::path::Path;

#[derive(Default, Debug, serde::Serialize, Clone)]
pub struct Report {
    pub entries: u64,
    pub claims_extracted: u64,
    pub created: u64,
    pub duplicates: u64,
    pub supports: u64,
    pub contradictions: u64,
    pub marked_false: u64,
    /// v8: secrets stored encrypted
    pub secrets: u64,
    /// step 3: RELATED_TO links created
    pub related: u64,
    /// step 5: claims superseded
    pub superseded: u64,
    // ----- phase 3 (RAG plan) -----
    /// 3.1: entries cut by the pre-filter (zero LLM)
    pub filtered: u64,
    /// 3.1: entries cut by normalized-text dedupe
    pub deduped: u64,
    /// 3.1: LLM calls spent in this run (counted by the caps)
    pub llm_calls: u64,
    /// 3.1: caps hit (sleep stopped before the end of the prefix)
    pub caps: Vec<&'static str>,
    /// 3.5: open issues in the end-of-sleep lint
    pub lint_issues: u64,
    /// 3.5: open contradictions ("which wins?" — arbitration 4.4)
    pub open_contradictions: u64,
    /// 3.6: claims demoted by the reversible decay
    pub demoted: u64,
    // ----- phase 5 (RAG plan) -----
    /// 5.3: calls aborted by the doom loop (same identical call
    /// 3x in a window of 5)
    pub doom_loops: u64,
    // ----- 5.41: auto-improvement -----
    /// 5.41: the tuning's summary (empty = no adjustment; the
    /// daemon enqueues an alert when non-empty so the user
    /// sees what the system changed)
    pub tuning_summary: String,
}

#[derive(Deserialize, Default, Clone, Debug)]
struct Verdict {
    #[serde(default)]
    action: String,
    #[serde(default)]
    ref_id: Option<String>,
    #[serde(default)]
    reason: String,
    /// 3.2: classifier disagreement between two readings — the claim
    /// is born "disputed" linked, no state guessing
    #[serde(default)]
    conflict: bool,
}

/// v8: an extracted claim with dynamic categorization.
/// (pub: the 3.3 never-lose produces the same objects)
#[derive(Deserialize, Default, Clone, Debug)]
pub struct Extracted {
    #[serde(default)]
    pub text: String,
    /// fact | decision | event | secret | preference | account | cost | deadline
    #[serde(default)]
    pub kind: String,
    /// projeto, pessoal, familia, trabalho, nome de pessoa, geral
    #[serde(default)]
    pub domain: String,
    /// public | personal | secret
    #[serde(default)]
    pub sensitivity: String,
    #[serde(default)]
    pub attributes: serde_json::Value,
    /// "YYYY-MM-DD" or "YYYY-MM-DD HH:MM" (when it happened / was decided)
    #[serde(default)]
    pub event_time: Option<String>,
    /// only if kind=secret: the value (never in the text field)
    #[serde(default)]
    pub secret_value: Option<String>,
}

fn norm_key(t: &str) -> String {
    norm_pt(t).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `max_entries`: entry limit per sleep (the daemon uses the config
/// value; the CLI uses None = all). `ops`: kernel health tracker
/// (phase 1) — if the "extract" operation is unstable, sleep defers
/// itself without spending the brain (the entries stay pending).
/// `lint_path`: data/lint.jsonl (3.5/3.6: sleep ends with a zero-LLM
/// lint + reversible decay).
/// step 2: cap on the answer that goes into the extractor — the call
/// must fit in the model's context (an overflow is a hard error, or
/// a hang, depending on the provider) and the essential part of a
/// summary appears early.
const EXTRACT_ANSWER_CAP: usize = 4000;

/// step 2: what goes into the extractor. The question (text) ALWAYS
/// goes; the answer only when it is from ANOTHER model (status
/// "upstream" — external source). The baby's own answer is circular
/// (derived from the graph's claims; re-extracting it would bloat the
/// graph with noise and even create phantom "secrets"), so it never
/// goes in. By code, not by a request in the prompt (the 8B kernel
/// only half-follows rules like this). The "Pergunta:/Resposta:"
/// format is the extractor prompt's contract.
fn extract_base(e: &RawEntry) -> String {
    if e.status.as_deref() == Some("upstream") {
        if let Some(a) = e.answer.as_deref().filter(|a| !a.trim().is_empty()) {
            let a: String = a.chars().take(EXTRACT_ANSWER_CAP).collect();
            return format!("Pergunta: {}\nResposta: {}", e.text, a);
        }
    }
    e.text.clone()
}

/// step 2 (measured in the first sleep with an upstream answer): the
/// 8B copied the entry's structural markers ("Pergunta:", "Resposta:")
/// and the context line into the claim's text. Hard guard in code —
/// the same principle as extract_base (the 8B kernel only half-follows
/// prompt rules).
fn is_marker_junk(text: &str) -> bool {
    text.contains("Pergunta:")
        || text.contains("Resposta:")
        || text.contains("[Contexto do chamador")
}

/// The sleep's parameters (5.40c: the struct replaces the 11 args)
pub struct SleepParams<'a> {
    pub cfg: &'a Config,
    pub g: &'a Graph,
    pub raw: &'a RawLog,
    /// the brain (2026-12-20: the upstream — the local kernel was
    /// removed)
    pub upstream: &'a Upstream,
    pub m: &'a mut Metrics,
    pub max_entries: Option<usize>,
    pub secrets: &'a SecretStore,
    pub gates: &'a Gates,
    pub ops: &'a crate::telemetry::OpTracker,
    pub lint_path: &'a Path,
    /// 5.40: the traces ring (the latency of the asks, in memory) —
    /// the retrieval tuner reads the window from here
    pub traces: &'a crate::telemetry::TraceRing,
    /// 5.60: the daemon's log. Sleep runs on a detached thread and the
    /// daemon is deployed detached (no console): an `eprintln!` here
    /// goes NOWHERE (measured). The per-claim diagnostics that matter
    /// (a verdict falling to 'new' on a bad classification) write to
    /// the daemon log through this path
    pub log_path: &'a Path,
}

pub fn run(p: &mut SleepParams) -> Result<Report> {
    let SleepParams {
        cfg, g, raw, upstream, m, max_entries, secrets, gates, ops, lint_path, traces, log_path,
    } = p;
    let cursor = g.meta_value("raw_cursor")? as u64;
    let mut entries = raw.pending(cursor)?;
    if let Some(max) = max_entries {
        entries.truncate(*max);
    }
    let mut rep = Report {
        entries: entries.len() as u64,
        ..Default::default()
    };
    if entries.is_empty() {
        return Ok(rep);
    }
    // phase 1.4: brain unstable on 'extract' (>=5 samples and >=50%
    // failures in a 600s window) -> don't spend the kernel: the
    // entries stay pending (the cursor does NOT advance) and the
    // next sleep retries.
    if ops.is_unhealthy("extract") {
        eprintln!(
            "sleep deferred: brain unstable on 'extract' (600s window); \
{} entries stay pending",
            entries.len()
        );
        return Ok(rep);
    }
    // 5.1: breaker open on 'extract' (consecutive failures counted in
    // the brain) -> defer like the unstable brain: a dead dependency
    // is not pounded on, and sleep is not the right place to wait 30s
    // for a probe that ask will do anyway
    if upstream.breaker().is_open("extract") {
        eprintln!(
            "sleep deferred: circuit breaker open on 'extract' (5.1); \
{} entries stay pending",
            entries.len()
        );
        return Ok(rep);
    }
    // 5.4: minimum pace between calls of this run (simplified
    // token bucket — minimum interval; only wakes on abnormal bursts)
    let mut pace = Pace::new(cfg.guardrails.sleep_llm_min_interval_secs);
    // 5.3: the error log is where the doom loop leaves its trace
    // ("DO NOT REPEAT" - the same mechanism as phase 4.2)
    let err_log = feedback::ErrorLog::open(
        lint_path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("data"))
            .join("error_log.jsonl"),
    );

    // 3.1: the graph before sleep — feeds the dedupe (normalized
    // text) and the classifier. Claims created DURING this sleep
    // go to the next sleep's classification (documented: within a
    // run the classifier compares against the state that existed
    // at the start).
    // 7: dedupe against the WHOLE post-migration graph (10k claims)
    // — norm_key on 100k texts costs milliseconds, a dedupe failure
    // costs permanent duplicates
    let existing: Vec<Claim> = g.list_claims(100_000)?;
    let graph_texts: HashSet<String> =
        existing.iter().map(|c| norm_key(&c.text)).collect();

    let max_calls = cfg.idle.max_llm_calls;
    let max_merges = cfg.idle.max_merges;
    let max_inval = cfg.idle.max_invalidations;
    let mut llm_calls = 0u64;
    let mut merges = 0u64;
    let mut invalidations = 0u64;
    let mut stopped = false;

    // ===== PHASE A: pre-filter + dedupe (zero LLM) =====
    let n = entries.len();
    // pre_done: decided in PHASE A (filtered/deduped) — never goes
    // to the kernel. NOT used to mark extracted entries:
    // those are marked in extract_out (Some, even if empty).
    let mut pre_done = vec![false; n];
    let mut base_text: Vec<Option<String>> = vec![None; n];
    let mut batch_seen: HashSet<String> = HashSet::new();
    for (i, e) in entries.iter().enumerate() {
        // 3.1: small-talk/fragment/advice never reaches the kernel —
        // the decision is on what the USER SAID (the text); the
        // answer (when there is one) enters the extractor without
        // its own filter.
        if !crate::filter::keep(&e.text) {
            pre_done[i] = true;
            rep.filtered += 1;
            continue;
        }
        // step 2: structured exchange — only the answer of another
        // model ("upstream") is a source of facts (extract_base)
        let base = extract_base(e);
        // 3.1: dedupe by normalized text BEFORE any call —
        // repeated in the batch or already in the graph = nothing new
        let key = norm_key(&base);
        if graph_texts.contains(&key) || batch_seen.contains(&key) {
            batch_seen.insert(key);
            pre_done[i] = true;
            rep.deduped += 1;
            continue;
        }
        batch_seen.insert(key);
        base_text[i] = Some(base);
    }

    // ===== PHASE B: extraction (1 LLM call per entry) + never-lose =====
    let mut extract_out: Vec<Option<Vec<Extracted>>> = vec![None; n];
    let sleep_ts = now_ts();
    let system = "Extract atomic claims from the provided text. Respond with ONLY a JSON \
array: [{\"text\": \"...\", \"kind\": \"...\", \"domain\": \"...\", \
\"sensitivity\": \"...\", \"attributes\": {}, \"event_time\": \
\"YYYY-MM-DD HH:MM\" or null, \"secret_value\": \"only if \
kind=secret\"}].\n\
Rules:\n\
- \"text\": short, concrete, testable proposition. If kind=secret, the \
text ONLY describes the secret (ex.: \"Password da Netflix\") and NEVER \
includes the value; the value goes in \"secret_value\".\n\
- \"kind\": fact | decision | event | secret | preference | account | \
cost | deadline\n\
- \"domain\": the context - project name, or \"pessoal\", \"familia\", \
\"trabalho\", or a person's name, or \"geral\". If the entry has \
[Contexto do chamador] and the claim refers to that context, use it.\n\
- \"sensitivity\": public | personal | secret\n\
- \"attributes\": concrete key/value pairs (ex.: {\"servico\": \
\"Netflix\", \"custo_mensal\": \"13,99 EUR\"}); {} if there are none\n\
- \"event_time\": when the fact happened or the decision was made, if \
the text says so; null if unknown\n\
- If the text is a conversation (it has \"Pergunta:\" and \
\"Resposta:\"), the Resposta is from ANOTHER model (external source, not \
the baby itself): extract from BOTH parts, only FACTS about the state of \
the world - what the user said, decided, asked; what was done, created, \
discovered. Do NOT extract what the model says ABOUT the conversation\
itself (examples that NEVER become claims: \"Registei a decisao: ...\", \
\"Nota uma coisinha para alinhar: ...\", \"fica registado como decisao \
de user\", \"aplico-a a partir de ja\", \"Nada mais a fazer sem \
pedido\"): that is talk about the conversation, not a fact. The claim \
text NEVER includes the markers \"Pergunta:\"/\"Resposta:\" nor the line \
\"[Contexto do chamador: ...]\".\n\
- A question is NOT a fact: a yes/no question (ex.: \"O fabrico foi \
cancelado?\") NEVER becomes a claim. From a question, only extract the \
declarative part, if any (ex.: from \"Qual era o preco da Netflix em \
2025?\" -> \"O user pagava a Netflix a partir de 2025\"); from \"Quem e \
o fundador da Microsoft?\" -> nothing.\n\
- Do not extract claims that merely confirm the caller's context (ex.: \
\"Estamos no projeto X\"): the context is already saved in the entry.\n\
If there are no claims in the text, respond [].";
    for (i, e) in entries.iter().enumerate() {
        let Some(base) = base_text[i].as_deref() else { continue; };
        // 3.1: call cap — the rest stays pending (the cursor
        // only advances up to the processed prefix)
        if llm_calls >= max_calls {
            stopped = true;
            break;
        }
        let mut user = base.to_string();
        if let Some(ctx) = &e.context {
            user.push_str(&format!("\n\n[Contexto do chamador: {ctx}]"));
        }
        // Level 1 gates (v5): the value of a secret NEVER enters the
        // LLM context. Known values become tokens; if any remain,
        // the entry goes through without claims + log (tripwire =
        // code bug).
        let user = match gates::prompt_gated(gates, secrets, &user) {
            Ok(u) => u,
            Err(e) => {
                eprintln!("{e}");
                // processed without claims (phase C marks it as done)
                extract_out[i] = Some(Vec::new());
                continue;
            }
        };
        let rid = format!("s{sleep_ts}-x{i}");
        // 5.3: doom loop — hash of the FULL INPUT (stage+system+user);
        // the same identical call 3x in a window of 5 aborts (the
        // 8B in a loop, or the pathological entry coming back sleep
        // after sleep after caps). Entry goes through without
        // claims, like junk.
        let sig = call_signature("extract", system, &user);
        if upstream.doom().record(&sig) {
            rep.doom_loops += 1;
            eprintln!("extract {rid}: doom-loop (3 identical calls in 5) - abort");
            doom_error_log(&err_log, &sig, "extract");
            extract_out[i] = Some(Vec::new());
            continue;
        }
        // 5.4: minimum pace between calls
        pace.wait();
        llm_calls += 1;
        let v = match upstream.chat_json("extract", &rid, system, &user) {
            Ok(v) => v,
            Err(e) => {
                let msg = format!("{e}");
                if msg.contains("resposta nao e JSON valido")
                    || msg.contains("sem conteudo na resposta")
                {
                    // the model returned junk (or empty): extraction
                    // is best-effort - the entry goes through without
                    // claims. Sleep must NOT stay blocked forever on
                    // a problematic entry.
                    eprintln!("extraction failed on this entry (proceeds without claims): {msg}");
                    extract_out[i] = Some(Vec::new());
                    continue;
                }
                // LLM unreachable (timeout, network): abort - the
                // entries stay pending for the next sleep
                return Err(e);
            }
        };
        gates::response_gated(gates, secrets, "extracao", &v.to_string());
        let mut claims: Vec<Extracted> = Vec::new();
        let arr = v.as_array().cloned().unwrap_or_default();
        for item in arr {
            let mut ex = Extracted {
                text: item.get("text").and_then(|x| x.as_str()).unwrap_or_default().trim().to_string(),
                kind: item.get("kind").and_then(|x| x.as_str()).unwrap_or_default().trim().to_lowercase(),
                domain: item.get("domain").and_then(|x| x.as_str()).unwrap_or_default().trim().to_string(),
                sensitivity: item.get("sensitivity").and_then(|x| x.as_str()).unwrap_or_default().trim().to_lowercase(),
                attributes: item.get("attributes").cloned().unwrap_or(serde_json::Value::Object(Default::default())),
                event_time: item.get("event_time").and_then(|x| x.as_str()).map(|s| s.to_string()),
                secret_value: item.get("secret_value").and_then(|x| x.as_str()).map(|s| s.to_string()),
            };
            // Secret pipeline invariant: the value must exist
            // LITERALLY in the source text. The model transcribes,
            // it does not create - a QUESTION about a password has
            // no value, and the 8B kernel from time to time
            // "completes" with something invented (phantom secret).
            // A [[SEGREDO:cID]] token is not a value: it is a
            // reference to an existing secret (after gate redaction,
            // the model only sees tokens for already known values).
            // A FRAGMENT of a token (the id, the tail, the whole
            // token) is the same: measured 2026-12-21, the 8B
            // transcribed "46a673c7e284" as secret_value from the
            // token [[SEGREDO:secret:46a673c7e284]] — the poisoned
            // entry that blocked every sleep on the gate tripwire.
            // So the check runs on the FREE text (the token spans
            // removed). No value in the text, the claim downgrades
            // to fact.
            if ex.kind == "secret" {
                let free = crate::secrets::strip_token_spans(&user);
                let ok = ex
                    .secret_value
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.starts_with("[[SEGREDO:"))
                    .map(|v| free.contains(v))
                    .unwrap_or(false);
                if !ok {
                    ex.kind = "fact".to_string();
                    ex.secret_value = None;
                    ex.sensitivity = "personal".to_string();
                }
            }
            // step 2: a claim must be a proposition of the world —
            // not a structural marker of the entry that was copied
            // (hard guard; the prompt asks the same but the 8B
            // only half-follows)
            if !ex.text.is_empty() && !is_marker_junk(&ex.text) {
                claims.push(ex);
            }
        }
        // 3.3: never-lose — the standard pattern classes are merged
        // into the 8B's extraction; if the 8B already caught the
        // sentence (same normalized text), the 8B wins (its
        // attributes are richer).
        // step 2 (measured): runs only over what the USER SAID
        // (e.text, already redacted) — the triggers (decidi, vou,
        // caminhos) are calibrated for the user's speech. Over the
        // agent's answer they fired classes at random (measured:
        // "Registo a decisao e vou deixa-la..." became a decision
        // claim; the context line, with a path, became a fact
        // claim). The answer has an owner: the 8B, with the prompt
        // calibrated for it.
        let have: HashSet<String> = claims.iter().map(|c| norm_key(&c.text)).collect();
        let nl_base = match secrets.redact(&e.text) {
            Ok(t) => t,
            Err(_) => e.text.clone(),
        };
        for ex in crate::neverlose::extract(&nl_base) {
            if !have.contains(&norm_key(&ex.text)) && !is_marker_junk(&ex.text) {
                claims.push(ex);
            }
        }
        // Some (even if empty) = processed: phase C classifies the
        // claims (zero claims = nothing to classify) and marks the
        // entry as done. Do NOT use pre_done: that one is only
        // for phase A.
        extract_out[i] = Some(claims);
    }
    rep.claims_extracted = extract_out
        .iter()
        .filter_map(|v| v.as_ref())
        .map(|v| v.len())
        .sum::<usize>() as u64;

    // ===== PHASE C: classification (LLM calls) + apply (with caps) =====
    let existing: Vec<Claim> =
        existing.into_iter().filter(|c| c.kind != "gate").collect();
    let mut entry_done = vec![false; n];
    'outer: for i in 0..n {
        let claims = match extract_out[i].as_ref() {
            Some(c) => c,
            // None = phase A already decided (filtered/deduped) OR
            // extraction never reached here (cap). In the first case
            // the entry is done; in the second, it stays pending
            // (the watermark stops before it).
            None => {
                if pre_done[i] {
                    entry_done[i] = true;
                }
                continue;
            }
        };
        for claim in claims {
            if llm_calls >= max_calls {
                stopped = true;
                break 'outer;
            }
            // 3.2: the verdict goes through sanity (and the strict
            // re-ask may spend 1 extra call — counted)
            let v = classify(&mut ClassifyParams {
                g, existing: &existing, upstream, gates, secrets,
                new: claim, new_source: &entries[i].source,
                sleep_ts, llm_calls: &mut llm_calls, max_calls,
                pace: &mut pace, err_log: &err_log, log_path,
            })?;
            // caps: merges (duplicates with a valid target) and
            // invalidations (supersedes / contradicts)
            let ref_ok = v.ref_id.as_deref().and_then(|r| g.claim(r).ok().flatten()).is_some();
            if v.action == "duplicate" && ref_ok && merges >= max_merges {
                stopped = true;
                break 'outer;
            }
            if (v.action == "supersedes" || v.action == "contradicts") && ref_ok && invalidations >= max_inval {
                stopped = true;
                break 'outer;
            }
            if v.action == "duplicate" && ref_ok {
                merges += 1;
            }
            if (v.action == "supersedes" || v.action == "contradicts") && ref_ok {
                invalidations += 1;
            }
            apply(&mut ApplyParams {
                cfg, g, v: &v, claim,
                source: &entries[i].source, secrets,
                m, rep: &mut rep,
            })?;
        }
        entry_done[i] = true;
    }

    // ===== PHASE D: watermark — the cursor only advances over the
    // ===== prefix of FULLY processed entries (3.7). The rest stays
    // pending for the next sleep.
    let advanced = entry_done.iter().take(n).take_while(|&&d| d).count();
    if advanced == 0 {
        eprintln!(
            "sleep deferred: caps hit before processing any \
complete entry; {} entries stay pending",
            entries.len()
        );
        rep.llm_calls = llm_calls;
        return Ok(rep);
    }
    if stopped {
        rep.caps.push("chamadas");
        if merges >= max_merges {
            rep.caps.push("merges");
        }
        if invalidations >= max_inval {
            rep.caps.push("invalidacoes");
        }
        eprintln!(
            "sleep stopped by caps: {} ({} of {} entries completed); \
the rest stays pending",
            rep.caps.join(", "),
            advanced,
            entries.len()
        );
    }

    // step 7 (RAW retention, Q17): the buffer is an append-only log
    // - the pending part is at the END of the file, after the
    // cursor. After sleep, everything up to the new cursor is
    // processed and moves to raw-archive.jsonl (local; full history
    // for review); what remains (only if sleep truncated) is the
    // pending part - the cursor goes back to 0
    let new_cursor = cursor + advanced as u64;
    if cfg.idle.archive_raw {
        raw.archive_processed(new_cursor as usize)?;
        g.set_meta("raw_cursor", 0)?;
    } else {
        g.set_meta("raw_cursor", new_cursor as i64)?;
    }
    g.set_meta("last_sleep_ts", crate::raw::now_ts())?;
    m.sleep_runs += 1;
    rep.llm_calls = llm_calls;

    // 3.5/3.6: sleep ends with a zero-LLM lint + reversible decay;
    // the report goes to data/lint.jsonl (keeps the last 20) and
    // the open contradictions become the question "«A» contradicts
    // «B» — which wins?" (arbitration 4.4)
    match crate::lint::run(g) {
        Ok(lr) => {
            rep.lint_issues = lr.issues.iter().map(|i| i.count).sum();
            rep.open_contradictions = lr.open_contradictions.len() as u64;
            rep.demoted = lr.demoted;
            if let Err(e) = crate::lint::store(lint_path, &lr) {
                eprintln!("lint: failed to save the report: {e}");
            }
            for q in &lr.open_contradictions {
                eprintln!("open contradiction: {q} — which wins?");
            }
        }
        Err(e) => eprintln!("sleep lint failed (continues): {e}"),
    }

    // 6.2: refilling the core memory block — only when EMPTY
    // (sleep never rewrites the text the user chose); the verified
    // claims with the highest score become the seed
    let core = crate::coremem::CoreStore::open(
        lint_path.parent().unwrap_or_else(|| Path::new("data")),
    );
    // 6.3: the alias table grows with the user's real vocabulary
    // (the claims' domains — free text of the 8B). Idempotent: the
    // next sleep the same seed creates nothing.
    // 7: the seed vocabulary (domains + core) comes from the WHOLE
    // graph, not the first 400
    match g.list_claims(100_000) {
        Ok(all) => {
            // 5.16r (1): the learned routes are pruned to the cap
            // (the consult's window is bounded; the house keeps the
            // newest records and drops the rest)
            match prune_routes(g, &all) {
                Ok(n) if n > 0 => {
                    eprintln!(
                        "routes: pruned {n} (kept the newest {})",
                        crate::graph::ROUTE_MAX
                    )
                }
                Err(e) => eprintln!("routes: prune failed (continues): {e}"),
                _ => {}
            }
            // 5.40: prune obsolete edges (resolved contradictions
            // between dead claims, relations between two dead
            // claims). Zero LLM, idempotent.
            match g.prune_obsolete_edges() {
                Ok(n) if n > 0 => {
                    eprintln!("edges: pruned {n} obsolete")
                }
                Err(e) => eprintln!("edges: prune failed (continues): {e}"),
                _ => {}
            }
            if let Ok(Some(m)) = core.replenish_from_claims(&all, now_ts()) {
                eprintln!(
                    "core memory: replenished ({} chars, v{})",
                    m.text.chars().count(),
                    m.version
                );
            }
            let ents_table = crate::entities::EntityTable::open(
                lint_path.parent().unwrap_or_else(|| Path::new("data")),
            );
            if let Ok(mut ents) = ents_table.load() {
                // 5.16r (1): the routes' domain is not the user's
                // vocabulary — it does not seed an entity; 5.22:
                // the requirements' domain follows
                let domains: Vec<String> = all
                    .iter()
                    .filter(|c| {
                        c.kind != crate::graph::ROUTE_KIND
                            && c.kind != crate::graph::REQUISITO_KIND
                            // 5.58: the topic's control record is not the
                            // user's vocabulary; 5.68: the works' registry
                            // neither
                            && c.kind != crate::graph::TOPICO_KIND
                            && c.kind != crate::graph::TRABALHO_KIND
                    })
                    .map(|c| c.domain.clone())
                    .collect();
                let n = crate::entities::seed(&mut ents, &domains, now_ts());
                if n > 0 {
                    match ents_table.save(&ents) {
                        Ok(()) => eprintln!(
                            "entities: +{} new entities ({})",
                            n,
                            ents.len()
                        ),
                        Err(e) => eprintln!(
                            "entities: failed to save: {e}"
                        ),
                    }
                }
            }
            // 6.1: domain summaries (sleep worker: TTL 7 days,
            // refresh on every >=5 new claims or a different
            // generation). Fail-soft: a failure keeps the old
            // summary.
            let data_dir = lint_path.parent().unwrap_or_else(|| Path::new("data"));
            let summaries_store = crate::summaries::SummaryStore::open(data_dir);
            let ents2 = crate::entities::EntityTable::open(data_dir)
                .load()
                .unwrap_or_default();
            match crate::summaries::refresh_summaries(
                upstream,
                &summaries_store,
                &all,
                &ents2,
                "sleep",
                &mut pace,
                &|m| eprintln!("{m}"),
            ) {
                Ok(n) if n > 0 => eprintln!("domain summaries: {n} updated"),
                Ok(_) => {}
                Err(e) => eprintln!("domain summaries: failed (continues): {e}"),
            }
        }
        Err(e) => eprintln!("core memory: listing claims failed: {e}"),
    }

    // 5.40: the retrieval's self-tuning — the system measures its
    // own performance (the window's latency + the user's verdicts)
    // and adjusts the navigation's parameters (the change is
    // recorded in the graph, kind="decisao"). Zero LLM.
    let data_dir = lint_path.parent().unwrap_or_else(|| Path::new("data"));
    rep.tuning_summary = tune_retrieval(g, data_dir, traces, now_ts());

    Ok(rep)
}

/// 5.40: the retrieval's self-tuning (zero LLM). Measures the
/// window (7 days): the latency of the asks (the trace ring, the
/// in-memory measurement) and the user's verdicts (the turns of
/// 5.39c). When the signals are strong enough the Tuner adjusts
/// the navigation's parameters (data/retrieval_tuning.json) and
/// records the change in the graph. Fail-soft: a failure here
/// never blocks the sleep.
fn tune_retrieval(
    g: &Graph,
    data_dir: &Path,
    traces: &crate::telemetry::TraceRing,
    now: i64,
) -> String {
    use crate::retrieval_tuning::{PeriodMetrics, Tuner};
    let since = now.saturating_sub(7 * 86400);
    // the latency: the traces of the window (the ring keeps the
    // most recent 200; the window cuts the older ones)
    let all_traces = traces.all();
    let window: Vec<&crate::telemetry::RequestTrace> =
        all_traces.iter().filter(|t| t.kind == "ask" && t.ts >= since).collect();
    let mut m = PeriodMetrics {
        asks: window.len() as u64,
        retrieval_asks: window.len() as u64,
        retrieval_latency_ms: window.iter().map(|t| t.total_ms).sum(),
        // 5.41: the tool loop's metrics from the traces
        tool_asks: window.iter().filter(|t| t.tool_rounds > 0).count() as u64,
        tool_llm_ms: window.iter().map(|t| t.tool_llm_ms).sum(),
        tool_rounds: window.iter().map(|t| t.tool_rounds as u64).sum(),
        ..Default::default()
    };
    // the verdicts: the turns of the window (every turn is an ask;
    // the retrieval enters in all of them)
    for t in crate::verdict::turns(data_dir) {
        if t.ts < since {
            continue;
        }
        if let Some(v) = t.verdict {
            m.asks += 1;
            m.retrieval_asks += 1;
            match v {
                crate::verdict::Verdict::Approved => m.verdicts_approved += 1,
                crate::verdict::Verdict::Rejected => m.verdicts_rejected += 1,
                crate::verdict::Verdict::Neutral => m.verdicts_neutral += 1,
            }
        }
    }
    // not enough signal = no adjustment (the system does not
    // punish itself for the silence: the rule 1/2/3 needs verdicts
    // or a clear latency)
    if m.verdicts_approved + m.verdicts_rejected == 0 && m.retrieval_asks < 10 {
        return String::new();
    }
    let tuner = Tuner::new(data_dir, g);
    match tuner.adjust(&m) {
        Ok(n) if n > 0 => {
            let summary = format!(
                "tuning: {n} ajuste(s) (latencia {:.0}ms, aprovacao {:.0}%, tool loop: {:.0}ms LLM, {:.1} rounds)",
                m.avg_latency_ms(),
                m.approval_rate() * 100.0,
                m.avg_tool_llm_ms(),
                m.avg_tool_rounds(),
            );
            eprintln!("retrieval tuning: {summary}");
            summary
        }
        Err(e) => {
            eprintln!("retrieval tuning: adjust failed (continues): {e}");
            String::new()
        }
        _ => String::new(),
    }
}

/// 5.16r (1): prune the learned routes to the cap — keeps the
/// NEWEST ROUTE_MAX records (event_time desc, id asc: the same
/// deterministic order as list_claims) and deletes the rest.
/// Zero LLM, idempotent (a re-run on a pruned graph changes
/// nothing). Returns the number of records deleted
pub fn prune_routes(g: &Graph, all: &[Claim]) -> Result<usize> {
    let routes: Vec<&Claim> = all
        .iter()
        .filter(|c| c.kind == crate::graph::ROUTE_KIND)
        .collect();
    if routes.len() <= crate::graph::ROUTE_MAX {
        return Ok(0);
    }
    let mut order = routes;
    order.sort_by(|a, b| {
        b.event_time
            .cmp(&a.event_time)
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut removed = 0usize;
    for old in &order[crate::graph::ROUTE_MAX..] {
        g.delete_claim(&old.id)?;
        removed += 1;
    }
    Ok(removed)
}

/// How many existing claims per classification call: the prompt must
/// fit in the model's context (thinking, when the provider enables
/// it, counts against it — a full prompt + reasoning overflowed the
/// local kernel, measured). Lists in chunks: each call fits with
/// room to spare and scales forever.
const CLASSIFY_CHUNK: usize = 25;

/// MEASURED: the classifier was already sweeping ALL chunks of the
/// graph — on an 11k-claim graph, a single classification would spend
/// 458 calls (~1 hour on the 8B) and the call cap, only checked
/// between claims, was never reached. The decision moves to
/// deterministic retrieval (the principle of ask's gate 10: the
/// decision is in retrieval, not in the phrase): chunks are ranked
/// by token overlap with the new claim (zero LLM), and only the
/// TOP_K with >= MIN_OVERLAP terms (the minimum that a link verdict
/// asks for in sanity) reach the classifier. Zero candidates =
/// "new" verdict with zero calls.
const CLASSIFY_TOP_K: usize = 3;
const CLASSIFY_MIN_OVERLAP: usize = 2;

/// Pure: the indices of the chunks (in the order of `existing.chunks(
/// CLASSIFY_CHUNK)`) with >= CLASSIFY_MIN_OVERLAP content tokens
/// shared with the new claim, top K by score. Tie: the oldest chunk
/// wins. Zero LLM — the sweep of 11k texts costs milliseconds.
fn rank_chunks(existing: &[Claim], new_text: &str) -> Vec<usize> {
    let nt: HashSet<String> = tokenize(new_text).into_iter().collect();
    if nt.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(usize, usize)> = Vec::new();
    for (ci, chunk) in existing.chunks(CLASSIFY_CHUNK).enumerate() {
        let mut ct: HashSet<String> = HashSet::new();
        for c in chunk {
            ct.extend(tokenize(&c.text));
        }
        let shared = nt.intersection(&ct).count();
        if shared >= CLASSIFY_MIN_OVERLAP {
            scored.push((ci, shared));
        }
    }
    scored.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    scored.truncate(CLASSIFY_TOP_K);
    scored.into_iter().map(|(i, _)| i).collect()
}

/// Classifies a new claim against the existing ones (one LLM call per
/// candidate chunk: the 8B kernel loses order in long arrays, and the
/// prompt is much more reliable with a single response object; the
/// candidates come from `rank_chunks` — MEASURED above). The list of
/// existing uses REDUCED lines (no attrs/when: the attributes JSON is
/// noise for the link decision).
/// If several chunks find links, the one with priority wins:
/// contradicts > supersedes > duplicate > supports > related.
/// At the end: 3.2 sanity checks (and the strict re-ask, if needed).
/// The classification's parameters (5.40c: the struct replaces the 12 args)
struct ClassifyParams<'a> {
    g: &'a Graph,
    existing: &'a [Claim],
    upstream: &'a Upstream,
    gates: &'a Gates,
    secrets: &'a SecretStore,
    new: &'a Extracted,
    new_source: &'a str,
    sleep_ts: i64,
    llm_calls: &'a mut u64,
    max_calls: u64,
    pace: &'a mut Pace,
    err_log: &'a feedback::ErrorLog,
    log_path: &'a Path,
}

fn classify(p: &mut ClassifyParams) -> Result<Verdict> {
    let ClassifyParams {
        g, existing, upstream, gates, secrets, new, new_source,
        sleep_ts, llm_calls, max_calls, pace, err_log, log_path,
    } = p;
    let mut best: Option<Verdict> = None;
    let mut best_chunk: &[Claim] = &[];
    // only the ranked chunks; the cap holds WITHIN the sweep too
    // (before the cap was only between claims: one classification
    // could pass it)
    let all: Vec<&[Claim]> = existing.chunks(CLASSIFY_CHUNK).collect();
    for ci in rank_chunks(existing, &new.text) {
        if *llm_calls >= max_calls {
            break;
        }
        let chunk = all[ci];
        let chunk_tag = chunk.first().map(|c| c.id.as_str()).unwrap_or("?");
        let rid = format!("s{sleep_ts}-c{ci}-{chunk_tag}");
        // 5.3: the same chunk/claim pair re-classified (a sleep
        // interrupted by caps resumes in the next run): the hash is
        // of the FULL input of the call; 3 repetitions in a window of
        // 5 -> stop re-classifying (the verdict falls to 'new':
        // safe, no link by guess) + trace in the error log
        let chunk_sig: String = chunk
            .iter()
            .map(|c| format!("{}|{}", c.id, c.text))
            .collect::<Vec<_>>()
            .join("\n");
        let sig = call_signature("classify", &new.text, &chunk_sig);
        if upstream.doom().record(&sig) {
            eprintln!(
                "classify {rid}: doom-loop (same chunk re-classified \
3x in 5) - stop; the verdict falls to 'new'"
            );
            doom_error_log(err_log, &sig, "classify");
            return Ok(Verdict {
                action: "new".to_string(),
                ref_id: None,
                reason: "doom-loop: mesmo chunk re-classificado (5.3)".to_string(),
                conflict: false,
            });
        }
        // 5.4: minimum pace between calls
        pace.wait();
        **llm_calls += 1;
        let ctx = ClassifyCtx { gates, secrets, upstream, log_path };
        let v = classify_one(&ctx, chunk, &new.text, new_source, &rid)?;
        if v.action != "new" {
            let better = !matches!(&best, Some(b) if rank(&b.action) <= rank(&v.action));
            if better {
                best = Some(v);
                best_chunk = chunk;
            }
        }
    }
    let v = best.unwrap_or_default();
    sanity(&mut SanityParams {
        g, upstream, gates, secrets,
        chunk: best_chunk, new, v: &v,
        llm_calls, log_path,
    })
}

/// 3.2: sanity checks on the 8B verdict (zero LLM, only the strict
/// re-ask spends one call). The classifier is the weak link in the
/// chain: these rules stop it from doing what it cannot.
/// The sanity check's parameters (5.40c: the struct replaces the 8 args)
struct SanityParams<'a> {
    g: &'a Graph,
    upstream: &'a Upstream,
    gates: &'a Gates,
    secrets: &'a SecretStore,
    chunk: &'a [Claim],
    new: &'a Extracted,
    v: &'a Verdict,
    llm_calls: &'a mut u64,
    log_path: &'a Path,
}

fn sanity(p: &mut SanityParams) -> Result<Verdict> {
    let SanityParams {
        g, upstream, gates, secrets, chunk, new, v, llm_calls, log_path,
    } = p;
    let mut out = v.clone();
    if out.action == "new" {
        return Ok(out);
    }
    // ref_id must point to a real claim (the writer validates:
    // the 8B only picks from enumerated ids, but it can invent one)
    let Some(target) = out
        .ref_id
        .clone()
        .and_then(|r| g.claim(&r).ok().flatten())
    else {
        eprintln!("sanity: ref_id invented ({:?}) — verdict falls to new", v.ref_id);
        return Ok(Verdict {
            action: "new".to_string(),
            ref_id: None,
            reason: "ref_id inexistente (sanity)".to_string(),
            conflict: false,
        });
    };
    let linked = matches!(
        out.action.as_str(),
        "duplicate" | "supersedes" | "supports" | "contradicts" | "related"
    );
    if linked {
        // secrets are NEVER compared by text: a secret's text is
        // metadata ("Password da Netflix") and is IDENTICAL by
        // design — the link comes from the domain/service, not the text
        if new.kind == "secret" || target.kind == "secret" {
            let same_domain = norm_pt(&new.domain) == norm_pt(&target.domain);
            let new_svc = new
                .attributes
                .get("servico")
                .and_then(|s| s.as_str())
                .map(|s| s.to_string());
            let tgt_svc: Option<String> = serde_json::from_str::<serde_json::Value>(&target.attrs)
                .ok()
                .and_then(|a| a.get("servico").and_then(|s| s.as_str()).map(|s| s.to_string()));
            let same_service = match (new_svc, tgt_svc) {
                (Some(a), Some(b)) => norm_pt(&a) == norm_pt(&b),
                _ => false,
            };
            if !same_domain && !same_service {
                eprintln!("sanity: secret with no common domain/service — falls to new");
                out.action = "new".to_string();
                out.ref_id = None;
                out.reason = "segredo sem dominio/servico comum (sanity)".to_string();
                return Ok(out);
            }
        } else {
            // minimum term overlap with the candidate: a verdict
            // without shared words is not a link, it is a guess.
            // related asks for 1 (and the topic name); the state
            // actions ask for 2
            let need = if out.action == "related" { 1 } else { 2 };
            let nt: HashSet<String> = tokenize(&new.text).into_iter().collect();
            let tt: HashSet<String> = tokenize(&target.text).into_iter().collect();
            let shared = nt.intersection(&tt).count();
            if shared < need {
                eprintln!(
                    "sanity: {} with no minimum overlap with {} (0<{}) — falls to new",
                    out.action, target.id, need
                );
                out.action = "new".to_string();
                out.ref_id = None;
                out.reason = "sem sobreposicao minima (sanity)".to_string();
                return Ok(out);
            }
        }
        // cannot SUPERSEDE one with a newer event_time: the new fact
        // is OLDER than the existing one, it does not replace it
        if out.action == "supersedes" {
            let new_et = new
                .event_time
                .as_deref()
                .and_then(parse_date)
                .unwrap_or(0);
            if new_et > 0 && target.event_time > 0 && target.event_time > new_et {
                eprintln!(
                    "sanity: supersedes of an older fact ({} > {}) — falls to new",
                    target.event_time, new_et
                );
                out.action = "new".to_string();
                out.ref_id = None;
                out.reason = "nao pode supersedes um facto mais recente (sanity)".to_string();
                return Ok(out);
            }
        }
        // cannot SUPPORTS (nor consolidate) a false: negative memory
        // is not reinforced; the link stays (related), without a bump
        if (out.action == "supports" || out.action == "duplicate") && target.status == "false" {
            eprintln!(
                "sanity: {} on a false claim ({}) — becomes related",
                out.action, target.id
            );
            out.action = "related".to_string();
            out.reason = format!("{} rebaixado por sanity (alvo false)", out.reason);
        }
    }
    // low confidence: link with an empty/short reason -> re-ask
    // ONCE with a different strict prompt. Disagreement ->
    // disputed, no guessing (3.2).
    if out.action != "new" && out.ref_id.is_some() && out.reason.trim().len() < 4 {
        **llm_calls += 1;
        let ctx = ClassifyCtx { gates, secrets, upstream, log_path };
        let strict = match classify_one_strict(&ctx, chunk, &new.text, v, "reask") {
            Ok(s) => s,
            Err(e) => {
                // the re-ask failed (LLM): keep the original verdict
                // — best-effort, sleep does not block
                eprintln!("sanity: strict re-ask failed (original kept): {e}");
                return Ok(out);
            }
        };
        if strict.action == out.action && strict.ref_id == out.ref_id {
            out.reason = format!("{} (confirmado no re-ask)", out.reason);
        } else if strict.action == "new" {
            // the classifier gave up on the link: respect it
            eprintln!("sanity: re-ask undid the link ({} -> new)", out.action);
            out = Verdict {
                action: "new".to_string(),
                ref_id: None,
                reason: "desfeita no re-ask estrito (sanity)".to_string(),
                conflict: false,
            };
        } else {
            // disagreement between the two readings: no guessing —
            // the claim is born "disputed" linked, with the
            // RELATED_TO edge
            eprintln!(
                "sanity: classifier disagreement ({} vs {}) — disputed",
                out.action, strict.action
            );
            out.action = "related".to_string();
            out.conflict = true;
            out.reason = format!(
                "desacordo do classificador: {} vs {}",
                out.action, strict.action
            );
        }
    }
    Ok(out)
}

fn rank(action: &str) -> u8 {
    match action {
        "contradicts" => 0,
        "supersedes" => 1,
        "duplicate" => 2,
        "supports" => 3,
        _ => 4,
    }
}

/// 5.60: the classification's shared context (5.60's log_path pushed
/// classify_one past clippy's 7-argument cap; the struct groups the
/// call's dependencies, the same pattern as ApplyParams in 5.40c)
struct ClassifyCtx<'a> {
    gates: &'a Gates,
    secrets: &'a SecretStore,
    upstream: &'a Upstream,
    log_path: &'a Path,
}

fn classify_one(
    ctx: &ClassifyCtx,
    existing: &[Claim],
    new_text: &str,
    new_source: &str,
    rid: &str,
) -> Result<Verdict> {
    let mut list = String::new();
    for c in existing {
        list.push_str(&format!(
            "[{}] [{}] [{:.2}] [dominio: {}] [tipo: {}] {}\n",
            c.id, c.status, c.score, c.domain, c.kind, c.text
        ));
    }
    let system = "You are a claim classifier of a personal memory system. Only link claims that really talk about the same fact or the same entity/theme. When in doubt, choose \"new\".";
    let body = format!(
        "Novo facto (fonte: {new_source}): {new_text}\n\
\n\
Existing claims (id | status | score | domain | kind | text):\n\
{list}\n\
Decide ONE action for the new fact:\n\
- \"new\": none of the existing is equivalent nor related\n\
- \"duplicate\": repeats the fact of an existing one (same information, \
same words or not) - hence the ref_id\n\
- \"supports\": confirms or reinforces an existing one (hence the \
ref_id)\n\
- \"contradicts\": contradicts an existing one (hence the ref_id)\n\
- \"related\": it is a DIFFERENT fact but clearly about the same \
entity/theme of an existing one (ex.: the payment card of an already \
registered service, or another fact about the same person) - hence the \
ref_id; creates a link, does not reinforce\n\
- \"supersedes\": the new fact REPLACES or UPDATES an existing one \
(because the value/state changed: new password, new price, changed job, \
no longer pays the service) - hence the ref_id; the existing one is \
marked as the old version (superseded); it is NOT a contradiction: the \
old one was true, it just became outdated\n\
- NOTE: if the new fact talks about a credential (password, pin, key, \
card) and there is already an existing [tipo: secret] of the same \
service, the new value REPLACES the old one: supersedes, NEVER duplicate \
(the text may be equal, but the value changed)\n\
Examples:\n\
- new \"A password da Netflix agora e X\" + existing \"Password da \
Netflix\" => {{\"action\": \"supersedes\", \"ref_id\": \"cX\", \
\"reason\": \"password mudou\"}}\n\
- new \"O custo mensal da Netflix e 15,99 EUR\" + existing \"Custo \
mensal de 13,99 EUR\" => {{\"action\": \"supersedes\", \"ref_id\": \
\"cX\", \"reason\": \"preco novo substitui o antigo\"}}\n\
- new \"O user trabalha na Acme\" + existing \"O usuário trabalha na \
Acme.\" => {{\"action\": \"duplicate\", \"ref_id\": \"cX\", \
\"reason\": \"mesmo facto\"}}\n\
- new \"O cartao da Netflix e a Visa terminada em 4242\" + existing \
\"Password da Netflix\" => {{\"action\": \"related\", \"ref_id\": \
\"cX\", \"reason\": \"mesmo servico: Netflix\"}}\n\
- new \"O user vive no Porto\" + existing without mention => \
{{\"action\": \"new\", \"ref_id\": null, \"reason\": \"sem \
equivalente\"}}\n\
respond with ONLY a JSON object: {{\"action\": \"...\", \"ref_id\": \
\"cX\" or null, \"reason\": \"...\"}}",
    );
    parse_verdict(ctx, system, &body, rid)
}

/// 3.2: the strict re-ask — a DIFFERENT prompt (the same prompt only
/// reproduces the same brain error), without examples, with the doubt
/// explicit.
fn classify_one_strict(
    ctx: &ClassifyCtx,
    existing: &[Claim],
    new_text: &str,
    v: &Verdict,
    tag: &str,
) -> Result<Verdict> {
    let mut list = String::new();
    for c in existing {
        list.push_str(&format!(
            "[{}] [{}] [{:.2}] [dominio: {}] [tipo: {}] {}\n",
            c.id, c.status, c.score, c.domain, c.kind, c.text
        ));
    }
    let system = "You are a claims auditor. The other reading proposes: \"{action}\" for ref_id {ref}. Confirm ONLY if you are absolutely certain; otherwise answer \"new\". Respond in pt, short.";
    let system = system.replace("{action}", &v.action).replace("{ref}", v.ref_id.as_deref().unwrap_or("?"));
    let body = format!(
        "Novo facto: {new_text}\n\
\n\
Existing claims:\n\
{list}\n\
respond with ONLY a JSON object: {{\"action\": \"...\", \"ref_id\": \
\"cX\" or null, \"reason\": \"...\"}}"
    );
    parse_verdict(ctx, &system, &body, tag)
}

/// classifier call + tolerant parsing (shared by the normal verdict
/// and the strict re-ask).
fn parse_verdict(
    ctx: &ClassifyCtx,
    system: &str,
    body: &str,
    rid: &str,
) -> Result<Verdict> {
    let gates = ctx.gates;
    let secrets = ctx.secrets;
    let upstream = ctx.upstream;
    let log_path = ctx.log_path;
    // level 1 gates (v5): secret values never enter the LLM context
    // (the new fact's text can contain one)
    let system = gates::prompt_gated(gates, secrets, system)?;
    let body = gates::prompt_gated(gates, secrets, body)?;
    let v = match upstream.chat_json("classify", rid, &system, &body) {
        Ok(v) => v,
        Err(e) => {
            let msg = format!("{e}");
            if msg.contains("resposta nao e JSON valido")
                || msg.contains("sem conteudo na resposta")
            {
                // junk/empty: safe default is "new" (new claim
                // without a link) - classification is best-effort and
                // sleep cannot block on one capricious call. The
                // other chunks can still find links.
                // 5.60: to the daemon's LOG (the detached deploy has
                // no console — an eprintln here was invisible)
                crate::daemon::append_log(
                    log_path,
                    &format!(
                        "sleep {rid}: classification without a valid answer (default: new): {msg}"
                    ),
                );
                return Ok(Verdict {
                    action: "new".to_string(),
                    ref_id: None,
                    reason: "classificador sem resposta valida".to_string(),
                    conflict: false,
                });
            }
            // LLM unreachable: abort (the entries stay pending)
            return Err(e);
        }
    };
    gates::response_gated(gates, secrets, "classificador", &v.to_string());
    Ok(Verdict {
        action: v
            .get("action")
            .and_then(|a| a.as_str())
            .unwrap_or("new")
            .to_lowercase(),
        ref_id: v
            .get("ref_id")
            .and_then(|r| r.as_str())
            .map(|s2| s2.to_string()),
        reason: v
            .get("reason")
            .and_then(|r| r.as_str())
            .unwrap_or_default()
            .to_string(),
        conflict: false,
    })
}

/// The apply's parameters (5.40c: the struct replaces the 8 args)
struct ApplyParams<'a> {
    cfg: &'a Config,
    g: &'a Graph,
    v: &'a Verdict,
    claim: &'a Extracted,
    source: &'a str,
    secrets: &'a SecretStore,
    m: &'a mut Metrics,
    rep: &'a mut Report,
}

fn apply(p: &mut ApplyParams) -> Result<()> {
    let ApplyParams {
        cfg, g, v, claim, source, secrets, m, rep,
    } = p;
    let threshold = cfg.policy.verify_threshold;
    let reliability = g.source_reliability(source).unwrap_or(0.5);

    // ref_id must point to a real claim; if not, it is treated as new
    let ref_id: Option<String> = v
        .ref_id
        .clone()
        .filter(|r| g.claim(r).ok().flatten().is_some());

    // 3.2: classifier disagreement — the claim is born "disputed"
    // linked (RELATED_TO), no state guessing and no bump
    if v.conflict {
        if let Some(r) = ref_id {
            let id = g.next_claim_id()?;
            let draft = draft_of(claim, source, "disputed", reliability);
            g.create_claim(&id, &draft)?;
            if draft.kind == "secret" {
                if let Some(val) = claim.secret_value.as_deref().filter(|s| !s.trim().is_empty()) {
                    // 6.7: scoping by domain (the claim carries the
                    // domain; "geral" = global, the default)
                    secrets.store_scoped(&id, &claim.domain, val)?;
                    m.secrets += 1;
                    rep.secrets += 1;
                }
            }
            g.add_edge(&id, &r, "RELATED_TO", &v.reason)?;
            m.claims_new += 1;
            rep.created += 1;
            rep.related += 1;
            m.related += 1;
            return Ok(());
        }
        // no valid target: falls to "new" below
    }

    // Step 5: a new secret about the same fact is NEVER consolidation
    // - the new value cannot be discarded. The classifier only sees
    // the text (which is identical to the existing one's; the value
    // is invisible to it by design), so the fallback lives in code:
    // if the target is also a secret with a value, re-stage as
    // supersedes.
    if v.action == "duplicate" && claim.kind == "secret" {
        let has_val = claim
            .secret_value
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_some();
        if has_val {
            if let Some(r) = &ref_id {
                if let Ok(Some(ex)) = g.claim(r) {
                    if ex.kind == "secret" {
                        let v2 = Verdict {
                            action: "supersedes".to_string(),
                            ref_id: Some(r.clone()),
                            reason: "novo valor substitui o segredo anterior".to_string(),
                            conflict: false,
                        };
                        return apply(&mut ApplyParams {
                            cfg, g, v: &v2, claim, source, secrets, m, rep,
                        });
                    }
                }
            }
        }
    }

    // Step 4: duplicate = CONSOLIDATION. The fact already exists:
    // reinforce the existing one and do not create a new node (the
    // baby stops bloating on every re-extraction of the same fact).
    if v.action == "duplicate" {
        if let Some(r) = ref_id {
            rep.duplicates += 1;
            m.duplicates += 1;
            bump(g, &r, 0.10, threshold);
            return Ok(());
        }
        // invalid ref_id: falls to "new" below
    }

    let is_edge = matches!(
        v.action.as_str(),
        "supports" | "contradicts" | "related" | "supersedes"
    ) && ref_id.is_some();

    // creation status
    let mut status = if reliability >= threshold { "verified" } else { "doxa" };
    if is_edge && v.action == "contradicts" {
        if let Some(ex) = g.claim(ref_id.as_ref().unwrap())? {
            if ex.status == "verified" || ex.score >= threshold {
                status = "false"; // negative memory: the false is stored, not deleted
            } else {
                status = "disputed";
            }
        }
    }

    let id = g.next_claim_id()?;
    let draft = draft_of(claim, source, status, reliability);
    g.create_claim(&id, &draft)?;
    // v8: secrets - the value is encrypted and stays out of the
    // graph (and of the LLM).
    // 6.7: the scope follows the claim's domain ("geral" = global)
    if draft.kind == "secret" {
        if let Some(val) = claim.secret_value.as_deref().filter(|s| !s.trim().is_empty()) {
            secrets.store_scoped(&id, &claim.domain, val)?;
            m.secrets += 1;
            rep.secrets += 1;
        }
    }
    m.claims_new += 1;
    rep.created += 1;

    if is_edge {
        let r = ref_id.unwrap();
        // Step 3: retroactive links - a new fact about the same
        // entity/topic links to the existing one (RELATED_TO)
        let kind = match v.action.as_str() {
            "contradicts" => "CONTRADICTS",
            "related" => "RELATED_TO",
            "supersedes" => "SUPERSEDES",
            _ => "SUPPORTS",
        };
        g.add_edge(&id, &r, kind, &v.reason)?;
        match v.action.as_str() {
            "supports" => {
                rep.supports += 1;
                m.supports += 1;
                bump(g, &r, 0.05, threshold);
            }
            "related" => {
                rep.related += 1;
                m.related += 1;
            }
            "supersedes" => {
                // step 5: the old one is NOT false - it was true and
                // became outdated. It stays marked and the SUPERSEDES
                // link ties the new one to the old one.
                rep.superseded += 1;
                m.superseded += 1;
                if let Some(ex) = g.claim(&r)? {
                    if ex.status == "verified" || ex.status == "doxa" {
                        g.update_claim(&r, Some("superseded"), None)?;
                    }
                }
            }
            "contradicts" => {
                rep.contradictions += 1;
                m.contradictions += 1;
                if status == "false" {
                    m.marked_false += 1;
                    rep.marked_false += 1;
                } else if let Some(ex) = g.claim(&r)? {
                    // the existing one is no longer confirmed: it becomes disputed
                    if ex.status == "verified" {
                        g.update_claim(&r, Some("disputed"), None)?;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn draft_of(claim: &Extracted, source: &str, status: &str, reliability: f64) -> ClaimDraft {
    // v8: dynamic categorization with sensible default values
    let kind = if claim.kind.is_empty() { "fact" } else { claim.kind.as_str() };
    let domain = if claim.domain.is_empty() { "geral" } else { claim.domain.as_str() };
    let sensitivity = if claim.sensitivity.is_empty() {
        if kind == "secret" { "secret" } else { "personal" }
    } else {
        claim.sensitivity.as_str()
    };
    let attrs = if claim.attributes.is_object() && !claim.attributes.as_object().unwrap().is_empty() {
        claim.attributes.to_string()
    } else {
        "{}".to_string()
    };
    let event_time = claim
        .event_time
        .as_deref()
        .and_then(parse_date)
        .unwrap_or(0);
    ClaimDraft {
        text: claim.text.clone(),
        status: status.to_string(),
        score: reliability,
        source: source.to_string(),
        domain: domain.to_string(),
        kind: kind.to_string(),
        sensitivity: sensitivity.to_string(),
        attrs,
        event_time,
    }
}

/// Reinforcement on the existing claim; promotes to "verified" when
/// the threshold is passed.
/// 3.6: if the claim had been demoted by the decay (auto_demoted in
/// attrs), the re-assertion removes the mark — the decay is reversible.
/// 5.3: the doom loop's trace in the error log (idempotent by
/// signature: the same call aborted 10x appears only once). The words
/// here are the system's, not the user's: the 4.2 injection only
/// shows them if the user's question matches the terms — and in that
/// case "do not repeat the same call" is exactly the right message.
fn doom_error_log(err_log: &feedback::ErrorLog, sig: &str, stage: &str) {
    let e = ErrorEntry {
        key: format!("dl-{stage}-{sig}"),
        ts: now_ts(),
        question: format!("doom-loop: chamada LLM '{stage}' repetida (assinatura {sig})"),
        correction:
            "nao repetir a mesma chamada identica 3 vezes; variar o prompt \
ou o contexto antes de tentar de novo"
                .to_string(),
    };
    if let Err(e) = err_log.append(&e) {
        eprintln!("doom-loop: error log failed: {e}");
    }
}

fn bump(g: &Graph, id: &str, delta: f64, threshold: f64) {
    if let Ok(Some(ex)) = g.claim(id) {
        let ns = (ex.score + delta).min(1.0);
        let st = if ns >= threshold { "verified" } else { ex.status.as_str() };
        let _ = g.update_claim(id, Some(st), Some(ns));
        let a: serde_json::Value =
            serde_json::from_str(&ex.attrs).unwrap_or(serde_json::json!({}));
        if a.get("auto_demoted").and_then(|v| v.as_bool()).unwrap_or(false) {
            let mut a = if a.is_object() { a } else { serde_json::json!({}) };
            a.as_object_mut().unwrap().remove("auto_demoted");
            a.as_object_mut().unwrap().remove("prev_score");
            let _ = g.set_claim_attrs(id, &a.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim(id: &str, text: &str) -> Claim {
        Claim {
            id: id.to_string(),
            text: text.to_string(),
            status: "verified".to_string(),
            score: 0.5,
            source: "user".to_string(),
            created: 1,
            updated: 1,
            domain: "pessoal".to_string(),
            kind: "fact".to_string(),
            sensitivity: "personal".to_string(),
            attrs: "{}".to_string(),
            event_time: 0,
        }
    }

    // 5.16r (1): the prune keeps the NEWEST records and is
    // idempotent (a re-run on a pruned graph changes nothing)
    #[test]
    fn prune_routes_keeps_the_newest() {
        let dir = std::env::temp_dir().join(format!("sleep-routes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok();
        let g = Graph::open(&dir.join("routes.rl").to_string_lossy()).unwrap();
        let mut all = Vec::new();
        for i in 1..=(crate::graph::ROUTE_MAX + 5) {
            let c = Claim {
                id: format!("c{i:04}"),
                text: format!("pergunta {i}"),
                status: "verified".to_string(),
                score: 1.0,
                source: "daemon".to_string(),
                created: i as i64,
                updated: i as i64,
                domain: "rotas".to_string(),
                kind: crate::graph::ROUTE_KIND.to_string(),
                sensitivity: "public".to_string(),
                attrs: "{}".to_string(),
                event_time: i as i64,
            };
            g.create_claim(
                &c.id,
                &crate::graph::ClaimDraft {
                    text: c.text.clone(),
                    status: "verified".to_string(),
                    score: 1.0,
                    source: "daemon".to_string(),
                    domain: "rotas".to_string(),
                    kind: crate::graph::ROUTE_KIND.to_string(),
                    sensitivity: "public".to_string(),
                    attrs: "{}".to_string(),
                    event_time: c.event_time,
                },
            )
            .unwrap();
            all.push(c);
        }
        assert_eq!(prune_routes(&g, &all).unwrap(), 5);
        let left = g.list_claims(1000).unwrap();
        assert_eq!(left.len(), crate::graph::ROUTE_MAX);
        // the oldest five go
        assert!(!left.iter().any(|c| c.id == "c0001"));
        // the newest stays
        assert!(left
            .iter()
            .any(|c| c.id == format!("c{:04}", crate::graph::ROUTE_MAX + 5)));
        // idempotent
        assert_eq!(prune_routes(&g, &left).unwrap(), 0);
    }

    fn entry(text: &str, answer: Option<&str>, status: Option<&str>) -> RawEntry {
        RawEntry {
            ts: 1,
            source: "opencode".into(),
            text: text.to_string(),
            context: None,
            answer: answer.map(str::to_string),
            status: status.map(str::to_string),
        }
    }

    #[test]
    fn extract_base_upstream_includes_the_answer() {
        let e = entry(
            "o que decidimos no deploy?",
            Some("decidimos usar Neo4j para o grafo"),
            Some("upstream"),
        );
        assert_eq!(
            extract_base(&e),
            "Pergunta: o que decidimos no deploy?\n\
             Resposta: decidimos usar Neo4j para o grafo"
        );
    }

    #[test]
    fn extract_base_own_answer_does_not_enter() {
        // the baby's own answer (cli/api) or the 8B's in degraded
        // mode = circular: only the question goes to the extractor
        let e = entry("qual e o projeto?", Some("o projeto e o nous"), Some("ok"));
        assert_eq!(extract_base(&e), "qual e o projeto?");
        let d = entry(
            "qual e o projeto?",
            Some("o projeto e o nous"),
            Some("degraded"),
        );
        assert_eq!(extract_base(&d), "qual e o projeto?");
    }

    #[test]
    fn extract_base_upstream_no_answer_only_question() {
        // pure tool_call (no content) or empty answer: the question
        let e = entry("pergunta longa", None, Some("upstream"));
        assert_eq!(extract_base(&e), "pergunta longa");
        let e2 = entry("pergunta longa", Some("   "), Some("upstream"));
        assert_eq!(extract_base(&e2), "pergunta longa");
    }

    #[test]
    fn extract_base_unstructured_entry_only_text() {
        // direct ingest (no answer/status): the text as-is
        let e = entry("fragmento de conhecimento", None, None);
        assert_eq!(extract_base(&e), "fragmento de conhecimento");
    }

    #[test]
    fn extract_base_truncates_long_answer() {
        let long_answer = "x".repeat(EXTRACT_ANSWER_CAP + 500);
        let e = entry("pergunta", Some(&long_answer), Some("upstream"));
        let b = extract_base(&e);
        assert!(b.len() <= "Pergunta: pergunta\nResposta: ".len() + EXTRACT_ANSWER_CAP);
        assert!(!b.contains(&"x".repeat(EXTRACT_ANSWER_CAP + 1)));
        assert!(b.contains(&"x".repeat(EXTRACT_ANSWER_CAP)));
    }

    #[test]
    fn marker_junk_catches_copied_markers() {
        // measured in the first sleep with an upstream answer: the
        // 8B copied the markers into the claim's text
        assert!(is_marker_junk("Resposta: Registei a decisao sobre os commits"));
        assert!(is_marker_junk("Pergunta: qual e o projeto?"));
        assert!(is_marker_junk(
            "[Contexto do chamador: projeto 'AI - Studies' (directoria C:\\...)]"
        ));
        // clean proposition passes
        assert!(!is_marker_junk(
            "O padrao de commits passa a ser feat: X para funcionalidades"
        ));
    }

    #[test]
    fn pre_ranking_picks_the_chunk_with_overlap() {
        // 4 chunks of filler + 1 chunk that shares content terms
        // with the new claim: only it is a candidate
        let mut existing: Vec<Claim> = Vec::new();
        for i in 0..(CLASSIFY_CHUNK * 4) {
            existing.push(claim(
                &format!("f{i}"),
                &format!("texto de preenchimento numero {i} sobre futebol"),
            ));
        }
        existing.push(claim(
            "cach",
            "o fingerprint da cache inclui o template do prompt",
        ));
        let ranked = rank_chunks(
            &existing,
            "a cache de respostas usa o template do prompt no fingerprint",
        );
        assert_eq!(ranked.len(), 1, "only the overlapping slice");
        let chunk = &existing[ranked[0] * CLASSIFY_CHUNK..];
        assert!(chunk.iter().any(|c| c.id == "cach"));
    }

    #[test]
    fn pre_ranking_no_overlap_zero_calls() {
        // without >= 2 shared content terms: zero candidates (the
        // verdict falls to "new" without spending the kernel — the
        // principle of gate 10)
        let existing: Vec<Claim> = (0..CLASSIFY_CHUNK)
            .map(|i| claim(&format!("f{i}"), &format!("futebol basquete {i}")))
            .collect();
        assert!(rank_chunks(&existing, "o tempo de resposta do daemon").is_empty());
        // text without content tokens too: zero
        assert!(rank_chunks(&existing, "que e a").is_empty());
    }

    #[test]
    fn pre_ranking_limits_to_top_k_by_score() {
        // 6 chunks with overlap: only the 3 with the most terms
        let mut existing: Vec<Claim> = Vec::new();
        for chunk_i in 0..6 {
            let terms = match chunk_i {
                0 => "fingerprint template prompt cache resposta",
                1 => "fingerprint template cache",
                2 => "fingerprint prompt cache",
                3 => "fingerprint cache",
                4 => "fingerprint cache",
                _ => "cache",
            };
            for _ in 0..CLASSIFY_CHUNK {
                existing.push(claim(&format!("t{}", existing.len()), terms));
            }
        }
        let ranked = rank_chunks(
            &existing,
            "o fingerprint da cache inclui o template do prompt de resposta",
        );
        assert_eq!(ranked.len(), CLASSIFY_TOP_K);
        // the richest (5 terms) is the first
        assert_eq!(ranked[0], 0);
    }
}
