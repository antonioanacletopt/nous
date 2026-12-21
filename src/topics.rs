//! 5.58: topic focus (per-conversation context management).
//!
//! The context that enters the prompt is always the one of the
//! conversation's ACTIVE topic. Fixed phrases (deterministic, zero
//! LLM) move topics between three states:
//!
//!   "ok, esta parte ja esta bem"         -> RESOLVED: the active
//!                                            topic is closed.
//!   "deixa esta por enquanto, vamos
//!    trabalhar na outra"                 -> PARKED: the active topic
//!                                            is parked (the problem is
//!                                            NOT resolved) and a new
//!                                            active topic opens.
//!   "voltamos ao X"                      -> RESUMED: a parked/resolved
//!                                            topic becomes active again.
//!
//! The state lives in the graph (one claim per conversation, kind
//! "topico", deterministic id): the decisions and the state of the
//! solution STAY — a future feature that depends on that state reads
//! the graph. What changes is only the injection into the context of
//! THAT conversation: the claims of parked/resolved topics stop
//! entering the prompt there. A direct question about a parked topic
//! reopens it for that answer only (no state change).
//!
//! The conversation's FIRST focus is born on its first ask (an
//! active empty topic): from then on the claims selected under it
//! become its claims — so when the user parks it ("deixa esta por
//! enquanto") there is something to park. Until a second topic
//! exists nothing is held and the behavior is the default one.
//!
//! The topic claim itself NEVER enters the prompt: every consumer
//! filters it out by kind (the same rule as the routes and the
//! requirements).

use crate::graph::{Claim, ClaimDraft, Graph};
use crate::text::norm_pt;
use std::collections::HashMap;

/// The registry's cap (oldest resolved, then oldest parked, is
/// evicted — a conversation doesn't park more than this)
pub const MAX_TEMAS: usize = 10;
/// The claims discovered under one topic (the cap bounds the
/// registry's size)
pub const MAX_CLAIMS_TEMA: usize = 200;

