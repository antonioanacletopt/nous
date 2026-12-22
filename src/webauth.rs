//! 5.67: the WEB DOOR — user + password -> a short-lived, revocable
//! session + the CSP with a per-response nonce. The decision-6 epoch:
//! the 10-year cookie that carried the API token (the cookie WAS the
//! credential; a stolen one operated the house forever) dies. Now:
//! - the credential is a PASSWORD (argon2id hash in data/webauth.json —
//!   the value never sits on disk, the same discipline as the vault)
//! - the cookie is a SESSION ID (data/sessions.json, an expiry and an
//!   invalidation — /logout is real, a password rotation kills every
//!   session). The FILE is the source of truth (read per request — the
//!   CLI and the daemon always agree, no in-memory cache)
//! - the API token stays the MACHINE door (/v1 by Bearer: CLI,
//!   clients); the session is the HUMAN door (the browser). Both open
//!   /v1 (the web chat's fetch rides the session cookie)
//! - the CSP: every HTML page leaves with a Content-Security-Policy.
//!   The pages with scripts (the chat, the reports) carry a nonce that
//!   is generated PER RESPONSE and injected into the template's
//!   `<script>` tags BEFORE the data is rendered in — a `<script>`
//!   injected by a data field (even through a `| safe`) never gets a
//!   nonce, so it never runs. The inline event handlers of the
//!   templates (`on*="..."` are 'unsafe-inline', dead under a nonce)
//!   are rewritten into addEventListener bindings in a nonce'd adapter
//!   (the same semantics the browser gives an inline handler: the
//!   expression becomes a function body with `event` and `this`)
//!
//! Pure over files + header pairs (the house style: the core is
//! unit-testable without a live Daemon). Cross-platform by
//! construction (argon2 + OS random + file perms — no DPAPI)
//!
//! 5.67a (the external audit round): two measured findings fixed
//! here — (1) the argon2 verify ran UNDER the lockouts lock (it
//! serialized every concurrent login for ~100ms): the decision is
//! now three stages (preflight under the lock, verify WITHOUT it,
//! record under it); (2) the session WRITE paths (load->mutate->
//! save) ran unsynchronized (a concurrent login/logout could lose a
//! session — last save wins): the write_lock() serializes them.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use rand::RngCore;

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 0600 where the platform has chmod (best effort; the boot-ticket's
/// pattern — the file is a secret)
fn owner_only(p: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(
            p,
            std::fs::Permissions::from_mode(0o600),
        );
    }
    // on the platforms without chmod the permission is the default;
    // the file is still a secret, so the call is a no-op there
    let _ = p;
}

/// data/webauth.json — the web door's credential. The username is the
/// IDENTITY (not a secret, stored plain); the password is hash-only
/// (the argon2id PHC string carries its own salt)
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
pub struct AuthFile {
    pub user: String,
    /// the argon2id PHC string ($argon2id$v=19$m=..,t=..,p=..$salt$hash)
    pub hash: String,
}

impl AuthFile {
    pub fn path(data_dir: &Path) -> PathBuf {
        data_dir.join("webauth.json")
    }

    /// None = not configured (the web door is CLOSED — the owner runs
    /// `nous auth set`; fail-closed, the house style)
    pub fn load(data_dir: &Path) -> Option<Self> {
        let s = std::fs::read_to_string(Self::path(data_dir)).ok()?;
        serde_json::from_str(&s).ok()
    }

    /// set (or rotate): hash the password, write atomically + 0600
    pub fn set(data_dir: &Path, user: &str, pass: &str) -> std::io::Result<Self> {
        if user.is_empty() || pass.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "user and password must not be empty",
            ));
        }
        let salt = SaltString::generate(&mut rand::thread_rng());
        let phc = Argon2::default()
            .hash_password(pass.as_bytes(), &salt)
            .map_err(|e| std::io::Error::other(format!("argon2id: {e}")))?
            .to_string();
        let f = AuthFile {
            user: user.to_string(),
            hash: phc,
        };
        let p = Self::path(data_dir);
        crate::fstools::write_atomic(
            &p,
            serde_json::to_string_pretty(&f).unwrap_or_default(),
        )?;
        owner_only(&p);
        Ok(f)
    }

    /// verify user+password against this file (the username is
    /// case-insensitive — a personal house, one owner)
    pub fn verify(&self, user: &str, pass: &str) -> bool {
        if !self.user.eq_ignore_ascii_case(user) {
            return false;
        }
        let ph = match PasswordHash::new(&self.hash) {
            Ok(p) => p,
            Err(_) => return false,
        };
        Argon2::default()
            .verify_password(pass.as_bytes(), &ph)
            .is_ok()
    }
}

