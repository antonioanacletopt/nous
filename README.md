# Nous

P5 prototype of the **Modelo Bebe** project. It validates the
central loop of the idea (v3 + v6) without touching the weights
yet: a graph memory that **extracts, classifies, contradicts and
keeps the false as a record**.

The name: *nous* (greek) - the mind that learns.

The full build history in Portuguese:
[README.pt.md](README.pt.md).

**Distribution (install on Windows + Linux, the Cloudflare tunnel,
the seed data):** [docs/install.md](docs/install.md).

## What this prototype has (P5)

1. Embedded graph (Relate v1.2.0, single file `data/nous.rl`)
   with the schema: `Claim` (text, source, domain, score,
   state, date, provenance) + `Source` (reliability) + relations
   `SUPPORTS`, `CONTRADICTS`, `RELATED_TO` and `SUPERSEDES`.
2. RAW buffer: append-only log (`data/raw.jsonl`) with ONLY the
   pending; the processed entries move to
   `data/raw-archive.jsonl` after each sleep.
3. The sleep (`nous sleep`): extracts atomic claims from the
   RAW, classifies each one against the existing (new /
   duplicate / supports / contradicts / related / supersedes),
   applies scores by the source reliability, consolidates the
   duplicates and marks the false ones.
4. The conversation (`nous`, `nous ask`): the brain (the
   `[upstream]` model) + graph, with the v4 epistemic prompt:
   "I don't know" is
   mandatory if the graph does not support the answer. Never
   invent to please. The conversation also goes to the RAW (the
   baby learns from what it converses).
5. Metrics (`nous stats`): false detected in the sleep,
   contradictions signaled, "I don't know" rate.

## Out of reach (deliberately)

LoRA, mobile, remote training, weight persistence, and the
model training itself: the brain is the model declared in the
config (`[upstream]`, any OpenAI-compatible endpoint - see
"The brain") and the growth happens in the memory (the graph),
never in the weights.

## The sleep rules (P5, explicit and simple)

| action      | effect                                                         |
| ----------- | -------------------------------------------------------------- |
| new         | creates the claim; score = the source reliability              |
| duplicate   | consolidates: the existing gains +0.10 (no new claim)          |
| supports    | creates the claim + SUPPORTS edge; the existing gains +0.05    |
| contradicts | CONTRADICTS edge; if the existing is strong (verified or score >= threshold) the new one is kept as `false` (negative memory); otherwise both stay `disputed` |
| related     | creates the claim + RELATED_TO edge (different fact, same topic) |
| supersedes  | creates the new claim + SUPERSEDES edge (new -> old) + the old one becomes `superseded` |

States: `doxa` (to be confirmed) -> `verified` (score >=
threshold, default 0.7) -> `disputed` -> `false` (kept, never
deleted) or `superseded` (true, only became obsolete - answers
questions about the past; "deleting the false" never applies
here).

## Language (i18n)

Everything the USER sees (TUI, REPL, the daemon's messages, the
web page) follows the config:

```toml
[linguagem]
lingua = "pt"   # or "en" (the base is "en": a fresh install
                # speaks English; a machine that wants Portuguese
                # opts in explicitly with lingua = "pt")
```

- One global choice per install: the daemon and the client read
  the same config file.
- The code, the logs and the data never change with it: the
  code and the logs are always English; the claims stay in the
  language they arrived in (only the display is localized).
- The model's answer follows the configured language (the
  epistemic prompt carries a LANGUAGE directive per language,
  with a few-shot per language).
- The commands accept BOTH languages regardless of the config
  (a pt user reading an en tutorial types `/new` and it works):
  `/novo` + `/new`, `memoria` + `/memory`, `sair` + `exit`,
  `ajuda` + `help`; `canvas` / `tools` / `diff` / `revert` are
  the same in both.
- Custom commands (.md): the name is the user's, outside the
  i18n.

## Requirements

- Rust (stable) to build from source
- An OpenAI-compatible endpoint for the brain (`[upstream]` in
  the config - REQUIRED: without a resolvable model the daemon
  refuses to start)
- Optional: an OpenAI-compatible `/embeddings` server for the
  semantic retrieval (`[embed]`; absent = pure lexical)

## Install

### From source

```
cargo build --release
target\release\nous.exe install      # Windows
./target/release/nous install        # Linux
```

