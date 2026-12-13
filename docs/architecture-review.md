# Architecture review: reports and model providers

Status: investigation in progress. This document describes the code
and outstanding work, not a completed migration.

## Reports

- `daemon.rs` uses a financial-report-specific data provider,
  `fin_report_slots`, which builds HTML fragments in Rust. The generic
  `render_slots` replaces tokens, but does not make the provider generic.
- The report route calls `page_template_ensure`, which prefers the
  template saved in SQLite. Reading a file as a seed does not make that
  file the operational source for an existing database.
- Requirements are read using `page_requirements`; the existing
  bootstrap contains a report-specific requirement in Rust.
- Financial tools can update particular kinds of data, but their
  existence does not prove arbitrary report edits work end to end.
- The HTML and Markdown files in the local data directory are drafts,
  not an integrated or tested replacement for the existing page.

Target: a single, documented source of truth for report definitions;
read HTML and instructions from the configured data directory at run
time, expose safe read and edit operations to the assistant, and call
data and rendering tools through explicit contracts. Data access and
arithmetic must be deterministic and separately testable. New report
types must not require a report-specific branch in the daemon. Editing
templates must not require restarting it. Preserve existing templates
and verify migration before changing the live source of truth.

## Financial correctness blockers

- The earlier in-progress balance query summed imported transactions
  as if the opening balance were zero. The current uncommitted code
  instead reports balances as unknown until an anchor and transactions
  can be reconciled; this change has not been deployed.
- The current income calculation treats positive movements as income,
  except for categories marked as transit. This is not equivalent to
  salary or earned income.
- A remittance difference is not necessarily a fee: credits and
  debits must be matched, periods may differ, and exchange rates or
  missing transactions may affect the difference.
- Existing categorisation rules and recurring start dates need an audit:
  an earlier change applied broad patterns to existing transactions.
  Preserve the data, identify each affected row, and distinguish
  confirmed classifications from assumptions before changing it again.
- Money formatting in the in-progress implementation is inconsistent;
  calculations should use integer cents, not floating-point parsing.

Do not deploy the in-progress financial changes as real balances or
final results. Add reconciliation tests, missing-data states, and
tests for credit and debit totals before migration.

## Models and providers

- `config.rs` exposes one optional upstream plus the local model.
  `modelrouter.rs` uses one upstream endpoint and model capability lists.
- The router records request counts, failures and latency per model.
  The current uncommitted code also records observed input/output
  tokens for selected upstream responses and counts missing usage.
  Tool-loop and other calls are not fully covered. `telemetry.rs`
  records token counts and stage, but its `CallRecord` has no provider
  or model field. These records do not provide reliable per-provider
  monthly accounting and must not be used as a spending limit.
- Some independent reviews and read-only tool calls already run in
  parallel; this is not yet a general multi-provider budget scheduler.
- GitHub Copilot is available to this OpenCode session; that does not
  establish that Nous has its own authenticated Copilot connection.
  The GitHub Copilot SDK documents user authentication and a Rust SDK.
  Integrate a supported client without extracting OpenCode secrets.

Target: provider adapters with distinct identities and credentials;
capability and policy-aware selection by task; bounded parallelism;
measured success, latency, quality and usage; configurable monthly
budget and warning thresholds; and fallback on authentication errors,
rate limits, unavailable models or exhausted allowance. Provider-side
billing is authoritative: local cost calculations are estimates, and
unknown usage must not be reported as zero. Personal and financial data
must be sent only to providers permitted by the user's privacy policy.

References:

- https://docs.github.com/en/copilot/how-tos/copilot-sdk/auth/authenticate
- https://docs.github.com/en/copilot/reference/copilot-billing/models-and-pricing
- https://opencode.ai/docs/providers
