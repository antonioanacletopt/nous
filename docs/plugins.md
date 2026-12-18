# Plugins de código (desenho)

> **Estado (8d):** passos 1-8 FEITOS + o emagrecimento do core
> atingido (a regra do user: o grafo + a orquestração central
> ficam SEMPRE no core). A auto-melhoria está completa:
> criar (8), provar por teste (8b), medir (8c), desligar (8c),
> e o loop autónomo (8d). O CI (GitHub Actions) corre o
> pipeline em cada push. As métricas dos plugins são visíveis
> no painel (9).
>
> - **Passo 1 (contrato):** `src/plugins.rs` tem o trait
>   `Plugin`, o `PluginEnv`, o `PluginRegistry`, e o
>   `HelloPlugin` (de brinquedo, in-process).
> - **Passo 2 (loader real):** o loader (descobrir + compilar +
>   `libloading` + despachar + `plugin_reload`) está no core.
> - **Passo 3 (DB provider):** o `Db` (SQLite) implementa o
>   trait `DbProvider` (as functions do core — `fin_ingest`,
>   `fin_report` — têm acesso ao SQLite).
> - **Passo 4 (migração das financas):** o plugin `financas`
>   (uma crate dylib) carrega ao vivo: 10 tools `fin_*`. O core
>   JÁ NÃO declara essas tools (32 builtin; as 10 fns de
>   escrita + 12 testes removidos do core — zero dead code).
> - **Passo 5 (dependências + o DB como plugin):**
>   - o **manifesto** `plugin.toml` (o `provides`/`requires`/
>     `depends_on`) + a **resolução topológica** no loader
>     (as dependências carregam ANTES dos dependentes; um
>     ciclo é deixado de fora, fail-soft). Um plugin pode
>     depender de OUTRO PLUGIN (por nome, `depends_on`) ou de um
>     CONTRATO (`requires`): qualquer plugin que forneça o
>     contrato satisfaz. O contrato, não o plugin, é a
>     dependência.
>   - o **DB é um plugin** (`plugins/db-sqlite/`): fornece o
>     contrato `db`. O core NÃO o carrega directamente nos
>     plugins — carrega o plugin de DB, chama `db_init` (abrir +
>     migrar), e guarda os seus function pointers
>     (`db_query`/`db_exec`/`db_free`) no `DbFfi`, que passa aos
>     plugins que `requires` `db` (as financas). Um plugin
>     `db-postgres` com a MESMA assinatura forneceria o mesmo
>     contrato — o plugin financeiro não mudaria
> - **Ficam no core (passo 6):** `fin_ingest`, `fin_report`,
>   `fin_sync` (dependem do pdf, do banco, dos templates). O
>   `fin_category_set` já saiu (6.1). As migrações `fin_*` já
>   vivem no plugin `db-sqlite` (o schema do domínio)
>
> **5.54 (FEITO):** (a) subagentes configuráveis — cada
> subagente vive num `data/subagents/<nome>.toml` (nome, modelo,
> descrição, tools, system prompt) + os fixos no core (`src/
> subagents.rs`). O painel web lista-os (`/subagents`); a tool
> `subagent_reload` recarrega sem restart. (b) o painel de
> **terminais** (READ-ONLY): o user vê os processos em curso
> (o comando, o output em directo, o estado, a duração) via
> `/terminais` — como o OpenCode. Não mata nem interage (um bug
> no painel não mata processos)
> tool `subagent_*`. O core mantém os 2 fixos (explore, general)
> para o sistema. O painel de **terminais** é READ-ONLY: o user
> vê cada processo/subagente em curso (o comando, o output em
> directo, o estado, a duração) — não mata nem interage (mais
> simples e mais seguro: um bug no painel não mata processos)

O princípio (acordado): tudo o que PODE ser plugin, DEVE ser plugin;
o core fica com o que é core. O core fica pequeno e estável; as
extensões vivem fora. O Nous pode criar/actualizar/utilizar
capacidades sem recompilar nem reescrever o núcleo.

Este desenho assenta no que foi medido no código actual (não em
suposições). As financas são a primeira migração porque são
auto-contidas.

## O que já são "plugins" (sem o nome)

