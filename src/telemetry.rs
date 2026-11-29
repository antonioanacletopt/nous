/// Fase 1 (plano RAG): telemetria por chamada LLM + saude do kernel.
///
/// - CallLog: uma linha JSON por chamada LLM em data/nous_llm_calls.jsonl
///   (stage, prompt hash, tokens, latencia, sucesso, classe de erro).
///   NUNCA o texto do prompt: apenas o hash (sha256, 8-hex) — o principio
///   do RAG: o log fica local (e rotacionado), o grafo fica limpo, e o
///   hash permite agrupar chamadas por template sem guardar conteudo
///   sensivel.
/// - OpTracker: janela deslizante por operacao (extract / classify /
///   answer). O kernel fica "instavel" com >=5 amostras e >=50% de falhas
///   na janela (lição F7 do RAG: sem um minimo de amostras, o aprendido
///   "aparenta adaptativo e e pior"). Quem dorme ou responde consulta
///   antes de gastar o kernel.
/// - TraceRing: os ultimos 200 pedidos (ask/eval) com os ids das claims
///   que entraram no prompt — a resposta a "por que fundamentou (ou nao)".
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ----- log de chamadas LLM (JSONL rotacionado) -----

#[derive(Debug, Clone, Serialize)]
pub struct CallRecord {
    pub ts: i64,
    pub request_id: String,
    /// extract | classify | answer | conversa | <stage>-parse
    pub stage: String,
    /// sha256 do prompt system, 8-hex (vazio em registos de parse)
    pub prompt_hash: String,
    pub user_chars: u64,
    pub latency_ms: u64,
    pub success: bool,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

const DEFAULT_MAX_LINES: u64 = 10_000;

pub struct CallLog {
    path: PathBuf,
    max_lines: u64,
    /// contador aproximado em memoria (evita ler o ficheiro a cada
    /// chamada; a contagem exata acontece so na rotacao)
    count: Mutex<u64>,
    write_lock: Mutex<()>,
}

impl CallLog {
    pub fn new(path: PathBuf) -> Self {
        Self::with_max(path, DEFAULT_MAX_LINES)
    }

    pub fn with_max(path: PathBuf, max_lines: u64) -> Self {
        let count = Self::count_lines(&path);
        Self {
            path,
            max_lines,
            count: Mutex::new(count),
            write_lock: Mutex::new(()),
        }
    }

    fn count_lines(path: &Path) -> u64 {
        std::fs::read_to_string(path)
            .map(|t| t.lines().count() as u64)
            .unwrap_or(0)
    }

    pub fn record(&self, r: &CallRecord) {
        let _w = self.write_lock.lock().unwrap();
        let mut n = *self.count.lock().unwrap();
        if n >= self.max_lines {
            // rotacao: manter a metade mais recente (o ficheiro e pequeno
            // e isto acontece raramente — uma vez por 10k chamadas)
            if let Ok(t) = std::fs::read_to_string(&self.path) {
                let lines: Vec<&str> = t.lines().collect();
                let keep_from = lines.len().saturating_sub((self.max_lines / 2) as usize);
                let mut s = lines[keep_from..].join("\n");
                if !s.is_empty() {
                    s.push('\n');
                }
                if std::fs::write(&self.path, s).is_ok() {
                    n = (lines.len() - keep_from) as u64;
                }
            }
        }
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            if let Ok(line) = serde_json::to_string(r) {
                let _ = writeln!(f, "{line}");
                n += 1;
            }
        }
        *self.count.lock().unwrap() = n;
    }

    /// Numero de linhas no ficheiro (para testes / verificacao).
    #[cfg(test)]
    pub fn file_lines(&self) -> u64 {
        Self::count_lines(&self.path)
    }
}

// ----- saude do kernel por operacao -----

#[derive(Debug, Clone, Default, Serialize)]
pub struct StageStats {
    pub n: u64,
    pub ok: u64,
    pub err: u64,
    pub error_rate: f64,
    pub avg_ms: u64,
    pub max_ms: u64,
    pub unhealthy: bool,
}

/// janela deslizante por operacao (lições do RAG: janela 600s;
/// minimo de amostras antes de confiar num valor aprendido)
const WINDOW_SECS: i64 = 600;
const MIN_SAMPLES: u64 = 5;
const UNHEALTHY_RATE: f64 = 0.5;

#[derive(Clone)]
pub struct OpTracker {
    inner: Arc<Mutex<HashMap<String, VecDeque<(i64, bool, u64)>>>>,
}

impl Default for OpTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl OpTracker {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn record(&self, stage: &str, ok: bool, latency_ms: u64) {
        self.record_at(stage, now_ms(), ok, latency_ms);
    }

    /// variante com timestamp explicito (testes da janela)
    pub fn record_at(&self, stage: &str, ts: i64, ok: bool, latency_ms: u64) {
        let mut h = self.inner.lock().unwrap();
        let v = h.entry(stage.to_string()).or_default();
        v.push_back((ts, ok, latency_ms));
        let cut = ts - WINDOW_SECS * 1000;
        while let Some(&(t, _, _)) = v.front() {
            if t < cut {
                v.pop_front();
            } else {
                break;
            }
        }
    }

    pub fn stats(&self, stage: &str) -> StageStats {
        let h = self.inner.lock().unwrap();
        let now = now_ms();
        let s = match h.get(stage) {
            Some(v) => compute(v.iter().map(|x| *x), now),
            None => StageStats::default(),
        };
        s
    }

    pub fn is_unhealthy(&self, stage: &str) -> bool {
        self.stats(stage).unhealthy
    }

