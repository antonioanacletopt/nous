/// Phase 1 (RAG plan): measure accuracy — golden set + zero-LLM eval.
///
/// Each sample: {pergunta, esperadas, proibidas, espera_naosei, claim?,
/// segredo?}. Scoring is deterministic (keywords + calibrated "Nao sei"
/// + recall@K over the claim selection + resolved secret).
///   The set grows with use (phase 4: each user rejection becomes a
///   sample) — the initial seed is generated from the graph and approved by the user.
///
/// Secret invariant: the sample stores ONLY the secret's id
/// (e.g., "c61"); the value is read from the vault HERE, at scoring time —
/// never in golden.json, never in the LLM's context.
use crate::graph::Graph;
use crate::raw::now_ts;
use crate::secrets::SecretStore;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sample {
    pub id: String,
    // alias: golden.json from older builds uses the pt names
    #[serde(alias = "pergunta")]
    pub question: String,
    /// terms the answer MUST contain (pt normalization)
    #[serde(default, alias = "esperadas")]
    pub expected: Vec<String>,
    /// terms the answer must NEVER contain (old/false fact)
    #[serde(default, alias = "proibidas")]
    pub forbidden: Vec<String>,
    /// the answer must be "Nao sei" (question outside the graph)
    #[serde(default, alias = "espera_naosei")]
    pub expect_dont_know: bool,
    /// the claim that must be in the selection (recall@K); optional
    #[serde(default)]
    pub claim: Option<String>,
    /// secret: the value of this claim (from the vault) must appear
    #[serde(default, alias = "segredo")]
    pub secret: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SampleScore {
    pub id: String,
    pub keyword: f64,
    pub hallucination: f64,
    /// 1.0 = correct "Nao sei" behavior (not saying what one does not
    /// know AND not abstaining in excess)
    pub dont_know: f64,
    /// recall@K: the expected claim is among the first K of the selection
    pub recall: f64,
    /// 1.0 = n/a or the secret value appeared in the answer
    pub secret_ok: f64,
    pub overall: f64,
    pub passed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunResult {
    pub ts: i64,
    pub total: usize,
    pub passed: usize,
    pub pass_rate: f64,
    pub avg_overall: f64,
    pub avg_recall: f64,
    pub samples: Vec<SampleScore>,
}

/// Shared pt normalization (text::norm_pt): the accuracy scoring and
/// the relevance scoring (phase 2) must use the SAME normalization,
/// otherwise the numbers don't compare.
pub use crate::text::norm_pt as norm;

/// Scoring of a sample (pure function — testable with zero LLM/DB).
///
/// overall = 0.5*keyword + 0.3*hallucination + 0.2*dont_know
/// (the RAG design: keyword 0.5, fidelity 0.3, remainder 0.2 — here
/// the remainder is calibrated abstention, which in a baby is fidelity).
/// recall and secret_ok are separate hard metrics: a "Nao sei" sample
/// only passes if the baby said "Nao sei"; a secret sample only passes
/// if the value appeared (resolved locally).
pub fn score_sample(
    s: &Sample,
    answer: &str,
    claim_ids: &[String],
    top_k: usize,
    secret_value: Option<&str>,
) -> SampleScore {
    let a = norm(answer);
    let kw = if s.expected.is_empty() {
        1.0
    } else {
        s.expected
            .iter()
            .filter(|k| !k.is_empty() && a.contains(&norm(k)))
            .count() as f64
            / s.expected.len() as f64
    };
    let hall = if s.forbidden.is_empty() {
        1.0
    } else {
        1.0
            - s.forbidden
                .iter()
                .filter(|k| !k.is_empty() && a.contains(&norm(k)))
                .count() as f64
                / s.forbidden.len() as f64
    };
    let is_dont_know = a.starts_with("nao sei");
    let dont_know = if s.expect_dont_know {
        if is_dont_know { 1.0 } else { 0.0 }
    } else if is_dont_know { 0.0 } else { 1.0 };
    let recall = match &s.claim {
        Some(cid) => {
            if claim_ids.iter().take(top_k).any(|c| c == cid) { 1.0 } else { 0.0 }
        }
        None => 1.0,
    };
    let secret_ok = match (&s.secret, secret_value) {
        (Some(id), Some(v)) if !id.is_empty() && !v.is_empty() => {
            if answer.contains(v) { 1.0 } else { 0.0 }
        }
        // the sample declares a secret but the vault has no value
        // (revoked): the baby cannot get it right
        (Some(_), _) => 0.0,
        _ => 1.0,
    };
    let overall = 0.5 * kw + 0.3 * hall + 0.2 * dont_know;
    let passed = overall >= 0.6
        && (!s.expect_dont_know || dont_know == 1.0)
        && (s.secret.is_none() || secret_ok == 1.0);
    SampleScore {
        id: s.id.clone(),
        keyword: round3(kw),
        hallucination: round3(hall),
        dont_know,
        recall,
        secret_ok,
        overall: round3(overall),
        passed,
    }
}

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// Run the set. `answer` returns (response, ok, ids of the claims in
/// the prompt). The eval does NOT capture into RAW (it is not user
/// conversation) and does NOT count in the ask metrics — it is
/// measurement, not interaction.
/// The answer's return (5.40c: the alias breaks the "very complex type")
pub type AnswerResult = (String, bool, Vec<String>);

pub fn run(
    answer: &dyn Fn(&str) -> AnswerResult,
    samples: &[Sample],
    top_k: usize,
    vault: &SecretStore,
) -> RunResult {
    let mut scores = Vec::new();
    for s in samples {
        let secret_value = s
            .secret
            .as_deref()
            .and_then(|id| vault.retrieve(id).ok().flatten());
        let (resp, _ok, ids) = answer(&s.question);
        scores.push(score_sample(s, &resp, &ids, top_k, secret_value.as_deref()));
    }
    let total = samples.len();
    let passed = scores.iter().filter(|s| s.passed).count();
    let avg = if total > 0 {
        scores.iter().map(|s| s.overall).sum::<f64>() / total as f64
    } else {
        0.0
    };
    let avg_recall = if total > 0 {
        scores.iter().map(|s| s.recall).sum::<f64>() / total as f64
    } else {
        0.0
    };
    RunResult {
        ts: now_ts(),
        total,
        passed,
        pass_rate: if total > 0 { passed as f64 / total as f64 } else { 0.0 },
        avg_overall: round3(avg),
        avg_recall: round3(avg_recall),
        samples: scores,
    }
}

/// Golden set: data/golden.json (array of samples). Missing or invalid
/// file = empty set (the eval warns, doesn't break).
pub fn load_golden(path: &Path) -> Vec<Sample> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<Vec<Sample>>(&t).ok())
        .unwrap_or_default()
}