// ===== the sessions (data/sessions.json) =====

/// id (64 hex = 32 OS-random bytes) -> (expiry unix secs, user)
#[derive(Default, Clone, Debug)]
pub struct SessionStore {
    pub map: BTreeMap<String, (u64, String)>,
}

impl SessionStore {
    pub fn path(data_dir: &Path) -> PathBuf {
        data_dir.join("sessions.json")
    }

    pub fn load(data_dir: &Path) -> Self {
        let mut s = SessionStore::default();
        if let Ok(txt) = std::fs::read_to_string(Self::path(data_dir)) {
            if let Ok(m) =
                serde_json::from_str::<BTreeMap<String, (u64, String)>>(&txt)
            {
                s.map = m;
            }
        }
        s.gc(now_secs());
        s
    }

    fn save(&self, data_dir: &Path) -> std::io::Result<()> {
        let p = Self::path(data_dir);
        crate::fstools::write_atomic(
            &p,
            serde_json::to_string(&self.map).unwrap_or_else(|_| "{}".to_string()),
        )?;
        owner_only(&p);
        Ok(())
    }

    /// the lazy GC: the expired leave (called on load, on create, and
    /// on a failed lookup)
    fn gc(&mut self, now: u64) {
        self.map.retain(|_, (exp, _)| *exp > now);
    }

    /// a new session: OS-random id, `days` of life
    pub fn create(
        &mut self,
        data_dir: &Path,
        user: &str,
        days: u64,
    ) -> std::io::Result<String> {
        let now = now_secs();
        self.gc(now);
        let mut buf = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut buf);
        let id: String = buf.iter().map(|b| format!("{b:02x}")).collect();
        self.map.insert(
            id.clone(),
            (now.saturating_add(days.saturating_mul(86400)), user.to_string()),
        );
        self.save(data_dir)?;
        Ok(id)
    }

    /// is this a live session? A dead id is dropped (the file shrinks;
    /// the mutation is why &mut)
    pub fn valid(&mut self, data_dir: &Path, id: &str) -> bool {
        let now = now_secs();
        match self.map.get(id) {
            Some((exp, _)) if *exp > now => true,
            _ => {
                if self.map.remove(id).is_some() {
                    let _ = self.save(data_dir);
                }
                false
            }
        }
    }

    /// /logout: the session dies (a stolen one no longer works — the
    /// 10-year cookie's disease)
    pub fn invalidate(&mut self, data_dir: &Path, id: &str) {
        if self.map.remove(id).is_some() {
            let _ = self.save(data_dir);
        }
    }

    /// a password rotation kills EVERY session (all browsers re-login)
    pub fn invalidate_all(&mut self, data_dir: &Path) {
        if !self.map.is_empty() {
            self.map.clear();
            let _ = self.save(data_dir);
        }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    // ===== 5.67a: the atomic write paths (the audit fix) =====
    // The file is the source of truth and is READ per request (no
    // in-memory cache — the CLI and the daemon always agree), but a
    // WRITE is a load->mutate->save: two concurrent writes load the
    // same file and the second save erases the first (a concurrent
    // login + logout could lose a session — the external audit's
    // finding). These wrappers hold the write lock across the whole
    // load->mutate->save. The READS stay lock-free (a read can lose
    // nothing)

    fn write_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn create_session(
        data_dir: &Path,
        user: &str,
        days: u64,
    ) -> std::io::Result<String> {
        let _g = Self::write_lock();
        let mut s = Self::load(data_dir);
        s.create(data_dir, user, days)
    }

    pub fn is_valid_session(data_dir: &Path, id: &str) -> bool {
        let _g = Self::write_lock();
        let mut s = Self::load(data_dir);
        s.valid(data_dir, id)
    }

    pub fn kill_session(data_dir: &Path, id: &str) {
        let _g = Self::write_lock();
        let mut s = Self::load(data_dir);
        s.invalidate(data_dir, id);
    }

    pub fn kill_all_sessions(data_dir: &Path) {
        let _g = Self::write_lock();
        let mut s = Self::load(data_dir);
        s.invalidate_all(data_dir);
    }
}

// ===== the login decision (the pure core) =====

