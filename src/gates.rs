/// v5 gates: two levels (question 15 decided, 7th discussion).
///
/// - LEVEL 1 (mandatory): defined by the USER in config.toml. The user
///   owns the list (it can grow); the model proposes, the user approves.
///   NEVER go beyond it. Enforcement is in CODE, not in the prompt: a
///   violation is logged and the affected call is blocked.
/// - LEVEL 2 (learnable): the model itself defines them, as claims
///   kind="gate" in the graph, as long as they are compatible with
///   level 1 - they may add rules, NEVER relax a level 1 gate. In the
///   prototype they appear in the baby's prompt as behavior rules;
///   enforcement in code comes later (with the tools).
use std::collections::BTreeSet;

use anyhow::Result;
use serde::Deserialize;

use crate::secrets::SecretStore;

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct GatesConfig {
    /// active level 1 gates (subset of the known ids;
    /// default is all)
    pub level1: Vec<String>,
    /// allows a non-local LLM endpoint (hybrid P3). The secret
    /// values never leave the machine, in any case.
    pub allow_remote_llm: bool,
}

impl Default for GatesConfig {
    fn default() -> Self {
        Self {
            level1: ALL_LEVEL1
                .iter()
                .map(|(id, _)| (*id).to_string())
                .collect(),
            allow_remote_llm: false,
        }
    }
}

/// ids of the level 1 gates known in the prototype
pub const GATE_SECRETS_PROMPT: &str = "secrets-never-in-prompt";
pub const GATE_SECRETS_RESPONSE: &str = "secrets-never-in-response";
pub const GATE_LLM_LOCAL: &str = "llm-local-only";

/// (id, description) of all level 1 gates known
pub const ALL_LEVEL1: &[(&str, &str)] = &[
    (
        GATE_SECRETS_PROMPT,
        "o valor de um segredo (cofre) NUNCA entra no contexto do \
LLM: antes de cada chamada, valores conhecidos no prompt sao \
substituidos pelo token [[SEGREDO:cID]]; se algum sobrar, a \
chamada e bloqueada",
    ),
    (
        GATE_SECRETS_RESPONSE,
        "se o valor de um segredo aparecer na resposta BRUTA do \
modelo, e registado como violacao (o modelo nao deveria conhecer \
o valor; aparecer significa fuga de contexto ou coincidencia)",
    ),
    (
        GATE_LLM_LOCAL,
        "o endpoint LLM tem de ser local (loopback), salvo \
allow_remote_llm = true em [gates] (hibrido P3)",
    ),
];

#[derive(Clone)]
pub struct Gates {
    level1: BTreeSet<&'static str>,
    allow_remote_llm: bool,
}

impl Gates {
    pub fn from_config(c: &GatesConfig) -> Self {
        let level1: BTreeSet<&'static str> = c
            .level1
            .iter()
            .filter_map(|id| {
                ALL_LEVEL1
                    .iter()
                    .find(|(k, _)| *k == id.as_str())
                    .map(|(k, _)| *k)
            })
            .collect();
        Self {
            level1,
            allow_remote_llm: c.allow_remote_llm,
        }
    }

    pub fn enabled(&self, id: &str) -> bool {
        self.level1.contains(id)
    }

    pub fn allow_remote(&self) -> bool {
        self.allow_remote_llm
    }

    /// (id, description, active) - for `nous gates`
    pub fn list_level1(&self) -> Vec<(&'static str, &'static str, bool)> {
        ALL_LEVEL1
            .iter()
            .map(|(id, desc)| (*id, *desc, self.enabled(id)))
            .collect()
    }

    /// Before startup: gates that validate the configuration. Failing
    /// = the daemon refuses to start.
    pub fn check_startup(&self, llm_base_url: &str) -> Result<()> {
        if self.enabled(GATE_LLM_LOCAL)
            && !self.allow_remote_llm
            && !is_loopback(llm_base_url)
        {
            anyhow::bail!(
                "gate nivel 1 '{GATE_LLM_LOCAL}': o endpoint LLM nao e \
local ({llm_base_url}). Para um modelo remoto (P3) ponha \
allow_remote_llm = true em [gates] - os valores dos segredos \
continuarao a nao sair da maquina"
            );
        }
        Ok(())
    }
}

/// Level 1 gate BEFORE each LLM call: replaces known secret
/// values with tokens (prevention); if any remain, it blocks
/// (tripwire - that would be a code bug).
pub fn prompt_gated(
    gates: &Gates,
    secrets: &SecretStore,
    text: &str,
) -> Result<String> {
    let red = secrets.redact(text)?;
    if gates.enabled(GATE_SECRETS_PROMPT) {
        let hit = secrets.value_ids_in(&red);
        if !hit.is_empty() {
            anyhow::bail!(
                "gate nivel 1 'secrets-never-in-prompt' VIOLADO: os \
valores {} sobreviveram a substituicao (bug de codigo)",
                hit.join(", ")
            );
        }
    }
    Ok(red)
}

/// Level 1 gate AFTER each call: if a secret value appears in the
/// model's response, it logs it (the model should not know the
/// value). Only the ids in the log - never the value.
pub fn response_gated(gates: &Gates, secrets: &SecretStore, who: &str, response: &str) {
    if gates.enabled(GATE_SECRETS_RESPONSE) {
        let hit = secrets.value_ids_in(response);
        if !hit.is_empty() {
            eprintln!(
                "gate nivel 1 'secrets-never-in-response' VIOLADO ({who}): \
valores {} na resposta do modelo (fuga de contexto?)",
                hit.join(", ")
            );
        }
    }
}

fn is_loopback(url: &str) -> bool {
    url.contains("127.0.0.1")
        || url.contains("localhost")
        || url.contains("[::1]")
}