| Tipo | Como estende | O Nous cria? | Toca no core? |
|------|-------------|--------------|---------------|
| Páginas (templates) | UI + dados, em ficheiro | SIM (page_set) | NÃO |
| MCP servers | Ferramentas externas, via protocolo | NÃO (o user configura) | NÃO |
| **Plugins de código** | Rust, capacidade nova | **AQUI que se decide** | NÃO (o objectivo) |

## A escolha: como é que um plugin fala com o core

**A. Plugin = processo separado (MCP)**
- Isolamento total. Mas: cada chamada é um processo + serialização
  (latência); e o plugin NÃO tem acesso directo ao estado do core.
  Para capacidade de cálculo (um extrato novo, um cálculo
  financeiro), o MCP tem estes dois custos.

**B. Plugin = crate Rust, ligada em runtime (.dll/.so)** — ESCOLHIDA
- Fica no processo, partilha o estado, é mais rápida.
- Um bug de segurança num plugin tem o processo inteiro: o risco é
  controlado pelo facto de o plugin ser código do próprio usuário
  (a casa, não código de terceiros — a mesma confiança que o core).
- A auto-update continua a recompilar o core; os plugins
  recompilam sozinhos (mais baratos) e o daemon recarrega-os.

## A fronteira: o que é core e o que é plugin

O core **orquestra**; os plugins **dão capacidade** e **guardam
dados**. O plugin nunca é a memória nem o mecanismo genérico — é
uma coisa que o core chama.

**Fica no core (o que é core):**
- o **grafo** (a memória — a essência do Nous; a excepção que o
  usuário decidiu)
- o **LLM**, o **router de modelos**, o **scheduler**, o **loader
  de plugins**
- o **mecanismo genérico de templates** (o engine de páginas,
  `pages.rs`): renderiza qualquer template com qualquer fonte de
  dados (SQL, JSON, nomeada). É um mecanismo, não uma capacidade —
  o mesmo que renderiza a lista de compras ou o relatório
  financeiro
- a **auto-update** (a peça crítica que actualiza o core)
- o **estado mínimo** do próprio daemon (`meta`: key/value)

**Vai para plugins (o que pode):**
- **o repositório** (`db.rs`): o SQLite (hoje) — o trait é
  genérico, amanhã Postgres ou qualquer outro, sempre como plugin.
  O plugin de DB **só é coisas da DB**: abrir, migrar (as migrações
  que ele próprio regista), query, executar. Não sabe de financas
  nem de templates
- **as financas** (`fin.rs`, `eb.rs`, `stmt.rs` + as tools `fin_*`
  + o tick de sync + as migrações financeiras + as páginas
  financeiras: extrato, pagamentos, relatório financeiro). Tudo o
  que é financeiro. As migrações v2-v5 e v8 (as tabelas `fin_*` +
  os triggers) passam para o plugin financeiro, que as regista no
  plugin de DB
- **os readers** (`pdf.rs`, `code_index.rs`, `clip.rs`) —
  capacidades de leitura, auto-contidas
- **as tarefas** (`tasks.rs`, `taskrules.rs`)
- **as páginas não-financeiras** (relatório semanal, etc.) quando o
  usuário quiser

A fronteira, resumida: **o core não sabe de financas, de PDFs, nem
de tarefas. Sabe orquestrar, memorizar, e carregar plugins.**

## O padrão de dados para templates (a chave da separação)

O engine de templates (core) recebe os dados via **JSON**, NUNCA
via `Db` directo. Uma página tem fontes:
- **nomeadas** (`house.stats`, `fin.report`) — o core despacha para
  a capacidade que as fornece (o plugin financeiro fornece
  `fin.report`)
- **SQL** — hoje vai directo ao `Db`; na fronteira nova, o core
  despacha a query para o **plugin de DB** (o core não tem o `Db`
  directo)
- **JSON** — os dados vêm prontos (o plugin ou o core passam um
  objecto)

Isto é o que torna o mecanismo comum: o engine não sabe de SQLite,
nem de Postgres, nem de financas. Sabe de JSON. O plugin de DB é o
único que sabe de SQLite.

## A superfície de estado (o que o core entrega ao plugin)

Medido: as funções da `fin.rs` são puras e operam sobre um `Db`.
Na fronteira nova, o plugin financeiro recebe o **plugin de DB**
(por referência), não o `Db` directamente. O plugin NUNCA vê o
grafo, o router, os MCP ou o ToolEnv — só o que declara que
precisa:

