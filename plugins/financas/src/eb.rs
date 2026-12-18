/// 5.17.3: Enable Banking (PSD2) — the bank's front door.
///
/// The aggregator (enablebanking.com, ex-Tink) gives the accounts'
/// data by official API, with the owner's consent (the restricted
/// mode: the user's own accounts only). The flow:
///
/// 1. link: the daemon generates the approval's URL (JWT RS256 signed
///    with the app's private key, which NEVER leaves the machine) and
///    opens the browser; the user approves at the bank; the browser
///    lands on the callback page with a one-time code; the user gives
///    the code to the model (fin_sync's `codigo` argument); the daemon
///    exchanges the code for the session (POST /sessions) and stores
///    it in data/eb.json
/// 2. sync: session -> accounts -> transactions (paged) + balances ->
///    the tabular layer (fin::sync_rows: the learned rules classify,
///    the UNIQUE never duplicates). The scheduler runs it periodically
///    (config [financas].sync_minutes); the fin_sync tool runs it on
///    demand
///
/// The consent expires (up to 180 days): the daemon warns (an alert,
/// once a day) and the re-link is the SAME flow 1 (no panel touch).
/// Everything local stays local: eb.json + the PEM in the data dir
/// (never in git, never in the config).
use crate::DbAccess;
use crate::{find_or_create_account, match_rule};
use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as J};
use std::path::{Path, PathBuf};

/// the API's origin (the protocol's endpoint, not user data)
pub const API: &str = "https://api.enablebanking.com";
/// the consent we request at the link (180 days = the PSD2's maximum)
const CONSENT_DAYS: i64 = 180;
/// the first sync's window (90 days of history)
const FIRST_WINDOW_DAYS: i64 = 90;

/// the app's bank (an entry of GET /aspsps)
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Aspsp {
    pub name: String,
    pub country: String,
}



/// the app's state (data/eb.json — local only, never in git).
/// Absent or corrupt file = not linked (fail-soft: the daemon and
/// the sync never die for this)
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct EbState {
    /// the app's id (client id; the JWT's kid) — set once at the
    /// registration
    #[serde(default)]
    pub app_id: String,
    /// the bank linked at the last link (None = pick at link time)
    #[serde(default)]
    pub aspsp: Option<Aspsp>,
    /// the PSD2 session (POST /sessions) — None = not linked
    #[serde(default)]
    pub session_id: Option<String>,
    /// the consent's validity (unix ts; the requested valid_until)
    #[serde(default)]
    pub valid_until: i64,
    /// the link's ts (unix)
    #[serde(default)]
    pub linked_at: i64,
    /// the last sync's ts (unix; 0 = never)
    #[serde(default)]
    pub last_sync: i64,
    /// the last sync's one-line observation (the daemon's log + the
    /// panel's detail)
    #[serde(default)]
    pub last_sync_obs: String,
    /// the last "consent expired" alert's ts (unix; the alert is at
    /// most once a day)
    #[serde(default)]
    pub last_alert: i64,
}

impl EbState {
    pub fn path(data_dir: &Path) -> PathBuf {
        data_dir.join("eb.json")
    }

    pub fn load(data_dir: &Path) -> Self {
        std::fs::read_to_string(Self::path(data_dir))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, data_dir: &Path) -> std::io::Result<()> {
        if let Some(parent) = Self::path(data_dir).parent() {
            std::fs::create_dir_all(parent).ok();
        }
        std::fs::write(Self::path(data_dir), serde_json::to_string_pretty(self)?)
    }

    pub fn linked(&self) -> bool {
        !self.session_id.as_deref().unwrap_or("").is_empty()
    }
}

/// the app's private key's convention (the data dir; the key NEVER
/// leaves the machine)
pub fn pem_path(data_dir: &Path) -> PathBuf {
    data_dir.join("enable-banking.pem")
}

fn now_ts() -> i64 {
    chrono::Utc::now().timestamp()
}

fn iso8601(ts: i64) -> String {
    chrono::DateTime::from_timestamp(ts, 0)
        .map(|d| d.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_default()
}

fn b64url(b: &[u8]) -> String {
    base64::engine::GeneralPurpose::new(
        &base64::alphabet::URL_SAFE,
        base64::engine::GeneralPurposeConfig::new().with_encode_padding(false),
    )
    .encode(b)
}

#[cfg(test)]
fn b64url_decode(s: &str) -> Vec<u8> {
    base64::engine::GeneralPurpose::new(
        &base64::alphabet::URL_SAFE,
        base64::engine::GeneralPurposeConfig::new()
            .with_encode_padding(false)
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent),
    )
    .decode(s.as_bytes())
    .unwrap_or_default()
}

