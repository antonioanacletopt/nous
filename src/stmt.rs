/// BUILD 5.17: the bank statement's parser (the state machine).
///
/// MEASURED on the real Santander statements (three layouts, all
/// confirmed on the user's files):
/// - "Listagem de Movimentos" (account): the dates alone on a line
///   (DD-MM-YYYY, twice: the operation date + the value date), the
///   description (one or more lines), the amount ("X,XX EUR", a
///   minus = a debit), the balance ("X,XX EUR")
/// - "Extrato Consolidado" (account): the dates alone on a line
///   (DD-MM; the YEAR comes from the period's header: the only
///   line with TWO full ISO dates — its label's accents never
///   survive the extraction), the description, the amount and the
///   balance WITHOUT the currency; a "Saldo Inicial" before the
///   first line
/// - "Extrato do Cartao" (credit card): the date AND the
///   description on the SAME line ("26/10 COMPRA TPA*5107 ..."),
///   the amount, NO balance
///
/// Pure (no I/O, no DB): the tests run on SYNTHETIC fixtures with
/// the exact layout of the statements (the real files carry
/// personal data and never enter the repo; the live smoke checks
/// the real ones).
///
/// The contract: a line starts with TWO consecutive dates (or a
/// date+description line) and ends with ONE amount (two: amount +
/// balance). Everything else (headers, marketing, the account
/// summary) never matches the state machine and is dropped.
pub struct Row {
    /// the value date, ISO YYYY-MM-DD (in the account's layouts
    /// the line shows two dates: the operation and the value — the
    /// value one is what counts)
    pub data: String,
    pub descricao: String,
    /// cents, signed (negative = a debit/an expense)
    pub montante: i64,
    /// cents; the card's statements have no balance
    pub saldo: Option<i64>,
}

pub struct Parsed {
    pub rows: Vec<Row>,
    /// (the start ISO, the end ISO) when the header says it
    pub periodo: Option<(String, String)>,
    /// the "Saldo Inicial" (cents), when present
    pub saldo_inicial: Option<i64>,
    /// the "Saldo em Divida" of the card (cents), when present
    pub saldo_final: Option<i64>,
}

