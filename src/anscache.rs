/// 6.4 (plano RAG): cache semantico de respostas com contador de
/// geracao de claims.
///
/// A memoria do bebe cresce (ingesta no sono, feedback, resolucao de
/// contradicoes): uma resposta certa ontem pode deixar de ser hoje.
/// E o gap que o RAG python tem (cache sem geracao) e por isso que o
/// Nous leva este bloco:
/// - geracao = fingerprint das claims (id|status|updated ordenado,
///   sha256): QUALQUER mudanca na memoria invalida tudo, sem ter de
///   tocar nos pontos de escrita
/// - so asks reais usam o cache; o eval faz BYPASS (mede o sistema
///   de verdade, nunca o atalho)
/// - o matcher e deterministico (norm_pt + Jaccard >= HIT_JACCARD):
///   "semantico" no estado atual do sistema; o 6.6 passa a cosine
/// - so se guarda respostas ok (a versao COM O TOKEN [[SEGREDO:cID]];
///   o valor nunca toca o disco — a invariavel dos segredos)
///
/// Ficheiro: data/answer_cache.json (fora do grafo: e derivado,
/// regeneravel a qualquer momento com um clear).
use anyhow::Result;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::Path;

use crate::graph::Claim;
use crate::text::{norm_pt, question_tokens};

/// 6.4: Jaccard minimo para hit (pergunta identica em norm_pt = 1.0;
/// parafrase pequena com vocabulario em comum chega a ~0.85).
pub const HIT_JACCARD: f64 = 0.85;
/// 6.4: teto LRU da cache (evica o menos usado).
pub const MAX_ENTRIES: usize = 200;

/// Uma resposta em cache: a versao COM O TOKEN (a invariavel dos
/// segredos) + o contexto que a produziu.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CacheEntry {
    /// a pergunta como foi feita (para leitura humana)
    pub question: String,
    /// norm_pt(pergunta) — o matcher compara aqui
    pub question_norm: String,
    /// tokenize(question_norm) — o Jaccard usa
    pub tokens: Vec<String>,
    /// resposta bruta do modelo (tokens [[SEGREDO:cID]] inclusos)
    pub answer: String,
    /// as claims que a produziram (o ask log guarda as mesmas)
    pub claim_ids: Vec<String>,
    pub ts: i64,
    pub hits: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct CacheFile {
    /// 6.4: a geracao (fingerprint) que produziu `entries`
    #[serde(default)]
    pub gen: String,
    #[serde(default)]
    pub entries: Vec<CacheEntry>,
}