/// the JWT (RS256 = SHA-256 + PKCS#1 v1.5): the app's identity in
/// the API. Header's kid = the app's id; claims fixed by the API
/// (iss/aud/iat/exp, 1 hour). Signed locally with the PEM
pub fn jwt(app_id: &str, pem: &str) -> Result<String> {
    use rsa::pkcs1v15::Pkcs1v15Sign;
    use rsa::pkcs8::DecodePrivateKey;
    use sha2::{Digest, Sha256};
    let key = rsa::RsaPrivateKey::from_pkcs8_pem(pem)
        .map_err(|e| anyhow!("chave invalida (esperado PEM PKCS#8): {e}"))?;
    let now = now_ts();
    let header = json!({"alg": "RS256", "typ": "JWT", "kid": app_id});
    let claims = json!({
        "iss": "enablebanking.com",
        "aud": "api.enablebanking.com",
        "iat": now,
        "exp": now + 3600
    });
    let signing_input = format!(
        "{}.{}",
        b64url(header.to_string().as_bytes()),
        b64url(claims.to_string().as_bytes())
    );
    // RS256 signs the DIGEST (the hash), not the raw message
    let digest = Sha256::digest(signing_input.as_bytes());
    let sig = key
        .sign(Pkcs1v15Sign::new::<Sha256>(), &digest)
        .map_err(|e| anyhow!("a assinatura falhou: {e}"))?;
    Ok(format!("{}.{}", signing_input, b64url(&sig)))
}

/// a EUR amount as the API sends it (a string, "-12.34", "0,50",
/// "1.234,56") in CENTS — integer math, never float. Both separators
/// present = '.' is the thousands' and ',' the decimal's (the PT
/// format); only one = it is the decimal's. More than 2 decimals =
/// rejected (the bank sends 2)
pub fn eur_to_cents(s: &str) -> Option<i64> {
    let s = s.trim();
    let (neg, rest) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s),
    };
    if rest.trim().is_empty() {
        return None;
    }
    let (int_part, frac_part) = if rest.contains(',') {
        let (a, b) = rest.split_once(',')?;
        (a, Some(b))
    } else if rest.contains('.') {
        // the LAST dot is the decimal's only when the tail is <= 2
        // digits ("1.234.56" -> 1234.56; "1.2345" and "0.005" are
        // not amounts here: the tail has more than 2 digits)
        let i = rest.rfind('.').unwrap();
        let (a, b) = rest.split_at(i);
        let tail = &b[1..];
        if tail.len() > 2 {
            return None;
        }
        (a, Some(tail))
    } else {
        (rest, None)
    };
    // the integer part: digits, the dots (if any) the thousands'
    // (groups of 3: "1.234" yes, "1.2.3" no)
    let int_digits: String = if int_part.contains('.') {
        let ok = int_part.split('.').enumerate().all(|(k, g)| {
            g.bytes().all(|b| b.is_ascii_digit())
                && if k == 0 {
                    !g.is_empty() && g.len() <= 3
                } else {
                    g.len() == 3
                }
        });
        if !ok {
            return None;
        }
        int_part.chars().filter(|c| c.is_ascii_digit()).collect()
    } else if int_part.bytes().all(|b| b.is_ascii_digit()) {
        int_part.to_string()
    } else {
        return None;
    };
    if int_digits.is_empty() {
        return None;
    }
    let frac: i64 = match frac_part {
        None => 0,
        Some(f) => {
            if f.is_empty() {
                0
            } else if !f.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            } else {
                let padded = if f.len() == 1 { format!("{f}0") } else { f.to_string() };
                padded.parse().ok()?
            }
        }
    };
    let v = int_digits.parse::<i64>().ok()? * 100 + frac;
    Some(if neg { -v } else { v })
}

/// the API's account details (GET /accounts/{uid}/details — measured
/// with Santander: the name, the product and the cash_account_type
/// come back on EVERY call, unlike the creation's reply, where some
/// details are shown only once) -> (display name, kind, is a debit
/// card)
fn account_from_details(d: &J, uid: &str) -> (String, &'static str, bool) {
    let produto = d["product"].as_str().unwrap_or("").trim().to_string();
    let nome = d["name"].as_str().unwrap_or("").trim().to_string();
    let is_card = d["cash_account_type"].as_str() == Some("CARD");
    // a debit card: its movements post to the account itself (the
    // double-count) — recognized by the bank's own product label
    let low = produto.to_lowercase();
    let debit = is_card && (low.contains("debit") || low.contains("débito"));
    let tipo = if is_card { "cartao" } else { "conta" };
    let nome = if !produto.is_empty() {
        produto
    } else if !nome.is_empty() {
        nome
    } else {
        format!("Conta {}", &uid[..uid.len().min(8)])
    };
    (nome, tipo, debit)
}

/// the sync's window's start (YYYY-MM-DD, UTC): the first sync takes
/// 90 days of history; the nexts take from the last sync minus one
/// day (a bank's correction can arrive late; the UNIQUE absorbs the
/// overlap)
pub fn sync_window(last_sync: i64, now: i64) -> String {
    let start = if last_sync <= 0 {
        now - FIRST_WINDOW_DAYS * 86_400
    } else {
        last_sync - 86_400
    };
    chrono::DateTime::from_timestamp(start, 0)
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "1970-01-01".to_string())
}

