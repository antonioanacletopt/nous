/// Nous - prototipo P5 do projeto Modelo Bebe
///
/// Loop central (v3 + v6) sem tocar ainda nos pesos:
///   ingest  -> RAW (log de append)
///   sleep   -> extrair, classificar, contradizer, guardar o falso
///   ask     -> conversa epistemica (LLM de bancada + grafo)
///   stats   -> as medicoes do prototipo
mod actionpol;
mod agentes;
mod anscache;
mod clip;
mod comandos;
mod config;
mod coremem;
mod daemon;
mod diff;
mod arbitration;
mod dedupe;
mod embed;
mod entities;
mod face;
mod evals;
mod feedback;
mod filter;
mod fstools;
mod gates;
mod graph;
mod graph_edges;
mod guardrails;
mod intent;
mod lint;
mod llm;
mod metrics;
mod migrate;
mod mcp;
mod modelrouter;
mod neverlose;
mod raw;
mod retrieval;
mod secrets;
mod sleep;
mod summaries;
mod sysmon;
mod telemetry;
mod taskrules;
mod text;
mod tools;
mod tui;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::io::Read as _;
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(
    name = "nous",
    version,
    about = "Nous - prototipo P5: memoria em grafo que classifica, contradiz e guarda o falso"
)]
struct Cli {
    #[arg(long, global = true, default_value = "config.toml")]
    config: String,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Criar grafo, RAW e metricas
    Init,
    /// Registar uma fonte com o seu score de fiabilidade (0..1)
    AddSource {
        name: String,
        #[arg(long)]
        domain: Option<String>,
        #[arg(long, default_value_t = 0.5)]
        reliability: f64,
    },
    /// Colocar texto no buffer RAW (ou ler do stdin)
    Ingest {
        #[arg(long)]
        source: String,
        #[arg(long)]
        text: Option<String>,
        /// v8 (passo 2): contexto de onde vem o texto
        /// (ex.: "projeto 'AI - Studies'")
        #[arg(long)]
        context: Option<String>,
    },
    /// Processar o RAW pendente (extrair, classificar, marcar falsos)
    Sleep,
    /// Listar claims do grafo
    Claims {
        #[arg(long)]
        status: Option<String>,
    },
    /// Ver uma claim por id (texto completo, mesmo fora dos primeiros
    /// 1000 da lista)
    Claim { id: String },
    /// Apagar uma claim do grafo (limpeza manual do user)
    Forget { id: String },
    /// Dedupe do grafo por origem (neo4j_id da migracao): duplicados
    /// puros sao apagados (fica o mais antigo), versoes ficam
    /// superseded (fica a mais recente). Idempotente, zero LLM. O
    /// daemon tem de estar parado (escritor unico)
    Dedupe {
        /// so o relatorio, sem escrever
        #[arg(long)]
        dry_run: bool,
    },
    /// Mudar o estado de uma claim (correcao manual; ex.: restaurar
    /// uma superseded que o sono marcou por engano)
    SetStatus { id: String, status: String },
    /// Criar uma claim diretamente no grafo (curadoria manual do
    /// user, deterministica, zero LLM — o complemento de forget/
    /// set-status, que so apagavam/mudavam). Ex.: consolidar uma
    /// regra do user que a extracao do sono tinha fragmentado. O
    /// daemon tem de estar parado (escritor unico); depois do add,
    /// correr `embed-warm` para a claim ter vetor na via semantica
    #[command(name = "claim-add")]
    ClaimAdd {
        /// o texto da claim
        text: String,
        /// dominio (default "geral" = transversal a projetos)
        #[arg(long, default_value = "geral")]
        domain: String,
        /// tipo (fact|preference|decision|lesson|cost); default
        /// "preference" (regra/estilo do user)
        #[arg(long, default_value = "preference")]
        kind: String,
        /// fonte (default "user" — a palavra do dono)
        #[arg(long, default_value = "user")]
        source: String,
        /// estado (default "verified" = entra no ranking ja)
        #[arg(long, default_value = "verified")]
        status: String,
        /// score 0..1 (default 1.0 — a palavra do user e maxima)
        #[arg(long, default_value_t = 1.0)]
        score: f64,
        /// atributos (JSON; default "{}") — para registos que o
        /// sistema procura por marcador (ex.: o registo de
        /// identidade, attrs {"tipo":"identidade","username":"..."})
        #[arg(long, default_value = "{}")]
        attrs: String,
    },
    /// Ver as ligacoes de uma claim (ambos os sentidos, qualquer tipo)
    Relates { id: String },
    /// Listar segredos (metadada so - o valor nunca e mostrado)
    Secrets {
        #[arg(long)]
        status: Option<String>,
    },
    /// Rotacionar um segredo: valor novo + SUPERSEDES (deterministico,
    /// sem LLM). A antiga fica superseded e continua descifravel
    /// para perguntas ao passado (v8: duas temporalidades)
    #[command(name = "secret-rotate")]
    SecretRotate { id: String, new: String },
    /// Destruir o valor de um segredo no cofre (a claim permanece; o
    /// valor ja nao e recuperavel - "revogado")
    #[command(name = "secret-revoke")]
    SecretRevoke { id: String },
    /// 6.7: a passphrase mestra do cofre:
    /// status | enable | unlock | rotate (a passphrase vai em
    /// --passphrase). enable e a transicao unica aleatorio ->
    /// passphrase (com o daemon parado): cria o salt no grafo e
    /// re-encrypta tudo. Apos isso o daemon arranca BLOQUEADO e a
    /// sessao de 30min abre com unlock
    #[command(name = "vault")]
    Vault {
        /// status | enable | unlock | rotate
        op: String,
        #[arg(long)]
        passphrase: Option<String>,
    },
    /// 7: warmup da cache de embeds (o daemon corre em fio a fundo;
    /// retomavel — o que ja subiu salta)
    EmbedWarm,
    /// 7: migrar a camada de conhecimento do RAG (Neo4j) para este
    /// grafo: <path> e a pasta do export (neo4j_nodes.json,
    /// neo4j_supersedes.json, neo4j_entities.json). O daemon tem de
    /// estar parado (escritor unico). Deterministico, zero LLM
    Migrate { path: String },
    /// Ver os gates (v5): nivel 1 no config, nivel 2 no grafo
    Gates,
    /// build 2 (g): a politica de acao — as excecoes no grafo (o que
    /// fica auto-aprovado). Por defeito TUDO pede autorizacao; as
    /// excecoes crescem so com o "sempre" no momento da aprovar
    Rules,
    /// build 3: a lista de modelos do upstream a fresco (GET /models
    /// do provider, renovacao forcada) + capacidades declaradas +
    /// metricas por modelo (sucesso, falhas, latencia, breaker)
    Models,
    /// build 4: instalador por user (sem administradores): copia o
    /// exe para %LOCALAPPDATA%\Programs\nous, junta o diretorio ao
    /// PATH do user, cria o config default em %LOCALAPPDATA%\Nous
    /// (de ./config.toml ou config.example.toml) e regista o
    /// auto-arranque do daemon no logon (Task Scheduler; o daemon
    /// tem a guarda "ja ha um = sai"). Depois: `nous` funciona de
    /// qualquer diretorio (sem argumentos = o chat)
    Install,
    /// Adicionar um gate do nivel 2 (regra de comportamento que o
    /// bebe segue; pode acrescentar, nunca relaxa o nivel 1).
    /// 4.5: nasce PROPOSED (fora do prompt) ate `gate-approve`
    #[command(name = "gate-add")]
    GateAdd {
        text: String,
        /// passar a guarda anti-duplicado
        #[arg(long)]
        force: bool,
    },
    /// 4.5: aprovar um gate proposed (passa a verified e entra no
    /// prompt do bebe)
    #[command(name = "gate-approve")]
    GateApprove { id: String },
    /// 4.5: corrigir um gate — nova versao; a antiga fica
    /// superseded (nunca apagada)
    #[command(name = "gate-fix")]
    GateFix { id: String, text: String },
    /// 4.1: feedback num ask (a chave e o "nous_ask_id" da resposta):
    /// accept | reject | edit. reject/edit com --reason ou --edited
    /// viram error log + amostra golden (4.2/4.3)
    #[command(name = "feedback")]
    Feedback {
        ask_id: String,
        /// accept | reject | edit
        action: String,
        /// motivo da rejeicao (palavras do user; entra no prompt)
        #[arg(long)]
        reason: Option<String>,
        /// texto da correcao (action=edit)
        #[arg(long)]
        edited: Option<String>,
    },
    /// 4.4: contradicoes abertas (pares CONTRADICTS) — "qual manda?"
    Conflicts,
    /// 4.4: resolver uma contradicao (o user escolhe o vencedor; o
    /// perdedor fica superseded, nunca apagado)
    Arbitrate {
        winner: String,
        loser: String,
        #[arg(long)]
        motivo: Option<String>,
    },
    /// Listar as fontes registadas (com o score de fiabilidade 0..1
    /// que as claims novas herdam no sono)
    Sources,
    /// Ver as metricas do prototipo
    Stats,
    /// Lint do grafo a zero LLM (3.5, plano RAG): ciclos de
    /// supersedes, flags obsoletas, provenancia orfa + decaimento
    /// reversivel (3.6). Com a casa a correr mostra o ultimo
    /// relatorio (o sono corre o lint no fim); sem a casa, corre
    /// agora
    Lint,
    /// Correr o eval do golden set (fase 1, plano RAG): medicao da
    /// acuracia, um ask real por amostra. So funciona com a casa
    /// a correr (o eval e medicao, nao conversacao)
    Eval,
    /// 6.2: o bloco de memoria core (sempre primeiro no prompt):
    /// show | set | replace | rollback
    Core {
        /// show | set | replace | rollback
        op: String,
        /// texto completo (op=set; teto 2000 chars)
        #[arg(long)]
        text: Option<String>,
        /// substring a substituir (op=replace; tem de ser UNICA)
        #[arg(long)]
        old: Option<String>,
        /// texto da substituicao (op=replace)
        #[arg(long)]
        new: Option<String>,
    },
    /// A casa (P6): daemon residente com API local e sono autonomo
    Daemon,
    /// pista B: REPL interativo — o agente na cara do user, em
    /// qualquer diretorio (CWD -> projeto). Texto + acoes (comando
    /// com autorizacao, canvas, browser); o daemon e o executor
    Chat,
}

/// A casa esta a correr? Se sim, a CLI opera ATRAVES da API: o store do
/// grafo tem escritor unico (o daemon), por isso o CLI nao o pode abrir.
fn daemon_base(cfg: &config::Config) -> Option<String> {
    let base = format!("http://localhost:{}", cfg.api.port);
    let ok = reqwest::blocking::get(format!("{base}/health"))
        .ok()
        .map(|r| r.status().is_success())
        .unwrap_or(false);
    if ok {
        Some(base)
    } else {
        None
    }
}

/// pista B: POST JSON na casa (rotas nativas do REPL). Timeout largo:
/// um ask real leva 15-25s no 8B.
fn post_json(base: &str, path: &str, body: &serde_json::Value) -> Result<serde_json::Value> {
    let v: serde_json::Value = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(180))
        .build()?
        .post(format!("{base}{path}"))
        .json(body)
        .send()?
        .error_for_status()?
        .json()?;
    Ok(v)
}

/// build 5.14: POST tolerante ao 4xx do daemon — o corpo de erro
/// ({"error": ...}) e devolvido como valor, para o cliente mostrar a
/// mensagem do daemon (ficheiro nao encontrado, teto, uso) em vez do
/// erro generico do reqwest
fn post_json_suave(
    base: &str,
    path: &str,
    body: &serde_json::Value,
) -> Result<serde_json::Value> {
    let resp = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(180))
        .build()?
        .post(format!("{base}{path}"))
        .json(body)
        .send()?;
    let ok = resp.status().is_success();
    let v: serde_json::Value = resp.json()?;
    Ok(if ok {
        v
    } else {
        serde_json::json!({
            "error": v
                .get("error")
                .and_then(|e| e.as_str())
                .unwrap_or("falha no daemon")
        })
    })
}

/// build 5.7: GET simples (a listagem das ferramentas do kernel)
fn get_json(base: &str, path: &str) -> Result<serde_json::Value> {
    let v: serde_json::Value = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()?
        .get(format!("{base}{path}"))
        .send()?
        .error_for_status()?
        .json()?;
    Ok(v)
}

