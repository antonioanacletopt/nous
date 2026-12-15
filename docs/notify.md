# Canal de notify (Telegram, WhatsApp, email)

O canal leva as mensagens importantes ao utilizador e aos contactos
que ele pedir. Esta todo o config em `config.toml`, secção `[notify]`
(docs/notify.md = este ficheiro). O canal e fail-soft: uma falha de
envio nunca trava o daemon — a mensagem fica sempre no log
(`data/daemon.log`) e no painel.

## O que o canal leva

- o relatorio semanal de modelos (a cada 7 dias; ver abaixo)
- os avisos do auto-melhoramento (tuning)
- o que o utilizador pedir no chat: "envia X para Y" (a tool
  `notify` com o argumento `para`; ver targets abaixo)

## As opcoes do [notify]

```toml
[notify]
url = ""          # o canal por omissao: o endpoint do webhook
header_name = ""  # cabecalho de autorizacao (ex.: Authorization)
header_value = "" # o valor do cabecalho (ex.: Bearer <token>)
payload = ""      # o corpo do pedido (o formato do canal)
email_to = ""     # o destinatario do email do relatorio semanal
email_server = "" # o MCP que envia o email (vazio = gmail)
email_tool = ""   # a tool do MCP (vazia = send_message)

[[notify.target]]
name = "antonio_telegram"
url = "..."
payload = "..."
header_name = ""
header_value = ""
```

- `url` vazio = sem canal (so o log + o painel). `email_to` vazio =
  sem email. Falta alguma secção = sem essa via; nada rebenta.
- `payload` e o TEMPLATE do corpo. Os marcadores: `{mensagem}`
  (o texto, escapado em JSON), `{kind}` (a categoria: tuning,
  weekly_report, mensagem, ...), `{ts}` (o unix ts, numero cru).
  Vazio = o JSON por omissao `{"ts":...,"kind":...,"mensagem":...}`.
  O escapamento e automatico: uma mensagem com aspas ou linhas
  novas continua a dar JSON valido.

## Telegram (passo a passo)

1. Criar o bot: falar com o @BotFather no Telegram, comando
   `/newbot`, escolher nome e username. O BotFather devolve o
   TOKEN (formato `123456:ABC-DEF...`).
2. Descobrir o chat_id: falar com o bot (mandar qualquer
   mensagem) e abrir
   `https://api.telegram.org/bot<TOKEN>/getUpdates` — o campo
   `result[0].message.chat.id`.
3. Config no `config.toml`:

```toml
[notify]
url = "https://api.telegram.org/bot<TOKEN>/sendMessage"
payload = '{"chat_id": <CHAT_ID>, "text": "{mensagem}"}'
```

4. Reiniciar o daemon. Teste: pedir no chat "envia teste para o
   telegram" (com o target criado; ver abaixo) ou esperar por um
   aviso do sistema.

Nota: o Telegram recusa o JSON por omissao (quer `chat_id` +
`text`), por isso o `payload` e obrigatorio aqui.

## WhatsApp

Opcao simples (CallMeBot, mensagens para o PROPRIO numero):

1. Mandar ao +34 690 xx xx xx (o numero do CallMeBot, ver
   callmebot.com) a frase que o site indica para ativar a API no
   seu numero. Ele devolve uma APIKEY.
2. Config:

```toml
[[notify.target]]
name = "antonio_whatsapp"
url = "https://api.callmebot.com/whatsapp.php?phone=<NUMERO>&text={mensagem}&apikey=<KEY>"
```

Opcao completa (Meta Cloud API, pode enviar a outros contactos,
precisa de uma app na Meta Developer Platform):

```toml
[[notify.target]]
name = "negocio_whatsapp"
url = "https://graph.facebook.com/v21.0/<PHONE_ID>/messages"
header_name = "Authorization"
header_value = "Bearer <TOKEN>"
payload = '{"messaging_product":"whatsapp","to":"<NUMERO>","type":"text","text":{"body":"{mensagem}"}}'
```

## Email (o MCP gmail)

O gmail MCP ja esta no config (`[[mcp.server]] name = "gmail"`),
com o token OAuth em `tokens/gmail.txt` (renova-se sozinho). Para
o relatorio semanal chegar por email:

```toml
[notify]
email_to = "antonio.anacleto@gmail.com"
```

O daemon chama a tool `send_message` do gmail (subject
"Nous - relatorio semanal de modelos (AAAA-MM-DD)", corpo = o
relatorio). Com outro provider de email (outro MCP), acertar
`email_server` e `email_tool`. Enviar emails no chat continua a
funcionar: o modelo chama o gmail directamente quando o utilizador
pede ("manda por email para ...").

