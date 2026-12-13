# Pages

Every page is files, never code. The daemon only gives data and a
generic engine; the template decides the layout and the display.

```mermaid
flowchart LR
  ASK[chat: page_show / fin_report] --> ENGINE[pages.rs]
  DOOR[/v1/paginas/tipo/] --> ENGINE
  ENGINE --> TOML[tipo.toml: the data sources]
  TOML --> NAMED[named sources: fin.report, fin.summary, fin.credits, fin.accounts]
  TOML --> SQL[read-only SQL on nous.db]
  ENGINE --> HTML[tipo.html: the template, Jinja syntax]
  ENGINE --> OUT[the page, HTML-escaped values]
  MD[tipo.md: the instructions] --> ASSISTANT[the assistant]
```

## A page

A folder `data/templates/<tipo>/`:

| file | role |
| --- | --- |
| `<tipo>.html` | the template (Jinja syntax, rendered by minijinja). Layout, loops, conditions, display. Every value is HTML-escaped |
| `<tipo>.toml` | the data sources (optional) |
| `<tipo>.md` | the instructions: what the page shows and its rules; the assistant reads them (`page_requirements`) before it builds or changes the page |

The files are read on every request: an edit applies at once, with no
rebuild and no restart. A tipo is a plain name (letters, digits, `_`,
`-`), never a path.

```toml
title = "Financas"

[[data]]
name = "fin"            # the template's variable
source = "fin.report"   # a named source of the house

[[data]]
name = "cartoes"
source = "sql"          # a read-only query; :params are the page's query
sql = "SELECT nome FROM fin_account WHERE tipo = :tipo"
```

The template's context holds the sources by name, `params` (the
page's query parameters) and `now` (the current month).

Display filters: `eur` (1.234,56), `data_pt` (dd-mm-aaaa), `mes_pt`
(mm-aaaa), `dia` (the day of a date); test `negative`.

Money is computed by the data layer, in cents. A template presents
it; it never adds money. A new total is added to the data source.

## Doors

- `GET /v1/paginas/<tipo>?<params>` renders a page;
  `GET /v1/financas/relatorio?mes=` is the financial report's alias.
- The chat shows a page in its canvas from a pointer
  (`{"tipo":"pagina","pagina":...,"query":...}`), never from HTML in
  the reply.

## The assistant's tools

| tool | does |
| --- | --- |
| `page_requirements` | reads a page's instructions (its md) |
| `page_get` | lists the pages, or reads one file in parts |
| `page_edit` | replaces one exact piece of a file |
| `page_set` | writes a whole file (a new page) |
| `page_show` | renders a page and shows it in the canvas |

Every write is validated before it is saved (a template must render
with the page's current data; a toml must parse) and the previous
version is kept as `<file>.bak`.

## Defaults

The house ships `templates/` (the financial report). At start the
daemon writes the shipped files that are missing in the data dir; an
existing (edited) file is never overwritten.

## Safety

- the SQL sources must be one read-only statement (SQLite checks it);
  at most 5000 rows per source;
- the values are escaped; the canvas loads only the daemon's own
  pages; the close message is accepted only from the same origin.