/// 5.10 (A4/B): o rid de um ask, gerado pelo CLIENTE. O TUI precisa
/// dele para o Esc (/v1/cancel) e para o diff/revert depois. O
/// formato e o que o daemon aceita (so alfanumerico + _ -)
fn novo_rid() -> String {
    format!(
        "t{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    )
}

/// pista B: CWD -> projeto — sobe a arvore ate um marcador
/// deterministico (zero LLM). Devolve (nome, marcador); vazio se
/// nenhum. O nome e o diretorio da raiz do projeto.
fn detect_project(cwd: &std::path::Path) -> (String, String) {
    const MARKERS: [&str; 6] = [
        ".git",
        "Cargo.toml",
        "package.json",
        "pom.xml",
        "go.mod",
        "build.gradle",
    ];
    let mut dir: Option<&std::path::Path> = Some(cwd);
    while let Some(d) = dir {
        let nome = d
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        for m in MARKERS {
            if d.join(m).exists() {
                return (nome, m.to_string());
            }
        }
        let tem_sln = d
            .read_dir()
            .map(|mut r| {
                r.any(|e| {
                    e.as_ref()
                        .ok()
                        .map(|e| e.file_name().to_string_lossy().ends_with(".sln"))
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false);
        if tem_sln {
            return (nome, "sln".to_string());
        }
        dir = d.parent();
    }
    (String::new(), String::new())
}

/// pista B: comando do user no REPL — a cara da politica (g): por
/// DEFECTO o Nous pede autorizacao antes de agir. No autorizado =
/// nada e executado (nem o daemon e consultado).
fn cmd_action(base: &str, face: &mut dyn face::Face, cmd: &str) -> Result<()> {
    if cmd.is_empty() {
        face.line(face::Tone::Meta, "uso: ! <comando>");
        return Ok(());
    }
    face.line(
        face::Tone::Meta,
        &format!("o Nous vai executar no shell: {cmd}"),
    );
    let resp = face.question("autorizar? (s/N) ")?;
    if !matches!(
        resp.to_lowercase().as_str(),
        "s" | "sim" | "y" | "yes"
    ) {
        face.line(face::Tone::Meta, "nao autorizado — nada foi executado.");
        return Ok(());
    }
    let v = post_json(
        base,
        "/v1/run",
        &serde_json::json!({ "cmd": cmd, "approved": true }),
    )?;
    if v.get("ok") == Some(&serde_json::json!(true)) {
        face.line(face::Tone::Output, v["saida"].as_str().unwrap_or(""));
        linha_exit(face, v["exit"].as_i64().unwrap_or(-1));
    } else if v.get("ok") == Some(&serde_json::json!(false)) {
        face.line(face::Tone::Output, v["saida"].as_str().unwrap_or(""));
    } else {
        face.line(
            face::Tone::Error,
            &format!(
                "erro: {}",
                v["error"].as_str().unwrap_or("falha ao executar")
            ),
        );
    }
    Ok(())
}

/// build 5: a linha [exit N] — verde em 0, vermelho no resto
fn linha_exit(face: &mut dyn face::Face, exit: i64) {
    let s = format!("[exit {exit}]");
    if exit == 0 {
        face.line(face::Tone::Ok, &s);
    } else {
        face.line(face::Tone::Error, &s);
    }
}

/// build 2: o loop de agente no REPL — o Nous recebe a tarefa e
/// decide os comandos (1 chamada ao kernel por passo, no daemon);
/// a politica de acao vale em cada um: por defeito pedir (s=uma
/// vez, sempre, N=recusar). O "sempre" cria a excecao no grafo
/// (claim action-rule, visivel com `nous rules`); o recusado volta
/// ao transcript e o 8B adapta-se. Teto de passos = guarda
/// anti doom-loop.
fn agent_task(base: &str, face: &mut dyn face::Face, ctx: &str, task: &str) -> Result<()> {
    const MAX_STEPS: usize = 5;
    // o comando corre ONDE O USER ESTA (o REPL e "em qualquer
    // diretorio"); vazio = CWD do daemon
    let cwd = std::env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let mut task = task.to_string();
    'tentativa: loop {
        let mut passos: Vec<serde_json::Value> = Vec::new();
        face.line(
            face::Tone::Title,
            &format!("tarefa: {task} (max {MAX_STEPS} passos)"),
        );
        for passo in 1..=MAX_STEPS {
        face.thinking("a pensar");
        let v = post_json(
            base,
            "/v1/agent/step",
            &serde_json::json!({"tarefa": &task, "ctx": ctx, "passos": &passos}),
        )?;
        face.stop_thinking();
        let tipo = v["tipo"].as_str().unwrap_or("fim");
        if tipo == "fim" {
            let ans = v["resposta"].as_str().unwrap_or("").to_string();
            if !ans.trim().is_empty() {
                face.line(face::Tone::Body, &ans);
            }
            // build 3: o painel de revisao so responde nas tarefas
            // pesadas com execucao (o daemon decide); o painel so
            // mostra as duvidas — a ultima palavra e do user
            match review_final_word(base, face, &task, &passos, &ans)? {
                ReviewWord::Aceitar | ReviewWord::Abandonar => return Ok(()),
                ReviewWord::OutraVia(duvidas) => {
                    task = format!(
                        "{task}\n\nO painel de revisao tem duvidas \
(sao tu que dás a ultima palavra; responde as duvidas uma a uma): \
{duvidas}"
                    );
                    continue 'tentativa;
                }
            }
        }
        // consulta de memoria: o grafo responde (leitura, sem
        // autorizacao); o par pergunta/resposta vai ao transcript
        if tipo == "memoria" {
            let q = v["pergunta"].as_str().unwrap_or("").to_string();
            let r = v["resposta"].as_str().unwrap_or("").to_string();
            face.line(face::Tone::Memory, &format!("[memoria] {q}"));
            face.line(face::Tone::Body, &r);
            let cap = crate::daemon::AGENT_OUTPUT_CAP;
            let mut s = r;
            if s.chars().count() > cap {
                s = s.chars().take(cap).collect::<String>() + "...";
            }
            passos.push(serde_json::json!({
                "cmd": q, "memoria": true, "aprovado": true, "saida": s
            }));
            continue;
        }
        let cmd = v["cmd"].as_str().unwrap_or("").to_string();
        if cmd.is_empty() {
            face.line(face::Tone::Meta, "(o Nous devolveu uma acao vazia; a parar)");
            return Ok(());
        }
        face.line(
            face::Tone::Meta,
            &format!("passo {passo}/{MAX_STEPS} — o Nous quer executar:"),
        );
        face.line(face::Tone::Title, &cmd);
        let pol: serde_json::Value =
            post_json(base, "/v1/policy", &serde_json::json!({"cmd": cmd, "cwd": cwd}))?;
        // build 4: guard de backup — comando destrutivo ganha a
        // sugestao; o user decide (o sistema faz / eu faco / nao
        // agora). Nunca bloqueia: o "nao agora" segue o comando
        // (a autorizacao em si e a pergunta seguinte)
        if let Some(b) = pol.get("backup") {
            backup_dialog(base, face, &cmd, &cwd, b)?;
        }
        let mut aprovado = pol["autorizado"].as_bool().unwrap_or(false);
        if aprovado {
            face.line(
                face::Tone::Meta,
                &format!(
                    "(auto-aprovado pela regra {} no grafo)",
                    pol["regra"].as_str().unwrap_or("?")
                ),
            );
        } else {
            let resp = face.question("autorizar? (s=uma vez, sempre, N=recusar) ")?;
            match resp.to_lowercase().as_str() {
                "s" | "sim" | "y" | "yes" => aprovado = true,
                "sempre" | "a" | "always" => {
                    let r = post_json(
                        base,
                        "/v1/rules/add",
                        &serde_json::json!({"cmd": cmd}),
                    )?;
                    if r["ok"].as_bool().unwrap_or(false) {
                        face.line(
                            face::Tone::Ok,
                            &format!(
                                "excecao criada: {} (este comando passa a ser auto-aprovado)",
                                r["id"].as_str().unwrap_or("?")
                            ),
                        );
                        aprovado = true;
                    } else {
                        face.line(
                            face::Tone::Warning,
                            &format!(
                                "nao criei a excecao ({}); executo uma vez",
                                r["error"].as_str().unwrap_or("duplicado")
                            ),
                        );
                        aprovado = true;
                    }
                }
                _ => {
                    face.line(
                        face::Tone::Meta,
                        "recusado — o Nous adapta-se (o passo fica no transcript)",
                    );
                    passos.push(serde_json::json!({"cmd": cmd, "aprovado": false}));
                    continue;
                }
            }
        }
        let r = post_json(
            base,
            "/v1/run",
            &serde_json::json!({"cmd": cmd, "approved": aprovado, "cwd": cwd}),
        )?;
        let saida = r["saida"].as_str().unwrap_or("").to_string();
        let exit = r["exit"].as_i64().unwrap_or(-1);
        if !saida.is_empty() {
            face.line(face::Tone::Output, &saida);
        }
        linha_exit(face, exit);
        // o cap do transcript (daemon::AGENT_SAIDA_CAP) vale no
        // prompt; o REPL so guarda o que o daemon vai usar
        let cap = crate::daemon::AGENT_OUTPUT_CAP;
        let mut s = saida;
        if s.chars().count() > cap {
            s = s.chars().take(cap).collect::<String>() + "...";
        }
        passos.push(serde_json::json!({
            "cmd": cmd, "aprovado": true, "exit": exit, "saida": s
        }));
        }
        face.line(
            face::Tone::Warning,
            &format!("(limite de {MAX_STEPS} passos atingido; a tarefa fica em suspenso)"),
        );
        return Ok(());
    }
}

/// build 3: a palavra final do user apos o painel de revisao. O
/// painel NUNCA corrige em silencio (o user e quem da a ultima
/// palavra): mostra as duvidas e pergunta — aceitar, reexecutar com
/// as duvidas ("outra via") ou abandonar. Sem review (tarefa leve,
/// sem revisor sadio) = aceitar, sem pergunta
enum ReviewWord {
    Aceitar,
    OutraVia(String),
    Abandonar,
}

fn review_final_word(
    base: &str,
    face: &mut dyn face::Face,
    task: &str,
    passos: &[serde_json::Value],
    ans: &str,
) -> Result<ReviewWord> {
    face.thinking("o painel a rever");
    let rv: serde_json::Value = post_json(
        base,
        "/v1/agent/review",
        &serde_json::json!({"tarefa": task, "passos": passos, "resposta": ans}),
    )?;
    face.stop_thinking();
    if rv["review"].as_bool() != Some(true) {
        return Ok(ReviewWord::Aceitar);
    }
    face.line(
        face::Tone::Review,
        &format!(
            "[revisao] painel ({} modelos diferentes do autor):",
            rv["revisores"].as_array().map(|a| a.len()).unwrap_or(0)
        ),
    );
    let mut duvidas: Vec<String> = Vec::new();
    if let Some(res) = rv["resultados"].as_array() {
        for r in res {
            let m = r["modelo"].as_str().unwrap_or("?");
            let d = r["duvidas"].as_array().cloned().unwrap_or_default();
            if d.is_empty() {
                face.line(face::Tone::Meta, &format!("{m}: sem duvidas"));
            } else {
                for p in d {
                    let p = p.as_str().unwrap_or("").to_string();
                    face.line(face::Tone::Review, &format!("{m}: {p}"));
                    duvidas.push(p);
                }
            }
        }
    }
    if duvidas.is_empty() {
        face.line(face::Tone::Meta, "(nenhuma duvida — a resposta fica)");
        return Ok(ReviewWord::Aceitar);
    }
    loop {
        let r = face.question(
            "palavra final (aceitar / outra via = reexecutar com as \
duvidas / abandonar): ",
        )?;
        match r.to_lowercase().as_str() {
            "" | "aceitar" | "a" => return Ok(ReviewWord::Aceitar),
            "outra via" | "v" => return Ok(ReviewWord::OutraVia(duvidas.join("; "))),
            "abandonar" | "b" | "n" => return Ok(ReviewWord::Abandonar),
            _ => face.line(face::Tone::Meta, "(usa aceitar, outra via ou abandonar)"),
        }
    }
}

/// build 4: a sugestao do guard de backup (gate nivel 2 do user:
/// "o sistema pode sugerir e depois eu é que digo"). Opcoes:
/// 1 = o sistema faz (/v1/backup: commit no git ou copia para
/// temp), 2 = o user faz (o REPL espera o Enter), 3 = nao agora
/// (segue sem backup). Nunca bloqueia: ha sempre a saida 3 e a
/// falha do backup avisa e segue
fn backup_dialog(
    base: &str,
    face: &mut dyn face::Face,
    cmd: &str,
    cwd: &str,
    b: &serde_json::Value,
) -> Result<()> {
    match b["modo"].as_str().unwrap_or("") {
        "git" => face.line(
            face::Tone::Guard,
            &format!(
                "[guard] comando destrutivo. Repo git ({}): {} ficheiros por commit.",
                b["repo"].as_str().unwrap_or("?"),
                b["por_commitar"].as_u64().unwrap_or(0)
            ),
        ),
        _ => face.line(
            face::Tone::Guard,
            &format!(
                "[guard] comando destrutivo. Este diretorio nao e git: \nposso copiar {cwd} para uma pasta temp."
            ),
        ),
    }
    face.line(
        face::Tone::Guard,
        "[guard] backup antes de executar? (1=o sistema faz, 2=eu faco, 3=nao agora)",
    );
    loop {
        let r = face.question("[guard] ")?;
        match r.to_lowercase().as_str() {
            "1" | "s" | "sistema" => {
                face.thinking("a proteger");
                let v = post_json(
                    base,
                    "/v1/backup",
                    &serde_json::json!({"cmd": cmd, "cwd": cwd}),
                )?;
                face.stop_thinking();
                if v["ok"].as_bool().unwrap_or(false) {
                    face.line(
                        face::Tone::Ok,
                        &format!("[guard] {}", v["info"].as_str().unwrap_or("backup feito")),
                    );
                } else {
                    face.line(
                        face::Tone::Guard,
                        &format!(
                            "[guard] o backup falhou ({}): sigo sem ele \n(o guard sugere, nunca bloqueia).",
                            v["error"].as_str().unwrap_or("erro desconhecido")
                        ),
                    );
                }
                return Ok(());
            }
            "2" | "e" | "eu" => {
                face.line(
                    face::Tone::Guard,
                    "[guard] faz o teu backup; pressiona Enter quando estiver pronto.",
                );
                face.question("")?;
                return Ok(());
            }
            "3" | "n" | "nao" => {
                face.line(
                    face::Tone::Meta,
                    "[guard] sem backup (a tua escolha; o comando segue se o autorizares)",
                );
                return Ok(());
            }
            _ => face.line(face::Tone::Meta, "[guard] usa 1, 2 ou 3"),
        }
    }
}

/// build 4: instalador por user (sem administradores). O desenho:
/// tudo em %LOCALAPPDATA% (o lar per-user do Windows) — o exe em
/// Programs\nous, o config e os dados em Nous\. O auto-arranque e a
/// task "NousDaemon" no logon; o daemon tem a guarda propria
/// (ja ha um a escutar = sai limpo), portanto a task nunca duplica
/// a casa
fn run_install(cfg: &config::Config, data: &Path) -> Result<()> {
    let exe = std::env::current_exe()?;
    let exe_dir = exe.parent().context("caminho do exe atual desconhecido")?;

    // 1. o exe para %LOCALAPPDATA%\Programs\nous
    let dest_dir =
        config::installed_exe_dir().context("LOCALAPPDATA nao definido (so Windows)")?;
    std::fs::create_dir_all(&dest_dir)?;
    let dest_exe = dest_dir.join("nous.exe");
    if dest_exe != exe {
        if dest_exe.exists() {
            // daemon a correr a partir daqui = exe bloqueado: o
            // Windows permite apagar o exe em uso; a copia vai por cima
            std::fs::remove_file(&dest_exe).ok();
        }
        std::fs::copy(&exe, &dest_exe)
            .with_context(|| format!("copia do exe para {}", dest_exe.display()))?;
    }
    println!("exe:    {} (instalado/actualizado)", dest_exe.display());

    // 2. o config default para %LOCALAPPDATA%\Nous\config.toml
    //    (so se ainda nao existir: o instalado e do user, nunca se
    //    pisa sem pedir)
    let home =
        config::installed_home().context("LOCALAPPDATA nao definido (so Windows)")?;
    std::fs::create_dir_all(&home)?;
    let dest_cfg = home.join("config.toml");
    if !dest_cfg.exists() {
        let src = ["config.toml", "config.example.toml"]
            .iter()
            .map(PathBuf::from)
            .find(|p| p.exists())
            .or_else(|| {
                let p = exe_dir.join("config.example.toml");
                p.exists().then_some(p)
            });
        let src = src.context(
            "sem origem para o config default: roda `nous install` \
num diretorio com config.toml ou config.example.toml",
        )?;
        std::fs::copy(&src, &dest_cfg)?;
        println!(
            "config: {} (criado a partir de {})",
            dest_cfg.display(),
            src.display()
        );
    } else {
        println!("config: {} (ja existe — nao tocado)", dest_cfg.display());
    }

    // 2b. os dados: JUNCTION para a fonte real (uma unica fonte de
    //     verdade — o grafo, o RAW e a cache nunca se duplicam nem
    //     se orphaam; o daemon instalado ve o mesmo grafo do dev).
    //     Se o lar instalado ja tem um data proprio, nao se toca
    // o alvo do junction tem de ser ABSOLUTO (um alvo relativo e
    // ambiguo; o link vive noutro sitio)
    let data_abs = if data.is_absolute() {
        data.to_path_buf()
    } else {
        std::env::current_dir()?.join(data)
    };
    let data_link = home.join("data");
    if !data_link.exists() && data_abs.exists() {
        let st = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &data_link.to_string_lossy(),
                &data_abs.to_string_lossy(),
            ])
            .status()?;
        if st.success() {
            println!(
                "data:   {} -> junction para {} (fonte unica de verdade)",
                data_link.display(),
                data.display()
            );
        } else {
            println!(
                "data:   falha na junction ({st}) — o daemon instalado \
comecara com dados novos (repara a mao: mklink /J)"
            );
        }
    }

    // 3. o PATH do user (idempotente; valido nos terminais novos)
    let dir_s = dest_dir.to_string_lossy().replace('\'', "");
    let pwsh_cmd = format!(
        r#"$d='{dir}'; $p=[Environment]::GetEnvironmentVariable('Path','User'); if (-not $p) {{ $p='' }}; if ($p -split ';' -notcontains $d) {{ [Environment]::SetEnvironmentVariable('Path', ($p.TrimEnd(';') + ';' + $d), 'User') }}"#,
        dir = dir_s
    );
    let st = std::process::Command::new("pwsh")
        .args(["-NoProfile", "-Command", &pwsh_cmd])
        .status()?;
    if !st.success() {
        anyhow::bail!("falha ao actualizar o PATH do user ({st})");
    }
    println!("path:   {dir_s} no PATH do user (terminais novos)");

    // 4. o auto-arranque no logon: o .bat na pasta Startup do user
    //    (o mecanismo per-user standard do Windows, sem
    //    administradores — o schtasks /sc onlogon pede elevacao).
    //    O CWD do .bat e a pasta Startup; o fallback do config
    //    cobre qualquer CWD. O daemon tem a guarda propria, logo o
    //    arranque no logon nunca duplica a casa
    let startup = std::env::var_os("APPDATA")
        .map(|a| PathBuf::from(a).join("Microsoft\\Windows\\Start Menu\\Programs\\Startup"))
        .context("APPDATA nao definido (so Windows)")?;
    std::fs::create_dir_all(&startup)?;
    let bat = startup.join("nous-daemon.bat");
    let content = format!("@echo off\r\n\"{}\" daemon\r\n", dest_exe.to_string_lossy());
    std::fs::write(&bat, &content)?;
    println!("arranque: {} (no logon; o daemon sai se ja ha um)", bat.display());

    // 5. arrancar o daemon agora, se a casa nao estiver habitada
    let probe = format!("http://127.0.0.1:{}/v1/stats", cfg.api.port);
    if reqwest::blocking::get(&probe)
        .and_then(|r| r.error_for_status())
        .is_ok()
    {
        println!(
            "daemon: ja a correr (porta {}) — para o novo binario \
valer, para o antigo e roda `nous daemon`",
            cfg.api.port
        );
    } else {
        let mut c = std::process::Command::new(&dest_exe);
        c.arg("daemon");
        #[cfg(windows)]
        c.creation_flags(0x00000008 | 0x08000000); // DETACHED_PROCESS | CREATE_NO_WINDOW
        c.spawn()?;
        println!("daemon: a arrancar agora (porta {})", cfg.api.port);
    }
    println!("pronto. Fecha este terminal e roda `nous` (sem argumentos = o chat).");
    Ok(())
}

/// pista B: canvas sob demanda — a superficie visual do agente
/// (o daemon gera o HTML com o nome do user e abre o browser).
fn canvas_action(base: &str, face: &mut dyn face::Face, msg: &str) -> Result<()> {
    let v = post_json(base, "/v1/canvas", &serde_json::json!({ "msg": msg }))?;
    if v.get("ok") == Some(&serde_json::json!(true)) {
        face.line(face::Tone::Meta, "(canvas aberto no browser)");
    } else {
        face.line(
            face::Tone::Error,
            &format!("erro no canvas: {}", v["error"].as_str().unwrap_or("falha")),
        );
    }
    Ok(())
}

/// build 5.6: web <url> — a web como fonte da memoria. O daemon
/// (que tem internet; o kernel nao) busca a pagina, extrai o
/// texto e guarda no grafo como claims [fonte: web]. A pergunta
/// sobre o tema e respondida a partir da memoria.
fn web_action(base: &str, face: &mut dyn face::Face, url: &str) -> Result<()> {
    face.thinking("a buscar a pagina");
    let v = post_json(base, "/v1/web", &serde_json::json!({ "url": url }))?;
    face.stop_thinking();
    match v["claim_ids"].as_array() {
        Some(ids) => {
            let chars = v["chars"].as_u64().unwrap_or(0);
            face.line(
                face::Tone::Meta,
                &format!(
                    "memoria: pagina guardada ({chars} chars, {} pedaco(s)) — \
posso responder sobre ela",
                    ids.len()
                ),
            );
        }
        None => face.line(
            face::Tone::Error,
            &format!("web: {}", v["error"].as_str().unwrap_or("falha na busca")),
        ),
    }
    Ok(())
}

/// build 5.14: memoria <ficheiro .md> / memoria (listagem) — o
/// ficheiro local como fonte da memoria. O daemon le o ficheiro e
/// guarda no grafo como claims [fonte: ficheiro] c/ hash para a
/// frescura; re-executar no mesmo ficheiro sem mudancas = 0 claims
/// novas, mudou = re-ingesta + supersede
fn memoria_action(base: &str, face: &mut dyn face::Face, resto: &str) -> Result<()> {
    if resto.is_empty() {
        face.thinking("a listar os ficheiros na memoria");
        let v = get_json(base, "/v1/memoria/ficheiros")?;
        face.stop_thinking();
        match v["ficheiros"].as_array() {
            Some(fs) if !fs.is_empty() => {
                for f in fs {
                    face.line(
                        face::Tone::Meta,
                        &format!(
                            "{}  [{}]  {} pedaco(s)  {}{}",
                            f["caminho"].as_str().unwrap_or("?"),
                            f["hash"].as_str().unwrap_or("?"),
                            f["claims"].as_u64().unwrap_or(0),
                            f["atualizado"].as_str().unwrap_or("data desconhecida"),
                            if f["apagado"].as_bool().unwrap_or(false) {
                                "  (ficheiro apagado do disco)"
                            } else {
                                ""
                            },
                        ),
                    );
                }
            }
            _ => face.line(
                face::Tone::Meta,
                "(sem ficheiros .md na memoria; memoria <ficheiro .md> \
para ingerir)",
            ),
        }
        return Ok(());
    }
    let cam = resto.trim_matches('"').to_string();
    face.thinking("a ler o ficheiro para a memoria");
    let v =
        post_json_suave(base, "/v1/memoria/ficheiro", &serde_json::json!({"caminho": cam}))?;
    face.stop_thinking();
    if let Some(e) = v["error"].as_str() {
        face.line(face::Tone::Error, &format!("memoria: {e}"));
        return Ok(());
    }
    if v["mudancas"].as_bool().unwrap_or(true) {
        let n = v["claim_ids"].as_array().map(|a| a.len()).unwrap_or(0);
        face.line(
            face::Tone::Ok,
            &format!(
                "ficheiro guardado na memoria ({n} pedaco(s), hash {}) — \
posso responder sobre ele",
                v["hash"].as_str().unwrap_or("").chars().take(8).collect::<String>()
            ),
        );
    } else {
        face.line(
            face::Tone::Meta,
            &format!(
                "sem mudancas (hash igual) — o ficheiro ja esta na \
memoria ({} pedaco(s))",
                v["claims"].as_u64().unwrap_or(0)
            ),
        );
    }
    Ok(())
}

/// build 5.7: listar as ferramentas do kernel (GET /v1/tools) — as
/// builtin (sempre) + as dos servidores MCP e o estado de cada
/// servidor. E a porta de verificacao do "o user ligou um MCP e o
/// Nous reconheceu".
fn tools_action(base: &str, face: &mut dyn face::Face) -> Result<()> {
    let v = get_json(base, "/v1/tools")?;
    match v["ferramentas"].as_array() {
        Some(fs) if !fs.is_empty() => {
            for f in fs {
                face.line(
                    face::Tone::Meta,
                    &format!(
                        "{}: {}",
                        f["nome"].as_str().unwrap_or("?"),
                        f["descricao"].as_str().unwrap_or("")
                    ),
                );
            }
        }
        _ => face.line(face::Tone::Meta, "(sem ferramentas)"),
    }
    // o estado dos servidores MCP (vazio = nenhum declarado)
    if let Some(ms) = v["mcp"].as_array() {
        if ms.is_empty() {
            face.line(
                face::Tone::Meta,
                "mcp: nenhum servidor declarado ([mcp] no config)",
            );
        } else {
            for m in ms {
                let estado = if m["ativo"].as_bool().unwrap_or(false) {
                    "ativo"
                } else {
                    "caido"
                };
                face.line(
                    face::Tone::Meta,
                    &format!(
                        "mcp {}: {} ferramenta(s), {}",
                        m["nome"].as_str().unwrap_or("?"),
                        m["ferramentas"].as_u64().unwrap_or(0),
                        estado
                    ),
                );
            }
        }
    }
    Ok(())
}

/// pista B: pergunta do REPL — ask nativo (status + resposta). A
/// conversa fica no RAW (o sono consolida depois).
/// build 5.4: deteccao de caminhos de imagem na entrada (funcao
/// pura). O user cola ou arrasta o caminho de um screenshot; o
/// token e um candidato se terminar numa extensao de imagem
/// conhecida (com algo antes do ponto). URLs nao sao caminhos
/// locais (fora de ambito: so ficheiros). O filtro final e a
/// EXISTENCIA em imagens_de — o texto que so parece caminho
/// (ex.: "a extensao .png") fica no lugar
const IMG_EXTS: [&str; 6] = ["png", "jpg", "jpeg", "gif", "webp", "bmp"];

fn eh_caminho_imagem(t: &str) -> bool {
    let tl = t.to_lowercase();
    if tl.starts_with("http://") || tl.starts_with("https://") {
        return false;
    }
    match tl.rsplit_once('.') {
        Some((antes, ext)) => !antes.is_empty() && IMG_EXTS.contains(&ext),
        None => false,
    }
}

/// tokeniza respeitando as aspas duplas (o Windows Terminal
/// arranca o caminho com aspas quando tem espacos)
fn candidatos_imagem(input: &str) -> Vec<String> {
    let chars: Vec<char> = input.chars().collect();
    let mut out = Vec::new();
    // build 5.6.1: o terminal cola o caminho SEM aspas; com
    // espacos ("AI - Studies") a tokenizacao de baixo parte-o em
    // pedacos que ja nao parecem caminho. Regra simples: dentro de
    // cada linha, o sufixo que comeca numa unidade (X:\) ou UNC
    // (\\) e termina numa extensao de imagem E o caminho inteiro
    for line in input.lines() {
        let l = line.trim_end();
        let c: Vec<char> = l.chars().collect();
        let mut j = 0;
        while j < c.len() {
            let unida = (c[j] == '\\' && j + 1 < c.len() && c[j + 1] == '\\')
                || (c[j].is_ascii_alphabetic()
                    && j + 2 < c.len()
                    && c[j + 1] == ':'
                    && c[j + 2] == '\\');
            if unida {
                let resto: String = l[j..].to_string();
                // o caminho pode ser seguido de texto na mesma
                // linha: o candidato e o prefixo mais longo que
                // termina numa extensao conhecida em fronteira de
                // palavra (espaco, aspa ou fim)
                let mut melhor: Option<String> = None;
                for ext in IMG_EXTS {
                    let m = format!(".{ext}");
                    if let Some(pos) = resto.rfind(&m) {
                        let fim = pos + m.len();
                        let fronteira = resto[fim..]
                            .chars()
                            .next()
                            .map(|ch| ch.is_whitespace() || ch == '"')
                            .unwrap_or(true);
                        if fronteira {
                            let cand = resto[..fim].to_string();
                            if eh_caminho_imagem(&cand)
                                && melhor
                                    .as_ref()
                                    .map(|x| x.len() < cand.len())
                                    .unwrap_or(true)
                            {
                                melhor = Some(cand);
                            }
                        }
                    }
                }
                if let Some(cand) = melhor {
                    out.push(cand);
                }
                break;
            }
            j += 1;
        }
    }
    let mut i = 0;
    while i < chars.len() {
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        let start = i;
        if chars[i] == '"' {
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                i += 1;
            }
            if i < chars.len() {
                i += 1;
            }
        } else {
            while i < chars.len() && !chars[i].is_whitespace() {
                i += 1;
            }
        }
        let tok: String = chars[start..i].iter().collect();
        let limpo = tok.trim_matches('"').to_string();
        if eh_caminho_imagem(&limpo) {
            out.push(limpo);
        }
    }
    // as duas vias (junta + tokenizada) podem apanhar o mesmo
    // caminho: manter a ordem e tirar repetidos
    let mut v = Vec::new();
    for x in out {
        if !v.contains(&x) {
            v.push(x);
        }
    }
    v
}

