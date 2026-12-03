use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::PathBuf;

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    pub llm: LlmConfig,
    #[serde(default)]
    pub policy: Policy,
    #[serde(default)]
    pub api: ApiConfig,
    #[serde(default)]
    pub idle: IdleConfig,
    /// gates v5: nivel 1 do user (config), aplicados em codigo
    #[serde(default)]
    pub gates: crate::gates::GatesConfig,
    /// fase 1 (plano RAG): medicao da acuracia (golden set + eval)
    #[serde(default)]
    pub eval: EvalConfig,
    /// fase 5 (plano RAG): guardrails mecanicos (breaker, bounded,
    /// doom-loop, ritmo do sono) + 6.6 (modelo de embeds)
    #[serde(default)]
    pub guardrails: GuardrailsConfig,
    /// fase 8: modelo upstream do proxy de agente (o Nous apresenta-se
    /// como modelo ao OpenCode e faz proxy para este). None = sem
    /// proxy; o daemon fica so com o oraculo local
    #[serde(default)]
    pub upstream: Option<UpstreamConfig>,
    /// build 5.7: servidores MCP (transporte stdio: o daemon arranca
    /// os processos e expoe as ferramentas ao kernel). Vazio = sem
    /// MCP (o daemon segue so com as ferramentas builtin)
    #[serde(default)]
    pub mcp: crate::mcp::McpConfig,
    /// build 5.8: orquestracao do chat (ruteio local/upstream).
    /// Ausente = defeitos (routing ON)
    #[serde(default)]
    pub chat: ChatConfig,
    /// build 5.10: a politica da tool de shell (executar). `allow`
    /// = os prefixos de programa que correm SEM pedir; o resto
    /// pergunta ao user (s/n/sempre). Defeito conservador: git/cargo
    #[serde(default)]
    pub shell: ShellConfig,
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,
}

/// build 5.8: a orquestracao do chat (o kernel local decide a rota).
/// O trabalho complexo vai pela MESMA rota de proxy dos agentes
/// (um proxy, N consumidores); o resto fica no oraculo local
/// (disciplina epistemica em codigo). routing OFF = tudo local
/// (comportamento do 5.7, byte a byte)
#[derive(Debug, Clone, Deserialize)]
pub struct ChatConfig {
    #[serde(default = "default_chat_routing")]
    pub routing: bool,
    /// 5.12 (P1.3): o teto de rodadas de ferramentas do loop de
    /// coding (defeito 8; clampado 2..=12 no daemon — bounded)
    // alias: configs antigos (5.14 e antes) usam o nome pt
    #[serde(default = "default_chat_rodadas", alias = "rodadas")]
    pub rounds: u32,
    /// 5.12 (P2.5): review de edicoes (a approval do opencode/codex,
    /// opcional): true = a TUI mostra o diff ANTES de cada
    /// escrever/editar e pergunta s/n. Desligado por defeito: o
    /// padrao continua rapido (o diff/revert por ask ja da o
    /// safety net; o executar ja pede autorizacao)
    #[serde(default, alias = "revisao_edicoes")]
    pub edit_review: bool,
}

impl Default for ChatConfig {
    fn default() -> Self {
        Self {
            routing: true,
            rounds: 8,
            edit_review: false,
        }
    }
}

fn default_chat_routing() -> bool {
    true
}

fn default_chat_rodadas() -> u32 {
    8
}

/// build 5.10 (A3): a tool de shell executa no CWD do user. O
/// `allow` lista os PREFIXOS de programa (o 1o token: git, cargo,
/// npm, ...) que correm sem pedir; qualquer outro programa PERGUNTA
/// ao user antes (s=uma vez, sempre, N). O "sempre" persiste em
/// data/shell-always.json (fora do config: e um estado de uso, nao
/// configuracao)
#[derive(Debug, Clone, Deserialize)]
pub struct ShellConfig {
    #[serde(default = "default_shell_allow")]
    pub allow: Vec<String>,
}

impl Default for ShellConfig {
    fn default() -> Self {
        Self {
            allow: default_shell_allow(),
        }
    }
}

