/// 3.3 (plano RAG): "never-lose" deterministico — classes de padrao
/// com cotas correm sobre o RAW e JUNTAM-SE a extracao do 8B. Os
/// modelos pequenos parafraseiam prosa e perdem exatamente o que
/// importa: numeros, datas, decisoes, constrangimentos, caminhos.
/// O 8B parafraseia prosa; nunca e dono dos numeros.
///
/// Invariavel de seguranca: o texto que entra aqui ja passou por
/// secrets.redact (quem chama garante) — e as frases com token
/// [[SEGREDO:cID]] sao ignoradas (referencia, nao facto).
use crate::sleep::Extracted;
use crate::text::norm_pt;
use serde_json::json;

/// Cota por classe (um user pode despejar uma lista de precos; o
/// resto e ruido) e teto total por entrada.
const MAX_PER_CLASS: usize = 5;
const MAX_TOTAL: usize = 12;

const UNITS: &[&str] = &[
    "eur", "euros", "gb", "tb", "mb", "kg", "km", "min", "minutos",
    "horas", "hora", "dias", "dia", "meses", "mes", "anos", "ano",
    "%", "l", "litros", "litro",
];
const DECISION_TRIGGERS: &[&str] = &[
    "decidi", "decidimos", "decisao", "optei", "optamos", "escolhi",
    "escolhemos", "acordamos", "fica definido", "acordado",
];
const CONSTRAINT_TRIGGERS: &[&str] = &[
    "nao pode", "nao podem", "tem de", "temos de", "precisa de",
    "precisamos de", "obrigatorio", "obrigatoriamente", "limite",
    "maximo", "minimo", "nunca",
];
const ACCOUNT_TRIGGERS: &[&str] = &[
    "conta de", "conta da", "conta do", "email", "mail",
];

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Frases (pontos finais; min 8 chars; espacos colapsados).
fn sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in text.chars() {
        cur.push(c);
        if matches!(c, '.' | '!' | '?') {
            let s = collapse(&cur);
            if s.len() >= 8 {
                out.push(s);
            }
            cur.clear();
        }
    }
    let s = collapse(&cur);
    if s.len() >= 8 {
        out.push(s);
    }
    out
}

fn strip_end(t: &str) -> String {
    t.trim_end_matches(|c: char| !c.is_ascii_alphanumeric() && c != ',' && c != '.' && c != '%')
        .to_string()
}

/// "13,99" / "15.99" / "32" / "8" — o numero no inicio do token
/// (parando antes de letras: "32GB" devolve "32").
fn leading_number(tok: &str) -> Option<String> {
    let mut out = String::new();
    let mut sep = false;
    for c in tok.chars() {
        if c.is_ascii_digit() {
            out.push(c);
        } else if (c == ',' || c == '.') && !out.is_empty() && !sep {
            out.push(c);
            sep = true;
        } else {
            break;
        }
    }
    if !out.is_empty() && out != "," && out != "." {
        Some(out)
    } else {
        None
    }
}

/// numero + unidade: "13,99 EUR", "32GB" (fundo), "12%".
fn number_unit_match(sent: &str) -> Option<(String, String)> {
    let toks: Vec<&str> = sent.split_whitespace().collect();
    for (i, tok) in toks.iter().enumerate() {
        let Some(num) = leading_number(tok) else {
            continue;
        };
        // unidade no mesmo token ("32GB")
        let rest: String = tok.chars().skip(num.chars().count()).collect();
        let restn = norm_pt(&strip_end(&rest));
        if UNITS.contains(&restn.as_str()) {
            return Some((num, restn.to_uppercase()));
        }
        // unidade no token seguinte ("13,99 EUR")
        if i + 1 < toks.len() {
            let nextn = norm_pt(&strip_end(toks[i + 1]));
            if UNITS.contains(&nextn.as_str()) {
                return Some((num, nextn.to_uppercase()));
            }
        }
    }
    None
}

/// Data completa (YYYY-MM-DD) ou so o ano (19xx/20xx) na frase.
fn find_date(n: &str) -> Option<String> {
    let b = n.as_bytes();
    let mut i = 0;
    while i + 4 <= b.len() {
        let four_digits = (0..4).all(|k| b[i + k].is_ascii_digit());
        if four_digits {
            let y: i32 = match n[i..i + 4].parse() {
                Ok(y) => y,
                Err(_) => {
                    i += 1;
                    continue;
                }
            };
            if (1900..=2100).contains(&y) {
                // YYYY-MM-DD?
                if i + 10 <= b.len() && b[i + 4] == b'-' && b[i + 7] == b'-' {
                    let m: i32 = n[i + 5..i + 7].parse().ok().unwrap_or(0);
                    let d: i32 = n[i + 8..i + 10].parse().ok().unwrap_or(0);
                    if (1..=12).contains(&m) && (1..=31).contains(&d) {
                        return Some(n[i..i + 10].to_string());
                    }
                }
                return Some(format!("{y:04}-01-01"));
            }
            i += 4;
            continue;
        }
        i += 1;
    }
    None
}

fn is_account(n: &str) -> bool {
    n.contains('@') || ACCOUNT_TRIGGERS.iter().any(|t| n.contains(t))
}

fn has_path(n: &str) -> bool {
    n.contains("://") || n.contains('\\') || n.contains("~/") || n.contains("/home/")
}

