# Relatorio semanal

O report semanal da casa (o Nous). Vai por EMAIL (o canal do usuario para
o report; o telegram so traz alertas pequenos). E DYNAMIC: o daemon
construi-o a partir do estado vivo da casa em cada tick (7 dias) e o
Nous pode altera-lo (as seccoes, a ordem, o formato) quando o usuario
pedir — a alteracao fica registada neste template.

## As seccoes (a mostrar)
- A casa (o grafo): os claims por estado (doxa, verified, disputed,
  false, superseded, deprecated), os raw pendentes
- Sono e aprendizagem: a dormir, execucoes, novos claims, feedback
- Modelos (os cinzas): por modelo, a melhor tarefa, o score, os calls,
  as falhas
- Providers (quota e custo): por provider, a quota restante, os tokens
  do mes
- Infraestruturas: o tunel, o vault, o banco, os asks activos, os
  processos em fundo, as tarefas, os alertas, o cache

## Como o dados chegam
O toml declara uma unica fonte: `house.stats` (o `stats_payload` do
daemon, o mesmo que o painel usa). O daemon passa o payload vivo em
cada render (no tick e na porta http). A base e o codigo que calculam
os numeros; o template apenas apresenta.

## Quem edita isto
O assistente (o Nous), com as tools de pagina. Os ficheiros estao em
`data/templates/relatorio_semanal/`. Uma alteracao fica registada aqui
e o report passa a ter essa forma a partir dai.