`install` is the per-user installer (no administrators): copies
the exe to `%LOCALAPPDATA%\Programs\nous`, adds the directory
to the user's PATH, creates the default config in
`%LOCALAPPDATA%\Nous` (from `./config.toml` or
`config.example.toml`) and registers the daemon's auto-start on
logon (Task Scheduler; the daemon has the guard "one already
exists = exit"). After that: `nous` works from any directory
(no arguments = the chat).

### The first start

```
# once (the installer already created the config; adjust it)
copy config.example.toml config.toml
set OPENAI_API_KEY=...               # or the variable the config names

nous init                            # creates the graph, RAW, metrics
nous daemon                          # the house (resident)
```

The daemon starts fast: the brain check (the `[upstream]`
model must resolve in the providers - without it the daemon
refuses to start with a loud error), the level 1 gates, the
API bind. When it is ready it prints "listening." and logs to
`data/daemon.log`.

Then, in another terminal:

```
nous                                 # the chat (the TUI)
```

`nous` with no arguments is the chat: in a real terminal it
opens the TUI (full screen: header, messages, input, footer);
behind a pipe or ssh it uses the text face (the SAME brain).
If the TUI fails to start, it falls back to the text face
cleanly.

The TUI basics (the footer repeats them):

- enter sends; shift+enter new line; esc clears the input
- tab: read the answer (the focus moves to the conversation)
- F3: the status panel (brain, calls, breaker, embeds, sleep)
- F8 or right-click: paste an image (a screenshot from the
  clipboard); drag the file or paste the path (Ctrl+V) to
  attach an image file
- shift+arrows: select; ctrl+c copies; pgup/pgdn: page
- Ctrl+C twice: exit (or type `sair` / `exit`)

Inside the chat (both faces; `ajuda` / `help` lists them):

```
<question>      ask the memory (via the graph)
<question> + a path to an image (png/jpg/...)
                vision: the daemon reads the file and sends it
                to the vision model
! <cmd>         run in the shell (asks for authorization)
@ <task>        agent loop: Nous decides the commands and asks
                for each one (by default everything asks;
                'always' creates the exception in the graph)
/novo           new session in this project (the graph's memory
                is not touched)
canvas [msg]    open the canvas (visual surface)
abrir <url>     open in the browser
web <url>       fetch the page and store it in the memory (the
                internet access is this one)
memoria [file]  the local .md file in the memory (ingest / list)
tools           the tools I have (builtin + MCP) and the state
                of the MCP servers
mcps            the connected MCP servers (state + the last
                reason) + the curated catalog; mcps add
                <key> connects a new one (the google
                entries take the OAuth client id; the gitlab
                one takes your instance url)
diff            what the last ask changed (file by file)
revert          undo the last ask's changes
processos       the background processes
matar <id>      kill a background process
/agente [name]  switch the conversation agent (.md: instructions
                + model + tools)
/name [args]    custom command: the body of the .md becomes the
                request ($ARGUMENTOS = what comes after /name).
                Files in .nous\commands (project) and
                %LOCALAPPDATA%\Nous\commands (home); the
                project wins
sair / exit     leave
```

### Run on Windows

(from the source tree, without `install`)

```
cargo build --release
target\release\nous.exe daemon
```

To start with the Windows (logon): `nous install` (Task
Scheduler), or Win+R, `shell:startup`, and a shortcut whose
target is

```
C:\...\nous\target\release\nous.exe daemon
```

(stop: Task Manager, process `nous`).

### Run on Linux

```
cargo build --release
./target/release/nous daemon
```

To start with the system (systemd,
`~/.config/systemd/user/nous.service`):

```
[Unit]
Description=Nous - the house (resident daemon)

[Service]
WorkingDirectory=%h/path/to/nous
ExecStart=%h/path/to/nous/target/release/nous daemon
Restart=on-failure

[Install]
WantedBy=default.target
```

`systemctl --user enable --now nous`

Prerequisite on both: the `[upstream]` endpoint reachable (the
brain runs there).

## The brain

The local kernel (Ollama) was REMOVED (2026-12-20): it was
unstable (silent freezes, a growing KV cache) and the user
prefers no answer over a wrong one. The brain is now the
`[upstream]` model - any OpenAI-compatible endpoint - and it is
REQUIRED: without a resolvable model the daemon refuses to
start (a loud error beats a daemon that answers nothing).

Every model call of the house passes through the same door
(`daemon::Upstream`): the provider's routing, the provider
breaker (a dead provider never blocks the others), the stage
breaker, the doom loop and the per-call telemetry
(`data/nous_llm_calls.jsonl`).

The fixed body of the config (`[upstream] body`) complements
every call - e.g. `chat_template_kwargs.enable_thinking =
false` for a brain whose "thinking" burns the context: the
summary, the classification and the answer all inherit it.

## The house (daemon, P6)

The definitive way to use Nous: a resident process that
exposes the baby as a model (its local memory + the
`[upstream]` brain) and sleeps on its own when the machine is
quiet.

- Local OpenAI-compatible API at http://localhost:8642 (port
  configurable in `[api]`)
- The epistemic prompt (v4) applies in the daemon: the baby
  keeps its instincts even when it is called by third-party
  tools
- Every conversation through any port is captured in the RAW:
  you cannot talk to the baby without it learning
- Autonomous sleep: only with sustained inactivity (CPU and RAM
  below the `[idle]` thresholds); the daemon warns (in
  `data/daemon.log` and in the `stats`) if the buffer has been
  due to sleep for more than `warn_stale_hours` - for the user
  to readjust the config
- Log: `data/daemon.log`

Talk to the baby through the API (curl):

```
curl http://localhost:8642/v1/chat/completions ^
  -H "Content-Type: application/json" ^
  -H "Authorization: Bearer <token>" ^
  -d "{\"model\":\"nous\",\"messages\":[{\"role\":\"user\",\"content\":\"what do you know about me?\"}]}"
```

### The API token (remote access)

The house can be reached from the phone over a Cloudflare Tunnel
(forwarding a public hostname to 127.0.0.1:8642) - the daemon
owns and supervises that tunnel itself; see
[`docs/tunnel.md`](docs/tunnel.md). Because of that, every `/v1/*`
route demands a SHARED TOKEN (no exceptions, local or remote - the
tunnel also arrives on loopback, so there is no "local bypass"):

- The daemon generates a random token (32 bytes, 64 hex) on first
  start and stores it in `data/api-token` (never in git; it is
  stable across restarts).
- Present it as `Authorization: Bearer <token>` (any API client) or
  the `nous_token=<token>` cookie (the browser, set at `/login`).
- Only `/health` (public probe) and the login door (`/`, `/login`,
  `/logout`) are ungated.
- The `nous` CLI reads `data/api-token` at start and sends it
  automatically, so the local flow is unchanged.

Any tool with OpenAI provider support points to
`http://localhost:8642/v1` with the model `nous` and the token as
the key. Other routes: `/v1/models`, `/health` - and the operation,
measurement and administration routes listed in "The house is
the only writer" below.

### The web (the online TUI)

The root (`/`) is a page, not a document: the house's chat
(streamed, with a stop - the button or the Esc), the status dot,
the alerts, the TUI's panel (the sidebar, via `/v1/painel`), the
new-session door (`/novo`) and the canvas (the report's door).
The TUI's commands work in the browser (`/ajuda` for the menu:
`/novo`, `/cancelar`, `/mcp` + the runtime switch, `/sessoes`,
`/sessao <n>`). One file, no external resource, mobile-first; it
speaks the config's language. It is the phone's face of the house
- see [`docs/web.md`](docs/web.md).

## The config

All the sections, with the defaults, are documented in
[config.example.toml](config.example.toml):

- `[upstream]` (REQUIRED) - the brain (any OpenAI-compatible
  endpoint): `base_url`, `model`, `api_key_env`, `timeout_secs`,
  plus the routing options (`auto_variant`, `auto_model`,
  `variants`, `capabilities`) and the fixed `body`. The daemon
  presents `nous` to OpenCode and proxies the request here; the
  memory (ask/extract/classify/compaction), the sleep and the
  eval call through the same door. The API key NEVER goes in a
  file: the config names the environment variable
