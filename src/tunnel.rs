//! 5.18: the daemon manages the Cloudflare tunnel as a CHILD process —
//! the phone's door. The same code runs on Windows and on Linux (the
//! house's requirement: the system must work on both, no platform
//! fork). cloudflared holds the standing connection to the Cloudflare
//! edge; the daemon spawns it at start, watches it, and respawns it
//! if it dies (a power event, a crash). Before 5.18 the tunnel had
//! no owner: it died with the process and nothing brought it back
//! (the 1033 the user saw after the overnight sleep).
//!
//! The token is a FILE (data dir by default): the secret stays in
//! one place, never in the config, never in git, never in the
//! process' argument line (--token-file, not --token).
//!
//! Fail-soft everywhere: no token file, no binary, a spawn failure =
//! the daemon continues WITHOUT the tunnel (a log line says why).
//! The state is written to data/tunnel.json (the panel's line + the
//! manual's "how is the tunnel?" = one file read, zero model).
//!
//! The orphan: a deploy KILLs the daemon (not the child). At the
//! next start the pid file (data/tunnel.pid) points to the previous
//! daemon's cloudflared; it is killed before the new one spawns
//! (one child, one owner, always).
//!
//! 5.20 (the self-healing): a process ALIVE is not a tunnel OPEN.
//! The child can live for hours with zero connection to the edge
//! (QUIC stuck retrying behind a network that blocks UDP — the 1033
//! the operator had to fix twice by hand: kill the child, let the
//! supervisor respawn it). The watch now reads cloudflared's own
//! metrics (a LOCAL port, the `TUNNEL_METRICS` env var — the
//! `--metrics` flag of this version is silently ignored before the
//! subcommand and rejected after it, MEASURED):
//! `cloudflared_tunnel_ha_connections N` = N active connections to
//! the edge. Alive but N == 0 for STUCK_SECS = kill the child, the
//! SAME respawn path takes over.
//!
//! 5.24 (the protocol): this machine's UDP egress to the edge is
//! dropped (MEASURED: 1000+ "failed to dial to edge with quic:
//! timeout" before every http2 fallback) — with the default
//! protocol (auto: QUIC first) every cold start pays a ~5 MIN
//! QUIC retry window, during which the public door returns 502
//! (the browser's "erro de ligacao", MEASURED on a probe right
//! after a restart). The spawn now forces `--protocol http2`
//! (TCP only): MEASURED cold start = 1s, no 502 window, no UDP
//! dependency. (Older cloudflareds spelled the same as --no-quic;
//! this version has --protocol {auto,quic,http2}.)

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// 5.48: the tunnel token's vault id (`tunnel:token`): the value
/// lives encrypted; the plaintext file is migrated away on the
/// first run
pub const TUNNEL_SECRET_ID: &str = "tunnel:token";

/// the state file's name (in the data dir)
pub const STATE_FILE: &str = "tunnel.json";
/// the pid file's name (in the data dir): the orphan's cleanup at
/// the next start
pub const PID_FILE: &str = "tunnel.pid";
/// cloudflared's own log (managed by --logfile; the daemon log keeps
/// only the lifecycle lines)
pub const TUNNEL_LOG: &str = "tunnel.log";
/// 5.20: the default local metrics port (config [tunnel] can move it)
pub const METRICS_PORT_DEFAULT: u16 = 8643;
/// 5.20: how often the health watch polls (child death + metrics)
pub const HEALTH_POLL_SECS: u64 = 30;
/// 5.20: alive-but-not-connected for this long = kill and respawn.
/// 5.24: with --protocol http2 the worst measured cold start is
/// SECONDS (1s, TCP direct) — the ~5 min QUIC window that set the
/// old 420 is gone; 120s covers any transient network blip and
/// keeps the self-healing fast (a stuck child still never lives
/// for hours, the 1033's mode)
pub const STUCK_SECS: u64 = 120;

/// the token file's path: an absolute path as configured; a
/// relative one = against the data dir. Pure, testable.
pub fn token_path(token_file: &str, data_dir: &Path) -> PathBuf {
    let p = PathBuf::from(token_file);
    if p.is_absolute() {
        p
    } else {
        data_dir.join(p)
    }
}

/// 5.20: the metrics' listen address (local only — the port never
/// leaves the machine). Pure, testable. An ADDRESS, not a url:
/// cloudflared's `TUNNEL_METRICS` env var binds it
/// (`net.Listen` semantics, default `localhost:0`)
pub fn metrics_addr(port: u16) -> String {
    format!("127.0.0.1:{port}")
}

