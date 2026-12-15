# O cofre (os segredos da casa)

Todo o segredo da casa vive AQUI: os tokens dos MCP, o token do
tunnel, os tokens dos canais de notify, os segredos que o
utilizador ensina no chat. Encriptado em repouso (AES-256-GCM),
nunca no LLM, nunca no RAW, nunca no log.

## Onde vive

- `data/secrets.enc`: os valores (linhas JSON com os blobs
  encriptados: base64(nonce 12 || ciphertext))
- `data/secret.key`: a chave do modo fabrico (aleatoria, criada
  no primeiro uso)
- o salt do modo passphrase: no grafo (a claim `vault-salt`;
  publico por desenho — so a passphrase e secreta)

## Os dois modos

1. **Aleatorio** (o modo fabrico): a chave vive em
   `data/secret.key`. Sempre aberto. A mesma classe de risco dos
   ficheiros de tokens de antes — mas os valores ja nao aparecem
   em texto claro espalhados (um sitio so para auditar).

2. **Passphrase** (o modo seguro): a chave = argon2id(passphrase,
   salt). O arranque fica **BLOQUEADO** (fail-closed) e o daemon
   so funciona com a sessao aberta (30 min no unlock manual, 24h
   no auto-unlock).

### Ativar o modo passphrase

```bash
nous vault stop            # ou para o daemon (o grafo tem escritor unico)
nous vault enable --passphrase <pp>
nous vault start           # ou deixa o supervisor arranjar
```

Atencao: com a passphrase ativa, PERDER a passphrase = perder os
valores (a rotacao re-encrypta tudo; sem a chave antiga nao ha
recuperacao). Guarda-a fora da maquina.

### O auto-unlock do daemon (5.50)

O daemon tenta desbloquear sozinho no arranque:

```bash
setx NOUS_VAULT_PASSPHRASE "<pp>"   # o env do utilizador (persistente)
```

- com o env: o daemon desbloqueia no arranque (sessao de 24h) e
  os MCP/tunnel/notify funcionam sem intervencao
- sem o env: o cofre fica bloqueado (fail-closed); os MCP e o
  notify morrem com erro limpo ate ao `nous vault unlock
  --passphrase <pp>` (sessao de 30 min) ou ate definires o env
- passphrase errada no env: o mesmo (o log diz a causa)

## As operacoes

```bash
nous vault status                          # o modo + a sessao
nous vault unlock --passphrase <pp>        # sessao de 30 min
nous vault rotate --passphrase <pp-nova>   # re-encrypta tudo (novo salt)
```

A rotacao re-encrypta TUDO (os tokens, os segredos do user, a
entrada de integridade) e grava um salt novo no grafo. O daemon
(unico escritor do cofre) faz a rotacao pelo endpoint
`/v1/vault/rotate` quando esta a correr.

## A regra automatica (5.50)

O utilizador nao pede: **todo o segredo que atravessa a casa
entra no cofre sozinho**. O detetor e deterministico (zero LLM,
zero atraso) e corre nas fronteiras do texto:

- a pergunta do utilizador (antes do LLM e antes do RAW)
- as respostas de tools (o resultado do ficheiro, do comando, do
  MCP)
- o transito da compactacao e do sono

Os padres (o que conta como segredo):

1. prefixos conhecidos: `ghp_`, `gho_`, `ghs_`, `github_pat_`,
   `sk-`, `sk-ant-`, `sk-proj-`, `AKIA`, `xoxb-`, `xoxp-`,
   `xoxa-`, `AIza`, `gsk_`, `hf_`, JWT (`eyJ...`)
2. uma palavra de contexto na mesma linha (password, passwd,
   passphrase, senha, api_key, apikey, api-key, token, secret,
   segredo, client_secret, access_token, refresh_token,
   private_key, chave, bearer) seguida de um valor com 16+ chars
   e pelo menos duas classes de caracteres
3. NO falsos positivos: datas (2026-12-15), matriculas
   (12-AB-34), urls, emails e numeros de telefone nunca passam
   (o filtro: sem espacos, duas classes de caracteres, sem
   `/@#`, nao e data ISO)

O que acontece: o valor entra no cofre (id deterministico:
`secret:` + o prefixo do sha256 do valor — o mesmo valor = o
mesmo id, sem duplicados) e o texto segue com o marcador
`[[SEGREDO:secret:...]]` para o LLM e para o RAW. O utilizador
ve o seu texto normal no TUI/web; o valor nunca sai da casa.

## Como recuperar um valor

O modelo NUNCA ve o valor (regra da casa, nivel 1). Quem ve:

```bash
nous vault list        # os ids (nunca os valores)
nous vault get <id>    # o valor, no terminal do utilizador
```

E as tools internas que PRECISAM de um segredo (os tokens dos
MCP, os canais de notify) buscam-no ao cofre dentro do processo
— nunca pelo contexto do LLM.

## Limites honestos

- PEM multi-linha (`-----BEGIN PRIVATE KEY-----`) nao e capturado
  pelo detetor v1 (o bloco e multi-linha; os padrões sao
  linha-a-linha). Se um PEM aparecer no chat, o utilizador
  guarda-o com `nous vault set <id>` (pendente: o detetor de
  blocos)
- um valor NAO detetado (a palavra de contexto ausente e sem
  prefixo) passa sem cofre; o sono continua a apanhar os
  segredos que o LLM classifica (a rede de seguranca atrasada)
- a `data/secret.key` (modo aleatorio) fica em texto claro no
  disco: quem tiver a sessao do user le o cofre. O modo
  passphrase e a resposta quando isso importa