```rust
/// os function pointers de DB, tal como o plugin de DB
/// (o que FORNECE o contrato `db`) os exportou. Um plugin
/// db-postgres exportaria a MESMA assinatura
#[derive(Clone, Copy)]
pub struct DbFfi {
    pub query: *mut u8,   // db_query(db, sql, sql_len, params, params_len) -> *mut u8
    pub exec:  *mut u8,   // db_exec(db, sql, sql_len, params, params_len) -> i64
    pub free:  *mut u8,   // db_free(p)
    pub ptr:   *mut u8,   // o ponteiro opaco que o plugin de DB dá
}

/// o que o core entrega ao plugin (o mínimo)
pub struct PluginEnv<'a> {
    pub data_dir: &'a Path,                  // onde o plugin guarda
    pub db: Option<&'a DbFfi>,               // o plugin de DB (via
                                             // os seus function
                                             // pointers; SQLite
                                             // hoje, Postgres
                                             // amanhã)
    pub log: &'a dyn Fn(&str),               // o log do daemon
    pub vault: Option<&'a crate::secrets::SecretStore>,
}
```

O `DbFfi` vem do plugin de DB: o loader, ao carregar o plugin
que fornece o contrato `db`, chama `db_init` (uma vez, com a
data dir) e guarda os function pointers no registry. O dispatch
passa-os no `PluginEnv` dos plugins que os precisam. O core não
passa o `Db` directamente aos plugins — ele é dono do `Db`
apenas para as suas próprias functions de transição
(`fin_ingest`, `fin_report`).

## O trait (o contrato)

```rust
pub trait Plugin {
    fn name(&self) -> &str;
    /// as tools que o plugin dá ao Nous (nome + descrição + params)
    fn tools(&self) -> Vec<ToolDecl>;
    /// chama uma tool (o core despacha para cá)
    fn call(&self, name: &str, args: &J, env: &PluginEnv) -> PluginResult;
    /// (opcional) o tick periódico (o scheduler)
    fn tick(&self, env: &PluginEnv) {}
    /// (opcional) a frequência do tick, em segundos
    fn tick_secs(&self) -> Option<u64> { None }
}

/// a abstracção do repositório (o plugin de DB implementa-a; o core
/// despacha para ela; o plugin financeiro usa-a)
pub trait DbProvider: Send + Sync {
    fn query(&self, sql: &str, params: &[J]) -> Result<J>;
    fn exec(&self, sql: &str, params: &[J]) -> Result<u64>;
    fn migrate(&self, name: &str, sql: &str) -> Result<()>;
    fn schema(&self) -> Result<String>;
}
```

O `PluginResult` é o mesmo espírito do `ToolResult` do core
(Material / Empty / Error) — mas definido no contrato, não no core.

## A migração das financas (o primeiro plugin)

O que sai do core e vai para `plugins/financas/`:
- `fin.rs` (as funções puras)
- `eb.rs` (o sync PSD2 — o JWT, o consent, a janela)
- `stmt.rs` (a leitura dos extractos)
- as tools `fin_*` (o `call` do plugin)
- o tick de sync (o `tick` do plugin)
- **as migrações financeiras** (v2-v5, v8) — o plugin regista-as no
  plugin de DB no arranque
- **as páginas financeiras** (extrato, pagamentos, relatório
  financeiro) — ficam no plugin (são do financeiro)

O que fica no core:
- `pages.rs` (o engine genérico de templates — agora recebe dados
  via JSON / via o plugin de DB, NUNCA via `Db` directo)
- o estado `meta` (key/value do daemon)
- o loader, o scheduler, o router, o grafo

A migração é **aditiva e reversível**: o core continua a compilar
sem o plugin (as financas ficam off, fail-soft — igual ao MCP). E o
plugin, uma vez carregado, dá exactamente as mesmas tools de hoje.

## O fluxo de vida (o que o Nous faz)

1. O Nous (com as tools de ficheiros) escreve a crate do plugin em
   `data/plugins/<nome>/` (o `Cargo.toml` + o `src/lib.rs`).
2. Chama `plugin_reload` (ou o daemon arranca e descobre).
3. O core compila o dylib, carrega-o, e as tools aparecem.
4. Se o plugin falha a compilar ou a correr: o core loga, e as suas
   tools não aparecem (fail-soft, igual ao MCP — a casa nunca cai).

## Os riscos que o mecanismo tem de garantir

