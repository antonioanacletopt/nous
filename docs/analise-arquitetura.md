# Nous: analise de arquitetura

Estado: analise estatica do codigo e da documentacao, com testes locais.
Nao e uma certificacao de seguranca nem uma verificacao completa dos
servicos externos. Os ficheiros locais e a base podem conter dados
privados; este documento nao os reproduz.

## Resumo executivo

O Nous ja possui memoria em grafo, pesquisa de conhecimento, ferramentas,
MCP, interface web e TUI, sincronizacao bancaria e um router de modelos.
A arquitetura pretendida, com providers multiplos e relatorios cuja
logica pode ser completamente alterada por instrucoes, ainda nao esta
concluida. O template existente e editavel, mas grande parte do conteudo,
do calculo e da selecao do relatorio financeiro reside no Rust.

O repositorio contem alteracoes financeiras anteriores nao terminadas;
nao devem ser confundidas com o binario instalado. O ficheiro
`architecture-review.md` regista os riscos concretos desse trabalho.

## Arquitetura atual

```mermaid
flowchart TD
  U[Utilizador] --> T[TUI ou CLI]
  U --> W[Browser web]
  W --> CF[Tunel Cloudflare]
  CF --> API[Daemon HTTP local]
  T --> API
  API --> ORCH[Orquestracao e politicas]
  ORCH --> RET[Pesquisa e recuperacao]
  RET --> GRAPH[(Grafo Relate)]
  RET --> EMB[Embeddings locais]
  ORCH --> LOCAL[LLM local Ollama]
  ORCH --> UP[Um upstream configurado]
  UP --> ROUTER[Selecao entre modelos desse upstream]
  ORCH --> TOOLS[Ferramentas internas e MCP]
  TOOLS --> MCP[Servidores MCP externos]
  TOOLS --> FIN[Financas e importadores]
  FIN --> DB[(SQLite nous.db)]
  FIN --> BANK[Enable Banking]
  ORCH --> RAW[(RAW e historico)]
  RAW --> SLEEP[Consolidacao sleep]
  SLEEP --> GRAPH
  API --> CANVAS[Canvas e iframe do relatorio]
  CANVAS --> DB
```

O Copilot do OpenCode e um provider do OpenCode, nao um provider
automaticamente configurado no Nous. O catalogo de MCP contem um
servidor GitHub, que tambem nao e uma integracao de modelos Copilot.

## Fluxos e componentes

| Area | Ficheiros | Observacao |
| --- | --- | --- |
| Entrada e instalacao | `main.rs`, `config.rs` | CLI, configuracao e ciclo de vida |
| Orquestracao | `daemon.rs`, `intent.rs`, `actionpol.rs` | HTTP, chat, ferramentas e politicas |
| Memoria | `graph.rs`, `raw.rs`, `sleep.rs` | Claims, proveniencia e consolidacao |
| Pesquisa | `retrieval.rs`, `embed.rs`, `graph_edges.rs` | Lexical, embeddings e relacoes |
| Modelos | `llm.rs`, `modelrouter.rs`, `telemetry.rs` | Local, upstream e metricas parciais |
| Interfaces | `tui.rs`, HTML em `daemon.rs` | TUI e web mobile |
| Ferramentas | `tools.rs`, `fstools.rs`, `mcp.rs` | Builtins, ficheiros e MCP |
| Financas | `fin.rs`, `stmt.rs`, `eb.rs`, `db.rs` | Extratos, banco, calculos e SQLite |
| Protecao | `gates.rs`, `guardrails.rs`, `secrets.rs` | Limites, circuit breaker e cofre |
| Avaliacao | `evals.rs`, `feedback.rs`, `metrics.rs` | Avaliacao e feedback |

## Base de dados relacional

O esquema abaixo corresponde as migracoes em `src/db.rs`, incluindo
`page_template` da versao 6. Os valores monetarios sao inteiros em
centimos; os saldos dependem da qualidade e cobertura dos extratos.

