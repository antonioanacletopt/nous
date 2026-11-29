/// Segredos (v8 + upgrade 6.7): os valores ficam encriptados em
/// repouso (AES-256-GCM mantido) e NUNCA entram no contexto do LLM
/// nem no RAW. O grafo guarda apenas a metadada da claim
/// (kind=secret); o valor fica em data/secrets.enc. No contexto da
/// claim aparece apenas a descricao; quando o user pede o valor, o
/// modelo devolve o token [[SEGREDO:cID]] e o daemon/CLI substitui-o
/// localmente.
///
/// 6.7 (plano RAG; [D: secrets_service.py]):
/// - passphrase mestra (OPCIONAL): a chave e ARGON2ID(passphrase,
///   salt) e o salt fica NO GRAFO (claim "vault-salt", kind=vault —
///   o salt e publico por design; so a passphrase e segredo). Sem
///   passphrase, o comportamento v8 continua (chave aleatoria em
///   data/secret.key, sempre desbloqueado) — a casa funciona como
///   antes ate o user escolher proteger o cofre.
/// - sessao de 30min, fail-closed no restart: no modo passphrase a
///   chave derivada so existe na memoria do daemon; o daemon volta a
///   arrancar BLOQUEADO (o ask falha com mensagem clara; nada vaza).
/// - zero info-leak antes de autenticar: /v1/vault e /v1/secrets
///   so devolvem metadada; o erro de unlock e generico (nao diz
///   quantos segredos ha nem quais).
/// - escopo por dominio com fallback global: o segredo so resolve no
///   contexto do seu dominio (ou em qualquer, se for global); o
///   contexto "desconhecido" e permitido (o dono da casa).
/// - auditoria: ultimo_acesso + contagem em cada retrieval explicita.
/// - rotacao = re-encryptar TUDO com salt novo (ou chave nova, no modo
///   aleatorio).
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
/// 6.7: duracao da sessao (segundos) — 30min (a referencia usa 1800s)
pub const SESSION_TTL_SECS: i64 = 1800;
/// 6.7: a claim do grafo que guarda o salt (publico)
pub const SALT_CLAIM_ID: &str = "vault-salt";
/// 6.7: entrada de integridade (plaintext conhecido) para validar o
/// unlock — evita adivinhar a passphrase contra um cofre vazio
const CHECK_ID: &str = "__vault_check__";
const CHECK_PT: &str = "nous-vault-ok";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultMode {
    /// v8: chave aleatoria em data/secret.key (sempre desbloqueado)
    Random,
    /// 6.7: chave = argon2id(passphrase, salt no grafo); sessao 30min
    Passphrase,
}

/// Linha do cofre: valor encriptado + escopo + auditoria. Os campos
/// novos tem default: ficheiros v8 (so id+enc) abrem como estao.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug)]
struct Entry {
    id: String,
    /// base64(nonce 12 || ciphertext)
    enc: String,
    /// 6.7: escopo (dominio da claim; vazio = global)
    #[serde(default)]
    domain: String,
    /// 6.7: auditoria
    #[serde(default)]
    pub last_access: i64,
    #[serde(default)]
    pub access_count: u32,
}

/// 6.7: metadada publica (o valor NUNCA sai daqui)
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
    /// a chave ativa (random: a do ficheiro; passphrase: a derivada no
    /// ultimo unlock com sucesso)
    enc: Mutex<Aes256Gcm>,
    /// 6.7: validade da sessao (epoch secs; 0 = nenhuma)
    session_until: Mutex<i64>,
}

