use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::PathBuf;

#[derive(Debug, Clone, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub policy: Policy,
    #[serde(default)]
    pub api: ApiConfig,
    #[serde(default)]
    pub idle: IdleConfig,
    /// gates v5: level 1 of the user (config), applied in code
    #[serde(default)]
    pub gates: crate::gates::GatesConfig,
    /// phase 1 (RAG plan): accuracy measurement (golden set + eval)
    #[serde(default)]
    pub eval: EvalConfig,
    /// phase 5 (RAG plan): mechanical guardrails (breaker, bounded,
    /// doom loop, sleep rhythm) + 6.6 (embed model)
    #[serde(default)]
    pub guardrails: GuardrailsConfig,
    /// 2026-12-20: the BRAIN (REQUIRED). The local kernel (Ollama)
    /// was removed — the daemon uses the upstream exclusively: the
    /// proxy presents "nous" to the clients, and the memory
    /// (ask/extract/classify/compaction), the sleep and the eval all
    /// call through it. Without it the daemon refuses to start
    pub upstream: UpstreamConfig,
    /// 2026-12-20: the embed endpoint (OPTIONAL — absent = pure
    /// lexical retrieval, the fail-soft path)
    #[serde(default)]
    pub embed: Option<EmbedConfig>,
    /// 5.37: the model providers ([[provider]]: name, base_url,
    /// api_key_env, monthly_token_limit). A model is "<name>/<id>";
    /// a bare id belongs to the provider serving [upstream]. Empty =
    /// the [upstream] alone (the pre-5.37 behavior)
    #[serde(default, rename = "provider")]
    pub providers: Vec<crate::providers::ProviderConfig>,
    /// build 5.7: MCP servers (stdio transport: the daemon starts
    /// the processes and exposes the tools to the brain). Empty = no
    /// MCP (the daemon continues with only the builtin tools)
    #[serde(default)]
    pub mcp: crate::mcp::McpConfig,
    /// build 5.8: chat orchestration (routing: the proxy for the
    /// heavy work, the direct ask for the rest). Absent = default
    /// (routing ON)
    #[serde(default)]
    pub chat: ChatConfig,
    /// build 5.10: policy of the shell (exec) tool. `allow`
    /// = the program prefixes that run WITHOUT asking; the rest
    /// asks the user (y/n/always). Conservative default: git/cargo
    #[serde(default)]
    pub shell: ShellConfig,
    /// 6.4b: the finances' config moved to the financas plugin (the
    /// plugin reads [financas].sync_minutes from the config file
    /// directly — the plugin owns the financial domain)
    /// 5.18: the Cloudflare tunnel (the phone's door) — the daemon
    /// manages cloudflared as a child process (cross-platform).
    /// Absent / no token file = no tunnel (the daemon continues
    /// without it, fail-soft)
    #[serde(default)]
    pub tunnel: TunnelConfig,
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,
    /// build 5.15 (phase 4): the UI's language — what the USER sees
    /// (TUI, REPL, the daemon's messages). "en" (default) or "pt"; the
    /// code, the logs and the data never change with it
    #[serde(default)]
    pub linguagem: LinguagemConfig,
    /// 5.41: the notification channel — a webhook the daemon calls
    /// when something important happens (tuning, quota, errors).
    /// Absent / empty url = no channel (the panel's alerts carry
    /// the message; the log keeps it)
    #[serde(default)]
    pub notify: Option<NotifyConfig>,
    /// 5.53: the daemon's self-update (the `self_update` tool).
    /// `src` = the source dir that builds the daemon (the one with
    /// Cargo.toml). Absent / empty = the tool is not configured (a
    /// clean error tells the user how to set it). Never hardcoded:
    /// a dev machine points it at the working tree; a machine
    /// without a source dir leaves it off
    #[serde(default)]
    pub self_update: SelfUpdateConfig,
}

/// 5.53: [self_update] — the daemon's own rebuild. `src` is the
/// source dir (the one holding the daemon's Cargo.toml). The tool
/// runs `cargo build --release` there, backs up the running binary,
/// deploys the new one, probes /health (the [api] port), and rolls
/// back automatically if the new daemon never comes up
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct SelfUpdateConfig {
    pub src: String,
}