```mermaid
erDiagram
  fin_account ||--o{ fin_transaction : contains
  fin_category o|--o{ fin_transaction : classifies
  fin_account o|--o{ fin_rule : scopes
  fin_category ||--o{ fin_rule : targets
  fin_category ||--o{ fin_budget : budgets
  fin_category ||--o{ fin_recorrente : plans
  fin_credit ||--o{ fin_credit_stmt : snapshots
  fin_account {
    text id PK
    text nome
    text tipo
    text iban
  }
  fin_transaction {
    integer id PK
    text conta FK
    text data
    text descricao
    integer montante
    integer saldo
    text categoria FK
    text origem
  }
  fin_category {
    text id PK
    text nome UK
    text tipo
  }
  fin_rule {
    integer id PK
    text padrao
    text categoria FK
    text conta FK
  }
  fin_budget {
    text mes PK
    text categoria PK
    integer valor
  }
  fin_recorrente {
    text id PK
    text nome
    text categoria FK
    integer valor
    text desde
    text ate
    text nota
  }
  fin_credit {
    text id PK
    text instituicao
    text contrato
    text produto
    integer saldo
    integer prestacao
    text taxa
    text vencimento
    text fim_contrato
  }
  fin_credit_stmt {
    integer id PK
    text credit FK
    text data
    integer saldo
    integer pago
    integer amortizado
  }
  page_template {
    text tipo PK
    text titulo
    text html
    integer versao
    text actualizado
  }
  meta {
    text key PK
    text value
  }
```

As chaves estrangeiras sao ativadas apos as migracoes. O campo de
saldo do movimento nao garante, por si so, uma sequencia completa de
extratos. A restricao de unicidade dos movimentos evita reimportacoes,
mas pode igualmente agrupar movimentos distintos com os mesmos campos;
convem preservar identificadores originais quando disponiveis.

## Memoria em grafo

```mermaid
flowchart LR
  S[Source: origem e fiabilidade] -->|fonte| C[Claim: texto, estado, score, dominio, sensibilidade]
  C -->|SUPPORTS ou CONTRADICTS| D[Outro claim]
  C -->|SUPERSEDES ou RELATED_TO| E[Claim historico ou relacionado]
  F[Feedback] -->|referencia pedido| Q[Pedido]
  Q -->|RAW e sleep| C
```

O grafo e separado do SQLite. O desenho representa conceitos e
relacoes, nao uma promessa de que cada seta e uma chave relacional.
O estado e a proveniencia ajudam a manter contradicoes e historico;
limiares e regras de recuperacao estao atualmente no codigo.

## Relatorios: resposta direta (atualizado na 5.38)

Sim, demonstrado em producao. Uma pagina e uma pasta de ficheiros
(`data/templates/<tipo>/`: o template Jinja, as fontes de dados em
toml e as instrucoes em md), ver `docs/page-builder.md`. O Rust ja
nao tem HTML nem logica de nenhum relatorio: so o motor generico, os
filtros de apresentacao e as fontes de dados (com o dinheiro sempre
calculado em centimos pela camada de dados).

Teste real pelo chat (2026-12-13): "Cria uma pagina nova chamada
teste_contas: uma tabela com o nome e o tipo de cada conta (fonte
sql)". O Nous leu o formato e o esquema da base, escreveu o toml e o
html (validados antes de gravar), mostrou a pagina no canvas e
descreveu corretamente as tres contas. Sem codigo e sem reinicio.

O que o teste revelou e ficou corrigido: o modelo dizia que tinha
criado a pagina sem chamar nenhuma ferramenta (agora a escrita e
obrigatoria e o pedido nunca vai para a cache); o toml aceitava
campos errados; o template era aceite com fontes partidas; o modelo
adivinhava nomes de colunas; e descrevia a pagina sem a ver.

Limites atuais: as fontes nomeadas sao as financeiras; dados novos de
outros dominios entram por SQL de leitura sobre a base, ou por uma
fonte nomeada nova (codigo). Uma alteracao muito grande feita pelo
modelo deve ser revista por ti, como qualquer alteracao.

## Copilot e selecao de modelos (atualizado na 5.37)

Implementado: os providers sao config (`[[provider]]`), ver
`docs/providers.md`. Em producao estao o Siemens (o default), o
Ollama local e o GitHub Copilot, este pelo SDK oficial em Rust, com o
runtime num processo filho, sem ferramentas e com todas as permissoes
negadas. Cada chamada passa por uma unica porta (`Upstream`), com um
circuit breaker por provider e o consumo mensal por provider. A quota
real do plano Copilot (percentagem restante e data de renovacao) e lida
de cada resposta e um plano esgotado deixa de ser escolhido ate a
renovacao. O painel de revisao usa `copilot/auto` e o Siemens em
paralelo (medido: 9 a 14 segundos).

