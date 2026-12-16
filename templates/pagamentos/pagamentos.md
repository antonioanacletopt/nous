# Pagamentos

The payments made to someone (an outflow: montante < 0). Read-only, from
`fin_transaction`.

## How to read it
- A line is one payment: date, who (the description), the account, the
  category, the value.
- The value is computed by the database in cents; the page only presents it.

## The filters (the page's query parameters)
- `quem` — who it is paid to (a substring of the description).
- `mes` — the month YYYY-MM (default: every month).
- `conta` — the account's id (default: every account).

## Who edits this
The assistant (the nous), with the page tools. The files are in
`data/templates/pagamentos/`. A change is registered there and the report
keeps that form from then on.