/// 5.41: [notify] — the webhook the daemon calls for important
/// events. `url` = the endpoint (Telegram Bot API, WhatsApp
/// webhook, or any HTTP). `header_name` + `header_value` = an
/// optional auth header (e.g. "Authorization" + "Bearer <token>").
/// Empty url = no channel (fail-soft: the message stays in the
/// log + the panel's alerts). 5.47: `payload` = the body's
/// template (the channel's own format: the placeholders
/// {mensagem} {kind} {ts}; empty = the house's default JSON);
/// `email_to` = the weekly report's email recipient (the gmail
/// MCP sends it; empty = no email); `targets` = the named
/// channels the assistant sends to on request (docs/notify.md)
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct NotifyConfig {
    pub url: String,
    pub header_name: String,
    pub header_value: String,
    /// 5.47: the body's template (the channel's format). The
    /// placeholders {mensagem} {kind} {ts} are replaced (the text
    /// ones JSON-escaped, so a JSON template stays valid)
    pub payload: String,
    /// 5.47: the weekly report's email recipient (the gmail MCP's
    /// send_message sends it). Empty = no email (the channel only)
    pub email_to: String,
    /// 5.47: the MCP server that sends the report's email (the
    /// empty default = "gmail") and the tool to call (the empty
    /// default = "send_message") — config-driven, no hardcode
    pub email_server: String,
    pub email_tool: String,
    /// 5.47: the named channels — the assistant sends to them on
    /// request (the notify tool's `para`: "envia X para Y")
    pub targets: Vec<NotifyTarget>,
    /// 5.49: the DEFAULT channel's secret file (same rule as the
    /// targets: imported into the vault as `notify:default` and
    /// deleted; the send substitutes `{secret}`)
    pub token_file: String,
}

/// 5.47: one named channel ([notify.target]): where the assistant
/// can send a message on the user's request (a contact on
/// Telegram, WhatsApp, ...). Same shape as [notify] + the name.
/// 5.49: `token_file` = the path of the FILE holding the channel's
/// secret (a bot token, an api key): the startup migration imports
/// it into the vault (id `notify:<name>`) and deletes the file;
/// the send then substitutes `{secret}` (in the url, the header
/// and the payload) with the vault's value — the token NEVER
/// lives in the config
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct NotifyTarget {
    pub name: String,
    pub url: String,
    pub header_name: String,
    pub header_value: String,
    pub payload: String,
    pub token_file: String,
}

/// build 5.15 (phase 4): [linguagem] lingua = "pt" | "en" (default
/// "en": the UI language of a tool, like the OpenCode's; the owner
/// opts into Portuguese with lingua = "pt")
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct LinguagemConfig {
    pub lingua: String,
}

impl Default for LinguagemConfig {
    fn default() -> Self {
        Self {
            lingua: default_lingua(),
        }
    }
}

fn default_lingua() -> String {
    "en".to_string()
}

/// 6.4b: [financas] moved to the financas plugin (the plugin reads
/// sync_minutes from the config file directly)
///
/// 5.18: [tunnel] — the Cloudflare tunnel (the phone's door). The
/// daemon spawns cloudflared as a child process and keeps it alive
/// (cross-platform: the same code on Windows and on Linux).
/// `binary` = the cloudflared executable (a path, or a name looked
/// up in PATH — on a Linux install `cloudflared` is the usual
/// name). `token_file` = the tunnel's token (a file, read at start;
/// relative = against the data dir). The secret never goes into the
/// config. No token file = no tunnel (fail-soft). `metrics_port`
/// (5.20) = the LOCAL port where cloudflared exposes its own
/// metrics (the self-healing's health watch reads
/// `cloudflared_tunnel_ha_connections` from it; the port never
/// leaves the machine)
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct TunnelConfig {
    pub binary: String,
    pub token_file: String,
    #[serde(default = "default_metrics_port")]
    pub metrics_port: u16,
}

fn default_metrics_port() -> u16 {
    crate::tunnel::METRICS_PORT_DEFAULT
}

impl Default for TunnelConfig {
    fn default() -> Self {
        Self {
            binary: "cloudflared".to_string(),
            token_file: "cloudflared-nexus-token.txt".to_string(),
            metrics_port: crate::tunnel::METRICS_PORT_DEFAULT,
        }
    }
}

