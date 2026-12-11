# The generic page builder

The house builds ANY page by "tipo" — the financial report today,
the shopping list tomorrow. Nothing about the page is hardcoded in
the code: the template is a SAVED value, the requirements are the
house's knowledge (the graph), the data is deterministic (the code),
and the model composes (its intelligence). This is the user's flag:
"the house must know how to build reports and other things by its own
intelligence and the requirements stored in the graph, reusing the
template if it exists — never something hardcoded."

The financial report is ONE instance of this mechanism, not a special
case. A new kind of page adds data, not code in this door.

## The four roles (who does what)

| role | where it lives | who writes it |
| --- | --- | --- |
| the **data** (the numbers) | the database, computed by the code | the CODE (deterministic — never the model's words) |
| the **template** (the skeleton) | the `page_template` table (a VALUE, per tipo) | saved once per tipo, reusable; the user edits it without a rebuild |
| the **requirements** (the spec) | the knowledge graph (a claim of kind `requisito`, per tipo) | the house's knowledge; the user edits the claim to change the requirement |
| the **narrative** (the analysis) | the model's reply | the MODEL (its intelligence) |

The money is ALWAYS code-built: the model never types a number. The
model reads the requirement, gets the data (the code's), and writes
the analysis. The page itself is the deterministic data rendered from
the saved template.

## The mechanism

### 1. The saved template (`page_template` table, v6)
`page_template (tipo PRIMARY KEY, titulo, html, versao, actualizado)`.
The template is an HTML skeleton with `[[slot]]` tokens. It is a
**value in the DB** — editable without a rebuild. The code SEEDS it
the first time (the bootstrap) and then reads it from the DB (the DB
is the operational source of truth).

### 2. The generic filler (`render_slots`)
One function renders ANY template: it replaces each `[[slot]]` token
with the fragment from a `slot -> html` map. The fragments are
inserted VERBATIM (the money is already code-built in the fragment).
An unknown token is left as-is: a missing slot is VISIBLE, never a
silent hole. The SAME filler renders the financial report and any
future kind.

### 3. The data provider (the deterministic fragments)
Per tipo, a small piece of code builds the slot fragments from the
database (the money). For the financial report it is
`fin_report_slots` (the month's dropbox options, the per-month
sections, the credits' rows, the credits' total, the default month).
This is the only per-tipo code: the data is domain-specific (the
financial data vs. the shopping list's items).

### 4. The generic door (`/v1/paginas/{tipo}`)
Renders any saved template by tipo. It loads the template from the DB
(seeding the known types), builds the slots via the tipo's data
provider, and renders with `render_slots`. A tipo with a saved
template but no data provider renders a template-only page. This door
never changes when a new kind arrives.

### 5. The requirements (the graph)
A claim of kind `requisito`, one per tipo (a deterministic id,
`requisito-<slug(tipo)>`). The `page_requirements {tipo}` tool is the
model's door to it: before it builds the page of a kind, the model
reads the requirement (the house's knowledge of the spec) and lets it
guide its analysis. The stored requirement wins; the first call seeds
the bootstrap into the graph (so a fresh house still works). The user
edits the claim to change the requirement — zero rebuild.

## The financial report (the first instance)

- **data**: `fin::report` (the DB's numbers) + `fin_report_months`
  (the multi-month sheets)
- **template**: `relatorio_financeiro` (the saved skeleton — the
  multi-month page, the credits' tab, the expandable movements, the
  transito's section)
- **requirements**: the `relatorio_financeiro` requirement (the spec:
  what the page shows, what to highlight)
- **narrative**: the model's summary (in the reply, guided by the
  requirement)

The page is served at `/v1/paginas/relatorio_financeiro?mes=` (and the
`/v1/financas/relatorio?mes=` alias, which now reads the SAVED
template from the DB).

## Adding a new kind (e.g. the shopping list)

No change to the mechanism or the door:

1. **the template**: save a `page_template` row for
   `tipo="lista_compras"` (the skeleton with its `[[slots]]`).
2. **the requirements**: store a `requisito` claim for
   `tipo="lista_compras"` (the spec: what a shopping list shows).
3. **the data provider**: a small function that builds the slot
   fragments from the data (the items, the quantities, the prices —
   the code's, never the model's).
4. the model reads the requirement (`page_requirements`), gets the
   data, and writes the analysis.

## The honest state

- **proven**: the mechanism (the saved template + the generic filler +
  the generic door) and the financial report as its instance. The
  report now reads its template from the DB (byte-identical to the
  in-code seed, covered by a test). The requirements live in the
  graph and the model reads them.
- **next**: a second kind (the shopping list) to demonstrate the
  mechanism end to end beyond the finances (it needs its data). The
  model's narrative is currently in the reply (the page is the
  deterministic data); putting the narrative in the page itself (a
  `[[analise]]` slot) is a small extension.
