# The tunnel (the phone's door)

The daemon owns the Cloudflare tunnel (build 5.18). You configure
once, and the house keeps the door open on its own: when the daemon
starts, the tunnel starts; when a child dies, it is respawned; when
the daemon stops, the child is cleaned up.

## What it is

A *named* Cloudflare tunnel. Cloudflare's edge connects OUT to the
`cloudflared` process (no inbound port, no router config). The edge
knows your hostname; the hostname forwards to
`127.0.0.1:8642` (the daemon), set up in the Cloudflare dashboard.

The daemon spawns `cloudflared` as a child process and supervises
it (the same thread model as everything else in the house):

- start: the daemon starts `cloudflared` once at boot
- watch: if the child dies, the supervisor respawns it after 5 s
- self-healing (5.20): a process ALIVE is not a door OPEN. The
  child can live for hours with zero edge connection (QUIC stuck
  retrying on a network that blocks UDP). Every 30 s the supervisor
  reads the child's own metrics (the `cloudflared_tunnel_ha_
  connections` gauge on a local port, bound by the child's
  `TUNNEL_METRICS` env var): connected = all good; alive but NOT
  connected for 7 minutes = the supervisor kills the child and the
  normal respawn path takes over. The 7 minutes sit above the worst
  measured cold start (~5 min), so a normal start never trips it
- missing binary: the supervisor retries every 30 s (the tunnel
  is fail-soft: no tunnel, no error, the daemon keeps running)
- no token: the tunnel simply does not start (fail-soft)
- orphan cleanup: on boot, if a pid file points at a dead
  `cloudflared` (a crash that outlived the daemon's kill), the
  supervisor kills the orphan before starting its own child
- the code is the SAME on Windows and Linux (the platform
  difference is one liveness probe: `tasklist` on Windows,
  `kill -0` on POSIX)

## Configuration

```toml
[tunnel]
# the cloudflared binary. Absolute (the simple case) or relative
# (resolved against the data dir, %LOCALAPPDATA%\Nous\data or
# ~/.local/share/nous)
binary = "C:\Users\you\Programs\nous\cloudflared.exe"

# the tunnel's token (the output of `cloudflared tunnel run
# <name>` in a terminal, or the "token" the dashboard shows).
# Absolute or relative to the data dir. No token = no tunnel
# (the daemon runs fine without it).
token_file = "cloudflared-nexus-token.txt"

# the LOCAL port where cloudflared exposes its own metrics (the
# self-healing's health watch reads it). Local only, default 8643.
# metrics_port = 8643
```

Get the binary and the token (once, on any machine that has
Cloudflare access):

```
# install cloudflared (once)
# Windows: the installer, or the cloudflared-windows-amd64.exe
# binary in the folder you point [tunnel].binary at
# Linux: the .deb/.rpm, or the cloudflared-linux-amd64 binary

# create the tunnel + the hostname (once, in the dashboard or CLI)
cloudflared tunnel login
cloudflared tunnel create <name>
# in the dashboard: add a public hostname <sub>.<your-domain>
# -> http://127.0.0.1:8642
# copy the token it shows (or: cloudflared tunnel route dns
# <name> <sub>.<your-domain>)
```

Save the token to the data dir and point `token_file` at it.
The token is a secret: it opens the tunnel, never commit it.

## The files (data dir)

| file         | what it is                                          |
| ------------ | --------------------------------------------------- |
| `tunnel.json`| the supervisor's state (the child's pid + since)    |
| `tunnel.pid` | the child's pid (the orphan cleanup reads it)       |
| `tunnel.log` | cloudflared's own log (it is spawned with `--logfile` and `--no-autoupdate`) |

The daemon's log (`data/daemon.log`) carries the supervisor's
line per event: `tunnel: cloudflared started (pid N)`,
`tunnel: cloudflared exited (code N) - respawn in 5s`,
`tunnel: the orphan cloudflared was killed (pid N)`, and (5.20)
`tunnel: alive but no connection to the edge for Ns (pid N) -
killing to respawn (self-healing)` when the health watch kills a
frozen child.

The panel (the TUI's panel and the web's sidebar) shows one line:
`tunel: ativo (pid N)` / `tunnel: up (pid N)` when the child is
alive, `tunel: fora (a reiniciar)` / `tunnel: down (respawning)`
when it died and the 5 s respawn has not landed yet.

## Measured behavior (know before you panic)

- **Cold start is 3-4 minutes on a network that blocks UDP.**
  cloudflared prefers QUIC (UDP); when the network blocks UDP it
  fails ~8 dials and then falls back to http2 internally. You see
  the child alive but the edge connection appears only a few
  minutes in. This is normal, not a bug.
- **"initial tunnel connection failed -> Initiating shutdown"
  (exit code 1) during restarts.** When a new child is spawned
  while the edge still holds the dying instance's connection
  slots, the new child can exit 1. The supervisor's 5 s respawn
  lands on a clean window and the tunnel converges. Stability is
  "the edge has >= 1 connection AND /health answers 200", not
  "zero exit-1 lines in the log".
- **A "1033" (no route to edge) used to need a hand: kill the
  child.** The child was alive but stuck retrying QUIC only, and
  the old supervisor only saw process DEATH. Since 5.20 the
  health watch sees it: the child is killed after 7 minutes
  without an edge connection and the tunnel converges on its own
  (worst case ~7 min + the cold start). If it happens, you can
  still kill the child yourself to skip the wait.
- **The tunnel code is the phone's door, not a fast lane.** It
  exists so the phone/tablet can reach the web page and the API
  over the public hostname; the local flows (CLI, TUI, curl)
  never touch it.

## The public door

With the tunnel up, the public hostname serves the house:

- `https://<sub>.<your-domain>/` - the login page (then the web
  page, see `docs/web.md`)
- `https://<sub>.<your-domain>/health` - the public probe
- `https://<sub>.<your-domain>/v1/*` - the API, token-gated

Everything behind the hostname is the SAME daemon as
`http://localhost:8642` (same token, same RAW, same sessions).
