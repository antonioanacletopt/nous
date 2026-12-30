//! build 5.15 (phase 4): the UI's language (pt/en), selectable in the
//! config ([linguagem] lingua). The code, the logs and the DATA do not
//! change — only what the USER sees (TUI, REPL, the daemon's messages).
//! The PT/EN tables live in the SAME place (the parity is visible in
//! the review: one line per message, both columns side by side).

/// the two supported languages (closed scope: another language = a new
/// build)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Idioma {
    Pt,
    En,
}

impl Idioma {
    /// 5.18d: the BASE is English. "pt" (case-insensitive) => Pt;
    /// everything else ("en", missing, unknown) => En. A machine that
    /// wants Portuguese says so explicitly in the config ([linguagem]
    /// lingua = "pt"); a fresh install speaks English
    pub fn parse(s: &str) -> Self {
        if s.trim().eq_ignore_ascii_case("pt") {
            Idioma::Pt
        } else {
            Idioma::En
        }
    }
}

/// (key, pt, en) — the complete table, one line per message. The key
/// is the stable identifier (the code side); the two columns are the
/// templates. Format holes ({}) stay in both columns at the same
/// position (the caller does the format!). The PT column must stay
/// byte for byte the message from before 5.15 (the golden set and the
/// users already know that wording).
pub const TABLE: &[(&str, &str, &str)] = &[
    // daemon: startup + sleep/lint
    ("up_env_nao_def", "variavel de ambiente {} nao definida (chave do upstream)", "environment variable {} not set (the upstream key)"),
    ("vigia_falha", "falha ao arrancar o vigia do sono: {}", "failed to start the sleep watcher: {}"),
    ("a_dormir", "a_dormir: o sono esta a correr o lint", "asleep: the sleep is running the lint"),
    ("lint_guardar", "lint correu mas falhou ao guardar: {}", "lint ran but failed to save: {}"),
    ("lint_erro", "lint: {}", "lint: {}"),
    ("sem_relatorio", "sem relatorio ainda: o sono grava o lint no fim (ou: GET /v1/lint?run=1)", "no report yet: the sleep writes the lint at the end (or: GET /v1/lint?run=1)"),
    // daemon: HTTP (the shared errors)
    ("json_invalido", "JSON invalido: {}", "invalid JSON: {}"),
    ("corpo_ilegivel", "corpo ilegivel", "unreadable body"),
    ("rota_desconhecida", "rota desconhecida", "unknown route"),
    ("token_necessario", "token necessario (Authorization: Bearer <token> ou entra em /)", "token required (Authorization: Bearer <token> or log in at /)"),
    ("claim_ou_embed_ausente", "claim ou embed ausente (id_a ou id_b)", "claim or embed missing (id_a or id_b)"),
    ("sem_id", "sem id (ex.: /v1/relations?id=c38)", "missing id (e.g.: /v1/relations?id=c38)"),
    ("faltam_ids", "faltam os parametros id_a= e id_b=", "missing the id_a= and id_b= parameters"),
    ("claim_nao_encontrada", "claim nao encontrada", "claim not found"),
    ("sem_salt", "sem salt no grafo (claim vault-salt) — ativar primeiro com `nous vault enable`", "no salt in the graph (vault-salt claim) - enable it first with `nous vault enable`"),
    ("op_clear_desconhecida", "op desconhecida (clear)", "unknown op (clear)"),
    ("sem_upstream_config", "sem upstream configurado no config", "no upstream configured in the config"),
    ("cofre_sem_passphrase", "o cofre nao usa passphrase (modo aleatorio)", "the vault does not use a passphrase (random mode)"),
    ("rotacao_passphrase", "rotacao em modo passphrase exige o campo 'passphrase'", "rotation in passphrase mode requires the 'passphrase' field"),
    // daemon: processes + diffs
    ("proc_nao_encontrado", "processo nao encontrado: {}", "process not found: {}"),
    ("falta_id", "falta o 'id'", "missing 'id'"),
    ("falta_rid", "falta o 'rid' (ou esta no formato errado)", "missing 'rid' (or in the wrong format)"),
    ("sem_snapshots", "nada para mostrar: o ask nao deixou snapshots (sem mudancas, ou sem o campo snap)", "nothing to show: the ask left no snapshots (no changes, or no snap field)"),
    ("op_snap_desconhecida", "op desconhecida (set|replace|rollback)", "unknown op (set|replace|rollback)"),
    // daemon: vision + canvas + web + memory
    ("visao_upstream_nao_config", "visao: o upstream nao esta configurado ([upstream])", "vision: the upstream is not configured ([upstream])"),
    ("visao_nenhum_modelo", "visao: nenhum modelo aceitou a imagem (ultimo erro: {})", "vision: no model accepted the image (last error: {})"),
    ("canvas_escrever", "nao escrevi o canvas: {}", "could not write the canvas: {}"),
    ("uso_web", "uso: web <url http ou https>", "usage: web <url http or https>"),
    ("http_status", "http: status {} no servidor", "http: server status {}"),
    ("pagina_teto", "pagina acima do teto (5 MB)", "page above the cap (5 MB)"),
    ("sem_texto_pagina", "sem texto extraiivel na pagina (so JS?)", "no extractable text on the page (JS only?)"),
    ("uso_memoria", "uso: memoria <ficheiro .md>", "usage: memory <file .md>"),
    ("ficheiro_nao_encontrado", "ficheiro nao encontrado: {} (apagado ou caminho errado)", "file not found: {} (deleted or wrong path)"),
    ("leitura_erro", "leitura: {}", "read: {}"),
    ("ficheiro_teto", "ficheiro acima do teto (512 KB)", "file above the cap (512 KB)"),
    ("ficheiro_sem_texto", "ficheiro sem texto para ingerir (demasiado pequeno?)", "file has no text to ingest (too small?)"),
    // daemon: shell + backup + session
    ("lancar_comando", "falha ao lancar o comando: {}", "failed to launch the command: {}"),
    ("timeout_fundo", "timeout 120s (o comando continua em fundo)", "timeout 120s (the command keeps running in the background)"),
    ("falta_campo_cmd", "falta o campo cmd", "missing the cmd field"),
    ("auth_necessaria", "autorizacao necessaria (approved=true)", "authorization required (approved=true)"),
    ("checkpoint_ok", "checkpoint commit no repo {} (o trabalho pendente fica protegido)", "checkpoint commit in repo {} (pending work is now protected)"),
    ("copiados", "{} ficheiros copiados para {}", "{} files copied to {}"),
    ("sem_backup", "sem modo de backup (cwd desconhecido)", "no backup mode (unknown cwd)"),
    ("uso_sessao", "uso: {\"cwd\": \"<pasta do projeto>\"}", "usage: {\"cwd\": \"<project folder>\"}"),
    // daemon: the agent (steps + review)
    ("user_recusou", "O user recusou os ultimos comandos; a tarefa fica em suspenso ate o user autorizar algo.", "The user refused the last commands; the task is on hold until the user authorizes something."),
    ("falta_campo_tarefa", "falta o campo tarefa", "missing the tarefa field"),
    ("tarefa_leve", "tarefa leve ou sem execucao", "light task or no execution"),
    ("sem_router", "sem upstream ou router de modelos", "no upstream or model router"),
    ("revisor_indisponivel", "revisor indisponivel: {}", "reviewer unavailable: {}"),
    ("faltam_tarefa_ou_resposta", "faltam tarefa ou resposta", "missing tarefa or resposta"),
    // daemon: feedback + gates + entities
    ("falta_ask_id", "falta ask_id e/ou action invalida (accept|reject|edit)", "missing ask_id and/or invalid action (accept|reject|edit)"),
    ("ask_desconhecido", "ask '{}' desconhecido (fora do log ou rotacionado)", "ask '{}' unknown (out of the log or rotated)"),
    ("edit_sem_texto", "action=edit sem o texto 'edited'", "action=edit without the 'edited' text"),
    ("operacao_desconhecida", "operacao desconhecida", "unknown operation"),
    ("op_ent_obrig", "op (grow|alias) + name / canonical+alias obrigatorios", "op (grow|alias) + name / canonical+alias required"),
    // daemon: the ask
    ("falta_pergunta_param", "falta o parametro pergunta=", "missing the pergunta= parameter"),
    ("falta_campo_pergunta", "falta o campo pergunta", "missing the pergunta field"),
    ("upstream_vazio", "upstream: resposta vazia", "upstream: empty response"),
    ("memoria_falhou", "memoria (o {} falhou)", "memory path ({} failed)"),
    ("falha_no_upstream", "falha no upstream", "upstream failure"),
    ("falha_no_ask", "falha no ask", "ask failure"),
    ("sessao_sem_resposta", "(pedido falhou: sem resposta)", "(request failed: no answer)"),
    ("pedido_cancelado", "pedido cancelado", "request cancelled"),
    // daemon: the scheduled tasks (16t)
    ("tarefa_nao_existe", "tarefa nao encontrada: {}", "task not found: {}"),
    ("aviso_degradado", "[aviso] A chamada principal ({}) falhou: {}. Esta resposta vem do caminho com memoria (modo degradado).\n\n", "[warning] The main call ({}) failed: {}. This answer comes from the memory path (degraded mode).\n\n"),
    ("aviso_fallback", "[aviso] O modelo {} falhou: {}. Esta resposta e do modelo {} (fallback automatico).\n\n", "[warning] The model {} failed: {}. This answer is from model {} (automatic fallback).\n\n"),
    // daemon: the planning stage and the models shown in the chat
    ("plano_sistema", "Es o analista. Analisa o pedido do utilizador e escreve um plano curto e concreto (passos numerados, no maximo 10) para outro modelo o executar com ferramentas (ficheiros, shell, financas, paginas, servidores MCP). Nao executes nada nem inventes dados: so o metodo, os riscos e o que verificar. Responde em portugues.", "You are the analyst. Analyze the user's request and write a short, concrete plan (numbered steps, at most 10) for another model to carry out with tools (files, shell, finances, pages, MCP servers). Do not execute anything or invent data: only the method, the risks and what to check."),
    ("plano_pedido", "Conversa recente:\n{}\n\nPedido a analisar:\n{}", "Recent conversation:\n{}\n\nRequest to analyze:\n{}"),
    ("plano_injetado", "PLANO DE ANALISE (feito por {}). Segue-o, verificando cada passo com as ferramentas; se um passo estiver errado, corrige-o e diz porque:\n{}", "ANALYSIS PLAN (written by {}). Follow it, checking each step with the tools; if a step is wrong, fix it and say why:\n{}"),
    ("etapa_plano", "plano", "plan"),
    ("etapa_resposta", "resposta", "answer"),
    ("etapa_fallback", "fallback", "fallback"),
    ("modelos_usados", "modelos: {}", "models: {}"),
    // daemon: authorization
    ("auth_desconhecida", "autorizacao desconhecida (ja respondeu ou expirou)", "unknown authorization (already answered or expired)"),
    // daemon: gates (level 1) + proxy
    ("gate_violar_pergunta", "gate nivel 1 'secrets-never-in-prompt' VIOLADO: valores {} na pergunta", "level-1 gate 'secrets-never-in-prompt' VIOLATED: values {} in the question"),
    ("gate_violar_prompt", "gate nivel 1 'secrets-never-in-prompt' VIOLADO: valores {} no prompt (bug de codigo)", "level-1 gate 'secrets-never-in-prompt' VIOLATED: values {} in the prompt (code bug)"),
    ("agente_nao_encontrado", "agente '{}' nao encontrado (.nous\\agents do projeto + %LOCALAPPDATA%\\Nous\\agents)", "agent '{}' not found (project .nous\\agents + %LOCALAPPDATA%\\Nous\\agents)"),
    ("memoria_erro", "memoria: {}", "memory: {}"),
    ("grafo_erro", "grafo: {}", "graph: {}"),
    // CLI (phase 4c): REPL actions + installer + canvas/web/memory/tools
    // + vision + stream + diff/revert/processes + banner + conversation
    // + /agente + subcommands + vault + gates/models + eval/core/lint
    // + the modules' bails (actionpol/arbitration/clip/coremem/taskrules/
    //   secrets) + the daemon's display values (the user's table)
    ("falha_no_daemon", "falha no daemon", "daemon failure"),
    ("uso_cmd", "uso: ! <comando>", "usage: ! <command>"),
    ("shell_vai", "o Nous vai executar no shell: {}", "Nous will run in the shell: {}"),
    ("autorizar_sn", "autorizar? (s/N) ", "authorize? (y/N) "),
    ("nao_autorizado", "nao autorizado — nada foi executado.", "not authorized - nothing was run."),
    ("erro_2", "erro: {}", "error: {}"),
    ("falha_executar", "falha ao executar", "run failed"),
    ("tarefa_max", "tarefa: {} (max {} passos)", "task: {} (max {} steps)"),
    ("a_pensar", "a pensar", "thinking"),
    ("painel_duvidas", "O painel de revisao tem duvidas (sao tu que dás a ultima palavra; responde as duvidas uma a uma): {}", "The review panel has doubts (you give the final word; answer the doubts one by one): {}"),
    ("memoria_pref", "[memoria] {}", "[memory] {}"),
    ("acao_vazia", "(o Nous devolveu uma acao vazia; a parar)", "(Nous returned an empty action; stopping)"),
    ("passo_quer", "passo {}/{} — o Nous quer executar:", "step {}/{} - Nous wants to run:"),
    ("auto_aprovado", "(auto-aprovado pela regra {} no grafo)", "(auto-approved by rule {} in the graph)"),
    ("autorizar_loop", "autorizar? (s=uma vez, sempre, N=recusar) ", "authorize? (y=once, always, N=refuse) "),
    ("excecao_criada", "excecao criada: {} (este comando passa a ser auto-aprovado)", "exception created: {} (this command is now auto-approved)"),
    ("excecao_falhou", "nao criei a excecao ({}); executo uma vez", "could not create the exception ({}); running once"),
    ("duplicado_w", "duplicado", "duplicate"),
    ("recusado", "recusado — o Nous adapta-se (o passo fica no transcript)", "refused - Nous adapts (the step stays in the transcript)"),
    ("limite_passos", "(limite de {} passos atingido; a tarefa fica em suspenso)", "(limit of {} steps reached; the task is on hold)"),
    ("painel_a_rever", "o painel a rever", "the panel is reviewing"),
    ("revisao_painel", "[revisao] painel ({} modelos diferentes do autor):", "[review] panel ({} models different from the author):"),
    ("sem_duvidas", "{}: sem duvidas", "{}: no doubts"),
    ("nenhuma_duvida", "(nenhuma duvida — a resposta fica)", "(no doubts - the answer stands)"),
    ("palavra_final", "palavra final (aceitar / outra via = reexecutar com as duvidas / abandonar): ", "final word (accept / another way = re-run with the doubts / abandon): "),
    ("usa_aceitar", "(usa aceitar, outra via ou abandonar)", "(use accept, another way or abandon)"),
    ("guard_git", "[guard] comando destrutivo. Repo git ({}): {} ficheiros por commit.", "[guard] destructive command. Git repo ({}): {} files to commit."),
    ("guard_nao_git", "[guard] comando destrutivo. Este diretorio nao e git: \nposso copiar {} para uma pasta temp.", "[guard] destructive command. This directory is not git: \nI can copy {} to a temp folder."),
    ("guard_backup_q", "[guard] backup antes de executar? (1=o sistema faz, 2=eu faco, 3=nao agora)", "[guard] backup before running? (1=system does it, 2=I do it, 3=not now)"),
    ("a_proteger", "a proteger", "protecting"),
    ("backup_feito", "backup feito", "backup done"),
    ("guard_falhou", "[guard] o backup falhou ({}): sigo sem ele \n(o guard sugere, nunca bloqueia).", "[guard] the backup failed ({}): I go on without it \n(the guard suggests, never blocks)."),
    ("erro_desconhecido", "erro desconhecido", "unknown error"),
    ("guard_eu", "[guard] faz o teu backup; pressiona Enter quando estiver pronto.", "[guard] do your backup; press Enter when it is ready."),
    ("guard_sem", "[guard] sem backup (a tua escolha; o comando segue se o autorizares)", "[guard] no backup (your choice; the command goes on if you authorize)"),
    ("guard_usa", "[guard] usa 1, 2 ou 3", "[guard] use 1, 2 or 3"),
    ("exe_caminho", "caminho do exe atual desconhecido", "current exe path unknown"),
    ("localappdata", "LOCALAPPDATA nao definido (so Windows)", "LOCALAPPDATA not defined (Windows only)"),
    ("copia_exe", "copia do exe para {}", "copying the exe to {}"),
    ("exe_instalado", "exe:    {} (instalado/actualizado)", "exe:    {} (installed/updated)"),
    ("config_sem_origem", "sem origem para o config default: roda `nous install` num diretorio com config.toml ou config.example.toml", "no source for the default config: run `nous install` in a directory with config.toml or config.example.toml"),
    ("config_criado", "config: {} (criado a partir de {})", "config: {} (created from {})"),
    ("config_ja_existe", "config: {} (ja existe — nao tocado)", "config: {} (already exists - untouched)"),
    ("data_junction", "data:   {} -> junction para {} (fonte unica de verdade)", "data:   {} -> junction to {} (single source of truth)"),
    ("data_junction_falha", "data:   falha na junction ({}) — o daemon instalado comecara com dados novos (repara a mao: mklink /J)", "data:   junction failed ({}): the installed daemon will start with fresh data (fix by hand: mklink /J)"),
    ("path_falhou", "falha ao actualizar o PATH do user ({})", "failed to update the user PATH ({})"),
    ("path_ok", "path:   {} no PATH do user (terminais novos)", "path:   {} in the user PATH (new terminals)"),
    ("appdata", "APPDATA nao definido (so Windows)", "APPDATA not defined (Windows only)"),
    ("home", "HOME nao definido (a pasta do user)", "HOME not defined (the user's home)"),
    ("copia_data", "a copiar os dados para {}", "copying the data to {}"),
    ("data_copiada", "data:   {} (copia de {} — o daemon instalado tem os seus)", "data:   {} (a copy of {} - the installed daemon has its own)"),
    ("arranque_ok", "arranque: {} (no logon; o daemon sai se ja ha um)", "startup: {} (at logon; the daemon exits if one already runs)"),
    ("daemon_ja_corre", "daemon: ja a correr (porta {}) — para o novo binario valer, para o antigo e roda `nous daemon`", "daemon: already running (port {}) - for the new binary to take effect, stop the old one and run `nous daemon`"),
    ("daemon_a_arrancar", "daemon: a arrancar agora (porta {})", "daemon: starting now (port {})"),
    ("install_pronto", "pronto. Fecha este terminal e roda `nous` (sem argumentos = o chat).", "done. Close this terminal and run `nous` (no arguments = the chat)."),
    ("canvas_aberto", "(canvas aberto no browser)", "(canvas opened in the browser)"),
    ("erro_canvas", "erro no canvas: {}", "canvas error: {}"),
    ("falha_w", "falha", "failure"),
    ("a_buscar", "a buscar a pagina", "fetching the page"),
    ("pagina_guardada", "memoria: pagina guardada ({} chars, {} pedaco(s), {} json) — posso responder sobre ela", "memory: page stored ({} chars, {} piece(s), {} json) - I can answer about it"),
    ("falha_busca", "falha na busca", "fetch failed"),
    ("web_pref", "web: {}", "web: {}"),
    ("a_listar_mem", "a listar os ficheiros na memoria", "listing the files in memory"),
    ("data_desconhecida", "data desconhecida", "unknown date"),
    ("ficheiro_apagado", "  (ficheiro apagado do disco)", "  (file deleted from disk)"),
    ("sem_fich_mem", "(sem ficheiros .md na memoria; memoria <ficheiro .md> para ingerir)", "(no .md files in memory; memoria <file .md> to ingest)"),
    ("a_ler_mem", "a ler o ficheiro para a memoria", "reading the file into memory"),
    ("ficheiro_guardado", "ficheiro guardado na memoria ({} pedaco(s), hash {}) — posso responder sobre ele", "file stored in memory ({} piece(s), hash {}) - I can answer about it"),
    ("sem_mudancas", "sem mudancas (hash igual) — o ficheiro ja esta na memoria ({} pedaco(s))", "no changes (same hash) - the file is already in memory ({} piece(s))"),
    ("sem_ferramentas", "(sem ferramentas)", "(no tools)"),
    ("mcp_nenhum", "mcp: nenhum servidor declarado ([mcp] no config)", "mcp: no server declared ([mcp] in the config)"),
    ("mcp_ativo", "ativo", "active"),
    ("mcp_caido", "caido", "down"),
    ("mcp_linha", "mcp {}: {} ferramenta(s), {}", "mcp {}: {} tool(s), {}"),
    // 5.16: /mcps (the catalog + the add)
    ("mcps_ligados", "mcp - servidores ligados:", "mcp - connected servers:"),
    ("mcps_nenhum", "(ningum ligado - o catalogo abaixo tem o que existe de util)", "(none connected - the catalog below has what is useful)"),
    ("mcps_catalogo", "mcp - catalogo (mcps add <chave>):", "mcp - catalog (mcps add <key>):"),
    ("mcps_uso", "uso: mcps | mcps add <chave> [2o argumento: client id do google ou url da instancia do gitlab]", "usage: mcps | mcps add <key> [second argument: the google client id or the gitlab instance url]"),
    ("mcps_fim", "ligar: mcps add <chave> (reinicia o daemon) - remover ou editar: o config.toml", "connect: mcps add <key> (restarts the daemon) - remove or edit: the config.toml"),
    ("mcps_chave_nao", "chave desconhecida: {} (o comando mcps tem a lista completa)", "unknown key: {} (the mcps command has the full list)"),
    ("mcps_config_erro", "config: {}", "config: {}"),
    ("mcps_ja_ligado", "o servidor {} ja esta no config (nada a fazer)", "server {} is already in the config (nothing to do)"),
    ("mcps_backup", "backup do config: {}", "config backup: {}"),
    ("mcps_adicionado", "adicionado ao config: {} (seccao [[mcp.server]])", "added to the config: {} ([[mcp.server]] section)"),
    ("mcps_token_para", "ficheiro de token: {} (o daemon re-le em cada requisicao; tokens OAuth expiram em ~1h)", "token file: {} (the daemon re-reads it per request; OAuth tokens expire in ~1h)"),
    ("mcps_client_id_obrig", "google: o client id e obrigatorio: mcps add {} <client_id> (aconsa: Google Auth Platform > Clients > o client)", "google: the client id is required: mcps add {} <client_id> (in the console: Google Auth Platform > Clients > the client)"),
    ("mcps_url_obrig", "gitlab: a url da instancia e obrigatorio: mcps add gitlab <https://a-tua-instancia> (o endpoint /api/v4/mcp e acrescentado sozinho)", "gitlab: the instance url is required: mcps add gitlab <https://your-instance> (the /api/v4/mcp endpoint is added by itself)"),
    ("mcps_url_ilegal", "gitlab: a url tem de comeclar por http:// ou https:// (o que veio: {})", "gitlab: the url must start with http:// or https:// (what came: {})"),
    ("mcps_refresh_para", "ficheiro de refresh token: {} (o daemon renova o token de acesso sozinho, para sempre; o login e uma unica vez)", "refresh token file: {} (the daemon renews the access token on its own, forever; the login is one time only)"),
    ("mcps_secret_para", "ficheiro do segredo do client: {} (o google pede o segredo em cada renovacao; o valor so vive neste ficheiro)", "client secret file: {} (google asks the secret on every renewal; the value only lives in this file)"),
    ("mcps_reinicia", "reinicia o daemon para o servidor entrar: para o processo do daemon e roda `nous daemon`", "restart the daemon for the server to come up: stop the daemon process and run `nous daemon`"),
    ("analisa_img", "analisa esta imagem", "analyze this image"),
    ("ferramenta", "[ferramenta: {}]", "[tool: {}]"),
    ("ferramenta_alvo", "[ferramenta: {} {}]", "[tool: {} {}]"),
    ("ferramenta_repetida", "[ferramenta repetida: {} — nao executada]", "[repeated tool: {} — not executed]"),
    ("proc_arrancado_l", "[processo: {} a correr: {}]", "[process: {} running: {}]"),
    ("proc_fim_l", "[processo: {} {} (exit {})]", "[process: {} {} (exit {})]"),
    ("subagente_l", "[subagente {}: {}]", "[sub-agent {}: {}]"),
    ("modelo_l", "[{}: {}]", "[{}: {}]"),
    // 5.69: the authorization's card (the full command goes in the
    // BODY, wrapped and never cut; the title is short)
    ("auth_titulo_shell", "[shell] autorizacao pedida", "[shell] authorization requested"),
    ("auth_titulo", "autorizacao pedida", "authorization requested"),
    ("auth_motivo_fora", "programa fora da lista: {}", "program not in the list: {}"),
    ("auth_motivo_inline", "codigo inline no interpreter: {}", "inline code in the interpreter: {}"),
    ("auth_motivo_git", "operacao git que pode destruir trabalho: {}", "git operation that can destroy work: {}"),
    // 5.74: the model's intent (the card's top line: the user decides
    // on WHAT the model wants to do, not only the raw command)
    ("auth_motivo_modelo", "o que o modelo quer fazer: {}", "what the model wants to do: {}"),
    // 5.77: what the command DOES (the card's FIRST line: the
    // project is shared, the approver may be a stranger — the
    // plain words come before the raw command)
    ("auth_resumo_cmd", "o comando faz: {}", "the command does: {}"),
    ("auth_motivo_inline_dica", "o 'sempre' nao cobre codigo inline (seguranca). para parar de ser perguntado: escreve o script num ficheiro (python de preferencia) e executa o ficheiro — essa execucao fica coberta pelos teus 'sempre'.", "the 'always' lists do not cover inline code (safety). to stop being asked: write the script to a file (python preferred) and run the file — that execution is covered by your 'always' lists."),
    ("aprovacao_pref", "[aprovacao: {} {}]", "[approval: {} {}]"),
    // 5.16m: the selection card (the OpenCode style) — the shared
    // chrome (the options' labels are the caller's data: the
    // server's for the approvals, ours for shell/review)
    ("select_q", "escolher ({} / c para cancelar) ", "pick ({} / c to cancel) "),
    ("select_hint", "↑↓ mover · enter escolher · esc cancelar · 1-9 direto", "↑↓ move · enter pick · esc cancel · 1-9 direct"),
    ("select_cancelado", "(cancelado)", "(cancelled)"),
    ("shell_op_s", "executar (uma vez)", "run (once)"),
    ("shell_op_sessao", "sempre (nesta sessao)", "always (this session)"),
    ("shell_op_projeto", "sempre (neste projeto)", "always (this project)"),
    ("shell_op_global", "sempre (global)", "always (global)"),
    ("shell_op_n", "negar", "deny"),
    ("review_op_sim", "aplicar esta mudanca", "apply this change"),
    ("review_op_nao", "negar", "reject"),
    ("stream_caiu", "o stream caiu (sem evento final)", "the stream fell (no final event)"),
    ("cerebro_pref", "[cerebro: {}]", "[brain: {}]"),
    ("sem_ask", "sem ask anterior: primeiro pede ao Nous para mudar algo", "no previous ask: first ask Nous to change something"),
    ("sem_snapshots_cli", "sem snapshots", "no snapshots"),
    ("novo_revert", "  [novo: revert apaga]", "  [new: revert deletes]"),
    ("sem_fich_diff", "sem ficheiros para diff", "no files to diff"),
    ("revert_desfaz", "revert desfaz estas mudancas; diff volta a mostrar", "revert undoes these changes; diff shows them again"),
    ("sem_ask_rev", "sem ask anterior para reverter", "no previous ask to revert"),
    ("nada_reverter", "nada para reverter", "nothing to revert"),
    ("restaurados", "restaurado(s): {}", "restored: {}"),
    ("apagados_ask", "apagado(s) (criacoes do ask): {}", "deleted (creations of the ask): {}"),
    ("processos_pref", "processos: {}", "processes: {}"),
    ("sem_processos", "sem processos em segundo plano (executar background=true os lanca)", "no background processes (run with background=true to start them)"),
    ("matar_dica", "matar <id> para parar um; o Nous consulta-os com process_check", "matar <id> to stop one; Nous checks them with process_check"),
    ("banner", "nous — somos tu e a memoria", "nous - we are you and the memory"),
    ("estamos_em", "estamos em: {}", "we are in: {}"),
    ("projeto_nenhum", "projeto: (nenhum marcador neste diretorio)", "project: (no marker in this directory)"),
    ("projeto_por", "projeto: {} (por {})", "project: {} (by {})"),
    ("ajuda_dica", "ajuda para os comandos; a conversa fica no grafo.", "help for the commands; the conversation stays in the graph."),
    ("uso_matar", "uso: matar <id>  (processos para ver os ids)", "usage: matar <id>  (processos to see the ids)"),
    ("matar_ok", "{} morto", "{} killed"),
    ("uso_task", "uso: @ <tarefa>  (o Nous decide os comandos e pede cada um)", "usage: @ <task>  (Nous decides the commands and asks for each one)"),
    ("canvas_pergunta", "Em que te posso ajudar?", "How can I help you?"),
    ("uso_abrir", "uso: abrir <url>", "usage: abrir <url>"),
    ("aberto_browser", "(aberto no browser: {})", "(opened in the browser: {})"),
    ("uso_web_cli", "uso: web <url>  (busca a pagina e guarda na memoria)", "usage: web <url>  (fetches the page and stores it in memory)"),
    ("comando_exp", "[comando /{}: {}]", "[command /{}: {}]"),
    ("comando_nao_existe", "comando '/{}' nao existe (procura em {} e {})", "command '/{}' does not exist (searching in {} and {})"),
    ("sem_dir_user", "nenhum (sem dir de user)", "none (no user dir)"),
    ("a_enviar_imgs", "a enviar {} imagem(ns) ao modelo de visao", "sending {} image(s) to the vision model"),
    ("ate_proxima", "ate a proxima.", "see you next time."),
    ("sem_agentes", "sem agentes personalizados (ficheiros .md em .nous\\agents do projeto ou %LOCALAPPDATA%\\Nous\\agents; /agente <nome> para usar, /agente none para voltar ao padrao)", "no custom agents (.md files in the project .nous\\agents or %LOCALAPPDATA%\\Nous\\agents; /agente <name> to use, /agente none to go back to the default)"),
    ("router_escolhe_modelo", "router escolhe o modelo", "the router picks the model"),
    ("agente_atual", "agente atual: {}", "current agent: {}"),
    ("padrao_coding", "padrao (coding agent)", "default (coding agent)"),
    ("agente_voltou", "agente: voltou ao padrao (coding agent)", "agent: back to the default (coding agent)"),
    ("agente_ativo", "agente {}: modelo {} | tools {}", "agent {}: model {} | tools {}"),
    ("todas_w", "todas", "all"),
    ("router_escolhe", "router escolhe", "the router picks"),
    ("instrucoes", "instrucoes: {}", "instructions: {}"),
    ("agente_nao_encontrado_cli", "agente '{}' nao encontrado (.nous\\agents do projeto + %LOCALAPPDATA%\\Nous\\agents; /agente para a lista)", "agent '{}' not found (project .nous\\agents + %LOCALAPPDATA%\\Nous\\agents; /agente for the list)"),
    ("nova_sessao_ok", "nova sessao iniciada neste projeto (a conversa anterior ficou na memoria; /novo de novo para recomecar outra vez)", "new session started in this project (the previous conversation stayed in memory; /new again to start over)"),
    ("tool_obrigatoria_recusada", "o modelo nao chamou a tool obrigatoria ({}) apos 2 tentativas mecanicas; a resposta foi da memoria e nao e confivel. Tenta reformular a pergunta.", "the model did not call the mandatory tool ({}) after 2 mechanical attempts; the answer came from memory and is not reliable. Try rephrasing the question."),
    ("gate_registo_recusado", "o modelo afirmou ter registado a regra mas nunca chamou a tool de registo (2 avisos mecanicos ignorados). A regra NAO foi registada; pede de novo.", "the model claimed it registered the rule but never called the registration tool (2 mechanical warnings ignored). The rule was NOT registered; ask again."),
    ("id_inventado_recusado", "o modelo citou um id de memoria que nenhuma fonte da conversa produziu (2 avisos mecanicos ignorados); a referencia e inventada e a resposta foi descartada. Pede de novo.", "the model quoted a memory id that no source in the conversation produced (2 mechanical warnings ignored); the reference is invented and the answer was discarded. Ask again."),
    ("hash_inventado_recusado", "o modelo citou um hash de commit que nenhuma fonte da conversa produziu (2 avisos mecanicos ignorados); a referencia e inventada e a resposta foi descartada. Pede de novo.", "the model quoted a commit hash that no source in the conversation produced (2 mechanical warnings ignored); the reference is invented and the answer was discarded. Ask again."),
    ("tool_nao_chamada", "aviso: a resposta menciona esta tool mas ela nunca foi chamada nesta conversa", "warning: the answer mentions this tool but it was never called in this conversation"),
    ("ask_panic_caught", "o ask terminou com um erro interno do daemon (o panic foi apanhado — ver o daemon.log); a resposta nao chegou ao fim. Diz 'continua' para retomar.", "the ask ended with an internal daemon error (the panic was caught - see daemon.log); the answer did not reach the end. Say 'continua' to resume."),
    ("nova_sessao_falha", "nova sessao falhou: {}", "new session failed: {}"),
    ("daemon_ja_escuta", "ja ha um daemon a escutar na porta {} — a casa esta habitada; a sair.", "a daemon is already listening on port {} - the house is inhabited; exiting."),
    ("casa_a_arrancar", "{} (a casa pode estar a arrancar ou a reiniciar: espera uns 10s e tenta de novo)", "{} (the house may be starting up or restarting: wait about 10s and try again)"),
    ("inicializado", "nous inicializado.", "nous initialized."),
    ("init_grafo", "  grafo:   {}", "  graph:   {}"),
    ("init_metricas", "  metricas: {}", "  metrics: {}"),
    ("init_proximo", "proximo passo: nous add-source <nome> --reliability 0.8", "next step: nous add-source <name> --reliability 0.8"),
    ("fonte_registada", "fonte '{}' registada (dominio: {}, reliability {})", "source '{}' registered (domain: {}, reliability {})"),
    ("raw_buffer", "RAW #{} no buffer (fonte: {}). O sono processa-o com: nous sleep", "RAW #{} in the buffer (source: {}). Sleep processes it with: nous sleep"),
    ("nada_dormir", "nada para dormir (o buffer esta limpo).", "nothing to sleep (the buffer is clean)."),
    ("bebe_dormir", "o bebe foi dormir; a acompanhar...", "the baby went to sleep; following..."),
    ("timeout_sono", "timeout: 30min a esperar pelo sono", "timeout: 30min waiting for the sleep"),
    ("sono_falhou", "o sono falhou: {}", "the sleep failed: {}"),
    ("sono_casa", "sono (via a casa): {} entradas | {} claims extraidas | {} criadas | {} consolidadas | {} suportadas | {} contradicoes | {} marcadas falsas | {} segredos | {} ligacoes | {} substituidas", "sleep (via the house): {} entries | {} claims extracted | {} created | {} consolidated | {} supported | {} contradictions | {} marked false | {} secrets | {} links | {} superseded"),
    ("sono_local", "sono: {} entradas | {} claims extraidas | {} criadas | {} consolidadas | {} suportadas | {} contradicoes | {} marcadas falsas | {} segredos | {} ligacoes | {} substituidas | {} filtradas | {} dedupadas | {} chamadas LLM | {} issues lint | {} doom-loops", "sleep: {} entries | {} claims extracted | {} created | {} consolidated | {} supported | {} contradictions | {} marked false | {} secrets | {} links | {} superseded | {} filtered | {} deduped | {} LLM calls | {} lint issues | {} doom-loops"),
    ("claim_nao_existe", "claim '{}' nao existe", "claim '{}' does not exist"),
    ("claim_apagada", "claim '{}' apagada do grafo.", "claim '{}' deleted from the graph."),
    ("claim_status", "claim '{}' agora esta '{}'.", "claim '{}' is now '{}'."),
    ("texto_vazio", "texto vazio", "empty text"),
    ("score_fora", "score fora de 0..1: {}", "score out of 0..1: {}"),
    ("attrs_invalido", "attrs nao e JSON valido: {}", "attrs is not valid JSON: {}"),
    ("claim_criada", "claim {} criada (tipo {}, dominio {}). Depois: `nous embed-warm` para o vetor da via semantica.", "claim {} created (kind {}, domain {}). Then: `nous embed-warm` for the vector of the semantic path."),
    ("nenhuma_fonte", "(nenhuma fonte)", "(no source)"),
    ("nenhum_segredo", "(nenhum segredo)", "(no secret)"),
    ("segredos_nunca", "(valores: nunca mostrados aqui - use a API/ask para o user os obter)", "(values: never shown here - use the API/ask so the user gets them)"),
    ("nao_e_segredo", "a claim '{}' nao e um segredo (tipo: {})", "claim '{}' is not a secret (kind: {})"),
    ("segredo_rotacionado", "segredo rotacionado: {} (antiga, superseded) -> {} (nova).", "secret rotated: {} (old, superseded) -> {} (new)."),
    ("antiga_descifravel", "a antiga continua descifravel para perguntas ao passado.", "the old one stays decryptable for questions about the past."),
    ("segredo_destruido", "valor do segredo '{}' destruido no cofre.", "secret '{}' value destroyed in the vault."),
    ("claim_permanece", "a claim permanece (o bebe sabe que existe); o valor ja nao e recuperavel.", "the claim remains (the baby knows it exists); the value is no longer recoverable."),
    ("modo_lbl", "modo:      {}", "mode:      {}"),
    ("bloqueado_lbl", "bloqueado: {}", "locked: {}"),
    ("sessao_expira", "sessao:    expira em {}s", "session:    expires in {}s"),
    ("modo_passphrase", "modo:      passphrase (salt no grafo, claim vault-salt)", "mode:      passphrase (salt in the graph, claim vault-salt)"),
    ("bloqueado_sim", "bloqueado: sim — o daemon arranca bloqueado", "locked: yes - the daemon starts locked"),
    ("desbloquear_cmd", "desbloquear: nous vault unlock --passphrase <pp>", "unlock: nous vault unlock --passphrase <pp>"),
    ("modo_aleatorio_full", "modo:      aleatorio (v8; chave em data/secret.key)", "mode:      random (v8; key in data/secret.key)"),
    ("bloqueado_nao", "bloqueado: nao", "locked: no"),
    ("proteger_cofre", "proteger o cofre: nous vault enable --passphrase <pp> (com o daemon parado)", "protect the vault: nous vault enable --passphrase <pp> (with the daemon stopped)"),
    ("para_daemon", "para o daemon primeiro (o grafo tem escritor unico); depois: nous vault enable --passphrase <pp>", "stop the daemon first (the graph has a single writer); then: nous vault enable --passphrase <pp>"),
    ("falta_pp_enable", "falta a passphrase: nous vault enable --passphrase <pp>", "missing the passphrase: nous vault enable --passphrase <pp>"),
    ("pp_ativada", "passphrase mestra ativada: tudo re-encryptado (rotacao) e o salt ficou no grafo.", "master passphrase activated: everything re-encrypted (rotation) and the salt stayed in the graph."),
    ("reboot_bloqueado", "o proximo arranque do daemon fica BLOQUEADO (fail-closed no restart); desbloquear com:", "the next daemon start is LOCKED (fail-closed on restart); unlock with:"),
    ("unlock_30min", "  nous vault unlock --passphrase <pp>  (sessao de 30min)", "  nous vault unlock --passphrase <pp>  (30min session)"),
    ("daemon_para_sessao", "o daemon precisa estar a correr (a sessao de 30min vive nele)", "the daemon must be running (the 30min session lives in it)"),
    ("falta_pp_unlock", "falta a passphrase: nous vault unlock --passphrase <pp>", "missing the passphrase: nous vault unlock --passphrase <pp>"),
    ("cofre_desbloqueado", "cofre desbloqueado (sessao de {}s).", "vault unlocked ({}s session)."),
    // 6.7b: the interactive passphrase prompt (typed in the terminal,
    // hidden input — no more "re-run with --passphrase")
    ("pp_prompt", "passphrase do cofre (Enter cancela): ", "vault passphrase (Enter cancels): "),
    ("pp_cancelada", "cancelado (sem passphrase).", "canceled (no passphrase)."),
    ("rotacao_lbl", "rotacao: {}", "rotation: {}"),
    ("cofre_reencryptado", "cofre re-encryptado", "vault re-encrypted"),
    ("falta_pp_rotate", "modo passphrase: falta --passphrase <pp> para a rotacao", "passphrase mode: missing --passphrase <pp> for the rotation"),
    ("rotacao_salt", "rotacao: tudo re-encryptado; salt novo no grafo.", "rotation: everything re-encrypted; new salt in the graph."),
    ("rotacao_chave", "rotacao: chave nova em data/secret.key (tudo re-encryptado).", "rotation: new key in data/secret.key (everything re-encrypted)."),
    // 5.50: the daemon's auto-unlock (the env NOUS_VAULT_PASSPHRASE)
    ("vault_auto_unlock", "cofre desbloqueado pelo env NOUS_VAULT_PASSPHRASE (sessao de {}s; re-unlock no proximo arranque).", "vault unlocked by the NOUS_VAULT_PASSPHRASE env ({}s session; re-unlock at the next boot)."),
    ("vault_auto_unlock_falhou", "auto-unlock falhou (passphrase errada?): o cofre fica BLOQUEADO e os MCP/notify morrem com erro limpo ate ao unlock manual. detalhe: {}", "auto-unlock failed (wrong passphrase?): the vault stays LOCKED and the MCP/notify die with clean errors until a manual unlock. detail: {}"),
    ("vault_sem_env", "cofre LOCKED e NOUS_VAULT_PASSPHRASE ausente: desbloqueia com `nous vault unlock --passphrase <pp>` ou define o env (docs/vault.md).", "vault LOCKED and NOUS_VAULT_PASSPHRASE missing: unlock with `nous vault unlock --passphrase <pp>` or set the env (docs/vault.md)."),
    ("vault_op", "op desconhecida '{}' (status | enable | unlock | rotate | list | get | delete)", "unknown op '{}' (status | enable | unlock | rotate | list | get | delete)"),
    // 5.50: the vault's list/get
    ("falta_id_get", "falta o id: nous vault get --id <id>", "missing the id: nous vault get --id <id>"),
    ("falta_pp_get", "o cofre esta bloqueado (passphrase): nous vault get --id <id> --passphrase <pp>", "the vault is locked (passphrase): nous vault get --id <id> --passphrase <pp>"),
    ("cofre_sem_id", "o cofre nao tem o id '{}'. ve a lista: nous vault list", "the vault has no id '{}'. see the list: nous vault list"),
    // 5.57: the vault's get/delete with the daemon running (the CLI
    // cannot read the salt: the daemon owns the graph's storage lock)
    ("vault_daemon_ligado", "o daemon esta a correr e tem o cofre: esta operacao e local (o valor so sai para o teu terminal) — para o daemon (o processo nous) e volta a tentar", "the daemon is running and owns the vault: this op is local (the value only leaves to your terminal) — stop the daemon (the nous process) and retry"),
    ("vault_apagado", "segredo apagado do cofre: {}", "secret deleted from the vault: {}"),
    ("daemon_para_warm", "daemon parado (o warmup corre dentro da casa)", "daemon stopped (the warmup runs inside the house)"),
    ("warm_iniciado", "embed-warm iniciado (fio a fundo) — segue em /v1/stats                      (warmup_em_curso, cache_entries) e no daemon.log", "embed-warm started (background thread) - follow in /v1/stats (warmup_em_curso, cache_entries) and in daemon.log"),
    ("warm_curso", "embed-warm ja esta em curso", "embed-warm already in progress"),
    ("daemon_para_migra", "daemon a correr: para-o antes de migrar (escritor unico)", "daemon running: stop it before migrating (single writer)"),
    ("migracao", "migracao: {} nos lidos | {} claims criadas | {} dedupe |                  {} sem texto | {} superseded | {} entidades novas |                  {} gates | {} decisoes | {} preferencias | {} factos", "migration: {} nodes read | {} claims created | {} dedupe | {} without text | {} superseded | {} new entities | {} gates | {} decisions | {} preferences | {} facts"),
    ("daemon_para_dedupe", "daemon a correr: para-o antes do dedupe (escritor                      unico) — ou corre primeiro com --dry-run", "daemon running: stop it before the dedupe (single writer) - or run first with --dry-run"),
    ("dedupe", "dedupe{}: {} claims no total | {} grupos | {} puros                  ({} apagadas) | {} versoes ({} superseded) | {} grupos                  com secret (ignorados)", "dedupe{}: {} claims in total | {} groups | {} pure ({} deleted) | {} versions ({} superseded) | {} secret groups (ignored)"),
    ("dry_aplicar", "nada foi escrito; para aplicar, corre sem                      --dry-run com o daemon parado", "nothing was written; to apply, run without --dry-run with the daemon stopped"),
    ("gates_n1", "nivel 1 (config [gates]) - obrigatorios, nunca ultrapassar:", "level 1 (config [gates]) - mandatory, never to override:"),
    ("gates_n2", "nivel 2 (grafo) - o bebe os aprende; so acrescentam, nunca relaxam o nivel 1:", "level 2 (graph) - the baby learns them; they only add, never relax level 1:"),
    ("gates_nenhum", "  (nenhum) - adicionar com: nous gate-add <regra>", "  (none) - add with: nous gate-add <rule>"),
    ("gate_proposed", "proposed (fora do prompt)", "proposed (outside the prompt)"),
    ("gate_ativo", "ATIVO (no prompt)", "ACTIVE (in the prompt)"),
    ("sem_excecoes", "(sem excecoes: por defeito tudo pede autorizacao)", "(no exceptions: by default everything asks for authorization)"),
    ("topics_nenhum", "(sem topics: nenhuma conversa tem foco marcado)", "(no topics: no conversation has a marked focus)"),
    ("daemon_nao_encontra", "daemon em curso nao encontrado (arranca com `nous daemon`)", "no running daemon found (start with `nous daemon`)"),
    ("catalogo", "catalogo do provider ({}): {} modelos", "provider catalog ({}): {} models"),
    ("renovado", "renovado agora", "refreshed now"),
    ("cache_falhou", "cache local — a renovacao falhou", "local cache - the refresh failed"),
    ("preferido", "preferido: {}", "preferred: {}"),
    ("visao_lbl", "visao:    {}", "vision:    {}"),
    ("rapido_lbl", "rapido:   {}", "fast:   {}"),
    ("metricas_modelo", "metricas por modelo:", "metrics per model:"),
    ("modelo_linha", "  - {}: {} pedidos, {} falhas, taxa {}, media {}ms, breaker={}", "  - {}: {} requests, {} failures, rate {}, avg {}ms, breaker={}"),
    ("gate_proposto", "gate nivel 2 {} proposto (PROPOSED — fora do prompt).", "gate level 2 {} proposed (PROPOSED - outside the prompt)."),
    ("gate_aprovar", "aprovar com: nous gate-approve {}", "approve with: nous gate-approve {}"),
    ("gate_aprovado", "gate {} aprovado: agora e ATIVO e o bebe o segue nos asks.", "gate {} approved: it is now ACTIVE and the baby follows it in the asks."),
    ("gate_versao", "nova versao {} criada; a {} fica superseded (nunca apagada).", "new version {} created; the {} becomes superseded (never deleted)."),
    ("feedback_guardado", "feedback {} guardado no ask {}.", "feedback {} stored in ask {}."),
    ("action_edit", "action=edit sem --edited", "action=edit without --edited"),
    ("action_invalida", "action invalida (accept|reject|edit)", "invalid action (accept|reject|edit)"),
    ("golden_criada", "amostra golden {} criada (4.3: o conjunto cresce com o uso).", "golden sample {} created (4.3: the set grows with use)."),
    ("sem_contradicoes", "sem contradicoes abertas.", "no open contradictions."),
    ("resolver_cmd", "resolver com: nous arbitrate <vencedor> <perdedor> [--motivo ...]", "resolve with: nous arbitrate <winner> <loser> [--motivo ...]"),
    ("decisao_registada", "decisao {} registada: {} manda; {} fica superseded (nunca apagada).", "decision {} registered: {} rules; {} becomes superseded (never deleted)."),
    ("st_raw", "entradas RAW:       {}", "RAW entries:       {}"),
    ("st_sonos", "sonos executados:   {}", "sleeps run:   {}"),
    ("st_claims", "claims no grafo:    {}", "claims in the graph:    {}"),
    ("st_pendentes", "pendentes no buffer: {}", "pending in the buffer: {}"),
    ("st_perguntas", "perguntas:          {}", "questions:          {}"),
    ("st_naosei", "  'nao sei':        {}", "  'dont know':        {}"),
    ("st_segredos", "segredos guardados: {}", "secrets stored: {}"),
    ("st_ligacoes", "ligacoes criadas:   {}", "links created:   {}"),
    ("st_substit", "substituidas:       {}", "superseded:       {}"),
    ("st_feedback", "feedback (4.1):     {} total ({} aceitos, {} rejeitados, {} editados)", "feedback (4.1):     {} total ({} accepted, {} rejected, {} edited)"),
    ("st_criadas", "criadas no sono:    {}", "created in the sleep:    {}"),
    ("st_dup", "duplicadas:         {}", "duplicated:         {}"),
    ("st_suportes", "suportes:           {}", "supports:           {}"),
    ("st_contra", "contradicoes:       {}", "contradictions:       {}"),
    ("st_marcadas", "marcadas falsas:    {}", "marked false:    {}"),
    ("st_stale", "AVISO: o bebe tem {} entradas sem dormir ha {}h                      - revisa a seccao [idle] do config (log: data/daemon.log)", "WARNING: the baby has {} entries without sleeping for {}h - review the [idle] section of the config (log: data/daemon.log)"),
    ("eval_casa", "o eval corre dentro da casa (medicao, nao conversacao); arranca com: nous daemon", "the eval runs inside the house (measurement, not conversation); start with: nous daemon"),
    ("eval_curso", "ja ha um eval a correr; a acompanhar...", "an eval is already running; following..."),
    ("eval_arrancado", "eval arrancado (cada amostra e um ask real, ~15-25s); a acompanhar...", "eval started (each sample is a real ask, ~15-25s); following..."),
    ("timeout_eval", "timeout: 20min a esperar pelo eval", "timeout: 20min waiting for the eval"),
    ("eval_falhou", "o eval falhou: {}", "the eval failed: {}"),
    ("eval_resumo", "eval: {}/{} amostras passaram (pass rate {}, media {}, recall medio {})", "eval: {}/{} samples passed (pass rate {}, avg {}, avg recall {})"),
    ("eval_linha", "  [{}] {} (overall {}, recall {}, naosei {})", "  [{}] {} (overall {}, recall {}, dontknow {})"),
    ("bloco_atualizado", "bloco atualizado (v{}, {} chars)", "block updated (v{}, {} chars)"),
    ("falta_text", "falta --text (op=set)", "missing --text (op=set)"),
    ("falta_old", "falta --old (op=replace)", "missing --old (op=replace)"),
    ("falta_new", "falta --new (op=replace)", "missing --new (op=replace)"),
    ("core_op", "op desconhecida: {} (show|set|replace|rollback)", "unknown op: {} (show|set|replace|rollback)"),
    ("casa_nao_corre", "a casa nao esta a correr: arranca o `nous daemon` primeiro", "the house is not running: start `nous daemon` first"),
    ("tui_fallback", "(TUI: {} — a cair para o modo texto)", "(TUI: {} - falling back to text mode)"),
    ("daemon_grafo", "daemon precisa do grafo", "the daemon needs the graph"),
    ("bloco_vazio_dica", "(bloco vazio - o sono reabastece com as claims de score mais alto, ou: nous core set --text <texto>)", "(empty block - the sleep restocks with the highest-score claims, or: nous core set --text <text>)"),
    ("versao_lbl", "versao: {}", "version: {}"),
    ("lint_linha", "lint: {} claims | {} issues | {} contradicoes abertas | {} rebaixadas | {} deadline vencidas", "lint: {} claims | {} issues | {} open contradictions | {} demoted | {} deadline expired"),
    ("contra_aberta", "  contradicao aberta: {} — qual manda?", "  open contradiction: {} - which one rules?"),
    ("grafo_casa", "grafo nao aberto (a casa esta a correr?)", "graph not open (is the house running?)"),
    ("grafo_daemon", "grafo nao aberto (o daemon esta a correr?)", "graph not open (is the daemon running?)"),
    ("grafo_short", "grafo nao aberto?", "graph not open?"),
    ("cmd_vazio", "comando vazio", "empty command"),
    ("regra_nao_criada", "regra nao ficou criada", "the rule was not created"),
    ("vencedor_nao", "vencedor '{}' nao existe", "winner '{}' does not exist"),
    ("perdedor_nao", "perdedor '{}' nao existe", "loser '{}' does not exist"),
    ("mesmo_claim", "vencedor e perdedor nao podem ser a mesma claim", "winner and loser cannot be the same claim"),
    ("vencedor_morto", "o vencedor '{}' ja esta em estado morto ({})", "the winner '{}' is already in a dead state ({})"),
    ("perdedor_morto", "o perdedor '{}' ja esta em estado morto ({})", "the loser '{}' is already in a dead state ({})"),
    ("sem_aresta", "sem aresta CONTRADICTS entre {} e {}", "no CONTRADICTS edge between {} and {}"),
    ("decisao_nao", "decisao nao ficou criada", "the decision was not created"),
    ("clip_vazio", "sem texto para copiar", "no text to copy"),
    ("clip_abrir", "clipboard: nao consegui abrir", "clipboard: could not open"),
    ("clip_mem", "clipboard: sem memoria", "clipboard: no memory"),
    ("clip_escrever", "clipboard: nao consegui escrever", "clipboard: could not write"),
    ("clip_rejeita", "clipboard: o sistema rejeitou o texto", "clipboard: the system rejected the text"),
    ("clip_windows", "clipboard: apenas Windows nesta versao", "clipboard: only Windows in this version"),
    ("bloco_vazio", "bloco vazio (usa set)", "empty block (use set)"),
    ("substring_nao", "substring nao encontrada no bloco", "substring not found in the block"),
    ("regra_texto", "texto da regra vazio", "empty rule text"),
    ("gate_nao_criada", "gate nao ficou criada", "the gate was not created"),
    ("nao_e_gate", "a claim '{}' nao e um gate (tipo: {})", "claim '{}' is not a gate (kind: {})"),
    ("gate_verified", "o gate '{}' ja e verified", "the gate '{}' is already verified"),
    ("gate_morto", "o gate '{}' ja esta em estado morto ({})", "the gate '{}' is already in a dead state ({})"),
    ("gate_nao_atualizada", "gate nao ficou atualizada", "the gate was not updated"),
    ("versao_vazia", "texto da nova versao vazio", "empty new-version text"),
    ("versao_nao_criada", "nova versao nao ficou criada", "the new version was not created"),
    ("chave_invalida", "secret key: chave invalida (hex esperado)", "secret key: invalid key (hex expected)"),
    ("salt_invalido_hex", "salt invalido (hex esperado)", "invalid salt (hex expected)"),
    ("salt_curto", "salt invalido (minimo 8 bytes)", "invalid salt (minimum 8 bytes)"),
    ("argon2_vazio", "argon2id: saida vazia", "argon2id: empty output"),
    ("pp_invalida", "passphrase invalida", "invalid passphrase"),
    ("rotacao_exige", "rotacao em modo passphrase exige passphrase + salt novo", "rotation in passphrase mode requires passphrase + new salt"),
    ("blob_curto", "cofre: blob demasiado curto", "vault: blob too short"),
    ("proc_a_correr", "a correr", "running"),
    ("proc_morto", "morto", "killed"),
    ("proc_term_exit", "terminado exit {}", "finished exit {}"),
    // 5.17.5: the process that was running when the daemon restarted
    // (the handle died with the daemon: it can no longer be killed or
    // reaped, but the user sees it with the pid)
    ("proc_perdido", "perdido", "lost"),
    // 5.17.5: the deterministic alert of a background process's end
    // (the "I will tell you when it finishes" promise, kept in code)
    ("proc_fim_aviso", "{}: {} terminado (codigo {})", "{}: {} finished (code {})"),
    ("proc_terminado", "terminado", "finished"),
    ("proc_arrancado", "arrancado", "started"),
    ("sub_concluido", "concluido", "finished"),
    ("sub_repetida", "repetida (nao executada)", "repeated (not executed)"),
    ("sub_geral", "geral", "general"),
    ("cwd_invalido", "CWD invalido", "invalid CWD"),
    ("nada_reverter_ask", "nada para reverter neste ask", "nothing to revert in this ask"),
    ("modo_aleatorio_v", "aleatorio", "random"),
    ("rotacao_aleatorio", "aleatorio (chave nova em data/secret.key)", "random (new key in data/secret.key)"),
    ("rotacao_passphrase_v", "passphrase (salt novo no grafo)", "passphrase (new salt in the graph)"),
    ("repo_limpo", "repo limpo (nada por commitar) — nada a proteger", "clean repo (nothing to commit) - nothing to protect"),
    ("cerebro_visao", "visao: {}", "vision: {}"),
    ("desconhecido_w", "desconhecido", "unknown"),
    ("guard_info", "[guard] {}", "[guard] {}"),
    ("ficheiro_mem_linha", "{}  [{}]  {} pedaco(s)  {}{}", "{}  [{}]  {} piece(s)  {}{}"),
    ("review_pref", "[review] {}", "[review] {}"),
    ("diff_linha", "{}  (+{} -{}){}", "{}  (+{} -{}){}"),
    ("agente_linha", "/agente {}  ({})  {}{}", "/agente {}  ({})  {}{}"),
    ("agente_tools", "  [tools: {}]", "  [tools: {}]"),
    ("fonte_linha", "[{}] [dominio: {}] [reliability {}]", "[{}] [domain: {}] [reliability {}]"),
    ("segredo_linha", "[{}] [{}] [dominio: {}] {}", "[{}] [{}] [domain: {}] {}"),
    ("init_raw", "  raw:     {}", "  raw:     {}"),
    ("embed_warm_outro", "embed-warm: {}", "embed-warm: {}"),
    ("erro_renovacao", "  (erro: {})", "  (error: {})"),
    ("eval_mark_ok", "OK  ", "OK  "),
    ("eval_mark_fail", "FALH", "FAIL"),
    ("regra_duplicada", "duplicado da regra '{}' ({}). Apaga-a primeiro (nous forget) ou usa force", "duplicate of rule '{}' ({}). Delete it first (nous forget) or use force"),
    ("bloco_cheio", "bloco cheio ({} > {} chars): consolida primeiro", "block full ({} > {} chars): consolidate first"),
    ("substring_ambigua", "substring aparece {} vezes: nao e unica (mais contexto, ou set com o bloco inteiro)", "substring appears {} times: not unique (add more context, or set the whole block)"),
    ("substituicao_cheia", "a substituicao deixa o bloco cheio ({} > {} chars): consolida primeiro", "the replacement leaves the block full ({} > {} chars): consolidate first"),
    ("gate_duplicado", "duplicado do gate '{}' ({}). Registar mesmo assim: usa force", "duplicate of gate '{}' ({}). To register anyway: use force"),
    ("gate_morto_corrige", "o gate '{}' ja esta em estado morto ({}); corrige uma versao viva", "the gate '{}' is already in a dead state ({}); correct a live version"),
    ("cofre_bloqueado", "cofre bloqueado (6.7): desbloquear com `nous vault unlock --passphrase <pp>` (sessao de 30min; fail-closed no restart)", "vault locked (6.7): unlock with `nous vault unlock --passphrase <pp>` (30min session; fail-closed on restart)"),
    ("cofre_ja_pp", "o cofre ja tem passphrase ativa (a claim vault-salt ja existe no grafo)", "the vault already has an active passphrase (the vault-salt claim already exists in the graph)"),
    ("vault_sem_salt", "vault: sem salt no grafo (claim vault-salt)", "vault: no salt in the graph (vault-salt claim)"),
    // TUI (phase 4d): status, labels, footer, panel
    ("tui_saiu", "a TUI saiu: {}", "the TUI exited: {}"),
    ("tui_saiu_resp", "a TUI saiu antes da resposta: {}", "the TUI exited before the answer: {}"),
    ("carregando", "(a carregar...)", "(loading...)"),
    ("copiado_chars", "copiado ({} chars)", "copied ({} chars)"),
    ("copiar_falhou", "copiar falhou: {}", "copy failed: {}"),
    ("img_anexada", "imagem anexada [img] — enter envia; esc remove", "image attached [img] - enter sends; esc removes"),
    ("clip_sem_img", "clipboard: sem imagem (clique direito ou F8 colam screenshots ou um ficheiro .png/.jpg copiado)", "clipboard: no image (right-click or F8 paste screenshots or a copied .png/.jpg file)"),
    ("ctrlc_sair", "Ctrl+C de novo para sair", "Ctrl+C again to exit"),
    ("painel_ligado", "painel de estado: ligado", "status panel: on"),
    ("painel_desligado", "painel de estado: desligado", "status panel: off"),
    ("a_cancelar", "a cancelar...", "cancelling..."),
    ("anexo_removido", "anexo removido", "attachment removed"),
    ("fila_na", "fila: {} na espera", "queue: {} waiting"),
    ("resposta_em", "resposta em {}", "answer in {}"),
    // 5.16t: the scheduled tasks (the TUI's panel + the commands)
    ("pn_tarefas", "tarefas: {}", "tasks: {}"),
    ("pn_alertas", "alertas: {}", "alerts: {}"),
    ("tarefas_sem", "sem tarefas agendadas. No chat: pede (ex.: 'fica atento ao X a cada 15 min e avisa-me') — para parar: tarefa parar <id>", "no scheduled tasks. In the chat: ask (e.g. 'watch X every 15 min and alert me') - to stop: task stop <id>"),
    ("tarefa_item", "{} — {} (ultima {})", "{} - {} (last {})"),
    ("tarefa_obs", "  obs: {}", "  obs: {}"),
    ("tarefa_nunca", "nunca", "never"),
    ("alerta_item", "alerta [{}]: {}", "alert [{}]: {}"),
    ("tarefa_parada", "tarefa parada: {}", "task stopped: {}"),
    ("lbl_tu", "tu:  ", "you: "),
    ("plano_lbl", "plano", "plan"),
    ("plano_mais", "(+{} mais)", "(+{} more)"),
    ("banner_somos", " — somos tu e a memoria", " - we are you and the memory"),
    ("hint_sel", "selecao: shift+setas estende (e segue o scroll); ctrl+c copia; esc limpa", "selection: shift+arrows extends (and follows the scroll); ctrl+c copies; esc clears"),
    ("hint_insel", "selecao na pergunta: escrever/enter substitui; ctrl+c copia; esc limpa", "question selection: typing/enter replaces it; ctrl+c copies; esc clears"),
    // 5.75: 'e' toggles the last accordion block (the tool's result)
    ("hint_foco", "setas: linha; shift+setas: selecionar; e: bloco; tab: prompt", "arrows: line; shift+arrows: select; e: block; tab: prompt"),
    ("hint_multilinha", "shift+enter nova linha; tab: ler a resposta; esc limpar; enter envia", "shift+enter new line; tab: read the answer; esc clear; enter sends"),
    ("hint_normal", "clique: cursor; 2x: palavra; arrastar: selecionar; arrastar na resposta: copiar; f8: imagem; f3: painel", "click: cursor; 2x: word; drag: select; drag on the answer: copy; f8: image; f3: panel"),
    ("painel_titulo", " estado (F3) ", " status (F3) "),
    ("pn_cerebro", "cerebro: {}", "brain: {}"),
    ("pn_chamadas", "  {} chamadas, {} falhas", "  {} calls, {} failures"),
    ("pn_media", "  media: {} ms", "  avg: {} ms"),
    ("pn_breaker_fechado", "breaker: fechado", "breaker: closed"),
    ("pn_breaker_aberto", "breaker: {} ABERTO(S)", "breaker: {} OPEN"),
    ("pn_embed", "embed: {} {}", "embed: {} {}"),
    ("pn_ok", "ok", "ok"),
    ("pn_fora", "fora", "down"),
    // 8c: the plugins' metrics in the panel (the auto-improvement's
    // feedback). The header line + one sub-line per plugin (the name,
    // the calls, the errors). A plugin with errors is the one the
    // model should improve
    ("pn_plugins", "plugins: {} ativos", "plugins: {} active"),
    ("pn_plugin", "  {}: {} cham, {} err", "  {}: {} calls, {} err"),
    ("pn_plugin_falha", "  {} FALHOU", "  {} FAILED"),
    ("pn_grafo", "grafo: {} claims", "graph: {} claims"),
    ("pn_pendentes", "  {} pendentes", "  {} pending"),
    ("pn_auth_pend", "autorizacoes: {} ativa(s) — responde na web", "authorizations: {} active — answer from the web"),
    // 5.60 (B11): the tone's marker — the stable tail of the pending
    // auths' line (panel_row turns it into the "warn" tone: the
    // attention color, the same the "ABERTO/active" lines use)
    ("pn_auth_ate", "responde na web", "answer from the web"),
    ("pn_sono_dormir", "sono: a dormir", "sleep: sleeping"),
    ("pn_sono_activo", "sono: activo", "sleep: active"),
    // 5.26: this line shows the CUMULATIVE total (stats.asks, the
    // lifetime counter) — it was labeled "em curso" (in flight), which
    // the user read as "56 asks stuck" (it never moves while nothing
    // runs). The in-flight count is the fundo's "pedidos em curso"
    ("pn_asks", "pedidos: {}", "asks (total): {}"),
    ("pn_mcp_sem", "mcp: (sem dados)", "mcp: (no data)"),
    ("pn_mcp_nao", "mcp: (nao configurado)", "mcp: (not configured)"),
    ("pn_mcp_n", "mcp: {} servidores", "mcp: {} servers"),
    ("pn_mcp_srv", "  {}: {} ({} tools)", "  {}: {} ({} tools)"),
    ("pn_sem_marcador", "(sem marcador)", "(no marker)"),
    ("pn_projeto", "projeto: {}", "project: {}"),
    ("pn_cwd", "cwd: {}", "cwd: {}"),
    ("pn_daemon_fora", "(daemon: fora)", "(daemon: down)"),
    ("pn_w_fechado", "fechado", "closed"),
    ("pn_w_open", "ABERTO", "OPEN"),
    ("pn_w_dormir", "a dormir", "sleeping"),
    // 5.17.2: the panel's background section (what is running now +
    // the last results + the heartbeat)
    ("pn_fundo", "fundo: {} ativos", "background: {} active"),
    ("pn_fundo_quieto", "fundo: quieto", "background: idle"),
    ("pn_f_asks", "  pedidos em curso: {}", "  asks in flight: {}"),
    ("pn_f_tarefa", "  tarefa {}: {}", "  task {}: {}"),
    ("pn_f_eval", "  eval a correr", "  eval running"),
    ("pn_f_warmup", "  embed a aquecer", "  embed warming up"),
    ("pn_f_proc", "  {}: {}", "  {}: {}"),
    ("pn_f_proc_fim", "  {}: fim (c={})", "  {}: exit ({})"),
    ("pn_f_proc_morto", "  {}: morto", "  {}: killed"),
    // 5.17.5: the lost process (a daemon's restart happened while it
    // ran: the pid is shown so the user can check it)
    ("pn_f_proc_perdido", "  {}: perdido, pid {}", "  {}: lost, pid {}"),
    // 5.71: the foreground command running NOW (the agent's `run`):
    // what it is doing + when the last output was (the stall is
    // visible — no more silent freezes)
    ("pn_cmd_run", "a correr: {} ({}, saida ha {}s)", "running: {} ({}, output {}s ago)"),
    ("pn_cmd_stall", "a correr: {} ({}, SEM SAIDA ha {}s)", "running: {} ({}, NO OUTPUT for {}s)"),
    ("pn_cmd_ultimo", "  ultimo: {}", "  last: {}"),
    ("pn_fila", "na fila: {} (lido a seguir)", "queued: {} (read next step)"),
    ("pn_f_ultima", "  ultima: {} {}", "  last run: {} {}"),
    ("pn_ultimo", "ultima atividade: {}", "last activity: {}"),
    ("pn_w_ativos", "ativos", "running"),
    ("pn_w_quieto", "quieto", "idle"),
    ("pn_w_erro", "erro", "error"),
    // 5.17.3: the bank (the Enable Banking's auto-import state)
    ("pn_banco", "banco: ultima sync {}", "bank: last sync {}"),
    ("pn_banco_exp", "  consent. expira em {}d", "  consent: {}d left"),
    ("pn_banco_sem", "banco: sem ligacao", "bank: not linked"),
    // 5.18: the tunnel (the phone's door)
    ("pn_tunel", "tunel: ativo", "tunnel: up"),
    ("pn_tunel_fora", "tunel: fora (a reiniciar)", "tunnel: down (respawning)"),
    ("eb_alerta_expirado", "banco: o consentimento expirou. Liga o banco de novo e cola o codigo que o banco enviar.", "bank: the consent expired. Link the bank again and paste the code the bank sends."),
    ("plano_limpo", "plano limpo", "plan cleared"),
    ("plano_progresso", "plano ({}/{})", "plan ({}/{})"),
    ("matar_erro", "matar: {}", "kill: {}"),
    // 5.17e: the `financas` door (the month's short summary)
    ("fin_mes", "financas ({})", "finances ({})"),
    ("fin_receitas", "  receitas:     {}", "  incomes:     {}"),
    ("fin_despesas", "  despesas:     {}", "  expenses:     {}"),
    ("fin_orc", "  orcamento:    {} planejado | {} gasto | resta {}", "  budget:       {} planned | {} spent | left {}"),
    ("fin_orc_sem", "  orcamento:    (sem plano) | gasto {}", "  budget:       (no plan) | spent {}"),
    ("fin_creditos", "  creditos:     {} em {} contrato(s) | proximo venc. {}", "  credits:      {} in {} contract(s) | next due {}"),
    ("fin_creditos_sem", "  creditos:     (nenhum registado)", "  credits:      (none registered)"),
    ("fin_linhas", "  mes:          {} linha(s) em {} conta(s)", "  month:        {} line(s) in {} account(s)"),
    ("fin_erro", "financas: {}", "finances: {}"),
    // 5.18d: the web (the online TUI: the sidebar, the canvas, /novo)
    ("wb_sair", "sair", "sign out"),
    ("wb_novo", "novo", "new"),
    ("wb_painel", "painel", "panel"),
    ("wb_ph", "pergunta... (comandos: /ajuda)", "question... (commands: /help)"),
    ("wb_env", "enviar", "send"),
    ("wb_ok", "ok", "ok"),
    ("wb_pensar", "a pensar...", "thinking..."),
    ("wb_sem_resp", "sem resposta", "no answer"),
    ("wb_erro_lig", "erro de ligacao", "connection error"),
    // 5.60 (B1): the failed ANSWER's message — shown INSIDE the
    // card (the buttons stay: the user retries; the pre-5.60 card
    // vanished and the pending was stuck in the daemon)
    ("wb_erro_resp", "erro ao enviar a resposta — o pedido continua pendente; tenta de novo", "error sending the answer — the request stays pending; try again"),
    ("wb_sem_lig", "sem ligacao", "no connection"),
    ("wb_estado", "estado", "status"),
    ("wb_relatorio", "relatorio", "report"),
    ("wb_novo_ok", "sessao nova (a conversa comecou de novo)", "new session (the conversation restarted)"),
    // 5.19b: the streaming ask + the stop (the Esc of the web)
    ("wb_parar", "parar", "stop"),
    ("wb_ferramenta", "ferramenta: {}", "tool: {}"),
    ("wb_subagente", "subagente: {}", "subagent: {}"),
    ("wb_modelo", "{} com {}...", "{} with {}..."),
    ("wb_aprovar", "aprovar", "approve"),
    ("wb_recusar", "recusar", "reject"),
    ("wb_sim", "sim", "yes"),
    ("wb_nao", "nao", "no"),
    ("wb_sempre", "sempre", "always"),
    ("wb_shell", "autorizar o comando", "authorize the command"),
    ("wb_a_correr", "a correr", "running"),
    ("wb_pend", "pendentes", "pending"),
    ("wb_revisao", "revisao", "review"),
    ("wb_aprovacao", "aprovacao", "approval"),
    ("wb_parado", "parado (pediste para parar)", "stopped (you asked to stop)"),
    // 5.23: the web's image (the paste and the + door: the camera,
    // the gallery, the file)
    ("wb_ficheiro", "juntar uma imagem (camera, galeria ou ficheiro)", "attach an image (camera, gallery or file)"),
    ("wb_img", "[imagem]", "[image]"),
    ("wb_img_err", "nao foi possivel juntar a imagem (so imagens, ate 8 MB)", "could not attach the image (images only, up to 8 MB)"),
    // 5.19c: the web's commands' doors (the MCP's switch, the
    // conversations' list)
    ("uso_mcp_toggle", "mcp: falta o nome do servidor", "mcp: the server's name is missing"),
    ("mcp_desconhecido", "mcp: servidor desconhecido: {}", "mcp: unknown server: {}"),
    ("sessao_nao_encontrada", "conversa nao encontrada (usa /sessoes para ver a lista)", "conversation not found (use /sessions to see the list)"),
    // 5.19d: the web's commands (the TUI's door, in the browser)
    ("wb_ajuda", "/ajuda — mostra esta ajuda", "/help — show this help"),
    ("wb_cmd_novo", "/novo — sessao nova (limpa a conversa e o canvas)", "/new — new session (clears the chat and the canvas)"),
    ("wb_cmd_cancelar", "/cancelar — para a pergunta em curso", "/cancel — stop the running ask"),
    ("wb_cmd_mcp", "/mcp — estados | /mcp on <nome> | /mcp off <nome> (ate o proximo arranque)", "/mcp — states | /mcp on <name> | /mcp off <name> (until the next start)"),
    ("wb_cmd_sessoes", "/sessoes — lista as conversas | /sessao <n> — reabre a conversa n", "/sessions — list the conversations | /session <n> — reopen conversation n"),
    ("wb_subagents_lista", "subagentes (fixo = core, user = data/subagents/):", "sub-agents (fixed = core, user = data/subagents/):"),
    ("wb_terminais_lista", "terminais (processos em curso e recentes — so leitura):", "terminals (running and recent processes — read-only):"),
    ("wb_sessoes_lista", "conversas:", "conversations:"),
    ("wb_sessao_atual", "(atual)", "(current)"),
    ("wb_sessao_reaberta", "conversa {} reaberta", "conversation {} reopened"),
    ("wb_cmd_erro", "comando desconhecido (usa /ajuda)", "unknown command (use /help)"),
    ("wb_mcp_pausado", "pausado", "paused"),
    ("wb_mcp_fora", "fora", "down"),
    ("wb_fila", "na fila: {}", "in the queue: {}"),
    // 5.71b: the user's message went to the RUNNING work (the daemon
    // injects it at the next step of the loop — it does not wait for
    // the task to end)
    ("wb_enviada_fila", "enviada para o trabalho em curso (lida no proximo passo)", "sent to the running work (read at the next step)"),
    // 6.7b: the web's vault-unlock field (the user is far from the PC,
    // no console — the passphrase goes in the browser, not the terminal)
    ("wb_vault_titulo", "cofre bloqueado", "vault locked"),
    ("wb_vault_pp", "passphrase", "passphrase"),
    ("wb_vault_btn", "desbloquear", "unlock"),
    ("wb_vault_ok", "cofre desbloqueado", "vault unlocked"),
    ("wb_vault_erro", "passphrase incorrecta", "wrong passphrase"),
    ("wb_vault_30", "sessao de 30min", "30min session"),
    ("pn_pausado", "pausado", "paused"),
    ("wb_login_titulo", "Nous — entrar", "Nous — sign in"),
    ("wb_login_p", "Para entrar, usa o utilizador e a password da porta web (configurados com `nous auth set`).", "To sign in, use the web door's user and password (set with `nous auth set`)."),
    ("wb_login_user", "utilizador", "user"),
    ("wb_login_pass", "password", "password"),
    ("wb_login_lembrar", "lembrar (1 ano)", "remember (1 year)"),
    ("wb_login_err_cred", "utilizador ou password errados.", "wrong user or password."),
    ("wb_login_err_lock", "demasiadas tentativas. espera 5 minutos.", "too many attempts. wait 5 minutes."),
    ("wb_login_err_cfg", "a porta web nao esta configurada (roda `nous auth set`).", "the web door is not configured (run `nous auth set`)."),
    ("wb_login_err_big", "pedido demasiado grande.", "the request is too large."),
    ("wb_entrar", "entrar", "sign in"),
    // 5.70: the rasto (the agent's action trail: the tools, the
    // targets, the state, the output, the diffs) — the TUI's /rasto
    // and the web's /v1/rasto
    ("rasto_titulo", "rasto das acoes (ultimas {})", "action trail (last {})"),
    ("rasto_vazio", "sem acoes registadas ainda (o rasto nasce no primeiro tool call)", "no actions recorded yet (the trail starts at the first tool call)"),
    ("rasto_alvo", "alvo", "target"),
    ("rasto_saida", "saida", "output"),
    ("rasto_diff", "mudancas", "changes"),
    ("rasto_est_ok", "ok", "ok"),
    ("rasto_est_erro", "erro", "error"),
    ("rasto_est_rep", "repetida", "repeated"),
    ("rasto_est_rec", "recusada", "refused"),
    ("tool_fim", "[ferramenta: {} — {}]", "[tool: {} — {}]"),
    // 5.75: the text face's accordion default (a pipe has no
    // screen: the summary + the first 5 lines + this pointer)
    ("bloco_mais", "  | ...(o resto: /rasto)", "  | ...(the rest: /rasto)"),
    // 5.76: the accordion's self-explanatory hint on the summary
    // line (the user measured he could not tell the block was
    // expandable)
    ("bloco_abrir", "clique para abrir", "click to expand"),
    ("bloco_fechar", "clique para fechar", "click to collapse"),
    ("rasto_web_titulo", "rasto das acoes", "action trail"),
    ("rasto_web_vazio", "sem acoes registadas", "no actions recorded"),
    ("rasto_web_atualizado", "atualizado: {}", "updated: {}"),
    ("rasto_web_alvo", "alvo", "target"),
    ("rasto_web_saida", "saida", "output"),
    ("rasto_web_diff", "mudancas", "changes"),
    ("wb_rasto", "rasto", "trail"),
    ("wb_cmd_rasto", "/rasto — o rasto das acoes (tools, comandos, saidas, diffs)", "/rasto — the action trail (tools, commands, outputs, diffs)"),
];