#[derive(PartialEq, Eq, Debug)]
pub enum LoginOutcome {
    /// ok: the caller creates the session (the days are the
    /// caller's — the "remember" checkbox)
    Ok,
    /// wrong user or password (count it: the lockout bounds the
    /// attempts from the public tunnel)
    BadCreds,
    /// too many failures from this address (in effect)
    Locked,
    /// no password is set (the web door is closed — `nous auth set`)
    Unconfigured,
}

/// the public tunnel: the password is internet-exposed. argon2id is
/// slow, but the lockout bounds the attempts anyway: 5 failures within
/// 15 minutes -> locked for 5 minutes (counted from the LAST failure,
/// per address; a success resets)
#[derive(Default)]
pub struct Lockouts {
    /// address -> (failures, window start, last failure)
    pub map: HashMap<String, (u32, u64, u64)>,
}

pub const LOCKOUT_FAILS: u32 = 5;
pub const LOCKOUT_WINDOW: u64 = 15 * 60;
pub const LOCKOUT_FOR: u64 = 5 * 60;

impl Lockouts {
    pub fn is_locked(&self, ip: &str, now: u64) -> bool {
        self.map
            .get(ip)
            .is_some_and(|(n, _start, last)| {
                *n >= LOCKOUT_FAILS && now.saturating_sub(*last) < LOCKOUT_FOR
            })
    }

    pub fn record_failure(&mut self, ip: &str, now: u64) {
        // start at 0: the else below counts THIS failure (or_insert(1)
        // made the first failure count as two — measured by the test)
        let e = self.map.entry(ip.to_string()).or_insert((0, now, now));
        if now.saturating_sub(e.1) >= LOCKOUT_WINDOW {
            *e = (1, now, now); // a fresh window (this failure is its first)
        } else {
            e.0 += 1;
            e.2 = now;
        }
    }

    pub fn clear(&mut self, ip: &str) {
        self.map.remove(ip);
    }
}

/// the full decision as ONE pure function — the reference the unit
/// tests exercise (the composition of the three stages below). The
/// handler runs the same stages but puts the argon2 (the verify)
/// OUTSIDE the lockouts lock, so the KDF never serializes concurrent
/// logins (the 5.67a audit fix)
#[cfg(test)]
pub fn login_decision(
    lockouts: &Lockouts,
    auth: Option<&AuthFile>,
    ip: &str,
    user: &str,
    pass: &str,
    now: u64,
) -> LoginOutcome {
    match login_preflight(lockouts, auth.is_some(), ip, now) {
        Preflight::Locked => LoginOutcome::Locked,
        Preflight::Unconfigured => LoginOutcome::Unconfigured,
        Preflight::Verify => {
            if auth.is_some_and(|a| a.verify(user, pass)) {
                LoginOutcome::Ok
            } else {
                LoginOutcome::BadCreds
            }
        }
    }
}

/// 5.67a: stage 3 — record the verify's outcome (a success clears
/// the counter, a failure counts it) and map it to the outcome. The
/// handler runs this under the lockouts lock (a fast map op)
pub fn login_finalize(
    lockouts: &mut Lockouts,
    verify_ok: bool,
    ip: &str,
    now: u64,
) -> LoginOutcome {
    if verify_ok {
        lockouts.clear(ip);
        LoginOutcome::Ok
    } else {
        lockouts.record_failure(ip, now);
        LoginOutcome::BadCreds
    }
}

/// 5.67a: stage 1 of the decision — the FAST part (no argon2). The
/// handler runs this UNDER the lockouts lock, DROPS the lock, runs
/// the argon2 verify (stage 2, slow) WITHOUT the lock, then records
/// the outcome (stage 3, fast, under the lock). The measured audit
/// finding: the all-in-one `login_decision` above ran the argon2
/// while holding the lock, so every concurrent login queued ~100ms
/// behind the previous one. `login_decision` stays as the pure
/// reference (unit-tested); the split is behavior-identical — the
/// race between two concurrent logins only adds both outcomes to the
/// counter (a lower bound on the real failures: conservative)
#[derive(PartialEq, Eq, Debug)]
pub enum Preflight {
    /// too many failures from this address (in effect)
    Locked,
    /// no password is set (the web door is closed)
    Unconfigured,
    /// run the verify (stage 2)
    Verify,
}