## Os targets nomeados (enviar a contactos)

`[[notify.target]]` = um canal com nome. O utilizador pede no
chat: "envia este resumo para o antonio_telegram" e a tool
`notify` envia por esse canal (o modelo ve os nomes disponiveis
no erro de um nome errado; nunca ve os URLs, que levam tokens).
Regras:

- o nome e comparado sem respeitar maiusculas; um pedaco unico do
  nome tambem serve ("telegram" acha "antonio_telegram")
- com `para` definido a mensagem NAO passa no painel (envio
  deliberado a um contacto, nao alerta da casa)
- sem `para` a tool fica como sempre: alerta no painel (a pagina
  no browser se o TUI estiver fechado)

Cada target tem o seu proprio `payload` (ex.: o Telegram quer
`chat_id` + `text`; o CallMeBot leva o texto no proprio URL).

### A quem se pode enviar (os contactos)

O modelo NAO tem lista dos teus contactos: so conhece o que esta
no config (os targets) ou o que ensinaste no chat (as claims do
grafo). Duas formas de chegar a um contacto:

1. target fixo: um `[[notify.target]]` por contacto (ex.: um
   Telegram com o chat_id fixo no payload). Sem enderecos
   dinamicos — a conta e sempre essa.

2. destino on demand (5.48): o payload do target leva o marcador
   `{destino}` e o pedido da tool leva `destino` — o endereco vai
   no pedido ("envia isto para o +351912345678 por whatsapp") ou
   vem dos contactos ensinados no chat ("o fulano tem whatsapp
   +351912345678" — fica como claim; a proxima vez o modelo
   busca-o ao grafo). Exemplo:

```toml
[[notify.target]]
name = "whatsapp_meta"
url = "https://graph.facebook.com/v21.0/<PHONE_ID>/messages"
header_name = "Authorization"
header_value = "Bearer <TOKEN>"
payload = '{"messaging_product":"whatsapp","to":"{destino}","type":"text","text":{"body":"{mensagem}"}}'
```

Sem `destino` num canal `{destino}` a tool recusa (erro limpo: o
modelo pede o endereco ou busca-o). Cada envio fica no log
(daemon.log), com a mensagem e o canal.

## O cofre (os tokens nunca em texto claro)

5.48: os tokens viveram SEMPRE no cofre (`data/secrets.enc`,
AES-256-GCM; a chave em `data/secret.key` — o modo fabrico). No
primeiro arranque da 5.48 a casa migrou sozinha: os ficheiros
`tokens/*.txt` (o access token dos MCP, o refresh token do google
e o client secret) e o token do tunnel foram importados para o
cofre e APAGADOS do disco. Desde ai:

- os transports MCP leem o cofre primeiro (o id e o caminho do
  config: `mcp:<caminho>`; os ficheiros partilhados — o refresh
  do google — sao UMA entrada, a rotacao nao parte copias)
- a rotacao do refresh token escreve no cofre, nunca em ficheiro
  (o plaintext nao volta)
- o cloudflared arranca com `TUNNEL_TOKEN` no env do processo
  (nunca na linha de comandos, nao cria ficheiro)
- em modo passphrase (a `nous vault unlock`), tudo fica fechado
  ate ao unlock (fail-closed): os MCP morrem com erro limpo ate
  la

## O relatorio semanal

A cada 7 dias (o ts vive em `data/weekly_report_ts`: um restart
nao reenvia na mesma semana) o daemon constroi o resumo das
metricas dos modelos e envia pelo canal (url) e por email
(email_to). O conteudo, por tarefa (simple, complex, tools,
vision, review, plan, judge, sub_explore, sub_general), cada
modelo com dados, do melhor score para o pior:

- `score`: o cinza combinado (0..1) — o que o router usa para
  escolher
- `auto`: o grau automatico (0.0 = falhou, 0.3 = varios nudges,
  0.7 = um nudge, 1.0 = limpo)
- `user`: o grau do utilizador (a reacao em grau; `-` = sem
  reaccoes)
- `lat`: a latencia relativa (1x = a mediana da casa)
- as calls, as falhas, os nudges e o tier de custo (0 = gratis)

## Onde ver o resultado

- `data/daemon.log`: as linhas `notify (...)` (enviado ou o erro)
- o painel: os alertas continuam a levar tudo ao utilizador
- o email: o relatorio semanal, a cada 7 dias
