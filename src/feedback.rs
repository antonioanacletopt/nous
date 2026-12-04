/// Phase 4 (RAG plan): learning loop — user feedback, error
/// log and deterministic injection of recent errors before each
/// response.
///
/// - 4.1: feedback is the primary artifact (node in the graph, idempotent
///   per ask); the error log and the automatic golden are fail-soft
///   hooks (their failure never breaks the primary feedback)
/// - 4.2: "## REGRAS DE TRABALHO" + "## ERROS RECENTES - NAO REPETIR"
///   (the 5 most recent errors, selection by token-match score >= 6,
///   each <= 240 chars) — the injection is deterministic and only grows
///   with real rejections: with an empty log the prompt stays identical
/// - 4.3: rejection/edit with correction becomes a golden sample
///   (forbidden from the wrong answer, expected from the user's correction);
///   the set grows with use (user decision, round 31)
///
/// Secret invariant: the ask log stores the answer WITH THE TOKEN
/// (never the value) — the same contract as RAW.
use crate::evals::Sample;
use crate::text::{norm_pt, tokenize};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// 4.2: match score (rule_match): sum of the lengths of the question
/// tokens (>=4 chars, no stopwords) that appear in the text. One
/// solid domain word (>=6) is enough; common words stay out.
pub const MATCH_MIN: u32 = 6;
/// 4.2: how many recent errors enter the selection
pub const ERRORS_RECENT: usize = 5;
/// 4.2: char cap per error line in the prompt
pub const ERROR_LINE_MAX: usize = 240;
/// ask log rotation (feedback only needs the recent asks)
pub const ASK_KEEP: usize = 2000;
/// error log rotation
pub const ERROR_KEEP: usize = 500;

