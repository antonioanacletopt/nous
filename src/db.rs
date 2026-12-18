/// BUILD 5.17: the generic tabular data layer.
///
/// One file in the data dir (nous.db): ANY feature that needs
/// tabular data uses this same layer — the finances of 5.17
/// (accounts, transactions, budgets, credits) and whatever comes
/// after. The stable contract is the SCHEMA (the migrations),
/// never the source format of the data: importers (bank PDFs,
/// credit PDFs, a future API) are swappable modules that write
/// the same tables.
///
/// Multi-platform: rusqlite with the `bundled` feature compiles
/// the SQLite from source (no external DLLs; MSVC on Windows,
/// gcc on Linux — the same binary behavior).
///
/// Fail-soft (the house rule): a corrupt file is an Err at open
/// and the daemon continues WITHOUT the tabular features. The
/// open is idempotent; the migrations run once, in a transaction.
use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// 5.17: the migrations. The index + 1 is the version: step N
/// runs when user_version < N. A step runs exactly once (a
/// half-run is impossible: they commit in one transaction).
const MIGRATIONS: &[&str] = &[
    // v1: the generic key/value (the daemon's own metadata; the
    // domain tables register their steps here as they arrive)
    "CREATE TABLE IF NOT EXISTS meta (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );",
    // v2: the finances (5.17 — the first user of the layer). The
    // amounts are CENTS (integer; never float). The UNIQUE on
    // fin_transaction makes the re-import of a statement
    // idempotent (no duplicates)
    "CREATE TABLE IF NOT EXISTS fin_account (
        id TEXT PRIMARY KEY,
        nome TEXT NOT NULL,
        tipo TEXT NOT NULL CHECK (tipo IN ('conta','cartao','credito','outro')),
        iban TEXT
    );
    CREATE TABLE IF NOT EXISTS fin_category (
        id TEXT PRIMARY KEY,
        nome TEXT NOT NULL UNIQUE,
        tipo TEXT NOT NULL CHECK (tipo IN ('receita','despesa'))
    );
    CREATE TABLE IF NOT EXISTS fin_transaction (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        conta TEXT NOT NULL REFERENCES fin_account(id),
        data TEXT NOT NULL,
        descricao TEXT NOT NULL,
        montante INTEGER NOT NULL,
        saldo INTEGER,
        categoria TEXT REFERENCES fin_category(id),
        origem TEXT NOT NULL,
        UNIQUE (conta, data, descricao, montante)
    );
    CREATE TABLE IF NOT EXISTS fin_rule (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        padrao TEXT NOT NULL,
        categoria TEXT NOT NULL REFERENCES fin_category(id),
        conta TEXT REFERENCES fin_account(id)
    );",
    // v3: the credits (5.17d — the first one: a car loan, the
    // statement's layout is key-value, read by the model with
    // read_pdf and stored with fin_credit_set). fin_credit = the
    // contract's CURRENT state (the last statement wins);
    // fin_credit_stmt = the monthly SNAPSHOTS (the amortization
    // curve is the real history, never a projection). Amounts in
    // CENTS as everywhere
    "CREATE TABLE IF NOT EXISTS fin_credit (
        id TEXT PRIMARY KEY,
        instituicao TEXT NOT NULL,
        contrato TEXT,
        produto TEXT,
        saldo INTEGER NOT NULL,
        prestacao INTEGER NOT NULL,
        taxa TEXT,
        vencimento TEXT,
        fim_contrato TEXT
    );
    CREATE TABLE IF NOT EXISTS fin_credit_stmt (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        credit TEXT NOT NULL REFERENCES fin_credit(id),
        data TEXT NOT NULL,
        saldo INTEGER NOT NULL,
        pago INTEGER,
        amortizado INTEGER,
        UNIQUE (credit, data)
    );",
    // v4: the budget (5.17e) — the monthly PLAN per category. The
    // report (the code) compares plan vs real for a month: the
    // categories that have a plan and/or real spending of the month
    // appear in the table. Amounts in CENTS
    "CREATE TABLE IF NOT EXISTS fin_budget (
        mes TEXT NOT NULL,
        categoria TEXT NOT NULL REFERENCES fin_category(id),
        valor INTEGER NOT NULL,
        PRIMARY KEY (mes, categoria)
    );",
    // v5: 5.21 — the report's v2 (the user's spec):
    // (a) fin_category gains a THIRD type, 'transito': pass-through
    //     money (the user's wife's remittances to forward, the
    //     reimbursements, the family's transfers). The PRINCIPAL
    //     cancels out (in for out); only the fee remains. The
    //     report EXCLUDES transito from the incomes/expenses and
    //     shows it in its own section (the detailed analysis the
    //     user asked for). A CHECK constraint cannot be altered in
    //     SQLite: the table is rebuilt (same ids, one transaction)
    // (b) fin_recorrente: the CONTRACTED values that enter the
    //     month's plan automatically (the rent, the ATL, the
    //     utilities). valor NULL = "follows the real": the plan is
    //     the average of the last months with movement (the bills
    //     that vary, received by email)
    "CREATE TABLE fin_category_v2 (
        id TEXT PRIMARY KEY,
        nome TEXT NOT NULL UNIQUE,
        tipo TEXT NOT NULL CHECK (tipo IN ('receita','despesa','transito'))
    );
    INSERT INTO fin_category_v2 SELECT id, nome, tipo FROM fin_category;
    DROP TABLE fin_category;
    ALTER TABLE fin_category_v2 RENAME TO fin_category;
    CREATE TABLE IF NOT EXISTS fin_recorrente (
        id TEXT PRIMARY KEY,
        nome TEXT NOT NULL,
        categoria TEXT NOT NULL REFERENCES fin_category(id),
        valor INTEGER,
        desde TEXT NOT NULL,
        ate TEXT,
        nota TEXT
    );",
    // v6: 5.22 — the generic page builder (the user's flag: the house
    // builds ANY page by "tipo" — the financial report today, the
    // shopping list tomorrow — from a SAVED template per kind, never
    // a hardcoded one in the code). The template is a VALUE (the DB),
    // editable without a rebuild; the code only SEEDS it the first
    // time and has the generic filler. The placeholders are
    // [[slot]] tokens the filler replaces with the deterministic
    // fragments (the money is always code-filled, never the model's)
    "CREATE TABLE IF NOT EXISTS page_template (
        tipo TEXT PRIMARY KEY,
        titulo TEXT,
        html TEXT NOT NULL,
        versao INTEGER NOT NULL DEFAULT 1,
        actualizado TEXT
    );",
    // v7: 5.36 — the templates are FILES (data/templates/<tipo>/),
    // never rows. Db::open exports any saved row to its file first
    // (export_legacy_templates); then the table goes
    "DROP TABLE IF EXISTS page_template;",
    // v8: 5.38 — the EFFECTIVE month of a movement (the user's rule:
    // "my salary arrives at the end of the previous month"). A
    // category may say from which day of the month its movements
    // count for the NEXT month (mes_seguinte_dia, NULL = never).
    // fin_transaction.mes is kept by triggers (insert, a new date or
    // category, a category's new day): no code path can forget it.
    // Every monthly figure uses it
    "ALTER TABLE fin_category ADD COLUMN mes_seguinte_dia INTEGER;
    ALTER TABLE fin_transaction ADD COLUMN mes TEXT;
    UPDATE fin_transaction SET mes = substr(data, 1, 7);
    CREATE INDEX IF NOT EXISTS fin_transaction_mes ON fin_transaction(mes);
    CREATE TRIGGER fin_tx_mes_ins AFTER INSERT ON fin_transaction BEGIN
        UPDATE fin_transaction SET mes = CASE WHEN (SELECT mes_seguinte_dia FROM fin_category WHERE id = NEW.categoria) IS NOT NULL AND CAST(substr(NEW.data, 9, 2) AS INTEGER) >= (SELECT mes_seguinte_dia FROM fin_category WHERE id = NEW.categoria) THEN substr(date(substr(NEW.data, 1, 7) || '-01', '+1 month'), 1, 7) ELSE substr(NEW.data, 1, 7) END
        WHERE id = NEW.id;
    END;
    CREATE TRIGGER fin_tx_mes_upd AFTER UPDATE OF data, categoria ON fin_transaction BEGIN
        UPDATE fin_transaction SET mes = CASE WHEN (SELECT mes_seguinte_dia FROM fin_category WHERE id = NEW.categoria) IS NOT NULL AND CAST(substr(NEW.data, 9, 2) AS INTEGER) >= (SELECT mes_seguinte_dia FROM fin_category WHERE id = NEW.categoria) THEN substr(date(substr(NEW.data, 1, 7) || '-01', '+1 month'), 1, 7) ELSE substr(NEW.data, 1, 7) END
        WHERE id = NEW.id;
    END;
    CREATE TRIGGER fin_cat_mes_upd AFTER UPDATE OF mes_seguinte_dia ON fin_category BEGIN
        UPDATE fin_transaction SET mes = CASE WHEN (SELECT mes_seguinte_dia FROM fin_category WHERE id = NEW.id) IS NOT NULL AND CAST(substr(data, 9, 2) AS INTEGER) >= (SELECT mes_seguinte_dia FROM fin_category WHERE id = NEW.id) THEN substr(date(substr(data, 1, 7) || '-01', '+1 month'), 1, 7) ELSE substr(data, 1, 7) END
        WHERE categoria = NEW.id;
    END;",
];