/// 6.4: fingerprint do que produz uma resposta: o conjunto de
/// claims + o modelo de embed + o TEMPLATE do prompt. Qualquer
/// mudanca de qualquer claim (status ou updated) produz outra
/// geracao; 7: trocar o modelo de embed tambem (a via semantica
/// muda); MEDIDO: o template tambem tem de entrar — a cache continuou
/// a servir respostas de antes de duas mudancas de prompt (a ponte
/// [AGORA], o header da sessao) ate as claims mudarem, como se o
/// prompt nao tivesse mudado. Ordenado por id: o mesmo conjunto da
/// sempre o mesmo fingerprint, independentemente da ordem da lista.
/// 5.7: o EXTRA (o conjunto de FERRAMENTAS ativas) tambem entra:
/// muda sem as claims mudarem — a mesma licao das pontes do
/// prompt (tudo o que e parte da geracao do prompt tem de
/// invalidar a cache).
pub fn fingerprint(claims: &[Claim], embed_model: &str, template: &str, extra: &str) -> String {
    let mut items: Vec<(String, String, i64)> = claims
        .iter()
        .map(|c| (c.id.clone(), c.status.clone(), c.updated))
        .collect();
    items.sort();
    let mut h = Sha256::new();
    h.update(embed_model.as_bytes());
    h.update(b"\n");
    h.update(template.as_bytes());
    h.update(b"\n");
    h.update(extra.as_bytes());
    h.update(b"\n");
    for (id, st, up) in &items {
        h.update(id.as_bytes());
        h.update(b"|");
        h.update(st.as_bytes());
        h.update(b"|");
        h.update(up.to_string().as_bytes());
        h.update(b"\n");
    }
    let d = h.finalize();
    d.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// 6.4: Jaccard de dois conjuntos de tokens (0 se algum e vazio).
pub fn jaccard(a: &[String], b: &[String]) -> f64 {
    let sa: HashSet<&str> = a.iter().map(|s| s.as_str()).collect();
    let sb: HashSet<&str> = b.iter().map(|s| s.as_str()).collect();
    if sa.is_empty() || sb.is_empty() {
        return 0.0;
    }
    let inter = sa.intersection(&sb).count();
    let union = sa.union(&sb).count();
    inter as f64 / union as f64
}

/// 6.4: matcher — tres caminhos, do mais forte ao mais frouxo:
/// 1. pergunta igual em norm_pt (mesma pergunta, outras maiusculas)
/// 2. acrescimo puro: os tokens de um estao TODOS no outro (sem
///    trocar uma unica palavra — trocar "netflix" por "disney" e
///    outra pergunta, por mais longo que seja o resto). MEDIDO: o
///    acrescimo tem de ser do MESMO aspeto — se a diferenca traz
///    um interrogativo novo ("como", "que") ou um pronome pessoal
///    ("me", "te"), e outra pergunta: "em que projeto estamos" NAO
///    e "como me chamo e em que projeto estamos".
/// 3. Jaccard >= HIT_JACCARD (parafrase com vocabulario quase igual)
/// Tokens que marcam um novo aspeto na diferenca (interrogativos +
/// pronomes pessoais):
const ASPECT_MARKERS: &[&str] = &[
    "que", "qual", "quais", "quem", "quando", "onde", "quanto", "como",
    "me", "te", "eu", "tu", "vos", "lhes", "ele", "ela",
];

pub fn match_entry(entry: &CacheEntry, question: &str) -> bool {
    let qn = norm_pt(question);
    if !entry.question_norm.is_empty() && entry.question_norm == qn {
        return true;
    }
    let qtokens = question_tokens(&qn);
    let et: HashSet<&str> = entry.tokens.iter().map(|s| s.as_str()).collect();
    let qt: HashSet<&str> = qtokens.iter().map(|s| s.as_str()).collect();
    if et.is_empty() || qt.is_empty() {
        return false;
    }
    let (small, big) = if et.len() <= qt.len() { (&et, &qt) } else { (&qt, &et) };
    // o lado curto tem de ter substantivo (>=3 tokens): "netflix"
    // sozinha nao herda a resposta de "qual e o custo da netflix"
    if small.len() >= 3 && small.is_subset(big) {
        // o acrescimo nao pode trazer novo interrogativo/pronome
        let tem_novo_aspeto = big
            .difference(small)
            .any(|t| ASPECT_MARKERS.contains(t));
        if !tem_novo_aspeto {
            return true;
        }
    }
    jaccard(&entry.tokens, &qtokens) >= HIT_JACCARD
}

/// O ficheiro da cache (o daemon e o unico escritor, como o core).
pub struct CacheStore {
    path: std::path::PathBuf,
}

impl CacheStore {
    pub fn open(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join("answer_cache.json"),
        }
    }

    pub fn load(&self) -> Result<CacheFile> {
        if !self.path.exists() {
            return Ok(CacheFile::default());
        }
        let text = std::fs::read_to_string(&self.path)?;
        Ok(serde_json::from_str(&text).unwrap_or_default())
    }

    pub fn save(&self, cf: &CacheFile) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&self.path, serde_json::to_string_pretty(cf)?)?;
        Ok(())
    }

    /// 6.4: procurar uma resposta. So e hit se a geracao bater (a
    /// memoria nao mudou) e o matcher passar.
    pub fn get(&self, question: &str, gen: &str) -> Option<CacheEntry> {
        let mut cf = self.load().ok()?;
        if cf.gen != gen || gen.is_empty() {
            return None;
        }
        let idx = cf.entries.iter().position(|e| match_entry(e, question))?;
        cf.entries[idx].hits += 1;
        self.save(&cf).ok();
        cf.entries.get(idx).cloned()
    }

    /// 6.4: esvaziar a cache (apaga o ficheiro; regenera no put).
    pub fn clear(&self) {
        std::fs::remove_file(&self.path).ok();
    }

    /// 6.4: guardar uma resposta. Geracao nova = entradas antigas
    /// morrem (a memoria mudou; as respostas velhas ficam sem raiz).
    /// Pergunta equivalente ja guardada = atualiza no sitio.
    pub fn put(
        &self,
        question: &str,
        answer: &str,
        claim_ids: &[String],
        gen: &str,
        ts: i64,
    ) -> Result<()> {
        let qn = norm_pt(question);
        let mut cf = self.load()?;
        if cf.gen != gen {
            cf = CacheFile {
                gen: gen.to_string(),
                entries: Vec::new(),
            };
        }
        if let Some(e) = cf.entries.iter_mut().find(|e| match_entry(e, &qn)) {
            e.question = question.to_string();
            e.answer = answer.to_string();
            e.claim_ids = claim_ids.to_vec();
            e.ts = ts;
            e.hits += 1;
        } else {
            let tokens = question_tokens(&qn);
            cf.entries.push(CacheEntry {
                question: question.to_string(),
                question_norm: qn,
                tokens,
                answer: answer.to_string(),
                claim_ids: claim_ids.to_vec(),
                ts,
                hits: 1,
            });
        }
        // LRU por recencia de uso: evica o mais antigo
        cf.entries.sort_by_key(|e| (e.ts, e.hits));
        while cf.entries.len() > MAX_ENTRIES {
            cf.entries.remove(0);
        }
        self.save(&cf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::Claim;

    fn claim(id: &str, status: &str, updated: i64) -> Claim {
        Claim {
            id: id.to_string(),
            text: "x".to_string(),
            status: status.to_string(),
            score: 0.5,
            source: "user".to_string(),
            created: 1,
            updated,
            domain: "pessoal".to_string(),
            kind: "fact".to_string(),
            sensitivity: "personal".to_string(),
            attrs: "{}".to_string(),
            event_time: 0,
        }
    }

    #[test]
    fn fingerprint_ignora_a_ordem_da_lista() {
        let a = vec![claim("c1", "verified", 1), claim("c2", "verified", 2)];
        let b = vec![claim("c2", "verified", 2), claim("c1", "verified", 1)];
        assert_eq!(fingerprint(&a, "m", "t", ""), fingerprint(&b, "m", "t", ""));
    }

    #[test]
    fn fingerprint_muda_com_qualquer_alteracao() {
        let base = vec![claim("c1", "verified", 1)];
        let mutado_status = vec![claim("c1", "false", 1)];
        let mutado_ts = vec![claim("c1", "verified", 2)];
        let extra = vec![claim("c1", "verified", 1), claim("c2", "verified", 3)];
        let f = fingerprint(&base, "m", "t", "");
        assert_ne!(f, fingerprint(&mutado_status, "m", "t", ""));
        assert_ne!(f, fingerprint(&mutado_ts, "m", "t", ""));
        assert_ne!(f, fingerprint(&extra, "m", "t", ""));
        // 7: trocar o modelo de embed invalida a geracao
        assert_ne!(f, fingerprint(&base, "outro-modelo", "t", ""));
        // o template do prompt tambem invalida (medido: a cache
        // servia respostas obsoletas apos mudancas de prompt)
        assert_ne!(f, fingerprint(&base, "m", "outro-template", ""));
        // 5.7: o conjunto de ferramentas tambem invalida (muda sem
        // as claims mudarem)
        assert_ne!(f, fingerprint(&base, "m", "t", "hash-das-tools"));
        assert_eq!(f.len(), 16); // 8 bytes em hex
    }

    #[test]
    fn jaccard_e_basico() {
        let a = vec!["netflix".into(), "custo".into()];
        let b = vec!["netflix".into(), "custo".into()];
        assert!((jaccard(&a, &b) - 1.0).abs() < 1e-9);
        let c = vec!["netflix".into(), "cancelar".into()];
        assert!(jaccard(&a, &c) < HIT_JACCARD);
        assert_eq!(jaccard(&[], &a), 0.0);
    }

    #[test]
    fn matcher_igual_em_norm_pt_e_parafrase() {
        let e = CacheEntry {
            question: "Qual e o custo da Netflix?".into(),
            question_norm: norm_pt("Qual e o custo da Netflix?"),
            tokens: question_tokens("Qual e o custo da Netflix?"),
            answer: "15,99 EUR.".into(),
            claim_ids: vec!["c3".into()],
            ts: 1,
            hits: 1,
        };
        // identica (acentos maiusculas nao importam)
        assert!(match_entry(&e, "QUAL É O CUSTO DA NETFLIX?"));
        // parafrase por acrescimo puro (uma palavra extra, nenhuma
        // trocada)
        assert!(match_entry(&e, "qual e o custo mensal da netflix"));
        // TROCA de uma palavra = outra pergunta (o caso perigoso:
        // o resto da frase e igual)
        assert!(!match_entry(&e, "qual e o custo da disney"));
        // pergunta diferente nao bate
        assert!(!match_entry(&e, "onde e que eu trabalho"));
        // token sozinha nao herda a resposta de uma pergunta longa
        assert!(!match_entry(&e, "netflix"));
    }

    #[test]
    fn matcher_acrescimo_com_novo_aspeto_nao_e_a_mesma_pergunta() {
        // MEDIDO ao vivo: "Em que projeto estamos?" herdou a resposta
        // de "Como me chamo e em que projeto estamos?" (subconjunto
        // de tokens) — mas o acrescimo traz outro interrogativo +
        // pronome ("como me chamo"): e outra pergunta
        let e = CacheEntry {
            question: "Como me chamo e em que projeto estamos?".into(),
            question_norm: norm_pt("Como me chamo e em que projeto estamos?"),
            tokens: question_tokens("Como me chamo e em que projeto estamos?"),
            answer: "Anacleto, projeto nous.".into(),
            claim_ids: vec![],
            ts: 1,
            hits: 1,
        };
        assert!(!match_entry(&e, "Em que projeto estamos?"));
        // acrescimo do mesmo aspeto (sem novo interrogativo/pronome)
        // continua a bater
        assert!(match_entry(&e, "como me chamo e em que projeto estamos exatamente"));
        // pronome novo no acrescimo tambem e outro aspeto
        assert!(!match_entry(&e, "como me chamas a ti e em que projeto estamos"));
    }

    #[test]
    fn get_somente_com_a_mesma_geracao() {
        let d = std::env::temp_dir().join(format!("anscache-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).ok();
        let s = CacheStore::open(&d);
        s.put("Qual e o custo da Netflix?", "15,99 EUR.", &["c3".into()], "gen1", 1)
            .unwrap();
        assert!(s.get("qual e o custo da netflix", "gen1").is_some());
        // geracao nova (memoria mudou) = cache invalidada
        assert!(s.get("qual e o custo da netflix", "gen2").is_none());
        // guardar com a nova geracao limpa as entradas antigas
        s.put("onde e que eu moro?", "Lisboa.", &["c59".into()], "gen2", 2).unwrap();
        let cf = s.load().unwrap();
        assert_eq!(cf.gen, "gen2");
        assert_eq!(cf.entries.len(), 1);
        assert!(s.get("qual e o custo da netflix", "gen2").is_none());
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn put_atualiza_pergunta_equivalente_e_limita_lru() {
        let d = std::env::temp_dir().join(format!("anscache-lru-{}", std::process::id()));
        std::fs::create_dir_all(&d).ok();
        let s = CacheStore::open(&d);
        s.put("pergunta um?", "r1", &[], "g", 1).unwrap();
        // equivalente (norm_pt igual) -> atualiza, nao duplica
        s.put("PERGUNTA UM?", "r1b", &[], "g", 2).unwrap();
        let cf = s.load().unwrap();
        assert_eq!(cf.entries.len(), 1);
        assert_eq!(cf.entries[0].answer, "r1b");
        // enchermos alem do teto -> evica a mais antiga
        for k in 0..MAX_ENTRIES {
            let q = format!("pergunta numero {k} diferente");
            s.put(&q, "r", &[], "g", 100 + k as i64).unwrap();
        }
        let cf = s.load().unwrap();
        assert!(cf.entries.len() <= MAX_ENTRIES);
        assert!(cf.entries.iter().all(|e| e.question != "pergunta um?"));
        std::fs::remove_dir_all(&d).ok();
    }
}
