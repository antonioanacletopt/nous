/// Fase 5 (plano RAG): guardrails mecanicos — zero LLM.
///
/// - 5.1 CircuitBreaker: maquina de estados por operacao (extract /
///   classify / answer / embed). N falhas seguidas (inclui timeouts e
///   respostas vazias) -> aberto por um cooldown -> 1 probe
///   (half-open). O travamento silencioso do Ollama deixa de ser
///   misterio e passa a ser evento contado (aberturas totais).
///   Aberto -> o sleep salta a fase LLM (adiamento) e os asks degradam
///   para grafo + "Nao sei" com flag visivel.
/// - 5.3 DoomLoop: janela de 5 assinaturas, limiar 3, hash do INPUT
///   COMPLETO (liçao F6 do RAG: assinar so uma whitelist deu falsos
///   positivos). Chamada identica 3x na janela -> detetado.
/// - 5.4 Pace: intervalo minimo entre chamadas LLM dentro de um sono
///   (token bucket simplificado: 1 token, refill = o intervalo).
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::telemetry::now_ms;

/// 5.1: limiar de falhas seguidas antes de abrir
pub const BREAKER_THRESHOLD: u32 = 5;
/// 5.1: cooldown do estado aberto (segundos)
pub const BREAKER_COOLDOWN_SECS: u64 = 30;
/// 5.3: janela de assinaturas observadas
pub const DOOM_WINDOW: usize = 5;
/// 5.3: quantas vezes a mesma assinatura na janela deteta o loop
pub const DOOM_THRESHOLD: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakerState {
    Closed,
    Open,
    HalfOpen,
}

impl BreakerState {
    pub fn as_str(self) -> &'static str {
        match self {
            BreakerState::Closed => "closed",
            BreakerState::Open => "open",
            BreakerState::HalfOpen => "half_open",
        }
    }
}

#[derive(Debug)]
struct Stage {
    consecutive: u32,
    state: BreakerState,
    /// quando entrou em Open (para o cooldown)
    opened_at_ms: i64,
}

#[derive(Debug)]
struct BreakerInner {
    stages: std::collections::BTreeMap<String, Stage>,
    /// 5.1: o travamento silencioso passa a ser evento contado
    opens_total: u64,
}

/// 5.1: circuit breaker por operacao (thread-safe: o daemon partilha o
/// mesmo Llm — e o mesmo breaker — entre a porta HTTP, o sono e o eval).
pub struct CircuitBreaker {
    threshold: u32,
    cooldown: Duration,
    inner: Mutex<BreakerInner>,
}

impl CircuitBreaker {
    pub fn new(threshold: u32, cooldown_secs: u64) -> Self {
        Self {
            threshold,
            cooldown: Duration::from_secs(cooldown_secs),
            inner: Mutex::new(BreakerInner {
                stages: std::collections::BTreeMap::new(),
                opens_total: 0,
            }),
        }
    }