/// the pt or en template of the key. Unknown key = the key itself
/// (fail-soft: the UI never breaks on a missing translation — the
/// developer sees the key and fixes the table)
pub fn t(lang: Idioma, key: &str) -> &str {
    match TABLE.iter().find(|(k, _, _)| *k == key) {
        Some((_, pt, en)) => match lang {
            Idioma::Pt => pt,
            Idioma::En => en,
        },
        None => key,
    }
}

/// fill the plain {} holes of a template (left to right; a missing
/// hole = the rest of the template verbatim — fail-soft, no panic).
/// the TABLE's templates only use plain holes (no width/precision).
/// pub for the CLI's multi-arg sites (fill(ct("key"), &[...]))
pub fn fill(tmpl: &str, args: &[&str]) -> String {
    let mut out = String::with_capacity(tmpl.len() + 64);
    let mut rest = tmpl;
    for a in args {
        match rest.find("{}") {
            Some(i) => {
                out.push_str(&rest[..i]);
                out.push_str(a);
                rest = &rest[i + 2..];
            }
            None => break,
        }
    }
    out.push_str(rest);
    out
}

/// build 5.15 (phase 4): the key's template with its holes filled.
/// format!/anyhow! only accept LITERAL format strings, so the
/// language-aware path goes through these helpers (1/2/3 args)
pub fn tf1(lang: Idioma, key: &str, a: impl AsRef<str>) -> String {
    fill(t(lang, key), &[a.as_ref()])
}