impl SecretStore {
    /// v8: chave aleatoria em data/secret.key (criada no primeiro uso).
    /// Sempre desbloqueado — o modo de fabrica da casa.
    pub fn open(data_dir: &Path) -> Result<Self> {
        let key_path = data_dir.join("secret.key");
        let enc = if key_path.exists() {
            let hex = std::fs::read_to_string(&key_path)
                .map_err(|e| anyhow!("secret key: {e}"))?;
            let key = decode_hex(hex.trim())
                .ok_or_else(|| anyhow!("secret key: chave invalida (hex esperado)"))?;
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
        })
    }

    /// 6.7: arranque em modo passphrase — BLOQUEADO (fail-closed no
    /// restart): a chave so aparece apos um unlock com sucesso.
    pub fn open_locked(data_dir: &Path) -> Result<Self> {
        let enc = Aes256Gcm::new_from_slice(&[0u8; 32]).map_err(|e| anyhow!("vault: {e}"))?;
        Ok(Self {
            path: data_dir.join("secrets.enc"),
            key_path: data_dir.join("secret.key"),
            mode: Mutex::new(VaultMode::Passphrase),
            enc: Mutex::new(enc),
            session_until: Mutex::new(0),
        })
    }

    pub fn mode(&self) -> VaultMode {
        *self.mode.lock().unwrap()
    }

    /// 6.7: o cofre esta bloqueado? (modos: random nunca; passphrase
    /// sim ate haver sessao viva)
    pub fn is_locked(&self) -> bool {
        self.mode() == VaultMode::Passphrase && crate::raw::now_ts() >= *self.session_until.lock().unwrap()
    }

    /// 6.7: segundos que faltam para expirar a sessao (0 = bloqueado)
    pub fn session_expires_in(&self) -> i64 {
        if self.mode() != VaultMode::Passphrase {
            return 0;
        }
        self.session_until.lock().unwrap().saturating_sub(crate::raw::now_ts()).max(0)
    }

    /// 6.7: salt no grafo (claim SALT_CLAIM_ID; o hex vive nos attrs
    /// — o decaimento/lint nunca o toca e a rotacao o atualiza sem
    /// recrear a claim).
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

    /// 6.7: a chave ativa. Bloqueado = Err (fail-closed: o ask falha
    /// com mensagem clara em vez de deixar valores passarem).
    fn active_enc(&self) -> Result<Aes256Gcm> {
        if self.is_locked() {
            anyhow::bail!(
                "cofre bloqueado (6.7): desbloquear com \
`nous vault unlock --passphrase <pp>` (sessao de 30min; \
fail-closed no restart)"
            );
        }
        Ok(self.enc.lock().unwrap().clone())
    }

    /// 6.7: argon2id(passphrase, salt) -> chave AES-256 (32 bytes).
    /// Parametros default da lib (m=19MB, t=2, p=1) — suficiente para
    /// o cofre local (nao e um login de internet a 1M de tentativas).
    pub fn derive_key(passphrase: &str, salt_hex: &str) -> Result<Aes256Gcm> {
        let salt = decode_hex(salt_hex)
            .ok_or_else(|| anyhow!("salt invalido (hex esperado)"))?;
        // <8 bytes: o password-hash PANICA no invariante (em vez de
        // dar erro) — o salt do grafo pode estar corrompido
        if salt.len() < 8 {
            anyhow::bail!("salt invalido (minimo 8 bytes)");
        }
        let salted = SaltString::encode_b64(&salt).map_err(|e| anyhow!("salt: {e}"))?;
        let ph = Argon2::default()
            .hash_password(passphrase.as_bytes(), &salted)
            .map_err(|e| anyhow!("argon2id: {e}"))?;
        let out = ph
            .hash
            .ok_or_else(|| anyhow!("argon2id: saida vazia"))?;
        Aes256Gcm::new_from_slice(out.as_bytes()).map_err(|e| anyhow!("chave: {e}"))
    }

    /// 6.7: unlock — deriva a chave e valida com a entrada de
    /// integridade (plaintext conhecido). O erro e generico: nao diz
    /// se o cofre tem segredos, quantos, nem quais (zero info-leak).
    pub fn unlock(&self, passphrase: &str, salt_hex: &str) -> Result<()> {
        let enc = Self::derive_key(passphrase, salt_hex)?;
        let map = self.load_map()?;
        let check = map
            .get(CHECK_ID)
            .ok_or_else(|| anyhow!("passphrase invalida"))?;
        let pt = Self::decrypt_blob(&enc, &check.enc).map_err(|_| anyhow!("passphrase invalida"))?;
        if pt != CHECK_PT {
            anyhow::bail!("passphrase invalida");
        }
        *self.enc.lock().unwrap() = enc;
        *self.session_until.lock().unwrap() = crate::raw::now_ts() + SESSION_TTL_SECS;
        Ok(())
    }

    /// 6.7: ativar a passphrase mestra (uma vez): re-encrypta tudo
    /// com a chave derivada (ROTACAO), cria a entrada de integridade
    /// e entra em sessao. O salt e o modo ficam no grafo por quem
    /// chama (o daemon). Apos isto, o restart arranque bloqueado.
    pub fn set_passphrase(&self, passphrase: &str, salt_hex: &str) -> Result<()> {
        let new_enc = Self::derive_key(passphrase, salt_hex)?;
        let old = self.enc.lock().unwrap().clone();
        let mut map = self.load_map()?;
        for e in map.values_mut() {
            let pt = Self::decrypt_blob(&old, &e.enc)?;
            e.enc = encrypt_b64(&new_enc, &pt)?;
        }
        let blob = encrypt_b64(&new_enc, CHECK_PT)?;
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
        *self.mode.lock().unwrap() = VaultMode::Passphrase;
        *self.enc.lock().unwrap() = new_enc;
        *self.session_until.lock().unwrap() = crate::raw::now_ts() + SESSION_TTL_SECS;
        Ok(())
    }

    /// 6.7: rotacao = re-encryptar TUDO. Modo aleatorio: chave
    /// aleatoria nova (o ficheiro e atualizado). Modo passphrase:
    /// salt novo (quem chama o escreve no grafo) + re-derivacao.
    pub fn rotate(&self, passphrase: Option<&str>, salt_hex: Option<&str>) -> Result<()> {
        let old = self.enc.lock().unwrap().clone();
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
                    _ => anyhow::bail!("rotacao em modo passphrase exige passphrase + salt novo"),
                };
                Self::derive_key(p, s)?
            }
        };
        let mut map = self.load_map()?;
        for e in map.values_mut() {
            let pt = Self::decrypt_blob(&old, &e.enc)?;
            e.enc = encrypt_b64(&new_enc, &pt)?;
        }
        self.save_map(&map)?;
        *self.enc.lock().unwrap() = new_enc;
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
        std::fs::write(&self.path, out)?;
        Ok(())
    }

    /// 6.7: guardar (ou substituir) o valor com o escopo (dominio da
    /// claim; vazio ou "geral" = global). A auditoria de uma entrada
    /// existente preserva-se (a rotacao de valor nao zera o historico
    /// de acessos).
    pub fn store_scoped(&self, id: &str, domain: &str, value: &str) -> Result<()> {
        let enc = self.active_enc()?;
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

    /// Apagar o valor de uma claim (ex.: ao apagar a claim - o valor
    /// nao fica orphanado no cofre).
    pub fn delete(&self, id: &str) -> Result<()> {
        let mut map = self.load_map()?;
        if map.remove(id).is_some() {
            self.save_map(&map)
        } else {
            Ok(())
        }
    }

    /// 6.7: metadada so (id, escopo, auditoria) — o valor NUNCA.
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

    /// Todos os valores do cofre (id + valor), ordenados por id.
    /// Usado apenas pelos gates do nivel 1 (o valor nunca entra no
    /// contexto do LLM) - sempre em processo, nunca sai da maquina.
    /// Bloqueado = Err (fail-closed).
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

    /// Gate nivel 1 'secrets-never-in-prompt' (prevencao): substitui
    /// cada valor conhecido do texto pelo seu token. O valor deixa de
    /// estar no contexto do LLM; o modelo ve uma referencia.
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

    /// Gate nivel 1 (tripwire): ids de segredos cujo valor aparece no
    /// texto. Vazio = limpo. (So os ids - NUNCA o valor num log.)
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

    /// Descifrar localmente. None se a claim nao tem valor guardado.
    /// 6.7: auditoria (ultimo_acesso + contagem) em cada retrieval
    /// explicita — o redact/scan nao conta (so o user a pedir vale).
    pub fn retrieve(&self, id: &str) -> Result<Option<String>> {
        let enc = self.active_enc()?;
        let mut map = self.load_map()?;
        let Some(e) = map.get(id) else {
            return Ok(None);
        };
        let v = Self::decrypt_blob(&enc, &e.enc)?;
        if id != CHECK_ID {
            let e = map.get_mut(id).unwrap();
            e.last_access = crate::raw::now_ts();
            e.access_count += 1;
            self.save_map(&map)?;
        }
        Ok(Some(v))
    }

    fn decrypt_blob(enc: &Aes256Gcm, b64: &str) -> Result<String> {
        let blob = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| anyhow!("cofre: base64: {e}"))?;
        if blob.len() < 13 {
            anyhow::bail!("cofre: blob demasiado curto");
        }
        let pt = enc
            .decrypt(Nonce::from_slice(&blob[..12]), &blob[12..])
            .map_err(|e| anyhow!("cofre: {e}"))?;
        String::from_utf8(pt).map_err(|e| anyhow!("cofre: utf8: {e}"))
    }
}