/// build 5.8: chat orchestration. Complex work goes through the SAME
/// proxy route as the agents (one proxy, N consumers); the rest is
/// the direct ask to the brain (memory + claims, epistemic discipline
/// in code). routing OFF = everything direct (5.7 behavior, byte
/// for byte)
#[derive(Debug, Clone, Deserialize)]
pub struct ChatConfig {
    #[serde(default = "default_chat_routing")]
    pub routing: bool,
    /// 5.12 (P1.3): cap on tool rounds of the coding loop
    /// (default 8; clamped 2..=12 in the daemon — bounded)
    // alias: old configs (5.14 and earlier) use the pt name
    #[serde(default = "default_chat_rounds", alias = "rodadas")]
    pub rounds: u32,
    /// 5.12 (P2.5): edit review (like the opencode/codex approval,
    /// optional): true = the TUI shows the diff BEFORE each
    /// write/edit and asks y/n. Off by default: the default stays
    /// fast (the diff/revert by ask already gives the safety net;
    /// exec already asks for authorization)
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

fn default_chat_rounds() -> u32 {
    8
}

/// build 5.10 (A3): the shell tool runs in the user's CWD. `allow`
/// lists the PREFIXES of programs (the 1st token: git, cargo, npm,
/// ...) that run without asking; any other program ASKS the user
/// before (once, always, N). "always" persists in
/// data/shell-always.json (outside the config: it is a usage state, not
/// configuration)
#[derive(Debug, Clone, Deserialize)]
pub struct ShellConfig {
    #[serde(default = "default_shell_allow")]
    pub allow: Vec<String>,
    /// 5.71: no output byte for this long (SECONDS) = the command is
    /// stalled: the daemon kills the whole tree and the model
    /// receives the error (partial output + how to recover:
    /// background=true, split, or ask the user). OUTPUT is the
    /// signal, not the clock: a backup that prints progress for 2
    /// hours is never cut; the 2026-12-22 defect was a command
    /// silent for 76 minutes that nobody could see or stop
    #[serde(default = "default_shell_stall_secs")]
    pub stall_secs: u64,
    /// 5.71: the ABSOLUTE foreground cap (seconds). The backstop
    /// for a command that never stops producing output (a broken
    /// retry loop): after the cap the tree is killed and the model
    /// is told the job belongs in background=true. Generous on
    /// purpose — long jobs that progress are normal and legal
    #[serde(default = "default_shell_cap_secs")]
    pub cap_secs: u64,
}

impl Default for ShellConfig {
    fn default() -> Self {
        Self {
            allow: default_shell_allow(),
            stall_secs: default_shell_stall_secs(),
            cap_secs: default_shell_cap_secs(),
        }
    }
}

/// 5.71: the stall default (5 min of silence). A command that has
/// not said anything in 5 min is indistinguishable from a dead one;
/// the correct pattern for long jobs is background=true (the tool's
/// description + the STALLED error tell the model)
fn default_shell_stall_secs() -> u64 {
    300
}
/// 5.71: the cap default (4 h). A foreground command that has been
/// producing output for 4 straight hours is a job that should run
/// in the background — the kill is a nudge, not a punishment
fn default_shell_cap_secs() -> u64 {
    4 * 3600
}

fn default_shell_allow() -> Vec<String> {
    // conservative: the daily coding agent tools (reading and
    // building, no network nor arbitrary writes). 5.13 (fix, MEASURED from the
    // user): harmless programs enter the list by default — the
    // READING/output commands (cmd builtins + the GNU ones from
    // Git for Windows) stop asking; exec/network/delete
    // (powershell, iex, curl, rm, del, for, ...) NEVER enters here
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

/// phase 8: upstream model of the proxy (OpenAI-compatible). The API
/// key NEVER goes in a file: the config names the environment variable.
#[derive(Debug, Clone, Deserialize)]
pub struct UpstreamConfig {
    pub base_url: String,
    pub model: String,
    /// name of the environment variable that holds the API key
    pub api_key_env: String,
    /// timeout per attempt (seconds) — long agent responses
    #[serde(default = "default_upstream_timeout")]
    pub timeout_secs: u64,
    /// extra fields of the request body (complement what the client
    /// did not send; e.g.: chat_template_kwargs)
    #[serde(default)]
    pub body: Option<serde_json::Value>,
    /// 8: model variants (e.g.: "deep" = thinking on). OpenCode
    /// sends the "variant" field and the proxy maps it to the
    /// corresponding body. None = no variants (uses a fixed body)
    #[serde(default)]
    pub variants: Option<std::collections::HashMap<String, serde_json::Value>>,
    /// 8: automatic complexity detection (simple heuristic):
    /// if the last user message is long (>300 chars) or has
    /// complexity keywords ("por que", "porque", "analisar",
    /// "debug", "arquitetura", "otimizar"), it uses the "deep" variant
    /// (thinking on). Only if variants is defined
    #[serde(default)]
    pub auto_variant: bool,
    /// build 3: auto mode of the model router. OFF (default) =
    /// always the preferred model (current behavior, deterministic);
    /// ON = the proxy routes by activity (see Capabilities) with
    /// fallback to the next healthy model. The design is
    /// provider-agnostic (any OpenAI-compatible endpoint).
    #[serde(default)]
    pub auto_model: bool,
    /// build 3: declared capabilities. The provider API does NOT
    /// expose what each model knows (checked on GET /models: only id
    /// and name) — so capabilities live here, parameterizable, and
    /// grow with the catalog. Auto-routing NEVER uses models that are
    /// not declared (the catalog has non-chat models: embeds,
    /// rerankers, ASR).
    #[serde(default)]
    pub capabilities: Capabilities,
}

/// build 3: what each model family knows how to do (declared by the
/// config owner; names exactly as in the provider's GET /models).
#[derive(Debug, Clone, Deserialize)]
pub struct Capabilities {
    /// models that understand images (a request with an image only
    /// goes to one of these)
    #[serde(default, alias = "visao")]
    pub vision: Vec<String>,
    /// fast/light models for basic requests (greetings, small
    /// questions)
    #[serde(default, alias = "rapido")]
    pub fast: Vec<String>,
    /// build 5.8: models with tool calling support (the chat's tool
    /// loop is only exposed to them). Empty = the preferred decides
    /// (same criterion as vision: without a declaration, the everyday
    /// model). MEASURED: Mistral-Small-24B (vLLM) returns 400 to
    /// "auto" tool choice (without --enable-auto-tool-choice) — sending
    /// tools to one that does not support it wastes the call and opens the fallback
    #[serde(default)]
    pub tools: Vec<String>,
    /// 5.37: the review panel's models (the heavy tasks' reviewers,
    /// in parallel): tried FIRST, before the preferred/fast/vision
    /// ones. A model of another provider is "<provider>/<id>"
    /// (e.g. "copilot/auto")
    #[serde(default)]
    pub review: Vec<String>,
    /// the analysis models of a complex chat request (robust ones,
    /// in order): the chosen one writes a plan first, then the
    /// executor (the tools model, usually a free one) carries it out.
    /// Empty = no planning stage
    #[serde(default, alias = "plano")]
    pub plan: Vec<String>,
    /// a complex question only gets the planning stage from this
    /// many characters (a short "porque ...?" is not worth a plan)
    #[serde(default = "default_plan_min_chars")]
    pub plan_min_chars: usize,
    /// the quality/cost ratio of the ranking: value = score / (1 +
    /// cost_weight x cost tier). 0 = price ignored; higher = the free
    /// models win more often
    #[serde(default = "default_cost_weight")]
    pub cost_weight: f64,
    /// how many automatic outcomes one verdict of the user is worth
    /// (the reaction in the conversation: approved or corrected)
    #[serde(default = "default_user_weight")]
    pub user_weight: f64,
}

fn default_cost_weight() -> f64 {
    0.25
}

fn default_user_weight() -> f64 {
    3.0
}

fn default_plan_min_chars() -> usize {
    120
}

impl Default for Capabilities {
    fn default() -> Self {
        Self {
            vision: Vec::new(),
            fast: Vec::new(),
            tools: Vec::new(),
            review: Vec::new(),
            plan: Vec::new(),
            plan_min_chars: default_plan_min_chars(),
            cost_weight: default_cost_weight(),
            user_weight: default_user_weight(),
        }
    }
}

fn default_upstream_timeout() -> u64 {
    300
}

/// phase 5 (RAG plan): mechanical guardrails — everything
/// deterministic, zero LLM. A silent stall stops being a mystery
/// and becomes a counted event.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct GuardrailsConfig {
    /// 5.1: consecutive failures that open the circuit breaker
    pub breaker_threshold: u32,
    /// 5.1: cooldown of an open breaker (seconds) before the probe
    pub breaker_cooldown_secs: u64,
    /// 5.4: minimum interval between LLM calls within a sleep
    /// (seconds; 0 disables the rhythm)
    pub sleep_llm_min_interval_secs: f64,
}

impl Default for GuardrailsConfig {
    fn default() -> Self {
        Self {
            breaker_threshold: crate::guardrails::BREAKER_THRESHOLD,
            breaker_cooldown_secs: crate::guardrails::BREAKER_COOLDOWN_SECS,
            sleep_llm_min_interval_secs: 1.0,
        }
    }
}

/// phase 1 (RAG plan): the golden set lives in data/golden.json; the eval
/// is deterministic with zero LLM, but each sample is a REAL ask to
/// the brain (that is why running on each sleep is off by default — it
/// takes minutes)
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct EvalConfig {
    /// run the eval at the end of each sleep
    pub on_sleep: bool,
    /// K of recall@K over the claim selection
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
    /// port of the local API (OpenAI-compatible)
    pub port: u16,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self { port: 8642 }
    }
}

