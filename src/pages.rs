//! 5.38: the PAGE engine — any page is files, never code.
//!
//! A page "tipo" is a folder `data/templates/<tipo>/`:
//! - `<tipo>.html` — the template (Jinja syntax, rendered by
//!   minijinja): the layout, the loops, the conditions, the display.
//!   Every value is HTML-escaped unless the template says otherwise
//! - `<tipo>.md` — the instructions (what the page shows, for whom,
//!   where the data comes from); the assistant reads them
//! - `<tipo>.toml` — the page's data sources (optional):
//!
//!   ```toml
//!   title = "Financas"
//!   [[data]]
//!   name = "fin"            # the template's variable
//!   source = "fin.report"   # a named source of the house
//!   [[data]]
//!   name = "contas"
//!   source = "sql"          # a READ-ONLY query on nous.db
//!   sql = "SELECT id, nome FROM fin_account WHERE tipo = :tipo"
//!   [[data]]
//!   name = "casa"
//!   source = "house.stats"  # the daemon's live state (the weekly
//!                           # report's data; only the daemon passes it)
//!   ```
//!
//! The template's context: the sources by name, `params` (the page's
//! query parameters) and `now` (the current month, YYYY-MM).
//! Display filters (generic, not page-specific): `eur` (pt money:
//! 1.234,56), `data_pt` (dd-mm-aaaa), `mes_pt` (mm-aaaa), `dia` (the
//! day of a date); object filters `keys` (the object's keys) and
//! `best` (the max of a tasks object's scores); test `negative`. The
//! money is computed by the data layer (cents, exact): a template
//! presents, it never sums money.
//!
//! SYNTAX TRAP (MEASURED): these are FILTERS, not functions. A template
//! must use the pipe syntax (`{{ x|mes_pt }}`); the call syntax
//! `{{ mes_pt(x) }}` is parsed as a FUNCTION call and fails with
//! "unknown function: mes_pt" (a string-literal argument triggers it
//! even more readily). The financial report uses the pipe syntax; a new
//! page must too.
//!
//! A SQL source must be a single read-only statement (SQLite checks
//! it: `Statement::readonly`); named parameters (`:mes`) are bound
//! from the page's params.
use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value as J};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// 6.2: the resolver of the financial sources (fin.report, fin.summary)
/// that live in the financas plugin. The core passes a closure that
/// calls the plugin's fin_report_data / fin_summary tools
pub type FinSourceFn<'a> =
    dyn Fn(&str, &BTreeMap<String, String>, &str) -> Result<J> + 'a;



/// the default pages shipped with the house (written to the data dir
/// only when missing: a fresh install gets them; an edited one is
/// never overwritten)
const DEFAULTS: &[(&str, &str, &str)] = &[(
    "relatorio_financeiro",
    "html",
    include_str!("../templates/relatorio_financeiro/relatorio_financeiro.html"),
), (
    "relatorio_financeiro",
    "md",
    include_str!("../templates/relatorio_financeiro/relatorio_financeiro.md"),
), (
    "relatorio_financeiro",
    "toml",
    include_str!("../templates/relatorio_financeiro/relatorio_financeiro.toml"),
), (
    "extrato",
    "html",
    include_str!("../templates/extrato/extrato.html"),
), (
    "extrato",
    "md",
    include_str!("../templates/extrato/extrato.md"),
), (
    "extrato",
    "toml",
    include_str!("../templates/extrato/extrato.toml"),
), (
    "pagamentos",
    "html",
    include_str!("../templates/pagamentos/pagamentos.html"),
), (
    "pagamentos",
    "md",
    include_str!("../templates/pagamentos/pagamentos.md"),
), (
    "pagamentos",
    "toml",
    include_str!("../templates/pagamentos/pagamentos.toml"),
), (
    "relatorio_semanal",
    "html",
    include_str!("../templates/relatorio_semanal/relatorio_semanal.html"),
), (
    "relatorio_semanal",
    "md",
    include_str!("../templates/relatorio_semanal/relatorio_semanal.md"),
), (
    "relatorio_semanal",
    "toml",
    include_str!("../templates/relatorio_semanal/relatorio_semanal.toml"),
)];

/// the files of a page
pub const KINDS: &[&str] = &["html", "md", "toml"];

/// the public pages (data/public/<name>.html): static files served
/// WITHOUT the token at /public/<name> - the home, privacy and terms
/// pages an OAuth consent screen links to. Shipped defaults, seeded
/// only when missing
const PUBLIC_DEFAULTS: &[(&str, &str)] = &[
    ("home", include_str!("../public/home.html")),
    ("privacy", include_str!("../public/privacy.html")),
    ("terms", include_str!("../public/terms.html")),
];

pub fn public_path(data_dir: &Path, name: &str) -> Option<PathBuf> {
    valid_tipo(name).then(|| data_dir.join("public").join(format!("{name}.html")))
}