- **Isolamento de falha**: um panic no plugin não mata o daemon
  (o core envolve o `call` num `catch_unwind`, igual ao `exec_tool`).
- **Compilação**: o build do plugin é separado do build do core
  (mais barato; a auto-update continua a tratar do core).
- **Versões/ABI**: o dylib é compilado contra o MESMO rustc do core
  (mesma toolchain; o core valida a versão antes de carregar). Um
  dylib de outra versão é recusado com erro claro.
- **Segurança**: o plugin só vê o `PluginEnv` (a superfície curta).
  Não há `unsafe` no contrato; o `libloading` é o único ponto
  `unsafe` (confiado, por ser código do próprio usuário).
- **Estado**: o plugin de DB é partilhado por referência (o trait é
  `Send + Sync`); o plugin financeiro nunca "possui" a conexão.

## A ordem de construção (o plano)

1. **O contrato** (`plugins.rs` + o trait `Plugin` + o trait
   `DbProvider` + o `PluginEnv`) — no core. Compila e carrega um
   plugin **de brinquedo** (um "hello" que dá uma tool) para provar
   o mecanismo, sem tocar nas financas. **FEITO (5.53):** o contrato
   está em `src/plugins.rs`; o `HelloPlugin` é registado no arranque
   do daemon; as tools dos plugins entram na lista de tools e no
   dispatch (o `exec_tool_1` tenta os plugins antes dos MCPs); o
   `PluginRegistry` é fail-soft (um plugin que falha é logado e
   deixado de fora). 3 testes no core (o registry, a tool hello, a
   falha).
2. **O loader real** (descobrir + compilar + `libloading` +
   despachar + `plugin_reload`). **FEITO (5.53):** o loader está em
   `src/plugins.rs` (`load_all_plugins`, `load_plugin_from_dir`,
   `reload_plugins`); o daemon descobre os plugins em
   `data/plugins/` no arranque e compila-os (cargo build --release);
   a tool `plugin_reload` recarrega sem restart; o plugin de
   brinquedo `hello` (uma crate dylib em `plugins/hello/`) carrega
   ao vivo (a FFI funciona: o vtable é lido, a tool é despachada).
   O dylib é procurado em `target/release/` (onde o cargo o põe).
3. **O plugin de DB** (o `DbProvider` sobre o SQLite; o `meta` fica
   no core, as migrações financeiras vão para o plugin
   financeiro). **FEITO (5.53):** o `Db` implementa o trait
   `DbProvider` (query, exec, schema); o core passa o `Db` como
   `&dyn DbProvider` no `PluginEnv` (as tools dos plugins têm
   acesso ao SQLite). O `meta` (key/value do daemon) fica no core;
   as migrações financeiras ainda estão no core (vão para o plugin
   financeiro no passo 4).
4. **A migração das financas** para `plugins/financas/`. **FEITO
   (5.53):** o plugin `financas` carrega ao vivo com 10 tools
   `fin_*` (fin_add, fin_list, fin_accounts, fin_categories,
   fin_set_category, fin_rule_add, fin_credit_set, fin_credit_list,
   fin_budget_set, fin_recorrente_set). O core JÁ NÃO as declara
   (32 builtin tools); as 10 fns de escrita + 12 testes foram
   removidos do core (zero dead code). Ficam no core: fin_ingest,
   fin_report, fin_category_set, fin_sync (passo 6).
5. **Dependências + contratos + o DB como plugin**. **FEITO
   (5.53):**
   - o manifesto `plugin.toml` (name, version, provides,
     requires, depends_on). Ausente = plugin auto-contido
   - a resolução topológica no loader (Kahn): as dependências
     (por nome e por contrato) carregam primeiro; um ciclo é
     deixado de fora (fail-soft)
   - o contrato, não o plugin, é a dependência: um plugin
     `requires = ["db"]` é satisfeito por QUALQUER plugin
     que forneça `db` (sqlite hoje, postgres amanhã)
   - o plugin `db-sqlite` (em `plugins/db-sqlite/`): fornece o
     contrato `db`. Exporta `db_init` (abrir + migrar),
     `db_query`, `db_exec`, `db_free`. O loader chama `db_init`
     uma vez e guarda os function pointers no `DbFfi` do
     registry, que passa aos plugins dependentes
   - 5 testes novos no core (manifesto, topo order, ciclo,
     contrato do core, dependência dura)
