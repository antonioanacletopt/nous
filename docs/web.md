# The web (the online TUI)

The root of the house is a page, not a document (build 5.17.4,
the online TUI in 5.18d). One file, no external resource, inline
everything: the tunnel (or localhost) serves it byte for byte and
the page works with nothing else. Dark, mobile-first - the device
is a phone.

Reach it at `http://localhost:8642/` (the house) or
`https://<sub>.<your-domain>/` (the tunnel, see `docs/tunnel.md`).

## The login

The first visit (and every new browser) is the login page: paste
the house's token - the file `data/api-token` - and submit. The
daemon sets a session cookie (`nous_token`, HttpOnly, effectively
permanent: you paste the token once per browser). `sair` /
`sign out` (the header) clears it (`/logout`).

The login page, like the rest of the UI, speaks the config's
language (the base is English; `lingua = "pt"` opts into
Portuguese).

## What the page does (all code, no model in the loop)

- **the chat** - POST `/v1/ask` with the web's context. The same
  baby, the same RAW, the same sessions as the CLI/TUI: a
  conversation started on the phone is visible in the TUI and
  vice versa. "thinking..." / "a pensar..." while the house
  thinks; one question at a time on the door.
- **the history** - in the browser's `localStorage`, cap 60
  messages (the oldest leave first). Per browser, per device: the
  house keeps the RAW, the device keeps what it showed.
- **the status dot** - GET `/health` every 10 s (green = ok, red
  = degraded or no reply; the tooltip says why).
- **the alerts** - GET `/v1/tarefas` every 10 s. The pending
  alerts (the ending-proc warnings, the tasks) are the phone's
  door to the house's announcements; "ok" marks them read.
- **the sidebar (the online TUI's panel)** - the SAME panel lines
  as the TUI (the brain, the breaker, the graph, the sleep, the
  procs, the bank, the tunnel), arriving from `/v1/painel` every
  10 s. Hidden by default on narrow screens; the header's button
  (`painel` / `panel`) toggles it. One render, zero duplication:
  the daemon feeds the web with the same payloads the TUI polls
  and the same line builder.
- **`/novo` (the new session)** - the web has no project: it
  talks to the GLOBAL session (the asks carry no cwd). The
  header's button (`novo` / `new`) restarts that conversation in
  the daemon (the model stops seeing the previous turns) and
  clears the browser's history. The TUI's `/novo` is per-project
  (it needs a cwd); the web's is the global one.
- **the canvas (the report's door)** - when the ask's reply
  carries an artifact, the page renders it in a section below
  the chat. The first artifact is the month's financial report:
  the reply carries a small pointer (`{"tipo":"relatorio",
  "mes":"2026-12"}`), and the page loads the report in an iframe
  from the daemon's own route (`/v1/financas/relatorio?mes=`).

## The data never becomes HTML

The model's text is ALWAYS rendered with `textContent` (never
`innerHTML`): the answers are the model's and the page is the
user's screen. The single exception is the canvas: the iframe's
`src` points at the daemon's own route and the month is
sanitized before it goes in. The canvas is a CODE-GENERATED
artifact (the report's numbers come from the database, computed
by the daemon), never the model's words.

## The language

The page is built per request in the config's language
(`[linguagem] lingua`, the base is `en`). Every string comes
from the same lang table the TUI uses - nothing is hardcoded in
the page. Switch the config and the next page load speaks the
other language (the browser's language plays no role: the house
has one voice per install).

## The limits (honest)

- No push: the page polls every 10 s (the house has no websocket
  surface; the phone is a reader, not a co-pilot).
- The chat is the ASK's door (one answer per question, no
  streaming): the answer arrives whole. The TUI has the
  streaming door; the web has the simplicity door.
- The history is the device's (localStorage): clearing the
  browser's data clears what the device showed (the RAW in the
  house is untouched - the conversation is not lost, only the
  device's view of it).
