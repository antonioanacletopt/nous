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

- **the chat** - POST `/v1/ask-stream` with the web's context
  (the TUI's own door, build 5.19b). The same baby, the same RAW,
  the same sessions as the CLI/TUI: a conversation started on the
  phone is visible in the TUI and vice versa. The events arrive
  live (the tools run, the subagents) and the final event carries
  the answer (with the canvas's pointer, when there is one).
  "thinking..." / "a pensar..." while the house thinks; one
  question at a time on the door.
- **the stop** - while the ask runs, the send button becomes
  "stop" (the Esc key works from anywhere on the page). It posts
  `/v1/cancel` with the ask's id and leaves; the daemon aborts the
  ask (the pending approvals roll back, nothing is stored as a
  normal turn).
- **the approval's cards** - the events the daemon asks the human
  about are shown in the page: the shell's authorization
  (yes/always/no), the diff's review (approve/reject, the file's
  diff in the card), the tool's approval (the server's own
  choices + reject). Before 5.19b the buffered page could not
  see them (the file reviews were auto-approved, the approval's
  tools were refused); now the human decides, on the phone.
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
  10 s, drawn with the TUI's colors (5.19e): the label dim, the
  value in the state's color (green = ok/idle, red = down, yellow
  = attention). Hidden by default on narrow screens; the header's
  button (`painel` / `panel`) toggles it. One render, zero
  duplication: the daemon feeds the web with the same payloads
  the TUI polls, the same line builder and the same tone decision
  (`tui::panel_row`, shared by both skins).
- **`/novo` (the new session)** - the web has no project: it
  talks to the GLOBAL session (the asks carry no cwd). The
  header's button (`novo` / `new`) restarts that conversation in
  the daemon (the model stops seeing the previous turns) and
  clears the browser's history and the canvas (the old report is
  the old conversation, 5.19d). The TUI's `/novo` is per-project
  (it needs a cwd); the web's is the global one.
- **the canvas (the report's door)** - when the ask's reply
  carries an artifact, the page renders it in a section below
  the chat. The first artifact is the month's financial report:
  the reply carries a small pointer (`{"tipo":"relatorio",
  "mes":"2026-12"}`), and the page loads the report in an iframe
  from the daemon's own route (`/v1/financas/relatorio?mes=`).

## The commands (the TUI's door, in the browser)

A line that starts with `/` is a command, not a question (build
5.19d). The words are typed, not translated: the EN and PT
aliases both work (`/new` = `/novo`); the help's lines are in the
page's language. `/ajuda` (or `/help`, or a bare `/` + Enter)
shows the menu:

| command | what it does |
| --- | --- |
| `/ajuda` | the menu (this list) |
| `/novo` | new session: the daemon's global marker moves to now, the chat and the canvas clear |
| `/cancelar` | stop the ask that is running (the same as the stop button / the Esc) |
| `/mcp` | the servers' states (name, ok/paused/down, the tools' count) |
| `/mcp on <nome>` / `/mcp off <nome>` | the runtime switch of a server: its tools leave (and come back to) the model's hands. Ephemeral by design - the config is the source of truth at the next start. The web's `/mcp off` is the way to turn a server off without touching the config |
| `/sessoes` | the conversations' list: the segments between the saved markers, newest first, with the count and the first question |
| `/sessao <n>` | reopen conversation `n`: the daemon's marker moves back to that segment's start (the asks continue from there) and the browser restores the segment's turns on the screen |

The doors: `/v1/mcp` (GET = states, POST = the switch),
`/v1/sessoes` (GET = the list), `/v1/sessao` (POST = the
restore). The markers the `/novo` and the restore save live in
`data/sessoes.json` (the 20 most recent; the RAW keeps the whole
history).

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

- No push for the panel and the alerts: the page polls every 10 s
  (the house has no websocket surface; the phone is a reader, not
  a co-pilot). The chat IS streamed (5.19b) - the events travel
  as they happen.
- The MCP's switch is ephemeral: a `/mcp off` lives until the
  daemon's next start (the config wins - the switch is a
  convenience, not an edit).
- Reopening a conversation moves the marker back: the asks after
  the reopen continue that conversation (the model sees the old
  segment and what came after it as context). The RAW is
  append-only: nothing is ever cut.
- The history is the device's (localStorage): clearing the
  browser's data clears what the device showed (the RAW in the
  house is untouched - the conversation is not lost, only the
  device's view of it).