/// the shared blocking client (the tools run in threads: blocking
/// is the house's pattern)
fn client() -> &'static reqwest::blocking::Client {
    static C: std::sync::OnceLock<reqwest::blocking::Client> = std::sync::OnceLock::new();
    C.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .expect("http client valido")
    })
}

fn http_json(method: &str, url: &str, tok: &str, body: Option<&J>) -> Result<J> {
    let mut req = match method {
        "POST" => client().post(url),
        _ => client().get(url),
    };
    if let Some(b) = body {
        req = req.json(b);
    }
    let resp = req
        .bearer_auth(tok)
        .send()
        .map_err(|e| anyhow!("http: {e}"))?;
    let status = resp.status().as_u16();
    let text = resp.text().map_err(|e| anyhow!("http: {e}"))?;
    if status == 401 || status == 403 {
        return Err(anyhow!("http {status} (o consentimento pode ter expirado)"));
    }
    if !(200..300).contains(&status) {
        return Err(anyhow!(
            "http {status} no banco: {}",
            text.chars().take(200).collect::<String>()
        ));
    }
    serde_json::from_str(&text).map_err(|e| anyhow!("json invalido do banco: {e}"))
}

fn get_json(url: &str, tok: &str) -> Result<J> {
    http_json("GET", url, tok, None)
}

fn post_json(url: &str, tok: &str, body: &J) -> Result<J> {
    http_json("POST", url, tok, Some(body))
}

/// the link's step 1 (no code, no session): the approval's URL. It
/// validates the JWT (the /application call), picks the bank (the
/// configured one, or the only available — the restricted mode's
/// common case), starts the authorization and opens the browser
/// (fail-soft: the URL is in the reply either way)
fn link_start(
    st: &mut EbState,
    data_dir: &Path,
    tok: &str,
    choice: &str,
    log: &dyn Fn(&str),
    open_url: &dyn Fn(&str),
) -> Result<J> {
    let app = get_json(&format!("{API}/application"), tok)
        .with_context(|| "a leitura do app falhou (GET /application)")?;
    let redirect = app["redirect_urls"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|u| u.as_str())
        .unwrap_or("")
        .to_string();
    if redirect.is_empty() {
        return Err(anyhow!(
            "o app nao tem URL de redirect configurada (painel Enable Banking)"
        ));
    }
    let aspsp = match st.aspsp.clone() {
        Some(a) => a,
        None => {
            let mut list = list_aspsps(tok)?;
            if list.len() == 1 {
                let a = list.remove(0);
                st.aspsp = Some(a.clone());
                a
            } else if list.is_empty() {
                return Err(anyhow!(
                    "o app nao tem bancos ligados (no painel Enable Banking: ligue as suas contas)"
                ));
            } else if !choice.is_empty() {
                // the user's choice (the model passes it when several
                // banks are available)
                let low = choice.to_lowercase();
                let Some(pos) = list.iter().position(|a| {
                    a.name.to_lowercase().contains(&low)
                        || low.contains(&a.name.to_lowercase())
                }) else {
                    let nomes: Vec<String> = list
                        .iter()
                        .map(|a| format!("{} ({})", a.name, a.country))
                        .collect();
                    return Err(anyhow!(
                        "o banco '{}' nao consta na lista: {}. Pergunta a qual ligar",
                        choice,
                        nomes.join(", ")
                    ));
                };
                let a = list.remove(pos);
                st.aspsp = Some(a.clone());
                a
            } else {
                let nomes: Vec<String> = list
                    .iter()
                    .map(|a| format!("{} ({})", a.name, a.country))
                    .collect();
                return Err(anyhow!(
                    "vários bancos disponiveis: {}. Pergunta a qual ligar; quando o utilizador escolher, chama fin_sync de novo com o argumento 'aspsp' (o nome do banco)",
                    nomes.join(", ")
                ));
            }
        }
    };
    // persist the choice now (if the /auth fails, the next call does
    // not ask the bank again)
    st.aspsp = Some(aspsp.clone());
    st.save(data_dir).ok();
    let valid_until = now_ts() + CONSENT_DAYS * 86_400;
    use rand::RngCore as _;
    let mut rng = rand::thread_rng();
    let mut state_bytes = [0u8; 16];
    rng.fill_bytes(&mut state_bytes);
    let state: String = state_bytes.iter().map(|b| format!("{b:02x}")).collect();
    let resp = post_json(
        &format!("{API}/auth"),
        tok,
        &json!({
            "access": {"valid_until": iso8601(valid_until)},
            "aspsp": {"name": aspsp.name, "country": aspsp.country},
            "state": state,
            "redirect_url": redirect,
            "psu_type": "personal"
        }),
    )
    .with_context(|| "a autorizacao falhou (POST /auth)")?;
    let url = resp["url"].as_str().unwrap_or("").to_string();
    if url.is_empty() {
        return Err(anyhow!("o banco nao devolveu a URL de aprovacao"));
    }
    st.valid_until = valid_until;
    st.save(data_dir).ok();
    log(&format!("eb: ligacao iniciada ({} — a pagina de aprovacao)", aspsp.name));
    open_url(&url);
    Ok(json!({
        "estado": "ligar",
        "banco": format!("{} ({})", aspsp.name, aspsp.country),
        "url": url,
        "instrucao": "Abre a URL (o browser deve ter aberto): fazes login no banco e autorizas o partilhamento. O browser cai depois numa pagina com um CODIGO one-time (ela copia-o para a clipboard). Quando tiveres o codigo, chama a tool fin_sync de novo com o argumento 'codigo'."
    }))
}