/// 5.20: the PURE decision (no network, testable): does
/// cloudflared's metrics body say "connected to the edge"?
/// `cloudflared_tunnel_ha_connections N` = N active connections to
/// the edge (the gauge this cloudflared version exposes); N >= 1 =
/// connected. A missing metric or an unreadable body = NOT
/// connected: the fail direction is the safe one (a normal start is
/// covered by the STUCK_SECS threshold, and the metrics come up in
/// the first seconds)
pub fn tunnel_healthy(metrics_body: &str) -> bool {
    metrics_body.lines().find_map(|line| {
        let mut it = line.split_whitespace();
        if it.next() == Some("cloudflared_tunnel_ha_connections") {
            it.next().and_then(|v| v.parse::<f64>().ok())
        } else {
            None
        }
    })
    .map(|v| v >= 1.0)
    .unwrap_or(false)
}

/// 5.20: the metrics' health, fetched (one local GET to the
/// `/metrics` route, 5s timeout; any failure = not connected, the
/// caller's threshold decides)
fn fetch_healthy(port: u16) -> bool {
    let Ok(client) = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
    else {
        return false;
    };
    let url = format!("http://{}/metrics", metrics_addr(port));
    let Ok(body) = client.get(url).send().and_then(|r| r.text()) else {
        return false;
    };
    tunnel_healthy(&body)
}

/// the state object (the panel reads it; the reader is fail-soft)
pub fn state_json(state: &str, pid: u32, since: i64) -> serde_json::Value {
    serde_json::json!({"estado": state, "pid": pid, "desde": since})
}

/// the CURRENT state (read for /v1/stats — the panel's line).
/// Fail-soft: no file / corrupt = Null (no tunnel configured)
pub fn state(data_dir: &Path) -> serde_json::Value {
    match std::fs::read_to_string(data_dir.join(STATE_FILE)) {
        Ok(t) => serde_json::from_str(&t).unwrap_or(serde_json::Value::Null),
        Err(_) => serde_json::Value::Null,
    }
}

fn write_state(data_dir: &Path, v: &serde_json::Value) {
    // 5.60: ATOMIC (tmp + rename). A hard kill mid-write used to leave a
    // half-written state file that `state()` read as Null — the panel
    // showed "no tunnel" for a tunnel that was running
    let _ = crate::fstools::write_atomic(&data_dir.join(STATE_FILE), v.to_string());
}

/// is the pid alive? (a small probe, cross-platform). MEASURED on
/// windows: tasklist exits 0 even when the filter matches NOTHING
/// (the "INFO: No tasks" line goes to stdout, unquoted) — so the
/// answer comes from the output: a match is ONE CSV row (quoted
/// fields, so it contains `","`), no match is only the INFO line
pub fn pid_alive(pid: u32) -> bool {
    probe(pid)
}

#[cfg(windows)]
fn probe(pid: u32) -> bool {
    let Ok(o) = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .output()
    else {
        return false;
    };
    o.status.success() && String::from_utf8_lossy(&o.stdout).contains("\",\"")
}

#[cfg(not(windows))]
fn probe(pid: u32) -> bool {
    match Command::new("kill").args(["-0", &pid.to_string()]).output() {
        Ok(o) => o.status.success(),
        Err(_) => false,
    }
}

/// kill the pid (best effort: a SIGTERM on unix, a hard kill on
/// windows). The caller already knows the pid is alive
fn pid_kill(pid: u32) {
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .output();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("kill").arg(pid.to_string()).output();
    }
}

/// the orphan's cleanup: the previous daemon's child (a deploy KILLs
/// the daemon but not the child). The pid file points to it; kill it
/// and remove the file. A missing/invalid file = nothing to do
fn clean_orphan(data_dir: &Path, log: &dyn Fn(&str)) {
    let p = data_dir.join(PID_FILE);
    let Ok(txt) = std::fs::read_to_string(&p) else {
        return;
    };
    match txt.trim().parse::<u32>() {
        Ok(pid) if pid_alive(pid) => {
            pid_kill(pid);
            log(&format!("tunnel: the orphan cloudflared was killed (pid {pid})"));
        }
        Ok(_) => {}
        Err(_) => {}
    }
    let _ = std::fs::remove_file(&p);
}