/// the amount to CENTS. The Portuguese form: the comma is the
/// decimal, the dot the thousands ("1.569,22" = 156 922). Without
/// a comma, a dot with 2 decimals is the decimal ("658.20"); a dot
/// with 3 is the thousands ("1.569"). The sign is leading
pub fn money_cents(s: &str) -> Option<i64> {
    let t = s
        .trim()
        .trim_end_matches(|c| c == ' ' || c == '\u{20ac}');
    let t = t.strip_suffix("EUR").unwrap_or(t);
    let t = t.trim();
    if t.is_empty() {
        return None;
    }
    let neg = t.starts_with('-');
    let t = t.strip_prefix('-').unwrap_or(t);
    let t = t.trim();
    // a pure text is not an amount (the "EUR" line of the
    // consolidated statement, a number inside a description)
    if !t.chars().all(|c| c.is_ascii_digit() || c == ',' || c == '.') {
        return None;
    }
    let (int, dec): (String, String) = if let Some(i) = t.rfind(',') {
        let (a, b) = t.split_at(i);
        (a.to_string(), b[1..].to_string())
    } else if let Some(i) = t.rfind('.') {
        let (a, b) = t.split_at(i);
        let after = &b[1..];
        if after.len() == 3 {
            // "1.569" = one thousand five hundred sixty-nine
            (t.to_string(), String::new())
        } else {
            (a.to_string(), after.to_string())
        }
    } else {
        (t.to_string(), String::new())
    };
    let int: i64 = int
        .chars()
        .filter(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .ok()?;
    let dec: i64 = {
        let d: String = dec.chars().filter(|c| c.is_ascii_digit()).take(2).collect();
        if d.is_empty() {
            0
        } else {
            d.parse().unwrap_or(0)
        }
    };
    let v = int.checked_mul(100).and_then(|a| a.checked_add(dec))?;
    Some(if neg { -v } else { v })
}

fn date_full(l: &str) -> Option<(i32, i32, i32)> {
    let p: Vec<&str> = l.split(|c| c == '-' || c == '/').collect();
    if p.len() != 3 {
        return None;
    }
    let (d, m, y): (i32, i32, i32) = (
        p[0].parse().ok()?,
        p[1].parse().ok()?,
        p[2].parse().ok()?,
    );
    if (1..=31).contains(&d) && (1..=12).contains(&m) && (1900..=2100).contains(&y) {
        Some((d, m, y))
    } else {
        None
    }
}

fn date_short(l: &str) -> Option<(i32, i32)> {
    let p: Vec<&str> = l.split(|c| c == '-' || c == '/').collect();
    if p.len() != 2 || p[0].len() != 2 || p[1].len() != 2 {
        return None;
    }
    let (d, m): (i32, i32) = (p[0].parse().ok()?, p[1].parse().ok()?);
    if (1..=31).contains(&d) && (1..=12).contains(&m) {
        Some((d, m))
    } else {
        None
    }
}

/// "26/10 COMPRA TPA*5107 ..." = a short date + a description on
/// the SAME line (the card's layout)
fn date_inline(l: &str) -> Option<((i32, i32), String)> {
    let rest = l.splitn(2, |c| c == ' ' || c == '\t').collect::<Vec<_>>();
    if rest.len() != 2 || rest[1].trim().is_empty() {
        return None;
    }
    Some((date_short(rest[0])?, rest[1].trim().to_string()))
}

fn iso(d: i32, m: i32, y: i32) -> String {
    format!("{y:04}-{m:02}-{d:02}")
}

/// the year of a DD-MM line: the period's end year (a month far
/// above the period's end month belongs to the previous year — a
/// statement that crosses the year); without a period, the newest
/// year seen in the document; without even that, the current year
/// (the last resort of a statement that says nothing)
fn year_for(month: i32, periodo: Option<(&str, &str)>, year_ctx: Option<i32>) -> i32 {
    use chrono::Datelike;
    if let Some((_, end)) = periodo {
        let p: Vec<&str> = end.split('-').collect();
        if p.len() == 3 {
            let (em, ey): (i32, i32) = match (p[1].parse(), p[0].parse()) {
                (Ok(em), Ok(ey)) => (em, ey),
                _ => return year_ctx.unwrap_or(chrono::Local::now().year()),
            };
            if month > em + 1 {
                return ey - 1;
            }
            return ey;
        }
    }
    year_ctx.unwrap_or(chrono::Local::now().year())
}

pub fn parse(pages: &[String]) -> Parsed {
    let lines: Vec<String> = pages
        .iter()
        .flat_map(|p| p.lines())
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();

    // the context (before the machine runs): the period (the
    // consolidated's header) + the newest year in the document
    let mut periodo: Option<(String, String)> = None;
    let mut year_ctx: Option<i32> = None;
    for l in &lines {
        if periodo.is_none() {
            // the period's header (the consolidated's): the ONLY
            // line of the measured layouts with TWO full ISO dates.
            // Match on the structure, not on the label's word: the
            // "PERIOO" label's accents never survive the
            // extraction (it arrives mutilated, e.g. "PERIDO DE")
            let ys: Vec<&str> = l
                .split_whitespace()
                .filter(|w| {
                    w.len() == 10
                        && w.chars().filter(|c| *c == '-').count() == 2
                        && w.chars().filter(|c| c.is_ascii_digit()).count() == 8
                })
                .collect();
            if ys.len() == 2 {
                periodo = Some((ys[0].to_string(), ys[1].to_string()));
            }
        }
        // a run of 4 digits (a "2026" inside "16/11/2026" or
        // "2026-10-31") is a year candidate
        let mut digits: Vec<char> = Vec::new();
        for c in l.chars() {
            if c.is_ascii_digit() {
                digits.push(c);
            } else {
                let s: String = digits.drain(..).collect();
                if s.len() == 4 {
                    if let Ok(y) = s.parse::<i32>() {
                        if (1900..=2100).contains(&y) {
                            year_ctx = Some(year_ctx.map_or(y, |c| c.max(y)));
                        }
                    }
                }
            }
        }
    }

    #[derive(PartialEq, Clone, Copy)]
    enum Expect {
        None,
        SaldoInicial,
        SaldoFinal,
    }

    enum St {
        Idle,
        Pair1(String),
        Desc {
            d: String,
            desc: Vec<String>,
        },
        Amt {
            d: String,
            desc: Vec<String>,
            m: i64,
        },
    }

    let mut st = St::Idle;
    let mut expect = Expect::None;
    // the detail section's gate (see the loop): the machine only
    // runs after it opens
    let mut detail = false;
    let mut out = Parsed {
        rows: Vec::new(),
        periodo,
        saldo_inicial: None,
        saldo_final: None,
    };

    macro_rules! flush {
        () => {{
            // a Desc without an amount is a false start (a header
            // line after a date); an Amt with no balance is the
            // card's layout (the row ends)
            match std::mem::replace(&mut st, St::Idle) {
                St::Amt { d, desc, m } => out.rows.push(Row {
                    data: d,
                    descricao: desc.join(" "),
                    montante: m,
                    saldo: None,
                }),
                _ => {}
            }
        }};
    }

    for l in &lines {
        let up = l.to_uppercase();
        if up.contains("SALDO INICIAL") {
            flush!();
            st = St::Idle;
            expect = Expect::SaldoInicial;
            continue;
        }
        if up.contains("SALDO EM D") {
            // "Saldo em Divida" (the accents never survive the
            // extraction: match on the stable core)
            flush!();
            st = St::Idle;
            expect = Expect::SaldoFinal;
            continue;
        }
        if matches!(expect, Expect::SaldoInicial | Expect::SaldoFinal) {
            if let Some(c) = money_cents(l) {
                match expect {
                    Expect::SaldoInicial => out.saldo_inicial = Some(c),
                    Expect::SaldoFinal => out.saldo_final = Some(c),
                    Expect::None => {}
                }
                expect = Expect::None;
                continue;
            }
        }

        // the machine only runs inside the DETAIL section. Measured
        // on the three layouts: the numbers of the headers and the
        // summary blocks BEFORE it (the consolidated's "Resumo das
        // Contas", the card's "Limite / Saldo em Divida" block)
        // would otherwise produce phantom rows. The section opens at
        // the first line with "MOVIMENTOS" ("Listagem de
        // Movimentos", "Detalhe de Movimentos", "*Movimentos de
        // Cartao*"). The saldo captures above run regardless (the
        // card's "Saldo em Divida" sits in its header, before the
        // gate)
        if !detail {
            if up.contains("MOVIMENTOS") {
                detail = true;
            } else {
                continue;
            }
        }

        if let Some((d, m, y)) = date_full(l) {
            let d = iso(d, m, y);
            flush!();
            st = St::Pair1(d);
            continue;
        }
        if let Some((d, m)) = date_short(l) {
            let per = out.periodo.as_ref().map(|(a, b)| (a.as_str(), b.as_str()));
            let d = iso(d, m, year_for(m, per, year_ctx));
            flush!();
            st = St::Pair1(d);
            continue;
        }
        if let Some((dm, rest)) = date_inline(l) {
            let per = out.periodo.as_ref().map(|(a, b)| (a.as_str(), b.as_str()));
            let d = iso(dm.0, dm.1, year_for(dm.1, per, year_ctx));
            flush!();
            st = St::Desc {
                d,
                desc: vec![rest],
            };
            continue;
        }
        if let Some(m) = money_cents(l) {
            match std::mem::replace(&mut st, St::Idle) {
                St::Desc { d, desc } => {
                    st = St::Amt { d, desc, m };
                }
                St::Amt { d, desc, m: m1 } => {
                    // the second number is the balance (the
                    // account's layouts)
                    out.rows.push(Row {
                        data: d,
                        descricao: desc.join(" "),
                        montante: m1,
                        saldo: Some(m),
                    });
                }
                _ => {}
            }
            continue;
        }

        // a plain text line
        match std::mem::replace(&mut st, St::Idle) {
            St::Desc { d, mut desc } => {
                // the description continues (it can span lines)
                desc.push(l.clone());
                st = St::Desc { d, desc };
            }
            St::Pair1(d) => {
                // the description starts (the account's layouts:
                // the two date lines, then the text)
                st = St::Desc {
                    d,
                    desc: vec![l.clone()],
                };
            }
            _ => {}
        }
    }
    flush!();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(lines: &[&str]) -> Parsed {
        parse(&[lines.join("\n")])
    }

    // the "Listagem de Movimentos" (the user's real layout): full
    // dates, the description in 1-2 lines, the amount + the
    // balance with the EUR
    #[test]
    fn the_listing_layout() {
        let p = one(&[
            "Saldos e movimentos",
            "Listagem de Movimentos",
            "Data Operacao",
            "Data valor",
            "Descricao",
            "Montante Saldo Contabilistico",
            "09-12-2026",
            "09-12-2026",
            "Irs Reembolso Santander",
            "Rewards",
            "-2,96 EUR",
            "148,65 EUR",
            "09-12-2026",
            "09-12-2026",
            "Trf. MB WAY de Brites",
            "Maria Graca Manteiga",
            "13,00 EUR",
            "141,05 EUR",
            "07-12-2026",
            "07-12-2026",
            "Aliexpress",
            "-27,96 EUR",
            "128,05 EUR",
        ]);
        assert_eq!(p.rows.len(), 3);
        let r0 = &p.rows[0];
        assert_eq!(r0.data, "2026-12-09");
        assert_eq!(r0.descricao, "Irs Reembolso Santander Rewards");
        assert_eq!(r0.montante, -296);
        assert_eq!(r0.saldo, Some(14865));
        let r1 = &p.rows[1];
        assert_eq!(r1.descricao, "Trf. MB WAY de Brites Maria Graca Manteiga");
        assert_eq!(r1.montante, 1300);
        let r2 = &p.rows[2];
        assert_eq!(r2.montante, -2796);
        assert_eq!(r2.saldo, Some(12805));
    }

    // the "Extrato Consolidado" (the user's real layout): the
    // period in the header (the year comes from there), the DD-MM
    // dates, the amounts without the currency, the Saldo Inicial
    #[test]
    fn the_consolidated_layout() {
        let p = one(&[
            "EXTRATO N 37",
            "CONTA N 0003.60658333020",
            // the real header arrives WITHOUT the accent's letter
            // (the extraction mangles it): "PERIDO DE ..."
            "PERIDO DE 2026-10-31 A 2026-11-30",
            "PAGINA 002/005",
            "Resumo das Contas",
            "DEP.OUT ACTIVOS",
            "DEPOSITOS A ORDEM",
            "EUR",
            "1.569,22",
            "30-11",
            "TOTAL",
            "1.569,22",
            "RESPONSABILIDADES",
            "CREDITO PESSOAL",
            "EUR",
            "-471,82",
            "30-10",
            "CARTAO DE CREDITO SANTAND",
            "EUR",
            "-161,73",
            "30-11",
            "TOTAL",
            "-633,55",
            "Detalhe de Movimentos da Conta a Ordem",
            "Moeda: EUR",
            "Saldo Inicial",
            "EUR",
            "658,20",
            "02-11",
            "02-11",
            "COMPRA *4596 NOS CINEMAS ALMADA FALMADA",
            "-5,40",
            "652,80",
            "02-11",
            "02-11",
            "DIBITO DIRETO-MEDICARE-ADC2400000042803",
            "-29,90",
            "560,15",
            "03-11",
            "03-11",
            "TRF CRED INTRABANC DE KATIA SEMEDO-75",
            "30,00",
            "-836,39",
        ]);
        assert_eq!(p.periodo.as_ref().map(|(a, b)| (a.as_str(), b.as_str())), Some(("2026-10-31", "2026-11-30")));
        assert_eq!(p.saldo_inicial, Some(65820));
        assert_eq!(p.rows.len(), 3);
        let r0 = &p.rows[0];
        assert_eq!(r0.data, "2026-11-02");
        assert_eq!(r0.montante, -540);
        assert_eq!(r0.saldo, Some(65280));
        let r2 = &p.rows[2];
        assert_eq!(r2.montante, 3000);
        assert_eq!(r2.saldo, Some(-83639));
        // the summary's numbers (1.569,22 / -471,82 / -161,73 /
        // -633,55) produced NO rows
    }

    // the "Extrato do Cartao" (the user's real layout): the date +
    // the description on the same line, the amount, no balance
    #[test]
    fn the_card_layout() {
        let p = one(&[
            "CARTAO DE CREDITO SANTANDER",
            "Extrato n 1",
            "Limite de Credito",
            "2.000,00",
            "Saldo em Divida",
            "300,86",
            "Data Extrato",
            "16/11/2026",
            "Perodo Extrato",
            "26/10/2026 - 16/11/2026",
            "Data Limite Pag.",
            "05/12/2026",
            "DETALHE DE MOVIMENTOS",
            "16-11",
            "Saldo Anterior",
            "0,00",
            "*Movimentos de Cartao* 5415 **** **** 5107",
            "26/10",
            "26/10 COMPRA TPA*5107 ELECTRO APARATOS LDA 2800 ALMADA",
            "7,23",
            "28/10",
            "28/10 COMPRA TPA*5107 CONTINENTE SEIXAL SEIXAL",
            "5,38",
            "31/10",
            "31/10 COMPRA TPA*5107 MCDONALD'S ALM.FORUM 2784-510 SOBR",
            "8,20",
        ]);
        assert_eq!(p.rows.len(), 3);
        let r0 = &p.rows[0];
        assert_eq!(r0.data, "2026-10-26");
        assert_eq!(r0.descricao, "COMPRA TPA*5107 ELECTRO APARATOS LDA 2800 ALMADA");
        assert_eq!(r0.montante, 723);
        assert_eq!(r0.saldo, None);
        let r2 = &p.rows[2];
        assert_eq!(r2.data, "2026-10-31");
        assert_eq!(r2.montante, 820);
        // the "16-11" + "Saldo Anterior" false start produced no row
        // (the year came from the document: 2026)
    }

    #[test]
    fn the_money_forms() {
        assert_eq!(money_cents("1.569,22"), Some(156922));
        assert_eq!(money_cents("-2,96 EUR"), Some(-296));
        assert_eq!(money_cents("658.20"), Some(65820));
        assert_eq!(money_cents("1.569"), Some(156900));
        assert_eq!(money_cents("300,86"), Some(30086));
        assert_eq!(money_cents("25"), Some(2500));
        assert_eq!(money_cents("0,00"), Some(0));
        assert_eq!(money_cents("-633,55"), Some(-63355));
        // not amounts
        assert_eq!(money_cents("EUR"), None);
        assert_eq!(money_cents("8651459 Dep.Notas Cova da Piedade"), None);
        assert_eq!(money_cents(""), None);
    }
}