fn default_shell_allow() -> Vec<String> {
    // conservador: as ferramentas do coding agent diario (leitura e
    // build, sem rede nem escrita arbitraria). 5.13 (fix, MEDIDO do
    // user): os programas inofensivos entram na lista por defeito —
    // os comandos de LEITURA/Saida (builtins do cmd + os GNU do
    // Git for Windows) deixam de pedir; executar/rede/apagar
    // (powershell, iex, curl, rm, del, for, ...) NUNCA entra aqui
    vec![
        "git".into(),
        "cargo".into(),
        "echo".into(),
        "type".into(),
        "cat".into(),
        "head".into(),
        "tail".into(),
        "dir".into(),
        "ls".into(),
        "wc".into(),
        "grep".into(),
        "findstr".into(),
        "sort".into(),
        "tree".into(),
        "where".into(),
    ]
}

/// fase 8: o modelo upstream do proxy (compativel OpenAI). A chave
/// API NUNCA vai em ficheiro: o config nomeia a variavel de ambiente.
#[derive(Debug, Clone, Deserialize)]
pub struct UpstreamConfig {
    pub base_url: String,
    pub model: String,
    /// nome da variavel de ambiente que guarda a API key
    pub api_key_env: String,
    /// timeout por tentativa (segundos) — respostas longas de agente
    #[serde(default = "default_upstream_timeout")]
    pub timeout_secs: u64,
    /// campos extra do corpo do pedido (completam o que o cliente
    /// nao enviou; ex.: chat_template_kwargs)
    #[serde(default)]
    pub body: Option<serde_json::Value>,
    /// 8: variantes do modelo (ex.: "deep" = thinking on). O OpenCode
    /// envia o campo "variant" e o proxy mapeia para o body
    /// correspondente. None = sem variantes (usa body fixo)
    #[serde(default)]
    pub variants: Option<std::collections::HashMap<String, serde_json::Value>>,
    /// 8: deteção automatica de complexidade (heuristica simples):
    /// se a ultima mensagem user for longa (>300 chars) ou tiver
    /// keywords de complexidade ("por que", "porque", "analisar",
    /// "debug", "arquitetura", "otimizar"), usa a variante "deep"
    /// (thinking on). So se variants estiver definido
    #[serde(default)]
    pub auto_variant: bool,
    /// build 3: auto mode do router de modelos. OFF (defeito) =
    /// sempre o modelo preferido (comportamento atual, determinista);
    /// ON = o proxy rota por actividade (ver Capabilities) com
    /// fallback para o proximo modelo sadio. O desenho e
    /// provider-agnostico (qualquer endpoint OpenAI-compativel).
    #[serde(default)]
    pub auto_model: bool,
    /// build 3: capacidades declaradas. A API do provider NAO expoe
    /// o que cada modelo sabe (verificado no GET /models: so id e
    /// nome) — por isso as capacidades vivem aqui, parameterizaveis,
    /// e crescem com o catalogo. O auto-routing NUNCA usa modelos
    /// nao declarados (o catalogo tem modelos nao chat: embeds,
    /// rerankers, ASR).
    #[serde(default)]
    pub capabilities: Capabilities,
}

/// build 3: o que cada familia de modelos sabe fazer (declarado pelo
/// dono do config; nomes tal como no GET /models do provider).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Capabilities {
    /// modelos que entendem imagens (uma requisicao com imagem so
    /// vai para um destes)
    #[serde(default)]
    pub visao: Vec<String>,
    /// modelos rapidos/leves para requisicoes basicas (cumprimentos,
    /// perguntinhas)
    #[serde(default)]
    pub rapido: Vec<String>,
    /// build 5.8: modelos com suporte a tool calling (o loop de
    /// ferramentas do chat so lhes e exposto). Vazio = o preferred
    /// decide (o mesmo criterio do visao: sem declaracao, o modelo
    /// diario). MEDIDO: o Mistral-Small-24B (vLLM) devolve 400 a
    /// "auto" tool choice (sem --enable-auto-tool-choice) — enviar
    /// tools a quem nao suporta gasta a chamada e abre o fallback
    #[serde(default)]
    pub tools: Vec<String>,
}

fn default_upstream_timeout() -> u64 {
    300
}

/// fase 5 (plano RAG): guardrails mecanicos — tudo deterministico,
/// zero LLM. O travamento silencioso do Ollama deixa de ser mistério
/// e passa a ser evento contado.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct GuardrailsConfig {
    /// 5.1: falhas seguidas que abrem o circuit breaker
    pub breaker_threshold: u32,
    /// 5.1: cooldown do breaker aberto (segundos) antes da probe
    pub breaker_cooldown_secs: u64,
    /// 5.2: timeout por tentativa LLM (segundos); a resposta de um
    /// pedido e a soma de no maximo 2 tentativas (1 retry)
    pub llm_timeout_secs: u64,
    /// 5.4: intervalo minimo entre chamadas LLM dentro de um sono
    /// (segundos; 0 desliga o ritmo)
    pub sleep_llm_min_interval_secs: f64,
    /// 6.6: modelo de embeds locais (Ollama)
    pub embed_model: String,
}

