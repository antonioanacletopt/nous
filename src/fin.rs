/// BUILD 5.17: the finances (the first user of the tabular layer).
///
/// The model's doors (the tools): fin_ingest (a statement's PDF),
/// fin_add (a single line by hand), fin_list, fin_set_category,
/// fin_rule_add, fin_accounts. The orchestration is CODE (the
/// parse, the idempotent insert, the learned rules); the
/// CLASSIFICATION is the model (the first time: fin_set_category;
/// after: fin_rule_add teaches the code and the next statements
/// classify themselves).
///
/// The amounts are CENTS everywhere (integer; never float).
use crate::db::Db;
use crate::pdf;
use crate::stmt;
use anyhow::{anyhow, Context, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value as J};
use std::path::Path;

/// the id in the DB (only [a-z0-9-]: the slug keeps it safe)
fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').to_string()
}

fn euros(cents: i64) -> String {
    format!("{:.2}", cents as f64 / 100.0)
}

fn find_or_create_account(
    conn: &Connection,
    nome: &str,
    tipo: &str,
    iban: Option<&str>,
) -> Result<String> {
    let id: Option<String> = conn
        .query_row(
            "SELECT id FROM fin_account WHERE lower(nome) = lower(?1)",
            params![nome],
            |r| r.get(0),
        )
        .ok();
    if let Some(id) = id {
        return Ok(id);
    }
    let base = slug(nome);
    let base = if base.is_empty() { "conta".to_string() } else { base };
    let mut i = 1usize;
    loop {
        let id = if i == 1 { base.clone() } else { format!("{base}-{i}") };
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM fin_account WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .unwrap_or(1);
        if n == 0 {
            conn.execute(
                "INSERT INTO fin_account (id, nome, tipo, iban) VALUES (?1, ?2, ?3, ?4)",
                params![id, nome, tipo, iban],
            )?;
            return Ok(id);
        }
        i += 1;
    }
}

fn find_or_create_category(conn: &Connection, nome: &str, tipo: &str) -> Result<String> {
    let id: Option<String> = conn
        .query_row(
            "SELECT id FROM fin_category WHERE lower(nome) = lower(?1)",
            params![nome],
            |r| r.get(0),
        )
        .ok();
    if let Some(id) = id {
        return Ok(id);
    }
    let base = slug(nome);
    let base = if base.is_empty() { "categoria".to_string() } else { base };
    let mut i = 1usize;
    loop {
        let id = if i == 1 { base.clone() } else { format!("{base}-{i}") };
        let n: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM fin_category WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .unwrap_or(1);
        if n == 0 {
            conn.execute(
                "INSERT INTO fin_category (id, nome, tipo) VALUES (?1, ?2, ?3)",
                params![id, nome, tipo],
            )?;
            return Ok(id);
        }
        i += 1;
    }
}

/// the PURE core of the learned rules (testable): the longest
/// pattern that the description contains wins (specificity)
pub fn pick_rule(descricao: &str, rules: &[(String, String)]) -> Option<String> {
    let low = descricao.to_lowercase();
    rules
        .iter()
        .find(|(p, _)| !p.is_empty() && low.contains(&p.to_lowercase()))
        .map(|(_, c)| c.clone())
}