/// build 5.4: separa a entrada em (texto limpo, caminhos de
/// imagem validos). O caminho so sai do texto se o ficheiro EXISTE
/// (relativos resolvem no CWD do user; absolutos como estao). Sem
/// texto restante = pergunta de defeito (o user so arrancou a
/// imagem)
fn imagens_de(cwd: &Path, input: &str) -> (String, Vec<String>) {
    let mut texto = input.to_string();
    let mut ok: Vec<String> = Vec::new();
    for c in candidatos_imagem(input) {
        let p = if Path::new(&c).is_absolute() {
            PathBuf::from(&c)
        } else {
            cwd.join(&c)
        };
        if p.is_file() {
            ok.push(p.to_string_lossy().to_string());
            // tira o caminho do texto (a primeira ocorrencia)
            if let Some(pos) = texto.find(&c) {
                let mut novo = String::new();
                novo.push_str(&texto[..pos]);
                novo.push(' ');
                novo.push_str(&texto[pos + c.len()..]);
                texto = novo;
            }
        }
    }
    if !ok.is_empty() {
        // as aspas do caminho arrancado deixaram restos isolados
        texto = texto.replace('"', " ");
    }
    let texto: String = texto.split_whitespace().collect::<Vec<_>>().join(" ");
    let question = if texto.trim().is_empty() {
        "analisa esta imagem".to_string()
    } else {
        texto
    };
    (question, ok)
}

/// 5.10 (B): o ask EM STREAM (JSON lines do /v1/ask-stream). Os
/// deltas do texto vao para a face A MEDIDA que chegam; os eventos
/// de tool aparecem como linhas meta; um pedido de auth (shell)
/// bloqueia no face.pergunta e a resposta volta por /v1/auth.
/// Devolve o payload final (o evento "f"). Qualquer falha (rede,
/// HTTP, stream cortado sem "f") = Err — o caller cai no caminho
/// bufferizado (o stream e um acrescimo, nao uma dependencia).
/// O `rid` e do caller (o corpo ja o tem; o Esc do TUI usa-o)
fn ask_stream(
    base: &str,
    face: &mut dyn face::Face,
    body: &serde_json::Value,
    rid: &str,
) -> Result<serde_json::Value> {
    face.stream_rid(Some(rid));
    let b = body.clone(); // ja tem o rid (o caller colocou)
    // (payload final, texto parcial) — payload None = o stream
    // falhou antes do "f" (o caller cai no bufferizado)
    let (payload, acum) = (|| -> (Option<serde_json::Value>, String) {
        let mut acum = String::new();
        let client = match reqwest::blocking::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(5))
            // SEM timeout total: o stream vive ate a resposta
            // terminar (o Esc corta no daemon, nao aqui)
            .build()
        {
            Ok(c) => c,
            Err(_) => return (None, acum),
        };
        let resp = match client.post(format!("{base}/v1/ask-stream")).json(&b).send() {
            Ok(r) => r,
            Err(_) => return (None, acum),
        };
        if !resp.status().is_success() {
            return (None, acum);
        }
        use std::io::BufRead;
        let mut reader = std::io::BufReader::new(resp);
        let mut line = String::new();
        loop {
            line.clear();
            let n = match reader.read_line(&mut line) {
                Ok(n) => n,
                Err(_) => return (None, acum),
            };
            if n == 0 {
                return (None, acum);
            }
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let ev: serde_json::Value =
                serde_json::from_str(line).unwrap_or_else(|_| serde_json::json!({}));
            match ev.get("t").and_then(|t| t.as_str()) {
                Some("d") => {
                    if let Some(s) = ev.get("s").and_then(|s| s.as_str()) {
                        acum.push_str(s);
                        face.delta(s);
                    }
                }
                Some("tool") => {
                    if let Some(nm) = ev.get("name").and_then(|n| n.as_str()) {
                        // 5.11 (S7): o alvo (o ficheiro/comando)
                        // quando o daemon o envia — o user ve o que
                        // o agente esta a fazer
                        let alvo = ev
                            .get("alvo")
                            .and_then(|a| a.as_str())
                            .unwrap_or("");
                        let s = if alvo.is_empty() {
                            format!("[ferramenta: {nm}]")
                        } else {
                            format!("[ferramenta: {nm} {alvo}]")
                        };
                        face.line(face::Tone::Meta, &s);
                    }
                }
                // 5.12 (P1.1): um processo em segundo plano mudou de
                // estado (arrancado / terminou / morto) — a linha
                // meta da TUI (o user ve o build a correr/terminar)
                Some("proc") => {
                    let id = ev.get("id").and_then(|i| i.as_str()).unwrap_or("");
                    let est = ev.get("estado").and_then(|e| e.as_str()).unwrap_or("");
                    if !id.is_empty() && !est.is_empty() {
                        let cmd = ev
                            .get("cmd")
                            .and_then(|c| c.as_str())
                            .unwrap_or("");
                        let s = if est == "arrancado" && !cmd.is_empty() {
                            format!("[processo: {id} a correr: {cmd}]")
                        } else {
                            let cod = ev.get("codigo").and_then(|c| c.as_i64());
                            format!(
                                "[processo: {id} {est} (exit {})]",
                                cod.unwrap_or(-1)
                            )
                        };
                        face.line(face::Tone::Meta, &s);
                    }
                }
                // 5.12 (P1.4): um sub-agente arrancou/terminou — a
                // linha meta da TUI (o trabalho interno do sub e
                // invisivel; o resumo volta no resultado da tool)
                Some("subagente") => {
                    let tipo = ev.get("tipo").and_then(|t| t.as_str()).unwrap_or("");
                    let est = ev.get("estado").and_then(|e| e.as_str()).unwrap_or("");
                    if !tipo.is_empty() && !est.is_empty() {
                        let ped = ev
                            .get("pedido")
                            .and_then(|p| p.as_str())
                            .unwrap_or("");
                        let s = if est == "arrancado" && !ped.is_empty() {
                            format!("[subagente {tipo}: {ped}]")
                        } else {
                            format!("[subagente {tipo}: {est}]")
                        };
                        face.line(face::Tone::Meta, &s);
                    }
                }
                // 5.12 (P1.2): o plano da conversa mudou (a tool do
                // agente) — o bloco fixo da TUI (a cara de texto
                // desenha as linhas)
                Some("todo") => {
                    let tarefas: Vec<(String, String)> = ev
                        .get("tarefas")
                        .and_then(|t| t.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|t| {
                                    Some((
                                        t["texto"].as_str()?.to_string(),
                                        t["estado"].as_str()?.to_string(),
                                    ))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    face.todo(&tarefas);
                }
                // 5.12 (P2.5): a review de edicoes (opcional) — o
                // diff no ecran (a cor da TUI pelo signo) e a
                // pergunta s/n; a resposta volta pelo /v1/auth (o
                // MESMO endpoint da shell, o id e unico)
                Some("revisao") => {
                    let id = ev
                        .get("id")
                        .and_then(|i| i.as_str())
                        .unwrap_or("")
                        .to_string();
                    let ficheiro = ev
                        .get("ficheiro")
                        .and_then(|f| f.as_str())
                        .unwrap_or("")
                        .to_string();
                    let diff = ev
                        .get("diff")
                        .and_then(|d| d.as_str())
                        .unwrap_or("")
                        .to_string();
                    face.line(
                        face::Tone::Title,
                        &format!("[review] {ficheiro}"),
                    );
                    for l in diff.lines() {
                        face.line(face::Tone::Diff, l);
                    }
                    let r = face
                        .question("[review] aplicar esta mudanca? (s/N) ")
                        .unwrap_or_default();
                    let norm = if r.trim().to_lowercase().starts_with('s') {
                        "s"
                    } else {
                        "n"
                    };
                    let _ = post_json(
                        base,
                        "/v1/auth",
                        &serde_json::json!({ "id": id, "resposta": norm }),
                    );
                }
                Some("auth") => {
                    let id = ev
                        .get("id")
                        .and_then(|i| i.as_str())
                        .unwrap_or("")
                        .to_string();
                    let cmd = ev
                        .get("cmd")
                        .and_then(|c| c.as_str())
                        .unwrap_or("")
                        .to_string();
                    // 5.13 (T2): o user escolhe a ESCOPO da
                    // autorizacao (o Nous so informava quando o
                    // stream caia — corrigido)
                    // 5.13 (fix, MEDIDO): so no rodape o prompt era
                    // facil perder no stream (o user nao o viu; o
                    // Enter por hábito recuava o comando em 2s). A
                    // pergunta tambem vai para a AREA DE MENSAGENS,
                    // o mesmo padrao da review (P2.5)
                    face.line(
                        face::Tone::Title,
                        &format!("[shell] autorizacao pedida: `{cmd}`"),
                    );
                    let r = face
                        .question(&format!(
                            "[shell] `{cmd}`? (s / sessao / projeto / global / n) "
                        ))
                        .unwrap_or_default();
                    let norm = match r.trim().to_lowercase().as_str() {
                        "s" | "sim" | "y" => "s",
                        "sessao" => "sessao",
                        "projeto" | "p" => "projeto",
                        "global" | "sempre" | "g" => "global",
                        _ => "n",
                    };
                    let _ = post_json(
                        base,
                        "/v1/auth",
                        &serde_json::json!({ "id": id, "resposta": norm }),
                    );
                }
                Some("f") => {
                    let payload = ev
                        .get("payload")
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!({}));
                    // o texto final e autoritativo (segredos
                    // resolvidos): substitui o em stream. Sem
                    // resposta (erro/cancelado): finalize o
                    // parcial (o user ve ate onde chegou)
                    match payload.get("resposta").and_then(|r| r.as_str()) {
                        Some(ans) => face.delta_end(ans),
                        None => {
                            if !acum.is_empty() {
                                face.delta_end(&acum);
                            }
                        }
                    }
                    return (Some(payload), acum);
                }
                _ => {}
            }
        }
    })();
    face.stream_rid(None);
    match payload {
        Some(p) => Ok(p),
        None => {
            // o stream caiu antes do fim: finalize o parcial (se
            // houve) para nao contaminar a proxima mensagem e devolve
            // o erro (o caller cai no bufferizado)
            if !acum.is_empty() {
                face.delta_end(&acum);
            }
            anyhow::bail!("o stream caiu (sem evento final)")
        }
    }
}