/// thresholds of autonomous sleep (P6) - all configurable; the daemon warns
/// in daemon.log and in stats if the buffer has been due to sleep for too
/// long for the current values
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct IdleConfig {
    /// interval between inactivity checks (seconds)
    pub check_interval_secs: u64,
    /// CPU below this percentage counts as inactive
    pub cpu_max_percent: f64,
    /// free RAM above this percentage counts as available
    pub ram_free_min_percent: f64,
    /// sustained inactivity required to sleep (minutes)
    pub idle_for_minutes: u64,
    /// max of RAW entries processed per sleep
    pub sleep_max_entries: usize,
    /// hours of buffer to sleep before warning the user
    pub warn_stale_hours: u64,
    /// step 7 (Q17): after each successful sleep, move the
    /// processed entries to raw-archive.jsonl (the buffer keeps only
    /// the pending). The archive is local; max retention and sanitization
    /// remain open in question 17
    #[serde(default = "default_archive_raw")]
    pub archive_raw: bool,
    /// 3.1 (RAG plan): cap of LLM calls per sleep — the rest
    /// stays pending for the next sleep (the cursor only advances by
    /// the processed prefix)
    #[serde(default = "default_max_llm_calls")]
    pub max_llm_calls: u64,
    /// 3.1: cap of consolidations (duplicates with a target) per sleep
    #[serde(default = "default_max_merges")]
    pub max_merges: u64,
    /// 3.1: cap of invalidations (supersedes / contradicts with a target)
    /// per sleep — a sleep must NOT clean the graph all at once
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

/// 2026-12-20: the EMBED endpoint (OPTIONAL). Any
/// OpenAI-compatible /embeddings server (Ollama in OpenAI mode,
/// vLLM, a corporate gateway). Absent = no semantic path: the
/// retrieval is purely lexical (the fail-soft design — the embed
/// dying never degrades the ask). The key follows the house's
/// rule: the env var named in api_key_env (or, since config.toml
/// is gitignored, a direct api_key)
#[derive(Debug, Clone, Deserialize)]
pub struct EmbedConfig {
    /// the OpenAI-compatible root (e.g. http://localhost:11434/v1)
    pub base_url: String,
    /// the embed model (bge-m3, nomic-embed-text, ...)
    pub model: String,
    /// direct key in the config (config.toml is gitignored)
    #[serde(default)]
    pub api_key: Option<String>,
    /// name of the environment variable that holds the key
    #[serde(default)]
    pub api_key_env: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Policy {
    /// score from which a claim is "verified"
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

/// build 4: home of the config in installed mode (per user, no
/// administrators): %LOCALAPPDATA%\Nous on Windows; 5.17: the
/// XDG config home on the rest ($XDG_CONFIG_HOME/nous, or
/// ~/.config/nous) — the daemon must find its config the same
/// way on every platform
pub fn installed_home() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Nous"))
    }
    #[cfg(not(windows))]
    {
        // the env vars are OsString (not &str): convert to owned Strings
        // first, then pass as Option<&str> (the .as_deref borrows the
        // locals, which live long enough for the call)
        let xdg = std::env::var_os("XDG_CONFIG_HOME")
            .map(|d| d.to_string_lossy().into_owned());
        let home = std::env::var_os("HOME")
            .map(|d| d.to_string_lossy().into_owned());
        installed_home_from(xdg.as_deref(), home.as_deref())
    }
}

/// 5.17 (not windows): the pure core of the installed home
/// (testable without touching the process env)
#[cfg(not(windows))]
pub fn installed_home_from(xdg: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    if let Some(x) = xdg {
        if !x.is_empty() {
            return Some(PathBuf::from(x).join("nous"));
        }
    }
    home.map(|h| PathBuf::from(h).join(".config").join("nous"))
}

/// build 4: where `nous install` drops the exe (next to the config
/// home, in the per-user convention of the platform):
/// %LOCALAPPDATA%\Programs\nous on Windows; ~/.local/bin on the rest
/// (the XDG bin dir, already on the PATH for a per-user install)
pub fn installed_exe_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Programs").join("nous"))
    }
    #[cfg(not(windows))]
    {
        // the env vars are OsString (not &str): convert to owned Strings
        // first, then pass as Option<&str> (the .as_deref borrows the
        // locals, which live long enough for the call)
        let xdg = std::env::var_os("XDG_BIN_HOME")
            .map(|d| d.to_string_lossy().into_owned());
        let home = std::env::var_os("HOME")
            .map(|d| d.to_string_lossy().into_owned());
        installed_exe_dir_from(xdg.as_deref(), home.as_deref())
    }
}

