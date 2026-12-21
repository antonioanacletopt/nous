/// Secrets (v8 + upgrade 6.7): values stay encrypted at rest
/// (AES-256-GCM preserved) and NEVER enter the LLM context or the RAW.
/// The graph only keeps the claim's metadata (kind=secret); the value
/// lives in data/secrets.enc. In the claim's context only the
/// description appears; when the user asks for the value, the model
/// returns the token [[SEGREDO:cID]] and the daemon/CLI substitutes it
/// locally.
///
/// 6.7 (RAG plan; [D: secrets_service.py]):
/// - master passphrase (OPTIONAL): the key is ARGON2ID(passphrase,
///   salt) and the salt lives IN THE GRAPH (claim "vault-salt",
///   kind=vault — the salt is public by design; only the passphrase
///   is secret). Without a passphrase, v8 behavior continues (random
///   key in data/secret.key, always unlocked) — the house works as
///   before until the user chooses to protect the vault.
/// - 30-minute session, fail-closed on restart: in passphrase mode
///   the derived key only exists in the daemon's memory; the daemon
///   comes back up LOCKED (the ask fails with a clear message;
///   nothing leaks).
/// - zero info-leak before auth: /v1/vault and /v1/secrets only
///   return metadata; the unlock error is generic (it does not say
///   how many secrets there are or which ones).
/// - per-domain scoping with global fallback: a secret only resolves
///   in the context of its domain (or in any context, if it is
///   global); the "desconhecido" context is allowed (the house owner).
/// - audit: last_access + count on every explicit retrieval.
/// - rotation = re-encrypt EVERYTHING with a new salt (or a new key,
///   in random mode).
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{anyhow, Result};
use argon2::password_hash::{PasswordHasher, SaltString};
use argon2::Argon2;
use base64::Engine;
use rand::RngCore;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

pub const TOKEN_OPEN: &str = "[[SEGREDO:";
pub const TOKEN_CLOSE: &str = "]]";
/// 6.7: session duration (seconds) — 30min (the reference uses 1800s)
pub const SESSION_TTL_SECS: i64 = 1800;
/// 6.7: the graph claim that stores the salt (public)
pub const SALT_CLAIM_ID: &str = "vault-salt";
/// 6.7: integrity entry (known plaintext) to validate the unlock —
/// prevents guessing the passphrase against an empty vault
const CHECK_ID: &str = "__vault_check__";
const CHECK_PLAINTEXT: &str = "nous-vault-ok";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultMode {
    /// v8: random key in data/secret.key (always unlocked)
    Random,
    /// 6.7: key = argon2id(passphrase, salt in the graph); 30-min session
    Passphrase,
}

/// Vault entry: encrypted value + scope + audit. The new fields have
/// defaults: v8 files (id+enc only) open as-is.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
struct Entry {
    id: String,
    /// base64(nonce 12 || ciphertext)
    enc: String,
    /// 6.7: scope (claim domain; empty = global)
    #[serde(default)]
    domain: String,
    /// 6.7: audit
    #[serde(default)]
    pub last_access: i64,
    #[serde(default)]
    pub access_count: u32,
}

/// 6.7: public metadata (the value NEVER leaves here)
#[derive(Clone, Debug)]
pub struct SecretMeta {
    pub id: String,
    pub domain: String,
    pub last_access: i64,
    pub access_count: u32,
}

pub struct SecretStore {
    path: std::path::PathBuf,
    key_path: std::path::PathBuf,
    mode: Mutex<VaultMode>,
    /// the active key (random: the one from the file; passphrase: the one
    /// derived at the last successful unlock)
    enc: Mutex<Aes256Gcm>,
    /// 6.7: session validity (epoch secs; 0 = none)
    session_until: Mutex<i64>,
    /// 5.48: one map write at a time (the load+save pair is not
    /// atomic: two concurrent writers — the google servers'
    /// refresh rotations — would lose one)
    map_lock: Mutex<()>,
}

impl SecretStore {
    /// v8: random key in data/secret.key (created on first use).
    /// Always unlocked — the factory mode of the house.
    pub fn open(data_dir: &Path) -> Result<Self> {
        let key_path = data_dir.join("secret.key");
        let enc = if key_path.exists() {
            let hex = std::fs::read_to_string(&key_path)
                .map_err(|e| anyhow!("secret key: {e}"))?;
            let key = decode_hex(hex.trim())
                .ok_or_else(|| anyhow!("{}", crate::lang::ct("chave_invalida")))?;
            Aes256Gcm::new_from_slice(&key).map_err(|e| anyhow!("secret key: {e}"))?
        } else {
            let mut key = [0u8; 32];
            rand::thread_rng().fill_bytes(&mut key);
            let mut s = String::with_capacity(64);
            for b in key {
                s.push_str(&format!("{:02x}", b));
            }
            std::fs::write(&key_path, s).map_err(|e| anyhow!("gravar secret key: {e}"))?;
            Aes256Gcm::new_from_slice(&key).map_err(|e| anyhow!("secret key: {e}"))?
        };
        Ok(Self {
            path: data_dir.join("secrets.enc"),
            key_path,
            mode: Mutex::new(VaultMode::Random),
            enc: Mutex::new(enc),
            session_until: Mutex::new(0),
            map_lock: Mutex::new(()),
        })
    }

    /// 6.7: startup in passphrase mode — LOCKED (fail-closed on
    /// restart): the key only appears after a successful unlock.
    pub fn open_locked(data_dir: &Path) -> Result<Self> {
        let enc = Aes256Gcm::new_from_slice(&[0u8; 32]).map_err(|e| anyhow!("vault: {e}"))?;
        Ok(Self {
            path: data_dir.join("secrets.enc"),
            key_path: data_dir.join("secret.key"),
            mode: Mutex::new(VaultMode::Passphrase),
            enc: Mutex::new(enc),
            session_until: Mutex::new(0),
            map_lock: Mutex::new(()),
        })
    }