    /// todas as operacoes observadas (para /v1/stats), ordenadas
    pub fn all(&self) -> Vec<(String, StageStats)> {
        let h = self.inner.lock().unwrap();
        let now = now_ms();
        let mut stages: Vec<&String> = h.keys().collect();
        stages.sort();
        stages
            .into_iter()
            .map(|st| {
                let v = h.get(st).unwrap();
                (st.clone(), compute(v.iter().map(|x| *x), now))
            })
            .collect()
    }
}

fn compute<'a>(
    items: impl Iterator<Item = (i64, bool, u64)> + 'a,
    now: i64,
) -> StageStats {
    let cut = now - WINDOW_SECS * 1000;
    let mut s = StageStats::default();
    for (t, ok, ms) in items {
        if t < cut {
            continue;
        }
        s.n += 1;
        if ok {
            s.ok += 1;
        } else {
            s.err += 1;
        }
        s.avg_ms += ms;
        s.max_ms = s.max_ms.max(ms);
    }
    if s.n > 0 {
        s.avg_ms /= s.n;
        s.error_rate = s.err as f64 / s.n as f64;
    }
    s.unhealthy = s.n >= MIN_SAMPLES && s.error_rate >= UNHEALTHY_RATE;
    s
}

// ----- trace por pedido (ring 200) -----

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestTrace {
    pub id: String,
    /// "ask" | "eval"
    pub kind: String,
    pub ts: i64,
    pub total_ms: u64,
    /// "ok" | "dont_know" | "kernel_unhealthy" | "error"
    pub status: String,
    /// ids das claims que entraram no prompt (o "por que fundamentou")
    pub claim_ids: Vec<String>,
    pub prompt_chars: u64,
    pub user_chars: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

use serde::Deserialize;

pub struct TraceRing {
    inner: Mutex<VecDeque<RequestTrace>>,
}

impl Default for TraceRing {
    fn default() -> Self {
        Self::new()
    }
}

impl TraceRing {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(VecDeque::new()),
        }
    }

    pub fn push(&self, t: RequestTrace) {
        let mut q = self.inner.lock().unwrap();
        q.push_back(t);
        while q.len() > 200 {
            q.pop_front();
        }
    }

    /// os mais recentes primeiro
    pub fn recent(&self, n: usize) -> Vec<RequestTrace> {
        let q = self.inner.lock().unwrap();
        q.iter().rev().take(n).cloned().collect()
    }
}

// ----- testes (postura do RAG: formas exatas + falsos positivos) -----

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("nous-telemetry-{tag}-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&d);
        d
    }

    #[test]
    fn calllog_rota_mantendo_metade() {
        let d = tmp_dir("rot");
        let p = d.join("calls.jsonl");
        let log = CallLog::with_max(p.clone(), 10);
        for i in 0..15 {
            log.record(&CallRecord {
                ts: i,
                request_id: format!("r{i}"),
                stage: "answer".into(),
                prompt_hash: "abcd1234".into(),
                user_chars: 10,
                latency_ms: 100,
                success: true,
                prompt_tokens: 0,
                completion_tokens: 0,
                error: None,
            });
        }
        // 15 registos com max 10: a rotacao dispara quando o ficheiro
        // ja tem 10 (mantem 5) e o ficheiro volta a crescer ate 10
        let n = log.file_lines();
        assert_eq!(n, 10, "a rotacao nunca deixa passar o max; havia {n}");
        let content = std::fs::read_to_string(&p).unwrap();
        // as linhas mais antigas ficaram de fora
        assert!(!content.contains("\"r0\""));
        assert!(content.contains("\"r14\""));
    }

    #[test]
    fn tracker_nao_instavel_com_poucas_falhas() {
        let t = OpTracker::new();
        for _ in 0..4 {
            t.record("extract", false, 100);
        }
        assert!(!t.is_unhealthy("extract"), "4 falhas nao chegam (min 5)");
    }

    #[test]
    fn tracker_instavel_com_cinco_falhas_na_janela() {
        let t = OpTracker::new();
        for _ in 0..5 {
            t.record("extract", false, 100);
        }
        assert!(t.is_unhealthy("extract"));
        let s = t.stats("extract");
        assert_eq!(s.n, 5);
        assert_eq!(s.err, 5);
        assert!((s.error_rate - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn tracker_sucessos_diluem_abaixo_do_limiar() {
        let t = OpTracker::new();
        // 2 falhas + 4 sucessos = 40% < 50%: nao e instavel
        for _ in 0..2 {
            t.record("answer", false, 100);
        }
        for _ in 0..4 {
            t.record("answer", true, 100);
        }
        assert!(!t.is_unhealthy("answer"), "40% de falhas nao chega a 50%");
    }

    #[test]
    fn tracker_janela_expira() {
        let t = OpTracker::new();
        let now = now_ms();
        // 5 falhas antigas (fora da janela)
        for _ in 0..5 {
            t.record_at("classify", now - 700_000, false, 100);
        }
        assert!(!t.is_unhealthy("classify"), "fora da janela de 600s");
        // e 5 recentes: instavel
        for _ in 0..5 {
            t.record_at("classify", now, false, 100);
        }
        assert!(t.is_unhealthy("classify"));
    }

    #[test]
    fn ring_limita_a_200() {
        let r = TraceRing::new();
        for i in 0..250 {
            r.push(RequestTrace {
                id: format!("t{i}"),
                kind: "ask".into(),
                ts: i,
                total_ms: 1,
                status: "ok".into(),
                claim_ids: vec![],
                prompt_chars: 0,
                user_chars: 0,
                error: None,
            });
        }
        let rec = r.recent(200);
        assert_eq!(rec.len(), 200);
        assert_eq!(rec[0].id, "t249", "o mais recente primeiro");
        assert!(!rec.iter().any(|t| t.id == "t49"));
    }
}
