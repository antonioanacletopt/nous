# Subagentes configuráveis + o painel de terminais (5.54)

> **Estado (5.54):** FEITO. (a) Os dois subagentes fixos (explore,
> general) continuam no core; o user (ou o próprio Nous, via as tools)
> define MAIS em `data/subagents/<nome>.toml`. O painel web lista-os
> (`/subagents`); a tool `subagent_reload` recarrega-os sem restart.
> (b) O painel de **terminais** é READ-ONLY: o user vê os processos em
> curso (o comando, o output em directo, o estado, a duração) via
> `/terminais` — como o OpenCode mostra nos "Terminais". Não mata nem
> interage (mais simples e mais seguro: um bug no painel não mata
> processos)

## O princípio

O mesmo dos plugins: a capacidade vive fora do core, em ficheiro. O
core orquestra; os subagentes configuráveis são capacidades que o
user (ou o Nous) cria/edita sem recompilar o núcleo. Os dois fixos
(explore, general) ficam no core porque são o mecanismo — o resto é
configuração.

## Os dois fixos (core)

- **explore**: read-only (file_read, file_search, file_glob,
  web_fetch). Rápido; para mapear/pesquisar sem poluir a conversa
  principal
- **general**: as tools de código (read, write, edit, run [comandos
  permitidos], web, memory). Para executar um sub-tarefa autónoma

Os dois usam o router de modelos (TASK_SUB_EXPLORE / TASK_SUB_GENERAL)
para escolher o modelo dinamicamente (o user's principle: o modelo é
dinâmico, nunca uma tabela fixa).

## Os configuráveis (data/subagents/*.toml)

Cada ficheiro `.toml` é um subagente. O nome do ficheiro é o nome do
subagente (o `type` da tool `task`):

```toml
name = "websearch"
description = "search the web and return a concise summary with sources"
# model = "qwen-3.8-27b"   # opcional (o router escolhe se ausente)
tools = ["web_fetch", "file_read", "file_search"]
system = "You ARE a web-search sub-agent: ..."
max_rounds = 6
```

- `name`: o nome (por omissão, o nome do ficheiro)
- `description`: o que faz (o model lê para escolher; o painel mostra)
- `tools`: as tools builtin que pode usar (nomes da lista do core)
- `system`: o system prompt (autónomo: o subagente não vê a conversa
  principal)
- `max_rounds`: o tecto de rodadas (por omissão 8)
- `model`: opcional, um id de modelo conhecido (o router escolhe se
  ausente; um id inventado é rejeitado)

**Regras (fail-soft, como os plugins):**
- um ficheiro corrompido é saltado (logado; a casa nunca cai)
- um nome que sombreia um fixo (explore/general) é recusado
- uma lista `tools` vazia ou um `system` vazio = recusado
- o subagente usa o task do router (TASK_SUB_GENERAL por omissão)

## O painel (web)

O comando `/subagents` (ou `/subagentes`) na web lista-os:
`[fixo]` = core, `[user]` = data/subagents/. Mostra o nome, a
descrição, o nº de tools, as rodadas, e o modelo (se definido).

## As tools

- **task** (existente): o `type` é agora o nome do subagente. Um
  nome inválido devolve o erro com a lista dos válidos (o model vê o
  que pode escolher)
- **subagent_reload** (nova): recarrega os configuráveis de
  `data/subagents/`. Os fixos são sempre re-addidos. Chamar depois de
  criar/editar um `.toml` para o próximo `task` os ver

## O fluxo de vida

1. O user (ou o Nous, com as tools de ficheiros) escreve o
   `data/subagents/<nome>.toml`
2. Chama `subagent_reload` (ou o daemon arranca e descobre)
3. O `task` com `type=<nome>` resolve no registry (fixos +
   configuráveis) e corre o subagente com as suas tools/system/rodadas
4. Se o `.toml` falha: é saltado (fail-soft); o `task` com esse nome
   devolve o erro com a lista dos válidos

## Zero dead code

As funções antigas baseadas no `SubTipo` (sub_type_validate,
sub_toolset, sub_system, SUB_EXPLORE_ROUNDS, SUB_GENERAL_ROUNDS, o
enum SubTipo, sub_type_tag) foram removidas do core: o dispatch usa
agora o `SubagentDef` do registry (os fixos têm o mesmo conteúdo que
as funções antigas; os configuráveis têm o seu próprio, do `.toml`)

## O painel de terminais (read-only)

O comando `/terminais` (ou `/terminal`) na web mostra o que está a
correr — os processos de fundo (o `run` em background): o comando, o
output em directo (as últimas 12 linhas), o estado (a-correu /
terminado / matado / perdido), o código de saída, e a duração. O
endpoint `/v1/terminais` devolve o snapshot (o método `ProcReg::list`,
read-only).

**READ-ONLY:** o painel VÊ, não mata nem interage. O `process_kill`
continua a ser a tool (o user pede ao Nous, ou o `run` com kill) — o
painel é só a janela. A decisão (5.54): mais simples e mais seguro
(um bug no painel não mata processos). Os processos em curso aparecem
primeiro, depois os recentes, por id.
