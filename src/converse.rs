/// Conversa (P5, peca 4): o LLM de bancada responde com o prompt
/// epistemico da v4 - "nao sei" e obrigatorio se o grafo nao suporta a
/// resposta; nunca inventar para agradar.
use crate::config::Config;
use crate::gates::{self, Gates};
use crate::graph::Graph;
use crate::llm::Llm;
use crate::metrics::Metrics;
use crate::secrets::SecretStore;
use anyhow::Result;

#[derive(Debug)]
pub struct AskOutcome {
    pub known: bool,
    pub answer: String,
    pub grounded: Vec<String>,
}

pub fn ask(
    _cfg: &Config,
    g: &Graph,
    llm: &Llm,
    m: &mut Metrics,
    secrets: &SecretStore,
    gates: &Gates,
    question: &str,
) -> Result<AskOutcome> {
    // fallback OFFLINE (daemon parado): as 400 mais recentes entram no
    // prompt inteiro — com as 10k claims da migracao, ver tudo passava
    // do contexto do kernel. O ask normal passa pelo daemon (retrieval)
    let claims = g.list_claims(400)?;
    // gates do nivel 2 (v5): regras aprendidas - vao no prompt como
    // regras, nao na lista de factos (nao se respondem perguntas
    // com elas; sao limites de comportamento)
    let l2: Vec<_> = claims.iter().filter(|c| c.kind == "gate").collect();
    let facts: Vec<_> = claims.iter().filter(|c| c.kind != "gate").collect();
    let mut body = String::new();
    if facts.is_empty() {
        body.push_str("O grafo esta vazio.\n");
    } else {
        for c in &facts {
            body.push_str(&format!("{}\n", crate::graph::claim_line(c)));
        }
    }
    body.push_str(&format!("\nPergunta: {question}"));

    let mut system = String::from("Contexto do chamador: desconhecido (CLI)\n\
Tu es o Nous, um sistema de memoria pessoal que ainda e um bebe. \
As unicas coisas que sabes estao nas claims acima.
Regras absolutas:
1. Responder apenas com base nas claims fornecidas.
2. Se as claims nao suportarem a resposta: known=false e answer=\"Nao sei.\"
3. Nunca inventar para agradar.
4. Claims com estado \"false\" sao falsas: nunca as usar como base; se a \
pergunta as toca, diz que sao falsas e por que.
5. Uma claim com [tipo: secret] tem o valor encriptado: nunca o tentes \
reproduzir nem inventar. Se o user pedir o valor, escreve no lugar dele \
o token [[SEGREDO:cID]] (o ID da claim); o sistema substitui-o.
6. [quando: ...] e a data/hora em que o facto aconteceu ou a decisao foi \
tomada. Usa-a para perguntas de tempo; se a claim nao tem [quando], nao \
inventas data.
7. Responde SEMPRE em portugues de Portugal (pt-PT), nunca em pt-BR: \
\"telemovel\" (nao \"celular\"), \"ecra\" (nao \"tela\"), \"ficheiro\" \
(nao \"arquivo\"), \"utilizador\" (nao \"usuario\"). De forma curta.
8. O contexto do chamador aparece na primeira linha e e um facto sobre \
o contexto em que o user esta a falar. Se for \"desconhecido\" e a \
pergunta dele depender do contexto, NUNCA adivinhes a partir das \
claims - responde PERGUNTANDO qual e o contexto, em vez de adivinhar \
ou dizer apenas \"Nao sei\".
9. Uma claim com estado \"superseded\" e uma versao ANTIGA ja \
substituida por uma nova. Pergunta sobre o AGORA => usa a versao NAO \
superseded. Pergunta sobre o PASSADO (\"qual era antes?\") => usa a \
versao superseded; se for segredo, escreve [[SEGREDO:cID]] (regra 5).
Responde APENAS JSON: {\"known\": true|false, \"answer\": \"...\", \"grounded\": [\"c1\", ...]}");
    if !l2.is_empty() {
        system.push_str("\nGates de comportamento (nivel 2, regras \
aprendidas - segue-os como absolutos):\n");
        for c in &l2 {
            system.push_str(&format!("- {}\n", c.text));
        }
    }

    // gates nivel 1 (v5): o valor de um segredo NUNCA entra no
    // contexto do LLM (a pergunta do user pode conter um)
    let body = gates::prompt_gated(gates, secrets, &body)?;
    let v = llm.chat_json("conversa", "cli", &system, &body, false)?;
    gates::response_gated(gates, secrets, "conversa", &v.to_string());
    let known = v.get("known").and_then(|x| x.as_bool()).unwrap_or(false);
    let answer = v
        .get("answer")
        .and_then(|x| x.as_str())
        .unwrap_or("Nao sei.")
        .to_string();
    let grounded = v
        .get("grounded")
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|x| x.as_str().map(String::from))
        .collect();

    m.asks += 1;
    if !known {
        m.dont_know += 1;
    }
    Ok(AskOutcome { known, answer, grounded })
}