fn list_aspsps(tok: &str) -> Result<Vec<Aspsp>> {
    let v = get_json(&format!("{API}/aspsps"), tok)
        .with_context(|| "a lista de bancos falhou (GET /aspsps)")?;
    Ok(v["aspsps"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|a| {
            Some(Aspsp {
                name: a["name"].as_str()?.to_string(),
                country: a["country"].as_str()?.to_string(),
            })
        })
        .collect())
}

/// one transaction of the API (the REAL schema, measured with
/// Santander: `transaction_date`, `remittance_information` as an
/// ARRAY, the amount ABSOLUTE + the `credit_debit_indicator`) ->
/// (date, description, signed cents, optional balance cents).
/// None = not a line (counted, never silently dropped)
fn row_from_transaction(t: &J) -> Option<(String, String, i64, Option<i64>)> {
    let data = t["transaction_date"]
        .as_str()
        .or_else(|| t["booking_date"].as_str())
        .unwrap_or("")
        .chars()
        .take(10)
        .collect::<String>();
    if !valid_date(&data) {
        return None;
    }
    let descricao = t["remittance_information"]
        .as_array()
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(" "))
        .or_else(|| t["remittance_information"].as_str().map(str::to_string))
        .unwrap_or_default()
        .trim()
        .to_string();
    if descricao.is_empty() {
        return None;
    }
    let m = eur_to_cents(t["transaction_amount"]["amount"].as_str().unwrap_or(""))?;
    // DBIT = the money goes out (the expense), CRDT = it comes in;
    // without the indicator, the amount's own sign is trusted
    let montante = match t["credit_debit_indicator"].as_str() {
        Some("DBIT") => -m.abs(),
        Some("CRDT") => m.abs(),
        _ => m,
    };
    let saldo = t["balance_after_transaction"]
        .as_str()
        .and_then(eur_to_cents)
        .or_else(|| {
            t["balance_after_transaction"]["amount"]
                .as_str()
                .and_then(eur_to_cents)
        });
    Some((data, descricao, montante, saldo))
}

/// the SYNC (the session's accounts -> transactions paged +
/// balances -> the tabular layer). Idempotent by construction (the
/// UNIQUE of fin_transaction): a re-sync never duplicates.
/// A debit card is SKIPPED: its movements post to the account
/// itself (syncing both would double-count the same expense)
/// 6.4: the bulk insert of the Enable Banking sync — the SAME
/// contract as the plugin's fin_ingest: the account (created if
/// new), the LEARNED rules (a rule taught by a statement
/// classifies the bank's lines) and the idempotent insert (a
/// re-sync never duplicates). `iban` is the account's canonical
/// identifier (IBAN, or the masked PAN for a card). `rows` =
/// (data YYYY-MM-DD, descricao, montante_cents, saldo_cents?)
fn sync_rows(
    db: &DbAccess,
    conta: &str,
    tipo: &str,
    iban: Option<&str>,
    rows: &[(String, String, i64, Option<i64>)],
) -> anyhow::Result<J> {
    if tipo != "conta" && tipo != "cartao" {
        return Err(anyhow!("tipo invalido: {tipo} (usa 'conta' ou 'cartao')"));
    }
    let acc = find_or_create_account(db, conta, tipo, iban)?;
    let mut novo = 0usize;
    let mut dup = 0usize;
    let mut sem_cat: Vec<J> = Vec::new();
    for (data, descricao, montante, saldo) in rows {
        let cat = match_rule(db, &acc, descricao)?;
        let r = db.exec(
            "INSERT OR IGNORE INTO fin_transaction
             (conta, data, descricao, montante, saldo, categoria, origem)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'eb')",
            &json!([acc, data, descricao, montante, saldo, cat]),
        );
        if r > 0 {
            novo += 1;
            if cat.is_none() {
                let id_rows = db.query("SELECT last_insert_rowid() as id", &json!([]))?;
                let id = id_rows
                    .first()
                    .and_then(|r| r.get("id"))
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                sem_cat.push(json!({
                    "id": id,
                    "data": data,
                    "descricao": descricao,
                    "montante_eur": format!("{:.2}", *montante as f64 / 100.0)
                }));
            }
        } else {
            dup += 1;
        }
    }
    Ok(json!({
        "conta": conta,
        "linhas": rows.len(),
        "novas": novo,
        "duplicadas": dup,
        "sem_categoria_total": sem_cat.len(),
        "sem_categoria": sem_cat.into_iter().take(15).collect::<Vec<_>>()
    }))
}