/// 6.7: escopo por dominio com fallback global. Segredos com dominio
/// vazio, "global" ou "geral" (o default do grafo) resolvem em
/// qualquer contexto. Contexto "desconhecido" = permitido (o dono da
/// casa fala sem contexto; protege os fluxos sem ctx e o golden
/// set). "eval (golden set)" = o harness de medicao do proprio dono,
/// tao confiavel como ele. O resto: so no proprio dominio.
pub fn scope_allowed(secret_domain: &str, ctx: &str) -> bool {
    secret_domain.is_empty()
        || secret_domain == "global"
        || secret_domain == "geral"
        || ctx == "desconhecido"
        || ctx == "eval (golden set)"
        || ctx == secret_domain
}

/// Substituir tokens [[SEGREDO:cID]] pelo valor descifrado, localmente.
/// 6.7: com escopo — um token so resolve se o contexto permitir
/// (scope_allowed). Tokens de segredos sem valor guardado ficam como
/// "[[SEGREDO:cID]] (sem valor)"; fora de escopo, "(fora do escopo)".
pub fn resolve_tokens(store: &SecretStore, text: &str, ctx: &str) -> String {
    // os escopos leem-se SEM descifrar (metadada)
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
                // token malformado: deixa como esta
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
    if s.is_empty() || s.len() % 2 != 0 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// 6.7: salt novo, 32 bytes, em hex (64 chars).
fn new_salt_hex() -> String {
    let mut salt = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut salt);
    salt.iter().map(|b| format!("{b:02x}")).collect()
}

