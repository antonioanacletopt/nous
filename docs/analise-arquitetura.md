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

## Relatorios: resposta direta

Nao: hoje o Nous nao demonstrou que consegue mudar toda a logica de
um relatorio autonomamente pelo chat. `render_slots` e generico, mas
`fin_report_slots`, `fin_month_section`, a rota e calculos em `fin.rs`
sao especificos. A copia em SQLite tem prioridade na rota existente;
os ficheiros `data/templates` criados em preparacao ainda nao sao a
fonte operacional. O Markdown tambem nao substitui automaticamente
as ferramentas ou as regras de calculo.

Para chegar ao comportamento pedido: definir um contrato de template
e instrucoes versionados; carregamento dinamico a partir do diretorio
configurado; fontes de dados e transformacoes externas declaradas;
ferramentas de leitura, criacao e alteracao com validacao e revisao;
resultados deterministas; e testes end-to-end de um segundo relatorio
sem acrescentar um caso particular ao daemon. A migracao deve preservar
e comparar o template existente antes de trocar a fonte de verdade.

## Copilot e selecao de modelos

O OpenCode lista modelos GitHub Copilot nesta sessao. O Nous tem um
modelo local e um upstream configuravel, mas o seu `ModelRouter` usa
um unico endpoint upstream, nao uma carteira de providers independentes.
Ja ha revisoes paralelas limitadas, mas nao um scheduler de multiplos
providers com limites de consumo.

O SDK oficial documenta autenticacao por utilizador ou OAuth e um SDK
Rust. O SDK atual requer Rust 1.94; foi instalado o toolchain 1.94 em
paralelo, sem alterar o toolchain por defeito. Isso nao autentica nem
liga o Nous. O SDK opera como runtime de agentes, pelo que a ponte tem
de definir explicitamente permissoes, ferramentas, eventos, cancelamento
e limites; nao se deve assumir que e uma API de chat identica ao upstream.

Prioridades de integracao:

1. Adapter proprio para o SDK oficial, autenticacao independente e
   armazenamento apropriado, sem copiar credenciais do OpenCode.
2. Interfaces unificadas de provider/modelo para streaming, ferramentas,
   cancelamento e erros; manter o Siemens e Ollama independentes.
3. Roteamento por capacidades e tarefa, com fallback e paralelismo
   limitado; nao repetir efeitos de ferramentas apos falha parcial.
4. Contagem por provider/modelo, com entrada, saida e cache quando
   fornecidos, latencia, falhas e qualidade. Uso desconhecido e
   desconhecido, nao zero. Historico local nao equivale a faturacao.
5. Orcamento mensal e alertas configuraveis, limites atomicos para
   pedidos em paralelo e controlo da eventual despesa no proprio GitHub.
6. Politica explicita para dados bancarios e privados antes de os
   enviar a qualquer provider externo.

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