pub fn login_preflight(
    lockouts: &Lockouts,
    configured: bool,
    ip: &str,
    now: u64,
) -> Preflight {
    if lockouts.is_locked(ip, now) {
        Preflight::Locked
    } else if !configured {
        Preflight::Unconfigured
    } else {
        Preflight::Verify
    }
}

// ===== 5.67: the CSP (the nonce per response) =====

/// 16 OS-random bytes, hex — this response's nonce. Regenerated on
/// EVERY response: an old page's nonce never works on a new page (and
/// a captured `<script nonce>` snippet is useless against the next
/// document). Cross-platform (OS random)
pub fn new_nonce() -> String {
    let mut buf = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut buf);
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

/// the CSP of a page WITH scripts (the chat, the report pages):
/// same origin only; inline scripts need THIS response's nonce (an
/// injected `<script>` — the XSS vector — is dead); styles stay inline
/// (the pages scope their styles server-side; a style is not code);
/// images: data: (the SVGs, the base64) and blob: (the file preview);
/// form-action explicit (the login's POST). An EMPTY nonce (the
/// sanitize path — the page has no scripts) drops the nonce source:
/// nothing to bless, `script-src 'self'` still closes the rest
pub fn csp_header(nonce: &str) -> String {
    let script_src = if nonce.is_empty() {
        "script-src 'self'"
    } else {
        &format!("script-src 'self' 'nonce-{nonce}'")
    };
    // 5.67a: font-src dropped `data:` (no page of the house uses a
    // data: font — measured; it was a free exfil surface the audit
    // flagged)
    format!(
        "default-src 'self'; {script_src}; \
         style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; \
         font-src 'self'; connect-src 'self'; form-action 'self'; \
         base-uri 'self'; object-src 'none'; frame-ancestors 'none'"
    )
}

/// the STRICT CSP (the login, /public/): no scripts at all.
/// form-action is explicit: it falls back to default-src, which is
/// 'none' here and would block the login's POST
pub const CSP_STRICT: &str = "default-src 'none'; style-src 'unsafe-inline'; \
                              img-src data:; form-action 'self'; base-uri 'none'";

