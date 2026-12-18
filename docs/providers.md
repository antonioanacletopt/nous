# Model providers

Every model provider is configuration, never code. The daemon
orchestrates; the providers answer.

```mermaid
flowchart LR
  ASK[Ask, review, vision] --> ROUTER[ModelRouter: task, health, limits]
  ROUTER --> UP[Upstream: the one door]
  UP -->|kind = openai| HTTP[POST base_url/chat/completions]
  UP -->|kind = copilot| SDK[copilot.rs: official Rust SDK]
  HTTP --> SIEMENS[siemens]
  HTTP --> OLLAMA[ollama]
  SDK --> CHILD[Copilot runtime, child process]
  UP --> USAGE[(provider_usage.json: tokens per month, quota)]
```

## Configuration

```toml
[[provider]]
name = "siemens"
base_url = "https://api.example.com/v1"
api_key_env = "SIEMENS_LLM_API_KEY"

[[provider]]
name = "ollama"
base_url = "http://localhost:11434/v1"

[[provider]]
name = "copilot"
kind = "copilot"
api_key_env = "NOUS_COPILOT_TOKEN"
paid = true
quota_reserve_pct = 5
# models = ["auto"]
# monthly_token_limit = 5000000
```

| field | meaning |
| --- | --- |
| `name` | the prefix of the model references (`copilot/auto`) |
| `kind` | `openai` (default) or `copilot` |
| `base_url` | the OpenAI-compatible URL (not used by `copilot`) |
| `api_key_env` | the variable holding the key; empty = none (local server) or, for `copilot`, the GitHub account signed in on the machine |
| `models` | the declared catalog, for providers without a listing |
| `monthly_token_limit` | stop routing to the provider when the observed usage of the month reaches it |
| `paid` | every call spends a paid allowance: the router prefers the free providers and stops this one when its allowance runs out |
| `quota_reserve_pct` | a paid plan counts as exhausted when its reported premium allowance drops to this percentage |
| `enabled` | `false` keeps the row without using it |

A model reference is `<provider>/<id>`. A bare id belongs to the
provider that serves `[upstream]` (so the older configurations keep
working). A prefix is only split when it is a known provider name:
ids that contain `/` stay intact. With no `[[provider]]` rows, the
`[upstream]` itself is the only provider.

Where the models are used is configuration too, in
`[upstream.capabilities]`:

| key | used for |
| --- | --- |
| `tools` | the chat with tools (the executor) |
| `fast` | simple questions without tools |
| `vision` | requests with images (plus the models measured to accept them) |
| `review` | the review panel (two reviewers in parallel), tried first |
| `plan` | the analysis stage of a complex chat request, in order |
| `plan_min_chars` | the minimum size of a complex question to get a plan (default 120) |

## Choosing the model of each task

The router learns which model does each kind of work well. Every call
is recorded per model and per task (`simple`, `complex`, `tools`,
`vision`, `review`, `plan`, `summary`) in `data/model_metrics.json`:

- a failed call (error, timeout, empty answer) counts against it;
- an answer the house had to correct also counts: a mandatory tool
  skipped, an invented claim id, a registration claimed without the
  tool, a broken tool loop.

The task's score is the share of good calls, smoothed
(`(good + 1) / (calls + 2)`). The candidates of a task are ordered:

1. a model with at least 5 calls and a score below 0.5 goes last;
2. free providers first, then the cheaper paid models (Copilot reports
   a price category per model: low, medium, high, very high);
3. the higher score (scores within 0.1 count as equal; a model with
   fewer than 5 calls gets 0.75, so a new one gets its chance);
4. the declared order of the configuration.

The plan and review panels follow the same rule: the free models of
the list first; a model that measures badly goes to the end, so a paid
one is only used when the free ones fail. A model outside the
provider's plan (`402`, "requires the gold tier") goes to the end at
once.

The everyday signals of each task:

| task | counts against the model |
| --- | --- |
| every task | an error, a timeout, an empty answer |
| `tools` | an answer the guards had to bounce (mandatory tool skipped, invented id, claimed registration), a broken loop |
| `review` | an answer outside the contract (`SEM_DUVIDAS` / `DUVIDA: ...`) |
| `plan` | a plan without at least two numbered steps |

### Canaries