fn repl_ask(
    base: &str,
    face: &mut dyn face::Face,
    ctx: &str,
    line: &str,
    imagens: &[String],
    cwd: &std::path::Path,
    rid: &str,
    agente: Option<&str>,
) -> Result<()> {
    face.thinking("a pensar");
    let mut body = serde_json::json!({ "pergunta": line, "ctx": ctx });
    if !imagens.is_empty() {
        body["imagens"] = serde_json::json!(imagens);
    }
    // 5.12 (P2.4): o agente da conversa (instrucoes + modelo +
    // tools no lugar do padrao de coding agent)
    if let Some(a) = agente {
        body["agente"] = serde_json::json!(a);
    }
    // 5.10: o CWD do user (as tools de ficheiro/shell operam aqui e
    // o bloco <env> do prompt tambem o usa); o rid e nosso (Esc =
    // cancel; diff/revert depois); o snap pede o snapshot CoW (A4)
    body["cwd"] = serde_json::json!(cwd.display().to_string());
    body["rid"] = serde_json::json!(rid);
    body["snap"] = serde_json::json!(true);
    // 5.10 (B): o chat vai em stream (o modelo fala a chegar; o Esc
    // cancela). Qualquer falha = o caminho bufferizado (byte a byte
    // o de antes). Visao segue bufferizada (o upstream de imagem
    // nao e o do stream)
    let (v, streamed) = if imagens.is_empty() {
        match ask_stream(base, face, &body, rid) {
            Ok(p) => (p, true),
            Err(_) => (post_json(base, "/v1/ask", &body)?, false),
        }
    } else {
        (post_json(base, "/v1/ask", &body)?, false)
    };
    face.stop_thinking();
    match v["resposta"].as_str() {
        Some(ans) => {
            if let Some(st) = v["status"].as_str() {
                if st != "ok" {
                    face.line(face::Tone::Warning, &format!("[status: {st}]"));
                }
            }
            // build 5.8: qual cerebro respondeu (o daemon decide:
            // local / upstream:modelo / visao:modelo) — a
            // transparencia do proxy dos agentes, agora no chat
            if let Some(cb) = v["cerebro"].as_str() {
                face.line(face::Tone::Meta, &format!("[cerebro: {cb}]"));
            }
            // no stream a resposta ja saiu (o DeltaFim final
            // substituiu o parcial) — so o bufferizado a mostra
            if !streamed {
                face.line(face::Tone::Body, ans);
            }
        }
        None => face.line(
            face::Tone::Error,
            &format!("erro: {}", v["error"].as_str().unwrap_or("falha no ask")),
        ),
    }
    Ok(())
}

/// 5.10 (A4): `diff` — mostrar o que o ultimo ask mudou (snapshot
/// vs disco). A TUI colore por linha (Tomo::Diff); a cara de texto
/// mostra o texto tal qual (o prefixo +/- ja carrega o sentido)
fn diff_action(
    base: &str,
    face: &mut dyn face::Face,
    cwd: &std::path::Path,
    last_rid: Option<&str>,
) -> Result<()> {
    let Some(rid) = last_rid else {
        face.line(
            face::Tone::Meta,
            "sem ask anterior: primeiro pede ao Nous para mudar algo",
        );
        return Ok(());
    };
    let body = serde_json::json!({ "rid": rid, "cwd": cwd.display().to_string() });
    let v = post_json(base, "/v1/diff", &body)?;
    if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
        face.line(face::Tone::Error, &format!("diff: {err}"));
        return Ok(());
    }
    if v.get("vazio").and_then(|x| x.as_bool()) == Some(true) {
        face.line(
            face::Tone::Meta,
            v["nota"].as_str().unwrap_or("sem snapshots"),
        );
        return Ok(());
    }
    let mut total = 0usize;
    if let Some(fs) = v.get("ficheiros").and_then(|f| f.as_array()) {
        for f in fs {
            let path = f["path"].as_str().unwrap_or("?");
            let mais = f["mais"].as_u64().unwrap_or(0);
            let menos = f["menos"].as_u64().unwrap_or(0);
            // 5.11 (S6): ficheiro CRIADO pelo ask (o revert apaga-o)
            let novo = f["novo"].as_bool().unwrap_or(false);
            total += 1;
            face.line(
                face::Tone::Title,
                &format!(
                    "{path}  (+{mais} -{menos}){}",
                    if novo { "  [novo: revert apaga]" } else { "" }
                ),
            );
            if let Some(txt) = f["texto"].as_str() {
                for l in txt.lines() {
                    face.line(face::Tone::Diff, l);
                }
            }
        }
    }
    if total == 0 {
        face.line(face::Tone::Meta, "sem ficheiros para diff");
    } else {
        face.line(
            face::Tone::Meta,
            "revert desfaz estas mudancas; diff volta a mostrar",
        );
    }
    Ok(())
}

/// 5.10 (A4): `revert` — desfazer as mudancas do ultimo ask (restauro
/// os snapshots para o disco e apago o diretorio do rid)
fn revert_action(
    base: &str,
    face: &mut dyn face::Face,
    cwd: &std::path::Path,
    last_rid: Option<&str>,
) -> Result<()> {
    let Some(rid) = last_rid else {
        face.line(
            face::Tone::Meta,
            "sem ask anterior para reverter",
        );
        return Ok(());
    };
    let body = serde_json::json!({ "rid": rid, "cwd": cwd.display().to_string() });
    let v = post_json(base, "/v1/revert", &body)?;
    if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
        face.line(face::Tone::Error, &format!("revert: {err}"));
        return Ok(());
    }
    if v.get("vazio").and_then(|x| x.as_bool()) == Some(true) {
        face.line(
            face::Tone::Meta,
            v["nota"].as_str().unwrap_or("nada para reverter"),
        );
        return Ok(());
    }
    if let Some(rest) = v.get("restaurados").and_then(|r| r.as_array()) {
        let nomes: Vec<&str> =
            rest.iter().filter_map(|x| x.as_str()).collect();
        if !nomes.is_empty() {
            face.line(
                face::Tone::Ok,
                &format!("restaurado(s): {}", nomes.join(", ")),
            );
        }
    }
    // 5.11 (S6): as criacoes do ask foram apagadas pelo revert
    if let Some(ap) = v.get("apagados").and_then(|a| a.as_array()) {
        let nomes: Vec<&str> = ap.iter().filter_map(|x| x.as_str()).collect();
        if !nomes.is_empty() {
            face.line(
                face::Tone::Ok,
                &format!("apagado(s) (criacoes do ask): {}", nomes.join(", ")),
            );
        }
    }
    Ok(())
}

/// 5.12 (P1.1): `processos` — a tabela dos processos em segundo
/// plano (o daemon guarda-os; o comando "matar <id>" para-os)
fn processos_action(base: &str, face: &mut dyn face::Face) -> Result<()> {
    let v = post_json(base, "/v1/proc", &serde_json::json!({}))?;
    if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
        face.line(face::Tone::Error, &format!("processos: {err}"));
        return Ok(());
    }
    if v.get("vazio").and_then(|x| x.as_bool()) == Some(true) {
        face.line(
            face::Tone::Meta,
            "sem processos em segundo plano (executar background=true os lanca)",
        );
        return Ok(());
    }
    if let Some(ps) = v.get("processos").and_then(|p| p.as_array()) {
        for p in ps {
            face.line(
                face::Tone::Meta,
                p.as_str().unwrap_or("").trim(),
            );
        }
    }
    face.line(
        face::Tone::Meta,
        "matar <id> para parar um; o Nous consulta-os com consultar_processo",
    );
    Ok(())
}

/// build 5: a cara de texto — o REPL de sempre, para pipe, ssh,
/// log e como fallback quando a TUI nao corre. A logica nao vive
/// aqui: vive em conversa() (o cerebro), partilhada com a TUI.
fn repl(base: &str) -> Result<()> {
    let cwd = std::env::current_dir().unwrap_or_default();
    let (projeto, marker) = detect_project(&cwd);
    let ctx = format!(
        "CLI interativa (REPL). CWD: {}{}",
        cwd.display(),
        if projeto.is_empty() {
            String::new()
        } else {
            format!(". Projeto atual: {projeto} (detetado por {marker})")
        }
    );
    println!("nous — somos tu e a memoria");
    println!("estamos em: {}", cwd.display());
    if projeto.is_empty() {
        println!("projeto: (nenhum marcador neste diretorio)");
    } else {
        println!("projeto: {projeto} (por {marker})");
    }
    println!("ajuda para os comandos; a conversa fica no grafo.");
    let mut face = face::Text;
    conversa(base, &mut face, &ctx, &cwd)
}

const AJUDA: &str = "comandos:\n  <pergunta>     pergunta a memoria (via grafo)\n  <pergunta> + caminho de imagem (png/jpg/...)\n                 visao: o daemon le o ficheiro e manda ao\n                 modelo de visao (ex.: analisa C:\\a\\b\\erro.png);\n                 arrasta o ficheiro ou cola o caminho (Ctrl+V);\n                 screenshot no clipboard: F8 ou Ctrl+V (anexa\n                 [img]; esc remove; sem texto eu pergunto o que\n                 fazer com ela)\n  ! <cmd>        executa no shell (pede autorizacao)\n  @ <tarefa>     loop de agente: o Nous decide os comandos e pede cada um (por defeito tudo pede; 'sempre' cria a excecao no grafo)\n  /nome [args]   comando personalizado: o corpo do .md vira o\n                 pedido ($ARGUMENTOS = o que vai depois do /nome).\n                 Ficheiros em .nous\\commands (projeto) e\n                 %LOCALAPPDATA%\\Nous\\commands (casa); o projeto\n                 vence\n  /agente [nome] troca o agente da conversa (instrucoes + modelo +\n                 tools em .md, nos mesmos sitios); /agente = a\n                 lista; /agente none = volta ao padrao\n  /novo          nova sessao neste projeto: a conversa recomeca do\n                 zero (o contexto velho sai); a memoria do grafo\n                 nao e tocada\n  canvas [msg]   abre o canvas (superficie visual)\n  abrir <url>    abre no browser\n  web <url>      busca a pagina e guarda na memoria (depois eu\n                 respondo sobre ela — o acesso a internet e este)\n  memoria [fich] o ficheiro .md local na memoria:\n                 memoria <ficheiro .md> ingere (re-executar\n                 atualiza; hash igual = sem mudancas); memoria sem\n                 args = a lista (apagado do disco = aviso)\n  tools          as ferramentas que eu tenho (builtin + MCP) e o\n                 estado dos servidores MCP\n  diff           o que o ultimo ask mudou (ficheiro a ficheiro)\n  revert         desfaz as mudancas do ultimo ask\n  processos      os comandos em segundo plano (o Nous lanca builds\n                 longos assim; matar <id> para um)\n  ajuda          esta ajuda\n  sair           encerra";

