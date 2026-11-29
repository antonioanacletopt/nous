/// Metricas do prototipo (P5, peca 5): as tres medicoes que importam -
/// falsas detetadas no sono, contradicoes sinalizadas, e taxa de "nao sei".
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct Metrics {
    pub raw_entries: u64,
    pub sleep_runs: u64,
    pub claims_new: u64,
    pub duplicates: u64,
    pub supports: u64,
    pub contradictions: u64,
    pub marked_false: u64,
    pub asks: u64,
    pub dont_know: u64,
    /// v8: segredos guardados encriptados
    #[serde(default)]
    pub secrets: u64,
    /// passo 3: ligacoes RELATED_TO criadas
    #[serde(default)]
    pub related: u64,
    /// passo 5: claims substituidas (superseded)
    #[serde(default)]
    pub superseded: u64,
    // ----- fase 4: feedback do user (a taxa de aceitacao e o
    //               primeiro proxy vivo de acuracia) -----
    #[serde(default)]
    pub feedback_total: u64,
    #[serde(default)]
    pub feedback_accept: u64,
    #[serde(default)]
    pub feedback_reject: u64,
    #[serde(default)]
    pub feedback_edit: u64,
}

impl Metrics {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }
}