/// 5.60 (V7): the public pages are served WITHOUT the token at
/// /public/*, and the model can WRITE them (file_write to
/// data/public/*.html). A `<script>` in a model-written page runs in
/// the daemon's ORIGIN (the auth cookie lives on that domain): a
/// prompt-injection that "publish a page" could carry a
/// session-hijack. The sanitizer strips the executable constructs —
/// `<script>` blocks, inline `on*=` event handlers, `javascript:`
/// urls — BEFORE the page is served. It is a gate on the SERVE path
/// (what must never leave the daemon is executable code); the file on
/// disk is left as the user wrote it
pub fn sanitize_public(html: &str) -> String {
    let chars: Vec<char> = html.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(html.len());
    let mut i = 0;
    // pass 1: drop every <script ...> ... </script> block (case-
    // insensitive, multiline). An unterminated <script drops to EOF
    while i < n {
        if chars[i] == '<' && starts_ci(&chars, i, "<script") {
            let mut j = i + "<script".len();
            let mut closed = false;
            while j + "</script>".len() <= n {
                if starts_ci(&chars, j, "</script>") {
                    j += "</script>".len();
                    closed = true;
                    break;
                }
                j += 1;
            }
            i = if closed { j } else { n };
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    strip_inline(&out)
}

/// case-insensitive prefix test at a char index
fn starts_ci(chars: &[char], i: usize, pat: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    if i + p.len() > chars.len() {
        return false;
    }
    p.iter()
        .enumerate()
        .all(|(k, c)| chars[i + k].eq_ignore_ascii_case(c))
}

/// pass 2: drop inline `on*=` event-handler attributes and
/// `javascript:` urls (case-insensitive). The `on` must be a word
/// start (the previous char is not alphanumeric) so that ordinary
/// words/attributes containing "on" (content=, font-…) are untouched
fn strip_inline(html: &str) -> String {
    let chars: Vec<char> = html.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(html.len());
    let mut i = 0;
    while i < n {
        // on\w+=  (a word-start "on", a name, then '=')
        if chars[i].is_ascii_alphabetic()
            && starts_ci(&chars, i, "on")
            && i + 2 < n
            && chars[i + 2].is_ascii_alphanumeric()
            && (i == 0 || !chars[i - 1].is_ascii_alphanumeric())
        {
            let mut j = i + 2;
            while j < n && chars[j].is_ascii_alphanumeric() {
                j += 1;
            }
            if j < n && chars[j] == '=' {
                let mut k = j + 1;
                if k < n && (chars[k] == '"' || chars[k] == '\'') {
                    let q = chars[k];
                    k += 1;
                    while k < n && chars[k] != q {
                        k += 1;
                    }
                    if k < n {
                        k += 1;
                    }
                } else {
                    while k < n && !chars[k].is_whitespace() && chars[k] != '>' {
                        k += 1;
                    }
                }
                i = k;
                continue;
            }
        }
        // javascript:  (the value, to its closing quote or delimiter)
        if starts_ci(&chars, i, "javascript:") {
            let mut j = i + "javascript:".len();
            if j < n && (chars[j] == '"' || chars[j] == '\'') {
                let q = chars[j];
                j += 1;
                while j < n && chars[j] != q {
                    j += 1;
                }
                if j < n {
                    j += 1;
                }
            } else {
                while j < n
                    && !chars[j].is_whitespace()
                    && chars[j] != '>'
                    && chars[j] != ';'
                    && chars[j] != ','
                {
                    j += 1;
                }
            }
            i = j;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// the public page `name` (an optional ".html" suffix is accepted).
/// 5.60 (V7): the content is sanitized before it leaves the daemon
/// (the page is served on the daemon's origin without a token)
pub fn public_page(data_dir: &Path, name: &str) -> Option<String> {
    let name = name.strip_suffix(".html").unwrap_or(name);
    public_path(data_dir, name)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|h| sanitize_public(&h))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageDef {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub data: Vec<DataSource>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataSource {
    pub name: String,
    pub source: String,
    #[serde(default)]
    pub sql: String,
}

/// A tipo is a plain name: letters, digits, '_' and '-'. Never a path
pub fn valid_tipo(tipo: &str) -> bool {
    !tipo.is_empty()
        && tipo.len() <= 64
        && tipo.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

pub fn file_path(data_dir: &Path, tipo: &str, kind: &str) -> Option<PathBuf> {
    if !valid_tipo(tipo) || !KINDS.contains(&kind) {
        return None;
    }
    Some(data_dir.join("templates").join(tipo).join(format!("{tipo}.{kind}")))
}

pub fn read_file(data_dir: &Path, tipo: &str, kind: &str) -> Option<String> {
    file_path(data_dir, tipo, kind).and_then(|p| std::fs::read_to_string(p).ok())
}

/// the page tipos present in the data dir
pub fn list(data_dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(data_dir.join("templates"))
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|t| valid_tipo(t) && read_file(data_dir, t, "html").is_some())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// write the shipped default pages that are missing (never overwrite)
pub fn seed_defaults(data_dir: &Path) -> Result<usize> {
    let mut n = 0;
    for (tipo, kind, content) in DEFAULTS {
        let p = file_path(data_dir, tipo, kind).ok_or_else(|| anyhow!("bad default"))?;
        if p.exists() {
            continue;
        }
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&p, content)?;
        n += 1;
    }
    for (name, content) in PUBLIC_DEFAULTS {
        let p = public_path(data_dir, name).ok_or_else(|| anyhow!("bad default"))?;
        if p.exists() {
            continue;
        }
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&p, content)?;
        n += 1;
    }
    Ok(n)
}

fn page_def(data_dir: &Path, tipo: &str) -> Result<PageDef> {
    match read_file(data_dir, tipo, "toml") {
        None => Ok(PageDef::default()),
        Some(t) => toml::from_str(&t).with_context(|| format!("{tipo}.toml")),
    }
}

/// a named source of the house (the domain data, computed by code).
/// `fin_source` resolves the financial sources that live in the
/// financas PLUGIN (fin.report, fin.summary) — the core's domain
/// data (fin.credits, fin.accounts) stays here
fn named_source(
    source: &str,
    db: Option<&crate::db::Db>,
    params: &BTreeMap<String, String>,
    now: &str,
    fin_source: Option<&FinSourceFn<'_>>,
) -> Result<J> {
    // 6.2: the report + the summary live in the financas plugin
    // (the financial domain). The core resolves them through the
    // plugin's tools (fin_report_data / fin_summary)
    match source {
        "fin.report" | "fin.summary" => {
            let fs = fin_source.ok_or_else(|| anyhow!("the financial plugin is not available (fin.{source})"))?;
            fs(source, params, now)
        }
        _ => {
            let db = db.ok_or_else(|| anyhow!("the database is not available"))?;
            match source {
                "fin.credits" => crate::fin::credit_list(db),
                "fin.accounts" => crate::fin::accounts(db),
                other => Err(anyhow!("unknown data source '{other}' (known: {}, sql)", NAMED.join(", "))),
            }
        }
    }
}

/// a read-only SQL source: rows as objects
fn sql_source(db: Option<&crate::db::Db>, sql: &str, params: &BTreeMap<String, String>) -> Result<J> {
    let db = db.ok_or_else(|| anyhow!("the database is not available"))?;
    db.with_conn(|c| {
        let mut ps = c.prepare(sql).context("sql")?;
        if !ps.readonly() {
            return Err(anyhow!("a page's sql must be read-only"));
        }
        let names: Vec<String> = ps.column_names().map(|s| s.to_string()).collect();
        for i in 1..=ps.parameter_count() {
            let name = ps.parameter_name(i).unwrap_or_default().trim_start_matches([':', '@', '$']).to_string();
            let v = params.get(&name).cloned().unwrap_or_default();
            ps.raw_bind_parameter(i, v)?;
        }
        let mut rows = ps.raw_query();
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let mut o = serde_json::Map::new();
            for (i, n) in names.iter().enumerate() {
                let v = match r.get_ref(i)? {
                    rusqlite::types::ValueRef::Null => J::Null,
                    rusqlite::types::ValueRef::Integer(x) => json!(x),
                    rusqlite::types::ValueRef::Real(x) => json!(x),
                    rusqlite::types::ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
                    rusqlite::types::ValueRef::Blob(_) => J::Null,
                };
                o.insert(n.clone(), v);
            }
            out.push(J::Object(o));
            if out.len() >= 5000 {
                break;
            }
        }
        Ok(J::Array(out))
    })
}

const NAMED: &[&str] = &["fin.report", "fin.summary", "fin.credits", "fin.accounts", "house.stats"];

/// a page's sources are valid: a known named source, or one read-only
/// SQL statement that prepares on the database
fn check_sources(def: &PageDef, db: Option<&crate::db::Db>) -> Result<()> {
    for d in &def.data {
        if d.name.trim().is_empty() {
            return Err(anyhow!("a [[data]] has no name"));
        }
        if d.source == "sql" {
            if d.sql.trim().is_empty() {
                return Err(anyhow!("data '{}': source = \"sql\" needs a `sql` field", d.name));
            }
            if let Some(db) = db {
                db.with_conn(|c| {
                    let ps = c
                        .prepare(&d.sql)
                        .map_err(|e| anyhow!("data '{}': the sql does not prepare: {e}", d.name))?;
                    if !ps.readonly() {
                        return Err(anyhow!("data '{}': the sql must be read-only", d.name));
                    }
                    Ok(())
                })?;
            }
        } else if !NAMED.contains(&d.source.as_str()) {
            return Err(anyhow!(
                "data '{}': unknown source '{}' (known: {}, sql)",
                d.name,
                d.source,
                NAMED.join(", ")
            ));
        }
    }
    Ok(())
}

/// the database's tables and columns (the assistant writes SQL
/// sources against them; it must not guess the names)
pub fn schema(db: &crate::db::Db) -> Result<String> {
    db.with_conn(|c| {
        let mut ps = c.prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table'
             AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )?;
        let tables: Vec<String> = ps.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        let mut out = Vec::new();
        for t in tables {
            let mut pc = c.prepare(&format!("PRAGMA table_info(\"{t}\")"))?;
            let cols: Vec<String> = pc
                .query_map([], |r| r.get::<_, String>(1))?
                .collect::<rusqlite::Result<_>>()?;
            out.push(format!("{t}({})", cols.join(", ")));
        }
        Ok(out.join("; "))
    })
}

/// the page's data context (the sources + params + now). `house` is
/// the house's live state, or None when the caller has no daemon
/// (a tool outside the daemon: "house.stats" is then an error)
pub fn context(
    data_dir: &Path,
    db: Option<&crate::db::Db>,
    tipo: &str,
    params: &BTreeMap<String, String>,
    house: Option<&J>,
    fin_source: Option<&FinSourceFn<'_>>,
) -> Result<J> {
    let def = page_def(data_dir, tipo)?;
    let now = chrono::Local::now().format("%Y-%m").to_string();
    let mut ctx = serde_json::Map::new();
    for d in &def.data {
        let v = if d.source == "sql" {
            sql_source(db, &d.sql, params)
        } else if d.source == "house.stats" {
            house_state(house)
        } else {
            named_source(&d.source, db, params, &now, fin_source)
        }
        .with_context(|| format!("data '{}'", d.name))?;
        ctx.insert(d.name.clone(), v);
    }
    ctx.insert("params".into(), json!(params));
    ctx.insert("now".into(), json!(now));
    ctx.insert("title".into(), json!(def.title));
    Ok(J::Object(ctx))
}

/// the house's live state (the "house.stats" source). None = the
/// caller has no daemon: an error that says so
fn house_state(house: Option<&J>) -> Result<J> {
    house.cloned().ok_or_else(|| {
        anyhow!("the house's live state is not available here (no daemon)")
    })
}

// ----- the display filters (generic) -----

/// pt money: "12386.23" -> "12.386,23" (a non-decimal value passes)
pub fn eur(v: &str) -> String {
    let value = v.trim();
    let (sign, unsigned) = match value.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", value),
    };
    let (int_raw, dec) = match unsigned.split_once('.') {
        Some(p) => p,
        None => (unsigned, "00"),
    };
    if int_raw.is_empty()
        || !int_raw.bytes().all(|c| c.is_ascii_digit())
        || dec.len() > 2
        || !dec.bytes().all(|c| c.is_ascii_digit())
    {
        return v.to_string();
    }
    let dec = format!("{dec:0<2}");
    let mut out = String::new();
    for (i, ch) in int_raw.chars().enumerate() {
        if i > 0 && (int_raw.len() - i) % 3 == 0 {
            out.push('.');
        }
        out.push(ch);
    }
    format!("{sign}{out},{dec}")
}

/// "YYYY-MM-DD" -> "DD-MM-YYYY" (anything else passes)
pub fn data_pt(d: &str) -> String {
    let b: Vec<&str> = d.split('-').collect();
    if b.len() == 3 && b[0].len() == 4 && b[1].len() == 2 && b[2].len() == 2 {
        format!("{}-{}-{}", b[2], b[1], b[0])
    } else {
        d.to_string()
    }
}

/// "YYYY-MM" -> "MM-YYYY" (anything else passes)
pub fn mes_pt(m: &str) -> String {
    let b: Vec<&str> = m.split('-').collect();
    if b.len() == 2 && b[0].len() == 4 && b[1].len() == 2 {
        format!("{}-{}", b[1], b[0])
    } else {
        m.to_string()
    }
}

/// the day of a full date ("YYYY-MM-DD" -> "DD"); anything else passes
pub fn dia(d: &str) -> String {
    let b: Vec<&str> = d.split('-').collect();
    if b.len() == 3 && b[0].len() == 4 && b[1].len() == 2 && b[2].len() == 2 {
        b[2].to_string()
    } else {
        d.to_string()
    }
}

fn text(v: &minijinja::Value) -> String {
    if v.is_none() || v.is_undefined() {
        String::new()
    } else if let Some(s) = v.as_str() {
        s.to_string()
    } else {
        v.to_string()
    }
}

fn environment() -> minijinja::Environment<'static> {
    let mut env = minijinja::Environment::new();
    env.set_auto_escape_callback(|_| minijinja::AutoEscape::Html);
    env.add_filter("eur", |v: minijinja::Value| eur(&text(&v)));
    env.add_filter("data_pt", |v: minijinja::Value| data_pt(&text(&v)));
    env.add_filter("mes_pt", |v: minijinja::Value| mes_pt(&text(&v)));
    env.add_filter("dia", |v: minijinja::Value| dia(&text(&v)));
    // the keys of an object (minijinja objects are indexed, not
    // pair-iterable: `for k in obj|keys` then `obj[k]`). The weekly
    // report's models' table needs it (metricas is a map model->stats)
    env.add_filter("keys", |v: minijinja::Value| -> minijinja::Value {
        v.as_object()
            .map(|o| {
                let mut keys = Vec::new();
                if let Some(it) = o.try_iter() {
                    for k in it {
                        keys.push(k);
                    }
                }
                minijinja::Value::from(keys)
            })
            .unwrap_or(minijinja::Value::UNDEFINED)
    });
    // the best score of a model: the max of its tasks' scores (0 if
    // none). The weekly report's models' table shows the grey the user
    // cares about — the best the model did this week, per task
    env.add_filter("best", |v: minijinja::Value| -> minijinja::Value {
        let mut best: Option<f64> = None;
        if let Some(obj) = v.as_object() {
            let keys: Vec<String> = obj
                .try_iter()
                .map(|it| it.map(|k| k.to_string()).collect())
                .unwrap_or_default();
            for k in keys {
                if let Ok(task) = v.get_item(&minijinja::Value::from(k)) {
                    if let Ok(score_v) = task.get_attr("score") {
                        if let Ok(score) = f64::try_from(score_v) {
                            best = Some(best.map_or(score, |b| b.max(score)));
                        }
                    }
                }
            }
        }
        minijinja::Value::from(best.unwrap_or(0.0))
    });
    env.add_test("negative", |v: minijinja::Value| text(&v).trim_start().starts_with('-'));
    env
}

/// render a template's source with a context
pub fn render_source(source: &str, ctx: &J) -> Result<String> {
    let env = environment();
    let tpl = env
        .template_from_named_str("page.html", source)
        .map_err(|e| anyhow!("template: {e}"))?;
    tpl.render(minijinja::value::Value::from(minijinja::value::Serde(ctx)))
        .map_err(|e| anyhow!("render: {e:#}"))
}

/// the page: (html, context, the CSP nonce). Missing template = an
/// error the door answers with a 404
pub fn render(
    data_dir: &Path,
    db: Option<&crate::db::Db>,
    tipo: &str,
    params: &BTreeMap<String, String>,
    fin_source: Option<&FinSourceFn<'_>>,
) -> Result<(String, J, String)> {
    render_house(data_dir, db, tipo, params, None, fin_source)
}

/// the page WITH the house's live state (the weekly report: the
/// daemon passes its `stats_payload` as `house`). Returns the CSP
/// nonce (5.67): the house path's scripts were prepared for it — the
/// HTTP door serves the page with the `script-src 'self' 'nonce-...'`
/// policy. The sanitize path has no scripts, so its nonce is empty
/// (the door sends the policy anyway — with nothing to bless)
pub fn render_house(
    data_dir: &Path,
    db: Option<&crate::db::Db>,
    tipo: &str,
    params: &BTreeMap<String, String>,
    house: Option<&J>,
    fin_source: Option<&FinSourceFn<'_>>,
) -> Result<(String, J, String)> {
    let src = read_file(data_dir, tipo, "html")
        .ok_or_else(|| anyhow!("template not found: data/templates/{tipo}/{tipo}.html"))?;
    let ctx = context(data_dir, db, tipo, params, house, fin_source)?;
    // 5.62 (furo 4): the token-gated pages serve model-writable HTML in
    // the OWNER'S session. The pre-5.62 door sanitized only /public/
    // (V7) — a model-written <script> here ran with the cookie: it
    // could call every /v1/* (including /v1/ask — it acts as the owner)
    // and fetch() out to any URL (no CSP). The gate: a page whose FILE
    // matches the shipped default byte-for-byte is house code (its
    // scripts are the templates') — served as-is; ANY other content
    // was written by the model (page_set/page_edit — free tools) and is
    // sanitized on serve (the same rules as /public/: <script>, on*=,
    // javascript: out).
    // 5.67 (the decision 6): the house path also gets the CSP nonce —
    // the template's SOURCE is prepared (its <script> blessed, its
    // inline handlers rewritten into a nonce'd adapter) BEFORE the
    // data renders in: an injected <script> (even through a `| safe`)
    // lands in the output without a nonce, so the policy kills it.
    // The sanitize path needs no nonce (it has no scripts)
    if shipped_default_html(tipo) == Some(src.as_str()) {
        let nonce = crate::webauth::new_nonce();
        let prepared = crate::webauth::csp_prepare(&src, &nonce);
        let html = render_source(&prepared, &ctx)?;
        Ok((html, ctx, nonce))
    } else {
        let html = render_source(&src, &ctx)?;
        Ok((sanitize_public(&html), ctx, String::new()))
    }
}

/// the shipped default's html source for this tipo, if one exists (the
/// include_str!-compiled content). None = a model-created kind (every
/// render is sanitized)
fn shipped_default_html(tipo: &str) -> Option<&'static str> {
    DEFAULTS
        .iter()
        .find(|(t, k, _)| *t == tipo && *k == "html")
        .map(|(_, _, c)| *c)
}

