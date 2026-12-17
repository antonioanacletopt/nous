# Plugins de código (desenho)

O princípio (acordado): coisas novas, úteis ou opcionais não devem
vir no core do Nous, mas como plugin. O core fica pequeno e estável;
as extensões vivem fora. O Nous pode criar/actualizar/utilizar
capacidades sem recompilar nem reescrever o núcleo.

Este desenho assenta no que foi medido no código actual (não em
suposições): a caixa financeira (`fin.rs`, `eb.rs`, `stmt.rs`) é o
primeiro caso de teste porque é auto-contida.

## O que já são "plugins" (sem o nome)

| Tipo | Como estende | O Nous cria? | Toca no core? |
|------|-------------|--------------|---------------|
| Páginas (templates) | UI + dados, em ficheiro | SIM (page_set) | NÃO |
| MCP servers | Ferramentas externas, via protocolo | NÃO (o user configura) | NÃO |
| **Plugins de código** | Rust, capacidade nova | **AQUI que se decide** | NÃO (o objectivo) |

## A escolha: como é que um plugin fala com o core

Duas opções foram consideradas:

**A. Plugin = processo separado (MCP)**
- Isolamento total (um plugin que morre não arrasta o daemon).
- Mas: cada chamada é um processo + serialização (latência); e o
  plugin NÃO tem acesso directo ao estado do core (tem de pedir tudo
  via tools). Para capacidade de cálculo que o Nous chama no meio de
  um raciocínio (um extrato novo, um cálculo financeiro), o MCP tem
  estes dois custos.

**B. Plugin = crate Rust, ligada em runtime (.dll/.so)** — ESCOLHIDA
- Fica no processo, partilha o estado, é mais rápida.
- Um bug de segurança num plugin tem o processo inteiro: o risco é
  controlado pelo facto de o plugin ser código do próprio usuário
  (a casa, não código de terceiros — a mesma confiança que o core).
- A auto-update continua a recompilar o core; os plugins recompilam
  sozinhos (mais baratos) e o daemon recarrega-os.

Para capacidade de cálculo (o nosso caso: as financas), B é a certa.

## O que é um plugin

Um plugin é uma **crate Rust** (um dylib: `.dll` no Windows, `.so`
no Linux) que implementa um trait fino (`Plugin`). O core:
1. Descobre os plugins numa pasta (`data/plugins/<nome>/`).
2. Compila-o (ou recompila se mudou) — `cargo build` do dylib.
3. Carrega-o (`libloading`) e chama o seu `init`.
4. Regista as **tools** que o plugin declara (o Nous passa a vê-las).
5. Regista os **ticks** que o plugin declara (o scheduler corre-os).
6. Em runtime: uma tool `plugin_reload` recarrega sem reiniciar.

O plugin vive **fora** do core: o core não conhece o código
financeiro; só conhece o trait e as capacidades que o plugin declara.

## A superfície de estado (o que o core partilha)

Medido: as funções da `fin.rs` são puras e operam sobre um `Db`
(um `Mutex<Connection>` SQLite — thread-safe). O plugin precisa,
portanto, de uma **interface** curta, não de acesso directo aos
campos do Daemon:

```rust
/// o que o core entrega ao plugin no init (o mínimo)
pub struct PluginEnv<'a> {
    pub data_dir: &'a Path,        // onde o plugin guarda o seu
    pub db: Option<&'a crate::db::Db>,  // o SQLite (as financas)
    pub log: &'a dyn Fn(&str),     // o log do daemon
    pub vault: Option<&'a crate::secrets::SecretStore>,
}
```

O plugin NUNCA vê o grafo, o router, os MCP ou o ToolEnv — só o que
declara que precisa. Isto é o que torna o mecanismo seguro: a
superfície é curta e explícita.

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
```

O `PluginResult` é o mesmo espírito do `ToolResult` do core (Material
/ Empty / Error) — mas definido no contrato, não no core.

## A migração das financas (o primeiro plugin)

O que sai do core e vai para `plugins/financas/`:
- `fin.rs` (as funções puras sobre o `Db`)
- `eb.rs` (o sync PSD2 — o JWT, o consent, a janela)
- `stmt.rs` (a leitura dos extractos)
- as tools `fin_*` (o `call` do plugin)
- o tick de sync (o `tick` do plugin, a mesma lógica do
  `tick_eb_sync` actual)

O que FICA no core (o ponto de extensão):
- `plugins.rs` (o loader: descobrir, compilar, carregar, despachar)
- o `Db` (o SQLite continua no core — é a casa dos dados)
- o registo de tools (o core junta as tools dos plugins às builtin)
- o scheduler (o core corre o `tick` de cada plugin)

A migração é **aditiva e reversível**: o core continua a compilar
sem o plugin (as financas ficam off, fail-soft — igual ao MCP). E o
plugin, uma vez carregado, dá exactamente as mesmas tools de hoje.

## O fluxo de vida (o que o Nous faz)

1. O Nous (com as tools de ficheiros) escreve a crate do plugin em
   `data/plugins/financas/` (o `Cargo.toml` + o `src/lib.rs`).
2. Chama `plugin_reload` (ou o daemon arranca e descobre).
3. O core compila o dylib, carrega-o, e as tools aparecem.
4. Se o plugin falha a compilar ou a correr: o core loga, e as suas
   tools não aparecem (fail-soft, igual ao MCP — a casa nunca cai).

## O que o mecanismo tem de garantir (os riscos)

- **Isolamento de falha**: um panic no plugin não mata o daemon
  (o core envolve o `call` num `catch_unwind`, igual ao `exec_tool`).
- **Compilação**: o build do plugin é separado do build do core
  (mais barato; a auto-update continua a tratar do core).
- **Versões/ABI**: o dylib é compilado contra o MESMO rustc do core
  (mesma toolchain; o core valida a versão do `rustc` antes de
  carregar). Um dylib de outra versão é recusado com erro claro.
- **Segurança**: o plugin só vê o `PluginEnv` (a superfície curta).
  Não há `unsafe` no contrato; o `libloading` é o único ponto
  `unsafe` (confiado, por ser código do próprio usuário).
- **Estado**: o `Db` é partilhado por referência (o `Mutex` já dá a
  thread-safety); o plugin nunca "possui" a conexão.

## A ordem de construção (o plano)

1. **O contrato** (`plugins.rs` + o trait + o `PluginEnv`) — no core.
   Compila e carrega um plugin **de brinquedo** (um "hello" que dá
   uma tool) para provar o mecanismo, sem tocar nas financas.
2. **O loader real** (descobrir + compilar + `libloading` + despachar
   + `plugin_reload`).
3. **A migração das financas** para `plugins/financas/` (o teste de
   verdade: as mesmas tools, o mesmo comportamento).
4. **A auto-melhoria dos plugins**: o Nous cria/edita um plugin e o
   `plugin_reload` o activa — o loop completo (igual ao
   `self_update`, mas mais barato porque não recompila o core).

Cada passo: build 0 warnings, clippy 0, testes, commit, deploy,
smoke ao vivo.

## Por que a auto-update fica no core (e não em plugin)

A auto-update é a capacidade que actualiza o core. Não pode depender
do mecanismo de plugins, que é o que ela própria actualiza. Por isso
fica no core — é a peça crítica. Os plugins (as financas, o resto)
ficam fora.