/// build 5: o cerebro da conversa — a unica logica, usada pelas
/// duas caras (o texto e a TUI). A entrada e a saida passam pela
/// face; o daemon continua a ser o executor de tudo.
/// build 5.4: cwd entra para resolver os caminhos de imagem
/// relativos (o user esta aqui; o daemon pode estar em qualquer
/// CWD)
fn conversa(base: &str, face: &mut dyn face::Face, ctx: &str, cwd: &Path) -> Result<()> {
    // 5.10 (A4): o rid do ultimo ask (os comandos diff/revert
    // apontam para ele; o user ve o que o Nous mudou e desfaz)
    let mut last_rid: Option<String> = None;
    // 5.12 (P2.4): o agente da conversa (None = o coding agent
    // padrao; /agente <nome> troca, /agente none volta)
    let mut agente_atual: Option<String> = None;
    loop {
        let line = match face.pending_input()? {
            Some(l) => l,
            None => break, // EOF (a cara de texto: Ctrl+D)
        };
        if line.is_empty() {
            continue;
        }
        match line.as_str() {
            "sair" | "exit" | "quit" | "q" => break,
            "ajuda" | "help" | "?" => {
                face.line(face::Tone::Meta, AJUDA);
                // 5.12 (P2.3): os comandos personalizados
                // disponiveis (projeto + casa; o projeto vence)
                for (nome, cam) in comandos::list(cwd) {
                    face.line(
                        face::Tone::Meta,
                        &format!("/{}  ({})", nome, cam.display()),
                    );
                }
                continue;
            }
            // 5.10 (A4): ver o que o ultimo ask mudou / desfazer
            "diff" => {
                diff_action(base, face, cwd, last_rid.as_deref())?;
                continue;
            }
            "revert" => {
                revert_action(base, face, cwd, last_rid.as_deref())?;
                continue;
            }
            // 5.12 (P1.1): os processos em segundo plano
            "processos" | "proc" => {
                processos_action(base, face)?;
                continue;
            }
            _ => {}
        }
        // 5.12 (P1.1): matar um processo em segundo plano
        if let Some(id) = line.strip_prefix("matar ") {
            let id = id.trim();
            if id.is_empty() {
                face.line(face::Tone::Meta, "uso: matar <id>  (processos para ver os ids)");
            } else {
                let v = post_json(base, "/v1/proc/kill", &serde_json::json!({ "id": id }))?;
                if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
                    face.line(face::Tone::Error, &format!("matar: {err}"));
                } else {
                    face.line(face::Tone::Ok, &format!("{id} morto"));
                }
            }
            continue;
        }
        // acoes diretas do user (o user as pediu = estao autorizadas)
        if let Some(cmd) = line.strip_prefix('!') {
            cmd_action(base, face, cmd.trim())?;
            continue;
        }
        // build 2: tarefa para o loop de agente — o Nous decide os
        // comandos; a politica vale em cada um (por defeito pede)
        if let Some(task) = line.strip_prefix('@') {
            let task = task.trim();
            if task.is_empty() {
                face.line(
                    face::Tone::Meta,
                    "uso: @ <tarefa>  (o Nous decide os comandos e pede cada um)",
                );
            } else {
                agent_task(base, face, ctx, task)?;
            }
            continue;
        }
        if line == "canvas" || line.starts_with("canvas ") {
            let msg = line.strip_prefix("canvas").unwrap().trim().to_string();
            canvas_action(
                base,
                face,
                if msg.is_empty() { "Em que te posso ajudar?" } else { &msg },
            )?;
            continue;
        }
        if let Some(url) = line.strip_prefix("abrir ") {
            let url = url.trim();
            if url.is_empty() {
                face.line(face::Tone::Meta, "uso: abrir <url>");
            } else if let Err(e) = crate::daemon::open_in_browser(url) {
                face.line(face::Tone::Error, &format!("erro: {e}"));
            } else {
                face.line(face::Tone::Meta, &format!("(aberto no browser: {url})"));
            }
            continue;
        }
        // build 5.6: a web como fonte da memoria — o daemon busca
        // a pagina e guarda no grafo; depois a memoria responde
        if let Some(u) = line.strip_prefix("web ") {
            let url = u.trim();
            if url.is_empty() {
                face.line(
                    face::Tone::Meta,
                    "uso: web <url>  (busca a pagina e guarda na memoria)",
                );
            } else {
                web_action(base, face, url)?;
            }
            continue;
        }
        // build 5.14: o ficheiro local como fonte da memoria.
        // `memoria` = lista; `memoria <ficheiro .md>` = ingesta. So
        // intercepta se o argumento acabar em .md (senao a linha e
        // uma pergunta normal ao modelo — zero surpresa, a
        // disciplina dos comandos personalizados)
        if line == "memoria" || line.starts_with("memoria ") {
            let resto = line["memoria".len()..].trim().to_string();
            if resto.is_empty() || resto.to_lowercase().ends_with(".md") {
                memoria_action(base, face, &resto)?;
                continue;
            }
        }
        // build 5.7: as ferramentas do kernel (builtin + MCP) — o
        // user ve o que o Nous tem a sua disposicao (e o estado dos
        // servidores MCP; o 'reconhecer' dos servers e medivel)
        if line == "tools" {
            tools_action(base, face)?;
            continue;
        }
        // 5.12 (P2.4): /agente — o agente da conversa (sem nome =
        // a lista; none = voltar ao coding agent padrao)
        if let Some(rest) = line.strip_prefix("/agente") {
            agente_action(face, cwd, rest, &mut agente_atual);
            continue;
        }
        // 5.13 (nova sessao): /novo — a conversa deste projeto
        // recomeca (o daemon marca o inicio da sessao; as trocas
        // anteriores saem do contexto e do restauro da TUI). A
        // memoria (o grafo) nao e tocada
        if line == "/novo" {
            sessao_nova_action(base, face, cwd);
            continue;
        }
        // 5.12 (P2.3): comandos personalizados /nome [args] — o
        // corpo do .md vira o pedido ($ARGUMENTOS = os argumentos;
        // o projeto vence a casa). Nome invalido = a linha vai ao
        // modelo como pergunta normal (zero surpresa)
        if let Some(rest) = line.strip_prefix('/') {
            if !rest.starts_with('/') {
                let mut partes = rest.splitn(2, ' ');
                let nome = partes.next().unwrap_or("").trim().to_lowercase();
                let args = partes.next().unwrap_or("").trim();
                if comandos::valid_name(&nome) {
                    match comandos::find(cwd, &nome) {
                        Some((corpo, cam)) => {
                            let expandido = comandos::expand(&corpo, args);
                            face.line(
                                face::Tone::Meta,
                                &format!("[comando /{nome}: {}]", cam.display()),
                            );
                            let rid = novo_rid();
                            last_rid = Some(rid.clone());
                            repl_ask(
                                base,
                                face,
                                ctx,
                                &expandido,
                                &[],
                                cwd,
                                &rid,
                                agente_atual.as_deref(),
                            )?;
                        }
                        None => {
                            let (proj, casa) = comandos::dirs(cwd);
                            face.line(
                                face::Tone::Meta,
                                &format!(
                                    "comando '/{nome}' nao existe (procura em {} e {})",
                                    proj.display(),
                                    casa
                                        .map(|c| c.display().to_string())
                                        .unwrap_or_else(|| "nenhum (sem dir de user)".into())
                                ),
                            );
                        }
                    }
                    continue;
                }
            }
        }
        // build 5.4: a linha pode ter caminhos de imagem (colados ou
        // arrastados). Separa em texto + caminhos validos; o texto
        // limpo vai ao modelo e os caminhos ao daemon (que le e
        // codifica). Uma linha com imagem NAO e saudação nem
        // comando: e visao. Sem imagem = o caminho exato de antes
        let (question, imgs) = imagens_de(cwd, &line);
        if !imgs.is_empty() {
            face.line(
                face::Tone::Meta,
                &format!("a enviar {} imagem(ns) ao modelo de visao", imgs.len()),
            );
            let rid = novo_rid();
            last_rid = Some(rid.clone());
            repl_ask(base, face, ctx, &question, &imgs, cwd, &rid, agente_atual.as_deref())?;
            continue;
        }
        // saudação: o cenario de aceitacao ("ola" -> canvas com um
        // sorriso). O ask e deterministico (sem LLM) e deixa a
        // conversa no RAW; o canvas so em saudação (nao em tchau
        // nem em obrigado).
        if intent::classify(&line) == intent::Intent::Greeting {
            let rid = novo_rid();
            last_rid = Some(rid.clone());
            repl_ask(base, face, ctx, &line, &[], cwd, &rid, agente_atual.as_deref())?;
            let n = crate::text::norm_pt(&line);
            let despedida = n.contains("tchau") || n.contains("adeus");
            let agradecimento =
                n.contains("obrigado") || n.contains("obrigada") || n.contains("valeu");
            if !despedida && !agradecimento {
                canvas_action(base, face, "Em que te posso ajudar?")?;
            }
            continue;
        }
        let rid = novo_rid();
        last_rid = Some(rid.clone());
        repl_ask(base, face, ctx, &line, &[], cwd, &rid, agente_atual.as_deref())?;
    }
    face.line(face::Tone::Meta, "ate a proxima.");
    Ok(())
}

/// 5.12 (P2.4): o comando /agente — sem nome = a lista dos
/// disponiveis (projeto + casa) + o atual; /agente <nome> troca o
/// agente da conversa (instrucoes + modelo + subset de tools);
/// /agente none volta ao coding agent padrao
fn agente_action(
    face: &mut dyn face::Face,
    cwd: &Path,
    rest: &str,
    atual: &mut Option<String>,
) {
    let nome = rest.trim();
    if nome.is_empty() {
        let lista = agentes::list(cwd);
        if lista.is_empty() {
            face.line(
                face::Tone::Meta,
                "sem agentes personalizados (ficheiros .md em .nous\\agents \
 do projeto ou %LOCALAPPDATA%\\Nous\\agents; /agente <nome> para \
 usar, /agente none para voltar ao padrao)",
            );
        } else {
            for a in &lista {
                face.line(
                    face::Tone::Meta,
                    &format!(
                        "/agente {}  ({})  {}{}",
                        a.name,
                        a.origin,
                        a.model.as_deref().unwrap_or("router escolhe o modelo"),
                        if a.tools.is_empty() {
                            String::new()
                        } else {
                            format!("  [tools: {}]", a.tools.join(", "))
                        }
                    ),
                );
                if let Some(p) = a.instructions.lines().next() {
                    face.line(face::Tone::Meta, &format!("    {p}"));
                }
            }
        }
        face.line(
            face::Tone::Meta,
            &format!(
                "agente atual: {}",
                atual.as_deref().unwrap_or("padrao (coding agent)")
            ),
        );
        return;
    }
    if nome == "none" || nome == "padrao" {
        *atual = None;
        face.line(face::Tone::Ok, "agente: voltou ao padrao (coding agent)");
        return;
    }
    match agentes::find(cwd, nome) {
        Some(a) => {
            *atual = Some(a.name.clone());
            let tools_s = if a.tools.is_empty() {
                "todas".to_string()
            } else {
                a.tools.join(", ")
            };
            face.line(
                face::Tone::Ok,
                &format!(
                    "agente {}: modelo {} | tools {tools_s}",
                    a.name,
                    a.model.as_deref().unwrap_or("router escolhe")
                ),
            );
            if let Some(p) = a.instructions.lines().next() {
                face.line(face::Tone::Meta, &format!("instrucoes: {p}"));
            }
        }
        None => {
            face.line(
                face::Tone::Meta,
                &format!(
                    "agente '{nome}' nao encontrado (.nous\\agents do \
projeto + %LOCALAPPDATA%\\Nous\\agents; /agente para a lista)"
                ),
            );
        }
    }
}

/// 5.13 (nova sessao): o comando /novo — a conversa deste projeto
/// recomeca. O daemon grava o marcador de inicio da sessao (por
/// CWD: so esta conversa recomeca); as trocas anteriores saem do
/// contexto do modelo e do restauro da TUI. A memoria (o grafo)
/// NAO e tocada — a sessao e a conversa, a memoria e o grafo. A
/// area limpa ANTES da confirmacao (o Limpar da TUI apaga tudo o
/// que vier antes)
fn sessao_nova_action(base: &str, face: &mut dyn face::Face, cwd: &Path) {
    match post_json(
        base,
        "/v1/sessao/nova",
        &serde_json::json!({"cwd": cwd.display().to_string()}),
    ) {
        Ok(_) => {
            face.clear();
            face.line(
                face::Tone::Ok,
                "nova sessao iniciada neste projeto (a conversa anterior \
ficou na memoria; /novo de novo para recomecar outra vez)",
            );
        }
        Err(e) => face.line(face::Tone::Error, &format!("nova sessao falhou: {e}")),
    }
}