fn match_rule(conn: &Connection, conta_id: &str, descricao: &str) -> Result<Option<String>> {
    let mut ps = conn.prepare(
        "SELECT padrao, categoria FROM fin_rule
         WHERE conta IS NULL OR conta = ?1
         ORDER BY length(padrao) DESC",
    )?;
    let rules: Vec<(String, String)> = ps
        .query_map(params![conta_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .filter_map(|r| r.ok())
        .collect();
    Ok(pick_rule(descricao, &rules))
}

/// imports a statement (a PDF): the parse (code) + the idempotent
/// insert (the UNIQUE never duplicates) + the auto-classification
/// (the learned rules). The answer says what arrived and what is
/// still WITHOUT a category (the model's part)
pub fn ingest(
    db: &Db,
    path: &Path,
    conta: &str,
    tipo: &str,
    iban: Option<&str>,
) -> Result<J> {
    if tipo != "conta" && tipo != "cartao" {
        return Err(anyhow!("tipo invalido: {tipo} (usa 'conta' ou 'cartao')"));
    }
    let pages = pdf::extract_pages(path)
        .with_context(|| format!("nao consegui ler o pdf: {}", path.display()))?;
    let parsed = stmt::parse(&pages);
    if parsed.rows.is_empty() {
        return Err(anyhow!(
            "nenhuma linha reconhecida no pdf ({} pagina(s)) — le o texto com read_pdf e regista as linhas com fin_add",
            pages.len()
        ));
    }
    let origem = path.to_string_lossy().to_string();
    let mut novo = 0usize;
    let mut dup = 0usize;
    let mut sem_cat: Vec<J> = Vec::new();
    db.with_conn(|conn| -> Result<()> {
        let acc = find_or_create_account(conn, conta, tipo, iban)?;
        for row in &parsed.rows {
            let cat = match_rule(conn, &acc, &row.descricao)?;
            let r = conn.execute(
                "INSERT OR IGNORE INTO fin_transaction
                 (conta, data, descricao, montante, saldo, categoria, origem)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![acc, row.data, row.descricao, row.montante, row.saldo, cat, origem],
            )?;
            if r > 0 {
                novo += 1;
                if cat.is_none() {
                    let id: i64 = conn
                        .query_row("SELECT last_insert_rowid()", [], |r| r.get(0))?;
                    sem_cat.push(json!({
                        "id": id,
                        "data": row.data,
                        "descricao": row.descricao,
                        "montante_eur": euros(row.montante)
                    }));
                }
            } else {
                dup += 1;
            }
        }
        Ok(())
    })?;
    let sem_total = sem_cat.len();
    Ok(json!({
        "conta": conta,
        "periodo": parsed.periodo.map(|(a, b)| format!("{a} a {b}")),
        "saldo_inicial": parsed.saldo_inicial.map(euros),
        "saldo_final": parsed.saldo_final.map(euros),
        "linhas_total": parsed.rows.len(),
        "novas": novo,
        "duplicadas": dup,
        "sem_categoria_total": sem_total,
        "sem_categoria": sem_cat.into_iter().take(15).collect::<Vec<_>>(),
        "categorias": categories(db)?,
    }))
}

/// a single line by hand (the model's fallback: a line the code
/// did not see, read from the pdf's text)
pub fn add_row(
    db: &Db,
    conta: &str,
    tipo: &str,
    data: &str,
    descricao: &str,
    montante_cents: i64,
    categoria: Option<&str>,
) -> Result<J> {
    if !valid_iso_date(data) {
        return Err(anyhow!("data invalida: {data} (usa YYYY-MM-DD)"));
    }
    if tipo != "conta" && tipo != "cartao" {
        return Err(anyhow!("tipo invalido: {tipo} (usa 'conta' ou 'cartao')"));
    }
    let mut cat_id: Option<String> = None;
    db.with_conn(|conn| -> Result<()> {
        let acc = find_or_create_account(conn, conta, tipo, None)?;
        if let Some(c) = categoria {
            // a new category takes the type of the sign (a debit =
            // an expense); the user/model can fix it later
            let t = if montante_cents < 0 { "despesa" } else { "receita" };
            cat_id = Some(find_or_create_category(conn, c, t)?);
        }
        let r = conn.execute(
            "INSERT OR IGNORE INTO fin_transaction
             (conta, data, descricao, montante, saldo, categoria, origem)
             VALUES (?1, ?2, ?3, ?4, NULL, ?5, 'manual')",
            params![acc, data, descricao, montante_cents, cat_id],
        )?;
        if r == 0 {
            return Err(anyhow!("a linha ja existe (mesma conta, data, descricao e montante)"));
        }
        Ok(())
    })?;
    Ok(json!({"ok": true, "data": data, "descricao": descricao, "montante_eur": euros(montante_cents)}))
}

/// the registered lines (the filters are optional) + the totals of
/// the same window + the categories (the model knows what exists)
pub fn list_rows(
    db: &Db,
    conta: Option<&str>,
    mes: Option<&str>,
    categoria: Option<&str>,
) -> Result<J> {
    if let Some(m) = mes {
        if !m.chars().all(|c| c.is_ascii_digit() || c == '-') || m.len() != 7 {
            return Err(anyhow!("mes invalido: {m} (usa YYYY-MM)"));
        }
    }
    let like = mes.map(|m| format!("{m}%"));
    let (rows, total, count) = db.with_conn(|conn| -> Result<_> {
        let mut ps = conn.prepare(
            "SELECT t.id, t.data, t.descricao, t.montante, c.nome, a.nome
             FROM fin_transaction t
             JOIN fin_account a ON a.id = t.conta
             LEFT JOIN fin_category c ON c.id = t.categoria
             WHERE (?1 IS NULL OR lower(a.nome) = lower(?1))
               AND (?2 IS NULL OR t.data LIKE ?3)
               AND (?4 IS NULL OR lower(c.nome) = lower(?4))
             ORDER BY t.data DESC, t.id DESC
             LIMIT 50",
        )?;
        let rows: Vec<J> = ps
            .query_map(
                params![conta, mes, like, categoria],
                |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "data": r.get::<_, String>(1)?,
                        "descricao": r.get::<_, String>(2)?,
                        "montante_eur": euros(r.get::<_, i64>(3)?),
                        "categoria": r.get::<_, Option<String>>(4)?,
                        "conta": r.get::<_, String>(5)?,
                    }))
                },
            )?
            .filter_map(|r| r.ok())
            .collect();
        let (total, count): (i64, i64) = conn.query_row(
            "SELECT COALESCE(SUM(t.montante), 0), COUNT(*)
             FROM fin_transaction t
             JOIN fin_account a ON a.id = t.conta
             LEFT JOIN fin_category c ON c.id = t.categoria
             WHERE (?1 IS NULL OR lower(a.nome) = lower(?1))
               AND (?2 IS NULL OR t.data LIKE ?3)
               AND (?4 IS NULL OR lower(c.nome) = lower(?4))",
            params![conta, mes, like, categoria],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok((rows, total, count))
    })?;
    Ok(json!({
        "linhas": rows,
        "linhas_amostra_max": 50,
        "total_eur": euros(total),
        "total_linhas": count,
        "categorias": categories(db)?,
    }))
}