/// validate then write one of a page's files (the assistant's door):
/// a TOML must parse; an HTML must compile AND render with the page's
/// current data. The previous version is kept as `<file>.bak`.
/// Returns the written path
pub fn write_file(
    data_dir: &Path,
    db: Option<&crate::db::Db>,
    tipo: &str,
    kind: &str,
    content: &str,
) -> Result<PathBuf> {
    // 5.67a: the size cap (the audit's finding: an unbounded
    // model-written page could fill the disk). A page is a few KB;
    // 1 MiB is 100x the realistic size. Checked FIRST (fail fast,
    // before the render validation). `edit_file` funnels through
    // here, so it inherits the cap
    const PAGE_MAX_BYTES: usize = 1024 * 1024;
    if content.len() > PAGE_MAX_BYTES {
        return Err(anyhow!(
            "the content is {} bytes — the page cap is {} ({} KiB)",
            content.len(),
            PAGE_MAX_BYTES,
            PAGE_MAX_BYTES / 1024
        ));
    }
    let p = file_path(data_dir, tipo, kind)
        .ok_or_else(|| anyhow!("invalid page '{tipo}' or file '{kind}' (html, md, toml)"))?;
    match kind {
        "toml" => {
            let def: PageDef = toml::from_str(content).context(
                "the toml does not parse (fields: title, and [[data]] with name, source, sql)",
            )?;
            check_sources(&def, db)?;
        }
        "html" => {
            // the page's data must work first (MEASURED: a template
            // was accepted while its sources were broken). "house.stats"
            // has no db: validate it renders against an empty house
            // (the real state comes at render time, from the daemon)
            let cur_def = page_def(data_dir, tipo)?;
            let house = cur_def
                .data
                .iter()
                .any(|d| d.source == "house.stats")
                .then(|| json!({}));
            let ctx = context(data_dir, db, tipo, &BTreeMap::new(), house.as_ref(), None)
                .context("the page's data sources fail: fix the toml first")?;
            render_source(content, &ctx).context("the template does not render")?;
        }
        _ => {}
    }
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if p.exists() {
        let bak = p.with_extension(format!("{kind}.bak"));
        std::fs::copy(&p, bak)?;
    }
    std::fs::write(&p, content)?;
    Ok(p)
}

