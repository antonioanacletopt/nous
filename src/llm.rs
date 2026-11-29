/// LLM (P5/P6): qualquer endpoint compativel com a API OpenAI (o kernel
/// local qwen3:8b via Ollama).
///
/// Fase 1 (plano RAG): telemetria por chamada. Cada chamada escreve uma
/// linha em data/nous_llm_calls.jsonl (stage, prompt hash, tokens,
/// latencia, sucesso, classe de erro) e atualiza o tracker por operacao
/// (saude do kernel). NUNCA o texto do prompt no log — apenas o hash
/// (o principio do RAG: log local, grafo limpo, e o hash permite
/// diagnosticar quais templates fazem o 8B oscilar).
///
/// Fase 5 (plano RAG): chamadas bounded — timeout por tentativa
/// (~30s), 1 retry com jitter so para connect/timeout (nunca 4xx), e
/// circuit breaker por operacao (5 falhas seguidas -> aberto 30s ->
/// 1 probe). O travamento silencioso do Ollama passa a ser evento
/// contado, nao mistério.
use anyhow::{anyhow, Result};
use rand::Rng;
use reqwest::blocking::Client;
use serde_json::{json, Value as J};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::config::GuardrailsConfig;
use crate::guardrails::{CircuitBreaker, DoomLoop};
use crate::telemetry::{now_ms, CallLog, CallRecord, OpTracker};

/// Resultado da chamada: o texto + os tokens (o Ollama devolve-os em
/// `usage`, gratis) — a materia-prima da telemetria.
#[derive(Debug, Clone)]
pub struct ChatOut {
    pub text: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

/// 5.7: uma chamada de ferramenta pedida pelo modelo (o formato
/// `message.tool_calls` do Ollama e do OpenAI e o mesmo).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// os argumentos ja parseados (tolerante: objeto direto;
    /// string via parse_json; lixo = {})
    pub arguments: serde_json::Value,
}