pub fn tf2(
    lang: Idioma,
    key: &str,
    a: impl AsRef<str>,
    b: impl AsRef<str>,
) -> String {
    fill(t(lang, key), &[a.as_ref(), b.as_ref()])
}

pub fn tf3(
    lang: Idioma,
    key: &str,
    a: impl AsRef<str>,
    b: impl AsRef<str>,
    c: impl AsRef<str>,
) -> String {
    fill(t(lang, key), &[a.as_ref(), b.as_ref(), c.as_ref()])
}

/// build 5.15 (phase 4c): the CLI binary's language. Set ONCE in
/// main() right after the config loads (the REPL, the TUI and the
/// module bails share it). Default = Pt: a process that never sets
/// it (tests, the daemon before main's line) stays Portuguese
static CLI_LANG: std::sync::OnceLock<Idioma> = std::sync::OnceLock::new();

pub fn set_cli(lang: Idioma) {
    let _ = CLI_LANG.set(lang);
}

/// the CLI's language (Pt when unset)
pub fn cli() -> Idioma {
    *CLI_LANG.get().unwrap_or(&Idioma::Pt)
}

/// the CLI-side t: the key's template in the CLI's language
pub fn ct(key: &str) -> &str {
    t(cli(), key)
}

/// the CLI-side tf1/tf2/tf3 (the key's template with the holes
/// filled, in the CLI's language)
pub fn cf1(key: &str, a: impl AsRef<str>) -> String {
    tf1(cli(), key, a)
}