/// replace ONE exact occurrence in a page's file (validated like
/// write_file). Zero or several occurrences = an error that says so
pub fn edit_file(
    data_dir: &Path,
    db: Option<&crate::db::Db>,
    tipo: &str,
    kind: &str,
    old: &str,
    new: &str,
) -> Result<PathBuf> {
    let cur = read_file(data_dir, tipo, kind)
        .ok_or_else(|| anyhow!("no file {tipo}.{kind} (create it with page_set)"))?;
    if old.is_empty() {
        return Err(anyhow!("'old' is empty"));
    }
    match cur.matches(old).count() {
        0 => Err(anyhow!("'old' not found in {tipo}.{kind} (read it again with page_get)")),
        1 => write_file(data_dir, db, tipo, kind, &cur.replacen(old, new, 1)),
        n => Err(anyhow!("'old' occurs {n} times in {tipo}.{kind}: include more context")),
    }
}

/// a chunk of a file (the tool results are capped): (text, parts)
pub fn chunk(text: &str, part: usize, size: usize) -> (String, usize) {
    let chars: Vec<char> = text.chars().collect();
    let parts = chars.len().div_ceil(size).max(1);
    let from = part.min(parts - 1) * size;
    let to = (from + size).min(chars.len());
    (chars[from..to].iter().collect(), parts)
}