fn main() -> Result<()> {
    // build 4: `nous` sem argumentos = o chat (a cara do user). O
    // clap nao aceita default no subcommand; o pre-processamento so
    // no caso exato de zero argumentos (flags nunca disparam)
    let mut args: Vec<String> = std::env::args().collect();
    if args.len() == 1 {
        args.push("chat".to_string());
    }
    let cli = Cli::parse_from(args);
    let cfg = config::Config::load(&cli.config)?;
    // build 4: guarda contra arranque duplicado do daemon — e TEM
    // de ser antes de abrir o grafo: a segunda abertura morre no
    // storage lock (erro enganoso) e, pior, MEDIDO: com sonda unica
    // no destino, o 2o daemon nao via o 1o a bindar e as duas casas
    // correram ao mesmo tempo. O auto-arranque no logon e o cenario
    // real: o .bat do Startup pode correr com a casa ja a ligar
    if matches!(cli.cmd, Cmd::Daemon) {
        let probe = format!("http://127.0.0.1:{}/v1/stats", cfg.api.port);
        let mut ocupada = false;
        for _ in 0..15 {
            if reqwest::blocking::get(&probe)
                .and_then(|r| r.error_for_status())
                .is_ok()
            {
                ocupada = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        if ocupada {
            println!(
                "ja ha um daemon a escutar na porta {} — a casa esta \
habitada; a sair.",
                cfg.api.port
            );
            return Ok(());
        }
    }
    // data_dir relativo = relativo ao ficheiro do config (nao ao CWD),
    // para o executavel funcionar de qualquer sitio
    let mut data = cfg.data_dir.clone();
    if !data.is_absolute() {
        if let Some(parent) = std::path::Path::new(&cli.config).parent() {
            if !parent.as_os_str().is_empty() {
                data = parent.join(data);
            }
        }
    }
    std::fs::create_dir_all(&data)?;
    let raw = raw::RawLog::open(data.join("raw.jsonl"));
    let mpath = data.join("metrics.json");
    // A casa a correr = ela tem o store (escritor unico). A CLI so abre
    // o grafo para comandos que O precisam e que a casa nao faz pela
    // API (add-source, forget, daemon); os outros passam pela API.
    let house = daemon_base(&cfg);
    let graph: Option<graph::Graph> = match &cli.cmd {
        // o eval e so medicao (nao abre o grafo; corre dentro da
        // casa); o install nao abre o grafo (a casa pode estar
        // habitada: o .rl fica locked)
        Cmd::Init | Cmd::Ingest { .. } | Cmd::Eval | Cmd::Install => None,
        Cmd::Daemon
        | Cmd::AddSource { .. }
        | Cmd::Forget { .. }
        | Cmd::Dedupe { .. }
        | Cmd::SetStatus { .. }
        | Cmd::ClaimAdd { .. }
        | Cmd::SecretRotate { .. }
        | Cmd::SecretRevoke { .. }
        | Cmd::Migrate { .. } => Some(graph::Graph::open(
            &data.join("nous.rl").to_string_lossy(),
        )?),
        _ => {
            if house.is_some() {
                None
            } else {
                Some(graph::Graph::open(&data.join("nous.rl").to_string_lossy())?)
            }
        }
    };
    // v8: cofre de segredos (chave criada no primeiro uso). 6.7: se a
    // passphrase mestra esta ativa (a claim vault-salt existe no
    // grafo), o processo abre BLOQUEADO (fail-closed): o daemon so
    // desbloqueia com `nous vault unlock --passphrase <pp>` (sessao de
    // 30min) e a CLI falha alto em vez de descifrar com chave errada.
    let vault = match &graph {
        Some(g) if secrets::SecretStore::read_salt(g).is_some() => {
            secrets::SecretStore::open_locked(&data)?
        }
        _ => secrets::SecretStore::open(&data)?,
    };

    match cli.cmd {
        Cmd::Init => {
            let m = metrics::Metrics::load(&mpath);
            m.save(&mpath)?;
            println!("nous inicializado.");
            println!("  grafo:   {}", data.join("nous.rl").display());
            println!("  raw:     {}", data.join("raw.jsonl").display());
            println!("  metricas: {}", mpath.display());
            println!("proximo passo: nous add-source <nome> --reliability 0.8");
        }
        Cmd::AddSource { name, domain, reliability } => {
            let domain = domain.unwrap_or_else(|| "desconhecido".into());
            let g = graph
                .as_ref()
                .expect("grafo nao aberto (a casa esta a correr?)");
            g.add_source(&name, &domain, reliability)?;
            println!("fonte '{name}' registada (dominio: {domain}, reliability {reliability}).");
        }
        Cmd::Ingest { source, text, context } => {
            let text = match text {
                Some(t) => t,
                None => {
                    let mut s = String::new();
                    std::io::stdin().read_to_string(&mut s)?;
                    s
                }
            };
            let n = raw.append(&source, context.as_deref(), &text)?;
            println!("RAW #{n} no buffer (fonte: {source}). O sono processa-o com: nous sleep");
        }
        Cmd::Sleep => {
            if let Some(base) = daemon_base(&cfg) {
                // a casa dorme em fio a fundo e responde logo (202);
                // o CLI segue o sono pelo /v1/stats ate ao fim.
                // O ts do ultimo sono e lido ANTES do POST: o sono
                // novo (ou o ja em curso) sempre tera ts mais alto.
                let stats_client = reqwest::blocking::Client::builder()
                    .timeout(std::time::Duration::from_secs(30))
                    .build()?;
                let prev = stats_client
                    .get(format!("{base}/v1/stats"))
                    .send()
                    .ok()
                    .and_then(|r| r.json::<serde_json::Value>().ok());
                let prev_ts = prev
                    .as_ref()
                    .and_then(|s| s["ultimo_sono"]["ts"].as_u64())
                    .unwrap_or(0);
                let v: serde_json::Value = stats_client
                    .post(format!("{base}/v1/sleep"))
                    .send()?
                    .error_for_status()?
                    .json()?;
                if v["status"].as_str() == Some("nada_para_dormir") {
                    println!("nada para dormir (o buffer esta limpo).");
                    return Ok(());
                }
                println!("o bebe foi dormir; a acompanhar...");
                // max ~30min: 180 sondagens a 10s. Termina quando o
                // ultimo_sono e mais novo que o de antes do POST OU
                // quando o buffer esvaziou sem sono em curso (cobertura
                // para a corrida em que o sono termina antes da 1ª sondagem)
                let mut done: Option<serde_json::Value> = None;
                for _ in 0..180 {
                    std::thread::sleep(std::time::Duration::from_secs(10));
                    let s: serde_json::Value = stats_client
                        .get(format!("{base}/v1/stats"))
                        .send()?
                        .error_for_status()?
                        .json()?;
                    let ts = s["ultimo_sono"]["ts"].as_u64().unwrap_or(0);
                    let sleeping = s["a_dormir"].as_bool().unwrap_or(false);
                    let pending = s["pending_raw"].as_u64().unwrap_or(u64::MAX);
                    if !sleeping && (ts > prev_ts || pending == 0) {
                        done = Some(s["ultimo_sono"].clone());
                        break;
                    }
                }
                let ls = match done {
                    Some(l) => l,
                    None => anyhow::bail!("timeout: 30min a esperar pelo sono"),
                };
                if let Some(erro) = ls["erro"].as_str() {
                    anyhow::bail!("o sono falhou: {erro}");
                }
                println!(
                    "sono (via a casa): {} entradas | {} claims extraidas | {} criadas | {} consolidadas | {} suportadas | {} contradicoes | {} marcadas falsas | {} segredos | {} ligacoes | {} substituidas",
                    ls["entries"], ls["claims_extracted"], ls["created"],
                    ls["duplicates"], ls["supports"], ls["contradictions"],
                    ls["marked_false"], ls["secrets"], ls["related"],
                    ls["superseded"]
                );
                return Ok(());
            }
            let g = graph
                .as_ref()
                .expect("grafo nao aberto (a casa esta a correr?)");
            let llm = llm::Llm::new(
                &cfg.llm.base_url,
                &cfg.llm.model,
                &cfg.api_key()?,
                cfg.llm.context_length,
                cfg.llm.max_tokens,
                &cfg.guardrails,
            )?;
            let gates = gates::Gates::from_config(&cfg.gates);
            gates.check_startup(&cfg.llm.base_url)?;
            let mut m = metrics::Metrics::load(&mpath);
            // fase 1: fora da casa, o sono nao regista telemetria
            // (tracker vazio = nunca "instavel"); so serve a CLI
            let ops = telemetry::OpTracker::new();
            let rep = sleep::run(
                &cfg,
                g,
                &raw,
                &llm,
                &mut m,
                None,
                &vault,
                &gates,
                &ops,
                &data.join("lint.jsonl"),
            )?;
            m.raw_entries = raw.total()?;
            m.save(&mpath)?;
            println!(
                "sono: {} entradas | {} claims extraidas | {} criadas | {} consolidadas | {} suportadas | {} contradicoes | {} marcadas falsas | {} segredos | {} ligacoes | {} substituidas | {} filtradas | {} dedupadas | {} chamadas LLM | {} issues lint | {} doom-loops",
                rep.entries, rep.claims_extracted, rep.created, rep.duplicates,
                rep.supports, rep.contradictions, rep.marked_false, rep.secrets,
                rep.related, rep.superseded, rep.filtered, rep.deduped,
                rep.llm_calls, rep.lint_issues, rep.doom_loops
            );
        }
        Cmd::Claims { status } => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value =
                    reqwest::blocking::get(format!("{base}/v1/claims"))?
                        .error_for_status()?
                        .json()?;
                for line in v["claims"].as_array().cloned().unwrap_or_default() {
                    let l = line.as_str().unwrap_or_default();
                    let keep = status
                        .as_deref()
                        .map(|s| l.contains(&format!("] [{s}] [score")))
                        .unwrap_or(true);
                    if keep {
                        println!("{l}");
                    }
                }
                return Ok(());
            }
            let g = graph
                .as_ref()
                .expect("grafo nao aberto (a casa esta a correr?)");
            let claims = g.list_claims(10000)?;
            // linha detalhada (sensibilidade + criado/atualizado);
            // so o prompt do LLM usa a versao magra
            for c in claims
                .into_iter()
                .filter(|c| status.as_deref().map(|s| c.status == s).unwrap_or(true))
            {
                println!("{}", graph::claim_line_full(&c));
            }
        }
        Cmd::Claim { id } => {
            // uma claim por id (a lista so alcancos as mais recentes)
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value =
                    reqwest::blocking::get(format!("{base}/v1/claims?id={id}"))?
                        .error_for_status()?
                        .json()?;
                if let Some(e) = v["error"].as_str() {
                    anyhow::bail!("{e}");
                }
                println!("{}", v["claim"].as_str().unwrap_or_default());
                return Ok(());
            }
            let g = graph
                .as_ref()
                .expect("grafo nao aberto (a casa esta a correr?)");
            match g.claim(&id)? {
                Some(c) => println!("{}", graph::claim_line_full(&c)),
                None => anyhow::bail!("claim '{id}' nao existe"),
            }
        }
        Cmd::Sources => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value =
                    reqwest::blocking::get(format!("{base}/v1/sources"))?
                        .error_for_status()?
                        .json()?;
                let items = v["sources"].as_array().cloned().unwrap_or_default();
                if items.is_empty() {
                    println!("(nenhuma fonte)");
                }
                for s in &items {
                    println!(
                        "[{}] [dominio: {}] [reliability {:.2}]",
                        s["name"].as_str().unwrap_or("?"),
                        s["domain"].as_str().unwrap_or("?"),
                        s["reliability"].as_f64().unwrap_or(0.0),
                    );
                }
                return Ok(());
            }
            let g = graph
                .as_ref()
                .expect("grafo nao aberto (a casa esta a correr?)");
            let items = g.list_sources()?;
            if items.is_empty() {
                println!("(nenhuma fonte)");
            }
            for s in &items {
                println!("[{}] [dominio: {}] [reliability {:.2}]", s.name, s.domain, s.reliability);
            }
        }
        Cmd::Forget { id } => {
            let g = graph
                .as_ref()
                .expect("grafo nao aberto (a casa esta a correr?)");
            if g.claim(&id)?.is_none() {
                anyhow::bail!("claim '{id}' nao existe");
            }
            g.delete_claim(&id)?;
            // se era um segredo, o valor nao fica orphanado no cofre
            vault.delete(&id).ok();
            println!("claim '{id}' apagada do grafo.");
        }
        Cmd::SetStatus { id, status } => {
            let g = graph
                .as_ref()
                .expect("grafo nao aberto (a casa esta a correr?)");
            if g.claim(&id)?.is_none() {
                anyhow::bail!("claim '{id}' nao existe");
            }
            g.update_claim(&id, Some(&status), None)?;
            println!("claim '{id}' agora esta '{status}'.");
        }
        Cmd::ClaimAdd { text, domain, kind, source, status, score, attrs } => {
            let g = graph
                .as_ref()
                .expect("grafo nao aberto (a casa esta a correr?)");
            if text.trim().is_empty() {
                anyhow::bail!("texto vazio");
            }
            if !(0.0..=1.0).contains(&score) {
                anyhow::bail!("score fora de 0..1: {score}");
            }
            if serde_json::from_str::<serde_json::Value>(&attrs).is_err() {
                anyhow::bail!("attrs nao e JSON valido: {attrs}");
            }
            let id = g.next_claim_id()?;
            let draft = graph::ClaimDraft {
                text: text.clone(),
                status: status.clone(),
                score,
                source: source.clone(),
                domain: domain.clone(),
                kind: kind.clone(),
                sensitivity: "personal".to_string(),
                attrs,
                event_time: 0,
            };
            g.create_claim(&id, &draft)?;
            println!(
                "claim {id} criada (tipo {kind}, dominio {domain}). Depois: `nous embed-warm` para o vetor da via semantica."
            );
        }
        Cmd::Relates { id } => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value =
                    reqwest::blocking::get(format!("{base}/v1/relations?id={id}"))?
                        .error_for_status()?
                        .json()?;
                for r in v["relations"].as_array().cloned().unwrap_or_default() {
                    println!(
                        "[{id} -{}-> {}] {}",
                        r["tipo"], r["claim"], r["motivo"]
                    );
                }
                return Ok(());
            }
            let g = graph
                .as_ref()
                .expect("grafo nao aberto (a casa esta a correr?)");
            for (o, k, rr) in g.relations(&id)? {
                println!("[{id} -{k}-> {o}] {rr}");
            }
        }
        Cmd::Secrets { status } => {
            if let Some(base) = daemon_base(&cfg) {
                let url = if status.is_none() {
                    format!("{base}/v1/secrets")
                } else {
                    format!("{base}/v1/secrets?status={}", status.as_deref().unwrap_or(""))
                };
                let v: serde_json::Value =
                    reqwest::blocking::get(url)?.error_for_status()?.json()?;
                let items = v["secrets"].as_array().cloned().unwrap_or_default();
                if items.is_empty() {
                    println!("(nenhum segredo)");
                }
                for s in &items {
                    println!(
                        "[{}] [{}] [dominio: {}] {}",
                        s["id"].as_str().unwrap_or("?"),
                        s["estado"].as_str().unwrap_or("?"),
                        s["dominio"].as_str().unwrap_or("?"),
                        s["texto"].as_str().unwrap_or("")
                    );
                }
                println!("(valores: nunca mostrados aqui - use a API/ask para o user os obter)");
                return Ok(());
            }
            let g = graph
                .as_ref()
                .expect("grafo nao aberto (a casa esta a correr?)");
            let items: Vec<_> = g
                .list_claims(1000)?
                .into_iter()
                .filter(|c| c.kind == "secret")
                .filter(|c| status.as_deref().is_none_or(|s| c.status == s))
                .collect();
            if items.is_empty() {
                println!("(nenhum segredo)");
            }
            for c in &items {
                println!("[{}] [{}] [dominio: {}] {}", c.id, c.status, c.domain, c.text);
            }
            println!("(valores: nunca mostrados aqui - use a API/ask para o user os obter)");
        }
        Cmd::SecretRotate { id, new } => {
            let g = graph
                .as_ref()
                .expect("grafo nao aberto (a casa esta a correr?)");
            let old = g
                .claim(&id)?
                .ok_or_else(|| anyhow::anyhow!("claim '{id}' nao existe"))?;
            if old.kind != "secret" {
                anyhow::bail!("a claim '{id}' nao e um segredo (tipo: {})", old.kind);
            }
            // rotacao deterministica (sem LLM): nova claim com a mesma
            // metadada + valor novo + SUPERSEDES (nova -> antiga)
            let nid = g.next_claim_id()?;
            let draft = graph::ClaimDraft {
                text: old.text.clone(),
                status: "verified".into(),
                score: 1.0,
                source: "user".into(),
                domain: old.domain.clone(),
                kind: "secret".into(),
                sensitivity: "secret".into(),
                attrs: old.attrs.clone(),
                event_time: raw::now_ts() as i64,
            };
            g.create_claim(&nid, &draft)?;
            // 6.7: o escopo (dominio) do segredo antigo segue para o novo
            vault.store_scoped(&nid, &old.domain, &new)?;
            g.add_edge(&nid, &id, "SUPERSEDES", "rotacao de segredo (valor novo substitui o antigo)")?;
            g.update_claim(&id, Some("superseded"), None)?;
            let mut m = metrics::Metrics::load(&mpath);
            m.superseded += 1;
            m.secrets += 1;
            m.save(&mpath).ok();
            println!("segredo rotacionado: {id} (antiga, superseded) -> {nid} (nova).");
            println!("a antiga continua descifravel para perguntas ao passado.");
        }
        Cmd::SecretRevoke { id } => {
            let g = graph
                .as_ref()
                .expect("grafo nao aberto (a casa esta a correr?)");
            let c = g
                .claim(&id)?
                .ok_or_else(|| anyhow::anyhow!("claim '{id}' nao existe"))?;
            if c.kind != "secret" {
                anyhow::bail!("a claim '{id}' nao e um segredo (tipo: {})", c.kind);
            }
            vault.delete(&id)?;
            println!("valor do segredo '{id}' destruido no cofre.");
            println!("a claim permanece (o bebe sabe que existe); o valor ja nao e recuperavel.");
        }
        Cmd::Vault { op, passphrase } => {
            match op.as_str() {
                "status" => {
                    if let Some(base) = daemon_base(&cfg) {
                        let v: serde_json::Value =
                            reqwest::blocking::get(format!("{base}/v1/vault"))?
                                .error_for_status()?
                                .json()?;
                        println!("modo:      {}", v["modo"].as_str().unwrap_or("?"));
                        println!("bloqueado: {}", v["bloqueado"].as_bool().unwrap_or(false));
                        if let Some(s) = v["sessao_expira_em"].as_u64() {
                            if s > 0 {
                                println!("sessao:    expira em {s}s");
                            }
                        }
                        return Ok(());
                    }
                    let g = graph.as_ref().expect("grafo nao aberto?");
                    if secrets::SecretStore::read_salt(g).is_some() {
                        println!("modo:      passphrase (salt no grafo, claim vault-salt)");
                        println!("bloqueado: sim — o daemon arranca bloqueado");
                        println!("desbloquear: nous vault unlock --passphrase <pp>");
                    } else {
                        println!("modo:      aleatorio (v8; chave em data/secret.key)");
                        println!("bloqueado: nao");
                        println!("proteger o cofre: nous vault enable --passphrase <pp> (com o daemon parado)");
                    }
                }
                "enable" => {
                    if daemon_base(&cfg).is_some() {
                        anyhow::bail!(
                            "para o daemon primeiro (o grafo tem escritor unico); \
depois: nous vault enable --passphrase <pp>"
                        );
                    }
                    let pp = passphrase
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .ok_or_else(|| {
                            anyhow::anyhow!("falta a passphrase: nous vault enable --passphrase <pp>")
                        })?;
                    let g = graph.as_ref().expect("grafo nao aberto?");
                    secrets::enable_passphrase(g, &vault, pp)?;
                    println!("passphrase mestra ativada: tudo re-encryptado (rotacao) e o salt ficou no grafo.");
                    println!("o proximo arranque do daemon fica BLOQUEADO (fail-closed no restart); desbloquear com:");
                    println!("  nous vault unlock --passphrase <pp>  (sessao de 30min)");
                }
                "unlock" => {
                    let base = daemon_base(&cfg).ok_or_else(|| {
                        anyhow::anyhow!("o daemon precisa estar a correr (a sessao de 30min vive nele)")
                    })?;
                    let pp = passphrase
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .ok_or_else(|| {
                            anyhow::anyhow!("falta a passphrase: nous vault unlock --passphrase <pp>")
                        })?;
                    let v: serde_json::Value = reqwest::blocking::Client::new()
                        .post(format!("{base}/v1/vault/unlock"))
                        .json(&serde_json::json!({"passphrase": pp}))
                        .send()?
                        .error_for_status()?
                        .json()?;
                    println!(
                        "cofre desbloqueado (sessao de {}s).",
                        v["sessao_segundos"].as_u64().unwrap_or(secrets::SESSION_TTL_SECS as u64)
                    );
                }
                "rotate" => {
                    if let Some(base) = daemon_base(&cfg) {
                        // a casa re-encrypta (escritor unico do cofre)
                        let v: serde_json::Value = reqwest::blocking::Client::new()
                            .post(format!("{base}/v1/vault/rotate"))
                            .json(&serde_json::json!({
                                "passphrase": passphrase.as_deref().unwrap_or("")
                            }))
                            .send()?
                            .error_for_status()?
                            .json()?;
                        println!(
                            "rotacao: {}",
                            v["modo"].as_str().unwrap_or("cofre re-encryptado")
                        );
                        return Ok(());
                    }
                    let g = graph.as_ref().expect("grafo nao aberto?");
                    if secrets::SecretStore::read_salt(g).is_some() {
                        let pp = passphrase
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .ok_or_else(|| {
                                anyhow::anyhow!("modo passphrase: falta --passphrase <pp> para a rotacao")
                            })?;
                        secrets::rotate_passphrase(g, &vault, pp)?;
                        println!("rotacao: tudo re-encryptado; salt novo no grafo.");
                    } else {
                        vault.rotate(None, None)?;
                        println!("rotacao: chave nova em data/secret.key (tudo re-encryptado).");
                    }
                }
                other => {
                    anyhow::bail!("op desconhecida '{other}' (status | enable | unlock | rotate)")
                }
            }
        }
        Cmd::EmbedWarm => {
            let base = daemon_base(&cfg).ok_or_else(|| {
                anyhow::anyhow!("daemon parado (o warmup corre dentro da casa)")
            })?;
            let v: serde_json::Value = reqwest::blocking::Client::new()
                .post(format!("{base}/v1/embed-warm"))
                .send()?
                .error_for_status()?
                .json()?;
            match v["status"].as_str().unwrap_or("desconhecido") {
                "started" => println!(
                    "embed-warm iniciado (fio a fundo) — segue em /v1/stats \
                     (warmup_em_curso, cache_entries) e no daemon.log"
                ),
                "em_curso" => println!("embed-warm ja esta em curso"),
                other => println!("embed-warm: {other}"),
            }
        }
        Cmd::Migrate { path } => {
            if house.is_some() {
                anyhow::bail!("daemon a correr: para-o antes de migrar (escritor unico)");
            }
            let g = graph
                .as_ref()
                .expect("grafo nao aberto (o daemon esta a correr?)");
            let dir = std::path::Path::new(&path);
            let nodes: Vec<migrate::ExportNode> = serde_json::from_str(
                &std::fs::read_to_string(dir.join("neo4j_nodes.json"))
                    .map_err(|e| anyhow::anyhow!("neo4j_nodes.json: {e}"))?,
            )?;
            // supersedes e entidades sao opcionais (export parcial)
            let read_opt = |name: &str| -> String {
                std::fs::read_to_string(dir.join(name)).unwrap_or_default()
            };
            let supers: Vec<migrate::SupPair> =
                serde_json::from_str(&read_opt("neo4j_supersedes.json")).unwrap_or_default();
            let ents: Vec<migrate::EntName> =
                serde_json::from_str(&read_opt("neo4j_entities.json")).unwrap_or_default();
            let rep = migrate::run(g, &nodes, &supers, &ents, &data)?;
            println!(
                "migracao: {} nos lidos | {} claims criadas | {} dedupe | \
                 {} sem texto | {} superseded | {} entidades novas | \
                 {} gates | {} decisoes | {} preferencias | {} factos",
                rep.nodes, rep.created, rep.deduped, rep.skipped_no_text,
                rep.superseded, rep.entities_added, rep.gates,
                rep.decisions, rep.preferences, rep.facts
            );
        }
        Cmd::Dedupe { dry_run } => {
            // o dry-run so le (pode correr com o daemon no ar); o
            // apply escreve (escritor unico — como a migrate)
            if !dry_run && house.is_some() {
                anyhow::bail!(
                    "daemon a correr: para-o antes do dedupe (escritor \
                     unico) — ou corre primeiro com --dry-run"
                );
            }
            let g = graph
                .as_ref()
                .expect("grafo nao aberto (o daemon esta a correr?)");
            let rep = dedupe::run(g, dry_run)?;
            println!(
                "dedupe{}: {} claims no total | {} grupos | {} puros \
                 ({} apagadas) | {} versoes ({} superseded) | {} grupos \
                 com secret (ignorados)",
                if dry_run { " [dry-run]" } else { "" },
                rep.total,
                rep.groups,
                rep.pure,
                rep.deleted,
                rep.versioned,
                rep.superseded,
                rep.skipped_secret
            );
            if dry_run {
                println!(
                    "nada foi escrito; para aplicar, corre sem \
                     --dry-run com o daemon parado"
                );
            }
        }
        Cmd::Gates => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value =
                    reqwest::blocking::get(format!("{base}/v1/gates"))?
                        .error_for_status()?
                        .json()?;
                println!("nivel 1 (config [gates]) - obrigatorios, nunca ultrapassar:");
                for item in v["level1"].as_array().cloned().unwrap_or_default() {
                    let on = item["ativo"].as_bool().unwrap_or(false);
                    println!("  [{}] {}", if on { "ON" } else { "off" }, item["id"].as_str().unwrap_or("?"));
                    println!("      {}", item["descricao"].as_str().unwrap_or(""));
                }
                if v["allow_remote_llm"].as_bool().unwrap_or(false) {
                    println!("  (allow_remote_llm = true)");
                }
                println!("nivel 2 (grafo) - o bebe os aprende; so acrescentam, nunca relaxam o nivel 1:");
                let l2 = v["level2"].as_array().cloned().unwrap_or_default();
                if l2.is_empty() {
                    println!("  (nenhum) - adicionar com: nous gate-add <regra>");
                }
                for g in &l2 {
                    let est = g["estado"].as_str().unwrap_or("?");
                    let estado = match est {
                        "doxa" => "proposed (fora do prompt)",
                        "verified" => "ATIVO (no prompt)",
                        other => other,
                    };
                    println!("  - [{}] {} {}", g["id"].as_str().unwrap_or("?"), estado, g["texto"].as_str().unwrap_or(""));
                }
                return Ok(());
            }
            let g = graph
                .as_ref()
                .expect("grafo nao aberto (a casa esta a correr?)");
            let gates = gates::Gates::from_config(&cfg.gates);
            println!("nivel 1 (config [gates]) - obrigatorios, nunca ultrapassar:");
            for (id, desc, on) in gates.list_level1() {
                println!("  [{}] {id}", if on { "ON" } else { "off" });
                println!("      {desc}");
            }
            if gates.allow_remote() {
                println!("  (allow_remote_llm = true)");
            }
            println!("nivel 2 (grafo) - o bebe os aprende; so acrescentam, nunca relaxam o nivel 1:");
            let l2: Vec<_> = g.list_claims(400)?.into_iter().filter(|c| c.kind == "gate").collect();
            if l2.is_empty() {
                println!("  (nenhum) - adicionar com: nous gate-add <regra>");
            }
            for c in l2 {
                let estado = match c.status.as_str() {
                    "doxa" => "proposed (fora do prompt)",
                    "verified" => "ATIVO (no prompt)",
                    other => other,
                };
                println!("  - [{}] {} {}", c.id, estado, c.text);
            }
        }
        Cmd::Rules => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value =
                    reqwest::blocking::get(format!("{base}/v1/claims?limit=100000"))?
                        .error_for_status()?
                        .json()?;
                let claims: Vec<serde_json::Value> = v["claims"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let l: Vec<&str> = claims
                    .iter()
                    .filter_map(|x| x.as_str())
                    .filter(|l| l.contains("[tipo: action-rule]"))
                    .collect();
                if l.is_empty() {
                    println!("(sem excecoes: por defeito tudo pede autorizacao)");
                }
                for line in l {
                    println!("{line}");
                }
                return Ok(());
            }
            let g = graph
                .as_ref()
                .expect("grafo nao aberto (a casa esta a correr?)");
            let items: Vec<_> = g
                .list_claims(100_000)?
                .into_iter()
                .filter(|c| c.kind == actionpol::KIND)
                .collect();
            if items.is_empty() {
                println!("(sem excecoes: por defeito tudo pede autorizacao)");
            }
            for c in items {
                println!("{}", graph::claim_line_full(&c));
            }
        }
        Cmd::Models => {
            let base = daemon_base(&cfg).ok_or_else(|| {
                anyhow::anyhow!(
                    "daemon em curso nao encontrado (arranca com `nous daemon`)"
                )
            })?;
            let v: serde_json::Value =
                reqwest::blocking::get(format!("{base}/v1/model-catalog"))?
                    .error_for_status()?
                    .json()?;
            if let Some(e) = v.get("erro") {
                anyhow::bail!("{e}");
            }
            let ok = v["renovacao_ok"].as_bool().unwrap_or(false);
            println!(
                "catalogo do provider ({}): {} modelos",
                if ok { "renovado agora" } else { "cache local — a renovacao falhou" },
                v["catalogo"].as_array().map(|a| a.len()).unwrap_or(0)
            );
            if let Some(e) = v["erro_renovacao"].as_str() {
                println!("  (erro: {e})");
            }
            if let Some(p) = v["preferred"].as_str() {
                println!("preferido: {p}");
            }
            let caps = v["capacidades"].clone();
            if let Some(a) = caps["visao"].as_array() {
                if !a.is_empty() {
                    println!("visao:    {}", a.iter().map(|x| x.as_str().unwrap_or_default()).collect::<Vec<_>>().join(", "));
                }
            }
            if let Some(a) = caps["rapido"].as_array() {
                if !a.is_empty() {
                    println!("rapido:   {}", a.iter().map(|x| x.as_str().unwrap_or_default()).collect::<Vec<_>>().join(", "));
                }
            }
            if let Some(ms) = v["metricas"].as_object() {
                if !ms.is_empty() {
                    println!("metricas por modelo:");
                    for (id, s) in ms {
                        println!(
                            "  - {id}: {} pedidos, {} falhas, taxa {:.2}, media {}ms, breaker={}",
                            s["n"],
                            s["falhas"],
                            s["taxa_falhas"].as_f64().unwrap_or(0.0),
                            s["media_ms_sucesso"].as_u64().unwrap_or(0),
                            s["breaker"].as_bool().unwrap_or(false)
                        );
                    }
                }
            }
        }
        Cmd::GateAdd { text, force } => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value = reqwest::blocking::Client::new()
                    .post(format!("{base}/v1/gates/add"))
                    .json(&serde_json::json!({"text": text, "force": force}))
                    .send()?
                    .json()?;
                if let Some(err) = v.get("error") {
                    anyhow::bail!("{err}");
                }
                println!("gate nivel 2 {} proposto (PROPOSED — fora do prompt).", v["id"]);
                println!("aprovar com: nous gate-approve {}", v["id"]);
                return Ok(());
            }
            // 4.5: nasce proposed (doxa) — so a aprovacao explicita
            // (gate-approve) o torna ativo no prompt
            let g = graph
                .as_ref()
                .expect("grafo nao aberto (a casa esta a correr?)");
            let c = taskrules::propose(g, &text, force)?;
            println!("gate nivel 2 {} proposto (PROPOSED — fora do prompt).", c.id);
            println!("aprovar com: nous gate-approve {}", c.id);
        }
        Cmd::GateApprove { id } => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value = reqwest::blocking::Client::new()
                    .post(format!("{base}/v1/gates/approve"))
                    .json(&serde_json::json!({"id": id}))
                    .send()?
                    .json()?;
                if let Some(err) = v.get("error") {
                    anyhow::bail!("{err}");
                }
                println!("gate {id} aprovado: agora e ATIVO e o bebe o segue nos asks.");
                return Ok(());
            }
            let g = graph
                .as_ref()
                .expect("grafo nao aberto (a casa esta a correr?)");
            taskrules::approve(g, &id)?;
            println!("gate {id} aprovado: agora e ATIVO e o bebe o segue nos asks.");
        }
        Cmd::GateFix { id, text } => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value = reqwest::blocking::Client::new()
                    .post(format!("{base}/v1/gates/fix"))
                    .json(&serde_json::json!({"id": id, "text": text}))
                    .send()?
                    .json()?;
                if let Some(err) = v.get("error") {
                    anyhow::bail!("{err}");
                }
                println!("nova versao {} criada; a {} fica superseded (nunca apagada).", v["id"], id);
                return Ok(());
            }
            let g = graph
                .as_ref()
                .expect("grafo nao aberto (a casa esta a correr?)");
            let c = taskrules::correct(g, &id, &text)?;
            println!("nova versao {} criada; a {id} fica superseded (nunca apagada).", c.id);
        }
        Cmd::Feedback { ask_id, action, reason, edited } => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value = reqwest::blocking::Client::new()
                    .post(format!("{base}/v1/feedback"))
                    .json(&serde_json::json!({
                        "ask_id": ask_id,
                        "action": action,
                        "reason": reason,
                        "edited": edited,
                    }))
                    .send()?
                    .error_for_status()?
                    .json()?;
                println!("feedback {} guardado no ask {ask_id}.", v["action"]);
                return Ok(());
            }
            // sem a casa: o mesmo caminho, localmente (os ficheiros
            // do loop de aprendizagem estao no data_dir)
            let g = graph
                .as_ref()
                .expect("grafo nao aberto (a casa esta a correr?)");
            let ask_log = feedback::AskLog::open(data.join("ask_log.jsonl"));
            let error_log = feedback::ErrorLog::open(data.join("error_log.jsonl"));
            let record = ask_log.lookup(&ask_id).ok_or_else(|| {
                anyhow::anyhow!("ask '{ask_id}' desconhecido (fora do log ou rotacionado)")
            })?;
            let reason = reason.unwrap_or_default();
            let edited = edited.unwrap_or_default();
            if action == "edit" && edited.trim().is_empty() {
                anyhow::bail!("action=edit sem --edited");
            }
            if !["accept", "reject", "edit"].contains(&action.as_str()) {
                anyhow::bail!("action invalida (accept|reject|edit)");
            }
            let ts = raw::now_ts() as i64;
            g.store_feedback(&format!("fb-{ask_id}"), &ask_id, ts, &action, &reason, &edited)?;
            {
                let mut m = metrics::Metrics::load(&mpath);
                m.feedback_total += 1;
                match action.as_str() {
                    "accept" => m.feedback_accept += 1,
                    "reject" => m.feedback_reject += 1,
                    "edit" => m.feedback_edit += 1,
                    _ => {}
                }
                m.save(&mpath).ok();
            }
            let delta = match action.as_str() {
                "accept" => 0.05,
                "reject" => -0.05,
                _ => -0.025,
            };
            for cid in &record.claim_ids {
                if let Ok(Some(c)) = g.claim(cid) {
                    if c.source != "user" {
                        let cur = g.source_reliability(&c.source).unwrap_or(0.5);
                        g.set_source_reliability(&c.source, cur + delta).ok();
                    }
                }
            }
            if action == "accept" {
                let gids: Vec<String> = record
                    .claim_ids
                    .iter()
                    .filter_map(|cid| g.claim(cid).ok().flatten())
                    .filter(|c| c.kind == "gate" && c.status == "verified")
                    .map(|c| c.id)
                    .collect();
                taskrules::on_accept(g, &gids).ok();
            }
            let correcao = if action == "edit" { edited.as_str() } else { reason.as_str() };
            if action != "accept" && !correcao.trim().is_empty() {
                error_log.append(&feedback::ErrorEntry {
                    key: ask_id.clone(),
                    ts,
                    question: record.question.clone(),
                    correction: correcao.trim().to_string(),
                }).ok();
                if let Some(s) = feedback::golden_sample(&record, correcao) {
                    feedback::upsert_golden(&data.join("golden.json"), &s).ok();
                    println!("amostra golden {} criada (4.3: o conjunto cresce com o uso).", s.id);
                }
            }
            println!("feedback {action} guardado no ask {ask_id}.");
        }
        Cmd::Conflicts => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value =
                    reqwest::blocking::get(format!("{base}/v1/conflicts"))?
                        .error_for_status()?
                        .json()?;
                let abertos = v["abertos"].as_array().cloned().unwrap_or_default();
                if abertos.is_empty() {
                    println!("sem contradicoes abertas.");
                    return Ok(());
                }
                for p in &abertos {
                    println!("{}", p["pergunta"].as_str().unwrap_or(""));
                    println!("  A: [{}] {} ({}, score {})", p["a"]["id"], p["a"]["texto"], p["a"]["fonte"], p["a"]["score"]);
                    println!("  B: [{}] {} ({}, score {})", p["b"]["id"], p["b"]["texto"], p["b"]["fonte"], p["b"]["score"]);
                    println!("resolver com: nous arbitrate <vencedor> <perdedor> [--motivo ...]");
                }
                return Ok(());
            }
            let g = graph
                .as_ref()
                .expect("grafo nao aberto (a casa esta a correr?)");
            let pairs = arbitration::open_pairs(g)?;
            if pairs.is_empty() {
                println!("sem contradicoes abertas.");
                return Ok(());
            }
            for p in &pairs {
                println!("{}", arbitration::question(p));
                println!("  A: [{}] {} ({}, score {})", p.a.id, p.a.text, p.a.source, p.a.score);
                println!("  B: [{}] {} ({}, score {})", p.b.id, p.b.text, p.b.source, p.b.score);
                println!("resolver com: nous arbitrate <vencedor> <perdedor> [--motivo ...]");
            }
        }
        Cmd::Arbitrate { winner, loser, motivo } => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value = reqwest::blocking::Client::new()
                    .post(format!("{base}/v1/conflicts/resolve"))
                    .json(&serde_json::json!({
                        "winner": winner, "loser": loser,
                        "motivo": motivo,
                    }))
                    .send()?
                    .json()?;
                if let Some(err) = v.get("error") {
                    anyhow::bail!("{err}");
                }
                println!("decisao {} registada: {winner} manda; {loser} fica superseded (nunca apagada).", v["decisao"]);
                return Ok(());
            }
            let g = graph
                .as_ref()
                .expect("grafo nao aberto (a casa esta a correr?)");
            let c = arbitration::resolve(g, &winner, &loser, &motivo.unwrap_or_default(), "user")?;
            println!("decisao {} registada: {winner} manda; {loser} fica superseded (nunca apagada).", c.id);
        }
        Cmd::Stats => {
            if let Some(base) = daemon_base(&cfg) {
                let v: serde_json::Value =
                    reqwest::blocking::get(format!("{base}/v1/stats"))?
                        .error_for_status()?
                        .json()?;
                println!("entradas RAW:       {}", v["raw_entries"]);
                println!("sonos executados:   {}", v["sleep_runs"]);
                println!("claims no grafo:    {}", v["claims_total"]);
                println!("  doxa:       {}", v["by_status"]["doxa"]);
                println!("  verified:   {}", v["by_status"]["verified"]);
                println!("  disputed:   {}", v["by_status"]["disputed"]);
                println!("  false:      {}", v["by_status"]["false"]);
                println!("  superseded: {}", v["by_status"]["superseded"]);
                println!("  deprecated: {}", v["by_status"]["deprecated"]);
                println!("pendentes no buffer: {}", v["pending_raw"]);
                println!("perguntas:          {}", v["asks"]);
                println!("  'nao sei':        {}", v["dont_know"]);
                println!("segredos guardados: {}", v["secrets"]);
                println!("ligacoes criadas:   {}", v["related"]);
                println!("substituidas:       {}", v["superseded"]);
                println!("feedback (4.1):     {} total ({} aceitos, {} rejeitados, {} editados)",
                    v["feedback_total"], v["feedback_accept"], v["feedback_reject"], v["feedback_edit"]);
                return Ok(());
            }
            let g = graph
                .as_ref()
                .expect("grafo nao aberto (a casa esta a correr?)");
            let m = metrics::Metrics::load(&mpath);
            let total = g.total_claims()?;
            let raw_total = raw.total()?;
            println!("entradas RAW:       {raw_total}");
            println!("sonos executados:   {}", m.sleep_runs);
            println!("claims no grafo:    {total}");
            println!("  doxa:       {}", g.count_by_status("doxa")?);
            println!("  verified:   {}", g.count_by_status("verified")?);
            println!("  disputed:   {}", g.count_by_status("disputed")?);
            println!("  false:      {}", g.count_by_status("false")?);
            println!("  superseded: {}", g.count_by_status("superseded")?);
            println!("  deprecated: {}", g.count_by_status("deprecated")?);
            println!("criadas no sono:    {}", m.claims_new);
            println!("duplicadas:         {}", m.duplicates);
            println!("suportes:           {}", m.supports);
            println!("contradicoes:       {}", m.contradictions);
            println!("marcadas falsas:    {}", m.marked_false);
            println!("perguntas:          {}", m.asks);
            println!("  'nao sei':        {}", m.dont_know);
            println!("segredos guardados: {}", m.secrets);
            println!("ligacoes criadas:   {}", m.related);
            println!("substituidas:       {}", m.superseded);
            // aviso (P6): buffer por dormir ha demasiado tempo
            let cursor = g.meta_value("raw_cursor")?;
            let pending = raw_total.saturating_sub(cursor as u64);
            let last_sleep = g.meta_value("last_sleep_ts")?;
            let now = raw::now_ts();
            let stale = (cfg.idle.warn_stale_hours * 3600) as i64;
            if pending > 0 && last_sleep > 0 && (now - last_sleep) > stale {
                println!(
                    "AVISO: o bebe tem {pending} entradas sem dormir ha {}h \
                     - revisa a seccao [idle] do config (log: data/daemon.log)",
                    (now - last_sleep) / 3600
                );
            }
        }
        Cmd::Lint => {
            if let Some(base) = daemon_base(&cfg) {
                // a casa e a escritora do grafo: o lint corre no fim
                // de cada sono; aqui mostra-se o ultimo relatorio
                let v: serde_json::Value = reqwest::blocking::get(format!("{base}/v1/lint"))?
                    .error_for_status()?
                    .json()?;
                print_lint_report(&v);
                return Ok(());
            }
            let g = graph
                .as_ref()
                .expect("grafo nao aberto (a casa esta a correr?)");
            let r = lint::run(g)?;
            let path = data.join("lint.jsonl");
            lint::store(&path, &r)?;
            let v = serde_json::to_value(&r)?;
            print_lint_report(&v);
        }
        Cmd::Eval => {
            let Some(base) = daemon_base(&cfg) else {
                anyhow::bail!("o eval corre dentro da casa (medicao, nao conversacao); arranca com: nous daemon");
            };
            let client = reqwest::blocking::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .build()?;
            // o ts do ultimo eval antes do POST: a corrida nova (ou a ja
            // em curso) sempre tera ts mais alto
            let prev_ts = client
                .get(format!("{base}/v1/evals/stats"))
                .send()
                .ok()
                .and_then(|r| r.json::<serde_json::Value>().ok())
                .and_then(|s| s["ultimo"]["ts"].as_u64())
                .unwrap_or(0);
            let resp = client.post(format!("{base}/v1/evals/run")).send()?;
            let code = resp.status().as_u16();
            if code == 409 {
                println!("ja ha um eval a correr; a acompanhar...");
            } else {
                println!("eval arrancado (cada amostra e um ask real, ~15-25s); a acompanhar...");
            }
            // max ~20min: 120 sondagens a 10s
            let mut done: Option<serde_json::Value> = None;
            for _ in 0..120 {
                std::thread::sleep(std::time::Duration::from_secs(10));
                let s: serde_json::Value = client
                    .get(format!("{base}/v1/evals/stats"))
                    .send()?
                    .error_for_status()?
                    .json()?;
                let running = s["a_correr"].as_bool().unwrap_or(false);
                let ts = s["ultimo"]["ts"].as_u64().unwrap_or(0);
                if !running && ts > prev_ts {
                    done = Some(s["ultimo"].clone());
                    break;
                }
            }
            let r = match done {
                Some(r) => r,
                None => anyhow::bail!("timeout: 20min a esperar pelo eval"),
            };
            if let Some(erro) = r["erro"].as_str() {
                anyhow::bail!("o eval falhou: {erro}");
            }
            println!(
                "eval: {}/{} amostras passaram (pass rate {:.1}%, media {:.2}, recall medio {:.2})",
                r["passed"].as_u64().unwrap_or(0),
                r["total"].as_u64().unwrap_or(0),
                r["pass_rate"].as_f64().unwrap_or(0.0) * 100.0,
                r["avg_overall"].as_f64().unwrap_or(0.0),
                r["avg_recall"].as_f64().unwrap_or(0.0),
            );
            for s in r["samples"].as_array().cloned().unwrap_or_default() {
                let mark = if s["passed"].as_bool().unwrap_or(false) { "OK  " } else { "FALH" };
                println!(
                    "  [{mark}] {} (overall {:.2}, recall {:.1}, naosei {:.1})",
                    s["id"].as_str().unwrap_or("?"),
                    s["overall"].as_f64().unwrap_or(0.0),
                    s["recall"].as_f64().unwrap_or(0.0),
                    // lenient: runs antigos no grafo usam a chave pt
                    s.get("dont_know")
                        .or_else(|| s.get("naosei"))
                        .and_then(|x| x.as_f64())
                        .unwrap_or(0.0),
                );
            }
        }
        Cmd::Core { op, text, old, new } => {
            // 6.2: bloco de memoria core. Escrita: so o daemon (o
            // sono tambem escreve no reabastecimento — escritor
            // unico); sem a casa, a CLI toca no ficheiro diretamente.
            if op == "show" {
                if let Some(base) = daemon_base(&cfg) {
                    let v: serde_json::Value =
                        reqwest::blocking::get(format!("{base}/v1/core_memory"))?
                            .error_for_status()?
                            .json()?;
                    print_core_view(
                        v["texto"].as_str().unwrap_or(""),
                        v["versao"].as_u64().unwrap_or(0),
                    );
                } else {
                    let m = coremem::CoreStore::open(&data).load()?;
                    print_core_view(&m.text, m.version as u64);
                }
                return Ok(());
            }
            if let Some(base) = daemon_base(&cfg) {
                let body = serde_json::json!({
                    "op": op,
                    "texto": text,
                    "old": old,
                    "new": new,
                });
                let v: serde_json::Value = reqwest::blocking::Client::new()
                    .post(format!("{base}/v1/core_memory"))
                    .json(&body)
                    .send()?
                    .json()?;
                if let Some(err) = v.get("error") {
                    anyhow::bail!("{err}");
                }
                println!(
                    "bloco atualizado (v{}, {} chars)",
                    v["versao"].as_u64().unwrap_or(0),
                    v["texto"].as_str().unwrap_or("").chars().count()
                );
            } else {
                let store = coremem::CoreStore::open(&data);
                let ts = crate::raw::now_ts();
                let m = match op.as_str() {
                    "set" => {
                        let t = text
                            .ok_or_else(|| anyhow::anyhow!("falta --text (op=set)"))?;
                        store.set(&t, ts)?
                    }
                    "replace" => {
                        let o = old
                            .ok_or_else(|| anyhow::anyhow!("falta --old (op=replace)"))?;
                        let n = new
                            .ok_or_else(|| anyhow::anyhow!("falta --new (op=replace)"))?;
                        store.replace(&o, &n, ts)?
                    }
                    "rollback" => store.rollback(ts)?,
                    other => anyhow::bail!("op desconhecida: {other} (show|set|replace|rollback)"),
                };
                println!(
                    "bloco atualizado (v{}, {} chars)",
                    m.version,
                    m.text.chars().count()
                );
            }
        }
        Cmd::Install => {
            // build 4: o instalador (nao toca o grafo: a casa pode
            // estar habitada ou a ser instalada pela primeira vez)
            run_install(&cfg, &data)?;
        }
        Cmd::Chat => {
            // pista B: o chat opera ATRAVES da casa (o daemon e o
            // escritor unico do grafo e o executor das acoes).
            // build 5: duas caras — a TUI quando ha terminal de
            // verdade (o user esta na frente); a cara de texto no
            // resto (pipe, ssh, log). A TUI falha a arrancar =
            // queda limpa para o texto
            let base = daemon_base(&cfg).ok_or_else(|| {
                anyhow::anyhow!("a casa nao esta a correr: arranca o `nous daemon` primeiro")
            })?;
            use std::io::IsTerminal;
            if std::io::stdout().is_terminal() {
                let cwd = std::env::current_dir().unwrap_or_default();
                let (projeto, marker) = detect_project(&cwd);
                if let Err(e) =
                    tui::run(&base, &cwd.display().to_string(), &projeto, &marker)
                {
                    println!("(TUI: {e} — a cair para o modo texto)");
                    repl(&base)?;
                }
            } else {
                repl(&base)?;
            }
        }
        Cmd::Daemon => {
            // build 4: a guarda contra arranque duplicado vive no
            // main, ANTES da abertura do grafo (uma segunda abertura
            // morre no storage lock com erro enganoso; MEDIDO: duas
            // casas a correr ao mesmo tempo com sonda unica)
            let g = graph.expect("daemon precisa do grafo");
            let llm = llm::Llm::new(
                &cfg.llm.base_url,
                &cfg.llm.model,
                &cfg.api_key()?,
                cfg.llm.context_length,
                cfg.llm.max_tokens,
                &cfg.guardrails,
            )?;
            let d = daemon::Daemon::new(&cfg, g, raw, llm, &data, vault)?;
            d.run()?;
        }
    }
    Ok(())
}

