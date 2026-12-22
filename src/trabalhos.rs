//! 5.68: the parallel WORKS registry (per project).
//!
//! The user works on several fronts in parallel (MEASURED 2026-12-22:
//! the nous web-door was being built while the user tested the Lysis
//! TUI; and "uma maior com subtarefas" — the user's words). The
//! failure it fixes: "consegues continuar???" was answered with "nao
//! sei" — the work's goal only lived in the RAW (already archived
//! out of the conversation window) and in doxa claims that the LITE
//! follow-up's window (top claims, 5k chars) did not surface.
//!
//! The registry keeps each project's works (the work goals): what
//! they are, their state, and the current notes. It is control data
//! like the topics (5.58), but PER PROJECT (not per conversation):
//! it survives /novo, restarts, and days. It is ALWAYS injected into
//! the context (a TIER 1 section, outside the RAG): "continuar" is
//! topically empty — relevance cannot select the task, the task must
//! be structurally present.
//!
//! States: EmCurso (in progress — several at once is the point),
//! Estacionado (the user moved on; it comes back), Concluido (done).
//! Subtasks: `parte_de` = the parent's id.
//!
//! The registry's claim NEVER enters the RAG: it is excluded from
//! alive/select/expansion (the same rule as topico/route/requisito).

use crate::graph::{Claim, ClaimDraft, Graph};
use crate::text::norm_pt;

/// the registry's cap per project (oldest Concluido is evicted first)
pub const MAX_TRABALHOS: usize = 20;
/// the work's notes: the state of the work (what is done, what is
/// missing, the current obstacle) — capped so one work cannot eat
/// the context
pub const MAX_NOTAS: usize = 500;
/// the work's title: short (it is injected on every ask)
pub const MAX_TITULO: usize = 80;
/// the global section (no CWD): the compact lines, capped
pub const MAX_GLOBAL_LINHAS: usize = 8;

/// The three states of a work
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Estado {
    EmCurso,
    Estacionado,
    Concluido,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trabalho {
    /// "tr-<8hex>" — stable per (project, title, birth)
    pub id: String,
    pub titulo: String,
    pub estado: Estado,
    /// the parent's id (a subtask of the bigger work)
    pub parte_de: Option<String>,
    /// the birth (unix ts)
    pub desde: i64,
    /// the last update (unix ts)
    pub atualizado: i64,
    /// the state of the work (kept by the model: what is done, what
    /// is missing, the current obstacle)
    pub notas: String,
}

/// The deterministic id of a project's registry:
/// trabalho-<12hex(sha256(cwd_norm))> — idempotent per project
pub fn registry_id(cwd: &str) -> String {
    format!(
        "trabalho-{}",
        &crate::embed::sha256_hex(&crate::daemon::cwd_norm(cwd))[..12]
    )
}

/// The work's id (stable for the same project + title + birth):
/// tr-<8hex>
pub fn novo_id(cwd: &str, titulo: &str, ts: i64) -> String {
    let h = crate::embed::sha256_hex(&format!(
        "{}|{}|{}",
        crate::daemon::cwd_norm(cwd),
        norm_pt(titulo),
        ts
    ));
    format!("tr-{}", &h[..8])
}

pub fn estado_str(e: Estado) -> &'static str {
    match e {
        Estado::EmCurso => "em_curso",
        Estado::Estacionado => "estacionado",
        Estado::Concluido => "concluido",
    }
}

pub fn estado_parse(s: &str) -> Option<Estado> {
    match s {
        "em_curso" | "emcurso" | "ativo" | "active" => Some(Estado::EmCurso),
        "estacionado" | "paused" => Some(Estado::Estacionado),
        "concluido" | "done" => Some(Estado::Concluido),
        _ => None,
    }
}