pub fn sync(db: &DbAccess, data_dir: &Path, log: &dyn Fn(&str)) -> Result<J> {
    let st = EbState::load(data_dir);
    if !st.linked() {
        return Err(anyhow!("o banco nao esta ligado (chama a tool fin_sync sem o argumento codigo)"));
    }
    let pem = std::fs::read_to_string(pem_path(data_dir))
        .with_context(|| format!("a chave privada nao foi encontrada: {}", pem_path(data_dir).display()))?;
    let tok = jwt(&st.app_id, &pem)?;
    let sid = st.session_id.clone().unwrap_or_default();
    let session = get_json(&format!("{API}/sessions/{sid}"), &tok)
        .with_context(|| "a leitura da sessao falhou (o consentimento pode ter expirado)")?;
    // measured: "accounts" is a LIST OF UID STRINGS (the details are
    // in accounts_data, names hashed)
    let uids: Vec<String> = session["accounts"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|a| a.as_str().map(str::to_string))
        .collect();
    if uids.is_empty() {
        return Err(anyhow!("a sessao nao tem contas (a ligacao pode ter expirado)"));
    }
    let now = now_ts();
    let date_from = sync_window(st.last_sync, now);
    let mut contas: Vec<J> = Vec::new();
    let mut novas = 0u64;
    let mut dups = 0u64;
    let mut sem_cat: Vec<J> = Vec::new();
    let mut ignoradas = 0u64;
    for uid in &uids {
        let det = get_json(&format!("{API}/accounts/{uid}/details"), &tok)
            .with_context(|| "a leitura dos detalhes da conta falhou (o consentimento pode ter expirado)")?;
        let (nome, tipo, debit) = account_from_details(&det, uid);
        // the canonical identifier (IBAN for a bank account, the
        // masked PAN for a card): the key that keeps the same
        // physical account from being created twice under different
        // display names
        let ident = det["account_id"]["iban"]
            .as_str()
            .or_else(|| det["account_id"]["other"]["identification"].as_str())
            .map(str::to_string);
        if debit {
            log(&format!(
                "eb: pulada a conta {nome} (cartao de debito: os movimentos caem na conta)"
            ));
            continue;
        }
        // the transactions (paged by continuation_key)
        let mut page: Vec<J> = Vec::new();
        let mut ck: Option<String> = None;
        loop {
            let url = match &ck {
                Some(k) => format!(
                    "{API}/accounts/{uid}/transactions?date_from={date_from}&continuation_key={k}"
                ),
                None => format!("{API}/accounts/{uid}/transactions?date_from={date_from}"),
            };
            let v = get_json(&url, &tok)
                .with_context(|| format!("as transacoes falharam na conta {nome}"))?;
            let chunk = v["transactions"].as_array().cloned().unwrap_or_default();
            page.extend(chunk);
            ck = v["continuation_key"].as_str().map(str::to_string);
            if ck.is_none() || page.len() > 20_000 {
                break;
            }
        }
        // the conversion (the code's eyes: what is not a line is
        // counted, never silently dropped)
        let mut rows: Vec<(String, String, i64, Option<i64>)> = Vec::new();
        for t in &page {
            match row_from_transaction(t) {
                Some(r) => rows.push(r),
                None => ignoradas += 1,
            }
        }
        let r = sync_rows(db, &nome, tipo, ident.as_deref(), &rows)
            .with_context(|| format!("o import falhou na conta {nome}"))?;
        novas += r["novas"].as_u64().unwrap_or(0);
        dups += r["duplicadas"].as_u64().unwrap_or(0);
        if let Some(sc) = r["sem_categoria"].as_array() {
            sem_cat.extend(sc.iter().map(|x| {
                let mut y = x.clone();
                if let Some(o) = y.as_object_mut() {
                    o.insert("conta".to_string(), json!(nome));
                }
                y
            }));
        }
        // the balance (fail-soft: a balance's failure does not kill
        // the sync). Measured: the array starts with the "interim
        // available" (for a card: the CREDIT AVAILABLE, not the
        // balance) — the real one is the CLBD ("accounting balance")
        let saldo_eur: Option<String> = get_json(&format!("{API}/accounts/{uid}/balances"), &tok)
            .ok()
            .and_then(|v| {
                let a = v["balances"].as_array().cloned().unwrap_or_default();
                a.iter()
                    .find(|b| b["balance_type"].as_str() == Some("CLBD"))
                    .or_else(|| a.first())
                    .and_then(|b| b["balance_amount"]["amount"].as_str())
                    .map(str::to_string)
            })
            .and_then(|s| eur_to_cents(&s))
            .map(|c| format!("{:.2}", c as f64 / 100.0));
        contas.push(json!({
            "nome": nome,
            "tipo": tipo,
            "linhas_vistas": page.len(),
            "novas": r["novas"],
            "duplicadas": r["duplicadas"],
            "saldo_eur": saldo_eur
        }));
    }
    let obs = format!(
        "{} nova(s), {} duplicada(s), {} sem categoria, {} ignorada(s), {} conta(s)",
        novas, dups, sem_cat.len(), ignoradas, contas.len()
    );
    let mut st2 = st.clone();
    st2.last_sync = now;
    st2.last_sync_obs = obs.clone();
    st2.save(data_dir)?;
    log(&format!("eb sync: {obs}"));
    Ok(json!({
        "estado": "sincronizado",
        "contas": contas,
        "novas_total": novas,
        "duplicadas_total": dups,
        "ignoradas_total": ignoradas,
        "sem_categoria_total": sem_cat.len(),
        "sem_categoria": sem_cat.into_iter().take(15).collect::<Vec<_>>(),
        "janela": date_from,
        "valid_until": st2.valid_until,
        "instrucao": "Se houver linhas sem categoria, classifica as recorrentes com fin_set_category e ensina-as com fin_rule_add (como num import de PDF)."
    }))
}