impl Default for GuardrailsConfig {
    fn default() -> Self {
        Self {
            breaker_threshold: crate::guardrails::BREAKER_THRESHOLD,
            breaker_cooldown_secs: crate::guardrails::BREAKER_COOLDOWN_SECS,
            llm_timeout_secs: 30,
            sleep_llm_min_interval_secs: 1.0,
            embed_model: "nomic-embed-text".to_string(),
        }
    }
}

/// fase 1 (plano RAG): o golden set vive em data/golden.json; o eval
/// e deterministico a zero LLM, mas cada amostra e um ask REAL ao
/// kernel (por isso rodar em cada sono desliga por defeito — demora
/// minutos)
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct EvalConfig {
    /// correr o eval no fim de cada sono
    pub on_sleep: bool,
    /// K do recall@K sobre a selecao de claims
    pub top_k: usize,
}

impl Default for EvalConfig {
    fn default() -> Self {
        Self {
            on_sleep: false,
            top_k: 8,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ApiConfig {
    /// porta da API local (compativel OpenAI)
    pub port: u16,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self { port: 8642 }
    }
}

/// limiares do sono autonomo (P6) - tudo configuravel; o daemon avisa
/// no daemon.log e no stats se o buffer anda por dormir ha demasiado
/// tempo para os valores atuais
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct IdleConfig {
    /// intervalo entre verificacoes de inatividade (segundos)
    pub check_interval_secs: u64,
    /// CPU abaixo deste percentual conta como inativa
    pub cpu_max_percent: f64,
    /// RAM livre acima deste percentual conta como disponivel
    pub ram_free_min_percent: f64,
    /// inatividade sustentada necessaria para dormir (minutos)
    pub idle_for_minutes: u64,
    /// maximo de entradas RAW processadas por sono
    pub sleep_max_entries: usize,
    /// horas de buffer por dormir antes de avisar o user
    pub warn_stale_hours: u64,
    /// passo 7 (Q17): apos cada sono com sucesso, mover as entradas
    /// processadas para raw-archive.jsonl (o buffer fica so com o
    /// pendente). O arquivo e local; retencao maxima e sanitizacao
    /// continuam em aberto na pergunta 17
    #[serde(default = "default_archive_raw")]
    pub archive_raw: bool,
    /// 3.1 (plano RAG): teto de chamadas LLM por sono — o restante
    /// fica pendente para o proximo sono (o cursor so avanca pelo
    /// prefixo processado)
    #[serde(default = "default_max_llm_calls")]
    pub max_llm_calls: u64,
    /// 3.1: teto de consolidacoes (duplicates com alvo) por sono
    #[serde(default = "default_max_merges")]
    pub max_merges: u64,
    /// 3.1: teto de invalidacoes (supersedes / contradicts com alvo)
    /// por sono — o sono NAO deve limpar o grafo de uma vez
    #[serde(default = "default_max_invalidations")]
    pub max_invalidations: u64,
}

impl Default for IdleConfig {
    fn default() -> Self {
        Self {
            check_interval_secs: 60,
            cpu_max_percent: 25.0,
            ram_free_min_percent: 40.0,
            idle_for_minutes: 10,
            sleep_max_entries: 50,
            warn_stale_hours: 12,
            archive_raw: true,
            max_llm_calls: 300,
            max_merges: 50,
            max_invalidations: 25,
        }
    }
}

fn default_archive_raw() -> bool {
    true
}

fn default_max_llm_calls() -> u64 {
    300
}

fn default_max_merges() -> u64 {
    50
}

fn default_max_invalidations() -> u64 {
    25
}

#[derive(Debug, Clone, Deserialize)]
pub struct LlmConfig {
    pub base_url: String,
    pub model: String,
    pub api_key_env: String,
    /// chave direta no config (o config.toml e gitignored);
    /// se ausente, usa a variavel de ambiente api_key_env
    #[serde(default)]
    pub api_key: Option<String>,
    /// contexto (num_ctx) pedido ao LLM por requisicao. O kernel
    /// qwen3:8b por defeito so tem 4096: com o prompt cheio de
    /// claims + o "pensar" do modelo, o Ollama TRAVA (nao da erro).
    /// 8192 da margem para centenas de claims.
    #[serde(default = "default_context_length")]
    pub context_length: u32,
    /// teto de tokens da geracao (num_predict). O qwen3 "pensa" antes
    /// de responder e, em algumas perguntas, o raciocinio entra em
    /// loop e come todo o contexto (Ollama trava). O teto limita o
    // raciocinio sem prejudicar respostas curtas (JSON de extracao,
    // classificacao ou uma frase de conversa).
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
}

fn default_context_length() -> u32 {
    8192
}

fn default_max_tokens() -> u32 {
    2048
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Policy {
    /// score a partir do qual uma claim e "verified"
    pub verify_threshold: f64,
}

impl Default for Policy {
    fn default() -> Self {
        Self { verify_threshold: 0.7 }
    }
}

fn default_data_dir() -> PathBuf {
    PathBuf::from("data")
}

/// build 4: o lar do config no modo instalado (por user, sem
/// administradores): %LOCALAPPDATA%\Nous
pub fn installed_home() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Nous"))
}

/// build 4: onde o `nous install` cola o exe (junto do lar do
/// config, na convencao por-user do Windows)
pub fn installed_exe_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Programs").join("nous"))
}

impl Config {
    pub fn load(path: &str) -> Result<Self> {
        // build 4: dois modos — dev (./config.toml no CWD, como
        // antes) e instalado (%LOCALAPPDATA%\Nous\config.toml,
        // valido de qualquer diretorio). O CWD tem prioridade:
        // quem trabalha no repo nao muda de comportamento
        let p = PathBuf::from(path);
        let used = if p.exists() {
            p
        } else if let Some(inst) = installed_home().map(|h| h.join("config.toml")) {
            if inst.exists() {
                inst
            } else {
                anyhow::bail!(
                    "config nao encontrado: nem {path} no diretorio actual \
nem {} no modo instalado — roda `nous install` ou copia \
config.example.toml para config.toml",
                    inst.display()
                );
            }
        } else {
            anyhow::bail!("config nao encontrado: {path} (copia config.example.toml para config.toml)");
        };
        let text = std::fs::read_to_string(&used)
            .with_context(|| format!("config ilegivel: {}", used.display()))?;
        let mut cfg: Config = toml::from_str(&text).context("config.toml invalido")?;
        // build 4: um data_dir RELATIVO resolve sempre junto do
        // ficheiro de config (no modo instalado o grafo e os dados
        // vivem em %LOCALAPPDATA%\Nous, nunca no CWD aleatorio; no
        // modo dev o parent e vazio e o ./data do CWD mantem-se)
        if cfg.data_dir.is_relative() {
            if let Some(dir) = used.parent() {
                if !dir.as_os_str().is_empty() {
                    cfg.data_dir = dir.join(&cfg.data_dir);
                }
            }
        }
        Ok(cfg)
    }