/// The three states of a topic
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Estado {
    Ativo,
    Estacionado,
    Resolvido,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tema {
    pub titulo: String,
    pub estado: Estado,
    /// the claims discovered under this topic (the questions asked
    /// while it was active selected them)
    pub claims: Vec<String>,
}

/// The intent detected in the user's message (a fixed phrase)
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intent {
    /// "ok, esta parte ja esta bem" — close the active topic
    Resolvido,
    /// "deixa esta por enquanto" — park the active topic + open a new one
    Estacionar,
    /// "voltamos ao X" — resume a topic (with the optional name)
    Retomar(Option<String>),
}

/// The trigger table (normalized text: lowercase, no accents). The
/// order matters: the most specific phrases come first. 5.60: the
/// check is ANCHORED, not a free substring (measured false
/// positives: "vamos a outra cidade em janeiro" parked the topic on
/// "vamos a outra"; "quando voltamos a casa" resumed with the hint
/// "casa"). `max_len` still bounds the whole message:
///   Resolvido / Estacionar -> the trigger must END the message
///   (trailing punctuation tolerated: "fechado.", "fechado!").
///   Retomar -> the trigger must BEGIN the message (the rest is the
///   topic's hint).
const TRIGGERS: &[(&str, Intent, usize)] = &[
    // resumed (explicit "back to" — checked first)
    ("voltamos ao", Intent::Retomar(None), 80),
    ("volta a falar disso", Intent::Retomar(None), 80),
    ("voltar ao que estava", Intent::Retomar(None), 80),
    ("retomar o topico", Intent::Retomar(None), 80),
    ("retomamos", Intent::Retomar(None), 80),
    ("voltamos a", Intent::Retomar(None), 80),
    // resolved
    ("ok esta parte ja esta bem", Intent::Resolvido, 60),
    ("esta parte ja esta bem", Intent::Resolvido, 60),
    ("ja ficou resolvido", Intent::Resolvido, 60),
    ("ja esta resolvido", Intent::Resolvido, 60),
    ("pode dar como resolvido", Intent::Resolvido, 60),
    ("da como resolvido", Intent::Resolvido, 60),
    ("pode fechar", Intent::Resolvido, 40),
    ("fechado", Intent::Resolvido, 20),
    ("resolvido", Intent::Resolvido, 20),
    // parked (the problem is NOT resolved — the focus moves)
    ("deixa esta por enquanto", Intent::Estacionar, 80),
    ("deixa isto por enquanto", Intent::Estacionar, 80),
    ("deixa isso por enquanto", Intent::Estacionar, 80),
    ("deixa esta para depois", Intent::Estacionar, 80),
    ("deixa isto para depois", Intent::Estacionar, 80),
    ("deixa isso para depois", Intent::Estacionar, 80),
    ("guarda esta para depois", Intent::Estacionar, 80),
    ("guarda isto para depois", Intent::Estacionar, 80),
    ("vamos trabalhar na outra", Intent::Estacionar, 80),
    ("vamos trabalhar a outra", Intent::Estacionar, 80),
    ("agora vamos a outra", Intent::Estacionar, 80),
    ("vamos a outra", Intent::Estacionar, 80),
    ("passamos para a outra", Intent::Estacionar, 80),
    ("passamos a outra", Intent::Estacionar, 80),
];

/// Deterministic detection over the user's message (after norm_pt:
/// lowercase + no accents, so "já está bem" and "ja esta bem" are
/// the same). None = no trigger (the message is an ordinary ask).
/// 5.60: ANCHORED matching (see the TRIGGERS doc): a closing intent
/// (Resolvido/Estacionar) only fires when the trigger ENDS the
/// message; a Retomar only fires when the trigger BEGINS it. This
/// kills the measured false positives ("vamos a outra cidade em
/// janeiro" is a sentence ABOUT another city, not a park; "quando
/// voltamos a casa" is a question about going home, not a resume)
pub fn detect(text: &str) -> Option<Intent> {
    let n = norm_pt(text.trim());
    if n.is_empty() {
        return None;
    }
    // strip the surrounding punctuation/whitespace so an anchored
    // match works on "fechado." / "fechado!" / " (fechado)"
    let s = n
        .trim_matches(|c: char| c.is_whitespace() || matches!(c, ',' | '.' | '!' | '?' | ';'))
        .to_string();
    if s.is_empty() {
        return None;
    }
    for (t, intent, max_len) in TRIGGERS {
        if s.len() > *max_len {
            continue;
        }
        if matches!(intent, Intent::Retomar(_)) {
            // BEGIN-anchored: the phrase starts the message; the rest
            // is the topic's hint ("voltamos ao modulo de faturas")
            if !s.starts_with(t) {
                continue;
            }
            let resto = s[t.len()..]
                .trim()
                .trim_matches(|c: char| c == ',' || c == '.' || c == '?');
            let hint = if resto.trim().is_empty() {
                None
            } else {
                Some(resto.trim().chars().take(60).collect())
            };
            return Some(Intent::Retomar(hint));
        }
        // END-anchored: the phrase closes the message
        if !s.ends_with(t) {
            continue;
        }
        // the char before the trigger must not be a word character
        // glued to it (guards "jafechado" -> not "fechado")
        let pre = &s[..s.len() - t.len()];
        if let Some(c) = pre.chars().last() {
            if !c.is_whitespace() && !matches!(c, ',' | '(' | '[' | '-' | ':') {
                continue;
            }
        }
        return Some(intent.clone());
    }
    None
}

/// The deterministic id of the registry of a conversation:
/// topico-<12hex(sha256(label))> — idempotent per conversation
pub fn registry_id(conv: &str) -> String {
    format!("topico-{}", &crate::embed::sha256_hex(conv)[..12])
}

/// The topics of a conversation (empty = no registry yet).
/// Fail-soft: any error reads as empty (the behavior without focus)
pub fn load(g: &Graph, conv: &str) -> Vec<Tema> {
    let c = match g.claim(&registry_id(conv)) {
        Ok(Some(c)) if c.kind == crate::graph::TOPICO_KIND => c,
        _ => return Vec::new(),
    };
    let j: serde_json::Value = serde_json::from_str(&c.attrs).unwrap_or(serde_json::json!({}));
    j.get("temas")
        .and_then(|t| t.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    Some(Tema {
                        titulo: t.get("titulo")?.as_str()?.to_string(),
                        estado: match t.get("estado")?.as_str()? {
                            "ativo" => Estado::Ativo,
                            "estacionado" => Estado::Estacionado,
                            "resolvido" => Estado::Resolvido,
                            _ => return None,
                        },
                        claims: t
                            .get("claims")
                            .and_then(|c| c.as_array())
                            .map(|a| {
                                a.iter()
                                    .filter_map(|x| x.as_str().map(String::from))
                                    .collect()
                            })
                            .unwrap_or_default(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Store the registry (idempotent: the same id, delete + create —
/// the same pattern as the tipo's requirements). Empty = the
/// registry is destroyed (the conversation goes back to the
/// default behavior)
pub fn save(g: &Graph, conv: &str, temas: &[Tema]) -> anyhow::Result<()> {
    let id = registry_id(conv);
    if temas.is_empty() {
        if g.claim(&id)?.is_some() {
            g.delete_claim(&id)?;
        }
        return Ok(());
    }
    let mut arr: Vec<serde_json::Value> = Vec::with_capacity(temas.len());
    for t in temas {
        arr.push(serde_json::json!({
            "titulo": t.titulo,
            "estado": match t.estado {
                Estado::Ativo => "ativo",
                Estado::Estacionado => "estacionado",
                Estado::Resolvido => "resolvido",
            },
            "claims": t.claims,
        }));
    }
    let attrs = serde_json::json!({ "conv": conv, "temas": arr }).to_string();
    let texto = format!(
        "Foco da conversa: {} topico(s) — {}",
        temas.len(),
        temas
            .iter()
            .map(|t| {
                let e = match t.estado {
                    Estado::Ativo => "ativo",
                    Estado::Estacionado => "estacionado",
                    Estado::Resolvido => "resolvido",
                };
                format!("{} ({}, {} claims)", t.titulo, e, t.claims.len())
            })
            .collect::<Vec<_>>()
            .join("; ")
    );
    if g.claim(&id)?.is_some() {
        g.delete_claim(&id)?;
    }
    let draft = ClaimDraft {
        text: texto,
        status: "verified".to_string(),
        score: 1.0,
        source: "nous".to_string(),
        domain: "geral".to_string(),
        kind: crate::graph::TOPICO_KIND.to_string(),
        sensitivity: "public".to_string(),
        attrs,
        event_time: 0,
    };
    g.create_claim(&id, &draft)?;
    Ok(())
}

fn find_active(temas: &[Tema]) -> Option<usize> {
    temas.iter().position(|t| t.estado == Estado::Ativo)
}

/// Add a new active topic (the previous active one becomes parked;
/// the registry's cap evicts the oldest resolved, then the oldest
/// parked). 5.60: pub — the conversation's first focus (born on the
/// first ask, in the daemon) used to `push` DIRECTLY, bypassing the
/// eviction: a long-lived conversation grew past MAX_TEMAS (measured
/// 11 topics stored)
pub fn add_tema(temas: &mut Vec<Tema>, titulo: &str) {
    if let Some(i) = find_active(temas) {
        temas[i].estado = Estado::Estacionado;
    }
    while temas.len() >= MAX_TEMAS {
        let i = (0..temas.len())
            .filter(|&i| temas[i].estado != Estado::Ativo)
            .min_by_key(|&i| {
                (
                    match temas[i].estado {
                        Estado::Resolvido => 0,
                        Estado::Estacionado => 1,
                        Estado::Ativo => 2,
                    },
                    i,
                )
            })
            .unwrap();
        temas.remove(i);
    }
    temas.push(Tema {
        titulo: titulo.to_string(),
        estado: Estado::Ativo,
        claims: Vec::new(),
    });
}

/// Apply a detected intent to the topics of a conversation.
/// Returns the transition (for the log); None = no change (no
/// active topic to close, or an ambiguous resume — the
/// conversational model clarifies with the user, the state does
/// not change)
pub fn apply_intent(temas: &mut Vec<Tema>, intent: &Intent) -> Option<String> {
    match intent {
        Intent::Resolvido => {
            let i = find_active(temas)?;
            let titulo = temas[i].titulo.clone();
            temas[i].estado = Estado::Resolvido;
            Some(format!("resolvido: {titulo}"))
        }
        Intent::Estacionar => {
            // the active topic (if any) is parked; a new active topic
            // opens either way (after a "resolvido" there is no active
            // one — the intent "vamos trabalhar na outra" still means
            // a new focus)
            let fechado = if let Some(i) = find_active(temas) {
                let titulo = temas[i].titulo.clone();
                temas[i].estado = Estado::Estacionado;
                Some(titulo)
            } else {
                None
            };
            add_tema(temas, &format!("tema {}", temas.len() + 1));
            let novo = temas.last().unwrap().titulo.clone();
            match fechado {
                Some(titulo) => Some(format!("estacionado: {titulo} (novo topico: {novo})")),
                None => Some(format!("novo topico: {novo}")),
            }
        }
        Intent::Retomar(hint) => {
            let inactive: Vec<usize> = (0..temas.len())
                .filter(|&i| temas[i].estado != Estado::Ativo)
                .collect();
            match hint {
                Some(h) => {
                    let h = norm_pt(h);
                    // the name matches a parked/resolved topic (either
                    // side contains the other: "faturas" matches
                    // "modulo de faturas")
                    let m: Vec<usize> = inactive
                        .into_iter()
                        .filter(|&i| {
                            let t = norm_pt(&temas[i].titulo);
                            t.contains(&h) || h.contains(&t)
                        })
                        .collect();
                    match m.len() {
                        1 => {
                            // the resumed topic becomes THE focus: the
                            // current active one is parked
                            if let Some(i) = find_active(temas) {
                                temas[i].estado = Estado::Estacionado;
                            }
                            let titulo = temas[m[0]].titulo.clone();
                            temas[m[0]].estado = Estado::Ativo;
                            Some(format!("retomado: {titulo}"))
                        }
                        0 => {
                            // explicit name, no match = a new topic
                            add_tema(temas, &h);
                            Some(format!("novo topico: {h}"))
                        }
                        _ => None, // ambiguous: no state change
                    }
                }
                None => match inactive.len() {
                    1 => {
                        // the resumed topic becomes THE focus: the
                        // current active one is parked
                        if let Some(i) = find_active(temas) {
                            temas[i].estado = Estado::Estacionado;
                        }
                        let titulo = temas[inactive[0]].titulo.clone();
                        temas[inactive[0]].estado = Estado::Ativo;
                        Some(format!("retomado: {titulo}"))
                    }
                    _ => None, // no topic / several = ambiguous
                },
            }
        }
    }
}

/// The claims of the non-active topics of this conversation:
/// claim_id -> topic index. These leave the prompt (the graph
/// keeps them alive)
pub fn held_map(temas: &[Tema]) -> HashMap<String, usize> {
    let mut m = HashMap::new();
    for (i, t) in temas.iter().enumerate() {
        if t.estado == Estado::Ativo {
            continue;
        }
        for c in &t.claims {
            m.insert(c.clone(), i);
        }
    }
    m
}

/// The focus filter over the selected claims: the claims of
/// parked/resolved topics leave the prompt — except for the DIRECT
/// question about the topic: if the pre-filter top-1 is a held
/// claim, the claims of THAT topic return for this answer (the
/// temporary reopening; the state does not change)
pub fn focus_filter(
    primary: &[Claim],
    expanded: &[Claim],
    temas: &[Tema],
) -> (Vec<Claim>, Vec<Claim>) {
    let held = held_map(temas);
    if held.is_empty() {
        return (primary.to_vec(), expanded.to_vec());
    }
    // the direct question: the pre-filter top-1 is a held claim
    let direto: Option<usize> = primary.first().and_then(|c| held.get(&c.id).copied());
    let keep = |c: &Claim| match held.get(&c.id) {
        None => true,
        Some(ti) => Some(ti) == direto.as_ref(),
    };
    (
        primary.iter().filter(|c| keep(c)).cloned().collect(),
        expanded.iter().filter(|c| keep(c)).cloned().collect(),
    )
}

/// The claims selected under the active topic become its claims
/// (the topic is discovered by the questions asked while it was
/// active — if the graph or the conversation has related
/// information it already entered the selection). Returns true if
/// the registry changed (the save is worth it)
pub fn associate(temas: &mut [Tema], ids: &[String]) -> bool {
    let Some(i) = find_active(temas) else {
        return false;
    };
    let mut mudou = false;
    for id in ids {
        if temas[i].claims.len() >= MAX_CLAIMS_TEMA {
            break;
        }
        if !temas[i].claims.contains(id) {
            temas[i].claims.push(id.clone());
            mudou = true;
        }
    }
    mudou
}

#[cfg(test)]
mod tests {
    use super::*;

    // ----- detect: the fixed phrases (with accents, with case, with
    // punctuation — norm_pt absorbs them) -----
    #[test]
    fn detect_resolvido() {
        assert_eq!(detect("ok esta parte já está bem"), Some(Intent::Resolvido));
        assert_eq!(
            detect("Ok, esta parte ja esta bem!"),
            Some(Intent::Resolvido)
        );
        assert_eq!(detect("já ficou resolvido"), Some(Intent::Resolvido));
        assert_eq!(detect("fechado"), Some(Intent::Resolvido));
        assert_eq!(detect("pode dar como resolvido"), Some(Intent::Resolvido));
        assert_eq!(detect("pode fechar"), Some(Intent::Resolvido));
    }

    #[test]
    fn detect_estacionar() {
        // END-anchored (5.60): the phrase must CLOSE the message
        assert_eq!(
            detect("deixa esta por enquanto e vamos trabalhar na outra"),
            Some(Intent::Estacionar)
        );
        assert_eq!(
            detect("Deixa isto por enquanto"),
            Some(Intent::Estacionar)
        );
        assert_eq!(detect("vamos trabalhar na outra"), Some(Intent::Estacionar));
        assert_eq!(
            detect("deixa esta por enquanto."),
            Some(Intent::Estacionar),
            "trailing punctuation is tolerated"
        );
        assert_eq!(detect("passamos para a outra"), Some(Intent::Estacionar));
        // a sentence that merely CONTAINS the phrase in the middle is
        // an ordinary ask (the measured false positive)
        assert_eq!(detect("vamos trabalhar na outra funcionalidade"), None);
        assert_eq!(detect("vamos a outra cidade em janeiro"), None);
    }

    #[test]
    fn detect_retomar_com_nome() {
        assert_eq!(
            detect("voltamos ao modulo de faturas"),
            Some(Intent::Retomar(Some("modulo de faturas".into())))
        );
        assert_eq!(
            detect("Voltamos ao"),
            Some(Intent::Retomar(None))
        );
        assert_eq!(detect("retomamos"), Some(Intent::Retomar(None)));
        assert_eq!(
            detect("volta a falar disso"),
            Some(Intent::Retomar(None))
        );
    }

    #[test]
    fn detect_negativos() {
        // ordinary asks must NOT trigger (the substring + max_len
        // guard the short phrases)
        assert_eq!(detect("fechar o PR"), None);
        assert_eq!(detect("resolvido? e o outro ticket?"), None);
        assert_eq!(
            detect("o deploy ficou resolvido ontem, agora quero o grafico"),
            None
        );
        assert_eq!(detect("esta bem, faz a tabela"), None);
        assert_eq!(detect("vamos trabalhar no outro ficheiro"), None);
        assert_eq!(detect("qual e a password da netflix?"), None);
        // 5.60 (B7): the measured false positives — common sentences
        // that merely CONTAIN a trigger must not move the focus
        assert_eq!(
            detect("quando voltamos a casa?"),
            None,
            "a question about going home is not a resume (the trigger is mid-sentence)"
        );
        assert_eq!(detect("vamos a outra cidade em janeiro"), None);
        assert_eq!(
            detect("quando fica resolvido o processo de vistoria?"),
            None,
            "a question about WHEN something resolves is not a resolve"
        );
    }

    // ----- the registry (idempotent per conversation) -----
    static TMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn temp_graph() -> (std::path::PathBuf, Graph) {
        let n = TMP.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let d = std::env::temp_dir()
            .join(format!("nous-top-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&d).ok();
        let p = d.join("g.rl");
        let g = Graph::open(p.to_str().unwrap()).expect("open");
        (d, g)
    }

    fn tema(titulo: &str, estado: Estado, n_claims: usize) -> Tema {
        Tema {
            titulo: titulo.to_string(),
            estado,
            claims: (0..n_claims).map(|i| format!("c{}", i)).collect(),
        }
    }

    fn tema_ids(titulo: &str, estado: Estado, ids: &[&str]) -> Tema {
        Tema {
            titulo: titulo.to_string(),
            estado,
            claims: ids.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn registry_roundtrip_e_idempotente() {
        let (d, g) = temp_graph();
        let conv = "projeto 'X' (C:\\x)";
        assert!(load(&g, conv).is_empty(), "fresh = empty");
        let temas = vec![
            tema("modulo de faturas", Estado::Estacionado, 3),
            tema("tema 2", Estado::Ativo, 1),
        ];
        save(&g, conv, &temas).expect("save");
        // idempotent: the second save does not duplicate
        save(&g, conv, &temas).expect("save 2");
        let l = load(&g, conv);
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].titulo, "modulo de faturas");
        assert_eq!(l[0].estado, Estado::Estacionado);
        assert_eq!(l[0].claims, vec!["c0", "c1", "c2"]);
        assert_eq!(l[1].estado, Estado::Ativo);
        // another conversation is independent
        assert!(load(&g, "outra conversa").is_empty());
        // the claim carries the kind marker (the filter reads it)
        let c = g
            .claim(&registry_id(conv))
            .unwrap()
            .expect("registry claim");
        assert_eq!(c.kind, crate::graph::TOPICO_KIND);
        // empty = the registry is destroyed
        save(&g, conv, &[]).expect("destroy");
        assert!(load(&g, conv).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    // ----- the transitions -----
    #[test]
    fn resolvido_sem_ativo_e_noop() {
        let mut t = vec![];
        assert_eq!(apply_intent(&mut t, &Intent::Resolvido), None);
        let mut t = vec![tema("a", Estado::Resolvido, 1)];
        assert_eq!(apply_intent(&mut t, &Intent::Resolvido), None);
        assert_eq!(t[0].estado, Estado::Resolvido, "no change");
    }

    #[test]
    fn resolvido_fecha_o_ativo() {
        let mut t = vec![tema("faturas", Estado::Ativo, 5)];
        let desc = apply_intent(&mut t, &Intent::Resolvido);
        assert!(desc.is_some());
        assert_eq!(t[0].estado, Estado::Resolvido);
        // the claims stay in the registry (the graph keeps them)
        assert_eq!(t[0].claims.len(), 5);
    }

    #[test]
    fn estacionar_estaciona_e_abre_novo_ativo() {
        let mut t = vec![tema("faturas", Estado::Ativo, 5)];
        let desc = apply_intent(&mut t, &Intent::Estacionar).expect("transition");
        assert!(desc.contains("estacionado"));
        assert_eq!(t[0].estado, Estado::Estacionado);
        assert_eq!(t.len(), 2);
        assert_eq!(t[1].estado, Estado::Ativo, "a new active topic opens");
        assert!(t[1].claims.is_empty(), "it starts empty (discovered by the questions)");
        // no active topic (after a "resolvido"): the intent still
        // opens a new focus
        let mut t2 = vec![tema("a", Estado::Resolvido, 1)];
        let desc = apply_intent(&mut t2, &Intent::Estacionar).expect("transition");
        assert!(desc.contains("novo topico"));
        assert_eq!(t2.len(), 2);
        assert_eq!(t2[1].estado, Estado::Ativo);
    }

    #[test]
    fn retomar_retoma_o_estacionado() {
        let mut t = vec![
            tema("modulo de faturas", Estado::Estacionado, 4),
            tema("tema 2", Estado::Resolvido, 2),
        ];
        // with name (a partial match is enough)
        let desc = apply_intent(&mut t, &Intent::Retomar(Some("faturas".into())));
        assert!(desc.is_some());
        assert_eq!(t[0].estado, Estado::Ativo);
        assert_eq!(t[1].estado, Estado::Resolvido, "the other stays as it was");
        // without name, several inactive = ambiguous: no change
        let mut t2 = vec![
            tema("a", Estado::Estacionado, 1),
            tema("b", Estado::Resolvido, 1),
        ];
        assert_eq!(apply_intent(&mut t2, &Intent::Retomar(None)), None);
        assert_eq!(t2[0].estado, Estado::Estacionado);
        assert_eq!(t2[1].estado, Estado::Resolvido);
        // without name, one inactive = it resumes
        let mut t3 = vec![tema("a", Estado::Estacionado, 1)];
        apply_intent(&mut t3, &Intent::Retomar(None));
        assert_eq!(t3[0].estado, Estado::Ativo);
    }

    #[test]
    fn retomar_estaciona_o_que_esta_ativo() {
        let mut t = vec![
            tema_ids("faturas", Estado::Estacionado, &["c0"]),
            tema_ids("tema 2", Estado::Ativo, &["c1"]),
        ];
        apply_intent(&mut t, &Intent::Retomar(Some("faturas".into())));
        assert_eq!(t[0].estado, Estado::Ativo);
        assert_eq!(
            t[1].estado,
            Estado::Estacionado,
            "o foco anterior e estacionado"
        );
        assert_eq!(
            t.iter().filter(|x| x.estado == Estado::Ativo).count(),
            1,
            "uma conversa tem um e so um topico ativo"
        );
    }

    #[test]
    fn retomar_com_nome_sem_match_cria_topico_novo() {
        let mut t = vec![tema("a", Estado::Estacionado, 1)];
        apply_intent(&mut t, &Intent::Retomar(Some("modulo novo".into())));
        assert_eq!(t.len(), 2);
        assert_eq!(t[1].titulo, "modulo novo");
        assert_eq!(t[1].estado, Estado::Ativo);
        assert_eq!(t[0].estado, Estado::Estacionado);
    }

    // 5.60 (B4): the conversation's FIRST focus is born on the first
    // ask via add_tema. Before the fix that path used a direct push
    // and bypassed the eviction, so a registry that was already full
    // (no active topic) grew past the cap. Now add_tema evicts first
    #[test]
    fn add_tema_respeita_o_cap_sem_topico_ativo() {
        // a registry that is FULL of resolved/parked topics (no active)
        let mut t: Vec<Tema> = (1..=MAX_TEMAS)
            .map(|i| tema(&format!("t{i}"), Estado::Resolvido, 0))
            .collect();
        assert_eq!(t.len(), MAX_TEMAS);
        assert!(find_active(&t).is_none(), "precondition: no active topic");
        // the first-focus path (add_tema) must not grow past the cap
        add_tema(&mut t, "tema novo");
        assert!(t.len() <= MAX_TEMAS, "the cap holds: {}", t.len());
        assert_eq!(
            t.iter().filter(|x| x.estado == Estado::Ativo).count(),
            1,
            "exactly one active"
        );
        assert_eq!(t.last().unwrap().titulo, "tema novo");
    }

    #[test]
    fn o_cap_do_registry_evicta_o_mais_antigo() {
        let mut t: Vec<Tema> = (1..=MAX_TEMAS - 1)
            .map(|i| tema(&format!("t{i}"), Estado::Resolvido, 0))
            .collect();
        t.push(tema("ativo", Estado::Ativo, 0));
        // fill with parkings (each one parks the previous and adds a new one)
        for _ in 0..5 {
            apply_intent(&mut t, &Intent::Estacionar);
        }
        assert!(t.len() <= MAX_TEMAS, "the cap holds");
        assert_eq!(
            t.iter().filter(|x| x.estado == Estado::Ativo).count(),
            1,
            "always exactly one active"
        );
    }

    // ----- the focus filter (what leaves the prompt) -----
    fn claim(id: &str) -> Claim {
        Claim {
            id: id.to_string(),
            text: format!("texto de {id}"),
            status: "verified".to_string(),
            score: 1.0,
            source: "user".to_string(),
            domain: "geral".to_string(),
            kind: "fact".to_string(),
            sensitivity: "public".to_string(),
            attrs: "{}".to_string(),
            event_time: 0,
            created: 0,
            updated: 0,
        }
    }

    #[test]
    fn held_sem_topicos_e_noop() {
        let p = vec![claim("c1")];
        let (p2, e2) = focus_filter(&p, &[], &[]);
        assert_eq!(p2.len(), 1);
        assert_eq!(e2.len(), 0);
    }

    #[test]
    fn as_claims_do_topico_estacionado_saiem_do_prompt() {
        let temas = vec![
            tema("faturas", Estado::Estacionado, 3), // c0 c1 c2 held
            tema("tema 2", Estado::Ativo, 0),
        ];
        let p = vec![claim("c9"), claim("c0"), claim("c7")];
        let e = vec![claim("c1"), claim("c8")];
        let (p2, e2) = focus_filter(&p, &e, &temas);
        // c0 and c1 (of the parked topic) leave; c9/c7/c8 stay
        assert_eq!(
            p2.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            vec!["c9", "c7"]
        );
        assert_eq!(e2.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), vec!["c8"]);
    }

    #[test]
    fn a_pergunta_direta_reabre_o_topico_por_essa_resposta() {
        let temas = vec![
            tema("faturas", Estado::Estacionado, 3), // c0 c1 c2
            tema("tema 2", Estado::Ativo, 0),
        ];
        // the top-1 of the selection is c0 (the user asked directly
        // about the parked topic) -> the claims of THAT topic return
        let p = vec![claim("c0"), claim("c9"), claim("c1")];
        let e = vec![claim("c2")];
        let (p2, e2) = focus_filter(&p, &e, &temas);
        assert_eq!(
            p2.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            vec!["c0", "c9", "c1"],
            "the held claims of the directly-asked topic stay"
        );
        assert_eq!(e2.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), vec!["c2"]);
        // and the state did not change (temporary reopening)
        assert_eq!(temas[0].estado, Estado::Estacionado);
    }

    #[test]
    fn uma_claim_do_outro_topico_held_continua_fora() {
        let temas = vec![
            tema_ids("faturas", Estado::Estacionado, &["c0"]),
            tema_ids("deploy", Estado::Resolvido, &["c1"]),
            tema_ids("tema 3", Estado::Ativo, &[]),
        ];
        // top-1 = c0 (faturas is directly asked) -> c1 (deploy)
        // still leaves
        let p = vec![claim("c0"), claim("c1"), claim("c9")];
        let (p2, _) = focus_filter(&p, &[], &temas);
        assert_eq!(
            p2.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            vec!["c0", "c9"]
        );
    }

    // ----- the association (the topic is discovered by its questions) -----
    #[test]
    fn associate_acresce_as_claims_selecionadas_ao_ativo() {
        let mut t = vec![tema("faturas", Estado::Ativo, 0)];
        let ids = vec!["c1".into(), "c2".into(), "c1".into()];
        assert!(associate(&mut t, &ids), "it changed");
        assert_eq!(t[0].claims, vec!["c1", "c2"], "dedup");
        // the second call with the same ids = no change (no save)
        assert!(!associate(&mut t, &ids));
        // no active topic = no change
        let mut t2 = vec![tema("a", Estado::Estacionado, 0)];
        assert!(!associate(&mut t2, &ids));
    }

    #[test]
    fn associate_respeita_o_cap() {
        let mut t = vec![Tema {
            titulo: "x".into(),
            estado: Estado::Ativo,
            claims: (0..MAX_CLAIMS_TEMA).map(|i| format!("c{i}")).collect(),
        }];
        assert!(!associate(&mut t, &["nova".into()]), "the cap holds");
        assert_eq!(t[0].claims.len(), MAX_CLAIMS_TEMA);
    }
}