/// assigns a category to lines (by the ids of fin_ingest/fin_list)
pub fn set_category(db: &Db, ids: &[i64], categoria: &str, tipo: &str) -> Result<J> {
    if tipo != "receita" && tipo != "despesa" {
        return Err(anyhow!("tipo invalido: {tipo} (usa 'receita' ou 'despesa')"));
    }
    if ids.is_empty() {
        return Err(anyhow!("ids vazio: passa os ids das linhas (fin_ingest/fin_list)"));
    }
    let n = db.with_conn(|conn| -> Result<usize> {
        let id = find_or_create_category(conn, categoria, tipo)?;
        let marks = (2..=ids.len() + 1).map(|i| format!("?{i}")).collect::<Vec<_>>().join(", ");
        let mut ps = conn.prepare(&format!(
            "UPDATE fin_transaction SET categoria = ?1 WHERE id IN ({marks})"
        ))?;
        let mut p: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(id)];
        for i in ids {
            p.push(Box::new(*i));
        }
        let refs: Vec<&dyn rusqlite::ToSql> = p.iter().map(|b| b.as_ref()).collect();
        Ok(ps.execute(refs.as_slice())?)
    })?;
    Ok(json!({"ok": true, "categoria": categoria, "atualizadas": n}))
}

/// teaches a classification rule: a description containing the
/// pattern receives the category on the NEXT imports (the pattern
/// is a lowercase fragment, e.g. "continente", "mb way")
pub fn add_rule(
    db: &Db,
    padrao: &str,
    categoria: &str,
    tipo: &str,
    conta: Option<&str>,
) -> Result<J> {
    if tipo != "receita" && tipo != "despesa" {
        return Err(anyhow!("tipo invalido: {tipo} (usa 'receita' ou 'despesa')"));
    }
    let padrao = padrao.trim().to_lowercase();
    if padrao.len() < 3 {
        return Err(anyhow!("padrao curto demais: {padrao} (um fragmento da descricao, ex. 'continente')"));
    }
    db.with_conn(|conn| -> Result<()> {
        let cat = find_or_create_category(conn, categoria, tipo)?;
        let acc: Option<String> = match conta {
            Some(c) => Some(
                conn.query_row(
                    "SELECT id FROM fin_account WHERE lower(nome) = lower(?1)",
                    params![c],
                    |r| r.get(0),
                )
                .map_err(|_| anyhow!("conta nao encontrada: {c} (cria-a primeiro com fin_ingest/fin_add)"))?,
            ),
            None => None,
        };
        conn.execute(
            "INSERT INTO fin_rule (padrao, categoria, conta) VALUES (?1, ?2, ?3)",
            params![padrao, cat, acc],
        )?;
        Ok(())
    })?;
    Ok(json!({"ok": true, "padrao": padrao, "categoria": categoria}))
}