/// 6.2: mostrar o bloco de memoria core (API e CLI direta usam a
/// mesma forma)
fn print_core_view(text: &str, versao: u64) {
    if text.is_empty() {
        println!(
            "(bloco vazio - o sono reabastece com as claims de score \
mais alto, ou: nous core set --text <texto>)"
        );
        return;
    }
    println!("versao: {versao}");
    println!("{text}");
}

/// 3.5 (plano RAG): mostrar o relatorio de lint (JSON igual ao que
/// fica em data/lint.jsonl e no GET /v1/lint)
fn print_lint_report(v: &serde_json::Value) {
    println!(
        "lint: {} claims | {} issues | {} contradicoes abertas | {} rebaixadas | {} deadline vencidas",
        v["claims"],
        v["issues"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0),
        v["open_contradictions"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0),
        v["demoted"],
        v["deprecated"],
    );
    for i in v["issues"].as_array().cloned().unwrap_or_default() {
        println!(
            "  [{}] {} ({}x): {}",
            i["severity"],
            i["code"],
            i["count"],
            i["samples"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|s| s.as_str().unwrap_or_default().to_string())
                .collect::<Vec<_>>()
                .join(" | ")
        );
    }
    for q in v["open_contradictions"].as_array().cloned().unwrap_or_default() {
        println!("  contradicao aberta: {} — qual manda?", q.as_str().unwrap_or_default());
    }
}