/// the visible TEXT of a rendered page (no style, script or tags;
/// entities decoded; capped) WITH its structure: one line per table
/// row or block, the cells separated by " | " (MEASURED: flattened to
/// one line, the model merged the rows' names)
pub fn text_of(html: &str, cap: usize) -> String {
    let mut s = html.to_string();
    for tag in ["style", "script"] {
        while let Some(i) = s.to_ascii_lowercase().find(&format!("<{tag}")) {
            let end = s.to_ascii_lowercase()[i..]
                .find(&format!("</{tag}>"))
                .map(|j| i + j + tag.len() + 3)
                .unwrap_or(s.len());
            s.replace_range(i..end, " ");
        }
    }
    let mut out = String::new();
    let mut tag = String::new();
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => {
                in_tag = true;
                tag.clear();
            }
            '>' if in_tag => {
                in_tag = false;
                let t = tag.to_ascii_lowercase();
                let name = t.split_whitespace().next().unwrap_or("");
                match name {
                    "/td" | "/th" => out.push_str(" | "),
                    "/tr" | "br" | "br/" | "/p" | "/li" | "/div" | "/section" | "/table"
                    | "/h1" | "/h2" | "/h3" | "/h4" | "/h5" | "/h6" | "/summary" => out.push('\n'),
                    _ => out.push(' '),
                }
            }
            _ if in_tag => tag.push(c),
            _ => out.push(c),
        }
    }
    let out = out
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&amp;", "&");
    let lines: Vec<String> = out
        .lines()
        .map(|l| {
            let l = l.split_whitespace().collect::<Vec<_>>().join(" ");
            l.trim_end_matches(" |").trim_end_matches('|').trim().to_string()
        })
        .filter(|l| !l.is_empty())
        .collect();
    let text = lines.join("\n");
    if text.chars().count() > cap {
        format!("{}...", text.chars().take(cap).collect::<String>())
    } else {
        text
    }
}