/// the registered accounts (+ how many lines each has)
pub fn accounts(db: &Db) -> Result<J> {
    let rows = db.with_conn(|conn| -> Result<Vec<J>> {
        let mut ps = conn.prepare(
            "SELECT a.nome, a.tipo, a.iban, COUNT(t.id)
             FROM fin_account a
             LEFT JOIN fin_transaction t ON t.conta = a.id
             GROUP BY a.id
             ORDER BY a.nome",
        )?;
        let v: Vec<J> = ps
            .query_map([], |r| {
                Ok(json!({
                    "nome": r.get::<_, String>(0)?,
                    "tipo": r.get::<_, String>(1)?,
                    "iban": r.get::<_, Option<String>>(2)?,
                    "linhas": r.get::<_, i64>(3)?,
                }))
            })?
            .filter_map(|r| r.ok())
            .collect();
        Ok(v)
    })?;
    Ok(json!({"contas": rows}))
}

/// the existing categories (the model knows what exists before
/// creating)
pub fn categories(db: &Db) -> Result<J> {
    let rows = db.with_conn(|conn| -> Result<Vec<J>> {
        let mut ps = conn.prepare("SELECT nome, tipo FROM fin_category ORDER BY nome")?;
        let v: Vec<J> = ps
            .query_map([], |r| {
                Ok(json!({"nome": r.get::<_, String>(0)?, "tipo": r.get::<_, String>(1)?}))
            })?
            .filter_map(|r| r.ok())
            .collect();
        Ok(v)
    })?;
    Ok(json!({"categorias": rows}))
}