/// a YYYY-MM-DD check (the pure part of the conversion)
fn valid_date(s: &str) -> bool {
    chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
}

/// the model's door (the fin_sync tool) — the three states:
///
/// - no code, no session: the link's step 1 (the approval's URL)
/// - the code: the link's step 2 (the session) + the first sync
/// - no code, session: the sync now
pub fn link_or_sync(
    db: &DbAccess,
    data_dir: &Path,
    codigo: &str,
    aspsp_choice: &str,
    log: &dyn Fn(&str),
    open_url: &dyn Fn(&str),
) -> Result<J> {
    let mut st = EbState::load(data_dir);
    if st.app_id.is_empty() {
        return Err(anyhow!(
            "o id do app nao esta configurado (data/eb.json: 'app_id' — ver enable-banking.md)"
        ));
    }
    let pem = std::fs::read_to_string(pem_path(data_dir))
        .with_context(|| format!("a chave privada nao foi encontrada: {}", pem_path(data_dir).display()))?;
    let tok = jwt(&st.app_id, &pem)?;
    if codigo.is_empty() {
        if st.linked() {
            return sync(db, data_dir, log);
        }
        return link_start(&mut st, data_dir, &tok, aspsp_choice, log, open_url);
    }
    // the link's step 2: the code -> the session
    let session = post_json(&format!("{API}/sessions"), &tok, &json!({"code": codigo}))
        .with_context(|| "a troca do codigo falhou (POST /sessions — o codigo pode estar usado ou invalido)")?;
    let sid = session["session_id"].as_str().unwrap_or("").to_string();
    if sid.is_empty() {
        return Err(anyhow!("o banco nao devolveu a sessao (o codigo pode estar usado ou invalido)"));
    }
    st.session_id = Some(sid);
    st.linked_at = now_ts();
    if st.valid_until <= 0 {
        st.valid_until = now_ts() + CONSENT_DAYS * 86_400;
    }
    st.save(data_dir)?;
    log("eb: o banco foi ligado (a sessao foi criada)");
    sync(db, data_dir, log)
}

/// 6.4b: the periodic tick's door (the core's scheduler runs it
/// every 60s through the plugin's tick). The sync is gated by the
/// config's `sync_minutes` (read from the config file — the plugin
/// owns the config's `[financas]` section). The consent's expiry is
/// REPORTED (the core's scheduler turns it into the user's alert,
/// at most once a day). Fail-soft: a failure never kills the tick
pub fn tick_sync(
    db: &DbAccess,
    data_dir: &Path,
    log: &dyn Fn(&str),
) -> Result<J> {
    let st = EbState::load(data_dir);
    if !st.linked() {
        return Ok(json!({ "estado": "nao_ligado" }));
    }
    let now = now_ts();
    // the config's sync_minutes (the default 720 = 12h; clamped to
    // >= 5, the SAME rule as the core's old scheduler)
    let min = sync_minutes_cfg(data_dir).max(5).saturating_mul(60);
    if st.valid_until > 0 && now >= st.valid_until {
        // the consent expired: the core's scheduler reads this flag
        // and delivers the alert (at most once a day)
        return Ok(json!({
            "estado": "consent_expirado",
            "valid_until": st.valid_until
        }));
    }
    if st.last_sync > 0 && now.saturating_sub(st.last_sync) < min {
        return Ok(json!({ "estado": "ainda_ cedo" }));
    }
    match sync(db, data_dir, log) {
        Ok(v) => Ok(v),
        Err(e) => {
            if is_consent_error(&e) {
                Ok(json!({
                    "estado": "consent_expirado",
                    "valid_until": st.valid_until
                }))
            } else {
                Err(e)
            }
        }
    }
}