    pub fn mode(&self) -> VaultMode {
        *self.mode.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 6.7: is the vault locked? (modes: random never; passphrase
    /// yes until there is a live session)
    pub fn is_locked(&self) -> bool {
        self.mode() == VaultMode::Passphrase && crate::raw::now_ts() >= *self.session_until.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 6.7: seconds left before the session expires (0 = locked)
    pub fn session_expires_in(&self) -> i64 {
        if self.mode() != VaultMode::Passphrase {
            return 0;
        }
        self.session_until.lock().unwrap_or_else(|e| e.into_inner()).saturating_sub(crate::raw::now_ts()).max(0)
    }

    /// 6.7: salt in the graph (claim SALT_CLAIM_ID; the hex lives in the
    /// attrs — decay/lint never touches it and rotation updates it
    /// without recreating the claim).
    pub fn read_salt(graph: &crate::graph::Graph) -> Option<String> {
        graph
            .claim(SALT_CLAIM_ID)
            .ok()
            .flatten()
            .and_then(|c| {
                serde_json::from_str::<serde_json::Value>(&c.attrs)
                    .ok()
                    .and_then(|v| {
                        v.get("salt_hex")
                            .and_then(|x| x.as_str())
                            .map(|x| x.trim().to_string())
                    })
                    .filter(|x| !x.is_empty())
            })
    }

    /// 6.7: the active key. Locked = Err (fail-closed: the ask fails
    /// with a clear message instead of letting values through).
    fn active_enc(&self) -> Result<Aes256Gcm> {
        if self.is_locked() {
            anyhow::bail!("{}", crate::lang::ct("cofre_bloqueado"));
        }
        Ok(self.enc.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }

    /// 6.7: argon2id(passphrase, salt) -> AES-256 key (32 bytes).
    /// Default parameters of the lib (m=19MB, t=2, p=1) — enough for
    /// a local vault (it is not an internet login with 1M attempts).
    pub fn derive_key(passphrase: &str, salt_hex: &str) -> Result<Aes256Gcm> {
        let salt = decode_hex(salt_hex)
            .ok_or_else(|| anyhow!("{}", crate::lang::ct("salt_invalido_hex")))?;
        // <8 bytes: password-hash PANICS on the invariant (instead of
        // returning an error) — the salt in the graph may be corrupted
        if salt.len() < 8 {
            anyhow::bail!("{}", crate::lang::ct("salt_curto"));
        }
        let salted = SaltString::encode_b64(&salt).map_err(|e| anyhow!("salt: {e}"))?;
        let ph = Argon2::default()
            .hash_password(passphrase.as_bytes(), &salted)
            .map_err(|e| anyhow!("argon2id: {e}"))?;
        let out = ph
            .hash
            .ok_or_else(|| anyhow!("{}", crate::lang::ct("argon2_vazio")))?;
        Aes256Gcm::new_from_slice(out.as_bytes()).map_err(|e| anyhow!("chave: {e}"))
    }

    /// 6.7: unlock — derives the key and validates it against the
    /// integrity entry (known plaintext). The error is generic: it
    /// does not say whether the vault has secrets, how many, or which
    /// ones (zero info-leak).
    pub fn unlock(&self, passphrase: &str, salt_hex: &str) -> Result<()> {
        let enc = Self::derive_key(passphrase, salt_hex)?;
        let map = self.load_map()?;
        let check = map
            .get(CHECK_ID)
            .ok_or_else(|| anyhow!("{}", crate::lang::ct("pp_invalida")))?;
        let plain = Self::decrypt_blob(&enc, &check.enc).map_err(|_| anyhow!("{}", crate::lang::ct("pp_invalida")))?;
        if plain != CHECK_PLAINTEXT {
            anyhow::bail!("{}", crate::lang::ct("pp_invalida"));
        }
        *self.enc.lock().unwrap_or_else(|e| e.into_inner()) = enc;
        *self.session_until.lock().unwrap_or_else(|e| e.into_inner()) = crate::raw::now_ts() + SESSION_TTL_SECS;
        Ok(())
    }

    /// 5.50: the daemon's longer session (the auto-unlock): the
    /// interactive unlock is 30 min (a human session); the daemon
    /// needs the vault for the whole run (the MCPs, the notify, the
    /// tunnel) — the env re-unlocks at each boot, so a shorter
    /// window than the process' life would lock it mid-run. Extends
    /// the CURRENT session (only after a successful unlock)
    pub fn extend_session(&self, secs: i64) {
        *self.session_until.lock().unwrap_or_else(|e| e.into_inner()) =
            crate::raw::now_ts() + secs;
    }

    /// 6.7: enable the master passphrase (once): re-encrypts
    /// everything with the derived key (ROTATION), creates the
    /// integrity entry and enters a session. The salt and the mode
    /// integrity entry and enters a session. The salt and the mode
    /// are kept in the graph by the caller (the daemon). After this,
    /// a restart starts locked.
    pub fn set_passphrase(&self, passphrase: &str, salt_hex: &str) -> Result<()> {
        let new_enc = Self::derive_key(passphrase, salt_hex)?;
        let old = self.enc.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut map = self.load_map()?;
        for e in map.values_mut() {
            let plain = Self::decrypt_blob(&old, &e.enc)?;
            e.enc = encrypt_b64(&new_enc, &plain)?;
        }
        let blob = encrypt_b64(&new_enc, CHECK_PLAINTEXT)?;
        map.insert(
            CHECK_ID.to_string(),
            Entry {
                id: CHECK_ID.to_string(),
                enc: blob,
                domain: String::new(),
                last_access: 0,
                access_count: 0,
            },
        );
        self.save_map(&map)?;
        *self.mode.lock().unwrap_or_else(|e| e.into_inner()) = VaultMode::Passphrase;
        *self.enc.lock().unwrap_or_else(|e| e.into_inner()) = new_enc;
        *self.session_until.lock().unwrap_or_else(|e| e.into_inner()) = crate::raw::now_ts() + SESSION_TTL_SECS;
        Ok(())
    }

    /// 6.7: rotation = re-encrypt EVERYTHING. Random mode: a new
    /// random key (the file is updated). Passphrase mode: a new salt
    /// (the caller writes it to the graph) + re-derivation.
    pub fn rotate(&self, passphrase: Option<&str>, salt_hex: Option<&str>) -> Result<()> {
        let old = self.enc.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let new_enc = match self.mode() {
            VaultMode::Random => {
                let mut key = [0u8; 32];
                rand::thread_rng().fill_bytes(&mut key);
                let mut s = String::with_capacity(64);
                for b in key {
                    s.push_str(&format!("{:02x}", b));
                }
                std::fs::write(&self.key_path, s).map_err(|e| anyhow!("gravar secret key: {e}"))?;
                Aes256Gcm::new_from_slice(&key).map_err(|e| anyhow!("chave: {e}"))?
            }
            VaultMode::Passphrase => {
                let (p, s) = match (passphrase, salt_hex) {
                    (Some(p), Some(s)) => (p, s),
                    _ => anyhow::bail!("{}", crate::lang::ct("rotacao_exige")),
                };
                Self::derive_key(p, s)?
            }
        };
        let mut map = self.load_map()?;
        for e in map.values_mut() {
            let plain = Self::decrypt_blob(&old, &e.enc)?;
            e.enc = encrypt_b64(&new_enc, &plain)?;
        }
        // 5.48: the re-encryption's save shares the writer's lock
        let _g = self.map_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.save_map(&map)?;
        *self.enc.lock().unwrap_or_else(|e| e.into_inner()) = new_enc;
        Ok(())
    }

    fn load_map(&self) -> Result<BTreeMap<String, Entry>> {
        let mut map = BTreeMap::new();
        if self.path.exists() {
            let content = std::fs::read_to_string(&self.path)
                .map_err(|e| anyhow!("secrets.enc: {e}"))?;
            for line in content.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let e: Entry = serde_json::from_str(line)
                    .map_err(|e| anyhow!("secrets.enc: linha invalida: {e}"))?;
                map.insert(e.id.clone(), e);
            }
        }
        Ok(map)
    }

    fn save_map(&self, map: &BTreeMap<String, Entry>) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = String::new();
        for e in map.values() {
            out.push_str(&serde_json::to_string(e)?);
            out.push('\n');
        }
        // 5.60: ATOMIC (tmp + rename, the 5.38 pattern): the retrieve
        // rewrites the WHOLE file on every access, so a hard kill
        // mid-write used to corrupt the vault (a half-written line
        // fails the load and EVERY ask fails its gates — the
        // failure mode is total, not degraded). Now a crash leaves
        // the previous file intact
        crate::fstools::write_atomic(&self.path, out)
            .map_err(|e| anyhow!("secrets.enc: {e}"))?;
        Ok(())
    }

    /// 6.7: store (or replace) the value with its scope (the claim's
    /// domain; empty or "geral" = global). The audit of an existing
    /// entry is preserved (value rotation does not zero the access
    /// history).
    pub fn store_scoped(&self, id: &str, domain: &str, value: &str) -> Result<()> {
        let enc = self.active_enc()?;
        // 5.48: one writer at a time (the load+save pair is not
        // atomic: two concurrent rotations would lose one)
        let _g = self.map_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut map = self.load_map()?;
        let prev = map.get(id).cloned();
        let entry = Entry {
            id: id.to_string(),
            enc: encrypt_b64(&enc, value)?,
            domain: if domain.is_empty() {
                prev.as_ref().map(|p| p.domain.clone()).unwrap_or_default()
            } else {
                domain.to_string()
            },
            last_access: prev.as_ref().map(|p| p.last_access).unwrap_or(0),
            access_count: prev.as_ref().map(|p| p.access_count).unwrap_or(0),
        };
        map.insert(id.to_string(), entry);
        self.save_map(&map)
    }

    /// Delete a claim's value (e.g. when the claim is deleted — the
    /// value does not stay orphaned in the vault).
    pub fn delete(&self, id: &str) -> Result<()> {
        // 5.48: the same writer's lock as store_scoped
        let _g = self.map_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut map = self.load_map()?;
        if map.remove(id).is_some() {
            self.save_map(&map)
        } else {
            Ok(())
        }
    }

    /// 6.7: metadata only (id, scope, audit) — never the value.
    pub fn metadata(&self) -> Result<Vec<SecretMeta>> {
        let map = self.load_map()?;
        let mut out: Vec<SecretMeta> = map
            .values()
            .filter(|e| e.id != CHECK_ID)
            .map(|e| SecretMeta {
                id: e.id.clone(),
                domain: e.domain.clone(),
                last_access: e.last_access,
                access_count: e.access_count,
            })
            .collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(out)
    }

    /// All values in the vault (id + value), sorted by id.
    /// Used only by the level 1 gates (the value never enters the
    /// LLM context) — always in-process, never leaves the machine.
    /// Locked = Err (fail-closed).
    pub fn values(&self) -> Result<Vec<(String, String)>> {
        let enc = self.active_enc()?;
        let map = self.load_map()?;
        let mut out = Vec::new();
        for (id, e) in &map {
            if id == CHECK_ID {
                continue;
            }
            let v = Self::decrypt_blob(&enc, &e.enc)?;
            out.push((id.clone(), v));
        }
        out.sort();
        Ok(out)
    }

    /// Level 1 gate 'secrets-never-in-prompt' (prevention): replaces
    /// each known value in the text with its token. The value stops
    /// being in the LLM context; the model sees a reference.
    pub fn redact(&self, text: &str) -> Result<String> {
        let mut out = text.to_string();
        for (id, value) in self.values()? {
            if value.trim().is_empty() {
                continue;
            }
            out = out.replace(&value, &format!("[[SEGREDO:{id}]]"));
        }
        Ok(out)
    }

    /// Level 1 gate (tripwire): ids of secrets whose value appears in
    /// the text. Empty = clean. (Only the ids — NEVER the value in a log.)
    pub fn value_ids_in(&self, text: &str) -> Vec<String> {
        let mut hit = Vec::new();
        if let Ok(vals) = self.values() {
            for (id, value) in vals {
                if !value.trim().is_empty() && text.contains(&value) {
                    hit.push(id);
                }
            }
        }
        hit
    }

    /// 5.50: the house's rule (the user's standard): every secret
    /// that crosses the house goes to the VAULT without being
    /// asked. The deterministic detector (zero LLM, zero delay)
    /// finds the secret-shaped values, stores the new ones (the id:
    /// `secret:` + the value's sha256 prefix — the same value = the
    /// same id, so the store is idempotent and the dedup is free)
    /// and returns the text with EVERY known value redacted
    /// ([[SEGREDO:id]]) — the LLM context, the RAW and the tool
    /// results never hold the value. A locked vault fails here (the
    /// callers keep the 6.7 fail-closed contract)
    pub fn auto_vault(&self, text: &str) -> Result<String> {
        for v in detect_secret_values(text) {
            let id = secret_id(&v);
            // 5.60: the store MUST succeed — a failed store (vault
            // locked, disk) leaves the value unredacted in the text
            // this call returns, breaking the invariant "the LLM
            // context, the RAW and the tool results never hold the
            // value". Fail like the prompt gates: the caller blocks
            // (the pre-5.60 `let _ =` swallowed exactly that case)
            self.store_scoped(&id, "", &v)?;
        }
        self.redact(text)
    }

    /// Decrypt locally. None if the claim has no stored value.
    /// 6.7: audit (last_access + count) on every explicit retrieval —
    /// redact/scan does not count (only the user asking counts).
    pub fn retrieve(&self, id: &str) -> Result<Option<String>> {
        let enc = self.active_enc()?;
        // 5.48: the audit's save_map shares the writer's lock (a
        // concurrent retrieve would overwrite a just-stored value)
        let _g = self.map_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut map = self.load_map()?;
        let Some(e) = map.get(id) else {
            return Ok(None);
        };
        let v = Self::decrypt_blob(&enc, &e.enc)?;
        if id != CHECK_ID {
            let e = map.get_mut(id).unwrap();
            e.last_access = crate::raw::now_ts();
            // 5.60: saturating (a u32 counter in a hot loop would
            // wrap/panic at the 4.29-billionth access)
            e.access_count = e.access_count.saturating_add(1);
            self.save_map(&map)?;
        }
        Ok(Some(v))
    }

    fn decrypt_blob(enc: &Aes256Gcm, b64: &str) -> Result<String> {
        let blob = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| anyhow!("cofre: base64: {e}"))?;
        if blob.len() < 13 {
            anyhow::bail!("{}", crate::lang::ct("blob_curto"));
        }
        let plain = enc
            .decrypt(Nonce::from_slice(&blob[..12]), &blob[12..])
            .map_err(|e| anyhow!("cofre: {e}"))?;
        String::from_utf8(plain).map_err(|e| anyhow!("cofre: utf8: {e}"))
    }
}

/// 6.7: per-domain scoping with global fallback. Secrets with an
/// empty domain, "global" or "geral" (the graph's default) resolve in
/// any context. Context "desconhecido" = allowed (the house owner
/// speaks without context; protects the no-ctx flows and the golden
/// set). "eval (golden set)" = the owner's own measurement harness,
/// as trustworthy as the owner. Everything else: only in its own domain.
pub fn scope_allowed(secret_domain: &str, ctx: &str) -> bool {
    secret_domain.is_empty()
        || secret_domain == "global"
        || secret_domain == "geral"
        || ctx == "desconhecido"
        || ctx == "eval (golden set)"
        || ctx == secret_domain
}

/// Substitute tokens [[SEGREDO:cID]] with the decrypted value, locally.
/// 6.7: with scoping — a token only resolves if the context allows
/// it (scope_allowed). Tokens of secrets with no stored value stay
/// as "[[SEGREDO:cID]] (sem valor)"; out of scope, "(fora do escopo)".
pub fn resolve_tokens(store: &SecretStore, text: &str, ctx: &str) -> String {
    // the scopes are read WITHOUT decrypting (metadata)
    let scope: BTreeMap<String, String> = store
        .metadata()
        .unwrap_or_default()
        .into_iter()
        .map(|m| (m.id, m.domain))
        .collect();
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(TOKEN_OPEN) {
        out.push_str(&rest[..start]);
        let after = &rest[start + TOKEN_OPEN.len()..];
        match after.find(TOKEN_CLOSE) {
            Some(end) => {
                let id = &after[..end];
                let allowed = scope
                    .get(id)
                    .map(|d| scope_allowed(d, ctx))
                    .unwrap_or(true);
                if !allowed {
                    out.push_str(&format!("{TOKEN_OPEN}{id}{TOKEN_CLOSE} (fora do escopo do contexto atual)"));
                } else {
                    match store.retrieve(id) {
                        Ok(Some(v)) => out.push_str(&v),
                        _ => out.push_str(&format!("{TOKEN_OPEN}{id}{TOKEN_CLOSE} (sem valor)")),
                    }
                }
                rest = &after[end + TOKEN_CLOSE.len()..];
            }
            None => {
                // malformed token: leave it as-is
                out.push_str(TOKEN_OPEN);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn encrypt_b64(enc: &Aes256Gcm, value: &str) -> Result<String> {
    let mut nonce = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut nonce);
    let ct = enc
        .encrypt(Nonce::from_slice(&nonce), value.as_bytes())
        .map_err(|e| anyhow!("encriptar segredo: {e}"))?;
    let mut blob = nonce.to_vec();
    blob.extend_from_slice(&ct);
    Ok(base64::engine::general_purpose::STANDARD.encode(&blob))
}

fn decode_hex(s: &str) -> Option<Vec<u8>> {
    if s.is_empty() || !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// 6.7: a new salt, 32 bytes, in hex (64 chars).
fn new_salt_hex() -> String {
    let mut salt = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut salt);
    salt.iter().map(|b| format!("{b:02x}")).collect()
}

fn salt_attrs(salt_hex: &str) -> String {
    format!(r#"{{"salt_hex": "{salt_hex}"}}"#)
}

/// 6.7: the graph claim that stores the salt (public metadata — the
/// secret is the master passphrase, never the salt; so the claim is
/// "public" and stays out of the search: kind "vault" is filtered in
/// list_claims).
fn salt_draft(salt_hex: &str) -> crate::graph::ClaimDraft {
    crate::graph::ClaimDraft {
        text: "salt do cofre 6.7 (publico por design; o segredo e a \
passphrase mestra)".into(),
        status: "verified".into(),
        score: 1.0,
        source: "system".into(),
        domain: "vault".into(),
        kind: "vault".into(),
        sensitivity: "public".into(),
        attrs: salt_attrs(salt_hex),
        event_time: crate::raw::now_ts(),
    }
}

/// 6.7: enable the master passphrase (random -> passphrase
/// transition, ONCE): new salt in the graph, re-encryption of
/// everything with the derived key (rotation), integrity entry and
/// session. After this, any new process opens LOCKED (fail-closed on
/// restart).
pub fn enable_passphrase(
    graph: &crate::graph::Graph,
    store: &SecretStore,
    passphrase: &str,
) -> Result<()> {
    if SecretStore::read_salt(graph).is_some() {
        anyhow::bail!("{}", crate::lang::ct("cofre_ja_pp"));
    }
    let salt_hex = new_salt_hex();
    graph.create_claim(SALT_CLAIM_ID, &salt_draft(&salt_hex))?;
    store.set_passphrase(passphrase, &salt_hex)?;
    Ok(())
}

/// 6.7: rotation in passphrase mode with a NEW salt: validates the
/// current passphrase (never runs with the wrong key), re-derives,
/// re-encrypts everything and updates the salt in the graph (the claim's
/// attrs).
pub fn rotate_passphrase(
    graph: &crate::graph::Graph,
    store: &SecretStore,
    passphrase: &str,
) -> Result<()> {
    let old_salt = SecretStore::read_salt(graph)
        .ok_or_else(|| anyhow!("{}", crate::lang::ct("vault_sem_salt")))?;
    store.unlock(passphrase, &old_salt)?;
    let new_salt = new_salt_hex();
    store.rotate(Some(passphrase), Some(&new_salt))?;
    graph.set_claim_attrs(SALT_CLAIM_ID, &salt_attrs(&new_salt))?;
    Ok(())
}

/// 5.50: the credential-ish words that give context to a value
/// (the user speaks PT: senha/chave included). The value only
/// counts with one of these in the same line
const KEYWORDS: &[&str] = &[
    "password",
    "passwd",
    "passphrase",
    "senha",
    "api_key",
    "apikey",
    "api-key",
    "token",
    "secret",
    "segredo",
    "client_secret",
    "access_token",
    "refresh_token",
    "private_key",
    "chave",
    "bearer",
];

/// 5.50: the well-known prefixes — the prefix ALONE is context
/// (no keyword needed). (prefix, the value's minimum total length)
const PREFIXES: &[(&str, usize)] = &[
    ("ghp_", 36),
    ("gho_", 36),
    ("ghs_", 36),
    ("github_pat_", 22),
    ("sk-", 20),
    ("sk-ant-", 20),
    ("sk-proj-", 20),
    ("AKIA", 20),
    ("xoxb-", 20),
    ("xoxp-", 20),
    ("xoxa-", 20),
    ("AIza", 35),
    ("gsk_", 20),
    ("hf_", 20),
    ("eyJ", 20),
];

/// 5.50: does the value LOOK like a credential? (a conservative
/// filter: the length, no whitespace, at least two character
/// classes — a word, a number or a date never passes; an url or an
/// email never passes)
fn secret_shaped(v: &str, min: usize) -> bool {
    if v.len() < min || v.contains(char::is_whitespace) {
        return false;
    }
    let has_l = v.chars().any(|c| c.is_ascii_lowercase());
    let has_u = v.chars().any(|c| c.is_ascii_uppercase());
    let has_d = v.chars().any(|c| c.is_ascii_digit());
    let has_p = v.chars().any(|c| !c.is_ascii_alphanumeric());
    let classes = has_l as usize + has_u as usize + has_d as usize + has_p as usize;
    if classes < 2 {
        return false; // a word or a number: not a credential
    }
    // the shapes that only LOOK like tokens
    if v.len() == 10 && v.as_bytes()[4] == b'-' {
        return false; // the ISO date
    }
    if v.contains('/') || v.contains('@') || v.contains('#') {
        return false; // an url, an email, a fragment
    }
    // 5.60: a TOKEN FRAGMENT is not a value. A broken span
    // ("[[SEGREDO:" lopped by a 1200-char truncate, or the tail of
    // a token the model echoed) leaves a fragment like
    // "secret:90e331771087]]" — the EXACT poisoned shape 5.57
    // measured, still born by the detector today (keyword "token"
    // + secret_shaped passes: 22 chars, no /@#, 2 classes). Stored,
    // it is a substring of the well-formed token, so redact nests a
    // token inside a token and value_ids_in trips on every sleep.
    // A real credential never carries a bracket, and never its own
    // keyword: reject both
    if v.contains('[') || v.contains(']') {
        return false;
    }
    // the vault's own id shape ("secret:<12hex>") and the token's
    // open ("SEGREDO:") — a value carrying the colon form is a
    // fragment of OUR token system, never a credential (a password
    // that merely starts with the word "segredo" is not touched:
    // the check is the colon form, not the word)
    let low = v.to_lowercase();
    !low.starts_with("secret:") && !low.contains("segredo:")
}

/// 5.50: the end of a value run (the delimiters that end a token in
/// the natural text)
fn run_end(s: &str) -> usize {
    s.find(|c: char| {
        c.is_whitespace()
            || c == '"'
            || c == '\''
            || c == ','
            || c == ';'
            || c == '`'
            || c == '('
            || c == ')'
            || c == '<'
            || c == '>'
    })
    .unwrap_or(s.len())
}

/// 5.57: remove the [[SEGREDO:...]] spans (references to known
/// secrets — NEVER values). The detector and the extractor must see
/// only the FREE text: the keywords "token"/"segredo" are inside
/// the token's own shape, and scanning a token stored the token
/// itself as a new secret (measured 2026-12-21: 7 poisoned vault
/// entries — "secret:90e331771087]]", "[[SEGREDO:secret:...]]" —
/// that blocked every sleep on the gate tripwire)
pub fn strip_token_spans(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(TOKEN_OPEN) {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        // 5.60: the token is single-line BY CONSTRUCTION (the id is
        // hex; the spans are written inline). The close search must
        // NOT cross a newline: a BROKEN open ("[[SEGREDO:" lopped by
        // a truncate) followed later by an innocent `]]` (a bash
        // test, a markdown line) used to swallow the free text
        // between the two — a real secret on an intermediate line
        // was downgraded to fact and never vaulted (measured 5.60
        // probe). Now: the close is searched in the OPEN's own line;
        // no close there = broken token, drop to the end of the line
        let line_end = tail.find('\n').unwrap_or(tail.len());
        match tail[..line_end].find(TOKEN_CLOSE) {
            Some(j) => rest = &tail[j + TOKEN_CLOSE.len()..],
            None => {
                rest = &tail[line_end..];
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// 5.50: the deterministic secret detector (zero LLM): the values
/// that look like credentials. Two doors: (1) a well-known prefix
/// alone (ghp_, AKIA, sk-, JWT, Bearer, ...); (2) a credential-ish
/// word (password, token, chave, ...) in the same line followed by
/// a long shaped value. The result: the VALUES (the redact replaces
/// them everywhere in the text)
pub fn detect_secret_values(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        // 5.57: a token is a reference, not a value — the detector
        // never sees a [[SEGREDO:...]] span
        let line = strip_token_spans(line);
        if line.is_empty() {
            continue;
        }
        let lower = line.to_lowercase();
        // the well-known prefixes, every occurrence in the line
        for (prefix, min) in PREFIXES {
            let needle = if prefix.ends_with(' ') {
                prefix.to_lowercase()
            } else {
                prefix.to_string()
            };
            let mut start = 0;
            while let Some(p) = lower[start..].find(&needle) {
                let abs = start + p;
                let rest = if prefix.ends_with(' ') {
                    // the prefix carries its own space: the value
                    // comes after it
                    &line[abs + needle.len()..]
                } else {
                    &line[abs..]
                };
                let end = run_end(rest);
                let val = rest[..end].trim_end_matches(['.', ';', ',', ':']);
                if val.len() >= *min && secret_shaped(val, *min) {
                    let v = val.trim().to_string();
                    if !out.contains(&v) {
                        out.push(v);
                    }
                }
                start = abs + needle.len();
            }
        }
        // the credential-ish assignments: word: value / word=value
        // (the PT copula "é X" / "e X" is skipped too)
        for kw in KEYWORDS {
            let mut start = 0;
            while let Some(p) = lower[start..].find(kw) {
                let after = start + p + kw.len();
                let mut rest = line[after..]
                    .trim_start()
                    .trim_start_matches(|c: char| {
                        c.is_whitespace() || c == ':' || c == '=' || c == 'é' || c == 'É'
                    })
                    .trim_start()
                    .to_string();
                // the unaccented copula: a lone "e " before the value
                if rest.starts_with("e ") || rest.starts_with("E ") {
                    rest = rest[2..].to_string();
                }
                let end = run_end(&rest);
                let val = rest[..end]
                    .trim_matches(['"', '\'', '`', '<', '>'])
                    .trim_end_matches(['.', ';', ',', ':']);
                if secret_shaped(val, 16) {
                    let v = val.to_string();
                    if !out.contains(&v) {
                        out.push(v);
                    }
                }
                start = after;
            }
        }
    }
    out
}

/// 5.50: the vault id of a detected value (deterministic: the same
/// value = the same id — the store is idempotent, no dedup pass
/// needed; no semantic leak: the id is a hash)
fn secret_id(value: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(value.as_bytes());
    let d = h.finalize();
    let hex: String = d[..6].iter().map(|b| format!("{b:02x}")).collect();
    format!("secret:{hex}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("nous-vault-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn roundtrip_and_audit() {
        let d = tmp("round");
        let store = SecretStore::open(&d).unwrap();
        store.store_scoped("c1", "netflix", "pa55").unwrap();
        store.store_scoped("c2", "", "global").unwrap();
        assert_eq!(store.retrieve("c1").unwrap().as_deref(), Some("pa55"));
        store.retrieve("c1").unwrap();
        let m = store.metadata().unwrap();
        assert_eq!(m.len(), 2); // the integrity entry never counts
        let c1 = m.iter().find(|e| e.id == "c1").unwrap();
        assert_eq!(c1.access_count, 2);
        assert!(c1.last_access > 0);
        assert_eq!(c1.domain, "netflix");
        assert!(d.join("secret.key").exists());
    }

    #[test]
    fn redact_and_tripwire() {
        let d = tmp("redact");
        let store = SecretStore::open(&d).unwrap();
        store.store_scoped("c1", "", "segredo123").unwrap();
        let red = store.redact("a password e segredo123 ok").unwrap();
        assert_eq!(red, "a password e [[SEGREDO:c1]] ok");
        assert_eq!(store.value_ids_in("x segredo123 y"), vec!["c1".to_string()]);
        assert!(store.value_ids_in("limpo").is_empty());
        // the token resolves locally (and audits the access)
        let solved = resolve_tokens(&store, "pw: [[SEGREDO:c1]]", "desconhecido");
        assert_eq!(solved, "pw: segredo123");
    }

    #[test]
    fn scope_per_domain() {
        let d = tmp("escopo");
        let store = SecretStore::open(&d).unwrap();
        store.store_scoped("c1", "netflix", "pw-nflx").unwrap();
        store.store_scoped("c2", "", "pw-global").unwrap();
        let t = "[[SEGREDO:c1]] | [[SEGREDO:c2]]";
        // owner without context: everything resolves (protects the golden set)
        assert_eq!(resolve_tokens(&store, t, "desconhecido"), "pw-nflx | pw-global");
        // in its own domain: resolves
        assert_eq!(resolve_tokens(&store, t, "netflix"), "pw-nflx | pw-global");
        // in another domain: the scoped one stays blocked, the global one passes
        let outside = resolve_tokens(&store, t, "acme");
        assert!(outside.contains("(fora do escopo do contexto atual)"));
        assert!(outside.contains("pw-global"));
        assert!(!outside.contains("pw-nflx"));
        // the owner's measurement harness
        assert_eq!(resolve_tokens(&store, t, "eval (golden set)"), "pw-nflx | pw-global");
        // token without a stored value: stays marked, nothing leaks
        let no_value = resolve_tokens(&store, "[[SEGREDO:z99]]", "desconhecido");
        assert!(no_value.contains("(sem valor)"));
    }

    #[test]
    fn scope_allowed_rules() {
        assert!(scope_allowed("", "qualquer"));
        assert!(scope_allowed("global", "qualquer"));
        assert!(scope_allowed("geral", "qualquer")); // the graph's default
        assert!(scope_allowed("netflix", "desconhecido"));
        assert!(scope_allowed("netflix", "netflix"));
        assert!(scope_allowed("netflix", "eval (golden set)"));
        assert!(!scope_allowed("netflix", "acme"));
    }

    #[test]
    fn fail_closed_locked() {
        let d = tmp("locked");
        let store = SecretStore::open_locked(&d).unwrap();
        assert!(store.is_locked());
        assert!(store.redact("x").is_err());
        assert!(store.values().is_err());
        assert!(store.retrieve("c1").is_err());
        assert!(store.store_scoped("c1", "", "v").is_err());
        // the metadata does not need the key (read without decrypting)
        assert!(store.metadata().unwrap().is_empty());
    }

    #[test]
    fn passphrase_session_and_rotation() {
        let d = tmp("passphrase");
        let store = SecretStore::open(&d).unwrap(); // random mode with data
        store.store_scoped("c1", "netflix", "valor1").unwrap();
        let salt1 = new_salt_hex();
        store.set_passphrase("chave1", &salt1).unwrap();
        assert_eq!(store.mode(), VaultMode::Passphrase);
        assert!(!store.is_locked()); // the session just opened
        assert!(store.session_expires_in() > 0);
        assert_eq!(store.retrieve("c1").unwrap().as_deref(), Some("valor1"));
        // new process: LOCKED (the key only existed in memory)
        let store2 = SecretStore::open_locked(&d).unwrap();
        assert!(store2.is_locked());
        assert!(store2.retrieve("c1").is_err());
        // wrong passphrase: generic error (zero info-leak)
        let e = store2.unlock("errada", &salt1).unwrap_err().to_string();
        assert!(e.contains("passphrase invalida"));
        // the right one: the session opens and the values decrypt
        store2.unlock("chave1", &salt1).unwrap();
        assert_eq!(store2.retrieve("c1").unwrap().as_deref(), Some("valor1"));
        assert!(store2.metadata().unwrap().iter().all(|m| m.id != "c1" || m.access_count > 0));
        // rotation with a new salt: the values survive; the old salt
        // stops validating
        let salt2 = new_salt_hex();
        store2.rotate(Some("chave1"), Some(&salt2)).unwrap();
        let store3 = SecretStore::open_locked(&d).unwrap();
        assert!(store3.unlock("chave1", &salt2).is_ok());
        assert_eq!(store3.retrieve("c1").unwrap().as_deref(), Some("valor1"));
        let store4 = SecretStore::open_locked(&d).unwrap();
        assert!(store4.unlock("chave1", &salt1).is_err());
    }

    #[test]
    fn random_rotation_preserves_values() {
        let d = tmp("rot");
        let store = SecretStore::open(&d).unwrap();
        store.store_scoped("c1", "", "valor1").unwrap();
        store.rotate(None, None).unwrap();
        // a new process uses the new key from the file
        let store2 = SecretStore::open(&d).unwrap();
        assert_eq!(store2.retrieve("c1").unwrap().as_deref(), Some("valor1"));
    }

    #[test]
    fn derive_key_validates_salt() {
        assert!(SecretStore::derive_key("pp", "xyz").is_err()); // odd-length hex
        // password-hash requires salt >= 8 bytes (ours is 32)
        assert!(SecretStore::derive_key("pp", "aabbccddeeff0011").is_ok());
    }

    // 5.50: the deterministic detector (the user's rule: every
    // secret goes to the vault without being asked). The prefixes
    // alone, the contextual assignments (the PT copula included)
    // and the NO false positives (dates, plates, urls, emails)
    #[test]
    fn the_detector_catches_the_credential_shapes() {
        // the well-known prefixes alone
        let got = detect_secret_values(
            "o token ghp_A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8 chegou",
        );
        assert!(got.iter().any(|v| v.starts_with("ghp_")), "{got:?}");
        // the contextual assignment (the PT copula)
        let got = detect_secret_values("a password é MinhaSenhaForte123");
        assert!(got.iter().any(|v| v == "MinhaSenhaForte123"), "{got:?}");
        let got = detect_secret_values("a password e MinhaSenhaForte123");
        assert!(got.iter().any(|v| v == "MinhaSenhaForte123"), "{got:?}");
        let got = detect_secret_values("api_key: sk-proj-abcdefghij0123456789");
        assert!(got.iter().any(|v| v.starts_with("sk-proj-")), "{got:?}");
        let got = detect_secret_values("token = Abcdef1234567890xy");
        assert!(got.iter().any(|v| v == "Abcdef1234567890xy"), "{got:?}");
        // the JWT (the whole thing, dots included)
        let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U";
        let got = detect_secret_values(&format!("o token é {jwt}"));
        assert!(got.iter().any(|v| v == jwt), "{got:?}");
        // the innocuous text: NO false positives
        let got =
            detect_secret_values("a chave do meu carro é 12-AB-34 e a reunion e as 15h");
        assert!(got.is_empty(), "{got:?}");
        let got = detect_secret_values("ve https://example.com/path?query=1 e https://x.com");
        assert!(got.is_empty(), "{got:?}");
        let got = detect_secret_values(
            "o email dele e antonio@gmail.com e o numero 912345678",
        );
        assert!(got.is_empty(), "{got:?}");
        let got = detect_secret_values("o processo correu bem no dia 2026-12-15");
        assert!(got.is_empty(), "{got:?}");
    }

    // 5.57: a masked token is a REFERENCE, never a value. Measured
    // 2026-12-21: the keywords "token"/"segredo" are inside the
    // token's own shape, so the detector stored the tokens
    // themselves as new secrets (7 poisoned vault entries that
    // blocked every sleep on the gate tripwire)
    #[test]
    fn the_detector_never_sees_the_tokens() {
        // the "token" keyword (in the label) followed by the token
        let got = detect_secret_values(
            "tu: CLOUDFLARE_API_TOKEN=[[SEGREDO:secret:90e331771087]]",
        );
        assert!(got.is_empty(), "{got:?}");
        // the "segredo" keyword INSIDE the token + a real value
        // before it: the real value is still caught, the token not
        let got = detect_secret_values(
            "o segredo e Xk9mQ2vT8wR4pL7nB1cZ6 e o velho e [[SEGREDO:c77]]",
        );
        assert_eq!(got, vec!["Xk9mQ2vT8wR4pL7nB1cZ6".to_string()], "{got:?}");
    }

    // 5.57: the span strip (used by the detector and by the sleep's
    // extraction guard)
    #[test]
    fn strip_token_spans_removes_only_the_spans() {
        assert_eq!(
            strip_token_spans("a [[SEGREDO:c1]] b [[SEGREDO:secret:ab12]] c"),
            "a  b  c"
        );
        // an unterminated open: the rest of the line is a broken
        // token (dropped); the next line is kept
        assert_eq!(
            strip_token_spans("antes [[SEGREDO:c1 depois\nlinha2 intacta"),
            "antes \nlinha2 intacta"
        );
        // no tokens: unchanged
        assert_eq!(
            strip_token_spans("sem tokens aqui"),
            "sem tokens aqui"
        );
    }

    // 5.60: the close search does NOT cross a newline. A broken open
    // (the token lopped by a truncate) followed later by an innocent
    // `]]` (a bash test) used to swallow the free text between the
    // two — a real secret on an intermediate line was downgraded to
    // fact and never vaulted (the 5.60 probe, measured)
    #[test]
    fn strip_token_spans_never_crosses_a_line() {
        let text = "linha1 [[SEGREDO:abc\nlinha2 o valor real e Xk9mQ2vT8wR4pL7nB1cZ6\nlinha3 [[ -f x ]]";
        let free = strip_token_spans(text);
        assert!(free.contains("Xk9mQ2vT8wR4pL7nB1cZ6"), "{free:?}");
        assert!(free.contains("linha3 [[ -f x ]]"), "{free:?}");
        assert!(!free.contains("abc"), "the broken open drops only its own line: {free:?}");
        // the same line still strips the whole span (the old behavior;
        // the free text around the span, including its space, stays)
        assert_eq!(
            strip_token_spans("a [[SEGREDO:c1]] b\n[[SEGREDO:c2]] c"),
            "a  b\n c"
        );
    }

    // 5.60: a TOKEN FRAGMENT (the 1200-char truncate lopping the
    // span's open, leaving "secret:90e331771087]]") is the EXACT
    // poisoned shape 5.57 measured — the detector must not store it
    #[test]
    fn the_detector_rejects_token_fragments() {
        // the measured poison shape: keyword + the fragment
        let got = detect_secret_values("o token e secret:90e331771087]]");
        assert!(got.is_empty(), "{got:?}");
        // the vault's id shape (the colon form) is never a value
        let got = detect_secret_values("a chave e secret:46a673c7e284");
        assert!(got.is_empty(), "{got:?}");
        // a broken open with the keyword inside
        let got = detect_secret_values("x [[SEGREDO:secret:90e331771087");
        assert!(got.is_empty(), "{got:?}");
        // a password that merely STARTS with the word (no colon)
        // still counts
        let got = detect_secret_values("a senha e SegredoForte9x2mQ7vL3p");
        assert_eq!(got, vec!["SegredoForte9x2mQ7vL3p".to_string()], "{got:?}");
        // a real value next to a well-formed token: the value is
        // still caught (5.57's guarantee, unchanged)
        let got = detect_secret_values(
            "o segredo e Xk9mQ2vT8wR4pL7nB1cZ6 e o velho e [[SEGREDO:c77]]",
        );
        assert_eq!(got, vec!["Xk9mQ2vT8wR4pL7nB1cZ6".to_string()], "{got:?}");
    }

    // 5.60: auto_vault FAILS CLOSED when the vault is locked (the
    // pre-5.60 `let _ =` swallowed the store failure and returned
    // the UNREDACTED text — the invariant was broken in exactly
    // that case)
    #[test]
    fn auto_vault_fails_closed_when_locked() {
        let dir = tmp("autovault-locked");
        let store = SecretStore::open_locked(&dir).unwrap();
        assert!(store.is_locked());
        assert!(store.auto_vault("a password é MinhaSenhaForte123").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 5.50: auto_vault = detect + store + redact in one pass (the
    // same value = the same id: the store is idempotent)
    #[test]
    fn auto_vault_stores_and_redacts_the_same_pass() {
        let dir = tmp("autovault");
        let store = SecretStore::open(&dir).unwrap();
        let value = "MinhaSenhaForte123";
        let text = format!("a password é {value} e fica no cofre");
        let out = store.auto_vault(&text).unwrap();
        assert!(!out.contains(value), "the value never passes: {out}");
        assert!(out.contains("[[SEGREDO:secret:"), "{out}");
        assert_eq!(
            store.retrieve(&secret_id(value)).unwrap().as_deref(),
            Some(value)
        );
        // idempotent: the same value again = the same id
        let out2 = store
            .auto_vault(&format!("outra frase com {value}"))
            .unwrap();
        assert!(!out2.contains(value), "{out2}");
        assert_eq!(
            store.retrieve(&secret_id(value)).unwrap().as_deref(),
            Some(value)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // 5.63 (furo 3): a master secret registered in the vault (the boot
    // registers api:token / vault:key / bank:pem) is masked by the
    // universal redaction even when the detector does not recognise its
    // shape (a bare 64-hex has no prefix and no keyword)
    #[test]
    fn auto_vault_redacts_a_registered_master_secret() {
        let d = tmp("master");
        let store = SecretStore::open(&d).unwrap();
        let hex = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let text = format!("o ficheiro tem {hex} dentro");
        // before the registration the detector ignores the bare hex
        assert!(detect_secret_values(&text).is_empty());
        store.store_scoped("api:token", "", hex).unwrap();
        let out = store.auto_vault(&text).unwrap();
        assert!(!out.contains(hex), "the registered value must not survive: {out}");
        assert!(out.contains("[[SEGREDO:api:token]]"), "{out}");
        // the tripwire sees it too (ids only, never the value)
        assert_eq!(
            store.value_ids_in(&format!("x {hex} y")),
            vec!["api:token".to_string()]
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}