A well-formed wrong answer passes those signals (measured: two free
reviewers answered `SEM_DUVIDAS` to an answer that claims edits no step
shows). So once a day the daemon runs cases with a known right answer
on the FREE models of `capabilities.review` (a canary never spends a
paid allowance); a wrong answer counts against the model on the task.
The cases are a file, `data/router/canaries.toml` (seeded from
`templates/router/canaries.toml` when missing; edit freely). The log
shows each run: `canaries: gpt-oss-120b review 2/3`.

Complex chat requests run in two stages: the first healthy `plan` model
writes a short plan (it receives only the question and the last turns,
never the memory), and the executor (the `tools` model) carries it out
with the tools. With no `plan` model available the executor answers
alone.

The chat shows the model of each stage at the end of the answer
(`[modelos: plano copilot/claude-sonnet-5.5; resposta qwen-3.8-27b]`)
and, while working, in the status line.

## When the allowance runs out

- The Copilot responses carry the plan's quota snapshots. The `chat`
  one stops the provider when exhausted without overage; the
  `premium_interactions` one stops a `paid` provider at
  `quota_reserve_pct`, overage or not (overage is billed apart).
- A call that fails for lack of allowance (quota, billing, exceeded)
  blocks the whole provider for one hour, persisted. A `402 gold_only`
  (a model outside the plan) is a per-model fact and does not.
- A blocked or exhausted provider is not healthy, so the very next
  choice (including the fallback of the failed request) goes to the
  free models. Nothing stops.

## Behavior

- **One door.** Every model call passes through `Upstream`, which
  resolves the provider, applies that provider's circuit breaker
  (one provider in cooldown never blocks the others), and records the
  usage.
- **Usage.** Per provider and per month, in `data/provider_usage.json`:
  input and output tokens of the responses that reported them, and
  the count of responses that did not (unknown usage is never zero).
  This is a local measurement, not the provider's bill.
- **Quota.** Copilot reports the plan's allowance in every response
  (remaining percentage, reset date, whether overage is allowed). An
  exhausted plan without overage is skipped until its reset date.
- **Catalog.** The router's catalog is the union of the providers:
  `GET /models`, or the declared `models`, or the Copilot SDK's list.
- **Fail-soft.** A provider with a missing key, an unknown kind, a bad
  name or no URL is skipped and logged; the others keep working.

## No local model (the computer cannot run Ollama)

Not every computer can run Ollama (the GPU/VRAM/RAM are not enough for
a local model). That is a normal case, not an error: the daemon does
NOT need the local model. The `[llm]` section (the default provider,
Ollama at `localhost:11434`) is optional — if the machine has no
Ollama, the user just does not start it, and the router falls back to
the **other configured providers** (a paid one — siemens, copilot — or
any OpenAI-compatible endpoint). The ask never dies because the local
model is missing: it routes to the providers that ARE up.

```toml
# the machine has no Ollama (no GPU): only the paid / remote providers
# the [llm] default can stay pointed at ollama; it just never answers,
# and the router uses the providers below instead
[[provider]]
name = "siemens"
base_url = "https://api.example.com/v1"
api_key_env = "SIEMENS_LLM_API_KEY"
```

The rule: **the local model is an option, not a requirement.** A
colleague on a laptop without a GPU configures a remote provider and
the house runs the same way — the graph, the memory, the plugins, the
sleep, all of it. Only the "free / offline" character changes (a remote
provider spends an allowance). The router's graded metrics and the
cost-aware choice work identically across providers.

## The Copilot provider

`src/copilot.rs` uses the official Rust SDK (`copilot-sdk`, which needs
Rust 1.94 or later). Each request is one short session in
`ClientMode::Empty`, with no tools and every permission denied: Copilot
only generates text; the tools stay the daemon's. The Copilot runtime
runs as a child process, so a failure in it cannot stop the daemon.
Its state lives in `data/copilot/<provider>`.

Not supported yet by this adapter: tool calls and images (a request
with them fails clearly and the router's fallback answers). That is
why the chat with tools keeps using the `tools` model.

The account matters: Copilot answers with the plan of the GitHub
account it is authenticated with. To use another account, sign it in
(for example with `gh auth login`) or set `api_key_env` to a variable
holding that account's token. `authentication.md` has the steps used
for the license account.