/// the config's `sync_minutes` (the `[financas]` section of the
/// config file, read from the data dir's parent — the config is
/// BESIDE the data dir). The default 720 = 12h
fn sync_minutes_cfg(data_dir: &Path) -> i64 {
    // the config file is beside the data dir (the daemon's cfg dir)
    let cfg_path = data_dir
        .parent()
        .unwrap_or(data_dir)
        .join("config.toml");
    if let Ok(s) = std::fs::read_to_string(&cfg_path) {
        // a minimal parse: the `[financas]` section's sync_minutes
        let mut in_fin = false;
        for line in s.lines() {
            let t = line.trim();
            if t.starts_with('[') {
                in_fin = t == "[financas]";
                continue;
            }
            if in_fin && t.starts_with("sync_minutes") {
                if let Some(v) = t.split('=').nth(1) {
                    if let Ok(n) = v.trim().parse::<i64>() {
                        return n;
                    }
                }
            }
        }
    }
    720
}

/// is this a consent error (the 401/403 of the expired PSD2)?
fn is_consent_error(e: &anyhow::Error) -> bool {
    e.to_string().contains("o consentimento pode ter expirado")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eur_to_cents_parses_the_formats() {
        assert_eq!(eur_to_cents("12.34"), Some(1234));
        assert_eq!(eur_to_cents("-12.34"), Some(-1234));
        assert_eq!(eur_to_cents("0,50"), Some(50));
        assert_eq!(eur_to_cents("-0,5"), Some(-50));
        assert_eq!(eur_to_cents("100"), Some(10000));
        assert_eq!(eur_to_cents("0"), Some(0));
        // PT: the dot is the thousands', the comma the decimal's
        assert_eq!(eur_to_cents("1.234,56"), Some(123456));
        assert_eq!(eur_to_cents("-1.234,56"), Some(-123456));
        // the last dot with <= 2 digits is the decimal's
        assert_eq!(eur_to_cents("1234.56"), Some(123456));
        assert_eq!(eur_to_cents("5."), Some(500));
        // not amounts
        assert_eq!(eur_to_cents(""), None);
        assert_eq!(eur_to_cents("-"), None);
        assert_eq!(eur_to_cents("abc"), None);
        assert_eq!(eur_to_cents("1.2.3"), None);
        assert_eq!(eur_to_cents("1.2345"), None);
        assert_eq!(eur_to_cents("-0.005"), None);
    }

    #[test]
    fn a_real_transaction_converts_to_a_row() {
        // the schema measured with Santander (2026-12): the date,
        // the remittance as an ARRAY, the amount ABSOLUTE + the
        // DBIT/CRDT's indicator
        let dbit = json!({
            "transaction_date": "2026-12-06",
            "credit_debit_indicator": "DBIT",
            "transaction_amount": {"currency": "EUR", "amount": "9.08"},
            "remittance_information": ["COMPRA TPA 5107 CONTINENTE BOM DIA 2809-006 ALMA"],
            "balance_after_transaction": null
        });
        assert_eq!(
            row_from_transaction(&dbit),
            Some((
                "2026-12-06".to_string(),
                "COMPRA TPA 5107 CONTINENTE BOM DIA 2809-006 ALMA".to_string(),
                -908,
                None
            ))
        );
        let crdt = json!({
            "transaction_date": "2026-12-01",
            "credit_debit_indicator": "CRDT",
            "transaction_amount": {"currency": "EUR", "amount": "1234.56"},
            "remittance_information": ["SALARIO", "NOS S.A."]
        });
        assert_eq!(
            row_from_transaction(&crdt),
            Some(("2026-12-01".to_string(), "SALARIO NOS S.A.".to_string(), 123456, None))
        );
        // not a line: a bad date, no description, no amount
        assert_eq!(
            row_from_transaction(&json!({
                "transaction_date": "2026-13-99",
                "credit_debit_indicator": "DBIT",
                "transaction_amount": {"amount": "1.00"},
                "remittance_information": ["x"]
            })),
            None
        );
        assert_eq!(
            row_from_transaction(&json!({
                "transaction_date": "2026-12-06",
                "credit_debit_indicator": "DBIT",
                "transaction_amount": {"amount": "1.00"},
                "remittance_information": []
            })),
            None
        );
        assert_eq!(
            row_from_transaction(&json!({
                "transaction_date": "2026-12-06",
                "credit_debit_indicator": "DBIT",
                "transaction_amount": {"amount": "abc"},
                "remittance_information": ["x"]
            })),
            None
        );
    }

    #[test]
    fn account_from_details_maps_the_real_schema() {
        // the real details of the three Santander's accounts
        // (measured 2026-12): the two current accounts carry the
        // holder's name + the IBAN, the card the product's label
        let conta = json!({
            "name": "ANTONIO MARIA DA ROSA ANACLETO",
            "product": null,
            "cash_account_type": "CACC"
        });
        assert_eq!(
            account_from_details(&conta, "239632e3-xxxx"),
            (
                "ANTONIO MARIA DA ROSA ANACLETO".to_string(),
                "conta",
                false
            )
        );
        let cartao = json!({
            "name": "ANTONIO MARIA DA ROSA ANACLETO",
            "product": "CARTAO DE CREDITO SANTANDER",
            "cash_account_type": "CARD"
        });
        assert_eq!(
            account_from_details(&cartao, "dc87ca94-xxxx"),
            ("CARTAO DE CREDITO SANTANDER".to_string(), "cartao", false)
        );
        let debito = json!({
            "name": "ANTONIO MARIA DA ROSA ANACLETO",
            "product": "CARTAO DE DEBITO SANTANDER",
            "cash_account_type": "CARD"
        });
        assert_eq!(
            account_from_details(&debito, "00000000-xxxx"),
            ("CARTAO DE DEBITO SANTANDER".to_string(), "cartao", true)
        );
        // unreadable: no name, no product -> the short uid as the name
        assert_eq!(
            account_from_details(&json!({}), "99999999-xxxx"),
            ("Conta 99999999".to_string(), "conta", false)
        );
    }

    #[test]
    fn sync_window_first_and_next() {
        let now = 1_700_000_000;
        let first = sync_window(0, now);
        let exp_first = chrono::DateTime::from_timestamp(now - FIRST_WINDOW_DAYS * 86_400, 0)
            .unwrap()
            .format("%Y-%m-%d")
            .to_string();
        assert_eq!(first, exp_first);
        // the next: from the last sync minus one day
        let next = sync_window(now - 1000, now);
        let exp_next = chrono::DateTime::from_timestamp(now - 1000 - 86_400, 0)
            .unwrap()
            .format("%Y-%m-%d")
            .to_string();
        assert_eq!(next, exp_next);
    }

    #[test]
    fn eb_state_save_load_roundtrip_and_fail_soft() {
        let dir = std::env::temp_dir().join(format!(
            "nous-eb-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // absent = the default (not linked)
        let d = EbState::load(&dir);
        assert!(!d.linked());
        // the round trip
        let mut s = EbState::default();
        s.app_id = "app-1".into();
        s.aspsp = Some(Aspsp { name: "Santander".into(), country: "PT".into() });
        s.session_id = Some("sess-1".into());
        s.valid_until = 123456;
        s.save(&dir).unwrap();
        let l = EbState::load(&dir);
        assert_eq!(l.app_id, "app-1");
        assert_eq!(l.aspsp.as_ref().unwrap().name, "Santander");
        assert!(l.linked());
        assert_eq!(l.valid_until, 123456);
        // corrupt = the default (the daemon never dies for this)
        std::fs::write(EbState::path(&dir), b"not json").unwrap();
        assert!(!EbState::load(&dir).linked());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn jwt_signs_and_verifies() {
        use rsa::pkcs1v15::Pkcs1v15Sign;
        use rsa::pkcs8::EncodePrivateKey;
        use sha2::{Digest, Sha256};
        // a generated 2048 key (the test has no real key; the shape
        // and the signature are what is under test)
        let mut rng = rand::thread_rng();
        let key = rsa::RsaPrivateKey::new(&mut rng, 2048).unwrap();
        let pem = key
            .to_pkcs8_pem(pkcs8_pem_line_ending())
            .unwrap();
        let tok = jwt("kid-test", &pem).unwrap();
        let parts: Vec<&str> = tok.split('.').collect();
        assert_eq!(parts.len(), 3, "um JWT tem tres partes: {tok}");
        let header: J = serde_json::from_slice(&b64url_decode(parts[0])).unwrap();
        assert_eq!(header["alg"], "RS256");
        assert_eq!(header["typ"], "JWT");
        assert_eq!(header["kid"], "kid-test");
        let claims: J = serde_json::from_slice(&b64url_decode(parts[1])).unwrap();
        assert_eq!(claims["iss"], "enablebanking.com");
        assert_eq!(claims["aud"], "api.enablebanking.com");
        assert!(claims["exp"].as_i64().unwrap() > claims["iat"].as_i64().unwrap());
        // the signature verifies with the public key
        let pubk = key.to_public_key();
        let signing_input = format!("{}.{}", parts[0], parts[1]);
        pubk
            .verify(
                Pkcs1v15Sign::new::<Sha256>(),
                &Sha256::digest(signing_input.as_bytes()),
                &b64url_decode(parts[2]),
            )
            .unwrap();
    }

    // the rsa's pem writer asks for the line ending (LF in the test)
    fn pkcs8_pem_line_ending() -> pkcs8::LineEnding {
        pkcs8::LineEnding::LF
    }
}
