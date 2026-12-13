# The schema (nous.db)

One file in the data dir: `nous.db` (SQLite, bundled — no external
DLL). The stable contract is the SCHEMA, kept by numbered
migrations (`MIGRATIONS` in `src/db.rs`); the version lives in
`PRAGMA user_version`. As of build 5.36 the version is **v7**.

The whole house's tabular data lives here. The finances are the
first user; any later feature reuses the same layer. Amounts are
**cents** (integer, never float) everywhere.

## The diagram

```mermaid
erDiagram
    meta {
        TEXT key PK
        TEXT value
    }
    fin_account {
        TEXT id PK
        TEXT nome
        TEXT tipo
        TEXT iban
    }
    fin_category {
        TEXT id PK
        TEXT nome UK
        TEXT tipo
    }
    fin_transaction {
        INTEGER id PK
        TEXT conta FK
        TEXT data
        TEXT descricao
        INTEGER montante
        INTEGER saldo
        TEXT categoria FK
        TEXT origem
    }
    fin_rule {
        INTEGER id PK
        TEXT padrao
        TEXT categoria FK
        TEXT conta FK
    }
    fin_budget {
        TEXT mes PK
        TEXT categoria PK
        INTEGER valor
    }
    fin_credit {
        TEXT id PK
        TEXT instituicao
        TEXT contrato
        TEXT produto
        INTEGER saldo
        INTEGER prestacao
        TEXT taxa
        TEXT vencimento
        TEXT fim_contrato
    }
    fin_credit_stmt {
        INTEGER id PK
        TEXT credit FK
        TEXT data
        INTEGER saldo
        INTEGER pago
        INTEGER amortizado
    }
    fin_recorrente {
        TEXT id PK
        TEXT nome
        TEXT categoria FK
        INTEGER valor
        TEXT desde
        TEXT ate
        TEXT nota
    }

    fin_account   ||--o{ fin_transaction  : "holds"
    fin_category  ||--o{ fin_transaction  : "classifies"
    fin_account   ||--o{ fin_rule         : "scopes"
    fin_category  ||--o{ fin_rule         : "classifies"
    fin_category  ||--o{ fin_budget       : "plans"
    fin_category  ||--o{ fin_recorrente   : "contracts"
    fin_credit    ||--o{ fin_credit_stmt  : "amortizes"
```

## The tables

### meta (v1)
The daemon's own key/value (e.g. `last_start`). Generic; any feature
can drop a note here.

### fin_account (v2)
The money's containers. `tipo` is one of `conta`, `cartao`,
`credito`, `outro`. `iban` is the canonical identity (a bank account
is its IBAN; a card is its masked PAN in the same column) — the same
physical account maps to ONE row no matter which display name is
used.

### fin_category (v2, rebuilt in v5)
The labels that classify spending and income. `tipo` is one of
`receita`, `despesa`, or — since v5 (5.21) — `transito`: the
pass-through money (remittances to forward, reimbursements). The
principal cancels out (in for out); only the fee remains. The report
excludes `transito` from the incomes/expenses and shows it in its own
section. A `CHECK` cannot be altered in place in SQLite, so v5
rebuilt the table (same ids, one transaction, FK enforcement off for
the duration — see the 5.21 fix).

### fin_transaction (v2)
The movements. `montante` and `saldo` are cents (a debit is negative).
`categoria` is the label (NULL until classified). `origem` is where
the row came from (the bank's import). `UNIQUE (conta, data,
descricao, montante)` makes a re-import idempotent (no duplicates).

### fin_rule (v2)
The auto-classifier: a `padrao` (a substring of the description) maps
to a `categoria`, optionally scoped to one `conta` (e.g.
`continente` -> `mercados`).

### fin_budget (v4)
The month's PLAN per category: `valor` (cents) for a `mes`. The
report compares plan vs real for a month. The user's direct word —
wins over everything (it is precedence 1 of the plan).

### fin_credit (v3)
A credit's CONTRACT CURRENT state (the last statement wins): the
balance (`saldo`), the installment (`prestacao`), the rate
(`taxa`), the due day (`vencimento`), the contract's end
(`fim_contrato`). Amounts in cents.

### fin_credit_stmt (v3)
The monthly SNAPSHOTS of a credit: the real amortization curve (the
history, never a projection). `UNIQUE (credit, data)`.

### fin_recorrente (v5, 5.21)
The CONTRACTED values that enter the month's plan automatically (the
rent, the child's ATL, the utilities). The identity is `(categoria,
nome, desde)` — the id is `slug("<cat> <nome> <desde>")`. `valor` and
`ate` are UPDATABLE fields, never part of the id: capping the old
rent when it rises is an UPDATE of the same row, not a duplicate.
`valor` NULL = "follows the real": the plan is the average of the
up-to-3 months BEFORE with movement (the bills that vary).

### page_template (v6, removed in v7)
v6 stored page templates as rows. v7 (5.36) moved them to files,
`data/templates/<tipo>/<tipo>.html` + `<tipo>.md`: before the table is
dropped, each row is exported to its file (an existing file is never
overwritten). The database holds data only, never presentation.

## The plan's precedence (how a month's number is chosen)

For a month and a category, the plan is, in order (the code decides,
`plan_for` in `src/fin.rs`):

1. the explicit `fin_budget` row — the user's direct word wins;
2. the sum of the ACTIVE `fin_recorrente` rows
   (`desde <= mes <= ate`/open);
3. a contracted value without a `valor` follows the real (the average
   of the up-to-3 months before, with movement).

## The current state (honest)

As of 2026-12-11, the production `nous.db` (v5) holds:

- **3 accounts** (`conta`, `cartao`) — the santander account, the
  personal account, the santander card;
- **3 categories** — `mercados`, `renda`, `atl` (all `despesa`);
- **1 rule** — `continente` -> `mercados`;
- **229 transactions**, 2026-09-10 to 2026-12-10 — and **all 229 are
  still UNCLASSIFIED** (the rule has not been applied to the
  historical rows; the categories `renda`/`atl` have no movements yet,
  they are contracted plans);
- **4 credits** — the IRS, the Credibom, the santander personal loan,
  the Universo/Worten store credit;
- **3 recorrentes** — the rent (640.00 until 2026-12, 656.00 from
  2027-01) and the child's ATL (132.00 from 2026-10);
- **0 budget rows** — the plan is driven by the contracted values, not
  by manual budgets.