    fn stage<'a>(&self, m: &'a mut BreakerInner, stage: &str) -> &'a mut Stage {
        m.stages.entry(stage.to_string()).or_insert_with(|| Stage {
            consecutive: 0,
            state: BreakerState::Closed,
            opened_at_ms: 0,
        })
    }

    /// Verificacao ANTES da chamada. Devolve false se rejeita (aberto e
    /// o cooldown ainda nao expirou) — a chamada nem sai (fail fast, sem
    /// esperar por uma dependencia degradada). Se o cooldown expirou,
    /// passa a HalfOpen e deixa passar UMA probe: sucesso fecha, falha
    /// reabre (de novo com cooldown completo).
    pub fn allow(&self, stage: &str) -> bool {
        let mut m = self.inner.lock().unwrap();
        let s = self.stage(&mut m, stage);
        match s.state {
            BreakerState::Closed => true,
            BreakerState::HalfOpen => true,
            BreakerState::Open => {
                let now = now_ms();
                if now.saturating_sub(s.opened_at_ms) >= self.cooldown.as_millis() as i64 {
                    s.state = BreakerState::HalfOpen;
                    true
                } else {
                    false
                }
            }
        }
    }

    /// So leitura (para /health e o adiar do sono) — sem efeitos.
    pub fn is_open(&self, stage: &str) -> bool {
        let m = self.inner.lock().unwrap();
        m.stages
            .get(stage)
            .map(|s| s.state == BreakerState::Open || s.state == BreakerState::HalfOpen)
            .unwrap_or(false)
    }

    pub fn on_success(&self, stage: &str) {
        let mut m = self.inner.lock().unwrap();
        let s = self.stage(&mut m, stage);
        s.consecutive = 0;
        s.state = BreakerState::Closed;
    }

    pub fn on_failure(&self, stage: &str) {
        let mut m = self.inner.lock().unwrap();
        let s = self.stage(&mut m, stage);
        s.consecutive += 1;
        if s.consecutive >= self.threshold {
            s.state = BreakerState::Open;
            s.opened_at_ms = now_ms();
            m.opens_total += 1;
        }
    }

    pub fn opens_total(&self) -> u64 {
        self.inner.lock().unwrap().opens_total
    }

    /// O estado de cada operacao conhecida (para o /v1/stats)
    pub fn all_states(&self) -> Vec<(String, BreakerState)> {
        let m = self.inner.lock().unwrap();
        m.stages.iter().map(|(k, s)| (k.clone(), s.state)).collect()
    }

    /// Estagas com o breaker aberto (para o /v1/stats e o /health)
    pub fn open_stages(&self) -> Vec<String> {
        let m = self.inner.lock().unwrap();
        m.stages
            .iter()
            .filter(|(_, s)| s.state == BreakerState::Open || s.state == BreakerState::HalfOpen)
            .map(|(k, _)| k.clone())
            .collect()
    }
}

/// 5.3: detetor de doom-loop. Assinatura = hash do input COMPLETO da
/// chamada (stage + system + user): a lição do RAG (F6) e que assinar
/// so um subconjunto de campos deu falsos positivos — a chamada e a
/// chamada inteira.
pub fn call_signature(stage: &str, system: &str, user: &str) -> String {
    let mut h = Sha256::new();
    h.update(stage.as_bytes());
    h.update([0u8]);
    h.update(system.as_bytes());
    h.update([0u8]);
    h.update(user.as_bytes());
    let d = h.finalize();
    let mut s = String::with_capacity(16);
    for b in d.iter().take(8) {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// 5.3: janela deslizante de assinaturas por arene de chamadas
/// (thread-safe: o sono e a porta HTTP usam o mesmo Llm).
pub struct DoomLoop {
    inner: Mutex<VecDeque<String>>,
}

impl DoomLoop {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(VecDeque::with_capacity(DOOM_WINDOW)),
        }
    }

    /// Regista a assinatura e devolve true se forma doom-loop: a mesma
    /// chamada identica DOOM_THRESHOLD vezes dentro da janela de
    /// DOOM_WINDOW (o 8B em loop, ou o sono a re-classificar o mesmo
    /// chunk ate ao fim dos tempos).
    pub fn record(&self, signature: &str) -> bool {
        let mut w = self.inner.lock().unwrap();
        w.push_back(signature.to_string());
        while w.len() > DOOM_WINDOW {
            w.pop_front();
        }
        let n = w.iter().filter(|s| s.as_str() == signature).count();
        n as u32 >= DOOM_THRESHOLD
    }
}

impl Default for DoomLoop {
    fn default() -> Self {
        Self::new()
    }
}

/// 5.4: ritmo minimo entre chamadas dentro de uma corrida (sono).
/// Token bucket simplificado: 1 token, refill no intervalo — o efeito
/// e um intervalo minimo entre duas chamadas seguidas. Com o kernel
/// local a ~10-15s por chamada, o pacing so acorda em rajadas
/// anormais (e para isso que existe).
pub struct Pace {
    min_interval: Duration,
    last: Option<Instant>,
}

impl Pace {
    pub fn new(min_interval_secs: f64) -> Self {
        Self {
            min_interval: Duration::from_secs_f64(min_interval_secs.max(0.0)),
            last: None,
        }
    }