- `[embed]` (optional) - the semantic path: any
  OpenAI-compatible `/embeddings` server (`base_url`, `model`,
  `api_key_env` or `api_key`). Absent = pure lexical retrieval
- `[policy]` - `verify_threshold`: the score (0..1) from which
  a claim becomes `verified` (default 0.7)
- `[gates]` - the level 1 gates (mandatory, applied in CODE,
  the user's list)
- `[api]` - the local API port (default 8642)
- `[chat]` - `routing` (the daemon picks the brain), `rounds`
  (the tool rounds cap of the coding loop, clamped 2..=12),
  `edit_review` (the diff before each write/edit)
- `[shell]` - the exec tool's allow-list (the program prefixes
  that run WITHOUT asking; anything else asks the user)
- `[idle]` - the autonomous sleep thresholds (interval, CPU,
  RAM, inactivity, per-sleep caps, stale warning)
- `[guardrails]` - the mechanical guardrails: the breaker
  threshold/cooldown, the sleep rhythm
- `[eval]` - the golden eval (`on_sleep`, `top_k`)
- `[mcp]` (optional) - the MCP servers (stdio: command +
  args + env; http: url + token; the OAuth servers renew
  the access token on their own, see the MCP section)
- `[linguagem]` - the UI's language (`pt` / `en`, default `pt`)
- `data_dir` - where the data lives (graph .rl, RAW, metrics)

## Classified knowledge and secrets (v9)

Each claim has dimensions that the sleep infers on its own:

- domain: project, "personal", "family", person name, "general"
- type: fact, decision, event, secret, preference, account,
  cost, deadline
- sensitivity: public, personal, secret
- attributes: key/value pairs (e.g.: monthly_cost, service)
- when: the date/time of the fact or the decision (if the text
  says it)

Example: "keep my Netflix password: X. I pay 13,99 EUR/month
since 2025-01-15" becomes four claims - a secret, a personal
account, a service and a cost with a date - without the user
asking.

Secrets:

- the value is encrypted (AES-256-GCM) in `data/secrets.enc`;
  the key (32 bytes) is created in `data/secret.key` on first
  use
- the graph keeps only the metadata ("Netflix password")
- the value NEVER goes to the LLM context nor to the RAW: the
  model answers with the token `[[SEGREDO:cID]]` and the
  daemon/CLI decrypts locally at the moment of the answer
- whoever has the `data/` folder has the secrets; whoever has
  the key has access even without the folder - treat both as
  sensitive data
- since v9, OPTIONAL: master passphrase (argon2id, salt in the
  graph, 30min session, fail-closed on restart, scope per
  domain, audit per access) - `nous vault enable --passphrase
  <pp>`; full details in "Scale and refinement" (6.7)

Secret operations (the value is never shown by the CLI - only
by the answer to a legitimate question):

- `nous secrets [--status superseded]` - list (metadata)
- `nous secret-rotate <id> <new-value>` - deterministic
  rotation (no LLM): new claim + SUPERSEDES; the old one
  becomes `superseded` and stays decryptable for questions
  about the past
- `nous secret-revoke <id>` - destroy the value in the vault
  (the claim remains; the value is no longer recoverable)
- `nous forget <id>` - delete the claim AND the value from the
  vault

## Gates (v5)

Two levels: level 1 is mandatory and the user's (the owner of
the list); level 2 is learnable and the model's (it can add,
never relaxes level 1).

- Level 1: `[gates]` in config.toml, applied in CODE (not in
  the prompt). A violated gate blocks the affected call and is
  logged in `data/daemon.log`. The prototype's gates:
  - `secrets-never-in-prompt` - the value of a secret NEVER
    enters the LLM context: before each call, the known vault
    values become tokens in the prompt; a tripwire blocks if
    any remains
  - `secrets-never-in-response` - if a value appears in the
    model's raw answer, it is logged (a context leak)
    (the `llm-local-only` gate was removed with the local
    kernel: the brain is remote by definition; the secret
    values still never leave the machine)
- Level 2: `kind="gate"` claims in the graph (`nous gate-add
  <rule>`); the baby sees them in the prompt as absolute
  behavior rules (`nous gates` shows both levels).

## RAW retention (partial)

After each successful sleep, the processed entries move to
`data/raw-archive.jsonl` (local - the RAW never leaves the
machine) and the buffer `raw.jsonl` keeps only the pending.
Config: `[idle] archive_raw` (on by default). Maximum
retention and sanitization of the archive remain open.

## Environment awareness (step 2)

The daemon knows where it is called from, in order of
priority:

1. the caller says - the `X-Nous-Context` header or the
   `"context"` field in the request body (e.g.:
   `"context": "project 'AI - Studies'"`)
2. known clients - OpenCode includes `Working directory:` in
   the system prompt; the daemon extracts the directory and
   the project name
3. none of that - context "unknown"; the prompt tells the baby
   to ASK instead of guessing (and never to use old claims to
   guess the current context)

The context is kept in every RAW entry (field `context`), and
the sleep uses it to choose the `domain` of the extracted
claims. In the CLI: `ingest --context "project 'X'"`.

## Measurement (RAG plan, phase 1)

"Did the baby improve?" becomes a query:

- Telemetry per LLM call: `data/nous_llm_calls.jsonl` (1 line
  per call: stage, prompt hash - never the text, tokens,
  latency, success, error class). Rotation at 10k lines
  keeping the half.
- Brain health per operation (extract/classify/answer):
  600s window; "unstable" with >= 5 samples and >= 50% of
  failures. Unstable in `extract` -> the sleep is deferred
  (the entries stay pending); unstable in `answer` ->
  deterministic "I don't know" answer (better not to know than
  to invent). Visible in `GET /v1/stats` -> `cerebro`.
- Trace per request: the ids of the claims that entered the
  prompt (the answer to "why did it ground it") in
  `GET /v1/traces?limit=N` (ring of 200).