    pub fn api_key(&self) -> Result<String> {
        if let Some(k) = &self.llm.api_key {
            if !k.is_empty() {
                return Ok(k.clone());
            }
        }
        std::env::var(&self.llm.api_key_env)
            .with_context(|| format!("variavel de ambiente {} nao definida (ou coloca api_key no config.toml)", self.llm.api_key_env))
    }
}

#[cfg(test)]
mod tests {
    use super::default_shell_allow;

    // 5.13 (fix, MEDIDO do user): os programas inofensivos entram na
    // allowlist por defeito (os compostos "git log && echo ---"
    // deixam de pedir) — mas executar/rede/apagar NUNCA entra
    #[test]
    fn allowlist_por_defeito_inclui_leitura_e_exclui_o_perigoso() {
        let a = default_shell_allow();
        for p in [
            "git", "cargo", "echo", "type", "cat", "head", "tail", "dir",
            "ls", "wc", "grep", "findstr", "sort", "tree", "where",
        ] {
            assert!(
                a.iter().any(|x| x.eq_ignore_ascii_case(p)),
                "falta o inofensivo {p}"
            );
        }
        for p in [
            "powershell", "iex", "curl", "wget", "rm", "del", "for",
            "node", "python", "more", "pause",
        ] {
            assert!(
                !a.iter().any(|x| x.eq_ignore_ascii_case(p)),
                "o perigoso {p} nao pode estar no defeito"
            );
        }
    }
}
