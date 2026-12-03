/// Fase 4 (plano RAG): loop de aprendizagem — feedback do user, error
/// log e injeccao deterministica de erros recentes antes de cada
/// resposta.
///
/// - 4.1: o feedback e o artefacto primario (no no grafo, idempotente
///   por ask); o error log e o golden automatico sao hooks fail-soft
///   (a sua falha nunca quebra o feedback primario)
/// - 4.2: "## REGRAS DE TRABALHO" + "## ERROS RECENTES - NAO REPETIR"
///   (os 5 erros mais recentes, seleccao por token-match score >= 6,
///   cada um <= 240 chars) — a injecao e deterministica e so cresce
///   com rejeicoes reais: com o log vazio o prompt fica identico
/// - 4.3: rejeicao/edicao com correcao vira amostra golden
///   (proibidas da resposta errada, esperadas da correcao do user);
///   o conjunto cresce com o uso (decisao do user, ronda 31)
///
/// Invariavel de segredos: o ask log guarda a resposta COM O TOKEN
/// (nunca o valor) — o mesmo contrato do RAW.
use crate::evals::Sample;
use crate::text::{norm_pt, tokenize};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// 4.2: score de match (rule_match): soma dos comprimentos dos tokens
/// da pergunta (>=4 chars, sem stopwords) que aparecem no texto. Uma
/// palavra de dominio solida (>=6) e suficiente; as palavras comuns
/// ficam de fora.
pub const MATCH_MIN: u32 = 6;
/// 4.2: quantos erros recentes entram na seleccao
pub const ERRORS_RECENT: usize = 5;
/// 4.2: teto de chars por linha de erro no prompt
pub const ERROR_LINE_MAX: usize = 240;
/// rotacao do ask log (o feedback so precisa dos asks recentes)
pub const ASK_KEEP: usize = 2000;
/// rotacao do error log
pub const ERROR_KEEP: usize = 500;

// ----- 4.1: ask log (pergunta + resposta de cada ask real) -----

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct AskRecord {
    pub id: String,
    pub ts: i64,
    // alias: ask_log.jsonl de builds antigas usa o nome pt
    #[serde(alias = "pergunta")]
    pub question: String,
    /// resposta COM O TOKEN [[SEGREDO:cID]] (nunca o valor)
    #[serde(alias = "resposta")]
    pub answer: String,
    pub status: String,
    pub claim_ids: Vec<String>,
}

pub struct AskLog {
    path: std::path::PathBuf,
}

impl AskLog {
    pub fn open(path: std::path::PathBuf) -> Self {
        Self { path }
    }

    pub fn append(&self, r: &AskRecord) -> std::io::Result<()> {
        jsonl_push(&self.path, &serde_json::to_string(r)?, ASK_KEEP)
    }

    /// o registo por id (o mais recente primeiro; o log e rotacionado,
    /// por isso um ask antigo pode simplesmente ja nao estar aqui)
    pub fn lookup(&self, id: &str) -> Option<AskRecord> {
        let text = std::fs::read_to_string(&self.path).ok()?;
        for line in text.lines().rev() {
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(r) = serde_json::from_str::<AskRecord>(line) {
                if r.id == id {
                    return Some(r);
                }
            }
        }
        None
    }
}

// ----- 4.1: error log (rejeicao com correcao = erro registado) -----

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ErrorEntry {
    /// = ask_id: chave idempotente (um ask nunca loga duas vezes)
    pub key: String,
    pub ts: i64,
    // alias: error log de builds antigas usa o nome pt
    #[serde(alias = "pergunta")]
    pub question: String,
    /// as palavras do user (motivo da rejeicao ou texto da edicao) —
    /// e o que entra no prompt; a resposta errada NUNCA e citada
    /// (o 8B pode parafrasea-la e o termo proibido voltaria)
    #[serde(alias = "correcao")]
    pub correction: String,
}

pub struct ErrorLog {
    path: std::path::PathBuf,
}

impl ErrorLog {
    pub fn open(path: std::path::PathBuf) -> Self {
        Self { path }
    }

    /// append idempotente por key. Devolve false se ja existia
    /// (o hook nunca duplica; fail-soft: erro de disco nao quebra o
    /// feedback primario, quem chama trata o Result).
    pub fn append(&self, e: &ErrorEntry) -> std::io::Result<bool> {
        if self.has_key(&e.key) {
            return Ok(false);
        }
        jsonl_push(&self.path, &serde_json::to_string(e)?, ERROR_KEEP)?;
        Ok(true)
    }