// ----- 4.1: ask log (question + answer of each real ask) -----

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct AskRecord {
    pub id: String,
    pub ts: i64,
    // alias: ask_log.jsonl from old builds uses the pt name
    #[serde(alias = "pergunta")]
    pub question: String,
    /// answer WITH THE TOKEN [[SEGREDO:cID]] (never the value)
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

    /// the record by id (most recent first; the log is rotated,
    /// so an old ask may simply no longer be here)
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

// ----- 4.1: error log (rejection with correction = error recorded) -----

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ErrorEntry {
    /// = ask_id: idempotent key (an ask never logs twice)
    pub key: String,
    pub ts: i64,
    // alias: error log from old builds uses the pt name
    #[serde(alias = "pergunta")]
    pub question: String,
    /// the user's words (rejection reason or edit text) —
    /// this is what enters the prompt; the wrong answer is NEVER cited
    /// (the 8B could paraphrase it and the forbidden term would come back)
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

    /// idempotent append by key. Returns false if it already existed
    /// (the hook never duplicates; fail-soft: a disk error does not break
    /// the primary feedback, the caller handles the Result).
    pub fn append(&self, e: &ErrorEntry) -> std::io::Result<bool> {
        if self.has_key(&e.key) {
            return Ok(false);
        }
        jsonl_push(&self.path, &serde_json::to_string(e)?, ERROR_KEEP)?;
        Ok(true)
    }

    /// the most recent `limit` first (4.2's selection starts from
    /// the last 5 and then filters by token-match)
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

/// append to a jsonl with rotation (keeps the most recent KEEP) and
/// atomic write (tmp + rename, like raw.rs).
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

// ----- 4.2: the deterministic injection -----

/// 4.2: working rules block + recent errors for the prompt.
/// `rules`: the active gates (text); `errors`: already ordered from
/// most recent to oldest (recent(ERRORS_RECENT)). Returns "" when
/// there is nothing to inject — the prompt stays identical to without the block.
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
    // only the errors that match the question (token-match >= 6): injecting
    // an error from another topic is noise, not correction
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

// ----- 4.3: error -> automatic golden sample -----

/// strip [[...]] spans (secret tokens): a token is not a fact and
/// never becomes a forbidden term.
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

/// number spans in the text (e.g. "13,99", "2025"): the most
/// distinctive units of the fact. Tokenize was breaking them into
/// pieces ("13", "99") that lose the meaning — the eval compares by
/// substring, so the whole span is the right term.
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

/// content terms: number spans first (the most distinctive)
/// + unique tokens (>=3 chars) longest first (the most
/// specific), original order on ties.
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

/// forbidden terms of the wrong answer: the content terms that are NOT
/// from the question itself (the question's words are not
/// hallucination). `answer` should already have the token spans stripped.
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

/// 4.3: rejection/edit becomes a golden sample. `correction` is the
/// user's words (edit text or rejection reason). Without a correction
/// there is no sample (nothing to learn from a rejection without
/// direction).
pub fn golden_sample(record: &AskRecord, correction: &str) -> Option<Sample> {
    let correction = correction.trim();
    if correction.is_empty() {
        return None;
    }
    let expected = key_terms(correction, 5);
    // the user's correction is the ground truth: one of its terms cannot be
    // "forbidden" in the right answer
    let mut forbidden = forbidden_terms(&strip_tokens(&record.answer), &record.question, 5);
    forbidden.retain(|t| !expected.contains(t));
    Some(Sample {
        id: format!("f-{}", record.id),
        question: record.question.clone(),
        expected: expected,
        forbidden: forbidden,
        // the user corrected to "nao sei" (the right answer is to abstain)
        expect_dont_know: norm_pt(correction).starts_with("nao sei"),
        claim: None,
        secret: None,
    })
}

/// upsert by id in data/golden.json (atomic write; the eval reads the
/// file at the start of each run, no collision).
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
    fn match_score_solid_words_passes() {
        assert!(match_score("Qual e o custo mensal da Netflix?", "custo netflix") >= MATCH_MIN);
        // only short/common words: not enough
        assert!(match_score("Ola tudo bem?", "custo netflix mensal") < MATCH_MIN);
    }

    #[test]
    fn key_terms_numbers_and_longest_with_cap() {
        let t = key_terms("o preco novo da netflix e 15,99 euros desde fevereiro", 3);
        // the number span (the fact) is first; then the longest
        assert_eq!(t[0], "15,99");
        assert_eq!(t[1], "fevereiro");
        assert!(t.contains(&"netflix".to_string()));
        assert_eq!(t.len(), 3);
    }

    #[test]
    fn number_spans_intact_and_no_trailing_punctuation() {
        let s = number_spans("custo 13,99 EUR desde 2025. ate 5");
        assert_eq!(s, vec!["13,99".to_string(), "2025".to_string()]);
    }

    #[test]
    fn strip_tokens_removes_the_secret() {
        let s = strip_tokens("A password e [[SEGREDO:c61]] e o resto fica.");
        assert!(!s.contains("SEGREDO"));
        assert!(s.contains("password"));
    }

    #[test]
    fn golden_sample_forbidden_and_expected() {
        let r = record();
        let s = golden_sample(&r, "o custo e 15,99 EUR desde janeiro").unwrap();
        assert_eq!(s.id, "f-r42");
        // the correction's facts (the number and the date) enter the expected
        assert!(s.expected.iter().any(|t| t == "15,99"));
        assert!(s.expected.iter().any(|t| t == "janeiro"));
        // the wrong answer's facts (the old number and the old date)
        // enter the forbidden
        assert!(s.forbidden.iter().any(|t| t == "13,99"));
        assert!(s.forbidden.iter().any(|t| t == "2025"));
        // the correction is the ground truth: none of its terms is forbidden
        assert!(s
            .forbidden
            .iter()
            .all(|t| !s.expected.contains(t)));
        assert!(!s.expect_dont_know);
        // without correction there is no sample
        assert!(golden_sample(&r, "  ").is_none());
    }

    #[test]
    fn golden_sample_dont_know() {
        let r = record();
        let s = golden_sample(&r, "nao sei, isso nao e da tua memoria").unwrap();
        assert!(s.expect_dont_know);
    }

    #[test]
    fn upsert_golden_idempotent() {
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
    fn ask_log_append_lookup_rotation() {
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
    fn error_log_idempotent_and_recent() {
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
    fn working_block_empty_without_errors() {
        let b = working_block("qual e o custo da netflix?", &["responde curto".to_string()], &[]);
        assert!(b.contains("## REGRAS DE TRABALHO"));
        assert!(!b.contains("ERROS RECENTES"), "sem erros nao ha seccao de erros");
        assert_eq!(working_block("q", &[], &[]), "", "nada = prompt identico");
    }

    #[test]
    fn working_block_only_matching_errors() {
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