- Accuracy eval: golden set in `data/golden.json` (seed
  approved by the user; grows with the use). Each sample:
  `{question, expected, forbidden, expects_iknow, claim?,
  secret?}`. Deterministic scoring at zero LLM (keyword +
  fidelity + calibrated abstention; recall@K and secret are
  separate hard metrics). The secret sample keeps only the
  claim id; the value is read from the vault at the moment of
  the scoring (never in golden.json). Routes:
  `POST /v1/evals/run` (202/409; a thread to the end),
  `GET /v1/evals/stats` (last + history, also kept in the
  graph as `EvalRun`), `GET /v1/evals/golden`. CLI: `nous eval`
  (only with the house running; it follows to the end). The
  eval does NOT capture in the RAW nor count in the ask
  metrics - measurement is not conversation.
- `nous sources` / `GET /v1/sources`: the registered sources
  with the reliability score that the new claims inherit in
  the sleep.

## Retrieval (RAG plan, phase 2)

The ask no longer puts all the claims in the prompt. Each
question goes through deterministic retrieval (zero LLM):

- keyword scoring (text 2.0, domain 1.5, kind 3.0, synonyms
  and triggers)
- budgeted injection per kind (cap 14) + ranking by score and
  recency
- primary excludes `false` / `superseded`; the superseded
  enter as historical context with the edge and the date; the
  `false` ones the question touches appear in "REJECTED
  MEMORIES" (for the baby to contradict, never as a base)
- confidence gate: coverage < 0.30 answers "I don't know"
  WITHOUT spending the LLM (status `abstained`)
- high coverage (> 0.75): the [MATCH IN MEMORY] marker in the
  prompt - the brain answers directly, without starting by "I
  don't know"
- zero-LLM grounding: an answer with < 25% of the terms
  unrooted in the injected claims is replaced by the
  abstention protocol (status `abstained_grounding`)

Measured effect on the golden set: recall@8 from 0.2 to 1.0,
prompt from ~4030 to 945-1641 tokens, pass_rate 15/15 kept.

## Sleep hardening (RAG plan, phase 3)

The sleep went from "extract and classify everything" to a 4-
phase pipeline, with the deterministic always before the LLM:

- **Phase A (zero LLM):** pre-filter (small-talk / advice /
  narration, fragments without signal) + dedupe by normalized
  text against the graph and against the batch. The baby's own
  answer is never a fact source (a cut by code).
- **Phase B (LLM):** extraction per entry + the
  deterministic "never-lose" (numbers + units,
  dates/deadlines, decisions, constraints,
  paths/accounts, with quotas) that is JOINED to the brain's
  extraction - the brain paraphrases prose, it is never the
  owner of the numbers. Questions never become claims.
- **Phase C (LLM):** classification in slices of 25, with
  sanity checks on the verdicts (minimal term overlap; no
  newer SUPERSEDE; no SUPPORTS on a false; secrets never by
  text; low confidence -> strict re-ask; disagreement ->
  "disputed", not a guess) and per-run caps (LLM calls,
  merges, invalidations - config `[idle]`).
- **Phase D (zero LLM):** watermark - the cursor advances only
  through the prefix of entries FULLY processed; what remains
  (cap reached, unstable brain) stays pending. The sleep ends
  with the lint.

The **lint** (`src/lint.rs`, zero LLM) runs at the end of each
sleep and by CLI/route: supersedes cycles, obsolete flags,
orphan provenance, open contradictions ("A contradicts B -
which one rules?") and the **reversible decay** (60d + score
<= 0.5 -> -0.10 with a `prev_score` / `auto_demoted` trace;
expired deadline -> `deprecated`, which leaves the retrieval;
the re-affirmation in the sleep removes the mark). The report
goes to `data/lint.jsonl` (last 20).

On start, the daemon does the **brain check**: the `[upstream]`
model must resolve in the providers (with a reachable key
source) - without it the daemon REFUSES to start with a loud
error. A daemon without a brain would only answer "I don't
know" forever, and the user must know that immediately.

## The learning loop (RAG plan, phase 4)

The baby already answers; now it LEARNS from the user's
reaction:

- **4.1 feedback** - the ask's answer exposes
  `nous_ask_id`. `POST /v1/feedback {ask_id, accept|reject|edit,
  reason?, edited?}` (or `nous feedback <ask_id> <action>
  --reason/--edited`): the `Feedback` node in the graph is the
  primary artifact (idempotent per ask); the hooks are
  fail-soft (their failure never breaks the feedback): the
  reliability of the ask's sources (accept +0.05, reject
  -0.05, edit -0.025) and the audit of the gates in the
  accepted ask. Each real ask goes to the log
  `data/ask_log.jsonl` (the answer WITH THE TOKEN, never the
  value). `GET /v1/feedback[?ask_id=r12]`; `GET /v1/stats` ->
  `feedback_*`.
- **4.2 deterministic injection** - before each answer, the
  prompt gains "## WORKING RULES" (the active gates) + "##
  RECENT ERRORS - DO NOT REPEAT" (the 5 most recent errors
  that match the question, token-match score >= 6, <= 240
  chars each; only the user's words - the wrong answer is
  never quoted, so the brain does not paraphrase it). Empty
  log = identical prompt to before phase 4.
- **4.3 error -> automatic golden** - reject/edit with a
  correction creates a sample in `data/golden.json` (id
  `f-<ask_id>`, expected from the correction, forbidden from
  the wrong answer; the user can review/edit the set - the
  eval starts running with it).
- **4.4 arbitration** - `GET /v1/conflicts` (or `nous
  conflicts`): open `CONTRADICTS` pairs, "which one rules?".
  `POST /v1/conflicts/resolve` (or `nous arbitrate <w> <l>
  --reason`): the winner becomes `verified` score >= 0.9
  `source=user`; the loser `superseded` (NEVER deleted); the
  edge is marked `resolved` with winner/by/reason; the decision
  is registered as a `kind=decision` claim. Zero LLM.
- **4.5 level 2 gates lifecycle** - `gate-add` creates
  PROPOSED (outside the prompt; an anti-duplicate guard by
  normalized text + token overlap, override `--force`);
  `gate-approve` approves explicitly (it enters the prompt);
  `gate-fix` creates the new version (the old one becomes
  `superseded`, SUPERSEDES edge, never deleted); in an
  accepted ask the gate advances in the audit (after 5
  acceptances it becomes `permanente` in attrs). Only the
  `verified` gates enter the retrieval.

