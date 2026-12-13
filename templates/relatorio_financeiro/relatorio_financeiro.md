# Financial report

What the page shows, for the assistant that edits it on request.

## Files

- `relatorio_financeiro.html`: the template (Jinja syntax, rendered
  by the house's page engine). Layout, loops, conditions and display
  live here.
- `relatorio_financeiro.toml`: the data sources.
- this file: the instructions.

## Data (`fin`, from the source `fin.report`)

- `fin.mes_pedido`, `fin.mes_aberto`: the requested month and the
  sheet the page opens on (YYYY-MM). The opened sheet is the current
  month unless the requested one has data.
- `fin.meses`: one entry per month, newest first, from the oldest
  month with data up to the current one. Each has `mes`,
  `receitas_eur`, `despesas_eur`, `prestacoes_mes_eur`, `orcamento`
  (`plano_eur`, `real_eur`, `resta_eur`), `contas` (the account
  balances; `anterior_eur` and `final_eur` are null until they can be
  reconciled), `categorias` (each: `categoria`, `tipo` where "sem" =
  uncategorized, `plano_eur`, `real_eur`, `resta_eur`, `total_eur`,
  `n_movimentos`, `movimentos`), `transito` (pass-through money: each
  with `entradas_eur`, `saidas_eur`, `net_eur`, `movimentos`).
- each movement: `id`, `data` (YYYY-MM-DD), `descricao`,
  `montante_eur` (negative = debit), `conta`.
- `fin.creditos`: the credits' current state (`instituicao`,
  `produto`, `saldo_eur`, `prestacao_eur`, `vencimento` (a day of the
  month, or a date), `fim_contrato`, `taxa`); `fin.saldo_creditos_eur`
  and `fin.prestacoes_total_eur` are their totals.

All amounts are decimal strings in euros, computed by the data layer
in cents. The template never adds money: when a new total is needed,
it is added to the data source.

## Display rules

- money: `|eur` (1.234,56); dates: `|data_pt` (dd-mm-aaaa); months:
  `|mes_pt` (mm-aaaa); a due date: `|dia` (the day).
- movements show separate credit and debit columns.
- dates never wrap inside a cell (class `nw`).
- the page must work in old mobile browsers: plain `for` loops and
  `getAttribute`, no `NodeList.forEach`, no `dataset`.
- the close button posts the text message
  `{"tipo":"fechar_relatorio"}` to the chat page, which hides the
  report.

## Known limits

- account balances need a reconciled opening balance; until then
  they are shown as unavailable.
- a remittance's net is not necessarily a fee (the credit and debit
  may fall in different months or be partial).