/// 5.17 (not windows): the pure core of the installed exe dir
/// (testable without touching the process env)
#[cfg(not(windows))]
pub fn installed_exe_dir_from(xdg_bin: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    if let Some(x) = xdg_bin {
        if !x.is_empty() {
            return Some(PathBuf::from(x).to_path_buf());
        }
    }
    home.map(|h| PathBuf::from(h).join(".local").join("bin"))
}

impl Config {
    /// the config file that WOULD be used, by the same rule of
    /// load (the CWD wins, then the installed home). 5.16: /mcps
    /// add writes the [[mcp.server]] section there
    pub fn resolve(cli_path: &str) -> Option<PathBuf> {
        let p = PathBuf::from(cli_path);
        if p.exists() {
            return Some(p);
        }
        installed_home()
            .map(|h| h.join("config.toml"))
            .filter(|inst| inst.exists())
    }

    pub fn load(path: &str) -> Result<Self> {
        // build 4: two modes — dev (./config.toml in the CWD, as
        // before) and installed (%LOCALAPPDATA%\Nous\config.toml,
        // valid from any directory). The CWD has priority:
        // who works in the repo does not change behavior
        let used = Self::resolve(path).ok_or_else(|| {
            if let Some(inst) = installed_home().map(|h| h.join("config.toml")) {
                anyhow::anyhow!(
                    "config nao encontrado: nem {path} no diretorio actual \
nem {} no modo instalado — roda `nous install` ou copia \
config.example.toml para config.toml",
                    inst.display()
                )
            } else {
                anyhow::anyhow!("config nao encontrado: {path} (copia config.example.toml para config.toml)")
            }
        })?;
        let text = std::fs::read_to_string(&used)
            .with_context(|| format!("config ilegivel: {}", used.display()))?;
        let mut cfg: Config = toml::from_str(&text).context("config.toml invalido")?;
        // build 4: a RELATIVE data_dir always resolves next to the
        // config file (in installed mode the graph and the data live
        // in %LOCALAPPDATA%\Nous, never in a random CWD; in dev mode
        // the parent is empty and the CWD's ./data is kept)
        if cfg.data_dir.is_relative() {
            if let Some(dir) = used.parent() {
                if !dir.as_os_str().is_empty() {
                    cfg.data_dir = dir.join(&cfg.data_dir);
                }
            }
        }
        Ok(cfg)
    }
}