Ainda por fazer:

1. Ferramentas e imagens no adaptador Copilot (hoje recusadas com erro
   claro; o fallback responde). Sem isso, o chat com ferramentas
   continua no modelo `tools` do Siemens.
2. A conta: a conta GitHub autenticada nesta maquina (via `gh`) tem o
   plano gratuito (200 pedidos de chat por mes, 0 premium) e so o
   `auto` responde; os modelos explicitos dizem "not available". A
   conta da licenca tem de ser autenticada pelo utilizador.
3. Encaminhamento por tarefa alem das listas atuais (`tools`, `fast`,
   `vision`, `review`) e um agendador com limites para tarefas em
   paralelo entre providers.
4. Politica explicita sobre que dados (por exemplo, bancarios) podem
   ir para cada provider externo.

Referencias: [SDK e autenticacao](https://docs.github.com/en/copilot/how-tos/copilot-sdk/auth/authenticate),
[SDK Rust](https://github.com/microsoft/copilot-sdk/tree/main/rust),
[precos Copilot](https://docs.github.com/en/copilot/reference/copilot-billing/models-and-pricing).

## Pontos fortes

- Separacao conceptual entre historico, grafo, dados financeiros e cofre.
- Importadores e calculos com cobertura de testes e centimos inteiros.
- Suporte MCP com transportes stdio e HTTP, e falhas isoladas.
- Politicas, limites de ferramentas, cancelamento e circuit breakers.
- Interface movel, TUI e mecanismos de aprovacao.
- Projeto em Rust com SQLite distribuido e dependencias declaradas.

## Pontos fracos e riscos prioritarios

1. **Confianca financeira:** positivos nao sao necessariamente salario;
   diferenca de remessas nao prova taxas; saldos precisam de reconciliacao.
2. **Dados alterados anteriormente:** regras abrangentes e datas de inicio
   assumidas precisam de auditoria por movimento, com rastreabilidade.
3. **Acoplamento:** `daemon.rs` concentra HTTP, orquestracao, HTML e
   comportamento por dominio; torna mudancas dificeis de isolar.
4. **Templates:** duas fontes potenciais e fragmentos Rust criam
   divergencia entre o que se edita e o que realmente e servido.
5. **Seguranca web:** a sessao usa o mesmo token da API num cookie de
   longa duracao. Rever expiracao, revogacao, protecao CSRF, limites de
   pedidos e seguranca de conteudo. Nao foi feita auditoria de exploracao.
6. **Segredos:** modo aleatorio do cofre guarda a chave localmente; a
   protecao depende das permissoes do sistema. Avaliar keychain e backup.
7. **Observabilidade:** metricas de modelos e tokens ainda sao parciais;
   algumas respostas sinteticas usam zeros para uso desconhecido.
8. **Documentacao:** `README.md` descreve P5 e `docs/schema.md` indica
   v5, apesar de `db.rs` ter v6. Evitar numeros de producao na documentacao.
9. **Testes:** os testes unitarios nao substituem uma verificacao de
   navegador antigo, da integracao Copilot, de concorrencia e de migracao
   em copia da base. A suite atual tem falhas do trabalho em preparacao.
10. **Privacidade:** `data/` e `config.toml` estao ignorados pelo git;
    os ficheiros locais continuam a precisar de permissoes e backups.

## Sequencia recomendada

1. Congelar deploy financeiro; auditar e reconciliar os dados em copia.
2. Estabilizar os testes e separar configuracao, dados e apresentacao.
3. Implementar a ponte Copilot isolada e desativada por defeito; testar
   credenciais, capacidade, falhas, limites e privacidade sem dados reais.
4. Criar medicao completa e politica de custos antes de ligar o router.
5. Migrar os relatorios com verificacao de equivalencia e rollback.
6. Fazer testes de ponta a ponta e atualizar a documentacao; so depois
   publicar e pedir validacao ao utilizador.