fn valid_iso_date(s: &str) -> bool {
    if s.len() != 10 {
        return false;
    }
    let p: Vec<&str> = s.split('-').collect();
    if p.len() != 3 || p[0].len() != 4 || p[1].len() != 2 || p[2].len() != 2 {
        return false;
    }
    if !p.iter().all(|x| x.chars().all(|c| c.is_ascii_digit())) {
        return false;
    }
    let (y, m, d): (i32, i32, i32) = match (p[0].parse(), p[1].parse(), p[2].parse()) {
        (Ok(a), Ok(b), Ok(c)) => (a, b, c),
        _ => return false,
    };
    (1900..=2100).contains(&y) && (1..=12).contains(&m) && (1..=31).contains(&d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_db(name: &str) -> (std::path::PathBuf, Db) {
        let dir = std::env::temp_dir().join(format!("nous-fin-{name}-{}", std::process::id()));
        let db = Db::open(&dir).expect("open");
        (dir, db)
    }

    fn stmt_pdf(name: &str, lines: &[&str]) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("nous-fin-{name}-{}", std::process::id())).with_extension("pdf");
        std::fs::write(&p, crate::pdf::build_pdf(lines)).expect("write");
        p
    }

    const LISTAGEM: &[&str] = &[
        "Listagem de Movimentos",
        "Data Operacao",
        "Data valor",
        "Descricao",
        "Montante Saldo Contabilistico",
        "05-01-2026",
        "05-01-2026",
        "Salario Acme Lda",
        "2500,00 EUR",
        "3000,00 EUR",
        "06-01-2026",
        "06-01-2026",
        "COMPRA CONTINENTE SEIXAL",
        "-45,20 EUR",
        "2954,80 EUR",
        "07-01-2026",
        "07-01-2026",
        "DIBITO DIRETO-EDP-12345",
        "-80,00 EUR",
        "2874,80 EUR",
    ];

    #[test]
    fn the_ingest_saves_and_is_idempotent() {
        let (dir, db) = tmp_db("ingest");
        let p = stmt_pdf("ingest", LISTAGEM);
        let v = ingest(&db, &p, "Santander", "conta", Some("PT50001800036065833302034")).expect("ingest");
        assert_eq!(v["novas"], 3);
        assert_eq!(v["duplicadas"], 0);
        assert_eq!(v["sem_categoria_total"], 3);
        // the same file again: zero new, three duplicates
        let v = ingest(&db, &p, "Santander", "conta", None).expect("re-ingest");
        assert_eq!(v["novas"], 0);
        assert_eq!(v["duplicadas"], 3);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn the_rules_classify_the_next_import() {
        let (dir, db) = tmp_db("rules");
        let p = stmt_pdf("rules", LISTAGEM);
        ingest(&db, &p, "Santander", "conta", None).expect("ingest");
        // the model learned: "continente" is a market, "edp" is energy
        add_rule(&db, "continente", "Mercados", "despesa", None).expect("rule");
        add_rule(&db, "edp", "Energia", "despesa", None).expect("rule");
        let p2 = stmt_pdf("rules2", &[
            "Listagem de Movimentos",
            "05-02-2026",
            "05-02-2026",
            "COMPRA CONTINENTE BOM DIA",
            "-30,00 EUR",
            "100,00 EUR",
            "06-02-2026",
            "06-02-2026",
            "DIBITO DIRETO-EDP-12345",
            "-70,00 EUR",
            "70,00 EUR",
        ]);
        let v = ingest(&db, &p2, "Santander", "conta", None).expect("ingest 2");
        assert_eq!(v["novas"], 2);
        assert_eq!(v["sem_categoria_total"], 0, "as regras devem ter classificado: {v}");
        // the longest pattern wins (specificity)
        assert_eq!(
            pick_rule(
                "COMPRA CONTINENTE SEIXAL",
                &[( "mercado".into(), "X".into()), ("continente".into(), "Mercados".into())]
            ),
            Some("Mercados".to_string())
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_file(&p2);
    }

    #[test]
    fn set_category_and_list() {
        let (dir, db) = tmp_db("cat");
        let p = stmt_pdf("cat", LISTAGEM);
        let v = ingest(&db, &p, "Santander", "conta", None).expect("ingest");
        let ids: Vec<i64> = v["sem_categoria"]
            .as_array()
            .expect("sem_categoria")
            .iter()
            .filter(|l| l["descricao"].as_str().unwrap().contains("EDP"))
            .map(|l| l["id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids.len(), 1);
        set_category(&db, &ids, "Energia", "despesa").expect("set");
        let l = list_rows(&db, Some("santander"), Some("2026-01"), None).expect("list");
        assert_eq!(l["total_linhas"], 3);
        assert_eq!(l["total_eur"], euros(250000 - 4520 - 8000));
        let edp = l["linhas"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["descricao"].as_str().unwrap().contains("EDP"))
            .expect("edp");
        assert_eq!(edp["categoria"], "Energia");
        let a = accounts(&db).expect("accounts");
        assert_eq!(a["contas"].as_array().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn add_row_validates_and_stores() {
        let (_dir, db) = tmp_db("add");
        assert!(add_row(&db, "Santander", "conta", "2026/01/05", "ruim", 100, None).is_err());
        let v = add_row(&db, "Santander", "conta", "2026-01-05", "Pagamento cartao", -30086, Some("Cartao"))
            .expect("add");
        assert_eq!(v["montante_eur"], "-300.86");
        let l = list_rows(&db, None, None, None).expect("list");
        assert_eq!(l["total_linhas"], 1);
        // the duplicate is an error (the model knows)
        assert!(add_row(&db, "Santander", "conta", "2026-01-05", "Pagamento cartao", -30086, None).is_err());
    }
}