    /// os `limit` mais recentes primeiro (a seleccao do 4.2 parte dos
    /// ultimos 5 e depois filtra por token-match)
    pub fn recent(&self, limit: usize) -> Vec<ErrorEntry> {
        let Ok(text) = std::fs::read_to_string(&self.path) else {
            return Vec::new();
        };
        let mut out: Vec<ErrorEntry> = Vec::new();
        for line in text.lines().rev() {
            if out.len() >= limit {
                break;
            }
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(e) = serde_json::from_str::<ErrorEntry>(line) {
                out.push(e);
            }
        }
        out
    }

    fn has_key(&self, key: &str) -> bool {
        let Ok(text) = std::fs::read_to_string(&self.path) else {
            return false;
        };
        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(e) = serde_json::from_str::<ErrorEntry>(line) {
                if e.key == key {
                    return true;
                }
            }
        }
        false
    }
}

/// append a uma jsonl com rotacao (mantem os KEEP mais recentes) e
/// escrita atomica (tmp + rename, como o raw.rs).
fn jsonl_push(path: &Path, line: &str, keep: usize) -> std::io::Result<()> {
    let mut lines: Vec<String> = Vec::new();
    if path.exists() {
        if let Ok(t) = std::fs::read_to_string(path) {
            lines = t.lines()
                .filter(|l| !l.trim().is_empty())
                .map(|s| s.to_string())
                .collect();
        }
    }
    lines.push(line.to_string());
    let drop = lines.len().saturating_sub(keep);
    if drop > 0 {
        lines.drain(..drop);
    }
    let mut out = String::new();
    for l in &lines {
        out.push_str(l);
        out.push('\n');
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let tmp = path.with_extension("jsonl.tmp");
    std::fs::write(&tmp, &out)?;
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(path);
        std::fs::rename(&tmp, path)?;
    }
    Ok(())
}

// ----- 4.2: a injecao deterministica -----

/// 4.2: bloco de regras de trabalho + erros recentes para o prompt.
/// `rules`: os gates ativos (texto); `errors`: ja ordenados do mais
/// recente ao mais antigo (recent(ERRORS_RECENT)). Devolve "" quando
/// nao ha nada para injetar — o prompt fica identico ao sem o bloco.
pub fn working_block(question: &str, rules: &[String], errors: &[ErrorEntry]) -> String {
    let mut out = String::new();
    if !rules.is_empty() {
        out.push_str(
            "## REGRAS DE TRABALHO (gates de comportamento, nivel 2 — \
aprendidos pelo bebe; segue-os como absolutos):\n",
        );
        for r in rules {
            out.push_str("- ");
            out.push_str(r);
            out.push('\n');
        }
    }
    // so os erros que batem com a pergunta (token-match >= 6): injetar
    // um erro de outro tema e ruido, nao correcao
    let mut matched: Vec<&ErrorEntry> = Vec::new();
    for e in errors {
        if match_score(question, &e.question) >= MATCH_MIN
            || match_score(question, &e.correction) >= MATCH_MIN
        {
            matched.push(e);
        }
    }
    if !matched.is_empty() {
        out.push_str(
            "## ERROS RECENTES - NAO REPETIR (respostas rejeitadas pelo \
user; a correcao do user manda):\n",
        );
        for e in matched {
            let line = format!(
                "- Pergunta anterior: \"{}\". A tua resposta foi \
REJEITADA. Correcao do user: \"{}\". Responde de acordo com a correcao.",
                e.question, e.correction
            );
            let truncated: String = line.chars().take(ERROR_LINE_MAX).collect();
            out.push_str(&truncated);
            out.push('\n');
        }
    }
    out
}

pub fn match_score(query: &str, hay: &str) -> u32 {
    let h = norm_pt(hay);
    let mut s = 0u32;
    for t in tokenize(query) {
        if t.len() >= 4 && h.contains(t.as_str()) {
            s += t.len() as u32;
        }
    }
    s
}

// ----- 4.3: erro -> amostra golden automatica -----