pub struct Db {
    path: PathBuf,
    conn: Mutex<Connection>,
}

impl Db {
    /// open (or create) <data_dir>/nous.db and apply the pending
    /// migrations. A corrupt file = Err (the caller degrades).
    pub fn open(data_dir: &Path) -> Result<Db> {
        std::fs::create_dir_all(data_dir)
            .with_context(|| format!("data dir not creatable: {}", data_dir.display()))?;
        let path = data_dir.join("nous.db");
        let mut conn = Connection::open(&path)
            .with_context(|| format!("nous.db not openable: {}", path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        // the daemon's threads (asks, the scheduler) share the
        // connection behind the mutex; a slow writer never blocks
        // the whole house for long
        conn.pragma_update(None, "busy_timeout", "5000")?;
        // 5.21 fix: the migrations run with FK enforcement OFF
        // (SQLite's default) and it is turned ON only AFTER: the
        // v5 step rebuilds fin_category (DROP + rename) while
        // fin_rule / fin_transaction / fin_budget reference it —
        // with it ON the DROP of the parent is refused and the
        // whole DB failed to open (production, 2026-12-11)
        Self::export_legacy_templates(&conn, data_dir)?;
        Self::migrate(&mut conn)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        Ok(Db {
            path,
            conn: Mutex::new(conn),
        })
    }

    /// 5.36: before v7 drops page_template, every saved row becomes
    /// data/templates/<tipo>/<tipo>.html. An existing file always
    /// wins (never overwritten). No table = nothing to do
    fn export_legacy_templates(conn: &Connection, data_dir: &Path) -> Result<()> {
        let exists: bool = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='page_template'",
            [],
            |r| r.get::<_, i64>(0),
        )? > 0;
        if !exists {
            return Ok(());
        }
        let mut ps = conn.prepare("SELECT tipo, html FROM page_template")?;
        let rows: Vec<(String, String)> = ps
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (tipo, html) in rows {
            if tipo.is_empty()
                || !tipo.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                continue;
            }
            let dir = data_dir.join("templates").join(&tipo);
            let file = dir.join(format!("{tipo}.html"));
            if file.exists() {
                continue;
            }
            std::fs::create_dir_all(&dir)
                .with_context(|| format!("templates dir: {}", dir.display()))?;
            std::fs::write(&file, html)
                .with_context(|| format!("template export: {}", file.display()))?;
        }
        Ok(())
    }