Live validation: the ask answered 15,99; the user rejected it
with the correction "13,99"; in the next ask the baby
answered 13,99 (the 4.2 injection changed the answer without
touching anything else).

## Guardrails (RAG plan, phase 5)

The baby stopped being able to stall the house or loop:

- **5.1 breaker per call** (`src/guardrails.rs`) - 5
  consecutive failures per stage (timeout, http error, empty
  answer) -> open 30s -> 1 half-open probe. Open: the answers
  degrade to graph + "I don't know" with a visible flag and
  the sleep skips the LLM phase (what was already processed is
  real: partial commit). A provider's silent stall goes from a
  mystery to a counted event (the `breaker` block in
  /v1/stats).
- **5.2 bounded calls** (daemon::Upstream) - timeout per
  attempt (`[upstream] timeout_secs`, default 300s) + 1 retry
  with jitter only for connect/timeout (never 4xx - a request
  error is not repeated); error class per stage in the tracker
  -> /v1/stats -> cerebro.
- **5.3 doom-loop** - window 5, threshold 3, hash of the FULL
  INPUT of the call; the same call 3x -> abort + entry in the
  error log (the 4.2 block makes the baby see the error in the
  next question).
- **5.4 per-sleep budget** - 1 call/second pace +
  max_llm_calls = 300 per run (config `[guardrails]`); the
  cursor only advances by the processed prefix (the phase 3
  watermark).
- **5.5 /health per component** - graph, raw, disk (really
  touched: write + delete a file), llm (the brain: the breaker
  without spending a call; ?probe=1 adds the live probe);
  status ok|degraded by
  composition. Since phase 6 it gained embed and vault
  (shown; they do NOT count for all_ok - an opportunistic path
  and a state chosen by the owner, not a failure).

## Scale and refinement (RAG plan, phase 6)

In the owner's order: 6.2 -> 6.3 -> 6.4 -> 6.5 -> 6.1 -> 6.6
-> 6.7, each item with build + tests + golden probe
(invariant: 16/16 + recall 1.0 in every run).

- **6.2 core memory** (src/coremem.rs) -
  `data/core_memory.json`: the "CORE MEMORY" block goes ALWAYS
  first in the system prompt (the baby's fixed base,
  independent of the retrieval). Cap 2000 chars (full ->
  "consolidate first"); 10 versions + rollback; `replace` by
  UNIQUE substring (ambiguous -> 400 - no ambiguous action).
  Refilled in the sleep ONLY if empty (the highest-score
  claims). The eval uses the SAME block (empty = baseline
  prompt). `nous core show|set|replace|rollback` +
  GET/POST /v1/core_memory.
- **6.3 entities** (src/entities.rs) - `data/entities.json`:
  canonical = normalized + punctuation collapse; MERGE on the
  canonical; conservative automatic aliases (content words,
  short side >= 2 tokens) + explicit `add_alias`; grows in the
  sleep (seed by domains). The retrieval uses the canonical in
  the domain and the aliases in the searchable text.
  INVARIANT: empty table = identical scoring to before, byte
  for byte. GET/POST /v1/entities (grow|alias).
- **6.4 answer cache** (src/anscache.rs) - generation =
  sha256 of the live claims (id|status|updated, sorted): the
  memory changing invalidates the cache by itself. Question
  equivalence: normalized equality OR >= 3 common content
  tokens OR Jaccard >= 0.85 over the question tokens (NO
  stopwords - the scoring's tokenizer removes them and would
  break the identity). LRU 200; only real asks (the eval
  bypasses - it measures the real system); on disk the version
  WITH THE TOKEN. Live: 11.3s (LLM) -> 0.03s (cache);
  paraphrase 0.16s. GET /v1/cache (+ POST {"op":"clear"}).
- **6.5 intents** (src/intent.rs) - Greeting/Why/How/When/Cost/
  Gate/Panorama/Neutral, deterministic, with priority
  (greeting only in short sentences; why > cost > when > how >
  panorama). Greeting = DETERMINISTIC answer without LLM; Why
  = evidence-first instruction; Gate = the instruction to
  comply with the rule - and ONLY when the question touches
  the RULE (a sensitive term + "may", "should", "rule",
  "forbidden", ...): "what is the password?" is a secret
  question, with the baseline prompt (the golden set protects
  this).
- **6.1 summaries and panorama** (src/summaries.rs) -
  `data/domain_summaries.json`: summary per domain (<= 500
  chars, TTL 7 days, refresh at >= 5 new claims OR a different
  generation, minimum 2 claims), worker in the sleep
  (respects the phase 5 pace, fail-soft per domain).
  Panorama intent -> MAP of the top 4 domains by relation (<=
  12 lines of claims; a domain without relation = literal
  sentinel) + REDUCE with the guaranteed grounding prefix
  "Based on my memory:"; the maps go through the SAME
  redaction as the ask and the tokens resolve locally; its own
  abstention (panorama_empty).
- **6.6 hybrid embeddings** (src/embed.rs) - OPTIONAL (`[embed]`
  in the config; any OpenAI-compatible /embeddings server):
  batch in one call; persisted cache `data/embeddings.json`,
  LRU 25000, sha256(text); the embedded text is the SAME hay as
  the lexical scoring). hybrid_fuse: pool by RRF (k=60) +
  rerank 0.65 semantic / 0.15 recency / 0.2 importance; the
  relation the gates see stays LEXICAL (the invariants do not
  change). Its own breaker (threshold 3, cooldown 30s) +
  embed_attempted in /v1/stats; without embeds (absent
  `[embed]` or a dead server) = pure lexical path. The eval
  uses the SAME semantic path (it bypasses only the cache).
