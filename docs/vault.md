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
   no auto-unlock). O procedimento completo e a seccao seguinte.

## O procedimento completo (como deve ser)

### 1. Parar o daemon (o grafo tem escritor unico)

```powershell
Stop-Process -Name nous -Force
```

(E o que o deploy_dbg.py faz no "stop"; o Ollama 11434 nunca
se toca.)

### 2. Ativar o modo passphrase (uma vez, com o daemon parado)

O binario instalado vive em
`C:\Users\<user>\AppData\Local\Programs\nous\nous.exe`
(o comando `nous` funciona se o install dir estiver no PATH;
os exemplos usam o caminho completo).

```powershell
& "C:\Users\<user>\AppData\Local\Programs\nous\nous.exe" vault enable --passphrase "<A FRASE MESTRA>"
```

O que acontece: a frase deriva a chave (argon2id), TUDO no cofre
re-encrypta (rotacao) e o salt (publico) fica no grafo. O
proximo arranque do daemon abre BLOQUEADO.

### 3. Guardar a passphrase no env do utilizador (o auto-unlock)

```powershell
setx NOUS_VAULT_PASSPHRASE "<A FRASE MESTRA>"
```

- o `setx` escreve no registo (HKCU\Environment); o arranque do
  daemon herda o env do registo (o mesmo mecanismo do
  NOUS_COPILOT_TOKEN) — e por isso o auto-unlock funciona sem
  intervencao
- a frase MESTRA nunca vai para o config, para ficheiro ou para
  o chat: so no teu terminal e no registo do env

### 4. Arrancar o daemon

O arranque normal (o deploy ou o start da casa). O daemon ve o
env do registo, desbloqueia o cofre sozinho (sessao de 24h) e
grava no log:

```
cofre desbloqueado pelo env NOUS_VAULT_PASSPHRASE (sessao de 86400s)
```

### 5. Verificar

```powershell
# o estado (modo passphrase, desbloqueado pelo env)
& "...nous.exe" vault status

# via daemon (o token do api-token):
# GET /v1/vault -> {"modo": "passphrase", "bloqueado": false, ...}

# o que o cofre guarda (os ids, nunca os valores)
& "...nous.exe" vault list

# um valor, so no teu terminal
& "...nous.exe" vault get --id <id> --passphrase "<pp>"

# um teste ao vivo: pergunta algo com um segredo ("a password e
# X") e ve `vault list` ganhar o id novo sem pedires nada
```

### O unlock manual (sem o env)

Sem o env definido (ou antes de o definir), o daemon arranca
bloqueado e os MCP/notify morrem com erro limpo ate ao:

```powershell
& "...nous.exe" vault unlock --passphrase "<pp>"   # sessao de 30 min
```

### Rotacao (trocar a frase mestra)

```powershell
# com o daemon a correr (a casa re-encrypta: escritor unico)
& "...nous.exe" vault rotate --passphrase "<pp-nova>"
# e atualiza o env:
setx NOUS_VAULT_PASSPHRASE "<pp-nova>"
```

A rotacao re-encrypta TUDO (os tokens, os segredos, a entrada de
integridade) e grava um salt novo no grafo. O daemon faz a
rotacao pelo endpoint `/v1/vault/rotate` quando esta a correr.

### O aviso serio

PERDER a passphrase mestra = PERDER os valores (a rotacao
re-encrypta; sem a chave antiga nao ha recuperacao). A frase
vive so no teu terminal e no env do registo — guarda-a tambem
FORA da maquina (o gestor de passwords, o papel no cofre fisico).
O auto-vault continua a funcionar no modo aleatorio (a chave em
`data/secret.key`) — o modo passphrase e o upgrade quando o disco
da maquina tambem e uma ameaca.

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

```powershell
& "...nous.exe" vault list                   # os ids (nunca os valores)
& "...nous.exe" vault get --id <id> --passphrase "<pp>"
```

E as tools internas que PRECISAM de um segredo (os tokens dos
MCP, os canais de notify) buscam-no ao cofre dentro do processo
— nunca pelo contexto do LLM.

## Limites honestos

- PEM multi-linha (`-----BEGIN PRIVATE KEY-----`) nao e capturado
  pelo detetor v1 (o bloco e multi-linha; os padrões sao
  linha-a-linha). Se um PEM aparecer no chat, o utilizador
  pede-me no chat e eu guardo-te no cofre (pendente: o detetor
  de blocos v1)
- um valor NAO detetado (a palavra de contexto ausente e sem
  prefixo) passa sem cofre; o sono continua a apanhar os
  segredos que o LLM classifica (a rede de seguranca atrasada)
- a `data/secret.key` (modo aleatorio) fica em texto claro no
  disco: quem tiver a sessao do user le o cofre. O modo
  passphrase e a resposta quando isso importa
