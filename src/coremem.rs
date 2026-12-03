/// 6.2 (plano RAG): bloco de memoria core — o que o bebe tem SEMPRE
/// no inicio do prompt, independentemente do retrieval (como a
/// "personalidade fixa" de um LLM de conversa).
///
/// - 1500-2000 chars (o teto e duro: cheio -> falha com "consolida
///   primeiro" — o bloco nao cresce sem ser revisto)
/// - versao + rollback (historico dos ultimos 10 textos)
/// - replace por substring unica (a edicao e cirurgica e forcada a
///   ser especifica — sem substring unica, nao ha substituiçao)
/// - reabastecido no sono com as claims de score mais alto (so quando
///   vazio: o sono nao reescreve o que o user escolheu)
///
/// Ficheiro: data/core_memory.json (fora do grafo: e texto do user,
/// nao um facto).
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// 6.2: teto do bloco (chars). Abaixo disso cabe tudo; acima, o user
/// tem de consolidar (resumir) antes de guardar.
pub const CORE_MAX_CHARS: usize = 2000;
/// 6.2: quantos textos antigos manter para rollback
pub const CORE_HISTORY: usize = 10;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct CoreSnapshot {
    #[serde(alias = "versao")]
    pub version: u32,
    // alias: o core em disco de builds antigas usa o nome pt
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

    /// 6.2: substituir o bloco inteiro. Cheio -> "consolida primeiro".
    pub fn set(&self, texto: &str, ts: i64) -> Result<CoreMemory> {
        let texto = texto.trim().to_string();
        if texto.chars().count() > CORE_MAX_CHARS {
            anyhow::bail!(
                "bloco cheio ({} > {} chars): consolida primeiro",
                texto.chars().count(),
                CORE_MAX_CHARS
            );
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
        mem.text = texto;
        mem.version += 1;
        mem.updated = ts;
        self.save(&mem)?;
        Ok(mem)
    }

    /// 6.2: replace por substring UNICA — a edicao cirurgica. Se a
    /// substring aparece 0 ou mais de 1 vezes, falha (sem ambiguidade).
    pub fn replace(
        &self,
        old: &str,
        new: &str,
        ts: i64,
    ) -> Result<CoreMemory> {
        let mem = self.load()?;
        if mem.text.is_empty() {
            anyhow::bail!("bloco vazio (usa set)");
        }
        let count = mem.text.matches(old).count();
        if count == 0 {
            anyhow::bail!("substring nao encontrada no bloco");
        }
        if count > 1 {
            anyhow::bail!(
                "substring aparece {count} vezes: nao e unica (mais \
contexto, ou set com o bloco inteiro)"
            );
        }
        let mut mem = mem;
        let next = mem.text.replacen(old, new, 1);
        if next.chars().count() > CORE_MAX_CHARS {
            anyhow::bail!(
                "a substituicao deixa o bloco cheio ({} > {} chars): \
consolida primeiro",
                next.chars().count(),
                CORE_MAX_CHARS
            );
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

    /// 6.2: voltar ao texto anterior (e esvazia o historico ate ali)
    pub fn rollback(&self, ts: i64) -> Result<CoreMemory> {
        let mut mem = self.load()?;
        let Some(prev) = mem.history.pop() else {
            anyhow::bail!("nada para reverter");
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

    /// 6.2: reabastecimento do sono — so quando o bloco esta VAZIO
    /// (o sono nao reescreve o que o user escolheu). As claims de
    /// score mais alto (verified, depois score desc, depois recencia)
    /// viram o bloco semente, dentro do teto.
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
            .filter(|c| c.status == "verified" && c.kind != "gate" && !c.text.is_empty())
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
    fn set_replace_rollback_e_chedo() {
        let s = CoreStore::open(&tmp());
        let m = s.set("a b c", 1).unwrap();
        assert_eq!(m.version, 1);
        let m = s.replace("b", "B", 2).unwrap();
        assert_eq!(m.text, "a B c");
        assert_eq!(m.version, 2);
        let m = s.rollback(3).unwrap();
        assert_eq!(m.text, "a b c");
        // replace com substring nao unica falha
        s.set("x y x", 4).unwrap();
        assert!(s.replace("x", "z", 5).is_err());
        // cheeo: acima do teto -> "consolida primeiro"
        let big = "a".repeat(CORE_MAX_CHARS + 1);
        let e = s.set(&big, 6).unwrap_err().to_string();
        assert!(e.contains("consolida primeiro"));
        // replace que ultrapassa o teto tambem falha (o " fim" sobra)
        s.set("inicio fim", 7).unwrap();
        let add = "a".repeat(CORE_MAX_CHARS);
        assert!(s.replace("inicio", &add, 8).is_err());
    }

    #[test]
    fn replenish_so_quando_vazio() {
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
        // vazio -> semeia
        let m = s.replenish_from_claims(&claims, 1).unwrap();
        assert!(m.is_some() && m.unwrap().text.contains("Acme"));
        // agora ocupado -> o sono nao reescreve
        assert!(s.replenish_from_claims(&claims, 2).unwrap().is_none());
    }
}
