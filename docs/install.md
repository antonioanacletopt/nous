# Distribuir o Nous (install em Windows + Linux)

O Nous compila e corre em **Windows e Linux** (o mesmo código, o
mesmo install). Este é o guia para dar o Nous a alguém: o colega
clone o repo (ou recebe o binário), roda o install, e a casa fica a
funcionar — com a data dir criada, os templates de base, o grafo com
o mínimo de conhecimento genérico, e o arranque automático no logon.

## O que o `nous install` faz (cross-platform)

O install é **per-user** (sem administradores). Copia tudo para a
home do user da plataforma:

| Coisa | Windows | Linux |
|-------|---------|-------|
| O binário | `%LOCALAPPDATA%\Programs\nous\nous.exe` | `~/.local/bin/nous` |
| O config | `%LOCALAPPDATA%\Nous\config.toml` | `~/.config/nous/config.toml` |
| A data dir | `%LOCALAPPDATA%\Nous\data` | `~/.local/share/nous/data` |
| O arranque automático | `.bat` na Startup | systemd USER service |
| O PATH | `pwsh` actualiza o Path do user | `~/.local/bin` já está no PATH |

Passos do install (a ordem):
1. Copiar o binário para o dir de instalação
2. Criar o config default (só se não existir: o do user nunca é
   sobrescrito)
3. Criar a data dir (Windows: junction para a fonte; o resto: cópia
   se já houver dados, senão vazia — o daemon cria-a no 1o arranque)
4. Actualizar o PATH (Windows) / imprimir o dir (Linux)
5. Criar o arranque automático no logon
6. Arrancar o daemon agora (se a casa ainda não está habitada)

No **primeiro arranque**, o daemon:
- cria a data dir (se ainda não existe)
- escreve os templates de base (`data/templates/` — já vêm embutidos
  no binário, `include_str!`; só os ficheiros em falta são escritos)
- **semeia o grafo com 4 claims genéricas de base** (o como-a-casa-
  funciona; nada pessoal; idempotente — o restart nunca re-semeia).
  O colega tem um grafo com o mínimo para o modelo ser útil, sem
  nenhuma informação tua
- abre o API em `127.0.0.1:8642`

## O teu GitHub não tem os teus dados

O repo tem **só código** (`src`, `plugins`, `docs`, `templates`,
`.github`). O `data/` (o grafo `nous.db`/`nous.rl`, os `secrets.enc`,
o `api-token`, o `eb.json`, os logs, os tokens do banco) está no
`.gitignore` (`/data`) e **não está no git** (verificado: `git
ls-files data/` = 0). O colega que clona o repo recebe o código,
nunca os teus dados.

## O Cloudflare (a porta do telemóvel)

O daemon **gera o cloudflared** (o tunnel): arranque, vigia, re-arranca
o child, self-healing. Mas a **conta Cloudflare** é do colega (o login
e o domínio são dele) — um install não cria uma conta por ele. O que o
colega faz (uma vez):

1. Criar uma conta Cloudflare (gratuita) + um domínio
2. Instalar o `cloudflared` (o binary) e pô-lo no dir que o config
   aponta (`[tunnel] binary`)
3. `cloudflared tunnel login` + `cloudflared tunnel create <nome>`
4. No dashboard: adicionar o hostname público (`<sub>.<dominio>`) →
   `http://127.0.0.1:8642`
5. Guardar o token no data dir e apontar `[tunnel] token_file`

Sem token = sem tunnel (fail-soft: o daemon corre bem sem ele, só o
telemóvel não chega à casa de fora). Os detalhes e o comportamento
medido: [tunnel.md](tunnel.md).

## O que o colega tem de configurar no config

O `config.example.toml` (copiado para o `config.toml` no install) tem
os defaults. O colega ajusta:
- `[api]` a porta (default 8642)
- `[llm]` / `[[provider]]` os modelos (o Ollama local ou os providers
  com as chaves)
- `[tunnel]` o Cloudflare (se quiser a porta do telemóvel)
- `[self_update]` o src (o dir da fonte, para a auto-melhoria)
- `[financas]` / o banco (se quiser as financas)

## O ciclo de vida (a auto-melhoria)

Depois do install, o colega pode:
- **falar com o Nous** (a TUI, o web, ou o API `/v1/ask`)
- **pedir para o Nous melhorar-se**: o Nous edita a fonte (as tools de
  ficheiro), chama `self_update` (rebuild + deploy + rollback
  automático), e a casa nunca fica morta
- **ver os plugins**: as métricas no painel, e o aviso autónomo se um
  plugin tem muitos erros (o loop de auto-melhoria: criar, medir,
  melhorar)

A auto-update fica no core (é a peça que actualiza o core). O resto
dos domínios (financas, readers) vive em plugins. Ver
[plugins.md](plugins.md) e [self-update.md](self-update.md).
