# Extrato

A statement of a financial account. Read-only, from `fin_transaction`.

## How to read it
- A line is one movement: date, description, account, category, amount.
- The amount is computed by the database in cents; the page only presents it.
- A negative amount is an outflow, a positive one an inflow.

## The filters (the page's query parameters)
- `mes` — the month YYYY-MM (default: the current month).
- `conta` — the account's id (default: every account).
- `q` — a free-text filter on the description.

## Who edits this
The assistant (the nous), with the page tools. The files are in
`data/templates/extrato/`. A change is registered there and the report
keeps that form from then on.