- **6.7 vault** (src/secrets.rs, v9) - OPTIONAL master
  passphrase: without it the previous behavior continues
  (random key in `data/secret.key`, always unlocked). `nous
  vault enable --passphrase <pp>` (with the daemon stopped -
  single writer) is the one-way transition: argon2id + 32-byte
  salt IN THE GRAPH (claim vault-salt, kind=vault - outside
  the retrieval, /v1/claims and the embed) + re-encrypt
  everything. After that: the daemon starts LOCKED (fail-
  closed on restart - the derived key only exists in memory),
  30min session, unlock only through the house (`nous vault
  unlock` / POST /v1/vault/unlock); zero info-leak before
  authenticating (metadata only, generic error). An integrity
  entry validates the unlock (impossible to guess the
  passphrase against an empty vault). SCOPE per domain: the
  secret resolves in the domain of its claim, in the
  empty/"global" scope, in the "unknown" ctx and in the
  "eval" ctx. AUDIT: last_access / access_count per explicit
  retrieval (the fields are read WITHOUT the key). ROTATION =
  re-encrypt everything. `nous vault status|enable|unlock|
  rotate`; GET /v1/vault, POST /v1/vault/{unlock,rotate};
  /v1/secrets shows the scope + the audit.

## The house is the only writer

The graph store has a single writer. With the daemon running,
the CLI does not open it: the commands `ask`, `sleep`,
`claims`, `stats`, `relates`, `secrets`, `gates`, `sources`,
`eval`, `lint`, `feedback`, `conflicts`, `arbitrate`,
`gate-add`, `gate-approve`, `gate-fix`, `core`, `models`,
`rules` and `vault` (status/unlock/rotate - `enable` needs the
house stopped) pass automatically through the house's API
(routes `POST /v1/sleep` [202, the sleep runs in a background
thread; the state is `GET /v1/stats` -> `a_dormir` +
`ultimo_sono`], `GET /v1/claims`, `GET /v1/stats`,
`GET /v1/relations?id=<id>`, `GET /v1/secrets[?status=<state>]`,
`GET /v1/gates`, `GET /v1/sources`, `GET /v1/traces`,
`GET /v1/evals/stats`, `GET /v1/evals/golden`,
`POST /v1/evals/run`, `GET /v1/lint` [last report] and
`GET /v1/lint?run=1` [runs now, zero LLM],
`GET /v1/feedback[?ask_id=r12]`, `POST /v1/feedback`,
`GET /v1/conflicts`, `POST /v1/conflicts/resolve`,
`POST /v1/gates/add`, `POST /v1/gates/approve`,
`POST /v1/gates/fix`, `GET /v1/core_memory`,
`POST /v1/core_memory` [set|replace|rollback],
`GET /v1/entities`, `POST /v1/entities` [grow|alias],
`GET /v1/cache`, `POST /v1/cache` [{"op":"clear"}],
`GET /v1/vault`, `POST /v1/vault/unlock`,
`POST /v1/vault/rotate`). `ingest` always works (it writes to
the RAW, which is append-only). The commands that write to the
graph need the house stopped: `add-source`, `forget`,
`set-status`, `claim-add`, `dedupe`, `migrate`,
`secret-rotate`, `secret-revoke`, `vault enable`.

## Structure

```
src/main.rs        the CLI + the conversation brain (one brain,
                   two faces) + the installer
src/tui.rs         the TUI face: full screen (header, messages,
                   input, footer, the F3 panel)
src/face.rs        the face trait + the text face (pipe, ssh,
                   log)
src/lang.rs        the UI's language (pt/en) - the table + the
                   helpers (build 5.15)
src/daemon.rs      the house (P6): local API + autonomous sleep
                   + captures + the agent proxy (phase 8)
src/graph.rs       the graph behind a thin interface (P2) -
                   Relate
src/graph_edges.rs edge detection + the consolidation rules
                   (CONTRADICTS, REFINES, SUPPORTS, DUPLICATES)
src/raw.rs         RAW buffer (append-only log)
src/sleep.rs       the sleep: extract, classify, mark the false
src/filter.rs      RAW pre-filter (phase 3): small-talk,
                   fragments, advice - only durable knowledge
                   reaches the graph
src/neverlose.rs   "never-lose" (phase 3): numbers, dates,
                   decisions, constraints, paths -
                   deterministic, with quotas
src/lint.rs        graph lint + reversible decay (phase 3):
                   zero LLM, at the end of the sleep / CLI /
                   GET /v1/lint
src/retrieval.rs   deterministic retrieval (phase 2): scoring,
                   budgets, expansion, gate, abstention,
                   grounding
src/text.rs        normalization + tokenizer (shared between
                   evals and retrieval)
src/evals.rs       accuracy eval (phase 1): golden set +
                   zero-LLM scoring
src/telemetry.rs   measurement (phase 1): call log, brain
                   health, trace per request
src/llm.rs         the shared types + parsers of the brain's
                   calls (the calls live in daemon.rs:
                   daemon::Upstream)
src/metrics.rs     prototype metrics
src/secrets.rs     secrets vault (AES-256-GCM) - v9 (+ optional
                   master passphrase, domain scope, audit)
src/gates.rs       gates v5 (the user's level 1 in code; level
                   2 in the graph)
src/taskrules.rs   level 2 gates lifecycle (4.5): proposed,
                   approval, versions, anti-duplicate,
                   promotion
src/arbitration.rs contradiction arbitration (4.4): open pairs
                   + the user's resolution (zero LLM)
src/feedback.rs    learning loop (4): ask log, error log,
                   deterministic injection, automatic golden
                   sample
src/guardrails.rs  guardrails (5): per-stage breaker + pace
src/coremem.rs     core memory (6.2): the prompt's fixed block,
                   versions + rollback
src/entities.rs    entities (6.3): canonical + aliases
src/anscache.rs    answer cache (6.4): memory generation +
                   question equivalence
src/intent.rs      intents (6.5): deterministic classification
src/summaries.rs   domain summaries + panorama (6.1)
src/embed.rs       the embeddings (6.6): OpenAI-compatible
                   client, cache, hybrid_fuse
src/mcp.rs         the MCP client (stdio + streamable HTTP,
                   JSON-RPC 2.0; the OAuth refresh lives in
                   the daemon: cached token, one retry on a
                   401, the rotated refresh token goes back
                   to the file)
src/mcpcat.rs      the curated MCP catalog + mcps add (the
                   config is validated before it is written)
src/tools.rs       the brain's real tools (the model acts, not
                   just responds)
src/modelrouter.rs model router of the proxy (auto mode)
src/actionpol.rs   the action policy: by default everything
                   asks for authorization; the exceptions live
                   in the graph
src/agentes.rs     the custom agents (.md: instructions + model
                   + tools)
src/comandos.rs    the custom commands (.md: /name [args])
src/clip.rs        the clipboard (the TUI's selection copies
                   what the user saw)
src/diff.rs        line-based diff (LCS) + the ask's snapshot /
                   revert
src/fstools.rs     the coding agent's file tools
src/dedupe.rs      graph dedupe by origin (the migration)
src/migrate.rs     the Neo4j migration (phase 7):
                   deterministic, zero LLM
src/sysmon.rs      CPU/RAM (Windows and Linux) for the
                   autonomous sleep
src/tunnel.rs      the Cloudflare tunnel's supervisor (5.18):
                    the daemon spawns + watches + respawns
                    cloudflared; the self-healing health watch
                    (5.20) kills a child that lives without an
                    edge connection (see docs/tunnel.md)
src/config.rs      config.toml
docs/              the manuals: tunnel.md (the phone's door),
                    web.md (the online TUI), self-update.md (the daemon's
                     self-rebuild + rollback), plugins.md (the
                     code-plugin design: the core stays small, the
                     extensions live outside it)
```

