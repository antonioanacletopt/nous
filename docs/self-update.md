# Auto-melhoria (a tool `self_update`)

O utilizador pediu: "não quero ter que continuar a usar o opencode
para melhorar o nous, quero só ter que usar o nous". A tool
`self_update` fecha esse loop: o Nous recompila-se a si próprio a
partir da fonte, faz o deploy, e — se o novo daemon não arrancar —
volta ao backup automaticamente. A casa nunca fica morta.

## O que a tool faz

1. **Build** — `cargo build --release` na fonte configurada. A
   autorização é a MESMA da tool `run` (shell): um `cargo` fora da
   allowlist pede ao utilizador (s / sessao / projeto / sempre).
   Sem canal interactivo = a tool recusa (a auto-update nunca é
   silenciosa).
2. **Backup** — copia o binario a correr para
   `data/nous.exe.backup` ANTES de escrever o novo. O backup é a
   fonte do rollback.
3. **Deploy** — escreve o novo binario por cima do que está em uso
   (o Windows permite; o processo antigo guarda a imagem em
   memória).
4. **Relaunch** — arranca um novo daemon (detached, da pasta de
   instalação — o padrão provado do deploy script; o CWD tem de ser
   a pasta de instalação, não a árvore da fonte, ou o config de dev
   ganha e os MCP desaparecem).
5. **Probe** — pergunta `/health` até à janela. Se responder, a
   auto-update terminou bem.
6. **Rollback** — se o `/health` nunca responder, copia o backup de
   volta e relança o daemon. O daemon antigo volta a correr.

## Onde está configurado

Só no `config.toml`, secção `[self_update]`. O caminho da fonte é o
único lugar onde ele pode viver (nunca no código):

```toml
[self_update]
src = "C:\caminho\para\nous"   # a pasta com o Cargo.toml
```

Sem esta secção (ou `src` vazio) a tool não está configurada e dá um
erro limpo que diz como a activar. Um `port` opcional sobrepõe a
porta de `/health` (por omissão usa a porta do `[api]`).

## Limites honestos

A tool **reconstrói a fonte actual**. Não inventa código. Se o
utilizador quer uma capacidade nova, ele (ou o Nous, com as tools de
ficheiros) edita a fonte ANTES, e depois a tool recompila + faz o
deploy. Ou seja: a auto-update entrega o código; não o cria.

## Por que fica no core (e não em plugin)

A auto-update é a capacidade que actualiza o core. Não pode depender
do mecanismo de plugins, que é o que ela própria actualiza. Por isso
fica no core — é a peça crítica que mantém o core a actualizar-se.
As outras extensões novas vivem fora (plugins), por princípio.

## Testes

`cargo test` cobre a definição da tool (a lista de tools tem 40,
incluindo `self_update`). O caminho real (build + deploy +
rollback) é verificado ao vivo após o deploy.