6. **As financas completas** (passo a passo):
    - **6.1 fin_category_set (FEITO, 5.54)**: a tool + a fn
      `category_set` saíram do core para o plugin financas (só
      precisa do BD, que o plugin já tem). O core já não declara
      a tool nem a fn (zero dead code); o dispatch do plugin a
      trata antes do core. A migração `fin_*` já vive no plugin
      `db-sqlite` (o schema do domínio)
    - **6.2 fin_report (FEITO, 5.54)**: as fns `report`,
      `report_page`, `summary` + as helpers (`plan_for`,
      `follow_real`, `mov_row`, `movs_total`, `installment_due`,
      `data_months`, `month_range`, `default_month`, `cents_of`)
      saíram do core (fin.rs) para o plugin financas. O plugin
      ganhou 2 tools: `fin_report_data` (a data da pagina: um
      report por mes, a folha aberta, os creditos) e
      `fin_summary` (o resumo curto). O plugin ganhou a dep
      `chrono`. O core `pages.rs` (os sources `fin.report`/
      `fin.summary`) e o `http.rs` resolvem via o plugin (o
      `FinSourceFn` closure + o `find_plugin`). O core
      `fin.rs` encolheu ~600 linhas
    - **6.3 fin_ingest (FEITO, 5.54)**: a fn `ingest` + o
      parser `stmt` (o state machine dos 3 layouts dos
      extratos do Santander) saíram do core para o plugin
      financas. O plugin ganhou a dep `pdf-extract` (a MESMA
      fork vendorizada do core, path absolute porque o plugin
      é compilado a partir do seu próprio dir) + o `stmt.rs`
      (copiado, os MESMOS tests). O `DbAccess::exec` agora
      devolve as linhas afectadas (o i64 do FFI). O core
      `tool_fin_ingest` é agora a PORTA: resolve o path
      relativo e encaminha para o `fin_ingest` do plugin. O
      core `src/stmt.rs` foi removido (mod stmt em main.rs)
    - **6.4 fin_sync (FEITO, 5.54)**: a fn `sync` (o Enable
      Banking PSD2: o link + a sincronização) + o `eb.rs`
      (ASPSp, JWT RS256, reqwest, browser) saíram do core para
      o plugin financas. O plugin ganhou o módulo `eb` (o
      EbState, o jwt, o link_start, o sync, o
      row_from_transaction, o account_from_details, o
      eur_to_cents) + o `sync_rows` local (o insert em massa) +
      a tool `fin_sync` (o dispatch: o link_or_sync com a
      data_dir + o browser). O plugin ganhou as deps `reqwest`,
      `rsa`, `sha2`, `base64`, `rand`, `serde`, `pkcs8`. O
      core `tool_fin_sync` é agora a PORTA: mantém o GUARD
      (uma sincronização de cada vez, partilhado com o
      scheduler) e encaminha para o plugin. O core `eb.rs`
      perdeu o LINK (o link_start, o list_aspsps, o
      link_or_sync) — moveu para o plugin; mantém o SYNC (a
      porta do scheduler) + o EbState + um sync_rows local
      (a cópia do scheduler). O core `fin.rs` perdeu o
      sync_rows + o test + os helpers (slug,
      find_or_create_account, pick_rule, match_rule)
    - **6.4b scheduler no tick do plugin (FEITO, 5.54)**: a
      sincronização bancária periódica (o check do consent PSD2 +
      a gate pelo sync_minutes do config) agora corre no TICK do
      plugin financas (60s). O scheduler do core lê o RESULTADO
      do tick (o `tick_result`: "consent_expirado" -> o alerta
      ao user, no máximo 1x/dia). O plugin ganhou o
      `eb::tick_sync` + o `sync_minutes_cfg` (lê
      [financas].sync_minutes do config file) + o
      `is_consent_error`. O core `plugins.rs` ganhou o
      `Plugin::tick_result` + o `PluginRegistry::tick_all` + o
      `DynamicPlugin::tick_result` + o campo `tick_result` no
      vtable. O core `eb.rs` encolheu para o EbState (o painel
      + o scheduler leem-no; o código vive no plugin). O core
      `config.rs` perdeu o FinancasConfig (o plugin lê o
      [financas] do config file directamente). O core
      `Cargo.toml` perdeu rsa + pkcs8 (o plugin tem-as)

