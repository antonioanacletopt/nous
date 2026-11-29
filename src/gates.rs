/// v5 gates: dois niveis (pergunta 15 decidida, 7ª discussao).
///
/// - NIVEL 1 (obrigatorio): definido pelo USER em config.toml. O user
///   dono da lista (pode crescer); o modelo propoe, o user aprova.
///   NUNCA ultrapassar. A aplicacao e em CODIGO, nao no prompt: uma
///   violacao e registada no log e a chamada afetada e bloqueada.
/// - NIVEL 2 (aprendivel): o proprio modelo os define, como claims
///   kind="gate" no grafo, desde que compativeis com o nivel 1 -
///   podem acrescentar regras, NUNCA relaxar um gate do nivel 1. No
///   prototipo aparecem no prompt do bebe como regras de
///   comportamento; a forca em codigo vem depois (com as ferramentas).
use std::collections::BTreeSet;

use anyhow::Result;
use serde::Deserialize;

use crate::secrets::SecretStore;

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct GatesConfig {
    /// gates do nivel 1 ativos (subconjunto dos ids conhecidos;
    /// por defeito todos)
    pub level1: Vec<String>,
    /// permite endpoint LLM nao local (hibrido P3). Os valores dos
    /// segredos nunca saem da maquina, em qualquer caso.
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

/// ids dos gates do nivel 1 conhecidos no prototipo
pub const GATE_SECRETS_PROMPT: &str = "secrets-never-in-prompt";
pub const GATE_SECRETS_RESPONSE: &str = "secrets-never-in-response";
pub const GATE_LLM_LOCAL: &str = "llm-local-only";

/// (id, descricao) de todos os gates do nivel 1 conhecidos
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

    /// (id, descricao, ativo) - para `nous gates`
    pub fn list_level1(&self) -> Vec<(&'static str, &'static str, bool)> {
        ALL_LEVEL1
            .iter()
            .map(|(id, desc)| (*id, *desc, self.enabled(id)))
            .collect()
    }

    /// Antes do arranque: gates que validam a configuracao. Falhar
    /// = o daemon recusa arrancar.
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

/// Gate nivel 1 ANTES de cada chamada ao LLM: substitui valores
/// conhecidos de segredos por tokens (prevencao); se algum sobrar,
/// bloqueia (tripwire - isso seria um bug de codigo).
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

/// Gate nivel 1 DEPOIS de cada chamada: se um valor de segredo
/// aparecer na resposta do modelo, regista (o modelo nao deveria
/// conhecer o valor). So os ids no log - nunca o valor.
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