/// The works of a project (empty = no registry yet). Fail-soft: any
/// error reads as empty (the behavior without the registry)
pub fn load(g: &Graph, cwd: &str) -> Vec<Trabalho> {
    let c = match g.claim(&registry_id(cwd)) {
        Ok(Some(c)) if c.kind == crate::graph::TRABALHO_KIND => c,
        _ => return Vec::new(),
    };
    let j: serde_json::Value =
        serde_json::from_str(&c.attrs).unwrap_or(serde_json::json!({}));
    j.get("trabalhos")
        .and_then(|t| t.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    let estado = match t.get("estado")?.as_str()? {
                        "em_curso" => Estado::EmCurso,
                        "estacionado" => Estado::Estacionado,
                        "concluido" => Estado::Concluido,
                        _ => return None,
                    };
                    Some(Trabalho {
                        id: t.get("id")?.as_str()?.to_string(),
                        titulo: t.get("titulo")?.as_str()?.to_string(),
                        estado,
                        parte_de: t
                            .get("parte_de")
                            .and_then(|p| p.as_str())
                            .map(String::from),
                        desde: t.get("desde").and_then(|d| d.as_i64()).unwrap_or(0),
                        atualizado: t
                            .get("atualizado")
                            .and_then(|d| d.as_i64())
                            .unwrap_or(0),
                        notas: t
                            .get("notas")
                            .and_then(|n| n.as_str())
                            .unwrap_or_default()
                            .to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Store the registry (idempotent: the same id, delete + create —
/// the same pattern as the topics). Empty = the registry is
/// destroyed (the project goes back to no works)
pub fn save(g: &Graph, cwd: &str, works: &[Trabalho]) -> anyhow::Result<()> {
    let id = registry_id(cwd);
    if works.is_empty() {
        if g.claim(&id)?.is_some() {
            g.delete_claim(&id)?;
        }
        return Ok(());
    }
    let mut arr: Vec<serde_json::Value> = Vec::with_capacity(works.len());
    for t in works {
        arr.push(serde_json::json!({
            "id": t.id,
            "titulo": t.titulo,
            "estado": estado_str(t.estado),
            "parte_de": t.parte_de,
            "desde": t.desde,
            "atualizado": t.atualizado,
            "notas": t.notas,
        }));
    }
    let attrs = serde_json::json!({ "cwd": cwd, "trabalhos": arr }).to_string();
    let texto = format!(
        "Trabalhos de {cwd}: {} ({} em curso, {} estacionado(s), {} concluido(s))",
        works.len(),
        works.iter().filter(|t| t.estado == Estado::EmCurso).count(),
        works.iter().filter(|t| t.estado == Estado::Estacionado).count(),
        works.iter().filter(|t| t.estado == Estado::Concluido).count(),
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
        kind: crate::graph::TRABALHO_KIND.to_string(),
        sensitivity: "public".to_string(),
        attrs,
        event_time: 0,
    };
    g.create_claim(&id, &draft)?;
    Ok(())
}

/// The projects' registries (cwd -> works), from an already-loaded
/// claims slice (the caller has the list: no second query). Only the
/// registries with at least one work come back
pub fn listar_todos(claims: &[Claim]) -> Vec<(String, Vec<Trabalho>)> {
    let mut out: Vec<(String, Vec<Trabalho>)> = Vec::new();
    for c in claims.iter().filter(|c| c.kind == crate::graph::TRABALHO_KIND) {
        let j: serde_json::Value =
            serde_json::from_str(&c.attrs).unwrap_or(serde_json::json!({}));
        let cwd = match j.get("cwd").and_then(|x| x.as_str()) {
            Some(s) if !s.trim().is_empty() => s.to_string(),
            _ => continue,
        };
        let works: Vec<Trabalho> = j
            .get("trabalhos")
            .and_then(|t| t.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|t| {
                        let estado = match t.get("estado")?.as_str()? {
                            "em_curso" => Estado::EmCurso,
                            "estacionado" => Estado::Estacionado,
                            "concluido" => Estado::Concluido,
                            _ => return None,
                        };
                        Some(Trabalho {
                            id: t.get("id")?.as_str()?.to_string(),
                            titulo: t.get("titulo")?.as_str()?.to_string(),
                            estado,
                            parte_de: t
                                .get("parte_de")
                                .and_then(|p| p.as_str())
                                .map(String::from),
                            desde: t.get("desde").and_then(|d| d.as_i64()).unwrap_or(0),
                            atualizado: t
                                .get("atualizado")
                                .and_then(|d| d.as_i64())
                                .unwrap_or(0),
                            notas: t
                                .get("notas")
                                .and_then(|n| n.as_str())
                                .unwrap_or_default()
                                .to_string(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        if !works.is_empty() {
            out.push((cwd, works));
        }
    }
    out
}

/// Add a new work. Unlike the topics (a conversation has ONE active
/// topic), a project has N works EmCurso at the same time — this is
/// the point: the fronts are parallel. The cap evicts the oldest
/// Concluido first, then the oldest Estacionado. Returns the
/// transition (for the log) or an error description
pub fn novo(
    works: &mut Vec<Trabalho>,
    id: &str,
    titulo: &str,
    parte_de: Option<&str>,
    notas: &str,
    ts: i64,
) -> Result<String, String> {
    if titulo.trim().is_empty() {
        return Err("o titulo nao pode ser vazio".to_string());
    }
    if titulo.chars().count() > MAX_TITULO {
        return Err(format!(
            "o titulo tem {} caracteres (o cap e {MAX_TITULO})",
            titulo.chars().count()
        ));
    }
    if works.iter().any(|t| t.id == id) {
        return Err(format!("ja existe um trabalho {id}"));
    }
    if let Some(p) = parte_de {
        if !works.iter().any(|t| t.id == p) {
            return Err(format!("parte_de {p} nao existe neste projeto"));
        }
    }
    while works.len() >= MAX_TRABALHOS {
        // the oldest Concluido first, then the oldest Estacionado
        let i = works
            .iter()
            .enumerate()
            .filter(|&(_, t)| t.estado != Estado::EmCurso)
            .min_by_key(|&(_, t)| {
                (
                    match t.estado {
                        Estado::Concluido => 0,
                        _ => 1,
                    },
                    t.atualizado,
                )
            })
            .map(|(i, _)| i);
        let Some(i) = i else {
            return Err("o projeto tem so trabalhos em curso e atingiu o cap".to_string());
        };
        works.remove(i);
    }
    works.push(Trabalho {
        id: id.to_string(),
        titulo: titulo.trim().to_string(),
        estado: Estado::EmCurso,
        parte_de: parte_de.map(String::from),
        desde: ts,
        atualizado: ts,
        notas: notas.chars().take(MAX_NOTAS).collect(),
    });
    Ok(format!("novo trabalho {id}: {}", works.last().unwrap().titulo))
}

/// Change a work's state. Returns the transition (for the log) or an
/// error description
pub fn set_estado(
    works: &mut [Trabalho],
    id: &str,
    estado: Estado,
    ts: i64,
) -> Result<String, String> {
    let t = works
        .iter_mut()
        .find(|t| t.id == id)
        .ok_or_else(|| format!("trabalho {id} nao existe neste projeto"))?;
    let antes = estado_str(t.estado);
    t.estado = estado;
    t.atualizado = ts;
    Ok(format!(
        "trabalho {id}: {antes} -> {}",
        estado_str(t.estado)
    ))
}

/// Update a work's notes (the state of the work). Returns the
/// transition (for the log) or an error description
pub fn set_notas(
    works: &mut [Trabalho],
    id: &str,
    notas: &str,
    ts: i64,
) -> Result<String, String> {
    if notas.trim().is_empty() {
        return Err("as notas nao podem ser vazias".to_string());
    }
    let t = works
        .iter_mut()
        .find(|t| t.id == id)
        .ok_or_else(|| format!("trabalho {id} nao existe neste projeto"))?;
    if notas.chars().count() > MAX_NOTAS {
        return Err(format!(
            "as notas tem {} caracteres (o cap e {MAX_NOTAS})",
            notas.chars().count()
        ));
    }
    t.notas = notas.trim().to_string();
    t.atualizado = ts;
    Ok(format!("trabalho {id}: notas atualizadas"))
}

/// A short date (the section's lines): 12-22 (day-month)
fn curta(ts: i64) -> String {
    if ts <= 0 {
        return String::from("?");
    }
    let dt = std::time::SystemTime::UNIX_EPOCH
        .checked_add(std::time::Duration::from_secs(ts as u64))
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| {
            // a civil date from seconds (no external crate: the days
            // from the epoch, then the civil calendar)
            let days = d.as_secs() / 86400;
            let (_y, m, dd) = civil_from_days(days as i64);
            format!("{dd:02}-{m:02}")
        });
    dt.unwrap_or_else(|| String::from("?"))
}

/// the civil calendar (the standard days-from-civil inverse)
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// The injected section. `cwd` Some = the project's works (the TUI:
/// the fronts of THIS project, with the subtasks nested and the
/// notes); None = the global compact (the web/phone/oracle: one line
/// per EmCurso across ALL projects — the user's parallel reality).
/// Empty string = nothing to inject (no works anywhere)
pub fn seccao(cwd: Option<&str>, todos: &[(String, Vec<Trabalho>)]) -> String {
    match cwd {
        Some(c) => {
            let cn = crate::daemon::cwd_norm(c);
            let Some((proj, works)) = todos
                .iter()
                .find(|(pc, _)| crate::daemon::cwd_norm(pc) == cn)
            else {
                return String::new();
            };
            let em_curso: Vec<&Trabalho> = works
                .iter()
                .filter(|t| t.estado == Estado::EmCurso)
                .collect();
            let est: Vec<&Trabalho> = works
                .iter()
                .filter(|t| t.estado == Estado::Estacionado)
                .collect();
            if em_curso.is_empty() && est.is_empty() {
                return String::new();
            }
            let mut s = format!(
                "\n### TRABALHOS (projeto {} — as frentes em paralelo do user)\n",
                leaf(proj)
            );
            s.push_str(
                "O user trata de varias frentes ao mesmo tempo (algumas com \
subtarefas). Estas sao as frentes deste projeto e onde estao: usa-as \
sempre que o user diga 'continuar', 'o que falta' ou perguntar o que \
estamos a fazer — a resposta e a acao sobre a frente, nao 'nao sei'. \
Quando o user declarar um objectivo de trabalho novo, regista-o com a \
tool 'trabalho' (op novo, titulo curto + notas com o estado); quando o \
trabalho avanca, actualiza as notas (op notas); quando termina, \
op estado concluido. Nao repitas a lista na resposta.\n",
            );
            for t in &em_curso {
                let sub: Vec<&Trabalho> = works
                    .iter()
                    .filter(|x| x.parte_de.as_deref() == Some(t.id.as_str()))
                    .collect();
                s.push_str(&format!(
                    "- [{}] {} (em curso, desde {})\n",
                    t.id,
                    t.titulo,
                    curta(t.desde)
                ));
                if !t.notas.is_empty() {
                    s.push_str(&format!("  notas: {}\n", t.notas));
                }
                for st in &sub {
                    s.push_str(&format!(
                        "  - [{}] {} ({})\n",
                        st.id,
                        st.titulo,
                        estado_str(st.estado)
                    ));
                    if !st.notas.is_empty() {
                        s.push_str(&format!("    notas: {}\n", st.notas));
                    }
                }
            }
            if !est.is_empty() {
                s.push_str(&format!(
                    "estacionados: {}\n",
                    est.iter()
                        .map(|t| format!("[{}] {}", t.id, t.titulo))
                        .collect::<Vec<_>>()
                        .join("; ")
                ));
            }
            s
        }
        None => {
            let mut linhas: Vec<String> = Vec::new();
            for (proj, works) in todos {
                for t in works.iter().filter(|t| t.estado == Estado::EmCurso) {
                    if linhas.len() >= MAX_GLOBAL_LINHAS {
                        break;
                    }
                    linhas.push(format!(
                        "- [{}] {} ({})",
                        leaf(proj),
                        t.titulo,
                        t.id
                    ));
                }
            }
            if linhas.is_empty() {
                return String::new();
            }
            let mut s = String::from(
                "\n### TRABALHOS ACTIVOS (todos os projetos)\nO user trata de \
varias frentes em paralelo; para o detalhe de uma frente, a conversa \
desse projeto tem as notas (registadas com a tool 'trabalho').\n",
            );
            s.push_str(&linhas.join("\n"));
            s.push('\n');
            s
        }
    }
}

/// The RAG anchor of a continuation (5.68): the project's works
/// (titles + notes, registry order, Concluido out) become the
/// retrieval's query — "continuar" has no topical signal of its
/// own, the works have it. None = no anchor (the question goes as
/// it is). Compact: the query feeds the hybrid scorer
pub fn ancora_rag(works: &[Trabalho], max: usize) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for t in works
        .iter()
        .filter(|t| t.estado != Estado::Concluido)
    {
        parts.push(t.titulo.clone());
        if !t.notas.is_empty() {
            parts.push(t.notas.chars().take(80).collect());
        }
    }
    let s = parts.join("; ");
    if s.trim().is_empty() {
        return None;
    }
    Some(s.chars().take(max).collect())
}

/// The project's leaf (the section's header): "C:/a/Lysis" -> "Lysis"
fn leaf(cwd: &str) -> String {
    cwd.trim_end_matches('/')
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(cwd)
        .to_string()
}

/// 5.68: a CONTINUATION ask — the short follow-up that needs the
/// FULL memory (not the LITE window): the user asks to continue, to
/// resume, or where the work stands. Before 5.68 these went LITE
/// (top claims, 5k) and the work's goal (archived out of the
/// conversation + outside the top claims) was invisible — MEASURED
/// 2026-12-22: "consegues continuar agora ???" -> "nao sei". Pure
/// and testable; the cost of a false positive is the context size
/// (full memory), never correctness
pub fn is_continuation(q: &str) -> bool {
    const MAX: usize = 80;
    let n = norm_pt(q.trim());
    if n.is_empty() || n.chars().count() > MAX {
        return false;
    }
    // the topic's own moves (park/resume/close) are work-management:
    // they need the full memory too
    if crate::topics::detect(q).is_some() {
        return true;
    }
    const W: &[&str] = &[
        "continuar",
        "continua",
        "retomar",
        "prosseguir",
        "o que falta",
        "que falta",
        "sabes o que",
        "estamos a fazer",
        "onde ficou",
        "anda bem",
    ];
    W.iter().any(|w| n.contains(w))
}

#[cfg(test)]
mod tests {
    use super::*;

    static TMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn temp_graph() -> (std::path::PathBuf, Graph) {
        let n = TMP.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let d = std::env::temp_dir()
            .join(format!("nous-trab-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&d).ok();
        let p = d.join("g.rl");
        let g = Graph::open(p.to_str().unwrap()).expect("open");
        (d, g)
    }

    fn work(id: &str, titulo: &str, estado: Estado, parte_de: Option<&str>) -> Trabalho {
        Trabalho {
            id: id.to_string(),
            titulo: titulo.to_string(),
            estado,
            parte_de: parte_de.map(String::from),
            desde: 1000,
            atualizado: 1000,
            notas: String::from("notas de teste"),
        }
    }

    #[test]
    fn registry_roundtrip_e_idempotente() {
        let (d, g) = temp_graph();
        let cwd = r"C:\Users\x\source\Lysis";
        assert!(load(&g, cwd).is_empty(), "fresh = empty");
        let works = vec![
            work("tr-1", "resolver o CI do API", Estado::EmCurso, None),
            work("tr-2", "ficheiros de config", Estado::EmCurso, Some("tr-1")),
            work("tr-3", "antiga", Estado::Concluido, None),
        ];
        save(&g, cwd, &works).expect("save");
        save(&g, cwd, &works).expect("save idempotente");
        let l = load(&g, cwd);
        assert_eq!(l.len(), 3);
        assert_eq!(l[0].id, "tr-1");
        assert_eq!(l[1].parte_de.as_deref(), Some("tr-1"));
        assert_eq!(l[2].estado, Estado::Concluido);
        assert_eq!(l[0].notas, "notas de teste");
        // another project is independent
        assert!(load(&g, r"C:\Users\x\outra").is_empty());
        // the claim carries the kind marker (the RAG's filter reads it)
        let c = g.claim(&registry_id(cwd)).unwrap().expect("registry claim");
        assert_eq!(c.kind, crate::graph::TRABALHO_KIND);
        // empty = the registry is destroyed
        save(&g, cwd, &[]).expect("destroy");
        assert!(load(&g, cwd).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn cwd_norm_une_as_formas_do_caminho() {
        assert_eq!(
            registry_id(r"C:\a\b\Lysis"),
            registry_id("c:/a/b/lysis/"),
            "a mesma pasta, escrita de outro modo = o mesmo registo"
        );
    }

    // ----- the parallel reality: several EmCurso at once -----
    #[test]
    fn varios_em_curso_ao_mesmo_tempo() {
        let mut w: Vec<Trabalho> = Vec::new();
        for (i, t) in ["CI do API", "login web", "pagina de relatorios"].iter().enumerate() {
            let id = format!("tr-{i}");
            assert!(novo(&mut w, &id, t, None, "estado inicial", 1000 + i as i64).is_ok());
        }
        assert_eq!(
            w.iter().filter(|t| t.estado == Estado::EmCurso).count(),
            3,
            "as frentes sao paralelas: nenhuma estaciona a outra"
        );
    }

    #[test]
    fn subtask_exige_o_pai_e_herdando_o_projeto() {
        let mut w: Vec<Trabalho> = Vec::new();
        novo(&mut w, "tr-1", "obra grande", None, "", 1000).unwrap();
        assert!(novo(&mut w, "tr-2", "sub", Some("tr-1"), "", 1001).is_ok());
        // the parent must exist
        assert!(novo(&mut w, "tr-3", "sub2", Some("nao-existe"), "", 1002).is_err());
        // duplicates are refused
        assert!(novo(&mut w, "tr-1", "outra", None, "", 1003).is_err());
        // the title's cap
        assert!(novo(&mut w, "tr-9", &"x".repeat(MAX_TITULO + 1), None, "", 1004).is_err());
    }

    #[test]
    fn o_cap_evicta_o_concluido_mais_antigo() {
        let mut w: Vec<Trabalho> = Vec::new();
        for i in 0..MAX_TRABALHOS {
            let id = format!("tr-{i}");
            novo(&mut w, &id, &format!("t{i}"), None, "", i as i64).unwrap();
        }
        // close the first two (they become evictable)
        set_estado(&mut w, "tr-0", Estado::Concluido, 9000).unwrap();
        set_estado(&mut w, "tr-1", Estado::Concluido, 9001).unwrap();
        // a new one evicts tr-0 (the oldest concluido)
        assert!(novo(&mut w, "tr-novo", "novo", None, "", 9002).is_ok());
        assert_eq!(w.len(), MAX_TRABALHOS);
        assert!(!w.iter().any(|t| t.id == "tr-0"));
        assert!(w.iter().any(|t| t.id == "tr-1"));
        // all EmCurso and at the cap = no room (the error is honest)
        let mut w2: Vec<Trabalho> = Vec::new();
        for i in 0..MAX_TRABALHOS {
            let id = format!("a-{i}");
            novo(&mut w2, &id, &format!("t{i}"), None, "", i as i64).unwrap();
        }
        assert!(novo(&mut w2, "b", "b", None, "", 99).is_err());
    }

    #[test]
    fn estado_e_notas() {
        let mut w = vec![work("tr-1", "t", Estado::EmCurso, None)];
        let d = set_estado(&mut w, "tr-1", Estado::Estacionado, 2000).unwrap();
        assert!(d.contains("em_curso -> estacionado"), "{d}");
        assert!(set_estado(&mut w, "nao", Estado::EmCurso, 2000).is_err());
        let d = set_notas(&mut w, "tr-1", "fase 2: falta o deploy", 2001).unwrap();
        assert!(d.contains("notas"), "{d}");
        assert_eq!(w[0].notas, "fase 2: falta o deploy");
        assert!(set_notas(&mut w, "tr-1", "  ", 2002).is_err(), "vazio");
        assert!(set_notas(&mut w, "tr-1", &"x".repeat(MAX_NOTAS + 1), 2002).is_err());
    }

    // ----- the section (what enters the context) -----
    #[test]
    fn seccao_do_projeto_tem_as_frentes_e_as_subtarefas() {
        let todos = vec![(
            r"C:\x\Lysis".to_string(),
            vec![
                work("tr-1", "resolver o CI do API", Estado::EmCurso, None),
                work("tr-2", "regenerar o package-lock", Estado::EmCurso, Some("tr-1")),
                work("tr-3", "antiga", Estado::Estacionado, None),
                work("tr-4", "feita", Estado::Concluido, None),
            ],
        )];
        let s = seccao(Some(r"C:\x\Lysis"), &todos);
        assert!(s.contains("### TRABALHOS (projeto Lysis"), "{s}");
        assert!(s.contains("[tr-1] resolver o CI do API"), "{s}");
        assert!(s.contains("notas: notas de teste"), "{s}");
        // the subtask is nested under the parent
        let i1 = s.find("[tr-1]").unwrap();
        let i2 = s.find("[tr-2]").unwrap();
        assert!(i1 < i2 && s[i1..i2].contains('\n'), "a subtares vem depois do pai");
        // the parked one is a hint; the concluido does not enter
        assert!(s.contains("estacionados: [tr-3] antiga"), "{s}");
        assert!(!s.contains("[tr-4]"), "o concluido fica fora");
        // the instruction rides with the section (always visible)
        assert!(s.contains("tool 'trabalho'"), "{s}");
    }

    #[test]
    fn seccao_global_e_a_realidade_paralela() {
        let todos = vec![
            (
                r"C:\x\Lysis".to_string(),
                vec![work("tr-1", "CI do API", Estado::EmCurso, None)],
            ),
            (
                r"C:\x\nous".to_string(),
                vec![
                    work("tr-2", "login web", Estado::EmCurso, None),
                    work("tr-3", "antigo", Estado::Concluido, None),
                ],
            ),
        ];
        let s = seccao(None, &todos);
        assert!(s.contains("### TRABALHOS ACTIVOS (todos os projetos)"), "{s}");
        assert!(s.contains("[Lysis] CI do API (tr-1)"), "{s}");
        assert!(s.contains("[nous] login web (tr-2)"), "{s}");
        assert!(!s.contains("antigo"), "o concluido fica fora do global");
        // nothing anywhere = nothing injected
        assert!(seccao(None, &[]).is_empty());
        // the project has only concluidos = nothing injected
        let t2 = vec![(
            r"C:\x\Lysis".to_string(),
            vec![work("tr-9", "feita", Estado::Concluido, None)],
        )];
        assert!(seccao(Some(r"C:\x\Lysis"), &t2).is_empty());
        // the cwd's form does not matter (norm)
        assert!(!seccao(Some("c:/x/lysis/"), &todos).is_empty());
    }

    // ----- the continuation detector -----
    #[test]
    fn continuacao_as_frases_medidas_do_furo() {
        // the exact phrases of the measured failure (2026-12-22)
        assert!(is_continuation("consegues continuar agora ???"));
        assert!(is_continuation("sabes o que estamos a tentar resolver, certo ???"));
        assert!(is_continuation("continua"));
        assert!(is_continuation("o que falta para o deploy?"));
        assert!(is_continuation("onde ficou isso?"));
        assert!(is_continuation("Voltamos ao modulo de faturas"));
    }

    #[test]
    fn continuacao_negativos() {
        // ordinary asks are not continuations (they keep the LITE
        // economy)
        assert!(!is_continuation("qual e a capital da portugal?"));
        assert!(!is_continuation("faz uma tabela com 20 linhas"));
        assert!(!is_continuation("o que e um hash?"));
        // long messages are not (the follow-up's own guard)
        assert!(!is_continuation(&format!(
            "continuar {}",
            "x".repeat(200)
        )));
        // empty
        assert!(!is_continuation(""));
    }

    #[test]
    fn estado_parse_varias_formas() {
        assert_eq!(estado_parse("em_curso"), Some(Estado::EmCurso));
        assert_eq!(estado_parse("estacionado"), Some(Estado::Estacionado));
        assert_eq!(estado_parse("concluido"), Some(Estado::Concluido));
        assert_eq!(estado_parse("nada"), None);
    }

    #[test]
    fn listar_todos_so_com_works() {
        let (d, g) = temp_graph();
        save(&g, r"C:\a", &[work("tr-1", "t", Estado::EmCurso, None)]).unwrap();
        save(&g, r"C:\b", &[]).unwrap(); // destroyed
        let claims = g.list_claims(1000).unwrap();
        let t = listar_todos(&claims);
        assert_eq!(t.len(), 1, "so o projeto com works");
        assert_eq!(t[0].0, r"C:\a");
        assert_eq!(t[0].1.len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }
}