/// parse a URL query ("a=1&b=x%20y") into params
pub fn parse_query(q: &str) -> BTreeMap<String, String> {
    q.split('&')
        .filter_map(|kv| kv.split_once('=').or(Some((kv, ""))))
        .filter(|(k, _)| !k.is_empty())
        .map(|(k, v)| (k.to_string(), url_decode(v)))
        .collect()
}

fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => {
                match u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                    Ok(x) => {
                        out.push(x);
                        i += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(n: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("nous-pages-{n}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_filters_format_and_pass_the_rest() {
        assert_eq!(eur("12386.23"), "12.386,23");
        assert_eq!(eur("-3.50"), "-3,50");
        assert_eq!(eur("abc"), "abc");
        assert_eq!(data_pt("2026-03-01"), "01-03-2026");
        assert_eq!(mes_pt("2026-03"), "03-2026");
        assert_eq!(dia("2026-03-09"), "09");
        assert_eq!(dia("31"), "31");
    }

    #[test]
    fn values_are_escaped_and_filters_work_in_templates() {
        let html = render_source(
            "<p>{{ x }} {{ v|eur }} {% if v is negative %}neg{% endif %}</p>",
            &json!({"x": "<b>", "v": "-1234.50"}),
        )
        .unwrap();
        assert_eq!(html, "<p>&lt;b&gt; -1.234,50 neg</p>");
    }

    #[test]
    fn a_page_is_files_with_sql_sources_and_params() {
        let d = dir("sql");
        let db = crate::db::Db::open(&d).unwrap();
        db.with_conn(|c| {
            c.execute("INSERT INTO fin_account (id, nome, tipo) VALUES ('a','Conta A','conta'), ('b','Cartao B','cartao')", [])?;
            Ok(())
        })
        .unwrap();
        let p = file_path(&d, "contas", "toml").unwrap();
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "title = \"T\"\n[[data]]\nname = \"rows\"\nsource = \"sql\"\nsql = \"SELECT nome FROM fin_account WHERE tipo = :tipo\"\n").unwrap();
        std::fs::write(file_path(&d, "contas", "html").unwrap(), "{{ title }}:{% for r in rows %}[{{ r.nome }}]{% endfor %}").unwrap();
        let mut params = BTreeMap::new();
        params.insert("tipo".to_string(), "cartao".to_string());
        let (html, _, _) = render(&d, Some(&db), "contas", &params, None).unwrap();
        assert_eq!(html, "T:[Cartao B]");
        assert_eq!(list(&d), vec!["contas"]);
        // an edit applies at once (no restart)
        std::fs::write(file_path(&d, "contas", "html").unwrap(), "{{ rows|length }}").unwrap();
        assert_eq!(render(&d, Some(&db), "contas", &params, None).unwrap().0, "1");
        drop(db);
    }

    #[test]
    fn a_writing_sql_and_bad_files_are_refused() {
        let d = dir("refuse");
        let db = crate::db::Db::open(&d).unwrap();
        let p = file_path(&d, "x", "toml").unwrap();
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "[[data]]\nname = \"r\"\nsource = \"sql\"\nsql = \"DELETE FROM fin_account\"\n").unwrap();
        std::fs::write(file_path(&d, "x", "html").unwrap(), "ok").unwrap();
        let e = render(&d, Some(&db), "x", &BTreeMap::new(), None).unwrap_err();
        assert!(format!("{e:#}").contains("read-only"), "{e:#}");
        assert!(write_file(&d, Some(&db), "x", "html", "{% for %}").is_err(), "broken template");
        assert!(write_file(&d, Some(&db), "x", "toml", "data = 3").is_err(), "bad toml");
        assert!(write_file(&d, Some(&db), "../x", "html", "ok").is_err(), "a path");
        assert!(write_file(&d, Some(&db), "x", "exe", "ok").is_err(), "a file kind");
        assert!(render(&d, Some(&db), "missing", &BTreeMap::new(), None).is_err());
        drop(db);
    }

    /// MEASURED (the assistant's first page): `query` instead of
    /// `sql`, guessed column names, and a template accepted over broken
    /// sources — each is now refused with the reason
    #[test]
    fn bad_sources_are_refused_with_the_reason() {
        let d = dir("sources");
        let db = crate::db::Db::open(&d).unwrap();
        let e = write_file(&d, Some(&db), "c", "toml", "[[data]]\nname = \"r\"\nsource = \"sql\"\nquery = \"SELECT 1\"\n").unwrap_err();
        assert!(format!("{e:#}").contains("unknown field"), "{e:#}");
        let e = write_file(&d, Some(&db), "c", "toml", "[[data]]\nname = \"r\"\nsource = \"sql\"\nsql = \"SELECT name FROM fin_account\"\n").unwrap_err();
        assert!(format!("{e:#}").contains("does not prepare"), "{e:#}");
        let e = write_file(&d, Some(&db), "c", "toml", "[[data]]\nname = \"r\"\nsource = \"fin.nada\"\n").unwrap_err();
        assert!(format!("{e:#}").contains("unknown source"), "{e:#}");
        write_file(&d, Some(&db), "c", "toml", "[[data]]\nname = \"r\"\nsource = \"sql\"\nsql = \"SELECT nome FROM fin_account\"\n").unwrap();
        // broken sources (written by hand) block the template
        std::fs::write(file_path(&d, "c", "toml").unwrap(), "[[data]]\nname = \"r\"\nsource = \"sql\"\nsql = \"SELECT x FROM nada\"\n").unwrap();
        let e = write_file(&d, Some(&db), "c", "html", "<p>ok</p>").unwrap_err();
        assert!(format!("{e:#}").contains("fix the toml first"), "{e:#}");
        let sc = schema(&db).unwrap();
        assert!(sc.contains("fin_account(id, nome, tipo, iban)"), "{sc}");
        drop(db);
    }

    #[test]
    fn write_file_keeps_the_previous_version() {
        let d = dir("bak");
        std::fs::create_dir_all(d.join("templates").join("p")).unwrap();
        write_file(&d, None, "p", "md", "v1").unwrap();
        write_file(&d, None, "p", "md", "v2").unwrap();
        assert_eq!(read_file(&d, "p", "md").unwrap(), "v2");
        let bak = std::fs::read_to_string(d.join("templates").join("p").join("p.md.bak")).unwrap();
        assert_eq!(bak, "v1");
    }

    #[test]
    fn write_file_refuses_oversized_content() {
        // 5.67a: the audit's finding — an unbounded model-written
        // page could fill the disk. The cap is 1 MiB, checked FIRST
        // (before the validation and the write)
        let d = dir("cap");
        std::fs::create_dir_all(d.join("templates").join("p")).unwrap();
        let big = "a".repeat(1024 * 1024 + 1);
        let e = write_file(&d, None, "p", "md", &big).unwrap_err();
        assert!(format!("{e:#}").contains("the page cap"), "{e:#}");
        assert!(read_file(&d, "p", "md").is_none(), "nada foi escrito");
        // exactly at the cap: ok
        let ok = "a".repeat(1024 * 1024);
        write_file(&d, None, "p", "md", &ok).unwrap();
        assert_eq!(read_file(&d, "p", "md").unwrap().len(), 1024 * 1024);
    }

    #[test]
    fn edit_replaces_one_exact_occurrence() {
        let d = dir("edit");
        write_file(&d, None, "p", "md", "a b a").unwrap();
        assert!(edit_file(&d, None, "p", "md", "a", "x").is_err(), "twice");
        assert!(edit_file(&d, None, "p", "md", "zz", "x").is_err(), "absent");
        edit_file(&d, None, "p", "md", "b", "c").unwrap();
        assert_eq!(read_file(&d, "p", "md").unwrap(), "a c a");
        let (c, n) = chunk("abcdefg", 1, 3);
        assert_eq!((c.as_str(), n), ("def", 3));
        assert_eq!(chunk("", 0, 3), (String::new(), 1));
    }

    #[test]
    fn text_of_keeps_only_the_visible_text() {
        let h = "<html><head><style>td{x:1}</style></head><body><h1>Contas</h1>\n<table><tr><td>A &amp; B</td><td>conta</td></tr></table><script>var x=1;</script></body></html>";
        assert_eq!(text_of(h, 100), "Contas\nA & B | conta");
        assert_eq!(text_of(h, 6), "Contas...");
        let t = "<table><tr><th>Nome</th><th>Tipo</th></tr><tr><td>X Y</td><td>c</td></tr><tr><td>Z</td><td>d</td></tr></table>";
        assert_eq!(text_of(t, 100), "Nome | Tipo\nX Y | c\nZ | d");
    }

    #[test]
    fn the_query_is_decoded() {
        let q = parse_query("mes=2026-12&t=1&n=a%20b+c&flag");
        assert_eq!(q["mes"], "2026-12");
        assert_eq!(q["n"], "a b c");
        assert_eq!(q["flag"], "");
    }



    #[test]
    fn the_defaults_are_seeded_once_and_never_overwrite() {
        let d = dir("seed");
        assert_eq!(seed_defaults(&d).unwrap(), DEFAULTS.len() + PUBLIC_DEFAULTS.len());
        std::fs::write(file_path(&d, "relatorio_financeiro", "md").unwrap(), "mine").unwrap();
        assert_eq!(seed_defaults(&d).unwrap(), 0);
        assert_eq!(read_file(&d, "relatorio_financeiro", "md").unwrap(), "mine");
    }

    #[test]
    fn public_pages_are_plain_names_only() {
        let d = dir("public");
        seed_defaults(&d).unwrap();
        assert!(public_page(&d, "privacy").unwrap().contains("Privacy policy"));
        assert_eq!(public_page(&d, "terms.html"), public_page(&d, "terms"));
        assert!(public_page(&d, "missing").is_none());
        assert!(public_page(&d, "../config").is_none());
        assert!(public_page(&d, "..%2Fconfig").is_none());
        assert!(public_page(&d, "").is_none());
    }

    // 5.60 (V7): a public page is served on the daemon's origin without
    // a token; the model can write it. The sanitizer must strip the
    // executable constructs before the page leaves the daemon
    #[test]
    fn sanitize_public_strips_scripts_handlers_and_javascript_urls() {
        // <script> blocks are dropped (case-insensitive, multiline)
        let h = "<html><body><p>oi</p><SCRIPT>\ndocument.cookie\n</script><p>tchau</p></body></html>";
        let s = sanitize_public(h);
        assert!(!s.to_lowercase().contains("<script"), "{s}");
        assert!(!s.contains("document.cookie"), "{s}");
        assert!(s.contains("<p>oi</p>"), "legit content stays: {s}");
        assert!(s.contains("<p>tchau</p>"), "{s}");
        // an unterminated <script drops to the end
        let s = sanitize_public("<p>a</p><script>evil()");
        assert!(!s.contains("evil"), "{s}");
        assert!(s.contains("<p>a</p>"), "{s}");
        // inline on*= handlers are dropped
        let s = sanitize_public("<body onload=\"steal()\"><a onclick=\"x()\">l</a></body>");
        assert!(!s.to_lowercase().contains("onload"), "{s}");
        assert!(!s.to_lowercase().contains("onclick"), "{s}");
        assert!(s.contains("<a >l</a>") || s.contains("<a>l</a>"), "the link text stays: {s}");
        // javascript: urls are dropped
        let s = sanitize_public("<a href=\"javascript:steal()\">x</a>");
        assert!(!s.to_lowercase().contains("javascript:"), "{s}");
        // ordinary words/attributes containing "on" are untouched
        let s = sanitize_public("<meta content=\"ok\"><span>font-face</span>");
        assert!(s.contains("content=\"ok\""), "{s}");
        assert!(s.contains("font-face"), "{s}");
    }

    // 5.62 (furo 4): the token-gated pages serve model-writable HTML in
    // the owner's session. The shipped default (untouched house code)
    // keeps its scripts; ANY other content (the model's page_set/edit —
    // free tools) is sanitized on serve
    #[test]
    fn render_house_serves_the_shipped_default_raw_and_sanitizes_edits() {
        let d = dir("rendersan");
        seed_defaults(&d).unwrap();
        let db = crate::db::Db::open(&d).unwrap();
        // the shipped default: untouched → the template's own <script>
        // stays, 5.67 with the CSP nonce (blessed, its inline handlers
        // rewritten into the nonce'd adapter)
        let (h1, _, nonce1) = render_house(
            &d, Some(&db), "pagamentos", &BTreeMap::new(), None, None,
        )
        .unwrap();
        assert!(h1.contains("<script"), "the shipped template keeps its scripts");
        assert!(!nonce1.is_empty(), "the house path has a nonce");
        assert!(
            h1.contains(&format!("nonce=\"{nonce1}\"")),
            "the template's script is blessed: {h1}"
        );
        assert!(!h1.contains("onclick=") && !h1.contains("onchange="),
            "the inline handlers are rewritten: {h1}");
        // the model edits it: the same script → stripped on serve
        let src = read_file(&d, "pagamentos", "html").unwrap();
        write_file(
            &d, Some(&db), "pagamentos", "html",
            &(src.clone() + "<script>steal()</script>"),
        )
        .unwrap();
        let (h2, _, nonce2) = render_house(
            &d, Some(&db), "pagamentos", &BTreeMap::new(), None, None,
        )
        .unwrap();
        assert!(!h2.contains("<script"), "an edited page is sanitized: {h2}");
        assert!(nonce2.is_empty(), "the sanitize path has no nonce (no scripts)");
        // a model-CREATED kind (no shipped default) is always sanitized
        write_file(&d, Some(&db), "zz", "html", "<p>oi</p><script>evil()</script>").unwrap();
        let (h3, _, nonce3) = render_house(
            &d, Some(&db), "zz", &BTreeMap::new(), None, None,
        )
        .unwrap();
        assert!(!h3.contains("<script"), "a created page is sanitized: {h3}");
        assert!(h3.contains("<p>oi</p>"), "the free text stays: {h3}");
        assert!(nonce3.is_empty(), "a created page has no nonce");
        drop(db);
    }
}