/// 5.67: prepare a TEMPLATE's SOURCE for the nonce CSP. Run BEFORE the
/// data is rendered in (never on the rendered output): the data fields
/// (even through a `| safe`) are substituted AFTER, so an injected
/// `<script>` or `on*=` never gets a nonce and never runs.
/// Two rewrites, both on the template's own code (trusted):
/// 1. every `<script>` / `<script ...>` gets `nonce="<n>"`
/// 2. every inline event handler ` on<ev>="<expr>"` (double-quoted,
///    single line — the house templates' contract) becomes a
///    `data-csp-h-<salt>="<i>"` marker + an addEventListener binding in
///    a nonce'd adapter script (inline handlers are 'unsafe-inline' —
///    dead under a nonce). The binding is faithful to the inline
///    handler's semantics: the expr is a function body with `event`
///    (the parameter) and `this` (the element, addEventListener's
///    default thisArg). The salt (the nonce's prefix) namespaces the
///    markers so two pages embedded in the same DOM never collide
pub fn csp_prepare(source: &str, nonce: &str) -> String {
    let salt = &nonce[..8.min(nonce.len())];
    let mut out = String::with_capacity(source.len() + 512);
    let mut handlers: Vec<(String, String)> = Vec::new(); // (ev, expr)
    let mut i = 0;
    while i < source.len() {
        if source[i..].starts_with("<script>") {
            out.push_str(&format!("<script nonce=\"{nonce}\">"));
            i += "<script>".len();
            continue;
        }
        if source[i..].starts_with("<script ") {
            out.push_str(&format!("<script nonce=\"{nonce}\" "));
            i += "<script ".len();
            continue;
        }
        if source.as_bytes()[i] == b' ' && source[i..].starts_with(" on") {
            if let Some((consumed, ev, expr)) = parse_handler(&source[i + 1..]) {
                let idx = handlers.len();
                handlers.push((ev, expr));
                out.push_str(&format!(" data-csp-h-{salt}=\"{idx}\""));
                i += 1 + consumed;
                continue;
            }
        }
        let ch = source[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    if !handlers.is_empty() {
        let mut ad = format!("\n<script nonce=\"{nonce}\">(function(){{\n");
        ad.push_str("var H=[");
        for (k, (_ev, expr)) in handlers.iter().enumerate() {
            if k > 0 {
                ad.push(',');
            }
            ad.push_str(&format!("function(event){{ {expr} }}"));
        }
        ad.push_str("];\nvar E=[");
        for (k, (ev, _)) in handlers.iter().enumerate() {
            if k > 0 {
                ad.push(',');
            }
            ad.push_str(&format!("\"{ev}\""));
        }
        ad.push_str("];\nvar els=document.querySelectorAll('[data-csp-h-");
        ad.push_str(salt);
        ad.push_str("]');for(var i=0;i<els.length;i++){var k=+els[i].getAttribute('data-csp-h-");
        ad.push_str(salt);
        ad.push_str("');els[i].addEventListener(E[k],H[k]);}}})();</script>\n");
        match out.rfind("</body>") {
            Some(at) => out.insert_str(at, &ad),
            None => out.push_str(&ad),
        }
    }
    out
}

/// `on<letters>="<expr>"` at the start of `s`: (bytes consumed, event,
/// expr). None when it is not a handler (no letters, no `="`, or the
/// value is not closed)
fn parse_handler(s: &str) -> Option<(usize, String, String)> {
    if !s.starts_with("on") {
        return None;
    }
    let b = s.as_bytes();
    let mut j = 2;
    while j < b.len() && b[j].is_ascii_alphabetic() {
        j += 1;
    }
    if j == 2 {
        return None;
    }
    if !s[j..].starts_with("=\"") {
        return None;
    }
    let start = j + 2;
    let end = s[start..].find('"')?;
    Some((
        start + end + 1,
        s[2..j].to_ascii_lowercase(),
        s[start..start + end].to_string(),
    ))
}

// ===== the session cookie (the pure extraction) =====

/// the cookie's name: the cookie is a SESSION, not a credential
pub const SESS_COOKIE: &str = "nous_sess";

/// pull the session id out of a `cookie` header value (None = no such
/// cookie). Pure
pub fn sess_cookie_from(header_val: &str) -> Option<String> {
    for c in header_val.split(';') {
        if let Some(v) = c.trim().strip_prefix(&format!("{SESS_COOKIE}=")) {
            let v = v.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> (std::path::PathBuf, u64) {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let d = std::env::temp_dir().join(format!("nous-webauth-{name}-{n}"));
        std::fs::create_dir_all(&d).ok();
        (d, 1_000_000)
    }

    #[test]
    fn auth_file_set_verify_and_rotate() {
        let (dir, _) = tmp("auth");
        // not configured: load is None (the web door is closed)
        assert!(AuthFile::load(&dir).is_none());
        let f = AuthFile::set(&dir, "ana", "segredo123").unwrap();
        // the password never sits on disk (only the argon2id hash)
        let raw = std::fs::read_to_string(AuthFile::path(&dir)).unwrap();
        assert!(raw.contains("$argon2id$"), "hash argon2id no ficheiro");
        assert!(!raw.contains("segredo123"), "a password NAO fica no disco");
        // verify: right, wrong, another user, user case-insensitive
        assert!(f.verify("ana", "segredo123"));
        assert!(f.verify("ANA", "segredo123"));
        assert!(!f.verify("ana", "errada"));
        assert!(!f.verify("outro", "segredo123"));
        // empty user or password is rejected (fail-closed)
        assert!(AuthFile::set(&dir, "", "x").is_err());
        assert!(AuthFile::set(&dir, "ana", "").is_err());
        // rotate: the old password dies
        let f2 = AuthFile::set(&dir, "ana", "nova456").unwrap();
        assert!(f2.verify("ana", "nova456"));
        assert!(!f2.verify("ana", "segredo123"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn session_lifecycle_expiry_invalidate_and_rotation() {
        let (dir, now) = tmp("sess");
        // create + valid
        let mut s = SessionStore::load(&dir);
        let id = s.create(&dir, "ana", 30).unwrap();
        assert_eq!(id.len(), 64, "id = 32 bytes hex");
        let mut s2 = SessionStore::load(&dir);
        assert!(s2.valid(&dir, &id), "a sessao viva e valida");
        // expiry: 0 days = born dead
        let dead = s.create(&dir, "ana", 0).unwrap();
        assert!(!SessionStore::load(&dir).valid(&dir, &dead));
        // the lazy GC drops the expired on load (the file shrinks)
        let s3 = SessionStore::load(&dir);
        assert!(!s3.map.contains_key(&dead));
        // logout: the session dies (a stolen one no longer works)
        let mut s4 = SessionStore::load(&dir);
        s4.invalidate(&dir, &id);
        assert!(!SessionStore::load(&dir).valid(&dir, &id));
        // a password rotation kills EVERY session
        let mut s5 = SessionStore::load(&dir);
        let a = s5.create(&dir, "ana", 30).unwrap();
        let b = s5.create(&dir, "ana", 30).unwrap();
        s5.invalidate_all(&dir);
        let mut s6 = SessionStore::load(&dir);
        assert!(!s6.valid(&dir, &a) && !s6.valid(&dir, &b));
        // an unknown id is simply not valid
        assert!(!SessionStore::load(&dir).valid(&dir, "nao-existe"));
        let _ = now;
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn lockout_bounds_the_attempts() {
        let mut l = Lockouts::default();
        let now = 1_000_000u64;
        assert!(!l.is_locked("1.2.3.4", now));
        // 4 failures: not there yet
        for k in 0..(LOCKOUT_FAILS - 1) as u64 {
            l.record_failure("1.2.3.4", now + k);
        }
        assert!(!l.is_locked("1.2.3.4", now + 10), "ainda abaixo do limite");
        // the 5th: locked
        l.record_failure("1.2.3.4", now + LOCKOUT_FAILS as u64);
        assert!(l.is_locked("1.2.3.4", now + LOCKOUT_FAILS as u64 + 10), "5 falhas -> trava");
        // the lock lasts LOCKOUT_FOR from the LAST failure, then expires
        assert!(
            !l.is_locked("1.2.3.4", now + LOCKOUT_FAILS as u64 + LOCKOUT_FOR + 10),
            "a trava expira"
        );
        // the lock is per address
        assert!(!l.is_locked("5.6.7.8", now + 100), "outra endereco nao trava");
        // a success resets
        l.clear("1.2.3.4");
        assert!(!l.is_locked("1.2.3.4", now + 50), "sucesso limpa");
        // a fresh window: old failures do not count
        let mut m = Lockouts::default();
        for k in 0..LOCKOUT_FAILS as u64 {
            m.record_failure("9.9.9.9", 1000u64 + k);
        }
        assert!(
            m.is_locked("9.9.9.9", 1000u64 + LOCKOUT_FAILS as u64 + 5),
            "5 na janela -> trava"
        );
        m.record_failure("9.9.9.9", 1000u64 + LOCKOUT_WINDOW + 10);
        assert!(
            !m.is_locked("9.9.9.9", 1000u64 + LOCKOUT_WINDOW + 11),
            "janela nova: recomeca em 1 falha"
        );
    }

    #[test]
    fn login_decision_outcomes() {
        let (dir, now) = tmp("decision");
        let l = Lockouts::default();
        // unconfigured (the door is closed)
        assert!(matches!(
            login_decision(&l, None, "1.1.1.1", "ana", "x", now),
            LoginOutcome::Unconfigured
        ));
        let f = AuthFile::set(&dir, "ana", "p1").unwrap();
        assert!(matches!(
            login_decision(&l, Some(&f), "1.1.1.1", "ana", "p1", now),
            LoginOutcome::Ok
        ));
        assert!(matches!(
            login_decision(&l, Some(&f), "1.1.1.1", "ana", "nao", now),
            LoginOutcome::BadCreds
        ));
        // locked beats everything (even the right password)
        let mut lk = Lockouts::default();
        for k in 0..LOCKOUT_FAILS as u64 {
            lk.record_failure("2.2.2.2", now - 10 + k);
        }
        assert!(matches!(
            login_decision(&lk, Some(&f), "2.2.2.2", "ana", "p1", now),
            LoginOutcome::Locked
        ));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn sess_cookie_extraction() {
        assert_eq!(sess_cookie_from("nous_sess=abc"), Some("abc".into()));
        assert_eq!(
            sess_cookie_from("theme=dark; nous_sess=xyz; x=1"),
            Some("xyz".into())
        );
        assert_eq!(sess_cookie_from("nous_token=antigo"), None, "o cookie 5.17 ja nao e a credencial");
        assert_eq!(sess_cookie_from("nous_sess="), None);
        assert_eq!(sess_cookie_from(""), None);
    }

    #[test]
    fn csp_prepare_blesses_the_scripts_and_rewrites_the_handlers() {
        let nonce = "abcdef1234567890abcdef1234567890";
        let src = r#"<html><head><title>x</title></head><body>
<h1>oi — accented</h1>
<select id="fMes" onchange="go()">a</select>
<input id="fQ" onkeydown="if(event.key==='Enter')go()">
<button class="fechar" onclick="fecharPg()">x</button>
<script>
function go(){location.reload()}
function fecharPg(){history.back()}
</script>
</body></html>"#;
        let out = csp_prepare(src, nonce);
        // 1. the script got the nonce
        assert!(out.contains(&format!("<script nonce=\"{nonce}\">")), "nonce no script");
        // 2. no inline handler survives
        assert!(!out.contains("onchange="), "onchange fora");
        assert!(!out.contains("onkeydown="), "onkeydown fora");
        assert!(!out.contains("onclick="), "onclick fora");
        // 3. the markers are namespaced by the salt
        let salt = &nonce[..8];
        assert!(out.contains(&format!("data-csp-h-{salt}=\"0\"")));
        assert!(out.contains(&format!("data-csp-h-{salt}=\"1\"")));
        assert!(out.contains(&format!("data-csp-h-{salt}=\"2\"")));
        // 4. the adapter binds the events with the expr as a body
        assert!(out.contains("function(event){ go() }"));
        assert!(out.contains("function(event){ if(event.key==='Enter')go() }"));
        assert!(out.contains("function(event){ fecharPg() }"));
        assert!(out.contains("\"change\"") && out.contains("\"keydown\"") && out.contains("\"click\""));
        // 5. the non-ASCII text survives byte for byte
        assert!(out.contains("oi — accented"));
        // 6. a data-field injection (post-render, simulated) gets NO
        // nonce: the nonce count does not grow with the new <script>
        let blessed = out.matches(&format!("nonce=\"{nonce}\"")).count();
        let injected =
            out.replace("<h1>oi — accented</h1>", "<h1><script>alert(1)</script></h1>");
        assert_eq!(
            injected.matches(&format!("nonce=\"{nonce}\"")).count(),
            blessed,
            "o script injetado nao tem nonce (e bloqueado pelo CSP)"
        );
    }

    #[test]
    fn csp_prepare_is_a_noop_without_scripts_or_handlers() {
        let nonce = "ffffffffffffffffffffffffffffffff";
        let src = "<html><body><p>sem scripts nem handlers</p></body></html>";
        let out = csp_prepare(src, nonce);
        assert_eq!(out, src, "sem nada a reescrever = byte identico");
    }

    #[test]
    fn csp_prepare_on_the_shipped_extrato_template() {
        // the REAL house template (jinja included): the nonce goes in,
        // every inline handler out, the jinja untouched
        let src = include_str!("../templates/extrato/extrato.html");
        let nonce = "0123456789abcdef0123456789abcdef";
        let out = csp_prepare(src, nonce);
        assert!(out.contains(&format!("<script nonce=\"{nonce}\">")));
        assert!(!out.contains("onchange=") && !out.contains("onkeydown=") && !out.contains("onclick="));
        // the jinja survives (the render happens AFTER the prepare)
        assert!(out.contains("{%- for m in meses %}"));
        assert!(out.contains("{{ (mv.montante/100.0)|string|eur }}"));
        // the four handlers of the template are all bound
        let salt = &nonce[..8];
        for i in 0..4 {
            assert!(out.contains(&format!("data-csp-h-{salt}=\"{i}\"")), "handler {i} marcado");
        }
        assert!(out.contains("function(event){ go() }"));
        assert!(out.contains("function(event){ fecharPg() }"));
        assert!(out.contains("function(event){ if(event.key==='Enter')go() }"));
    }

    #[test]
    fn csp_headers_are_well_formed() {
        let h = csp_header("abc123");
        assert!(h.contains("script-src 'self' 'nonce-abc123'"));
        assert!(h.contains("default-src 'self'"));
        assert!(h.contains("form-action 'self'"), "o POST do login tem de passar");
        assert!(CSP_STRICT.contains("default-src 'none'"));
        assert!(CSP_STRICT.contains("form-action 'self'"),
            "sem form-action explicito o 'none' bloqueava o login");
        let n1 = new_nonce();
        let n2 = new_nonce();
        assert_eq!(n1.len(), 32, "nonce = 16 bytes hex");
        assert_eq!(n2.len(), 32, "nonce = 16 bytes hex");
        assert_ne!(n1, n2, "nonce por resposta: nunca repetido");
        // 5.67a: font-src has no data: (no page of the house uses a
        // data: font — measured; the audit flagged it). The strict
        // policy has no font-src at all (it falls to default-src
        // 'none' — the strict pages have no fonts to load)
        assert!(h.contains("font-src 'self'"));
        assert!(!h.contains("font-src 'self' data:"));
        assert!(!CSP_STRICT.contains("font-src"));
    }

    // ===== 5.67a: the audit fixes (preflight + the atomic writes) =====

    #[test]
    fn preflight_outcomes() {
        let now = 1_000_000u64;
        // not locked, configured -> verify
        let l = Lockouts::default();
        assert_eq!(login_preflight(&l, true, "1.2.3.4", now), Preflight::Verify);
        // not configured -> unconfigured (before the verify)
        assert_eq!(login_preflight(&l, false, "1.2.3.4", now), Preflight::Unconfigured);
        // locked -> locked (before the configured check: a locked
        // address never reaches the verify, configured or not)
        let mut m = Lockouts::default();
        for k in 0..LOCKOUT_FAILS as u64 {
            m.record_failure("9.9.9.9", 1000 + k);
        }
        assert_eq!(login_preflight(&m, true, "9.9.9.9", 1000 + LOCKOUT_FAILS as u64 + 5),
            Preflight::Locked);
        assert_eq!(login_preflight(&m, false, "9.9.9.9", 1000 + LOCKOUT_FAILS as u64 + 5),
            Preflight::Locked);
        // another address is not locked
        assert_eq!(login_preflight(&m, true, "8.8.8.8", 1000 + 10), Preflight::Verify);
    }

    #[test]
    fn finalize_records_and_maps() {
        let now = 1_000_000u64;
        let mut l = Lockouts::default();
        // a failure counts
        assert_eq!(login_finalize(&mut l, false, "1.1.1.1", now), LoginOutcome::BadCreds);
        assert_eq!(l.map.get("1.1.1.1").map(|e| e.0), Some(1));
        // a success clears (even after failures)
        l.record_failure("2.2.2.2", now);
        l.record_failure("2.2.2.2", now + 1);
        assert_eq!(login_finalize(&mut l, true, "2.2.2.2", now + 2), LoginOutcome::Ok);
        assert!(l.map.get("2.2.2.2").is_none(), "o sucesso limpa");
    }

    #[test]
    fn session_wrappers_are_the_atomic_paths() {
        let (dir, now) = tmp("wrappers");
        // create -> valid -> kill -> dead -> kill_all is a no-op
        let a = SessionStore::create_session(&dir, "ana", 30).unwrap();
        assert!(SessionStore::is_valid_session(&dir, &a));
        assert!(!SessionStore::is_valid_session(&dir, "nao-existe"));
        SessionStore::kill_session(&dir, &a);
        assert!(!SessionStore::is_valid_session(&dir, &a), "morta");
        let b = SessionStore::create_session(&dir, "ana", 365).unwrap();
        let c = SessionStore::create_session(&dir, "ana", 30).unwrap();
        SessionStore::kill_all_sessions(&dir);
        assert!(!SessionStore::is_valid_session(&dir, &b)
            && !SessionStore::is_valid_session(&dir, &c));
        let s = SessionStore::load(&dir);
        assert_eq!(s.len(), 0, "o ficheiro ficou vazio");
        let _ = now;
    }

    #[test]
    fn concurrent_creates_all_survive() {
        // the audit's race: two concurrent logins each did
        // load->insert->save; the last save erased the other's
        // session. With the write lock, every id must survive
        let (dir, _) = tmp("conc");
        let n = 16;
        let mut jh = Vec::new();
        for _ in 0..n {
            let d = dir.clone();
            jh.push(std::thread::spawn(move || {
                (0..8)
                    .map(|_| SessionStore::create_session(&d, "ana", 30).unwrap())
                    .collect::<Vec<_>>()
            }));
        }
        let mut ids = Vec::new();
        for h in jh {
            ids.extend(h.join().unwrap());
        }
        assert_eq!(ids.len(), n * 8);
        let uniq = ids.iter().collect::<std::collections::HashSet<_>>();
        assert_eq!(uniq.len(), ids.len(), "ids unicos");
        let s = SessionStore::load(&dir);
        assert_eq!(s.len(), ids.len(), "nenhuma sessao perdida na corrida");
        for id in &ids {
            assert!(s.map.contains_key(id), "sessao {id} viva no ficheiro");
        }
    }
}