#[cfg(test)]
mod tests {
    use super::default_shell_allow;

    // 5.17: the installed home on the non-Windows platforms (the
    // pure core: no process env in the test)
    #[cfg(not(windows))]
    mod not_windows {
        use super::super::installed_home_from;
        use std::path::PathBuf;

        #[test]
        fn installed_home_from_xdg_then_home() {
            assert_eq!(
                installed_home_from(Some("/cfg"), None),
                Some(PathBuf::from("/cfg/nous"))
            );
            // an EMPTY xdg falls back to the home
            assert_eq!(
                installed_home_from(Some(""), Some("/home/u")),
                Some(PathBuf::from("/home/u/.config/nous"))
            );
            assert_eq!(
                installed_home_from(None, Some("/home/u")),
                Some(PathBuf::from("/home/u/.config/nous"))
            );
            assert_eq!(installed_home_from(None, None), None);
        }
    }

    // 5.16 (fix, found in the live google smoke): the config key is
    // [[mcp.server]] (singular) — the struct field is `servers`.
    // Without the serde rename, the daemon silently loads ZERO MCP
    // servers (serde(default) swallows the missing key). This test
    // deserializes the REAL [mcp] table format (server tables at
    // the top level, exactly as they sit under [mcp])
    #[test]
    fn mcp_servers_load_from_the_real_toml_format() {
        let toml_text = r#"
[[server]]
name = "tasks"
url = "https://tasksmcp.googleapis.com/mcp/v1"
token_file = "C:\\x\\tokens\\tasks.txt"
client_id = "123-cid"
refresh_file = "C:\\x\\tokens\\google.refresh"
client_secret_file = "C:\\x\\tokens\\google.client_secret"
protocol_version = "2026-07-28"
[[server]]
name = "playwright"
command = "npx"
args = ["-y", "@playwright/mcp@latest"]
[[server]]
name = "gitlab"
url = "https://gitlab.example.com/api/v4/mcp"
token_file = "C:\\x\\tokens\\gitlab.txt"
headers = { "X-Gitlab-Mcp-Server-Tool-Name-Prefix" = "gitlab_" }
"#;
        let mcp: crate::mcp::McpConfig =
            toml::from_str(toml_text).expect("o formato do config tem de parsear");
        assert_eq!(mcp.servers.len(), 3, "os tres servidores do config");
        let t = &mcp.servers[0];
        assert_eq!(t.name, "tasks");
        assert_eq!(t.url, "https://tasksmcp.googleapis.com/mcp/v1");
        assert_eq!(t.client_id, "123-cid");
        assert!(t.refresh_file.ends_with("google.refresh"));
        assert!(t.client_secret_file.ends_with("google.client_secret"));
        // the servers without the optional keys get the defaults
        // (an absent headers table = no extra headers, 5.16f)
        assert!(t.headers.is_empty());
        // 5.16l: the protocol version deserializes (the user opts a
        // server into the stateless wire — the approval-capable
        // one); the absent key = None (the session mode)
        assert_eq!(t.protocol_version.as_deref(), Some("2026-07-28"));
        let p = &mcp.servers[1];
        assert_eq!(p.command, "npx");
        assert_eq!(p.args, vec!["-y", "@playwright/mcp@latest"]);
        assert!(p.protocol_version.is_none());
        // 5.16f: the static headers deserialize (the inline table,
        // quoted key, exactly as the add writes it)
        let g = &mcp.servers[2];
        assert_eq!(g.name, "gitlab");
        assert_eq!(
            g.headers.get("X-Gitlab-Mcp-Server-Tool-Name-Prefix"),
            Some(&"gitlab_".to_string())
        );
    }