#[cfg(test)]
mod tests {
    use super::{candidatos_imagem, detect_project, imagens_de};

    /// dir temporario unico com os ficheiros dados
    fn tmp_proj(nome: &str, ficheiros: &[&str]) -> std::path::PathBuf {
        let base = std::env::temp_dir().join(format!(
            "nous_repl_test_{}_{nome}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        for f in ficheiros {
            std::fs::write(base.join(f), "").unwrap();
        }
        base
    }

    #[test]
    fn detect_project_acha_o_cargotoml() {
        let dir = tmp_proj("cargo", &["Cargo.toml"]);
        let (nome, marker) = detect_project(&dir);
        assert!(nome.ends_with("_cargo"), "nome errado: {nome}");
        assert_eq!(marker, "Cargo.toml");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detect_project_sobe_para_a_raiz_do_projeto() {
        // o CWD pode ser um subdiretorio; a deteccao sobe ate o
        // marcador (a raiz do projeto)
        let dir = tmp_proj("sobe", &["Cargo.toml"]);
        let sub = dir.join("src").join("modules");
        std::fs::create_dir_all(&sub).unwrap();
        let (nome, marker) = detect_project(&sub);
        assert_eq!(marker, "Cargo.toml");
        // o nome e o da raiz (onde vive o marcador), nao do CWD
        assert!(nome.ends_with("sobe"), "nome errado: {nome}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detect_project_sem_marcador_devolve_vazio() {
        let dir = tmp_proj("vazio", &["leia-me.txt"]);
        let (nome, marker) = detect_project(&dir);
        assert!(nome.is_empty(), "nao deveria achar projeto: {nome}");
        assert!(marker.is_empty(), "nao deveria achar marcador: {marker}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ===== build 5.4: deteccao de caminhos de imagem =====

    #[test]
    fn candidatos_reconhece_extensoes_e_ignora_o_resto() {
        assert_eq!(
            candidatos_imagem("analisa C:\\a\\b\\erro.png"),
            vec!["C:\\a\\b\\erro.png".to_string()]
        );
        // extensao maiuscula: o mesmo caminho
        assert_eq!(
            candidatos_imagem("olha foto.JPG"),
            vec!["foto.JPG".to_string()]
        );
        // sem extensao de imagem: nenhum
        assert!(candidatos_imagem("ver o ficheiro C:\\a\\b\\x.txt").is_empty());
        // URL nao e caminho local
        assert!(candidatos_imagem("ver https://x.com/a.png").is_empty());
        // ".png" so (nada antes do ponto): nao e caminho
        assert!(candidatos_imagem("a extensao .png").is_empty());
        // sem imagem: vazio
        assert!(candidatos_imagem("ola como estas").is_empty());
    }

    #[test]
    fn candidatos_respeita_as_aspas_do_arrastar() {
        // o Windows Terminal arranca o caminho com espacos
        assert_eq!(
            candidatos_imagem(r#"olha "C:\meu dir\foto.png" aqui"#),
            vec!["C:\\meu dir\\foto.png".to_string()]
        );
        // build 5.6.1: sem aspas e com espacos — o terminal cola o
        // caminho cru; a via "junta" apanha o inteiro (o resto so
        // conta se existir — o filtro de imagens_de e que protege)
        assert_eq!(
            candidatos_imagem("ver C:\\a b\\x.png"),
            vec!["C:\\a b\\x.png".to_string(), "b\\x.png".to_string()]
        );
    }

    #[test]
    fn imagens_de_separa_texto_e_caminhos_validos() {
        let d = tmp_proj("img", &["erro.png", "nota.txt"]);
        // caminho absoluto que existe: sai do texto, entra na lista
        let p = d.join("erro.png").to_string_lossy().to_string();
        let (q, imgs) = imagens_de(&d, &format!("analisa {p} por favor"));
        assert_eq!(q, "analisa por favor");
        assert_eq!(imgs, vec![p.clone()]);
        // relativo ao CWD: resolve
        let (q2, imgs2) = imagens_de(&d, "olha erro.png");
        assert_eq!(q2, "olha");
        assert_eq!(imgs2, vec![d.join("erro.png").to_string_lossy().to_string()]);
        // caminho que NAO existe: fica no texto (nao inventamos)
        let (q3, imgs3) = imagens_de(&d, "ver C:\\nao\\existe.png ok");
        assert_eq!(q3, "ver C:\\nao\\existe.png ok");
        assert!(imgs3.is_empty());
        // so a imagem: pergunta de defeito
        let (q4, _i4) = imagens_de(&d, &p);
        assert_eq!(q4, "analisa esta imagem");
        // build 5.6.1: caminho colado SEM aspas e COM espacos
        // (o paste do terminal): o inteiro e a imagem
        let fp = d.join("meu shot.png");
        std::fs::write(&fp, b"x").unwrap();
        let (q5, i5) = imagens_de(&d, &format!("olha {} pf", fp.to_string_lossy()));
        assert_eq!(i5, vec![fp.to_string_lossy().to_string()]);
        assert_eq!(q5, "olha pf");
        let _ = std::fs::remove_dir_all(&d);
    }
}