/// 5.7: o resultado de chat_tools: o texto e/ou as chamadas de
/// ferramenta (vazio + vazio nao chega: vira erro, como o chat).
#[derive(Debug, Clone)]
pub struct ChatOutTools {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

/// 5.7 (funcao pura, testavel): `message.tool_calls` (o formato
/// nativo do Ollama e o OpenAI-compativel) -> Vec<ToolCall>.
/// Tolerante com os argumentos (objeto ou string JSON; o 8B por
/// vezes devolve a string).
pub fn parse_tool_calls(msg: &serde_json::Value) -> Vec<ToolCall> {
    msg.get("tool_calls")
        .and_then(|t| t.as_array())
        .map(|arr| {
            arr.iter()
                .map(|tc| {
                    let fn_ = tc.get("function").cloned().unwrap_or(serde_json::Value::Null);
                    let arguments = match fn_.get("arguments").cloned() {
                        Some(serde_json::Value::Object(_)) => fn_
                            .get("arguments")
                            .cloned()
                            .unwrap_or(serde_json::json!({})),
                        Some(serde_json::Value::String(s)) => {
                            parse_json(&s).unwrap_or_else(|_| serde_json::json!({}))
                        }
                        _ => serde_json::json!({}),
                    };
                    ToolCall {
                        id: tc.get("id").and_then(|i| i.as_str()).unwrap_or("").to_string(),
                        name: fn_.get("name").and_then(|n| n.as_str()).unwrap_or("").to_string(),
                        arguments,
                    }
                })
                .filter(|c| !c.name.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Clone)]
pub struct Llm {
    client: Client,
    base_url: String,
    model: String,
    api_key: String,
    context_length: u32,
    max_tokens: u32,
    /// 5.1: circuit breaker por operacao (partilhado entre os fios
    /// que clonam este Llm — a porta HTTP, o sono e o eval veem o
    /// mesmo estado)
    breaker: Arc<CircuitBreaker>,
    /// 5.3: janela de doom-loop por processo (a chamada identica 3x
    /// em 5 — inclusive de um sono para o outro, quando um cap
    /// interrompe a corrida e o mesmo par chunk/claim volta)
    doom: Arc<DoomLoop>,
    log: Option<Arc<CallLog>>,
    ops: Option<Arc<OpTracker>>,
}

impl Llm {
    pub fn new(
        base_url: &str,
        model: &str,
        api_key: &str,
        context_length: u32,
        max_tokens: u32,
        guard: &GuardrailsConfig,
    ) -> Result<Self> {
        // 5.2: chamadas bounded — timeout por tentativa (config;
        // 90s no local: o 8B com prompt de ~8k tokens precisa de
        // 35-45s nas respostas longas), nunca os 300s antigos que
        // deixavam o daemon mudo a agarrar a dependencia morta
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(guard.llm_timeout_secs.max(1)))
            .build()?;
        Ok(Self {
            client,
            base_url: base_url.trim_end_matches('/').to_string(),
            model: model.to_string(),
            api_key: api_key.to_string(),
            context_length,
            max_tokens,
            breaker: Arc::new(CircuitBreaker::new(
                guard.breaker_threshold,
                guard.breaker_cooldown_secs,
            )),
            doom: Arc::new(DoomLoop::new()),
            log: None,
            ops: None,
        })
    }

    /// 5.1: o breaker (para o /health, o /v1/stats e o adiar do sono)
    pub fn breaker(&self) -> &CircuitBreaker {
        &self.breaker
    }

    /// 5.3: a janela de doom-loop (partilhada, como o breaker)
    pub fn doom(&self) -> &DoomLoop {
        &self.doom
    }

    /// Fase 1: ligar a telemetria (o daemon faz isto uma vez no arranque).
    /// Sem telemetria (CLI fora da casa), as chamadas simplesmente nao
    /// registam nada.
    pub fn attach_telemetry(&mut self, log: Arc<CallLog>, ops: Arc<OpTracker>) {
        self.log = Some(log);
        self.ops = Some(ops);
    }

    /// Conversa simples com system prompt.
    ///
    /// `stage`: a operacao do pipeline (extract / classify / answer /
    /// conversa) — permite diagnosticar ONDE o 8B anda instavel.
    /// `request_id`: o pedido que desencadeou a chamada (para ligar o
    /// log de chamadas ao trace do pedido).
    /// `no_think` (build 5.2, MEDIDO): raciocinio desligado via
    /// `think: false` no endpoint NATIVO do Ollama (/api/chat).
    /// MEDIDO (teste direto no kernel, 2026-11-29): o marker /no_think
    /// no texto do prompt NAO desligava o raciocinio neste qwen3
    /// (thinking 1729 chars, content vazio, todo o budget gasto);
    /// `think: false` desliga (thinking ausente, content 362 chars,
    /// 120 tokens vs 400). As options no endpoint OpenAI sao
    /// IGNORADAS (mesma lição do num_ctx), por isso a chamada com
    /// no_think vai pelo endpoint nativo — o mesmo que o keep_warm.
    /// Se o nativo falhar com erro HTTP (provider nao-Ollama, Ollama
    /// antigo sem a option), degrada para a rota OpenAI plain.
    pub fn chat(
        &self,
        stage: &str,
        request_id: &str,
        system: &str,
        user: &str,
        no_think: bool,
    ) -> Result<ChatOut> {
        self.chat_once(stage, request_id, system, user, no_think)
    }

    /// 7: keep-warm — ping de 1 token no endpoint NATIVO do Ollama
    /// (o keep_alive so funciona la; a rota OpenAI ignora options, a
    /// mesma lição do num_ctx). O daemon corre a cada 4 min: sem isto
    /// o Ollama evicta o modelo apos 5min de inatividade, o primeiro
    /// ask do periodo paga o reload (30-90s, e a GPU discovery pode
    /// dar timeout a meio) e morre dentro da janela dos retries
    /// ("error sending request" sem motivo aparente).
    pub fn keep_warm(&self) -> Result<()> {
        let base = self.base_url.trim_end_matches('/');
        let base = base.strip_suffix("/v1").unwrap_or(base);
        let body = json!({
            "model": self.model,
            "messages": [{"role": "user", "content": "."}],
            "stream": false,
            "keep_alive": 14400,
            // o MESMO ctx dos asks de verdade: um ctx diferente
            // arriscava um restart do runner a cada ping
            "options": {"num_ctx": self.context_length, "num_predict": 1}
        });
        let r = self
            .client
            .post(format!("{base}/api/chat"))
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()?;
        if !r.status().is_success() {
            anyhow::bail!("keep-warm: HTTP {}", r.status().as_u16());
        }
        Ok(())
    }

    /// 5.1 + 5.2: a chamada bounded. Antes de sair: o circuit breaker
    /// (aberto -> fail fast, a chamada nem sai). Apos o fim: sucesso ou
    /// falha vai para o contador do breaker (respostas vazias contam —
    /// e delas que o Ollama trava em silencio). 1 retry com jitter so
    /// para connect/timeout (NUNCA 4xx — erro de pedido nao se repete).
    fn chat_once(
        &self,
        stage: &str,
        request_id: &str,
        system: &str,
        user: &str,
        no_think: bool,
    ) -> Result<ChatOut> {
        if !self.breaker.allow(stage) {
            return Err(anyhow!(
                "circuit breaker aberto ({stage}): a dependencia esta \
em cooldown (5.1); a resposta degrada para o grafo"
            ));
        }
        match self.chat_attempt(stage, request_id, system, user, no_think) {
            Ok(o) => {
                self.breaker.on_success(stage);
                Ok(o)
            }
            Err(e) => {
                let cls = error_class(&e);
                if cls.starts_with("timeout") || cls.starts_with("connect") {
                    // jitter 0.5-1.5s: nao bater em rajada numa
                    // dependencia que acabou de falhar
                    let jitter_ms = 500u64 + rand::thread_rng().gen_range(0..1000);
                    std::thread::sleep(Duration::from_millis(jitter_ms));
                    match self.chat_attempt(stage, request_id, system, user, no_think) {
                        Ok(o) => {
                            self.breaker.on_success(stage);
                            Ok(o)
                        }
                        Err(e2) => {
                            self.breaker.on_failure(stage);
                            Err(e2)
                        }
                    }
                } else {
                    self.breaker.on_failure(stage);
                    Err(e)
                }
            }
        }
    }

    /// Uma tentativa (telemetria por tentativa: cada uma fica no log
    /// de chamadas, com a sua classe de erro). no_think -> endpoint
    /// nativo com think:false (build 5.2); erro HTTP do nativo ->
    /// fallback para a rota OpenAI (timeouts/erro de ligacao NAO
    /// fazem fallback: o chat_once ja trata o retry com jitter).
    fn chat_attempt(
        &self,
        stage: &str,
        request_id: &str,
        system: &str,
        user: &str,
        no_think: bool,
    ) -> Result<ChatOut> {
        if no_think {
            match self.chat_native(stage, request_id, system, user) {
                Ok(o) => return Ok(o),
                Err(e) => {
                    let cls = error_class(&e);
                    if !cls.starts_with("timeout") && !cls.starts_with("connect") {
                        self.record(
                            stage, request_id, &hash8(system), user.len() as u64, 0,
                            false, 0, 0,
                            Some(format!("nativo indisponivel -> openai: {cls}")),
                        );
                        return self.chat_openai(stage, request_id, system, user);
                    }
                    return Err(e);
                }
            }
        }
        self.chat_openai(stage, request_id, system, user)
    }

    /// build 5.2: raciocinio desligado no endpoint nativo do Ollama
    /// (`think: false`; as options so valem aqui — o endpoint OpenAI
    /// ignora-as, a mesma lição do num_ctx). Resposta nativa:
    /// message.content + prompt_eval_count + eval_count.
    fn chat_native(
        &self,
        stage: &str,
        request_id: &str,
        system: &str,
        user: &str,
    ) -> Result<ChatOut> {
        let base = self.base_url.trim_end_matches('/');
        let base = base.strip_suffix("/v1").unwrap_or(base);
        let body = json!({
            "model": self.model,
            "messages": [
                { "role": "system", "content": system },
                { "role": "user", "content": user }
            ],
            "stream": false,
            "think": false,
            "options": {
                "temperature": 0.0,
                "num_ctx": self.context_length,
                "num_predict": self.max_tokens
            }
        });
        let t0 = Instant::now();
        let hash = hash8(system);
        let url = format!("{base}/api/chat");
        let res: Result<J> = self
            .client
            .post(&url)
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .map_err(|e| anyhow!("{e}"))
            .and_then(|r| r.error_for_status().map_err(|e| anyhow!("{e}")))
            .and_then(|r| r.json::<J>().map_err(|e| anyhow!("{e}")));
        let latency_ms = t0.elapsed().as_millis() as u64;
        match res {
            Ok(v) => {
                let text = v["message"]["content"].as_str().map(|s| s.to_string());
                match text {
                    Some(t) => {
                        let out = ChatOut {
                            text: t,
                            prompt_tokens: v["prompt_eval_count"].as_u64().unwrap_or(0),
                            completion_tokens: v["eval_count"].as_u64().unwrap_or(0),
                        };
                        self.record(
                            stage, request_id, &hash, user.len() as u64, latency_ms,
                            true, out.prompt_tokens, out.completion_tokens, None,
                        );
                        Ok(out)
                    }
                    None => {
                        self.record(
                            stage, request_id, &hash, user.len() as u64, latency_ms,
                            false, 0, 0, Some("nativo: sem conteudo na resposta (200)".to_string()),
                        );
                        Err(anyhow!("LLM: sem conteudo na resposta (nativo)"))
                    }
                }
            }
            Err(e) => {
                let cls = error_class(&e);
                self.record(
                    stage, request_id, &hash, user.len() as u64, latency_ms,
                    false, 0, 0, Some(format!("nativo: {cls}")),
                );
                Err(e)
            }
        }
    }

    /// Rota OpenAI-compativel (raciocinio ativo; para as chamadas com
    /// no_think=false). keep_alive NAO vai aqui — o Ollama ignora
    /// options no endpoint OpenAI (mesma lição do num_ctx); vive no
    /// Modelfile da variante nous-qwen3-8b (4h) e no keep_warm nativo.
    fn chat_openai(
        &self,
        stage: &str,
        request_id: &str,
        system: &str,
        user: &str,
    ) -> Result<ChatOut> {
        let body = json!({
            "model": self.model,
            "messages": [
                { "role": "system", "content": system },
                { "role": "user", "content": user }
            ],
            "temperature": 0.0,
            "options": {
                "num_ctx": self.context_length,
                "num_predict": self.max_tokens
            }
        });
        let t0 = Instant::now();
        let hash = hash8(system);
        let url = format!("{}/chat/completions", self.base_url);
        let res: Result<J> = self
            .client
            .post(&url)
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .map_err(|e| anyhow!("{e}"))
            .and_then(|r| r.error_for_status().map_err(|e| anyhow!("{e}")))
            .and_then(|r| r.json::<J>().map_err(|e| anyhow!("{e}")));
        let latency_ms = t0.elapsed().as_millis() as u64;
        match res {
            Ok(v) => {
                // 200 com envelope malformado (sem choices[0].message.
                // content) tambem fica no log: e exatamente o "travamento
                // silencioso" que a telemetria existe para apanhar
                let text = v["choices"][0]["message"]["content"]
                    .as_str()
                    .map(|s| s.to_string());
                match text {
                    Some(t) => {
                        let out = ChatOut {
                            text: t,
                            prompt_tokens: v["usage"]["prompt_tokens"].as_u64().unwrap_or(0),
                            completion_tokens: v["usage"]["completion_tokens"].as_u64().unwrap_or(0),
                        };
                        self.record(
                            stage, request_id, &hash, user.len() as u64, latency_ms,
                            true, out.prompt_tokens, out.completion_tokens, None,
                        );
                        Ok(out)
                    }
                    None => {
                        self.record(
                            stage, request_id, &hash, user.len() as u64, latency_ms,
                            false, 0, 0, Some("sem conteudo na resposta (200)".to_string()),
                        );
                        Err(anyhow!("LLM: sem conteudo na resposta"))
                    }
                }
            }
            Err(e) => {
                let cls = error_class(&e);
                self.record(
                    stage, request_id, &hash, user.len() as u64, latency_ms,
                    false, 0, 0, Some(cls),
                );
                Err(e)
            }
        }
    }

    /// 5.7: a chamada COM FERRAMENTAS (o loop de tools do ask).
    /// MEDIDO (chamada direta, nous-qwen3-8b): o endpoint nativo do
    /// Ollama devolve `tool_calls` com `think: false`. As options
    /// so valem no nativo (a mesma lição do num_ctx), por isso o
    /// caminho principal e o nativo; erro HTTP (provider
    /// nao-Ollama) degrada para a rota OpenAI (o Ollama aceita
    /// tools tambem la). `tools` vazio degrada ao chat normal
    /// (guarda de robustez; o caller nao deve).
    pub fn chat_tools(
        &self,
        stage: &str,
        request_id: &str,
        messages: &[serde_json::Value],
        tools: &[serde_json::Value],
    ) -> Result<ChatOutTools> {
        if !self.breaker.allow(stage) {
            return Err(anyhow!(
                "circuit breaker aberto ({stage}): a dependencia esta \
em cooldown (5.1); a resposta degrada para o grafo"
            ));
        }
        let res = self.chat_tools_attempt(stage, request_id, messages, tools);
        let res = match res {
            Ok(o) => Ok(o),
            Err(e) => {
                let cls = error_class(&e);
                if cls.starts_with("timeout") || cls.starts_with("connect") {
                    // o mesmo retry com jitter do chat (nunca 4xx)
                    let jitter_ms = 500u64 + rand::thread_rng().gen_range(0..1000);
                    std::thread::sleep(Duration::from_millis(jitter_ms));
                    self.chat_tools_attempt(stage, request_id, messages, tools)
                } else {
                    Err(e)
                }
            }
        };
        if res.is_ok() {
            self.breaker.on_success(stage);
        } else {
            self.breaker.on_failure(stage);
        }
        res
    }

    /// uma tentativa com tools: nativo (Ollama) -> erro HTTP
    /// degrada para a rota OpenAI (timeouts/ligacao NAO degradam:
    /// o wrapper ja faz o retry com jitter)
    fn chat_tools_attempt(
        &self,
        stage: &str,
        request_id: &str,
        messages: &[serde_json::Value],
        tools: &[serde_json::Value],
    ) -> Result<ChatOutTools> {
        match self.chat_tools_native(stage, request_id, messages, tools) {
            Ok(o) => Ok(o),
            Err(e) => {
                let cls = error_class(&e);
                if cls.starts_with("timeout") || cls.starts_with("connect") {
                    Err(e)
                } else {
                    self.chat_tools_openai(stage, request_id, messages, tools)
                }
            }
        }
    }

    /// endpoint nativo do Ollama (/api/chat) com tools + think:false
    fn chat_tools_native(
        &self,
        stage: &str,
        request_id: &str,
        messages: &[serde_json::Value],
        tools: &[serde_json::Value],
    ) -> Result<ChatOutTools> {
        let base = self.base_url.trim_end_matches('/');
        let base = base.strip_suffix("/v1").unwrap_or(base);
        let body = json!({
            "model": self.model,
            "messages": messages,
            "tools": tools,
            "stream": false,
            "think": false,
            "options": {
                "temperature": 0.0,
                "num_ctx": self.context_length,
                "num_predict": self.max_tokens
            }
        });
        let t0 = Instant::now();
        let hash = hash8(&body.to_string());
        let chars = messages_chars(messages);
        let res: Result<J> = self
            .client
            .post(format!("{base}/api/chat"))
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .map_err(|e| anyhow!("{e}"))
            .and_then(|r| r.error_for_status().map_err(|e| anyhow!("{e}")))
            .and_then(|r| r.json::<J>().map_err(|e| anyhow!("{e}")));
        let latency_ms = t0.elapsed().as_millis() as u64;
        match res {
            Ok(v) => {
                let msg = &v["message"];
                let text = msg["content"]
                    .as_str()
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                let tool_calls = parse_tool_calls(msg);
                if tool_calls.is_empty() && text.trim().is_empty() {
                    self.record(stage, request_id, &hash, chars, latency_ms, false, 0, 0, Some("nativo tools: vazio".to_string()));
                    Err(anyhow!("LLM tools: resposta vazia (nativo)"))
                } else {
                    let out = ChatOutTools {
                        prompt_tokens: v["prompt_eval_count"].as_u64().unwrap_or(0),
                        completion_tokens: v["eval_count"].as_u64().unwrap_or(0),
                        text,
                        tool_calls,
                    };
                    self.record(stage, request_id, &hash, chars, latency_ms, true, out.prompt_tokens, out.completion_tokens, None);
                    Ok(out)
                }
            }
            Err(e) => {
                let cls = error_class(&e);
                self.record(stage, request_id, &hash, chars, latency_ms, false, 0, 0, Some(format!("nativo tools: {cls}")));
                Err(e)
            }
        }
    }

    /// rota OpenAI-compativel com tools (o formato tool_calls e o
    /// mesmo: id + function.name + function.arguments)
    fn chat_tools_openai(
        &self,
        stage: &str,
        request_id: &str,
        messages: &[serde_json::Value],
        tools: &[serde_json::Value],
    ) -> Result<ChatOutTools> {
        let body = json!({
            "model": self.model,
            "messages": messages,
            "tools": tools,
            "temperature": 0.0,
            "options": {
                "num_ctx": self.context_length,
                "num_predict": self.max_tokens
            }
        });
        let t0 = Instant::now();
        let hash = hash8(&body.to_string());
        let chars = messages_chars(messages);
        let res: Result<J> = self
            .client
            .post(format!("{}/chat/completions", self.base_url))
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .map_err(|e| anyhow!("{e}"))
            .and_then(|r| r.error_for_status().map_err(|e| anyhow!("{e}")))
            .and_then(|r| r.json::<J>().map_err(|e| anyhow!("{e}")));
        let latency_ms = t0.elapsed().as_millis() as u64;
        match res {
            Ok(v) => {
                let msg = &v["choices"][0]["message"];
                let text = msg["content"]
                    .as_str()
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                let tool_calls = parse_tool_calls(msg);
                if tool_calls.is_empty() && text.trim().is_empty() {
                    self.record(stage, request_id, &hash, chars, latency_ms, false, 0, 0, Some("openai tools: vazio".to_string()));
                    Err(anyhow!("LLM tools: resposta vazia (openai)"))
                } else {
                    let out = ChatOutTools {
                        prompt_tokens: v["usage"]["prompt_tokens"].as_u64().unwrap_or(0),
                        completion_tokens: v["usage"]["completion_tokens"].as_u64().unwrap_or(0),
                        text,
                        tool_calls,
                    };
                    self.record(stage, request_id, &hash, chars, latency_ms, true, out.prompt_tokens, out.completion_tokens, None);
                    Ok(out)
                }
            }
            Err(e) => {
                let cls = error_class(&e);
                self.record(stage, request_id, &hash, chars, latency_ms, false, 0, 0, Some(format!("openai tools: {cls}")));
                Err(e)
            }
        }
    }

    /// Conversa que espera JSON na resposta; parse tolerante (o kernel
    /// pode responder com cercas de codigo). A falha de parse tambem e
    /// registada (classe "parse"): e ali que o 8B mostra a sua
    /// inconsistencia.
    pub fn chat_json(
        &self,
        stage: &str,
        request_id: &str,
        system: &str,
        user: &str,
        no_think: bool,
    ) -> Result<J> {
        let out = self.chat(stage, request_id, system, user, no_think)?;
        match parse_json(&out.text) {
            Ok(v) => Ok(v),
            Err(e) => {
                if let Some(log) = &self.log {
                    log.record(&CallRecord {
                        ts: now_ms(),
                        request_id: request_id.to_string(),
                        stage: format!("{stage}-parse"),
                        prompt_hash: String::new(),
                        user_chars: user.len() as u64,
                        latency_ms: 0,
                        success: false,
                        prompt_tokens: 0,
                        completion_tokens: 0,
                        error: Some("parse".to_string()),
                    });
                }
                Err(e)
            }
        }
    }

    fn record(
        &self,
        stage: &str,
        request_id: &str,
        hash: &str,
        user_chars: u64,
        latency_ms: u64,
        success: bool,
        pt: u64,
        ct: u64,
        error: Option<String>,
    ) {
        if let (Some(log), Some(ops)) = (&self.log, &self.ops) {
            log.record(&CallRecord {
                ts: now_ms(),
                request_id: request_id.to_string(),
                stage: stage.to_string(),
                prompt_hash: hash.to_string(),
                user_chars,
                latency_ms,
                success,
                prompt_tokens: pt,
                completion_tokens: ct,
                error,
            });
            ops.record(stage, success, latency_ms);
        }
    }
}

/// 3.8 (plano RAG): liveness do kernel no arranque — verificar que o
/// modelo esperado esta de facto a correr e falhar ALTO com o nome
/// esperado se faltar (um daemon sem kernel so responde "Nao sei"
/// para sempre, e o user tem de saber isso de imediato). Ollama:
/// GET {root}/api/tags; fallback (endpoint OpenAI qualquer):
/// GET {base}/models.
pub fn check(base_url: &str, model: &str, api_key: &str) -> Result<()> {
    let client = Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;
    let base = base_url.trim_end_matches('/');
    let root = base.strip_suffix("/v1").unwrap_or(base);
    // 1. Ollama (nativo): a lista de nomes e a que o user ve no
    //    `ollama list`
    if let Ok(r) = client.get(format!("{root}/api/tags")).send() {
        if r.status().is_success() {
            if let Ok(v) = r.json::<J>() {
                let names: Vec<String> = v["models"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|m| m["name"].as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default();
                // Ollama lista "nome:tag" (ex.: nous-qwen3-8b:latest);
                // o config tem o nome base — compara o base
                let found = names.iter().any(|n| {
                    let base = n.split(':').next().unwrap_or(n);
                    base == model || n == model || n.ends_with(&format!("/{model}"))
                });
                if found {
                    return Ok(());
                }
                anyhow::bail!(
                    "kernel nao encontrado: esperado '{model}' no Ollama \
({root}); disponiveis: {}",
                    names.join(", ").chars().take(300).collect::<String>()
                );
            }
        }
    }
    // 2. Fallback: lista de modelos do endpoint OpenAI
    let r: Result<J> = client
        .get(format!("{base}/models"))
        .bearer_auth(api_key)
        .send()
        .map_err(|e| anyhow!("{e}"))
        .and_then(|r| r.error_for_status().map_err(|e| anyhow!("{e}")))
        .and_then(|r| r.json::<J>().map_err(|e| anyhow!("{e}")));
    match r {
        Ok(v) => {
            let ids: Vec<String> = v["data"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|m| m["id"].as_str().map(|s| s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let found = ids.iter().any(|n| {
                let base = n.split(':').next().unwrap_or(n);
                base == model || n == model
            });
            if found {
                return Ok(());
            }
            anyhow::bail!(
                "kernel nao encontrado: esperado '{model}' em {base}; \
disponiveis: {}",
                ids.join(", ").chars().take(300).collect::<String>()
            );
        }
        Err(e) => anyhow::bail!("kernel inacessivel em {base}: {e}"),
    }
}

/// 5.7: os chars de conteudo das mensagens (o campo `user_chars`
/// da telemetria nas chamadas com tools; a mesma medida do chat:
/// so o texto, nunca o tool schema).
fn messages_chars(messages: &[serde_json::Value]) -> u64 {
    messages
        .iter()
        .filter_map(|m| m.get("content").and_then(|c| c.as_str()).map(|s| s.len() as u64))
        .sum()
}

/// sha256 do prompt system, primeiro 8 hex — agrupa chamadas por
/// template sem registar conteudo sensivel.
fn hash8(s: &str) -> String {
    let mut h = Sha256::new();
    h.update(s.as_bytes());
    let d = h.finalize();
    format!("{:02x}{:02x}{:02x}{:02x}", d[0], d[1], d[2], d[3])
}

/// Classe de erro (para o tracker e o log): timeout | connect | http |
/// other — com a mensagem (200 chars) para forense.
fn error_class(e: &anyhow::Error) -> String {
    let m = e.to_string();
    let low = m.to_lowercase();
    let c = if m.contains("timeout") || low.contains("timed out") {
        "timeout"
    } else if low.contains("connect") || low.contains("dns") {
        "connect"
    } else if m.contains("status") || low.contains("http") {
        "http"
    } else {
        "other"
    };
    format!("{c} ({})", m.chars().take(200).collect::<String>())
}

pub fn parse_json(text: &str) -> Result<J> {
    let t = text.trim();
    if let Ok(v) = serde_json::from_str::<J>(t) {
        return Ok(v);
    }
    for (open, close) in [('{', '}'), ('[', ']')] {
        if let (Some(a), Some(b)) = (t.find(open), t.rfind(close)) {
            if b > a {
                if let Ok(v) = serde_json::from_str::<J>(&t[a..=b]) {
                    return Ok(v);
                }
            }
        }
    }
    let preview: String = t.chars().take(200).collect();
    anyhow::bail!("LLM: resposta nao e JSON valido: {preview}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash8_estavel_e_curto() {
        let a = hash8("ola mundo");
        let b = hash8("ola mundo");
        let c = hash8("ola mundo!");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.len(), 8);
    }

    #[test]
    fn parse_json_tolerante() {
        let v = parse_json("{\"a\": 1}").unwrap();
        assert_eq!(v["a"], 1);
        let v = parse_json("```json\n{\"a\": 2}\n```").unwrap();
        assert_eq!(v["a"], 2);
        assert!(parse_json("nada de json").is_err());
    }

    #[test]
    fn parse_tool_calls_objeto_e_string() {
        // formato nativo do Ollama (arguments = objeto)
        let v = serde_json::json!({
            "tool_calls": [
                {"id": "c1", "function": {"name": "web_fetch", "arguments": {"url": "https://x"}}}
            ]
        });
        let ts = parse_tool_calls(&v);
        assert_eq!(ts.len(), 1);
        assert_eq!(ts[0].name, "web_fetch");
        assert_eq!(ts[0].arguments["url"], "https://x");

        // arguments como string JSON (o 8B por vezes)
        let v2 = serde_json::json!({
            "tool_calls": [
                {"id": "c2", "function": {"name": "memoria_procurar", "arguments": "{\"consulta\": \"oi\"}"}}
            ]
        });
        let ts2 = parse_tool_calls(&v2);
        assert_eq!(ts2[0].arguments["consulta"], "oi");
    }

    #[test]
    fn parse_tool_calls_tolerante_com_lixo() {
        // sem tool_calls
        assert!(parse_tool_calls(&serde_json::json!({"content": "oi"})).is_empty());
        // arguments lixo -> {}
        let v = serde_json::json!({
            "tool_calls": [
                {"function": {"name": "x", "arguments": "nao-e-json"}},
                {"function": {}},
                {"function": {"name": "y"}}
            ]
        });
        let ts = parse_tool_calls(&v);
        // "x" e "y" ficam (nome valido); o meio (sem nome) cai
        assert_eq!(ts.len(), 2);
        assert_eq!(ts[0].name, "x");
        assert_eq!(ts[0].arguments, serde_json::json!({}));
        assert_eq!(ts[1].name, "y");
        assert_eq!(ts[1].arguments, serde_json::json!({}));
    }
}