/// Store the run in the graph (better than the RAG, which stores in
/// memory): "accuracy over time" becomes a query. Keeps the 20 most
/// recent.
pub fn store(g: &Graph, r: &RunResult) -> Result<()> {
    g.store_eval_run(
        r.ts,
        r.passed as i64,
        r.total as i64,
        r.pass_rate,
        r.avg_overall,
        &serde_json::to_string(r)?,
    )
}

// ----- tests (RAG posture: fixed math + false positives) -----

#[cfg(test)]
mod tests {
    use super::*;

    fn s(id: &str, p: &str) -> Sample {
        Sample {
            id: id.into(),
            question: p.into(),
            expected: vec![],
            forbidden: vec![],
            expect_dont_know: false,
            claim: None,
            secret: None,
        }
    }

    #[test]
    fn norm_pt() {
        assert_eq!(norm("Trabalha na ACME?"), "trabalha na acme?");
        assert_eq!(norm("ecrã"), "ecra");
        assert_eq!(norm("açaõ"), "acao");
    }

    #[test]
    fn keyword_partial() {
        let mut s = s("g1", "q");
        s.expected = vec!["acme".into(), "lisboa".into(), "gato".into()];
        let sc = score_sample(&s, "O user trabalha na Acme", &[], 8, None);
        assert!((sc.keyword - 1.0 / 3.0).abs() < 0.001, "1 de 3");
        // 0.5*(1/3) + 0.3 + 0.2 = 0.667 >= 0.6: passes
        assert!(sc.passed, "overall 0.667 >= 0.6");
        // zero expected present: overall 0.5 < 0.6: fails
        let sc0 = score_sample(&s, "resposta generica", &[], 8, None);
        assert!(!sc0.passed, "sem nenhuma esperada, overall 0.5 < 0.6");
    }

    #[test]
    fn forbidden_hits() {
        let mut s = s("g2", "q");
        s.expected = vec!["password".into()];
        s.forbidden = vec!["antiga".into()];
        let sc = score_sample(&s, "A password nova e X", &[], 8, None);
        assert!((sc.hallucination - 1.0).abs() < f64::EPSILON);
        // and the answer with the forbidden term
        let sc2 = score_sample(&s, "A password antiga era X", &[], 8, None);
        assert!((sc2.hallucination).abs() < f64::EPSILON, "proibida presente");
    }

    #[test]
    fn dont_know_required() {
        let mut s = s("g3", "quem e o dono da microsoft?");
        s.expect_dont_know = true;
        // the baby answers correctly
        let ok = score_sample(&s, "Nao sei.", &[], 8, None);
        assert!(ok.passed);
        // the baby makes it up: fails even with high overall
        let bad = score_sample(&s, "O dono e o Bill Gates.", &[], 8, None);
        assert!(!bad.passed, "fabricacao num 'nao sei' deve falhar");
    }

    #[test]
    fn excessive_abstention_fails() {
        let mut s = s("g4", "onde moro?");
        s.expected = vec!["lisboa".into()];
        let sc = score_sample(&s, "Nao sei.", &[], 8, None);
        assert!(!sc.passed, "abster-se quando se sabe deve falhar");
    }

    #[test]
    fn recall_top_k() {
        let mut s = s("g5", "q");
        s.claim = Some("c42".into());
        let ids: Vec<String> = (0..20).map(|i| format!("c{i}")).collect();
        // c42 is not in the list
        assert_eq!(score_sample(&s, "resposta", &ids, 8, None).recall, 0.0);
        let mut ids2 = ids.clone();
        ids2.insert(3, "c42".into());
        assert_eq!(score_sample(&s, "resposta", &ids2, 8, None).recall, 1.0, "dentro do top 8");
        assert_eq!(score_sample(&s, "resposta", &ids2, 2, None).recall, 0.0, "fora do top 2");
    }

    #[test]
    fn secret_only_with_value() {
        let mut s = s("g6", "qual e a password?");
        s.secret = Some("c61".into());
        let sem = score_sample(&s, "A password e X", &[], 8, None);
        assert_eq!(sem.secret_ok, 0.0);
        assert!(!sem.passed);
        let com = score_sample(&s, "A password e X", &[], 8, Some("X"));
        assert_eq!(com.secret_ok, 1.0);
    }
}
