# Plugins de código (desenho)

> **Estado (5.53):** passos 1-3 FEITOS e provados ao vivo.
>
> - **Passo 1 (contrato):** `src/plugins.rs` tem o trait `Plugin`,
>   o trait `DbProvider`, o `PluginEnv`, o `PluginRegistry`, e o
>   `HelloPlugin` (de brinquedo, in-process).
> - **Passo 2 (loader real):** o loader (descobrir + compilar +
>   `libloading` + despachar + `plugin_reload`) está no core. O
>   plugin de brinquedo `hello` (uma crate dylib em
>   `plugins/hello/`) carrega ao vivo: o vtable é lido, a tool é
>   despachada, a FFI funciona. 156 tools ao vivo.
> - **Passo 3 (DB provider):** o `Db` (SQLite) implementa o trait
>   `DbProvider` (query, exec, schema). O core passa o `Db` como
>   `&dyn DbProvider` no `PluginEnv` — as tools dos plugins têm
>   acesso ao SQLite através da abstracção.
>
> **Passo 4 (migração das financas):** FEITO (5.53). O plugin
> `financas` (uma crate dylib em `plugins/financas/`) carrega ao
> vivo: 10 tools `fin_*` (fin_add, fin_list, fin_accounts,
> fin_categories, fin_set_category, fin_rule_add, fin_credit_set,
> fin_credit_list, fin_budget_set, fin_recorrente_set). O plugin
> recebe os function pointers para o DB do core (as FFI shims:
> `nous_db_query`, `nous_db_exec`, `nous_free_str`) e usa-os para
> fazer SQL. O LLM chamou `fin_accounts` e `fin_credit_list` ao vivo
> e recebeu os dados do SQLite através da FFI. O core JÁ NÃO declara
> as 9 tools `fin_*` que o plugin fornece (o dispatch e o builtin
> list estão limpos; 32 builtin tools). Ficam no core: `fin_ingest`,
> `fin_report`, `fin_category_set`, `fin_sync` (dependem do pdf, do
> banco, dos templates — a migração delas é o passo 5).
>
> **Decisão pendente (validar de manhã):** as 10 functions de
> escrita (`add_row`, `credit_set`, `budget_set`, `recorrente_set`,
> `set_category`, `list_rows`, `add_rule`, `find_or_create_category`,
> `valid_iso_date`, `CreditSetParams`) estão duplicadas — no core
> (`src/fin.rs`, agora só usadas pelos testes) e no plugin. Para
> remover a cópia do core (zero dead code), o schema das tables
> `fin_*` tem de viver no plugin (o user confirmou: "o schema vive
> no plugin que o usa"). Isso exige que o plugin aplique as suas
> próprias migrações ao DB que o core lhe passa, e que o `ingest`/
> `report` do core garantam que o plugin já criou as tables. É uma
> mudança de arquitectura na camada do DB — fica para validar.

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
/// o que o core entrega ao plugin no init (o mínimo)
pub struct PluginEnv<'a> {
    pub data_dir: &'a Path,                  // onde o plugin guarda
    pub db: Option<&'a dyn DbProvider>,      // o plugin de DB (a
                                              // abstracção: SQLite
                                              // hoje, Postgres
                                              // amanhã)
    pub log: &'a dyn Fn(&str),               // o log do daemon
    pub vault: Option<&'a crate::secrets::SecretStore>,
}
```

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
4. **A migração das financas** para `plugins/financas/` (o teste de
   verdade: as mesmas tools, o mesmo comportamento; as páginas
   financeiras passam a receber dados via JSON / via o plugin de
   DB). **FEITO PARCIAL (5.53):** o plugin `financas` (6 tools
   `fin_*`) carrega ao vivo e faz SQL através das FFI shims. O core
   mantém as tools `fin_*` antigas (a remoção das do core + a
   migração das tools mais complexas — fin_ingest, fin_sync,
   fin_report, fin_credit_*, fin_budget_set, fin_recorrente_set —
   para o plugin é o próximo passo).
5. **A migração dos readers** (`pdf`, `code_index`, `clip`) para
   `plugins/readers/` (o segundo lote — a mesma mecânica).
6. **A auto-melhoria dos plugins**: o Nous cria/edita um plugin e o
   `plugin_reload` o activa — o loop completo (igual ao
   `self_update`, mas mais barato porque não recompila o core).

Cada passo: build 0 warnings, clippy 0, testes, commit, deploy,
smoke ao vivo.

## Por que a auto-update fica no core (e não em plugin)

A auto-update é a capacidade que actualiza o core. Não pode depender
do mecanismo de plugins, que é o que ela própria actualiza. Por isso
fica no core — é a peça crítica. Os plugins (as financas, os
readers, o DB) ficam fora.