7. **A migração dos readers** (FEITO, 5.54): o `pdf` (o
   pdf-extract) moveu para `plugins/readers/` (a tool `read_pdf`
   + o extract_pages + o extract_text + os tests). O core
   `tool_read_pdf` é agora a PORTA: resolve o path relativo e
   encaminha para o plugin (o resultado continua capping no
   core, READ_PDF_CAP=20000). O core perdeu o `pdf.rs` (mod
   pdf em main.rs) + a dep `pdf-extract` + o patch. O
   `code_index` (704 linhas) NÃO moveu: depende do knowledge
   graph (o core's graph.rs — a retrieval estruturada). O
   `clip` (74 linhas, Win32 FFI) NÃO moveu: é a clipboard do
   TUI (o domínio do core, não um reader)
8. **A auto-melhoria dos plugins** (FEITO, 5.54): a tool
   `plugin_create` scaffoldeia um novo plugin em
   `data/plugins/<name>/` (Cargo.toml + plugin.toml + src/lib.rs
   com a vtable + uma tool echo). O modelo edita o src/lib.rs
   (file tools) para adicionar as tools reais, e chama
   `plugin_reload` para compilar + carregar (sem reiniciar o
   daemon). O scaffold template vive em `src/plugin_scaffold.rs`
   (uma raw string com placeholders __NAME__ e __TOOL__; o
   scaffold_lib_rs faz .replace()). O loop: plugin_create ->
   file_edit -> plugin_reload -> o proximo ask ve as tools novas.
   - **Provado por teste** (8b): o scaffold compila com 0 warnings
     e exporta o symbol, verificado por um teste de integracao
     (cargo test -- --ignored scaffold). A escrita do scaffold e
     partilhada entre a tool e o teste (sem deriva)
   - **Feedback** (8c): a tool `plugin_state` mostra as metricas
     por plugin (calls, errors, avg/last ms) + as cargas
     falhadas. O modelo le isto para decidir se um plugin precisa
     de melhoria (o loop de auto-melhoria: plugin_state -> editar
     -> plugin_reload -> plugin_state)
   - **Unload limpo** (8c): a tool `plugin_disable` desativa um
     plugin SEM restart (as tools desaparecem do proximo ask, o
     tick para). O provider do DB e recusado (quebraria os
     plugins que usam o banco). Reativar com plugin_reload
    - **Loop autonomo** (8d): o scheduler verifica a SAUDE dos
      plugins a cada tick. Um plugin com >= 10 chamadas e >= 3
      erros e sinalizado com um alerta (no maximo 1x/dia por
      plugin, o mesmo rate-limit do consent bancario). O user ve
      no painel; o modelo sabe via plugin_state qual plugin
      melhorar. Deterministico (sem modelo no loop): o limiar e
      fixo. A funcao pura plugin_health_unhealthy e testada em
      isolamento (+1 teste)
 9. **Metricas no painel** (FEITO, 9): as metricas por plugin
    (calls, errors, avg/last ms) sao VISIVEIS no painel web e TUI,
    nao so legiveis pelo modelo. O stats_payload ganhou o campo
    "plugins" (PluginRegistry::metrics_snapshot + falhados); o
    painel tem a linha "plugins: N ativos" + uma sub-linha por
    plugin (nome, chamadas, erros) + os falhados. Linhas <= 28
    chars (invariante do painel). Ausente (daemon antigo) = a
    seccao cai (fail-soft); vazio = sem header (+1 teste)
 10. **CI (FEITO, o pipeline do perfeito)**: o GitHub Actions
     (.github/workflows/ci.yml) corre em cada push: (1) build,
     (2) clippy -D warnings (a regra de zero warnings no nosso
     codigo), (3) testes completos, (4) a prova de integracao do
     scaffold (--ignored scaffold). Nota: RUSTFLAGS=-D warnings
     foi rejeitado (aplica-se as deps e crasha o rustc); o
     clippy e quem aplica a regra (cap-limits as deps)

Cada passo: build 0 warnings, clippy 0, testes, commit, deploy,
smoke ao vivo.

## Por que a auto-update fica no core (e não em plugin)

A auto-update é a capacidade que actualiza o core. Não pode depender
do mecanismo de plugins, que é o que ela própria actualiza. Por isso
fica no core — é a peça crítica. Os plugins (as financas, os
readers, o DB) ficam fora.
