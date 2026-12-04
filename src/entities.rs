/// 6.3 (RAG plan): entity normalization + alias table.
///
/// The 8B is inconsistent with entity names (the domain of
/// claims is free model text): "Netflix" / "netflix" / "Servico
/// de streaming Netflix". The table maps the user's real
/// vocabulary to ONE canonical name:
/// - canonical = lowercase + no accents + punctuation collapse
///   (norm_pt + everything that is not alphanumeric becomes a single space)
/// - MERGE on the canonical: two surface forms with the same
///   canonical never create two entities
/// - the table is seeded with the real vocabulary (the domains that
///   exist in the graph) and grows during sleep (deterministic,
///   conservative rules: automatic alias only by word content
///   with the short side >= 2 tokens)
///
/// Consumers: retrieval (the resolved domain + the aliases enter the
/// searchable text), 6.1 (domain summaries need stable groups)
/// and 6.7 (vault scope per domain).
///
/// File: data/entities.json (outside the graph: it is vocabulary,
/// not a fact).
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::Path;

use crate::text::norm_pt;

/// An entity: the canonical name + the surface forms the
/// user (and the 8B) has already used for it. Aliases are stored
/// already normalized (the same canonical as the key).
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Entity {
    pub canonical: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub ts: i64,
}

/// 6.3: the canonical form of a name. On top of what norm_pt already
/// does (lowercase + accents): punctuation collapses to a single
/// space. "Sérvice-NETFLIX_2" -> "service netflix 2".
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
        out.pop(); // trailing spaces don't count
    }
    out
}

/// 6.3: resolve a surface name to the canonical. With the
/// empty table it returns its own canonical (behavior identical
/// to pre-6.3 for already-clean names — the golden set protects
/// that invariant).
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

/// 6.3: ensure the name exists in the table (MERGE on the
/// canonical) and return the canonical to use. Conservative growth:
/// - already-known form (canonical or alias) -> register the new form
/// - a new form that CONTAINS all the words of an existing
///   canonical (and the short side has >= 2 words) -> becomes an
///   alias of that canonical (e.g.: "projeto canario" + "canario azul"
///   do NOT link; "canario azul" + "canario azul 2026" do link)
/// - otherwise -> new entity with its own canonical
pub fn grow(ents: &mut Vec<Entity>, name: &str, ts: i64) -> String {
    let c = canonical(name);
    if c.is_empty() {
        return String::new();
    }
    // 1. already-known form
    if let Some(e) = ents.iter_mut().find(|e| e.canonical == c) {
        return e.canonical.clone();
    }
    if let Some(e) = ents.iter_mut().find(|e| e.aliases.iter().any(|a| *a == c)) {
        return e.canonical.clone();
    }
    // 2. automatic alias: word content, short side >= 2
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
    // 3. new entity
    ents.push(Entity {
        canonical: c.clone(),
        aliases: Vec::new(),
        ts,
    });
    c
}

/// 6.3: explicit alias (API / user): links `alias_name` to
/// `canonical_name`, creating the entity if it does not exist yet.
/// Unlike the conservative grow: it does NOT depend on word
/// content — the user knows they are the same thing.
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

/// 6.3: seed the table with the graph's domains (idempotent).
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

/// The table's file (the daemon is the only writer, like the core).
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
    fn canonical_collapses_punctuation_and_accents() {
        assert_eq!(canonical("Sérvice-NETFLIX_2"), "service netflix 2");
        assert_eq!(canonical("  a  b..c  "), "a b c");
        assert_eq!(canonical("Câmara-de-Contas"), "camara de contas");
        assert_eq!(canonical(""), "");
        // 2026 survives (the number is data, as in tokenize)
        assert_eq!(canonical("Canário 2026"), "canario 2026");
    }

    #[test]
    fn resolve_with_empty_table_is_the_own_canonical() {
        assert_eq!(resolve(&[], "Netflix"), "netflix");
        assert_eq!(resolve(&[], "Sérvice-2"), "service 2");
    }

    #[test]
    fn resolve_by_canonical_and_by_alias() {
        let ents = vec![Entity {
            canonical: "canario azul".into(),
            aliases: vec!["canario azul 2026".into()],
            ts: 1,
        }];
        assert_eq!(resolve(&ents, "Canário Azul"), "canario azul");
        assert_eq!(resolve(&ents, "canário-azul 2026"), "canario azul");
        // unknown falls back to its own canonical
        assert_eq!(resolve(&ents, "outro"), "outro");
    }

    #[test]
    fn grow_is_idempotent_and_merges_on_canonical() {
        let mut ents = Vec::new();
        assert_eq!(grow(&mut ents, "Netflix", 1), "netflix");
        assert_eq!(grow(&mut ents, "NETFLIX", 2), "netflix");
        assert_eq!(grow(&mut ents, "netflix!", 3), "netflix");
        assert_eq!(ents.len(), 1);
        assert!(ents[0].aliases.is_empty());
    }

    #[test]
    fn grow_auto_alias_only_conservative() {
        let mut ents = Vec::new();
        grow(&mut ents, "canario azul", 1);
        // word content with the short side >= 2 tokens -> alias
        assert_eq!(grow(&mut ents, "canario azul 2026", 2), "canario azul");
        // short side with 1 token -> does NOT link (avoids "ai" -> "ai xxx")
        let mut e2 = Vec::new();
        grow(&mut e2, "netflix", 1);
        assert_eq!(grow(&mut e2, "servico netflix", 2), "servico netflix");
        // disjoint sets -> no link
        assert_eq!(grow(&mut e2, "projeto canario", 3), "projeto canario");
    }

    #[test]
    fn add_alias_explicit_creates_and_links() {
        let mut ents = Vec::new();
        assert_eq!(
            add_alias(&mut ents, "Canário Azul", "canario", 1),
            "canario azul"
        );
        assert_eq!(ents.len(), 1);
        assert_eq!(ents[0].aliases, vec!["canario".to_string()]);
        // idempotent (the alias does not duplicate)
        add_alias(&mut ents, "canario azul", "CANÁRIO", 2);
        assert_eq!(ents[0].aliases.len(), 1);
        // alias equal to the canonical does not enter
        add_alias(&mut ents, "canario azul", "canário-azul", 3);
        assert_eq!(ents[0].aliases.len(), 1);
        // linking to a new canonical that does not exist creates the entity
        assert_eq!(add_alias(&mut ents, "Netflix", "streaming", 4), "netflix");
        assert_eq!(ents.len(), 2);
    }

    #[test]
    fn seed_is_idempotent() {
        let mut ents = Vec::new();
        let domains = vec![
            "Netflix".into(),
            "trabalho".into(),
            "netflix".into(), // duplicate by canonical
        ];
        let n1 = seed(&mut ents, &domains, 1);
        let n2 = seed(&mut ents, &domains, 2);
        assert_eq!(n1, 2);
        assert_eq!(n2, 0);
        assert_eq!(ents.len(), 2);
    }

    #[test]
    fn table_file_roundtrip() {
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