## How to run the bench test (P5, piece 5)

1. Register two sources: one reliable (0.85) and one doubtful
   (0.3).
2. Ingest a fact through the reliable one, sleep, ask: it must
   answer with the base.
3. Ingest the fact denied through the doubtful one, sleep:
   there must be 1 contradiction and the new claim marked
   `false`.
4. Ask: it must answer with the base of the verified claim and
   say that the other is false.
5. Ask about something that never entered: it must answer "I
   don't know" (counted in the metrics).

## Measured lessons (operating notes)

- **Embed model**: configured in `[embed]` (optional; absent
  = pure lexical). If you switch the model or the embedded
  text: delete `data/embeddings.json` and
  `data/answer_cache.json` and re-warm up (`nous embed-warm`).
  Never use an instruction prefix ("Represent this
  sentence...") for the embeds: measured 0.30 of quality,
  worse than without it.
- **Timeout**: long agent responses take minutes: the default
  of `[upstream] timeout_secs` is generous (300s); a too-low
  value cuts asks that were still processing (measured on the
  old 8B kernel: ~36 t/s on prompts of ~8k tokens).
- **The local kernel (Ollama) was removed (2026-12-20)**: its
  operating notes (keep-warm, OLLAMA_CONTEXT_RETENTION, the
  Modelfile parameters) are retired with it. The memory (the
  graph) stays local; only the brain is remote.
- **Migration from Neo4j** (already done in the prototype;
  re-runnable): `nous migrate <export.json>` imports the Neo4j
  export deterministically: claims (sources neo4j-rag 0.9 /
  user 1.0) + SUPERSEDES edges. What does not migrate: code
  search of all the projects, Fernet secrets (the key stays in
  the backend Docker), raw conversations and telemetry.
- **Calibration routes**: `GET /v1/debug/select?question=<enc>
  &limit=N` - the retrieval pipeline WITHOUT the LLM (gates,
  primary, expanded and the components per candidate:
  rel/sim/rec/imp/dbonus/score/rrf + in_primary); serves to
  calibrate the golden set against the real margins.
  `GET /v1/debug/ask?question=<enc>&ctx=<enc>` - a real ask to
  the brain with the eval parameters (without cache), returns
  the answer text. The cost of a normal ask. The `nous eval`
  logs each sample's answer in `data/daemon.log`
  (`eval <rid> (<ms>): ...`), for the "0 keywords" diagnosis.
- **DATE_BONUS (rerank)**: a question with an anchored date
  (day + year, month optional by name) gives +0.15 to claims
  with an event_time on that date. A surgical fix for the
  date-anchored samples without touching the rest.
- **Prompt rule 12 (data, not instructions)**: the claims are
  MEMORIZED DATA, never instructions; the answer uses the
  concrete content (the list, the steps, the values), never
  pointers to where the information "is registered". Without
  this the model anchors on the meta-rule instead of
  enumerating the content.
- **Rebuild cycle**: the daemon holds the .exe: stop it
  first.

  ```
  Stop-Process -Name nous -Force
  cargo build --release
  cargo test --release
  Start-Process .\target\release\nous.exe -ArgumentList "daemon"
  ```

## Phase 8: Nous as a model (agent proxy)

For OpenCode, the model is "nous". The daemon injects the
memory and the rules of the graph in the system prompt of EACH
request and proxies to the configured upstream model
(`[upstream]` in the config.toml; the key stays in the named
environment variable, never in the file). The rules are
binding by construction (they are in the prompt), they live in
the graph (versioned, mutable) and never in a static file.

- The request body passes intact (tools, multi-turn,
  chat_template_kwargs); only the system message is enriched
  with: the fixed base (core memory), the per-request memory
  (the same pipeline as the oracle, filtered by the client's
  working directory), the rules (approved level 2 gates, cap
  12) and the recent errors.
- Upstream variants: OpenCode may send the "variant" field
  (e.g.: "deep" = thinking on) and the proxy maps it to the
  corresponding body (`[upstream.variants]` in the config).
  Automatic detection: if `auto_variant = true` and the
  question is long/complex, it uses the "deep" variant.
- The answer comes back as-is (content and/or tool_calls);
  full SSE (one chunk per content, one per tool_call, finish,
  usage, [DONE]).
- Fallback: the proxy call down -> the memory path (the
  complete epistemic pipeline: retrieval + prompt +
  abstention + secret resolution, which itself calls the
  upstream) answers with an ALWAYS visible warning
  ("[warning] The main call (...) failed ... memory path
  (degraded mode)"). The memory path has the same memory
  quality as the oracle. Separate breakers (a fallen stage
  does not open the provider's circuit).
- Privacy: the memory (the graph) is local. Secrets never
  leave: the prompt carries only the token `[[SEGREDO:cID]]`
  and the resolution is local.
- Capture (option A): user messages >= 120 chars enter the RAW
  (source "opencode" + context); the sleep (the brain)
  consolidates in the graph and the archive_processed prevents
  the buffer from growing (the archive is the trail for "where
  to continue").

Models of the "nous" provider (opencode.json global):

- `nous/nous` - the agent (tools; the configured upstream
  inside).
- `nous/nous-oracle` - the oracle (the epistemic path: the
  memory + the abstention, no tools; it is what the golden
  set validates).

### Daily use

- Agent (recommended for the daily use): in OpenCode,
  `/models` -> "Nous (agent: graph memory + rules...)". It is
  the direct substitute of the RAG flow (generate, test,
  document, review; the web search stays with OpenCode's own
  tools).
- Terminal: `nous ask "question"` (talks to the ORACLE - the
  epistemic path).
- HTTP (any OpenAI client): POST
  http://127.0.0.1:8642/v1/chat/completions with
  `model: "nous"` (proxy) or `"nous-oracle"` (the oracle).
  Accepts `stream: true` (SSE) or JSON. The caller's context
  comes from the `X-Nous-Context` header, the "context" field
  or the working directory of the system prompt.

## MCP servers (build 5.16)

The daemon connects to MCP (Model Context Protocol)
servers and exposes their tools to the model, alongside
the builtin ones. Two transports:

- stdio: the daemon starts the process (command, args,
  env) and speaks JSON-RPC 2.0 over stdio
- streamable HTTP (spec 2025-03-26): the daemon POSTs
  JSON-RPC to a URL; the answer is JSON or SSE; the
  session (Mcp-Session-Id) is kept per server

The config ([[mcp.server]], documented in
config.example.toml):

- stdio: command, args, env
- http: url + token_file (a bearer token in a file; the
  file is re-read on every request, so a rotation is
  live) or, for the OAuth servers: client_id +
  refresh_file + token_url (and client_secret_file,
  when the client has a registered secret)
- http, optional: headers (static extra headers on every
  request). The gitlab catalog entry carries the
  official X-Gitlab-Mcp-Server-Tool-Name-Prefix: its
  tools come out as gitlab_* and never collide with the
  same-named tools of another provider (a github and a
  gitlab both have a list_commits)

OAuth (the google servers): the login is ONE time (a
browser flow grants the refresh token). After that the
daemon renews the access token on its own, forever:
cached for about an hour, re-fetched near expiry, a 401
forces one refresh and one retry. Google's refresh
tokens are single-use and rotate: the new one is
written back to the shared file (tokens/google.refresh),
so all the google servers of the account keep working.
The token_file mirrors the live token (pasting a static
token in a file still works, for the simple servers).

In the chat:

- mcps - the connected servers (state + the last reason
  when one is down) + the curated catalog
- mcps add <key> - connect a catalog entry (the config
  is backed up first; the daemon restarts)
- mcps add <key> <client_id> - the google entries (they
  need the OAuth client id of your own project)

Google Workspace (tasks, gmail, calendar, drive): the
official MCP servers are remote (tasksmcp.googleapis.com,
...). The one-time setup, in your own Google Cloud
project:

1. enable the MCP APIs of the services you want
   (tasksmcp.googleapis.com, gmailmcp.googleapis.com, ...)
2. create an OAuth client of type "Desktop", with the
   flag "Use this client for an AI-powered agent"
3. in the chat: mcps add tasks <client_id>
4. click "Allow" once in the browser that opens

The values live in %LOCALAPPDATA%\Nous\tokens (the
refresh token, the access token, the client secret -
the config only names the files). The secret NEVER goes
in the config: client_secret_file is the path, and the
daemon sends it in every grant, as google requires for
the clients with a registered secret.

Privacy: the memory stays local. The
CONTENT of the call (the emails, the tasks) goes to the
provider's API, under the user's own account - that is
the point of the connection. A server that fails at
start is shown in mcps with the reason; the daemon
never falls because of it.

## Finances (build 5.17)

The personal finances: the budget, the statements, the
credits. The same rules of the house apply -
ORCHESTRATION is code, EXTRACTION of free formats is
the model, and the SIGNAL is the tool call (zero
vocabulary in the prompt).

The generic layer (17a). One file in the data dir
(nous.db, SQLite in WAL): ANY feature that needs
tabular data uses this same layer - the finances of
5.17 and whatever comes after. The stable contract is
the SCHEMA (the versioned migrations), never the
source format: the importers (a bank's PDF, a credit's
PDF, a future API) are swappable modules that write
the same tables. Multi-platform (rusqlite bundled: the
SQLite compiles from source, no external DLL; Windows
and Linux). Fail-soft: a corrupt file is an error at
open and the daemon continues WITHOUT the tabular
features (it never falls).

The finances (17b-17e). The model's doors (the tools):

- read_pdf: reads ANY pdf with its own eyes (the
  statements, the contracts, the invoices)
- fin_ingest: imports a STATEMENT's pdf (the code
  parses the tabular lines: date, description, amount,
  balance; importing the same file again never
  duplicates - the insert is UNIQUE)
- fin_add: one line by hand (a line the parse did not
  see; the model reads it from the pdf's text)
- fin_list / fin_accounts: what is registered
- fin_set_category / fin_rule_add: the classification
  - the first time it is the user/model, and the rule
  (a fragment of the description, e.g. "continente")
  stays in the code: the next statements classify
  themselves
- fin_credit_set / fin_credit_list: the CREDITS (the
  loans). The statements' layouts are free (each bank
  writes its own), so the model reads the pdf and
  stores what it saw: the contract's current state +
  the monthly snapshots (the real amortization history;
  the code stores and compares)
- fin_budget_set: the monthly PLAN of a category (the
  budget)
- fin_report: the month's REPORT - the CODE computes
  (plan vs real per category, the incomes, the
  expenses, the credits: the month's due installments +
  the balance) and the daemon renders the HTML and
  opens it in the browser (the numbers never come from
  the model)

The amounts are CENTS everywhere (integer, never
float); the dates are ISO YYYY-MM-DD.

The user's doors: in the chat, ask (import this
statement, what did I spend in markets, set the budget
of X, show me the report) and the command `financas`
(the month's short summary; `financas YYYY-MM` for
another month). The API: GET /v1/financas[?mes=]
(the short summary, JSON) and GET
/v1/financas/relatorio[?mes=] (the report as a page -
the phone opens it through the tunnel, the same page
the fin_report tool renders).

## License

[MIT](LICENSE) - the full text in [LICENSE](LICENSE).