    // 5.55 (A/B, 2026-12-21): the server's EXACT trigger flag (the
    // config decides, not the code) — absent = the current folding
    // behavior (the backward compatibility of every existing config)
    #[test]
    fn mcp_server_exact_flag_deserializes_with_the_default() {
        let mcp: crate::mcp::McpConfig =
            toml::from_str(
                r#"
[[server]]
name = "tasks"
url = "https://tasksmcp.googleapis.com/mcp/v1"
aliases = ["tarefas", "tarefa"]
exact = true
"#,
            )
            .expect("o formato do config tem de parsear");
        assert!(mcp.servers[0].exact, "o exact = true deserializa");
        // the absent key = false (the folding behavior, the default)
        let mcp2: crate::mcp::McpConfig =
            toml::from_str(
                r#"
[[server]]
name = "gitlab"
url = "https://gitlab.example.com/api/v4/mcp"
"#,
            )
            .expect("o formato do config tem de parsear");
        assert!(!mcp2.servers[0].exact, "ausente = false");
    }

    // 5.13 (fix, MEASURED from the user): harmless programs enter the
    // allowlist by default (the compound "git log && echo ---"
    // stops asking) — but exec/network/delete NEVER enters
    #[test]
    fn allowlist_default_includes_reads_and_excludes_dangerous() {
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
