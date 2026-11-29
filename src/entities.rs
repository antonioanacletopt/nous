/// 6.3 (plano RAG): normalizacao de entidades + tabela de alias.
///
/// O 8B e inconsistente com os nomes de entidades (o dominio das
/// claims e texto livre do modelo): "Netflix" / "netflix" / "Servico
/// de streaming Netflix". A tabela mappa o vocabulario real do user
/// para UM nome canonico:
/// - canonica = minusculas + sem acentos + colapso de pontuacao
///   (norm_pt + tudo que nao e alfanumerico vira espaco unico)
/// - MERGE na canonica: duas formas de superficie com a mesma
///   canonica nunca criam duas entidades
/// - a tabela e semeada com o vocabulario real (os dominios que
///   existem no grafo) e cresce no sono (regras deterministicas,
///   conservadoras: alias automatico so por conteudo de palavras
///   com o lado curto >= 2 tokens)
///
/// Consumidores: retrieval (o dominio resolvido + os alias entram no
/// texto pesquisavel), 6.1 (sumarios de dominio precisam de grupos
/// estaveis) e 6.7 (escopo do vault por dominio).
///
/// Ficheiro: data/entities.json (fora do grafo: e vocabulario,
/// nao facto).
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::Path;

use crate::text::norm_pt;

/// Uma entidade: o nome canonico + as formas de superficie que o
/// user (e o 8B) ja usou para ela. Os alias ficam guardados ja
/// normalizados (a mesma canonica da chave).
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Entity {
    pub canonical: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub ts: i64,
}

/// 6.3: a forma canonica de um nome. Menos o que o norm_pt ja faz
/// (minúsculas + acentos): a pontuacao colapsa para espaco unico.
/// "Sérvice-NETFLIX_2" -> "service netflix 2".
pub fn canonical(s: &str) -> String {
    let n = norm_pt(s);
    let mut out = String::with_capacity(n.len());
    let mut last_space = true;
    for c in n.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
            last_space = false;
        } else if !last_space {
            out.push(' ');
            last_space = true;
        }
    }
    if out.ends_with(' ') {
        out.pop(); // espacos a fechar nao contam
    }
    out
}

/// 6.3: resolver um nome de superficie para o canonico. Com a
/// tabela vazia devolve a propria canonica (comportamento identico
/// ao de antes do 6.3 para nomes ja limpos — o golden set protege
/// essa invariante).
pub fn resolve(ents: &[Entity], name: &str) -> String {
    let c = canonical(name);
    if c.is_empty() {
        return c;
    }
    for e in ents {
        if e.canonical == c {
            return e.canonical.clone();
        }
    }
    for e in ents {
        if e.aliases.iter().any(|a| *a == c) {
            return e.canonical.clone();
        }
    }
    c
}

/// 6.3: garantir que o nome existe na tabela (MERGE na canonica) e
/// devolve o canonico a usar. Crescimento conservador:
/// - forma ja conhecida (canonica ou alias) -> registar a nova forma
/// - uma forma nova que CONTEM todas as palavras de um canonico
///   existente (e o lado curto tem >= 2 palavras) -> vira alias
///   desse canonico (ex.: "projeto canario" + "canario azul" NAO
///   ligam; "canario azul" + "canario azul 2026" ligam)
/// - caso contrario -> nova entidade com a propria canonica
pub fn grow(ents: &mut Vec<Entity>, name: &str, ts: i64) -> String {
    let c = canonical(name);
    if c.is_empty() {
        return String::new();
    }
    // 1. forma ja conhecida
    if let Some(e) = ents.iter_mut().find(|e| e.canonical == c) {
        return e.canonical.clone();
    }
    if let Some(e) = ents.iter_mut().find(|e| e.aliases.iter().any(|a| *a == c)) {
        return e.canonical.clone();
    }
    // 2. alias automatico: conteudo de palavras, lado curto >= 2
    let new_tokens: Vec<&str> = c.split(' ').collect();
    if new_tokens.len() >= 2 {
        for e in ents.iter_mut() {
            let old_tokens: Vec<&str> = e.canonical.split(' ').collect();
            let (short, long) = if old_tokens.len() <= new_tokens.len() {
                (&old_tokens, &new_tokens)
            } else {
                (&new_tokens, &old_tokens)
            };
            if short.len() >= 2 && short.iter().all(|t| long.contains(t)) {
                if !e.aliases.iter().any(|a| *a == c) {
                    e.aliases.push(c.clone());
                }
                return e.canonical.clone();
            }
        }
    }
    // 3. nova entidade
    ents.push(Entity {
        canonical: c.clone(),
        aliases: Vec::new(),
        ts,
    });
    c
}

/// 6.3: alias explicito (API / user): liga `alias_name` a
/// `canonical_name`, criando a entidade se ainda nao existir.
/// Diferente do grow conservador: NAO depende de conteudo de
/// palavras — o user sabe que sao a mesma coisa.
pub fn add_alias(
    ents: &mut Vec<Entity>,
    canonical_name: &str,
    alias_name: &str,
    ts: i64,
) -> String {
    let c = canonical(canonical_name);
    if c.is_empty() {
        return String::new();
    }
    let a = canonical(alias_name);
    let e = match ents.iter_mut().find(|e| e.canonical == c) {
        Some(e) => e,
        None => {
            ents.push(Entity {
                canonical: c.clone(),
                aliases: Vec::new(),
                ts,
            });
            ents.last_mut().unwrap()
        }
    };
    if !a.is_empty() && a != c && !e.aliases.iter().any(|x| *x == a) {
        e.aliases.push(a);
    }
    c
}

