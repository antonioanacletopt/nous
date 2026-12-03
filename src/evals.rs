/// Fase 1 (plano RAG): medir a acuracia — golden set + eval a zero LLM.
///
/// Cada amostra: {pergunta, esperadas, proibidas, espera_naosei, claim?,
/// segredo?}. O scoring e deterministico (palavras-chave + "Nao sei"
/// calibrado + recall@K sobre a selecao de claims + segredo resolvido).
/// O conjunto cresce com o uso (fase 4: cada rejeicao do user vira
/// amostra) — a semente inicial e gerada do grafo e aprovada pelo user.
///
/// Invariavel de segredos: a amostra guarda APENAS o id do segredo
/// (ex.: "c61"); o valor e lido do cofre AQUI, no momento do scoring —
/// nunca em golden.json, nunca no contexto do LLM.
use crate::graph::Graph;
use crate::raw::now_ts;
use crate::secrets::SecretStore;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sample {
    pub id: String,
    // alias: golden.json de builds antigas usa o nome pt
    #[serde(alias = "pergunta")]
    pub question: String,
    /// termos que a resposta DEVE conter (normalizacao pt)
    #[serde(default, alias = "esperadas")]
    pub expected: Vec<String>,
    /// termos que a resposta NUNCA deve conter (facto antigo/falso)
    #[serde(default, alias = "proibidas")]
    pub forbidden: Vec<String>,
    /// a resposta deve ser "Nao sei" (pergunta fora do grafo)
    #[serde(default, alias = "espera_naosei")]
    pub expect_dont_know: bool,
    /// a claim que tem de estar na selecao (recall@K); opcional
    #[serde(default)]
    pub claim: Option<String>,
    /// segredo: o valor desta claim (do cofre) tem de aparecer
    #[serde(default, alias = "segredo")]
    pub secret: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SampleScore {
    pub id: String,
    pub keyword: f64,
    pub hallucination: f64,
    /// 1.0 = comportamento de "Nao sei" correto (nao dizer o que nao se
    /// sabe E nao abster-se em excesso)
    pub dont_know: f64,
    /// recall@K: a claim esperada esta entre as K primeiros da selecao
    pub recall: f64,
    /// 1.0 = n/a ou o valor do segredo apareceu na resposta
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

/// Normalizacao pt partilhada (text::norm_pt): o scoring da acuracia e
/// o scoring da relevancia (fase 2) tem de usar a MESMA normalizacao,
/// senao os numeros nao se comparam.
pub use crate::text::norm_pt as norm;

/// Scoring de uma amostra (funcao pura — testavel a zero LLM/DB).
///
/// overall = 0.5*keyword + 0.3*hallucination + 0.2*naosei
/// (o desenho do RAG: keyword 0.5, fidelidade 0.3, resto 0.2 — aqui o
/// resto e a abstincao calibrada, que num bebe e a fidelidade).
/// recall e secret_ok sao metricas duras separadas: uma amostra de
/// "Nao sei" so passa se o bebe disse "Nao sei"; uma amostra de
/// segredo so passa se o valor apareceu (resolvido localmente).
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
    let is_naosei = a.starts_with("nao sei");
    let naosei = if s.expect_dont_know {
        if is_naosei { 1.0 } else { 0.0 }
    } else {
        if is_naosei { 0.0 } else { 1.0 }
    };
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
        // a amostra declara um segredo mas o cofre nao tem valor
        // (revogado): o bebe nao pode acertar
        (Some(_), _) => 0.0,
        _ => 1.0,
    };
    let overall = 0.5 * kw + 0.3 * hall + 0.2 * naosei;
    let passed = overall >= 0.6
        && (!s.expect_dont_know || naosei == 1.0)
        && (!s.secret.is_some() || secret_ok == 1.0);
    SampleScore {
        id: s.id.clone(),
        keyword: round3(kw),
        hallucination: round3(hall),
        dont_know: naosei,
        recall,
        secret_ok,
        overall: round3(overall),
        passed,
    }
}

fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

/// Correr o conjunto. `answer` devolve (resposta, ok, ids das claims no
/// prompt). O eval NAO captura no RAW (nao e conversa do user) e NAO
/// conta nas metricas de asks — e medicao, nao interaccao.
pub fn run(
    answer: &dyn Fn(&str) -> (String, bool, Vec<String>),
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

/// Golden set: data/golden.json (array de amostras). Ficheiro ausente ou
/// invalido = conjunto vazio (o eval avisa, nao quebra).
pub fn load_golden(path: &Path) -> Vec<Sample> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<Vec<Sample>>(&t).ok())
        .unwrap_or_default()
}

/// Guardar a corrida no grafo (melhor que o RAG, que guarda em memoria):
/// "a acuracia ao longo do tempo" passa a ser uma consulta. Mantem os
/// 20 mais recentes.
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

// ----- testes (postura do RAG: matematica fixa + falsos positivos) -----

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
        // 0.5*(1/3) + 0.3 + 0.2 = 0.667 >= 0.6: passa
        assert!(sc.passed, "overall 0.667 >= 0.6");
        // zero esperadas presentes: overall 0.5 < 0.6: falha
        let sc0 = score_sample(&s, "resposta generica", &[], 8, None);
        assert!(!sc0.passed, "sem nenhuma esperada, overall 0.5 < 0.6");
    }

    #[test]
    fn proibidas_batem() {
        let mut s = s("g2", "q");
        s.expected = vec!["password".into()];
        s.forbidden = vec!["antiga".into()];
        let sc = score_sample(&s, "A password nova e X", &[], 8, None);
        assert!((sc.hallucination - 1.0).abs() < f64::EPSILON);
        // e a resposta com o termo proibido
        let sc2 = score_sample(&s, "A password antiga era X", &[], 8, None);
        assert!((sc2.hallucination).abs() < f64::EPSILON, "proibida presente");
    }

    #[test]
    fn naosei_obrigatorio() {
        let mut s = s("g3", "quem e o dono da microsoft?");
        s.expect_dont_know = true;
        // o bebe responde certo
        let ok = score_sample(&s, "Nao sei.", &[], 8, None);
        assert!(ok.passed);
        // o bebe inventa: falha mesmo com overall alto
        let bad = score_sample(&s, "O dono e o Bill Gates.", &[], 8, None);
        assert!(!bad.passed, "fabricacao num 'nao sei' deve falhar");
    }

    #[test]
    fn abstincao_em_excesso_falha() {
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
        // c42 nao esta na lista
        assert_eq!(score_sample(&s, "resposta", &ids, 8, None).recall, 0.0);
        let mut ids2 = ids.clone();
        ids2.insert(3, "c42".into());
        assert_eq!(score_sample(&s, "resposta", &ids2, 8, None).recall, 1.0, "dentro do top 8");
        assert_eq!(score_sample(&s, "resposta", &ids2, 2, None).recall, 0.0, "fora do top 2");
    }

    #[test]
    fn segredo_so_com_valor() {
        let mut s = s("g6", "qual e a password?");
        s.secret = Some("c61".into());
        let sem = score_sample(&s, "A password e X", &[], 8, None);
        assert_eq!(sem.secret_ok, 0.0);
        assert!(!sem.passed);
        let com = score_sample(&s, "A password e X", &[], 8, Some("X"));
        assert_eq!(com.secret_ok, 1.0);
    }
}
