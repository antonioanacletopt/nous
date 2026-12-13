# Web libraries served by the daemon

The web chat renders Mermaid diagrams with this library, served by the
daemon itself (`GET /static/mermaid.js`), never from a CDN: the page
works offline and no third party sees the chat.

| File | Library | Version | License |
|---|---|---|---|
| `mermaid.min.js` | Mermaid (dist/mermaid.min.js) | 11.17.2 | MIT (`mermaid.LICENSE`) |

To update: download `https://cdn.jsdelivr.net/npm/mermaid@<version>/dist/mermaid.min.js`
and its `LICENSE`, then change the version here and in
`src/daemon/web.rs` (`MERMAID_VERSION`).