/// Extrair as classes com cota. `text` ja redactado (segredos viram
/// tokens; frases com token sao ignoradas).
pub fn extract(text: &str) -> Vec<Extracted> {
    let mut out: Vec<Extracted> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for sent in sentences(text) {
        if sent.contains("[[SEGREDO:") {
            continue;
        }
        // uma pergunta nao e um facto (o 8B parafraseia prosa; o
        // never-lose so trata de declarativos com sinal concreto)
        if sent.trim_end().ends_with('?') {
            continue;
        }
        let n = norm_pt(&sent);
        // prioridade: numeros+unidades > datas > decisoes >
        // constrangimentos > caminhos/contas
        let item = if let Some((num, unit)) = number_unit_match(&sent) {
            Some(Extracted {
                text: sent.clone(),
                kind: "fact".to_string(),
                domain: "geral".to_string(),
                sensitivity: "personal".to_string(),
                attributes: json!({"valor": num, "unidade": unit}),
                event_time: None,
                secret_value: None,
            })
        } else if let Some(d) = find_date(&n) {
            let deadline = n.contains("ate ")
                || n.contains("prazo")
                || n.contains("deadline")
                || n.contains("vence");
            Some(Extracted {
                text: sent.clone(),
                kind: if deadline { "deadline" } else { "fact" }.to_string(),
                domain: "geral".to_string(),
                sensitivity: "personal".to_string(),
                attributes: json!({"data": d.clone()}),
                event_time: Some(d),
                secret_value: None,
            })
        } else if DECISION_TRIGGERS.iter().any(|t| n.contains(t))
            || format!(" {n} ").contains(" vou ")
            || format!(" {n} ").contains(" vamos ")
        {
            Some(Extracted {
                text: sent.clone(),
                kind: "decision".to_string(),
                domain: "geral".to_string(),
                sensitivity: "personal".to_string(),
                attributes: json!({}),
                event_time: None,
                secret_value: None,
            })
        } else if CONSTRAINT_TRIGGERS.iter().any(|t| n.contains(t)) {
            Some(Extracted {
                text: sent.clone(),
                kind: "fact".to_string(),
                domain: "geral".to_string(),
                sensitivity: "personal".to_string(),
                attributes: json!({"tipo": "constrangimento"}),
                event_time: None,
                secret_value: None,
            })
        } else if is_account(&n) || has_path(&n) {
            Some(Extracted {
                text: sent.clone(),
                kind: if has_path(&n) { "fact" } else { "account" }.to_string(),
                domain: "geral".to_string(),
                sensitivity: "personal".to_string(),
                attributes: json!({}),
                event_time: None,
                secret_value: None,
            })
        } else {
            None
        };
        if let Some(e) = item {
            if seen.insert(norm_pt(&e.text)) && out.len() < MAX_TOTAL {
                let count = out.iter().filter(|x| x.kind == e.kind).count();
                if count < MAX_PER_CLASS {
                    out.push(e);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apanha_numero_com_unidade() {
        let v = extract("O custo mensal da Netflix passou a ser 13,99 EUR desde janeiro.");
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].kind, "fact");
        assert_eq!(v[0].attributes["valor"], "13,99");
        assert_eq!(v[0].attributes["unidade"], "EUR");
    }

    #[test]
    fn apanha_numero_fundo_com_unidade() {
        let v = extract("O PC tem 32GB de RAM e uma GPU de 8GB para o trabalho.");
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].attributes["valor"], "32");
        assert_eq!(v[0].attributes["unidade"], "GB");
    }

    #[test]
    fn apanha_data_e_prazo() {
        let v = extract("O contrato fica ate 2027-03-01, depois renova.");
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].kind, "deadline");
        assert_eq!(v[0].event_time.as_deref(), Some("2027-03-01"));
    }

    #[test]
    fn apanha_ano_solto() {
        let v = extract("A fabricacao do produto comeca apenas em 2027, segundo o anuncio.");
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].event_time.as_deref(), Some("2027-01-01"));
        assert_eq!(v[0].kind, "fact");
    }

    #[test]
    fn apanha_decisao() {
        let v = extract("Decidi que o projeto vai usar Neo4j para o grafo de memoria.");
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].kind, "decision");
    }

    #[test]
    fn apanha_constrangimento() {
        let v = extract("O kernel nunca pode receber o valor do segredo, so o token.");
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].attributes["tipo"], "constrangimento");
    }

    #[test]
    fn apanha_conta_e_caminho() {
        let v = extract("A conta da Netflix e pessoal. O codigo fica em C:\\Users\\dev\\rag.");
        assert!(v.iter().any(|e| e.kind == "account"));
        assert!(v.iter().any(|e| e.kind == "fact"));
    }

    #[test]
    fn frase_com_token_de_segredo_e_ignorada() {
        let v = extract(
            "A password nova e [[SEGREDO:c61]], como sempre. O custo e 15,99 EUR ao mes.",
        );
        assert_eq!(v.len(), 1);
        assert!(v[0].text.contains("15,99"));
    }

    #[test]
    fn sem_fatos_nao_extrai() {
        let v = extract("Amanha ha reuniao de equipa para falar do roadmap do trimestre.");
        assert!(v.is_empty());
    }

    #[test]
    fn pergunta_com_numero_nao_e_facto() {
        // uma pergunta sim/nao (ou qualquer pergunta) nunca vira claim
        let v = extract("O fabrico do produto Y em Munique foi cancelado?");
        assert!(v.is_empty());
        let v = extract("Qual era o preco da Netflix quando comecei a pagar, em 2025?");
        assert!(v.is_empty());
    }

    #[test]
    fn cota_por_classe() {
        let mut t = String::new();
        for i in 0..10 {
            t.push_str(&format!("O item numero {i} custa 5 EUR no total. "));
        }
        let v = extract(&t);
        assert_eq!(v.len(), MAX_PER_CLASS);
    }
}