/// 5.20: the health watch — the gap the old supervisor could not
/// see. Polls every HEALTH_POLL_SECS while the child lives:
/// process death = the same exit path as before; alive but
/// not connected to the edge for STUCK_SECS = kill the child (the
/// loop's respawn takes over — the action the operator was doing
/// by hand in both 1033 incidents). `stop` = clean exit: kill the
/// child and return without respawning
fn wait_healthy(
    child: &mut std::process::Child,
    pid: u32,
    metrics_port: u16,
    stop: &AtomicBool,
    log: &dyn Fn(&str),
) -> i32 {
    let code = |c: &mut std::process::Child| {
        c.wait().map(|s| s.code().unwrap_or(-1)).unwrap_or(-1)
    };
    let mut last_ok = crate::raw::now_ts();
    loop {
        for _ in 0..HEALTH_POLL_SECS {
            if stop.load(Ordering::Relaxed) {
                pid_kill(pid);
                return code(child);
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        if let Some(s) = child.try_wait().ok().flatten() {
            return s.code().unwrap_or(-1);
        }
        let now = crate::raw::now_ts();
        if fetch_healthy(metrics_port) {
            last_ok = now;
            continue;
        }
        // 5.60: saturating (a clock step backwards made `now - last_ok`
        // a raw i64 subtraction: underflow = a panic in debug, a wrap in
        // release). The stuck window is measured from the last healthy
        // poll; a backwards step just resets the window, it never kills
        let since_ok = now.saturating_sub(last_ok);
        if since_ok >= STUCK_SECS as i64 {
            log(&format!(
                "tunnel: alive but no connection to the edge for {}s (pid {pid}) - killing to respawn (self-healing)",
                since_ok
            ));
            pid_kill(pid);
            return code(child);
        }
    }
}

/// the supervisor loop: spawn, watch, respawn. Runs in its own
/// thread (the daemon's run() starts it).
/// `stop` = the clean-exit flag (kill the child and leave; the pid
/// file's cleanup covers the hard-kill case at the next start)
///
/// 5.20: the watch is the HEALTH watch (`wait_healthy`), not just
/// process death — see the module doc
pub fn manage(
    binary: &str,
    token_file: &str,
    data_dir: &Path,
    log_path: &Path,
    metrics_port: u16,
    stop: &AtomicBool,
    // 5.48: the vault — the tunnel token lives in it (`tunnel:token`);
    // the plaintext file is migrated away on the first run and the
    // spawn then uses the TUNNEL_TOKEN env (never the arg line, and
    // no file at all while the child runs)
    vault: Option<Arc<crate::secrets::SecretStore>>,
) {
    let log = |m: &str| crate::daemon::append_log(log_path, m);
    let tp = token_path(token_file, data_dir);
    // 5.48: the migration (once): the file's value goes to the
    // vault and the file is removed; after that the spawn carries
    // the token in the env only
    if let Some(v) = vault.as_ref() {
        if !v.retrieve(TUNNEL_SECRET_ID).map(|o| o.is_some()).unwrap_or(false) {
            if let Ok(t) = std::fs::read_to_string(&tp) {
                let t = t.trim().to_string();
                if !t.is_empty() && v.store_scoped(TUNNEL_SECRET_ID, "", &t).is_ok() {
                    let _ = std::fs::remove_file(&tp);
                    log("tunnel: the token moved to the vault (the plaintext file removed)");
                }
            }
        } else if tp.is_file() {
            let _ = std::fs::remove_file(&tp);
        }
    }
    // the vault-first token: Some = the spawn uses TUNNEL_TOKEN
    let vault_token = vault
        .as_ref()
        .and_then(|v| v.retrieve(TUNNEL_SECRET_ID).ok().flatten())
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    if vault_token.is_none() && !tp.is_file() {
        log(&format!(
            "tunnel: no token file ({}) - the daemon continues \
without the tunnel (the phone's door is closed)",
            tp.display()
        ));
        return;
    }
    let log_file = data_dir.join(TUNNEL_LOG);
    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        clean_orphan(data_dir, &|m| log(m));
        let mut cmd = Command::new(binary);
        cmd.args([
                // MEASURED: --logfile/--no-autoupdate are GLOBAL
                // flags — after the subcommand cloudflared refuses
                // ("flag provided but not defined: -logfile", exit 0
                // after the usage line). Globals FIRST, always
                "--no-autoupdate",
                // the daemon is the owner of the child's life cycle:
                // a self-update's self-restart would break it
                // (updates = the user's act, see the manual)
                "--logfile",
                log_file.to_str().unwrap_or_default(),
                "tunnel",
                "run",
                // 5.24: TCP only (no QUIC). This machine's UDP egress
                // to the edge is dropped: with the default (auto =
                // QUIC first) every cold start burned a ~5 MIN retry
                // window of 502s at the public door. MEASURED with
                // http2: connected in 1s, zero QUIC attempts
                "--protocol",
                "http2",
                // the token by FILE (never in the argument line —
                // the process list must not leak it). 5.48: with the
                // vault the token goes in the env instead (TUNNEL_TOKEN)
            ]);
        if let Some(t) = &vault_token {
            cmd.env("TUNNEL_TOKEN", t);
        } else {
            cmd.args(["--token-file", tp.to_str().unwrap_or_default()]);
        }
        // 5.20: the health watch reads the child's own metrics
        // (a local port only). BY ENV VAR, not by flag: the
        // --metrics flag is silently ignored before the
        // subcommand and refused after it in this version
        // (MEASURED); the env var binds it for real
        cmd.env("TUNNEL_METRICS", metrics_addr(metrics_port));
        let spawn = cmd
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        let mut child = match spawn {
            Ok(c) => c,
            Err(e) => {
                log(&format!(
                    "tunnel: cloudflared did not start ({binary}): {e} - \
retry in 30s (the manual says where it must be)",
                ));
                write_state(data_dir, &state_json("fora", 0, 0));
                for _ in 0..30 {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
                continue;
            }
        };
        let pid = child.id();
        let since = crate::raw::now_ts();
        // 5.60: atomic (a torn pid file = a stale pid the cleanup
        // could kill — or a dead pid it thinks is alive)
        let _ = crate::fstools::write_atomic(&data_dir.join(PID_FILE), pid.to_string());
        write_state(data_dir, &state_json("ativo", pid, since));
        log(&format!("tunnel: cloudflared started (pid {pid})"));
        // 5.20: the watch = process death OR alive-but-disconnected
        // (the self-healing); the exit handling below is the same
        // path for both
        let code = wait_healthy(&mut child, pid, metrics_port, stop, &|m| log(m));
        if stop.load(Ordering::Relaxed) {
            let _ = std::fs::remove_file(data_dir.join(PID_FILE));
            return;
        }
        log(&format!(
            "tunnel: cloudflared exited (code {code}) - respawn in 5s"
        ));
        write_state(data_dir, &state_json("fora", 0, 0));
        let _ = std::fs::remove_file(data_dir.join(PID_FILE));
        for _ in 0..5 {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_path_relative_goes_to_the_data_dir() {
        let p = token_path("cloudflared-nexus-token.txt", Path::new("/x/data"));
        assert_eq!(p, PathBuf::from("/x/data/cloudflared-nexus-token.txt"));
    }

    #[test]
    fn token_path_absolute_stays() {
        #[cfg(windows)]
        let p = token_path("C:\\x\\t.txt", Path::new("/x/data"));
        #[cfg(not(windows))]
        let p = token_path("/x/t.txt", Path::new("/x/data"));
        assert!(p.is_absolute());
        assert!(!p.to_string_lossy().contains("/x/data"));
    }

    #[test]
    fn the_state_json_has_the_fields_the_panel_reads() {
        let v = state_json("ativo", 42, 1700);
        assert_eq!(v["estado"], "ativo");
        assert_eq!(v["pid"], 42);
        assert_eq!(v["desde"], 1700);
    }

    #[test]
    fn the_metrics_addr_is_a_local_address() {
        assert_eq!(metrics_addr(8643), "127.0.0.1:8643");
    }

    #[test]
    fn the_health_reads_the_metrics_body() {
        // a real 2026.12.0 body (the edge sees the child)
        let ok = "# HELP cloudflared_tunnel_ha_connections Number of active ha connections\n\
                  # TYPE cloudflared_tunnel_ha_connections gauge\n\
                  cloudflared_tunnel_ha_connections 4\n\
                  cloudflared_tunnel_total_requests 12\n";
        assert!(tunnel_healthy(ok));
    }

    #[test]
    fn the_health_is_not_when_the_edge_sees_nothing() {
        let stuck = "cloudflared_tunnel_ha_connections 0\n";
        assert!(!tunnel_healthy(stuck));
    }

    #[test]
    fn the_health_is_not_when_the_metric_is_missing_or_garbage() {
        assert!(!tunnel_healthy(""));
        assert!(!tunnel_healthy("some other_metric 1\n"));
        assert!(!tunnel_healthy(
            "cloudflared_tunnel_ha_connections notanumber\n"
        ));
    }

    #[test]
    fn the_similarly_named_lines_do_not_fool_the_health() {
        // the _total_requests line shares the name prefix; only the
        // ha_connections line counts
        let body = "cloudflared_tunnel_total_requests 99\n";
        assert!(!tunnel_healthy(body));
    }

    #[test]
    fn my_own_pid_is_alive_and_a_million_pid_is_not() {
        assert!(pid_alive(std::process::id()));
        // a pid that cannot be ours (the windows' max is far below;
        // on unix a 8-digit collision would need 50M live processes)
        assert!(!pid_alive(4_999_999));
    }
}