/// retirar spans [[...]] (tokens de segredo): um token nao e facto e
/// nunca vira termo proibido.
pub fn strip_tokens(t: &str) -> String {
    let mut out = String::with_capacity(t.len());
    let mut chars = t.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '[' && chars.peek() == Some(&'[') {
            chars.next();
            while let Some(x) = chars.next() {
                if x == ']' && chars.peek() == Some(&']') {
                    chars.next();
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// spans de numero no texto (ex.: "13,99", "2025"): as unidades mais
/// distintivas do facto. O tokenize quebrava-os em pedacos ("13",
/// "99") que perdem o sentido — o eval compara por substring, por
/// isso o span inteiro e o termo certo.
pub fn number_spans(text: &str) -> Vec<String> {
    let n = norm_pt(text);
    let chars: Vec<char> = n.chars().collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            let start = i;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || chars[i] == ',' || chars[i] == '.')
            {
                i += 1;
            }
            let span: String = chars[start..i].iter().collect();
            let sp = span.trim_end_matches(['.', ',']);
            if sp.len() >= 3
                && sp.chars().any(|c| c.is_ascii_digit())
                && !out.iter().any(|x| x == sp)
            {
                out.push(sp.to_string());
            }
        } else {
            i += 1;
        }
    }
    out
}

/// termos de conteudo: spans de numero primeiro (os mais distintivos)
/// + tokens unicos (>=3 chars) mais comprimos primeiro (o mais
/// especifico), ordem original em empate.
pub fn key_terms(text: &str, cap: usize) -> Vec<String> {
    let out: Vec<String> = number_spans(text);
    let toks = tokenize(text);
    let mut words: Vec<&String> = Vec::new();
    for t in &toks {
        if t.len() >= 3 && !out.iter().any(|x| x == t) {
            words.push(t);
        }
    }
    words.sort_by(|a, b| b.len().cmp(&a.len()));
    let mut res: Vec<String> = out;
    for w in words {
        res.push(w.clone());
    }
    res.truncate(cap);
    res
}

/// termos proibidos da resposta errada: os termos de conteudo que NAO
/// sao da propria pergunta (as palavras da pergunta nao sao
/// alucinacao). `answer` ja deve ter os spans de token retirados.
pub fn forbidden_terms(answer: &str, question: &str, cap: usize) -> Vec<String> {
    let qtok: Vec<String> = tokenize(question);
    let qnums = number_spans(question);
    let mut out: Vec<String> = Vec::new();
    for n in number_spans(answer) {
        if !qnums.contains(&n) && !out.contains(&n) {
            out.push(n);
        }
    }
    for t in &tokenize(answer) {
        if t.len() >= 3 && !out.contains(t) && !qtok.contains(t) {
            out.push(t.clone());
        }
    }
    out.truncate(cap);
    out
}

/// 4.3: a rejeicao/edicao vira amostra golden. `correcao` e as
/// palavras do user (texto da edicao ou motivo da rejeicao). Sem
/// correcao nao ha amostra (nada a aprender de uma rejeicao sem
/// direcao).
pub fn golden_sample(record: &AskRecord, correcao: &str) -> Option<Sample> {
    let correcao = correcao.trim();
    if correcao.is_empty() {
        return None;
    }
    let esperadas = key_terms(correcao, 5);
    // a correcao do user e a ground truth: um termo dela nao pode ser
    // "proibido" na resposta certa
    let mut proibidas = forbidden_terms(&strip_tokens(&record.answer), &record.question, 5);
    proibidas.retain(|t| !esperadas.contains(t));
    Some(Sample {
        id: format!("f-{}", record.id),
        question: record.question.clone(),
        expected: esperadas,
        forbidden: proibidas,
        // o user corrigiu para "nao sei" (a resposta certa e abster-se)
        expect_dont_know: norm_pt(correcao).starts_with("nao sei"),
        claim: None,
        secret: None,
    })
}

/// upsert por id em data/golden.json (escrita atomica; o eval le o
/// ficheiro no inicio de cada corrida, sem colisao).
pub fn upsert_golden(path: &Path, s: &Sample) -> std::io::Result<()> {
    let mut samples: Vec<Sample> = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    if let Some(slot) = samples.iter_mut().find(|x| x.id == s.id) {
        *slot = s.clone();
    } else {
        samples.push(s.clone());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let out = serde_json::to_string_pretty(&samples).unwrap_or_else(|_| "[]".to_string());
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, &out)?;
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(path);
        std::fs::rename(&tmp, path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP: AtomicU64 = AtomicU64::new(0);

    fn tmp_dir(tag: &str) -> std::path::PathBuf {
        let n = TMP.fetch_add(1, Ordering::SeqCst);
        let d = std::env::temp_dir().join(format!("nous-fb-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&d).ok();
        d
    }

    fn record() -> AskRecord {
        AskRecord {
            id: "r42".to_string(),
            ts: 1000,
            question: "Qual e o custo mensal da Netflix?".to_string(),
            answer: "O custo mensal e 13,99 EUR desde 2025.".to_string(),
            status: "ok".to_string(),
            claim_ids: vec!["c41".to_string()],
        }
    }

    #[test]
    fn match_score_palavra_solidas_passa() {
        assert!(match_score("Qual e o custo mensal da Netflix?", "custo netflix") >= MATCH_MIN);
        // so palavras curtas/comuns: nao chega
        assert!(match_score("Ola tudo bem?", "custo netflix mensal") < MATCH_MIN);
    }

    #[test]
    fn key_terms_numero_e_comprimos_com_cap() {
        let t = key_terms("o preco novo da netflix e 15,99 euros desde fevereiro", 3);
        // o span de numero (o facto) e o primeiro; depois o mais
        // comprimo
        assert_eq!(t[0], "15,99");
        assert_eq!(t[1], "fevereiro");
        assert!(t.contains(&"netflix".to_string()));
        assert_eq!(t.len(), 3);
    }

    #[test]
    fn number_spans_intactos_e_sem_pontuacao_final() {
        let s = number_spans("custo 13,99 EUR desde 2025. ate 5");
        assert_eq!(s, vec!["13,99".to_string(), "2025".to_string()]);
    }

    #[test]
    fn strip_tokens_retira_o_segredo() {
        let s = strip_tokens("A password e [[SEGREDO:c61]] e o resto fica.");
        assert!(!s.contains("SEGREDO"));
        assert!(s.contains("password"));
    }

    #[test]
    fn golden_sample_proibidas_e_esperadas() {
        let r = record();
        let s = golden_sample(&r, "o custo e 15,99 EUR desde janeiro").unwrap();
        assert_eq!(s.id, "f-r42");
        // os factos da correcao (o numero e a data) entram nas esperadas
        assert!(s.expected.iter().any(|t| t == "15,99"));
        assert!(s.expected.iter().any(|t| t == "janeiro"));
        // os factos da resposta errada (o numero antigo e a data
        // antiga) entram nas proibidas
        assert!(s.forbidden.iter().any(|t| t == "13,99"));
        assert!(s.forbidden.iter().any(|t| t == "2025"));
        // a correcao e a ground truth: nenhum termo dela e proibido
        assert!(s
            .forbidden
            .iter()
            .all(|t| !s.expected.contains(t)));
        assert!(!s.expect_dont_know);
        // sem correcao nao ha amostra
        assert!(golden_sample(&r, "  ").is_none());
    }

    #[test]
    fn golden_sample_nao_sei() {
        let r = record();
        let s = golden_sample(&r, "nao sei, isso nao e da tua memoria").unwrap();
        assert!(s.expect_dont_know);
    }

    #[test]
    fn upsert_golden_idempotente() {
        let d = tmp_dir("up");
        let p = d.join("golden.json");
        std::fs::write(&p, "[{\"id\":\"g-x\",\"pergunta\":\"q\"}]").unwrap();
        let s = golden_sample(&record(), "o custo e 15,99").unwrap();
        upsert_golden(&p, &s).unwrap();
        upsert_golden(&p, &s).unwrap();
        let v: Vec<Sample> = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(v.len(), 2, "1 original + 1 nova (o upsert nao duplica)");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn ask_log_append_lookup_rotacao() {
        let d = tmp_dir("ask");
        let log = AskLog::open(d.join("ask_log.jsonl"));
        for i in 0..(ASK_KEEP + 5) {
            let mut r = record();
            r.id = format!("r{i}");
            log.append(&r).unwrap();
        }
        assert!(log.lookup(&format!("r{}", ASK_KEEP + 4)).is_some());
        assert!(log.lookup("r0").is_none(), "rotacionado fora");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn error_log_idempotente_e_recente() {
        let d = tmp_dir("err");
        let log = ErrorLog::open(d.join("error_log.jsonl"));
        let e1 = ErrorEntry { key: "r1".into(), ts: 1, question: "p1".into(), correction: "c1".into() };
        let e2 = ErrorEntry { key: "r2".into(), ts: 2, question: "p2".into(), correction: "c2".into() };
        assert!(log.append(&e1).unwrap());
        assert!(!log.append(&e1).unwrap(), "o mesmo ask nao loga duas vezes");
        assert!(log.append(&e2).unwrap());
        let rec = log.recent(5);
        assert_eq!(rec.len(), 2);
        assert_eq!(rec[0].key, "r2", "mais recente primeiro");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn working_block_vazio_sem_erros() {
        let b = working_block("qual e o custo da netflix?", &["responde curto".to_string()], &[]);
        assert!(b.contains("## REGRAS DE TRABALHO"));
        assert!(!b.contains("ERROS RECENTES"), "sem erros nao ha seccao de erros");
        assert_eq!(working_block("q", &[], &[]), "", "nada = prompt identico");
    }

    #[test]
    fn working_block_somente_erros_que_batem() {
        let errs = vec![
            ErrorEntry { key: "r1".into(), ts: 1, question: "qual e o custo da netflix".into(), correction: "15,99".into() },
            ErrorEntry { key: "r2".into(), ts: 2, question: "quem e o fundadod da microsoft".into(), correction: "bill".into() },
        ];
        let b = working_block("Qual e o custo da Netflix?", &[], &errs);
        assert!(b.contains("ERROS RECENTES"));
        assert!(b.contains("netflix"), "o erro que bate entra");
        assert!(!b.contains("microsoft"), "o erro de outro tema nao entra");
    }
}
