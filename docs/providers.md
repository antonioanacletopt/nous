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
models = ["auto"]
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
| `enabled` | `false` keeps the row without using it |

A model reference is `<provider>/<id>`. A bare id belongs to the
provider that serves `[upstream]` (so the older configurations keep
working). A prefix is only split when it is a known provider name:
ids that contain `/` stay intact. With no `[[provider]]` rows, the
`[upstream]` itself is the only provider.

Where the models are used is configuration too, in
`[upstream.capabilities]`: `tools` (the chat with tools), `fast`,
`vision`, and `review` (the review panel's models, tried first; the
panel runs two reviewers in parallel).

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
