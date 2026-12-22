/// 6.2 (RAG plan): core memory block — what the baby has ALWAYS
/// at the start of the prompt, regardless of retrieval (like the
/// "fixed personality" of a conversational LLM).
///
/// - 1500-2000 chars (the ceiling is hard: full -> fails with "consolida
///   primeiro" — the block does not grow without being reviewed)
/// - version + rollback (history of the last 10 texts)
/// - replace by unique substring (the edit is surgical and forced
///   to be specific — without a unique substring, there is no replacement)
/// - replenished in sleep with the highest-scoring claims (only when
///   empty: sleep does not rewrite what the user chose)
///
/// File: data/core_memory.json (outside the graph: it is user text,
/// not a fact).
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// 6.2: block ceiling (chars). Below it everything fits; above it, the user
/// must consolidate (summarize) before saving.
pub const CORE_MAX_CHARS: usize = 2000;
/// 6.2: how many old texts to keep for rollback
pub const CORE_HISTORY: usize = 10;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CoreSnapshot {
    #[serde(alias = "versao")]
    pub version: u32,
    // alias: the on-disk core of older builds uses the pt name
    #[serde(alias = "texto")]
    pub text: String,
    pub ts: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct CoreMemory {
    #[serde(default, alias = "texto")]
    pub text: String,
    #[serde(default, alias = "versao")]
    pub version: u32,
    #[serde(default, alias = "atualizado")]
    pub updated: i64,
    #[serde(default, alias = "historico")]
    pub history: Vec<CoreSnapshot>,
}

#[derive(Clone)]
pub struct CoreStore {
    path: std::path::PathBuf,
}

impl CoreStore {
    pub fn open(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join("core_memory.json"),
        }
    }

    pub fn load(&self) -> Result<CoreMemory> {
        if !self.path.exists() {
            return Ok(CoreMemory::default());
        }
        let text = std::fs::read_to_string(&self.path)?;
        Ok(serde_json::from_str(&text)?)
    }

    fn save(&self, mem: &CoreMemory) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&self.path, serde_json::to_string_pretty(mem)?)?;
        Ok(())
    }

    /// 6.2: replace the whole block. Full -> "consolida primeiro".
    pub fn set(&self, text: &str, ts: i64) -> Result<CoreMemory> {
        let text = text.trim().to_string();
        if text.chars().count() > CORE_MAX_CHARS {
            anyhow::bail!("{}", crate::lang::cf2("bloco_cheio", text.chars().count().to_string(), CORE_MAX_CHARS.to_string()));
        }
        let mut mem = self.load()?;
        if !mem.text.is_empty() {
            mem.history.push(CoreSnapshot {
                version: mem.version,
                text: mem.text.clone(),
                ts: mem.updated,
            });
            while mem.history.len() > CORE_HISTORY {
                mem.history.remove(0);
            }
        }
        mem.text = text;
        mem.version += 1;
        mem.updated = ts;
        self.save(&mem)?;
        Ok(mem)
    }

    /// 6.2: replace by UNIQUE substring — the surgical edit. If the
    /// substring appears 0 or more than 1 time, it fails (no ambiguity).
    pub fn replace(
        &self,
        old: &str,
        new: &str,
        ts: i64,
    ) -> Result<CoreMemory> {
        let mem = self.load()?;
        if mem.text.is_empty() {
            anyhow::bail!("{}", crate::lang::ct("bloco_vazio"));
        }
        let count = mem.text.matches(old).count();
        if count == 0 {
            anyhow::bail!("{}", crate::lang::ct("substring_nao"));
        }
        if count > 1 {
            anyhow::bail!("{}", crate::lang::cf1("substring_ambigua", count.to_string()));
        }
        let mut mem = mem;
        let next = mem.text.replacen(old, new, 1);
        if next.chars().count() > CORE_MAX_CHARS {
            anyhow::bail!("{}", crate::lang::cf2("substituicao_cheia", next.chars().count().to_string(), CORE_MAX_CHARS.to_string()));
        }
        mem.history.push(CoreSnapshot {
            version: mem.version,
            text: mem.text.clone(),
            ts: mem.updated,
        });
        while mem.history.len() > CORE_HISTORY {
            mem.history.remove(0);
        }
        mem.text = next;
        mem.version += 1;
        mem.updated = ts;
        self.save(&mem)?;
        Ok(mem)
    }

    /// 6.2: go back to the previous text (and clears the history up to it)
    pub fn rollback(&self, ts: i64) -> Result<CoreMemory> {
        let mut mem = self.load()?;
        let Some(prev) = mem.history.pop() else {
            anyhow::bail!("{}", crate::lang::ct("nada_reverter"));
        };
        mem.history.push(CoreSnapshot {
            version: mem.version,
            text: mem.text.clone(),
            ts: mem.updated,
        });
        mem.text = prev.text;
        mem.version += 1;
        mem.updated = ts;
        self.save(&mem)?;
        Ok(mem)
    }

    /// 6.2: sleep replenishment — only when the block is EMPTY
    /// (sleep does not rewrite what the user chose). The highest-scoring
    /// claims (verified, then score desc, then recency)
    /// become the seed block, within the ceiling.
    pub fn replenish_from_claims(
        &self,
        claims: &[crate::graph::Claim],
        ts: i64,
    ) -> Result<Option<CoreMemory>> {
        let mem = self.load()?;
        if !mem.text.is_empty() {
            return Ok(None);
        }
        let mut best: Vec<&crate::graph::Claim> = claims
            .iter()
            // 5.16r (1): the learned routes never seed the core
            // block (routing data, not the user's memory); 5.22:
            // the page's requirements follow (the model reads them
            // on purpose, via page_requirements)
            .filter(|c| {
                c.status == "verified"
                    && c.kind != "gate"
                    && c.kind != crate::graph::ROUTE_KIND
                    && c.kind != crate::graph::REQUISITO_KIND
                    // 5.58: the topic's control record never seeds the core;
                    // 5.68: the works' registry neither
                    && c.kind != crate::graph::TOPICO_KIND
                    && c.kind != crate::graph::TRABALHO_KIND
                    && !c.text.is_empty()
            })
            .collect();
        best.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(b.updated.cmp(&a.updated))
                .then(a.id.cmp(&b.id))
        });
        let mut out = String::new();
        for c in best.iter().take(8) {
            let line = format!("- [dominio: {}] {}\n", c.domain, c.text.trim());
            if out.chars().count() + line.chars().count() > CORE_MAX_CHARS {
                break;
            }
            out.push_str(&line);
        }
        if out.is_empty() {
            return Ok(None);
        }
        Ok(Some(self.set(&out, ts)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("coremem-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).ok();
        d
    }

    #[test]
    fn set_replace_rollback_and_full() {
        let s = CoreStore::open(&tmp());
        let m = s.set("a b c", 1).unwrap();
        assert_eq!(m.version, 1);
        let m = s.replace("b", "B", 2).unwrap();
        assert_eq!(m.text, "a B c");
        assert_eq!(m.version, 2);
        let m = s.rollback(3).unwrap();
        assert_eq!(m.text, "a b c");
        // replace with a non-unique substring fails
        s.set("x y x", 4).unwrap();
        assert!(s.replace("x", "z", 5).is_err());
        // full: above the ceiling -> "consolida primeiro"
        let big = "a".repeat(CORE_MAX_CHARS + 1);
        let e = s.set(&big, 6).unwrap_err().to_string();
        assert!(e.contains("consolida primeiro"));
        // replace that goes past the ceiling also fails (the " fim" is left over)
        s.set("inicio fim", 7).unwrap();
        let add = "a".repeat(CORE_MAX_CHARS);
        assert!(s.replace("inicio", &add, 8).is_err());
    }

    #[test]
    fn replenish_only_when_empty() {
        use crate::graph::Claim;
        let d = std::env::temp_dir().join(format!("coremem-test2-{}", std::process::id()));
        std::fs::create_dir_all(&d).ok();
        let s = CoreStore::open(&d);
        let c = Claim {
            id: "c1".into(),
            text: "O user trabalha na Acme".into(),
            status: "verified".into(),
            score: 1.0,
            source: "user".into(),
            created: 0,
            updated: 10,
            domain: "trabalho".into(),
            attrs: "{}".into(),
            kind: "fact".into(),
            sensitivity: "personal".into(),
            event_time: 0,
        };
        let claims = vec![c.clone(), c];
        // empty -> seeds
        let m = s.replenish_from_claims(&claims, 1).unwrap();
        assert!(m.is_some() && m.unwrap().text.contains("Acme"));
        // now occupied -> sleep does not rewrite
        assert!(s.replenish_from_claims(&claims, 2).unwrap().is_none());
    }

    // 5.16r (1): a learned route never seeds the core block, even
    // at the top score (routing data, not the user's memory)
    #[test]
    fn replenish_keeps_the_learned_routes_out() {
        use crate::graph::Claim;
        let d = std::env::temp_dir().join(format!("coremem-test3-{}", std::process::id()));
        std::fs::create_dir_all(&d).ok();
        let s = CoreStore::open(&d);
        let mk = |id: &str, kind: &str, score: f64| Claim {
            id: id.into(),
            text: format!("texto de {id}"),
            status: "verified".into(),
            score,
            source: "daemon".into(),
            created: 0,
            updated: 10,
            domain: "rotas".into(),
            attrs: "{}".into(),
            kind: kind.into(),
            sensitivity: "public".into(),
            event_time: 0,
        };
        let route = mk("c1", crate::graph::ROUTE_KIND, 1.0);
        let fact = mk("c2", "fact", 0.5);
        let m = s.replenish_from_claims(&[route, fact], 1).unwrap().unwrap();
        assert!(m.text.contains("c2"));
        assert!(!m.text.contains("c1"));
    }
}