/// 6.3: semear a tabela com os dominios do grafo (idempotente).
pub fn seed(ents: &mut Vec<Entity>, domains: &[String], ts: i64) -> usize {
    let mut seen: Vec<String> = Vec::new();
    let before = ents.len();
    for d in domains {
        if seen.iter().any(|s| s == d) {
            continue;
        }
        seen.push(d.clone());
        grow(ents, d, ts);
    }
    ents.len().saturating_sub(before)
}

/// O ficheiro da tabela (o daemon e o unico escritor, como o core).
#[derive(Clone)]
pub struct EntityTable {
    path: std::path::PathBuf,
}

impl EntityTable {
    pub fn open(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join("entities.json"),
        }
    }

    pub fn load(&self) -> Result<Vec<Entity>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let text = std::fs::read_to_string(&self.path)?;
        Ok(serde_json::from_str(&text).unwrap_or_default())
    }

    pub fn save(&self, ents: &[Entity]) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&self.path, serde_json::to_string_pretty(ents)?)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonica_colapsa_pontuacao_e_acentos() {
        assert_eq!(canonical("Sérvice-NETFLIX_2"), "service netflix 2");
        assert_eq!(canonical("  a  b..c  "), "a b c");
        assert_eq!(canonical("Câmara-de-Contas"), "camara de contas");
        assert_eq!(canonical(""), "");
        // 2026 carrega (numero e dado, como no tokenize)
        assert_eq!(canonical("Canário 2026"), "canario 2026");
    }

    #[test]
    fn resolve_com_tabela_vazia_e_a_propria_canonica() {
        assert_eq!(resolve(&[], "Netflix"), "netflix");
        assert_eq!(resolve(&[], "Sérvice-2"), "service 2");
    }

    #[test]
    fn resolve_por_canonica_e_por_alias() {
        let ents = vec![Entity {
            canonical: "canario azul".into(),
            aliases: vec!["canario azul 2026".into()],
            ts: 1,
        }];
        assert_eq!(resolve(&ents, "Canário Azul"), "canario azul");
        assert_eq!(resolve(&ents, "canário-azul 2026"), "canario azul");
        // desconhecido cai na propria canonica
        assert_eq!(resolve(&ents, "outro"), "outro");
    }

    #[test]
    fn grow_e_idempotente_e_merge_na_canonica() {
        let mut ents = Vec::new();
        assert_eq!(grow(&mut ents, "Netflix", 1), "netflix");
        assert_eq!(grow(&mut ents, "NETFLIX", 2), "netflix");
        assert_eq!(grow(&mut ents, "netflix!", 3), "netflix");
        assert_eq!(ents.len(), 1);
        assert!(ents[0].aliases.is_empty());
    }

    #[test]
    fn grow_alias_automatico_somente_conservador() {
        let mut ents = Vec::new();
        grow(&mut ents, "canario azul", 1);
        // conteudo de palavras com o lado curto >= 2 tokens -> alias
        assert_eq!(grow(&mut ents, "canario azul 2026", 2), "canario azul");
        // lado curto com 1 token -> NAO liga (evita "ai" -> "ai xxx")
        let mut e2 = Vec::new();
        grow(&mut e2, "netflix", 1);
        assert_eq!(grow(&mut e2, "servico netflix", 2), "servico netflix");
        // conjuntos disjuntos -> nao liga
        assert_eq!(grow(&mut e2, "projeto canario", 3), "projeto canario");
    }

    #[test]
    fn add_alias_explicito_cria_e_liga() {
        let mut ents = Vec::new();
        assert_eq!(
            add_alias(&mut ents, "Canário Azul", "canario", 1),
            "canario azul"
        );
        assert_eq!(ents.len(), 1);
        assert_eq!(ents[0].aliases, vec!["canario".to_string()]);
        // idempotente (o alias nao duplica)
        add_alias(&mut ents, "canario azul", "CANÁRIO", 2);
        assert_eq!(ents[0].aliases.len(), 1);
        // alias igual a canonica nao entra
        add_alias(&mut ents, "canario azul", "canário-azul", 3);
        assert_eq!(ents[0].aliases.len(), 1);
        // ligar a um canonico novo que nao existe cria a entidade
        assert_eq!(add_alias(&mut ents, "Netflix", "streaming", 4), "netflix");
        assert_eq!(ents.len(), 2);
    }

    #[test]
    fn seed_e_idempotente() {
        let mut ents = Vec::new();
        let domains = vec![
            "Netflix".into(),
            "trabalho".into(),
            "netflix".into(), // duplicado por canonica
        ];
        let n1 = seed(&mut ents, &domains, 1);
        let n2 = seed(&mut ents, &domains, 2);
        assert_eq!(n1, 2);
        assert_eq!(n2, 0);
        assert_eq!(ents.len(), 2);
    }

    #[test]
    fn tabela_ficheiro_roundtrip() {
        let d = std::env::temp_dir().join(format!(
            "entities-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&d).ok();
        let t = EntityTable::open(&d);
        assert!(t.load().unwrap().is_empty());
        let mut ents = Vec::new();
        grow(&mut ents, "Canário Azul", 1);
        t.save(&ents).unwrap();
        let back = t.load().unwrap();
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].canonical, "canario azul");
        std::fs::remove_dir_all(&d).ok();
    }
}
