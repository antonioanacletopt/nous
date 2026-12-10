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

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// the state file's name (in the data dir)
pub const STATE_FILE: &str = "tunnel.json";
/// the pid file's name (in the data dir): the orphan's cleanup at
/// the next start
pub const PID_FILE: &str = "tunnel.pid";
/// cloudflared's own log (managed by --logfile; the daemon log keeps
/// only the lifecycle lines)
pub const TUNNEL_LOG: &str = "tunnel.log";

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
    let _ = std::fs::write(data_dir.join(STATE_FILE), v.to_string());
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

/// the supervisor loop: spawn, watch, respawn. Runs in its own
/// thread (the daemon's run() starts it, like the keep-warm).
/// `stop` = the clean-exit flag (kill the child and leave; the pid
/// file's cleanup covers the hard-kill case at the next start)
pub fn manage(
    binary: &str,
    token_file: &str,
    data_dir: &Path,
    log_path: &Path,
    stop: &AtomicBool,
) {
    let log = |m: &str| crate::daemon::append_log(log_path, m);
    let tp = token_path(token_file, data_dir);
    if !tp.is_file() {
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
        let spawn = Command::new(binary)
            .args([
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
                // the token by FILE (never in the argument line —
                // the process list must not leak it)
                "--token-file",
                tp.to_str().unwrap_or_default(),
            ])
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
        let _ = std::fs::write(data_dir.join(PID_FILE), pid.to_string());
        write_state(data_dir, &state_json("ativo", pid, since));
        log(&format!("tunnel: cloudflared started (pid {pid})"));
        let code = child.wait().map(|s| s.code().unwrap_or(-1)).unwrap_or(-1);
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
    fn my_own_pid_is_alive_and_a_million_pid_is_not() {
        assert!(pid_alive(std::process::id()));
        // a pid that cannot be ours (the windows' max is far below;
        // on unix a 8-digit collision would need 50M live processes)
        assert!(!pid_alive(4_999_999));
    }
}