pub fn cf2(key: &str, a: impl AsRef<str>, b: impl AsRef<str>) -> String {
    tf2(cli(), key, a, b)
}

pub fn cf3(
    key: &str,
    a: impl AsRef<str>,
    b: impl AsRef<str>,
    c: impl AsRef<str>,
) -> String {
    tf3(cli(), key, a, b, c)
}

/// the wire values (the pt protocol: arrancado/terminado/morto/
/// concluido/repetida) -> the display word in the CLI's language.
/// Unknown value = verbatim (fail-soft, like t)
pub fn wire_state(v: &str) -> &str {
    match v {
        "arrancado" => ct("proc_arrancado"),
        "terminado" => ct("proc_terminado"),
        "morto" => ct("proc_morto"),
        "concluido" => ct("sub_concluido"),
        "repetida (nao executada)" => ct("sub_repetida"),
        other => other,
    }
}

/// the sub-agent's type tag (the wire's pt "geral" -> the display
/// word; "explore" is the same in both)
pub fn wire_tag(v: &str) -> &str {
    match v {
        "geral" => ct("sub_geral"),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_pt_and_default_en() {
        // 5.18d: the base is English - only an explicit "pt" opts in
        assert_eq!(Idioma::parse("pt"), Idioma::Pt);
        assert_eq!(Idioma::parse("PT"), Idioma::Pt);
        assert_eq!(Idioma::parse(" pt "), Idioma::Pt);
        assert_eq!(Idioma::parse("en"), Idioma::En);
        assert_eq!(Idioma::parse(""), Idioma::En); // missing = the base
        assert_eq!(Idioma::parse("fr"), Idioma::En); // unknown = the base
    }

    #[test]
    fn unknown_key_returns_the_key_itself() {
        assert_eq!(t(Idioma::Pt, "no-such-key"), "no-such-key");
        assert_eq!(t(Idioma::En, "no-such-key"), "no-such-key");
    }

    #[test]
    fn table_keys_are_unique() {
        let mut keys: Vec<&str> = TABLE.iter().map(|(k, _, _)| *k).collect();
        let n = keys.len();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), n, "duplicate keys in the TABLE");
    }

    #[test]
    fn pt_column_keeps_the_wording() {
        // the golden set + the users know the PT wording: spot-check
        // that the PT column is the exact old message
        assert_eq!(t(Idioma::Pt, "corpo_ilegivel"), "corpo ilegivel");
        assert_eq!(t(Idioma::Pt, "pedido_cancelado"), "pedido cancelado");
        assert!(t(Idioma::Pt, "aviso_degradado").starts_with("[aviso] A chamada principal ("));
    }

    #[test]
    fn en_column_is_present() {
        assert_eq!(t(Idioma::En, "corpo_ilegivel"), "unreadable body");
        assert!(t(Idioma::En, "aviso_degradado").starts_with("[warning] The main call ("));
        // format holes in the same position (pt and en)
        let pt = t(Idioma::Pt, "copiados");
        let en = t(Idioma::En, "copiados");
        assert_eq!(pt.matches("{}").count(), en.matches("{}").count());
    }

    #[test]
    fn tf_fills_the_holes() {
        assert_eq!(
            tf1(Idioma::Pt, "json_invalido", "x"),
            "JSON invalido: x"
        );
        assert_eq!(tf1(Idioma::En, "json_invalido", "x"), "invalid JSON: x");
        assert_eq!(
            tf2(Idioma::Pt, "copiados", "3", "C:\\x"),
            "3 ficheiros copiados para C:\\x"
        );
        assert_eq!(
            tf3(
                Idioma::Pt,
                "aviso_fallback",
                "m1",
                "e",
                "m2"
            )
            .trim(),
            "[aviso] O modelo m1 falhou: e. Esta resposta e do modelo m2 (fallback automatico)."
        );
        // a template without holes keeps the args out (fail-soft)
        assert_eq!(tf1(Idioma::Pt, "corpo_ilegivel", "x"), "corpo ilegivel");
    }

    #[test]
    fn table_holes_parity() {
        // every template: the same number of holes in pt and en
        for (k, pt, en) in TABLE {
            assert_eq!(
                pt.matches("{}").count(),
                en.matches("{}").count(),
                "holes differ in {}",
                k
            );
        }
    }

    #[test]
    fn cli_helpers_default_to_pt() {
        // a process that never calls set_cli stays in Portuguese
        // (the owner's default; the tests live here)
        assert_eq!(ct("corpo_ilegivel"), "corpo ilegivel");
        assert_eq!(ct("no-such-key"), "no-such-key");
        assert_eq!(cf1("json_invalido", "x"), "JSON invalido: x");
        assert_eq!(wire_state("terminado"), "terminado");
        assert_eq!(wire_state("algo-outro"), "algo-outro");
        assert_eq!(wire_tag("explore"), "explore");
        assert_eq!(wire_tag("geral"), "geral");
        assert_eq!(wire_state("repetida (nao executada)"), "repetida (nao executada)");
    }

    #[test]
    fn cli_column_is_present() {
        assert_eq!(
            t(Idioma::En, "banner"),
            "nous - we are you and the memory"
        );
        assert_eq!(t(Idioma::Pt, "banner"), "nous — somos tu e a memoria");
        assert_eq!(t(Idioma::En, "proc_arrancado"), "started");
        assert_eq!(t(Idioma::Pt, "proc_arrancado"), "arrancado");
    }
}