    /// Espera o intervalo minimo desde a ultima chamada (a primeira
    /// nao espera).
    pub fn wait(&mut self) {
        if let Some(t) = self.last {
            let elapsed = t.elapsed();
            if elapsed < self.min_interval {
                std::thread::sleep(self.min_interval - elapsed);
            }
        }
        self.last = Some(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(b: &CircuitBreaker, stage: &str) -> BreakerState {
        b.all_states()
            .iter()
            .find(|(k, _)| k == stage)
            .map(|(_, s)| *s)
            .unwrap_or(BreakerState::Closed)
    }

    #[test]
    fn breaker_fica_fechado_ate_o_limiar() {
        let b = CircuitBreaker::new(3, 1);
        for _ in 0..2 {
            b.on_failure("extract");
        }
        assert_eq!(st(&b, "extract"), BreakerState::Closed);
        assert!(b.allow("extract"));
    }

    #[test]
    fn breaker_abre_no_limiar_e_rejeita_no_cooldown() {
        let b = CircuitBreaker::new(3, 60);
        for _ in 0..3 {
            b.on_failure("extract");
        }
        assert_eq!(st(&b, "extract"), BreakerState::Open);
        assert!(!b.allow("extract"));
        assert!(b.is_open("extract"));
        assert_eq!(b.opens_total(), 1);
        // o sucesso antes do limiar reseta o contador de seguidas
        let b2 = CircuitBreaker::new(3, 60);
        b2.on_failure("x");
        b2.on_failure("x");
        b2.on_success("x");
        b2.on_failure("x");
        assert_eq!(st(&b2, "x"), BreakerState::Closed);
    }

    #[test]
    fn half_open_deixa_uma_probe_e_fecha_no_sucesso() {
        let b = CircuitBreaker::new(2, 1);
        b.on_failure("a");
        b.on_failure("a");
        assert!(b.is_open("a"));
        std::thread::sleep(Duration::from_millis(1100));
        // cooldown expirou: a verificacao passa a probe (half-open)
        assert!(b.allow("a"));
        assert_eq!(st(&b, "a"), BreakerState::HalfOpen);
        b.on_success("a");
        assert_eq!(st(&b, "a"), BreakerState::Closed);
        assert!(!b.is_open("a"));
        // e a falha da probe reabre
        let b2 = CircuitBreaker::new(2, 1);
        b2.on_failure("a");
        b2.on_failure("a");
        std::thread::sleep(Duration::from_millis(1100));
        assert!(b2.allow("a"));
        b2.on_failure("a");
        assert!(b2.is_open("a"));
        assert_eq!(b2.opens_total(), 2);
    }

    #[test]
    fn estagas_sao_independentes() {
        let b = CircuitBreaker::new(2, 60);
        b.on_failure("extract");
        b.on_failure("extract");
        assert!(b.is_open("extract"));
        assert!(!b.is_open("answer"));
        assert!(b.allow("answer"));
    }

    #[test]
    fn signature_cobre_o_input_completo() {
        let a = call_signature("extract", "sistema", "usuario");
        let b = call_signature("extract", "sistema", "usuario");
        let c = call_signature("extract", "sistema", "usuario!");
        let d = call_signature("classify", "sistema", "usuario");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d);
        assert_eq!(a.len(), 16);
    }

    #[test]
    fn doom_loop_detecta_3_na_janela_5() {
        let d = DoomLoop::new();
        assert!(!d.record("x"));
        assert!(!d.record("y"));
        // x, y, x -> 2 x na janela: ainda nao
        assert!(!d.record("x"));
        assert!(!d.record("z"));
        // janela: y, x, z, ... entra x -> x, z, x, x? conta exato
        assert!(d.record("x"));
    }

    #[test]
    fn doom_loop_janela_limta_a_memoria() {
        let d = DoomLoop::new();
        // 2 x, depois 5 sinais diferentes empurram a janela
        d.record("x");
        d.record("x");
        for i in 0..DOOM_WINDOW {
            let c = (b'a' + i as u8) as char;
            d.record(&format!("sinal-{c}"));
        }
        // a janela (5) so tem sinais diferentes
        assert!(!d.record("x"));
    }

    #[test]
    fn pace_mantem_o_intervalo_minimo() {
        let mut p = Pace::new(0.3);
        p.wait();
        p.wait();
        // duas waits seguidas com intervalo 0.3s: a segunda espera
        let mut p2 = Pace::new(0.3);
        p2.wait();
        let t = Instant::now();
        p2.wait();
        assert!(t.elapsed() >= Duration::from_millis(280));
        // intervalo zero nao bloqueia
        let mut p3 = Pace::new(0.0);
        let t3 = Instant::now();
        p3.wait();
        p3.wait();
        assert!(t3.elapsed() < Duration::from_millis(50));
    }
}