    /// the pending migrations (user_version < step index + 1), in
    /// ONE transaction: an interrupted run is never left half
    /// migrated.
    fn migrate(conn: &mut Connection) -> Result<()> {
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if (version as usize) >= MIGRATIONS.len() {
            return Ok(());
        }
        // The v5 step rebuilds fin_category (DROP + rename) while
        // fin_rule / fin_transaction / fin_budget reference it. In
        // this build FK enforcement defaults to ON, so the DROP of
        // the parent is refused and the whole DB failed to open
        // (production 2026-12-11). `foreign_keys` is a per-connection
        // pragma and a NO-OP inside a transaction: turn it OFF here,
        // before the transaction, and back ON after the commit.
        conn.pragma_update(None, "foreign_keys", "OFF")?;
        let tx = conn.transaction()?;
        for (i, step) in MIGRATIONS.iter().enumerate() {
            if (i as i64) >= version {
                tx.execute_batch(step)?;
            }
        }
        tx.pragma_update(None, "user_version", MIGRATIONS.len() as i64)?;
        tx.commit()?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        Ok(())
    }

    /// the schema version of this build (MIGRATIONS.len()).
    pub fn version(&self) -> i64 {
        MIGRATIONS.len() as i64
    }

    /// the file's path (the logs and the user see where it lives).
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// generic key/value: the upsert (the daemon's own metadata,
    /// e.g. the last start).
    pub fn note(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// read a generic key/value (absent = None).
    pub fn get(&self, key: &str) -> Result<Option<String>> {
        let conn = self.lock()?;
        match conn.query_row(
            "SELECT value FROM meta WHERE key = ?1",
            params![key],
            |r| r.get::<_, String>(0),
        ) {
            Ok(s) => Ok(Some(s)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// the connection, for the modules that use this layer (the
    /// domain tables run their own SQL here). The closure returns
    /// the module's result
    pub fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let conn = self.lock()?;
        f(&conn)
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|e| anyhow::anyhow!("nous.db: poisoned mutex: {e}"))
    }
}

/// 5.53: the `Db` implements the `DbProvider` trait (the plugin
/// contract). The core's `Db` IS the DB provider (the SQLite
/// implementation). A future Postgres plugin would implement the
/// same trait. The core dispatches SQL to `&dyn DbProvider`; the
/// financial plugin uses it
impl crate::plugins::DbProvider for Db {
    fn query(&self, sql: &str, params: &[serde_json::Value]) -> anyhow::Result<serde_json::Value> {
        use serde_json::Value as J;
        self.with_conn(|c| {
            let mut ps = c.prepare(sql).context("sql prepare")?;
            if !ps.readonly() {
                return Err(anyhow::anyhow!("a DbProvider query must be read-only"));
            }
            let names: Vec<String> = ps.column_names().map(|s| s.to_string()).collect();
            for (i, p) in params.iter().enumerate() {
                let v = match p {
                    J::Null => rusqlite::types::Value::Null,
                    J::String(s) => rusqlite::types::Value::Text(s.clone()),
                    J::Number(n) => {
                        if let Some(i) = n.as_i64() {
                            rusqlite::types::Value::Integer(i)
                        } else {
                            rusqlite::types::Value::Real(n.as_f64().unwrap_or(0.0))
                        }
                    }
                    J::Bool(b) => rusqlite::types::Value::Integer(i64::from(*b)),
                    _ => rusqlite::types::Value::Null,
                };
                ps.raw_bind_parameter(i + 1, v)?;
            }
            let mut rows = ps.raw_query();
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let mut o = serde_json::Map::new();
                for (i, n) in names.iter().enumerate() {
                    let v = match r.get_ref(i)? {
                        rusqlite::types::ValueRef::Null => J::Null,
                        rusqlite::types::ValueRef::Integer(i) => J::from(i),
                        rusqlite::types::ValueRef::Real(f) => J::from(f),
                        rusqlite::types::ValueRef::Text(t) => J::String(String::from_utf8_lossy(t).to_string()),
                        rusqlite::types::ValueRef::Blob(b) => J::String(format!("blob({} bytes)", b.len())),
                    };
                    o.insert(n.clone(), v);
                }
                out.push(J::Object(o));
            }
            Ok(J::Array(out))
        })
    }
    fn exec(&self, sql: &str, params: &[serde_json::Value]) -> anyhow::Result<u64> {
        use serde_json::Value as J;
        self.with_conn(|c| {
            let mut ps = c.prepare(sql).context("sql prepare")?;
            let mut bound = 0;
            for p in params.iter() {
                bound += 1;
                let v = match p {
                    J::Null => rusqlite::types::Value::Null,
                    J::String(s) => rusqlite::types::Value::Text(s.clone()),
                    J::Number(n) => {
                        if let Some(i) = n.as_i64() {
                            rusqlite::types::Value::Integer(i)
                        } else {
                            rusqlite::types::Value::Real(n.as_f64().unwrap_or(0.0))
                        }
                    }
                    J::Bool(b) => rusqlite::types::Value::Integer(i64::from(*b)),
                    _ => rusqlite::types::Value::Null,
                };
                ps.raw_bind_parameter(bound, v)?;
            }
            let n = ps.execute([])?;
            Ok(n as u64)
        })
    }
    fn schema(&self) -> anyhow::Result<String> {
        self.with_conn(|c| {
            let mut ps = c.prepare("SELECT sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY name")?;
            let mut rows = ps.raw_query();
            let mut out = String::new();
            while let Some(r) = rows.next()? {
                if let rusqlite::types::ValueRef::Text(t) = r.get_ref(0)? {
                    out.push_str(&String::from_utf8_lossy(t));
                    out.push_str(";\n");
                }
            }
            Ok(out)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("nous-db-{name}-{}", std::process::id()))
    }

    #[test]
    fn open_creates_and_migrates() {
        let dir = tmp("create");
        let db = Db::open(&dir).expect("open");
        assert_eq!(db.version(), MIGRATIONS.len() as i64);
        assert!(dir.join("nous.db").exists());
        assert!(db.get("nope").expect("get").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 5.36: v6 -> v7 — each saved page_template row becomes its
    /// file (an existing file is never overwritten; a tipo that is a
    /// path is skipped), then the table is dropped
    #[test]
    fn migration_v7_exports_templates_to_files() {
        let dir = tmp("tpl-export");
        let _ = std::fs::remove_dir_all(&dir);
        {
            std::fs::create_dir_all(&dir).expect("dir");
            let conn = Connection::open(dir.join("nous.db")).expect("open raw");
            for step in &MIGRATIONS[..6] {
                conn.execute_batch(step).expect("base steps");
            }
            conn.execute_batch(
                "INSERT INTO page_template (tipo, html) VALUES ('novo', '<p>db novo</p>');
                 INSERT INTO page_template (tipo, html) VALUES ('existe', '<p>db existe</p>');
                 INSERT INTO page_template (tipo, html) VALUES ('../fora', '<p>x</p>');",
            )
            .expect("rows");
            conn.pragma_update(None, "user_version", 6).expect("pin v6");
        }
        let kept = dir.join("templates").join("existe").join("existe.html");
        std::fs::create_dir_all(kept.parent().unwrap()).expect("dir");
        std::fs::write(&kept, "<p>ficheiro</p>").expect("file");
        let db = Db::open(&dir).expect("open must migrate v6 -> v7");
        assert_eq!(db.version(), MIGRATIONS.len() as i64);
        let novo = dir.join("templates").join("novo").join("novo.html");
        assert_eq!(std::fs::read_to_string(novo).expect("exported"), "<p>db novo</p>");
        assert_eq!(std::fs::read_to_string(&kept).expect("kept"), "<p>ficheiro</p>");
        assert!(!dir.join("fora").exists());
        let tables: i64 = db
            .with_conn(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE name = 'page_template'",
                    [],
                    |r| r.get(0),
                )?)
            })
            .expect("count");
        assert_eq!(tables, 0, "the table is gone");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// regression (production 2026-12-11): the v5 step rebuilds
    /// fin_category while fin_rule references it; with FK
    /// enforcement ON during the migrate the DROP of the parent is
    /// refused and the DB failed to open. The test mirrors the
    /// production state (v4 + a rule child) and opens it.
    #[test]
    fn migration_v5_survives_fk_children() {
        let dir = tmp("fk-migrate");
        {
            std::fs::create_dir_all(&dir).expect("dir");
            let conn = Connection::open(dir.join("nous.db")).expect("open raw");
            for step in &MIGRATIONS[..4] {
                conn.execute_batch(step).expect("base steps");
            }
            conn.execute_batch(
                "INSERT INTO fin_category (id, nome, tipo)
                 VALUES ('mercados', 'Mercados', 'despesa');
                 INSERT INTO fin_rule (padrao, categoria)
                 VALUES ('continente', 'mercados');",
            )
            .expect("seed the children");
            conn.pragma_update(None, "user_version", 4).expect("pin v4");
        }
        let db = Db::open(&dir).expect("open must migrate v4 -> v5");
        assert_eq!(db.version(), MIGRATIONS.len() as i64);
        let kids = db
            .with_conn(|c| {
                let n = c
                    .query_row(
                        "SELECT COUNT(*) FROM fin_rule WHERE categoria = 'mercados'",
                        [],
                        |r| r.get::<_, i64>(0),
                    )
                    .map_err(|e| anyhow::anyhow!("count fin_rule: {e}"))?;
                Ok(n)
            })
            .expect("count the children");
        assert_eq!(kids, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn note_get_roundtrip_and_upsert() {
        let dir = tmp("upsert");
        let db = Db::open(&dir).expect("open");
        db.note("k", "v1").expect("note");
        assert_eq!(db.get("k").expect("get").as_deref(), Some("v1"));
        db.note("k", "v2").expect("note 2");
        assert_eq!(db.get("k").expect("get").as_deref(), Some("v2"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reopen_persists_version_and_data() {
        let dir = tmp("reopen");
        {
            let db = Db::open(&dir).expect("open");
            db.note("k", "v").expect("note");
        }
        let db = Db::open(&dir).expect("reopen");
        assert_eq!(db.version(), MIGRATIONS.len() as i64);
        assert_eq!(db.get("k").expect("get").as_deref(), Some("v"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_corrupt_file_is_an_error_not_a_panic() {
        let dir = tmp("corrupt");
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("nous.db"), b"this is not a sqlite file at all")
            .expect("write");
        assert!(Db::open(&dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fresh_file_migrates_from_zero() {
        // simulate a db written by an OLDER build (no tables,
        // user_version 0): open must run the migration
        let dir = tmp("old");
        std::fs::create_dir_all(&dir).expect("dir");
        {
            let conn = Connection::open(dir.join("nous.db")).expect("raw");
            conn.execute_batch("PRAGMA user_version = 0;").expect("pragma");
        }
        let db = Db::open(&dir).expect("open");
        assert_eq!(db.version(), MIGRATIONS.len() as i64);
        // the migration ran: the meta table exists and accepts data
        db.note("k", "v").expect("note");
        assert_eq!(db.get("k").expect("get").as_deref(), Some("v"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
