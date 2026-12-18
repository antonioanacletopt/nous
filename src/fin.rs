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
use anyhow::Result;

use serde_json::{json, Value as J};

fn euros(cents: i64) -> String {
    format!("{:.2}", cents as f64 / 100.0)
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

/// 5.17d: the registered credits (the current state of each contract
/// + the last snapshot + how many statements the history has)
pub fn credit_list(db: &Db) -> Result<J> {
    let rows = db.with_conn(|conn| -> Result<Vec<J>> {
        let mut ps = conn.prepare(
            "SELECT c.id, c.instituicao, c.contrato, c.produto, c.saldo, c.prestacao,
                    c.taxa, c.vencimento, c.fim_contrato,
                    s.data, s.pago,
                    (SELECT COUNT(*) FROM fin_credit_stmt t WHERE t.credit = c.id)
             FROM fin_credit c
             LEFT JOIN fin_credit_stmt s
               ON s.credit = c.id AND s.data = (
                    SELECT MAX(data) FROM fin_credit_stmt t WHERE t.credit = c.id)
             ORDER BY c.instituicao",
        )?;
        let v: Vec<J> = ps
            .query_map([], |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "instituicao": r.get::<_, String>(1)?,
                    "contrato": r.get::<_, Option<String>>(2)?,
                    "produto": r.get::<_, Option<String>>(3)?,
                    "saldo_eur": euros(r.get::<_, i64>(4)?),
                    "prestacao_eur": euros(r.get::<_, i64>(5)?),
                    "taxa": r.get::<_, Option<String>>(6)?,
                    "vencimento": r.get::<_, Option<String>>(7)?,
                    "fim_contrato": r.get::<_, Option<String>>(8)?,
                    "ultimo_extrato": r.get::<_, Option<String>>(9)?,
                    "pago_ultimo_eur": r.get::<_, Option<i64>>(10)?.map(euros),
                    "extratos": r.get::<_, i64>(11)?,
                }))
            })?
            .filter_map(|r| r.ok())
            .collect();
        Ok(v)
    })?;
    let total: i64 = db.with_conn(|conn| {
        Ok(conn.query_row(
            "SELECT COALESCE(SUM(saldo), 0) FROM fin_credit",
            [],
            |r| r.get(0),
        )?)
    })?;
    Ok(json!({"creditos": rows, "saldo_total_eur": euros(total)}))
}

/// 5.17e: a valid month (YYYY-MM)
pub fn valid_mes(s: &str) -> bool {
    if s.len() != 7 || s.as_bytes().get(4) != Some(&b'-') {
        return false;
    }
    match (s[..4].parse::<i32>(), s[5..].parse::<i32>()) {
        (Ok(y), Ok(m)) => (1900..=2100).contains(&y) && (1..=12).contains(&m),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 5.17d: the credit is stored (the upsert) and the snapshots are
    // the history (the comparison is the code's)

    // 6.2: tests moved to the financas plugin (cents_of, installment_due)

    // 5.17e: the budget (the plan) + the report (the CODE's plan vs
    // real: the categories are the union of plan and real; the
    // credits' month = the due date in the month)

    // 5.21: the CONTRACTED values (recorrente_set) - validation and
    // the upsert (the same "nome desde ate" re-set = still one row;
    // the rent "will be 656 from January" = a NEW row, a new desde)

    // 5.21: the month's PLAN (plan_for) - the order is the spec:
    // 1. the explicit fin_budget (the direct word wins); 2. the sum
    // of the ACTIVE contracted values (desde <= mes <= ate/open);
    // out of range = 0

    // 5.21: "follows the real" (follow_real) - the average of the
    // up-to-3 months BEFORE the month with spending; none = 0. A
    // contracted value WITHOUT 'valor' feeds this into the plan

    // 5.21: the report's TRANSITO - the pass-through money is OUT of
    // the incomes/expenses (the principal cancels) and in its own
    // section (in, out, the net + the detailed movements). The
    // normal categories keep their movements (the pointer)

}