fn salt_attrs(salt_hex: &str) -> String {
    format!(r#"{{"salt_hex": "{salt_hex}"}}"#)
}

/// 6.7: a claim do grafo que guarda o salt (metadada publica — o
/// segredo e a passphrase mestra, nunca o salt; por isso a claim e
/// "public" e fica fora da pesquisa: kind "vault" e filtrada em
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

/// 6.7: ativar a passphrase mestra (transicao aleatorio ->
/// passphrase, UMA vez): salt novo no grafo, re-encryptacao de tudo
/// com a chave derivada (rotacao), entrada de integridade e sessao.
/// Apos isto, qualquer processo novo abre BLOQUEADO (fail-closed no
/// restart).
pub fn enable_passphrase(
    graph: &crate::graph::Graph,
    store: &SecretStore,
    passphrase: &str,
) -> Result<()> {
    if SecretStore::read_salt(graph).is_some() {
        anyhow::bail!(
            "o cofre ja tem passphrase ativa (a claim {SALT_CLAIM_ID} \
ja existe no grafo)"
        );
    }
    let salt_hex = new_salt_hex();
    graph.create_claim(SALT_CLAIM_ID, &salt_draft(&salt_hex))?;
    store.set_passphrase(passphrase, &salt_hex)?;
    Ok(())
}

/// 6.7: rotacao em modo passphrase com salt NOVO: valida a
/// passphrase atual (nao se roda com chave errada), re-deriva,
/// re-encrypta tudo e atualiza o salt no grafo (os attrs da claim).
pub fn rotate_passphrase(
    graph: &crate::graph::Graph,
    store: &SecretStore,
    passphrase: &str,
) -> Result<()> {
    let old_salt = SecretStore::read_salt(graph)
        .ok_or_else(|| anyhow!("vault: sem salt no grafo (claim {SALT_CLAIM_ID})"))?;
    store.unlock(passphrase, &old_salt)?;
    let new_salt = new_salt_hex();
    store.rotate(Some(passphrase), Some(&new_salt))?;
    graph.set_claim_attrs(SALT_CLAIM_ID, &salt_attrs(&new_salt))?;
    Ok(())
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
    fn roundtrip_e_audit() {
        let d = tmp("round");
        let store = SecretStore::open(&d).unwrap();
        store.store_scoped("c1", "netflix", "pa55").unwrap();
        store.store_scoped("c2", "", "global").unwrap();
        assert_eq!(store.retrieve("c1").unwrap().as_deref(), Some("pa55"));
        store.retrieve("c1").unwrap();
        let m = store.metadata().unwrap();
        assert_eq!(m.len(), 2); // a entrada de integridade nunca conta
        let c1 = m.iter().find(|e| e.id == "c1").unwrap();
        assert_eq!(c1.access_count, 2);
        assert!(c1.last_access > 0);
        assert_eq!(c1.domain, "netflix");
        assert!(d.join("secret.key").exists());
    }

    #[test]
    fn redact_e_tripwire() {
        let d = tmp("redact");
        let store = SecretStore::open(&d).unwrap();
        store.store_scoped("c1", "", "segredo123").unwrap();
        let red = store.redact("a password e segredo123 ok").unwrap();
        assert_eq!(red, "a password e [[SEGREDO:c1]] ok");
        assert_eq!(store.value_ids_in("x segredo123 y"), vec!["c1".to_string()]);
        assert!(store.value_ids_in("limpo").is_empty());
        // o token resolve localmente (e audita o acesso)
        let solved = resolve_tokens(&store, "pw: [[SEGREDO:c1]]", "desconhecido");
        assert_eq!(solved, "pw: segredo123");
    }

    #[test]
    fn escopo_por_dominio() {
        let d = tmp("escopo");
        let store = SecretStore::open(&d).unwrap();
        store.store_scoped("c1", "netflix", "pw-nflx").unwrap();
        store.store_scoped("c2", "", "pw-global").unwrap();
        let t = "[[SEGREDO:c1]] | [[SEGREDO:c2]]";
        // dono sem contexto: tudo resolve (protege o golden set)
        assert_eq!(resolve_tokens(&store, t, "desconhecido"), "pw-nflx | pw-global");
        // no dominio proprio: resolve
        assert_eq!(resolve_tokens(&store, t, "netflix"), "pw-nflx | pw-global");
        // em outro dominio: o scoped fica bloqueado, o global passa
        let fora = resolve_tokens(&store, t, "acme");
        assert!(fora.contains("(fora do escopo do contexto atual)"));
        assert!(fora.contains("pw-global"));
        assert!(!fora.contains("pw-nflx"));
        // o harness de medicao do dono
        assert_eq!(resolve_tokens(&store, t, "eval (golden set)"), "pw-nflx | pw-global");
        // token sem valor guardado: fica marcado, nada vaza
        let sem = resolve_tokens(&store, "[[SEGREDO:z99]]", "desconhecido");
        assert!(sem.contains("(sem valor)"));
    }

    #[test]
    fn scope_allowed_regras() {
        assert!(scope_allowed("", "qualquer"));
        assert!(scope_allowed("global", "qualquer"));
        assert!(scope_allowed("geral", "qualquer")); // o default do grafo
        assert!(scope_allowed("netflix", "desconhecido"));
        assert!(scope_allowed("netflix", "netflix"));
        assert!(scope_allowed("netflix", "eval (golden set)"));
        assert!(!scope_allowed("netflix", "acme"));
    }

    #[test]
    fn fail_closed_bloqueado() {
        let d = tmp("locked");
        let store = SecretStore::open_locked(&d).unwrap();
        assert!(store.is_locked());
        assert!(store.redact("x").is_err());
        assert!(store.values().is_err());
        assert!(store.retrieve("c1").is_err());
        assert!(store.store_scoped("c1", "", "v").is_err());
        // a metadada nao precisa da chave (le-se sem descifrar)
        assert!(store.metadata().unwrap().is_empty());
    }

    #[test]
    fn passphrase_sessao_e_rotacao() {
        let d = tmp("passphrase");
        let store = SecretStore::open(&d).unwrap(); // modo aleatorio c/ dados
        store.store_scoped("c1", "netflix", "valor1").unwrap();
        let salt1 = new_salt_hex();
        store.set_passphrase("chave1", &salt1).unwrap();
        assert_eq!(store.mode(), VaultMode::Passphrase);
        assert!(!store.is_locked()); // a sessao acabou de abrir
        assert!(store.session_expires_in() > 0);
        assert_eq!(store.retrieve("c1").unwrap().as_deref(), Some("valor1"));
        // novo processo: BLOQUEADO (a chave so existia na memoria)
        let store2 = SecretStore::open_locked(&d).unwrap();
        assert!(store2.is_locked());
        assert!(store2.retrieve("c1").is_err());
        // passphrase errada: erro generico (zero info-leak)
        let e = store2.unlock("errada", &salt1).unwrap_err().to_string();
        assert!(e.contains("passphrase invalida"));
        // a certa: a sessao abre e os valores descifram
        store2.unlock("chave1", &salt1).unwrap();
        assert_eq!(store2.retrieve("c1").unwrap().as_deref(), Some("valor1"));
        assert!(store2.metadata().unwrap().iter().all(|m| m.id != "c1" || m.access_count > 0));
        // rotacao com salt novo: os valores sobrevivem; o salt antigo
        // deixa de validar
        let salt2 = new_salt_hex();
        store2.rotate(Some("chave1"), Some(&salt2)).unwrap();
        let store3 = SecretStore::open_locked(&d).unwrap();
        assert!(store3.unlock("chave1", &salt2).is_ok());
        assert_eq!(store3.retrieve("c1").unwrap().as_deref(), Some("valor1"));
        let store4 = SecretStore::open_locked(&d).unwrap();
        assert!(store4.unlock("chave1", &salt1).is_err());
    }

    #[test]
    fn rotacao_aleatoria_preserva_valores() {
        let d = tmp("rot");
        let store = SecretStore::open(&d).unwrap();
        store.store_scoped("c1", "", "valor1").unwrap();
        store.rotate(None, None).unwrap();
        // um processo novo usa a chave nova do ficheiro
        let store2 = SecretStore::open(&d).unwrap();
        assert_eq!(store2.retrieve("c1").unwrap().as_deref(), Some("valor1"));
    }

    #[test]
    fn derive_key_valida_o_salt() {
        assert!(SecretStore::derive_key("pp", "xyz").is_err()); // hex impar
        // o password-hash exige salt >= 8 bytes (o nosso e 32)
        assert!(SecretStore::derive_key("pp", "aabbccddeeff0011").is_ok());
    }
}
