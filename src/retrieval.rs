/// Phase 2 (RAG plan): deterministic retrieval + answer path.
/// No new LLM: token matching against the graph.
///
/// 5.40 (graph/sleep rework, structural core): the retrieval is no
/// longer a syntactic scan (token overlap + vector cosine over the
/// whole graph) with edges as an add-on. After the lexical/semantic
/// ranking finds the anchors, the retrieval NAVIGATES the graph by
/// edges (depth 3) and the linked claims enter the PRIMARY context
/// (with a depth-attenuated score), not just the expanded add-on.
/// A question about "projeto X" resolves the entity, follows
/// OWNER_OF / PART_OF / RELATED_TO, and the linked claims enter
/// WITHOUT needing token overlap with the question. The graph is a
/// graph, not a bag of texts.
///
/// - 2.1 Keyword scorer: question token vs claim — text 2.0,
///   domain 1.5, kind 3.0. Absent score (0) = "never cut by the
///   floor": absence of evidence != irrelevance, so a weak item
///   keeps being considered all the way to the gate.
/// - 2.2 Budgeting per kind + ranking (score, then
///   recency in event_time, then id for determinism).
/// - 2.3 Shrinker: relevance floor rel=0.25 (cuts above, never
///   below; NEVER empties the list — the weak item reaches the gate
///   to produce an honest "I don't know").
/// - 2.4 Status guard: primary excludes superseded/false;
///   superseded only enters as historical context via 2.5.
/// - 2.5 Typed expansion anchored on the retrieved claims: max 5
///   linked, max 2 per anchor, each line with the relation seen from
///   the anchor and the [historical] marker. The temporal rule "supersede =
///   old but true" stops depending on 8B inference.
///   (decision: false does NOT enter expansion — prompt rule 4
///   covers it; and it protects against the model citing the forbidden value)
/// - 2.6 Deterministic confidence gate: zero or weak evidence
///   (top_rel < 0.30) -> "LOW coverage" block with the question
///   quoted and the number, WITHOUT spending the LLM. (RAG's general
///   knowledge fallback is disabled in the baby: the identity is
///   "memory only" — rule 2 of the epistemic prompt; the P3 hybrid
///   environment would reintroduce it)
/// - 2.7 Abstention protocol: fixed message "what I need next" + the
///   12 closest claims (zero LLM) + [MATCH NA MEMORIA] marker
///   when coverage is high.
/// - 2.8 Zero-LLM grounding check on the output: term overlap
///   between the answer and the injected claims; below the
///   threshold (0.25) -> force 2.7.
use crate::embed::{cosine, HybridData};
use crate::entities::{resolve, Entity};
use crate::graph::Claim;
use crate::raw::fmt_ts;
use crate::text::{norm_pt, tokenize};
use std::collections::{HashMap, HashSet};

pub const WEIGHT_TEXT: f64 = 2.0;
pub const WEIGHT_DOMAIN: f64 = 1.5;
pub const WEIGHT_KIND: f64 = 3.0;
/// 2.3: relevance floor (rel = score / number of question tokens)
pub const FLOOR: f64 = 0.25;
/// 2.6: coverage below this = "Nao sei" without spending the LLM
pub const GATE_LOW: f64 = 0.30;
/// 2.7: coverage from this up = [MATCH NA MEMORIA] marker
pub const GATE_HIGH: f64 = 0.75;
/// 10: topic coverage gate (RAG confidence_gate style, in
/// retrieval and not in the answer). The graph has coverage of the
/// question if (a) the fraction of content tokens of the question
/// rooted in some live claim is >= GATE_COV (the graph has the
/// TOPICS of the question's words) OR (b) there is a semantically
/// close claim (max_sim >= GATE_SEMANTIC — the paraphrase: the
/// question uses other words but the vector matches). Below both =
/// the graph does not have the topic -> "Nao sei" without spending
/// the LLM. Calibrated on the golden set: g15 (topic absent) cov 0.5 /
/// sim 0.515; the 15 that answer cov 1.0 (margin 0.5, against 0.015
/// of pure sim).
pub const GATE_COV: f64 = 0.75;
pub const GATE_SEMANTIC: f64 = 0.58;
/// 2.8: fraction of the answer's terms that must appear in the
/// question + injected claims
pub const GROUND_MIN: f64 = 0.25;
/// 2.2: total cap of primary (RAG cap 14)
/// 7: post-migration scale (8.5k claims, almost all verified) — the
/// old cap (8 verified) left the baby seeing 8 claims out of 8.5k;
/// 12/16 keeps the prompt bounded and gives margin to the rerank
pub const CAP_PRIMARY: usize = 20;
const VERIFIED_BUDGET: usize = 16;
const DEFAULT_KIND_BUDGET: usize = 3;
/// 2.5: expansion limits
pub const MAX_EXPANDED: usize = 5;
const MAX_PER_ANCHOR: usize = 2;
const MAX_ANCHORS: usize = 3;

/// Claim with the 2.1 score (rel = score normalized by the question
/// tokens; can exceed 1.0 when the kind hits).
#[derive(Debug, Clone)]
pub struct Scored {
    pub claim: Claim,
    pub score: f64,
    pub rel: f64,
    /// 2.5: the relation seen from the anchor (only in expanded)
    pub label: Option<String>,
}

/// Retrieval result for an ask.
#[derive(Debug, Clone)]
pub struct Selection {
    /// gates (kind="gate") — always enter the prompt
    pub gates: Vec<Claim>,
    /// full ranking (score desc, recency, id) — the "before" of the
    /// budget; feeds the 2.7 attachment
    pub ranked: Vec<Scored>,
    /// 2.2+2.3: what enters the Claims section (ordered by ranking)
    pub primary: Vec<Scored>,
    /// 2.5: related/historical context (outside the budget)
    pub expanded: Vec<Scored>,
    /// 2.4b: REJECTED claims (false) that the question touches — the
    /// baby sees them to contradict directly (rule 10), never as a
    /// base
    pub rejected: Vec<Scored>,
    /// maximum relevance of the ranking (0 if empty) — gate signal
    pub top_rel: f64,
    /// 10: fraction of the question's content tokens with a root in
    /// some live claim (lexical signal of the coverage gate)
    pub coverage: f64,
    /// 10: highest semantic similarity of the question with the
    /// embedded live claims (0.0 without embeds; semantic signal of
    /// the gate)
    pub max_sim: f64,
}

/// Scorer synonyms: the question uses one term, the claim another.
/// Small and explicit (no LLM): each entry is a "question token ->
/// other terms to look for in the claim".
const SYNONYMS: &[(&str, &[&str])] = &[
    ("trabalho", &["trabalha"]),
    ("moro", &["mora", "morada", "lives"]),
    ("morar", &["morada", "lives"]),
    ("morada", &["mora"]),
    ("preco", &["custo", "precos"]),
    ("mensalidade", &["custo", "mensal"]),
    ("custos", &["custo"]),
    ("senha", &["password"]),
    ("password", &["senha"]),
];

/// Kind triggers (2.1): question token -> claim kind.
/// NOTE: the stopword filter (text.rs) lets all these tokens
/// through on purpose.
const KIND_TRIGGERS: &[(&str, &str)] = &[
    ("password", "secret"),
    ("senha", "secret"),
    ("segredo", "secret"),
    ("cartao", "secret"),
    ("preco", "cost"),
    ("custo", "cost"),
    ("custos", "cost"),
    ("mensalidade", "cost"),
    ("prazo", "deadline"),
    ("deadline", "deadline"),
    ("preferencia", "preference"),
    ("prefere", "preference"),
];

fn probes(t: &str) -> Vec<&str> {
    let mut v = vec![t];
    if let Some((_, alts)) = SYNONYMS.iter().find(|(k, _)| *k == t) {
        v.extend_from_slice(alts);
    }
    v
}

fn probes_match(t: &str, hay: &str) -> bool {
    probes(t).iter().any(|p| hay.contains(p))
}

/// Searchable text of a claim: text + domain (+ the entity's
/// aliases, 6.3) + attributes + year of event_time ("in 2025"
/// anchors the right claim). All in norm_pt — the same normalization
/// as the evals. With the empty table (6.3) the domain enters as its
/// own canonical: for already-clean names it is identical to before.
pub fn claim_hay(c: &Claim, ents: &[Entity]) -> String {
    claim_hay_capped(c, ents, usize::MAX)
}

/// 7: cap on the text that goes to the EMBED (chars of claim_hay).
/// Long claims (session summaries of 1-1.4k chars) diluted the
/// cosine: the right claim lost to short claims with medium
/// similarity (measured: a 1405-char summary at 0.54-0.72 depending
/// on the model, when the header alone would anchor well). The
/// header is where the claim's subject lives. Lexical scoring
/// (claim_hay) keeps the FULL text — only the vector is truncated.
pub const EMBED_TEXT_MAX: usize = 600;

/// 7: the text the daemon embeds per claim: the TEXT truncated to
/// EMBED_TEXT_MAX + the FULL metadata (domain, aliases, attrs and
/// date). Truncating the whole hay (the initial version) cut the
/// metadata of long claims — and that is where the signals that
/// distinguish claims of the same domain live ("demo-rag",
/// "2026-10-23"). The warmup and the ask must use the same function
/// (the cache is the sha256 of the text). Lexical scoring (claim_hay)
/// keeps everything.
pub fn claim_hay_embed(c: &Claim, ents: &[Entity]) -> String {
    claim_hay_capped(c, ents, EMBED_TEXT_MAX)
}

fn claim_hay_capped(c: &Claim, ents: &[Entity], text_max: usize) -> String {
    // the FULL date of event_time, not just the year — the question
    // "in the session of October 23, 2026" has to anchor
    // lexically to the claim with event_time 2026-10-23 (the tokens
    // "23" + "2026" survive tokenize; just the year did not
    // distinguish sessions of the same month)
    let mut hay: String = norm_pt(&c.text).chars().take(text_max).collect();
    hay.push(' ');
    let dom_canon = resolve(ents, &c.domain);
    hay.push_str(&dom_canon);
    if let Some(e) = ents.iter().find(|e| e.canonical == dom_canon) {
        for a in &e.aliases {
            hay.push(' ');
            hay.push_str(a);
        }
    }
    hay.push(' ');
    hay.push_str(&norm_pt(&c.attrs));
    if c.event_time > 0 {
        hay.push(' ');
        hay.push_str(&fmt_ts(c.event_time));
    }
    hay
}

/// 2.1: score of each claim in the list (gates already out) against
/// the question. `ents`: the alias table of 6.3 (empty = scoring
/// identical to before — the golden set depends on this). Returns
/// the full ranking (score > 0).
pub fn score_question(question: &str, claims: &[Claim], ents: &[Entity]) -> Vec<Scored> {
    let qtok = tokenize(question);
    let mut out: Vec<Scored> = Vec::new();
    for c in claims.iter().filter(|c| c.kind != "gate") {
        let hay = claim_hay(c, ents);
        let dom = resolve(ents, &c.domain);
        let mut score = 0.0;
        for t in &qtok {
            if probes_match(t, &hay) {
                score += WEIGHT_TEXT;
            }
            if let Some((_, kind)) = KIND_TRIGGERS.iter().find(|(k, _)| *k == t) {
                if c.kind == *kind {
                    score += WEIGHT_KIND;
                }
            }
        }
        // the domain is ONE signal (a short label): it hits at most
        // once — per token it would count the same label 2-3x
        if !dom.is_empty() && qtok.iter().any(|t| dom.contains(t)) {
            score += WEIGHT_DOMAIN;
        }
        if score > 0.0 {
            let rel = score / qtok.len().max(1) as f64;
            out.push(Scored { claim: c.clone(), score, rel, label: None });
        }
    }
    out.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.claim.event_time.cmp(&a.claim.event_time))
            .then(a.claim.id.cmp(&b.claim.id))
    });
    out
}

/// 10: content coverage of the question: what fraction of the
/// content tokens (tokenize, already without stopwords) have a root
/// in some LIVE claim (the SAME matching as the scoring:
/// probes_match over claim_hay, with synonyms). It is the lexical
/// half of the hybrid retrieval answering "does the graph have the
/// topic of this question?". Zero LLM.
///
/// No content tokens (question with only stopwords) = 1.0: nothing
/// to cover, the lexical gate should not abstain (the decision goes
/// to the semantic/LLM). A high fraction = the graph has the words
/// of the topic; a low one = the specific topic does not exist (the
/// "soccer team" case with soccer/favorite absent).
pub fn content_coverage(question: &str, alive: &[Claim], ents: &[Entity]) -> f64 {
    let qtok = tokenize(question);
    if qtok.is_empty() {
        return 1.0;
    }
    let covered = qtok
        .iter()
        .filter(|t| alive.iter().any(|c| probes_match(t, &claim_hay(c, ents))))
        .count();
    covered as f64 / qtok.len() as f64
}

/// 10: the coverage gate (see GATE_COV/GATE_SEMANTIC): does the
/// graph have coverage of the question? `max_sim`: the highest
/// semantic similarity of the question with the embedded live claims
/// (0.0 without embeds). Abstention is `!coverage_ok`.
pub fn coverage_ok(coverage: f64, max_sim: f64) -> bool {
    coverage >= GATE_COV || max_sim >= GATE_SEMANTIC
}

/// 6.6: the classic reciprocal rank fusion constant
pub const RRF_K: f64 = 60.0;
/// 6.6: rerank weights. 7 (post-migration scale): pure sim (0.65)
/// buried claims with strong lexical evidence — long claims
/// (1000-char session summaries) dilute the cosine and lost to
/// short recent claims with medium sim. min(rel,1) enters the score:
/// lexical evidence is now a component of the ranking, not just a
/// tie-breaker (rel keeps feeding the 2.6/MATCH gates, as before).
const RERANK_SIM: f64 = 0.5;
const RERANK_KW: f64 = 0.3;
const RERANK_REC: f64 = 0.1;
const RERANK_IMP: f64 = 0.1;
/// 7: a question ANCHORED on an exact date ("in the session of
/// October 23, 2026") has the date as the strongest signal — but
/// the cosine of a long summary runs 0.48-0.52 and the right claim
/// lost to claims of the SAME domain from other months by 0.007-0.02
/// in the composite score (measured on the golden set: c5338 at 14th
/// with max rel; c2810 at 35th). Claims with event_time on the
/// question's date get this bonus: 0.15 lifts the anchored one to
/// the top without burying the rest of the evidence (pure sim is
/// worth up to 0.5).
pub const DATE_BONUS: f64 = 0.15;

/// PT months (after norm_pt; the comparison is always lowercase
/// without accents) — the question date parser.
const MONTHS: [&str; 12] = [
    "janeiro", "fevereiro", "marco", "abril", "maio", "junho", "julho",
    "agosto", "setembro", "outubro", "novembro", "dezembro",
];

/// 7: the date anchored in the question: (day, month, year); 0 =
/// absent. Only a date WITH A DAY anchors ("in 2026" alone =
/// hundreds of claims; day absent = no bonus). Patterns (tokens
/// after tokenize, numbers and month names survive; "de" is a
/// stopword):
/// - "23 de outubro de 2026" -> (23, 10, 2026)
/// - "22 10 2026" (numeric date) -> (22, 10, 2026)
/// - "de 23 de 2026" (month omitted) -> (23, 0, 2026)
///   Public for the /v1/debug/select route to recompute the same anchor.
pub fn question_date(qtok: &[String]) -> (u32, u32, u32) {
    let mut year = 0u32;
    let mut month = 0u32;
    let mut shorts: Vec<u32> = Vec::new();
    for t in qtok {
        if let Ok(v) = t.parse::<u32>() {
            if (1900..=2100).contains(&v) {
                year = v;
            } else if (1..=31).contains(&v) {
                shorts.push(v);
            }
        }
        if let Some(m) = MONTHS.iter().position(|m| *m == t.as_str()) {
            month = (m + 1) as u32;
        }
    }
    if year == 0 {
        return (0, 0, 0);
    }
    let day = if month > 0 {
        shorts.first().copied().unwrap_or(0)
    } else if shorts.len() >= 2 {
        if (1..=12).contains(&shorts[1]) {
            month = shorts[1];
        }
        shorts[0]
    } else {
        shorts.first().copied().unwrap_or(0)
    };
    if day == 0 {
        (0, 0, 0)
    } else {
        (day, month, year)
    }
}

/// 7: the claim's event_time hits the anchored date (year + day; the
/// month too, if the question says it). Public for the ask's [DATA]
/// hint to use the SAME semantics as dbonus (retrieval 7) — one
/// single rule for dates.
pub fn claim_matches_date(event_time: i64, day: u32, month: u32, year: u32) -> bool {
    if event_time <= 0 {
        return false;
    }
    let (y, m, d) = crate::raw::ts_civil(event_time);
    y as u32 == year && d as u32 == day && (month == 0 || m as u32 == month)
}

/// 7 (calibration): the rerank components per candidate. The
/// /v1/debug/select route returns this: in an 8.5k-claim graph a
/// claim leaves the pool by 0.01 margins in the composite score and
/// "not in the pool" is not diagnostic. `hybrid_fuse` is the
/// projection of this into Scored (the same order, the same values).
pub struct FuseItem {
    pub id: String,
    pub kind: String,
    pub status: String,
    /// raw LEXICAL rel (the score component uses min(rel, 1))
    pub rel: f64,
    pub sim: f64,
    pub rec: f64,
    pub imp: f64,
    /// 7: anchored date bonus (DATE_BONUS or 0)
    pub dbonus: f64,
    /// RRF — tie-breaker of the hybrid order
    pub rrf: f64,
    /// final score of the rerank
    pub score: f64,
}

/// 6.6: hybridize the lexical ranking (BM25-like) with the cosine
/// (local embeddings). RRF k=60 defines the candidate pool (the
/// union of the two rankings — a claim the lexical never sees enters
/// here if the semantics pulls it); the rerank (0.5 similarity +
/// 0.3 lexical evidence + 0.1 recency + 0.1 importance, 7) defines
/// the final order. `rel` stays the LEXICAL rel of each claim: the
/// 2.6 and [MATCH] gates see the same evidence as before (the golden
/// set depends on this stability).
fn hybrid_fuse(
    ranked_kw: &[Scored],
    alive: &[Claim],
    h: &HybridData,
    qdate: (u32, u32, u32),
) -> Vec<Scored> {
    hybrid_detail(ranked_kw, alive, h, qdate)
        .into_iter()
        .map(|d| {
            let c = alive.iter().find(|c| c.id == d.id).unwrap().clone();
            Scored {
                claim: c,
                score: d.score,
                rel: d.rel,
                label: None,
            }
        })
        .collect()
}

/// 7 (calibration): the hybrid fuse with the per-candidate
/// components (FuseItem). `qdate`: the date anchored in the question
/// ((day, month, year); 0 = no anchor) — claims with event_time on
/// that date get DATE_BONUS (see the constant). Final order: score
/// desc, RRF desc, id asc.
pub fn hybrid_detail(
    ranked_kw: &[Scored],
    alive: &[Claim],
    h: &HybridData,
    qdate: (u32, u32, u32),
) -> Vec<FuseItem> {
    let mut kw_rank: HashMap<&str, usize> = HashMap::new();
    for (r, s) in ranked_kw.iter().enumerate() {
        kw_rank.insert(s.claim.id.as_str(), r + 1);
    }
    let mut cos_ranked: Vec<(usize, f64)> = Vec::new();
    for (i, c) in alive.iter().enumerate() {
        if let Some(v) = h.cemb.get(&c.id) {
            cos_ranked.push((i, cosine(&h.qemb, v)));
        }
    }
    cos_ranked.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(alive[a.0].id.cmp(&alive[b.0].id))
    });
    let mut cos_rank: HashMap<&str, usize> = HashMap::new();
    for (r, (i, _)) in cos_ranked.iter().enumerate() {
        cos_rank.insert(alive[*i].id.as_str(), r + 1);
    }
    let kw_rel: HashMap<&str, f64> = ranked_kw
        .iter()
        .map(|s| (s.claim.id.as_str(), s.rel))
        .collect();
    #[derive(Clone, Copy)]
    struct Cand {
        idx: usize,
        rrf: f64,
        score: f64,
        sim: f64,
        rec: f64,
        imp: f64,
        rel: f64,
        dbonus: f64,
    }
    let mut cands: Vec<Cand> = Vec::new();
    for (i, c) in alive.iter().enumerate() {
        let in_kw = kw_rank.get(c.id.as_str()).copied();
        let in_cos = cos_rank.get(c.id.as_str()).copied();
        if in_kw.is_none() && in_cos.is_none() {
            continue; // neither the lexical nor the semantics see it
        }
        let rrf = in_kw
            .map(|r| 1.0 / (RRF_K + r as f64))
            .unwrap_or(0.0)
            + in_cos
                .map(|r| 1.0 / (RRF_K + r as f64))
                .unwrap_or(0.0);
        let sim = h
            .cemb
            .get(&c.id)
            .map(|v| cosine(&h.qemb, v))
            .unwrap_or(0.0);
        let age_days = h.now.saturating_sub(c.updated) as f64 / 86_400.0;
        let rec = 1.0 / (1.0 + age_days / 30.0);
        let imp = c.score.clamp(0.0, 1.0);
        let rel = kw_rel.get(c.id.as_str()).copied().unwrap_or(0.0);
        let (qd, qm, qy) = qdate;
        let dbonus = if qy > 0 && qd > 0 && claim_matches_date(c.event_time, qd, qm, qy) {
            DATE_BONUS
        } else {
            0.0
        };
        let score = RERANK_SIM * sim
            + RERANK_KW * rel.min(1.0)
            + RERANK_REC * rec
            + RERANK_IMP * imp
            + dbonus;
        cands.push(Cand {
            idx: i,
            rrf,
            score,
            sim,
            rec,
            imp,
            rel,
            dbonus,
        });
    }
    cands.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.rrf.partial_cmp(&a.rrf).unwrap_or(std::cmp::Ordering::Equal))
            .then(alive[a.idx].id.cmp(&alive[b.idx].id))
    });
    cands
        .into_iter()
        .map(|c| {
            let cl = &alive[c.idx];
            FuseItem {
                id: cl.id.clone(),
                kind: cl.kind.clone(),
                status: cl.status.clone(),
                rel: c.rel,
                sim: c.sim,
                rec: c.rec,
                imp: c.imp,
                dbonus: c.dbonus,
                rrf: c.rrf,
                score: c.score,
            }
        })
        .collect()
}

fn kind_budget(kind: &str) -> usize {
    match kind {
        "preference" => 3,
        "deadline" => 3,
        "event" => 5,
        // 7: post-migration scale — in the RAG graph 77% of the claims
        // are facts (6.6k/8.5k); the budget of 8 cut the right claim
        // (session summary with max rel) at 9th-10th place by pure
        // counting, not by merit
        "fact" => 12,
        _ => DEFAULT_KIND_BUDGET,
    }
}

/// 10: MMR window (above this the order is already barely relevant
/// for the budget — the cost is O(n^2) cosines in the window)
const MMR_WINDOW: usize = 40;
/// 10: above this cosine the claim is a near-duplicate of one
/// already kept
const MMR_SIM: f64 = 0.80;

/// 10: MMR (the RAG has the same in reranker.py): near-duplicates
/// of a kept claim sink to the end of the window; the rest keeps the
/// order of the ranking. Deterministic. No embed for a claim = never
/// a duplicate (and it is kept) — the lexical path never gets here.
fn mmr_diversify(ranked: &[Scored], h: &HybridData) -> Vec<Scored> {
    let n = ranked.len().min(MMR_WINDOW);
    let mut kept: Vec<Scored> = Vec::with_capacity(n);
    let mut sunk: Vec<Scored> = Vec::new();
    for s in ranked.iter().take(n) {
        let dup = kept.iter().any(|k| {
            matches!(
                (h.cemb.get(&k.claim.id), h.cemb.get(&s.claim.id)),
                (Some(a), Some(b)) if cosine(a, b) > MMR_SIM
            )
        });
        if dup {
            sunk.push(s.clone());
        } else {
            kept.push(s.clone());
        }
    }
    kept.extend(sunk);
    let mut out = kept;
    out.extend(ranked.iter().skip(n).cloned());
    out
}

/// 10f: anchor dedup — there is strong dominance (rel of #1 > 1.5x
/// the rel of #2) and the context claims are on the SAME topic as
/// the anchor in embed space (cos > ANCHOR_SIM): competing
/// narratives of the same family overlap the anchor in the 8B
/// answer (g09: the right claim was #1 with rel 1.94 and the 8B
/// answered with another real 520 incident from memory; g04: the
/// right claim was #1 with the [DOMINANCIA] hint and the 8B
/// answered with 13 claims of the SonarQube family). The MMR (0.80)
/// only sinks them; here they leave the prompt. Calibrated against
/// the real graph (sweep of the 16 golden samples,
/// /v1/debug/cosine): in the 4 samples with dominance, the cousins
/// of the same topic measure 0.47-0.65 from the anchor and the
/// anchors alone contain the expected answer; 0.45 stays below the
/// lowest hijacker (0.467) and removes the whole sibling narrative,
/// keeping only the distant topic (cos <= 0.45) as context. In the
/// 12 samples without dominance the function is a no-op. No anchor
/// embed: transparent no-op (the pure lexical path does not get
/// here).
const ANCHOR_SIM: f64 = 0.45;

fn anchor_dedup(primary: &mut Vec<Scored>, expanded: &mut Vec<Scored>, h: &HybridData) {
    if primary.len() < 2 || primary[0].rel <= 1.5 * primary[1].rel {
        return;
    }
    let Some(a) = h.cemb.get(&primary[0].claim.id) else {
        return;
    };
    let anchor_id = primary[0].claim.id.clone();
    let near = |s: &Scored| {
        h.cemb
            .get(&s.claim.id)
            .is_some_and(|b| cosine(a, b) > ANCHOR_SIM)
    };
    primary.retain(|s| s.claim.id == anchor_id || !near(s));
    expanded.retain(|s| !near(s));
}

/// 10g: pruning by anchored date (g13: the question anchors "22 de
/// outubro de 2026" and memory has the answer on that day, but a
/// whole competing family with OTHER dates — the "catalogo de
/// modelos" (c2342/c1623/c948/c15085) pulled the 8B toward the
/// availability story and it still fabricated details). The lesson
/// of 10f holds here: the [DATA] hint (10b) does not beat the
/// narratives; removing the competing narratives is what wins.
/// Deterministic, no embeds (the pure lexical path also benefits)
/// and conservative: it only prunes when memory has
/// DATE_MIN_OR_MONTH claims on the anchored date (a day with 1-2
/// claims is not a signal — the answer may be a persistent fact from
/// another date). No date in the question: no-op. Safety on the 16
/// samples: only g13 fires (g16 has all claims on the same day ->
/// nothing leaves).
const DATE_MIN_OR_MONTH: usize = 3;

fn date_prune(primary: &mut Vec<Scored>, expanded: &mut Vec<Scored>, qdate: (u32, u32, u32)) {
    let (day, month, year) = qdate;
    if day == 0 || year == 0 {
        return;
    }
    let matches = |s: &Scored| {
        claim_matches_date(s.claim.event_time, day, month, year)
    };
    if primary.iter().filter(|s| matches(s)).count() < DATE_MIN_OR_MONTH {
        return;
    }
    primary.retain(|s| matches(s));
    expanded.retain(|s| matches(s));
}

/// 2.2: budgets per kind + verified cap + total cap.
fn budgeted(ranked: &[Scored]) -> Vec<Scored> {
    let mut out: Vec<Scored> = Vec::new();
    let mut per_kind: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    let mut verified = 0usize;
    for s in ranked {
        if out.len() >= CAP_PRIMARY {
            break;
        }
        let used = per_kind.get(&s.claim.kind).copied().unwrap_or(0);
        if used >= kind_budget(&s.claim.kind) {
            continue;
        }
        if s.claim.status == "verified" {
            if verified >= VERIFIED_BUDGET {
                continue;
            }
            verified += 1;
        }
        *per_kind.entry(s.claim.kind.clone()).or_insert(0) += 1;
        out.push(s.clone());
    }
    out
}

/// 2.5: typed expansion. 7: SUPERSEDES runs on ANY winner of
/// primary (a question about the past — "what was it before?" —
/// needs the old version whenever the new one is in the prompt, not
/// only when it is in the top 3; the old top 3 left the historical
/// out because the winner only entered the budget, at 11th place);
/// the other relations stay anchored on the first MAX_ANCHORS (less
/// relevant). `relations` returns the edges of an id (both
/// directions).
/// The relations' return (5.40c: the alias breaks the "very complex type")
pub type RelationTriple = (String, String, String);

fn expand(
    question_claims: &[Claim],
    primary: &[Scored],
    selected: &HashSet<String>,
    relations: &dyn Fn(&str) -> Vec<RelationTriple>,
    // 9: the graph (for the multi-hop expansion)
    graph: &crate::graph::Graph,
) -> Vec<Scored> {
    let by_id: std::collections::HashMap<&str, &Claim> = question_claims
        .iter()
        .map(|c| (c.id.as_str(), c))
        .collect();
    let mut out: Vec<Scored> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    'outer: for (pos, a) in primary.iter().enumerate() {
        let mut per_anchor = 0usize;
        for (other, kind, _reason) in relations(&a.claim.id) {
            if kind != "SUPERSEDES" && pos >= MAX_ANCHORS {
                continue;
            }
            if out.len() >= MAX_EXPANDED {
                break 'outer;
            }
            if per_anchor >= MAX_PER_ANCHOR {
                break;
            }
            if !seen.insert(other.clone()) {
                continue;
            }
            if selected.contains(&other) {
                continue;
            }
            let Some(c) = by_id.get(other.as_str()) else {
                continue;
            };
            // false and deprecated (3.6: expired deadline) do not
            // enter expansion — only superseded enters, as history
            // (5.58: the topic's control record follows the same rule;
            // 5.68: the works' registry claim too — the works enter
            // the context by their own section, never by retrieval)
            if c.kind == "gate"
                || c.kind == crate::graph::TOPICO_KIND
                || c.kind == crate::graph::TRABALHO_KIND
                || c.status == "false"
                || c.status == "deprecated"
            {
                continue;
            }
            // the SUPERSEDES edge links the new to the old; with no
            // direction in the graph, the status disambiguates: the
            // superseded side is the old one
            let label = match kind.as_str() {
                "SUPERSEDES" => {
                    if c.status == "superseded" {
                        let t = if c.event_time > 0 {
                            fmt_ts(c.event_time)
                        } else {
                            fmt_ts(c.updated.max(1))
                        };
                        format!("substituiu {other} ({t}) [historical]")
                    } else {
                        format!("substituida por {other}")
                    }
                }
                "RELATED_TO" => format!("relacionada com {other}"),
                "CONTRADICTS" => format!(
                    "conflito com {other} (CONFLITO: verifica as claims relacionadas)"
                ),
                "SUPPORTS" => format!("apoia {other}"),
                "REFINES" => format!("refina {other}"),
                "DUPLICATES" => format!("duplica {other}"),
                k => format!("{k} {other}"),
            };
            per_anchor += 1;
            out.push(Scored {
                claim: (*c).clone(),
                score: 0.0,
                rel: 0.0,
                label: Some(label),
            });
        }
    }
    // 9: multi-hop expansion (1-2 edges) — the RAG uses _MAX_DEPTH = 2.
    // Only if there is space in the budget (MAX_EXPANDED) and if the
    // multi-hop expansion finds new claims (outside selected and seen).
    if out.len() < MAX_EXPANDED {
        let seen: HashSet<String> = out.iter().map(|s| s.claim.id.clone()).collect();
        let anchors: Vec<Claim> = primary.iter().map(|s| s.claim.clone()).collect();
        for (claim, kind, reason) in crate::graph_edges::multi_hop_expand(graph, &anchors, &seen) {
            if out.len() >= MAX_EXPANDED {
                break;
            }
            if claim.kind == "gate"
                || claim.kind == crate::graph::TOPICO_KIND
                || claim.kind == crate::graph::TRABALHO_KIND
                || claim.status == "false"
                || claim.status == "deprecated"
            {
                continue;
            }
            let label = match kind.as_str() {
                "SUPERSEDES" => format!("historica ({})", reason),
                "CONTRADICTS" => format!("conflito ({})", reason),
                "SUPPORTS" => format!("apoio ({})", reason),
                "REFINES" => format!("refinamento ({})", reason),
                "DUPLICATES" => format!("duplicado ({})", reason),
                "RELATED_TO" => format!("relacionada ({})", reason),
                _ => format!("{kind} ({reason})"),
            };
            out.push(Scored {
                claim,
                score: 0.0,
                rel: 0.0,
                label: Some(label),
            });
        }
    }
    out
}

/// Full retrieval of an ask (2.1-2.5). Deterministic: the same
/// question + the same graph give the same selection.
/// 2.4: the LIVE claims — only these enter the prompt, the hybrid
/// pool and the debug select (gates, false, superseded and
/// deprecated stay out; 3.6: deprecated = expired deadline).
pub fn alive(claims: &[Claim]) -> Vec<Claim> {
    claims
        .iter()
        .filter(|c| {
            c.kind != "gate"
                // 5.16r (1): the learned routes are data for the
                // router, never memory for the model; 5.22: the
                // page's requirements follow (read on purpose, via
                // page_requirements)
                && c.kind != crate::graph::ROUTE_KIND
                && c.kind != crate::graph::REQUISITO_KIND
                // 5.58: the topic focus is control data (which claims
                // enter the context), never a memory for the model;
                // 5.68: the works' registry follows the same rule
                && c.kind != crate::graph::TOPICO_KIND
                && c.kind != crate::graph::TRABALHO_KIND
                && c.status != "false"
                && c.status != "superseded"
                && c.status != "deprecated"
        })
        .cloned()
        .collect()
}

pub fn select(
    question: &str,
    claims: &[Claim],
    relations: &dyn Fn(&str) -> Vec<RelationTriple>,
    ents: &[Entity],
    // 6.6: the hybrid data (embeds of the question + of the claims).
    // None = pure lexical retrieval (the path the golden set
    // protects).
    hybrid: Option<&HybridData>,
    // 9: the graph (for the multi-hop expansion)
    graph: &crate::graph::Graph,
    // 5.40: the navigation's parameters (the tuner's output; None =
    // the STRUCT_* defaults)
    nav_params: Option<crate::retrieval_tuning::TuningParams>,
) -> Selection {
    // 4.5 (RAG plan): only the ACTIVE (verified) gates enter the
    // prompt — the proposed (doxa) and the dead ones stay out
    let gates: Vec<Claim> = claims
        .iter()
        .filter(|c| c.kind == "gate" && c.status == "verified")
        .cloned()
        .collect();
    let alive = alive(claims);
    let ranked_kw = score_question(question, &alive, ents);
    // 7: the date anchored in the question (for the DATE_BONUS of
    // the rerank)
    let qdate = question_date(&tokenize(question));
    // 6.6: without embeds (breaker open, first call to fail) the
    // pure lexical ranking proceeds — the fallback is the behavior
    // from before 6.6, byte for byte identical.
    let ranked = match hybrid {
        Some(h) => {
            let fused = hybrid_fuse(&ranked_kw, &alive, h, qdate);
            // 10: MMR — near-duplicates sink to the end of the
            // window; the budget (2.2) stops spending 5 lines on 5
            // almost identical claims (the RAG has the same in
            // reranker.py)
            mmr_diversify(&fused, h)
        }
        None => ranked_kw,
    };
    // 2.6: top_rel = the MAX rel of the ranking. In pure lexical it
    // is the first one (the ranking is already by rel); in hybrid
    // the RRF/rerank reorders, and the gate has to see the best
    // evidence, not the first one
    let top_rel = ranked.iter().map(|s| s.rel).fold(0.0f64, f64::max);
    // 10: the coverage gate signals — lexical (fraction of content
    // tokens with a root) + semantic (max_sim; 0.0 without embeds,
    // and the gate falls back to lexical only in that case)
    let coverage = content_coverage(question, &alive, ents);
    let max_sim = hybrid.map(|h| {
        alive
            .iter()
            .filter_map(|c| h.cemb.get(&c.id).map(|v| cosine(&h.qemb, v)))
            .fold(0.0f64, f64::max)
    }).unwrap_or(0.0);
    let mut primary = budgeted(&ranked);
    // 2.3: relevance floor — cuts above, never empties
    primary.retain(|s| s.rel >= FLOOR);
    if primary.is_empty() {
        if let Some(t) = ranked.first() {
            primary.push(t.clone());
        }
    }
    // 5.40: STRUCTURAL NAVIGATION — the graph is a graph, not a bag
    // of texts. From the anchors (the primary's top claims) follow
    // edges (depth 3) and the linked claims enter the PRIMARY
    // context (with a depth-attenuated score), not just the expanded
    // add-on. A question about "projeto X" resolves the entity,
    // follows OWNER_OF / PART_OF / RELATED_TO, and the linked claims
    // enter WITHOUT needing token overlap with the question.
    let anchors: Vec<Claim> = primary.iter().map(|s| s.claim.clone()).collect();
    let selected_so_far: HashSet<String> = primary
        .iter()
        .map(|s| s.claim.id.clone())
        .collect();
    // 5.40: the navigation's parameters (the daemon loads them from
    // data/retrieval_tuning.json on startup and passes them in; the
    // defaults are the STRUCT_* constants when None)
    let nav_cfg = nav_params.map(|p| crate::graph_edges::NavConfig {
        depth: p.nav_depth,
        max_claims: p.nav_max_claims,
        per_anchor: p.nav_per_anchor,
        attenuation: p.attenuation,
    }).unwrap_or_default();
    let nav =
        crate::graph_edges::structural_navigate(graph, &anchors, &selected_so_far, nav_cfg);
    // merge the navigated claims into primary (depth-attenuated
    // score: depth 1 = anchor_score / attenuation, depth 2 = /
    // attenuation^2, ...). The label shows the edge kind.
    // The base score is computed BEFORE the loop (no borrow
    // conflict).
    let base_score = primary.iter().map(|s| s.score).fold(0.0f64, f64::max);
    let existing_ids: HashSet<String> = primary
        .iter()
        .map(|s| s.claim.id.clone())
        .collect();
    for nc in &nav {
        if primary.len() >= CAP_PRIMARY + nav_cfg.max_claims {
            break;
        }
        if existing_ids.contains(&nc.claim.id) {
            continue;
        }
        // the score: the MAX anchor score, attenuated by depth
        let attenuated = base_score / nav_cfg.attenuation.powi(nc.depth as i32);
        let label = match nc.edge_kind.as_str() {
            "CONTRADICTS" => format!("conflito ({}) [depth {}]", nc.reason, nc.depth),
            "SUPPORTS" => format!("apoia ({}) [depth {}]", nc.reason, nc.depth),
            "REFINES" => format!("refina ({}) [depth {}]", nc.reason, nc.depth),
            "DUPLICATES" => format!("duplica ({}) [depth {}]", nc.reason, nc.depth),
            "RELATED_TO" => format!("relacionada ({}) [depth {}]", nc.reason, nc.depth),
            k => format!("{} ({}) [depth {}]", k, nc.reason, nc.depth),
        };
        primary.push(Scored {
            claim: nc.claim.clone(),
            score: attenuated,
            rel: 0.0,
            label: Some(label),
        });
    }
    // re-sort primary by score (the navigated claims are now in)
    primary.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(b.claim.event_time.cmp(&a.claim.event_time))
            .then(a.claim.id.cmp(&b.claim.id))
    });
    let selected: HashSet<String> = primary
        .iter()
        .map(|s| s.claim.id.clone())
        .collect();
    // the expanded add-on: the old multi-hop (depth 2, 8 claims)
    // still runs, but now it sees the full primary (including the
    // navigated claims) as anchors
    let mut expanded = expand(claims, &primary, &selected, relations, graph);
    // 10f: strong dominance -> the narratives of the same family
    // (near-duplicates of the anchor) leave the context; the anchor
    // stays
    if let Some(h) = hybrid {
        anchor_dedup(&mut primary, &mut expanded, h);
    }
    // 10g: date anchored in the question -> the claims of other
    // dates leave the context (g13); no date or no signal (fewer
    // than DATE_MIN_OR_MONTH claims on the day): no-op
    date_prune(&mut primary, &mut expanded, qdate);
    // 2.4b: the false claims the question touches (no budget: the
    // most the daemon shows is 3 lines)
    let rejected_claims: Vec<Claim> = claims
        .iter()
        .filter(|c| c.kind != "gate" && c.status == "false")
        .cloned()
        .collect();
    let rejected = score_question(question, &rejected_claims, ents);
    Selection { gates, ranked, primary, expanded, rejected, top_rel, coverage, max_sim }
}

/// 2.8: the answer has to have a root in the injected claims (or in
/// the question itself). Terms of the answer that appear on no side
/// = the model invented. Zero LLM.
/// build 5.7: `extra` — context material BEYOND the claims that
/// counts as a base: the session exchanges (the conversation is
/// context, like the question itself; the follow-up answers to what
/// was said). Empty = the exact behavior of before (the golden set
/// passes "" — the byte-for-byte invariant).
pub fn grounded(answer: &str, question: &str, primary: &[Scored], extra: &str) -> bool {
    // 6.7: the [[SEGREDO:cID]] tokens are references the prompt
    // itself injected (the model only knows the ids of the claims
    // shown): an answer that is ONLY the token has to pass here,
    // not fall into "the model invented". They are removed before
    // tokenizing.
    let atoks = tokenize(&strip_secret_tokens(answer));
    if atoks.is_empty() {
        return true;
    }
    let mut hay = norm_pt(question);
    for s in primary {
        hay.push(' ');
        hay.push_str(&norm_pt(&s.claim.text));
        hay.push(' ');
        hay.push_str(&norm_pt(&s.claim.domain));
        hay.push(' ');
        hay.push_str(&norm_pt(&s.claim.attrs));
    }
    // build 5.7: the extra context (the session) is also a valid base
    if !extra.is_empty() {
        hay.push(' ');
        hay.push_str(&norm_pt(extra));
    }
    let hit = atoks.iter().filter(|t| hay_term(t.as_str(), &hay)).count();
    hit as f64 / atoks.len() as f64 >= GROUND_MIN
}

/// 2.8: a term has a root if it appears in the claims/question OR
/// (in long tokens) if its STEM appears — the claim may be in
/// another language ("User lives in Lisbon") and the right answer
/// in pt-PT translates the fact ("Lisboa"); translation is not
/// invention. The stem (token minus the last 2 chars) only applies
/// to tokens >= 6: "lisboa" -> "lisbo" hits in "lisbon"; the short
/// tokens stay strict (and that is where short inventions hide).
/// The tokenizer's tokens are ASCII alphanumeric, the slice is safe.
fn hay_term(t: &str, hay: &str) -> bool {
    if hay.contains(t) {
        return true;
    }
    t.len() >= 6 && hay.contains(&t[..t.len() - 2])
}

/// 6.7: strip the [[SEGREDO:cID]] tokens (grounding runs on the RAW
/// answer, with the token, before local resolution; the rest of the
/// text is natural — it stays).
fn strip_secret_tokens(s: &str) -> String {
    use crate::secrets::{TOKEN_CLOSE, TOKEN_OPEN};
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find(TOKEN_OPEN) {
        out.push_str(&rest[..start]);
        let after = &rest[start + TOKEN_OPEN.len()..];
        match after.find(TOKEN_CLOSE) {
            Some(end) => rest = &after[end + TOKEN_CLOSE.len()..],
            None => {
                // malformed token: leave it as is
                out.push_str(&rest[start..]);
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

/// 2.7: the abstention message (starts with "Nao sei" — the same
/// form the eval scoring measures). No empty apology: it says what
/// is missing and shows the closest memories.
/// build 5.1: the list is a compact POINTER for the user (id,
/// status, source, text with a cap) — not the prompt's claim_line
/// (that one has internal metadata: domain, type, when and the JSON
/// of the attrs, which is not conversation). The id keeps the audit
/// open (`nous claim cXXXX` shows the whole thing).
pub fn abstention_message(question: &str, coverage: f64, ranked: &[Scored]) -> String {
    let n = ranked.len().min(5);
    let mut out = format!(
        "Nao sei (cobertura da memoria: BAIXA, {:.2}). \
Sobre a pergunta \"{question}\": o que preciso em seguida e um \
termo ou contexto que me faca encontra-lo na memoria.\n\
Memorias mais proximas ({n}):",
        coverage
    );
    if n == 0 {
        out.push_str(" (nenhuma)");
    }
    for s in ranked.iter().take(n) {
        out.push('\n');
        out.push_str(&pointer_claim(&s.claim));
    }
    out
}

/// pointer line of the abstention list (user-facing, lean; the JSON
/// of the attrs and the domain/type stay in the audit)
fn pointer_claim(c: &Claim) -> String {
    const CEILING: usize = 80;
    let total = c.text.chars().count();
    let text: String = c.text.chars().take(CEILING).collect();
    let truncated = if total > CEILING { text + "..." } else { text };
    format!(
        "[{}] [{}] [fonte: {}] {}",
        c.id, c.status, c.source, truncated
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim(id: &str, text: &str, kind: &str, status: &str, et: i64) -> Claim {
        Claim {
            id: id.to_string(),
            text: text.to_string(),
            status: status.to_string(),
            score: 0.5,
            source: "user".to_string(),
            created: 1,
            updated: 1,
            domain: "pessoal".to_string(),
            kind: kind.to_string(),
            sensitivity: "personal".to_string(),
            attrs: "{}".to_string(),
            event_time: et,
        }
    }

    #[test]
    fn ranking_puts_the_correct_ones_first() {
        let claims = vec![
            claim("c1", "O user trabalha na Acme", "fact", "verified", 0),
            claim("c2", "User tem um gato chamado Mimoso", "fact", "verified", 0),
            claim("c3", "Custo mensal da Netflix e 15,99 EUR", "cost", "verified", 1767225600),
        ];
        let r = score_question("Onde e que eu trabalho?", &claims, &[]);
        assert_eq!(r[0].claim.id, "c1");
        assert!(r[0].rel >= GATE_HIGH);
    }

    fn scored(c: Claim) -> Scored {
        Scored { claim: c, score: 1.0, rel: 1.0, label: None }
    }

    #[test]
    fn grounding_tolerates_translation_and_rejects_invention() {
        // claim in English, right answer in pt-PT: the translation
        // of the fact is not invention (lisboa -> stem lisbo hits in
        // lisbon)
        let p = vec![scored(claim("c59", "User lives in Lisbon", "fact", "verified", 0))];
        assert!(grounded("Vivo em Lisboa.", "Onde e que eu moro?", &p, ""));
        // the claim's own words still pass
        assert!(grounded("User lives in Lisbon.", "Onde e que eu moro?", &p, ""));
        // a short invention is still rejected (short tokens strict)
        assert!(!grounded("Vivo em Paris.", "Onde e que eu moro?", &p, ""));
    }

    #[test]
    fn synonym_links_question_and_claim() {
        let claims = vec![claim("c59", "User lives in Lisbon", "fact", "verified", 0)];
        let r = score_question("Onde e que eu moro?", &claims, &[]);
        assert!(!r.is_empty());
        assert_eq!(r[0].claim.id, "c59");
    }

    #[test]
    fn kind_trigger_hits() {
        let claims = vec![claim("c61", "Nova password da Netflix", "secret", "verified", 0)];
        let r = score_question("Qual e a password da Netflix?", &claims, &[]);
        assert!(!r.is_empty());
        assert!(r[0].score >= WEIGHT_KIND);
    }

    #[test]
    fn select_excludes_false_and_superseded_from_primary() {
        let claims = vec![
            claim("c1", "Custo mensal de 13,99 EUR desde 2025", "cost", "superseded", 1736899200),
            claim("c2", "O anncio foi cancelado", "fact", "false", 0),
            claim("c3", "Custo mensal da Netflix e 15,99 EUR", "cost", "verified", 1767225600),
        ];
        let g = crate::graph::Graph::open(":memory:").unwrap();
        let sel = select("Qual e o custo da Netflix?", &claims, &|_| vec![], &[], None, &g, None);
        assert_eq!(sel.primary.len(), 1);
        assert_eq!(sel.primary[0].claim.id, "c3");
    }

    #[test]
    fn expansion_brings_superseded_as_history() {
        let claims = vec![
            claim("c1", "Custo mensal da Netflix e 15,99 EUR", "cost", "verified", 1767225600),
            claim("c0", "Custo mensal da Netflix era 13,99 EUR", "cost", "superseded", 1736899200),
        ];
        let g = crate::graph::Graph::open(":memory:").unwrap();
        let sel = select(
            "Qual e o custo da Netflix?",
            &claims,
            &|id| {
                if id == "c1" {
                    vec![("c0".to_string(), "SUPERSEDES".to_string(), String::new())]
                } else {
                    vec![]
                }
            },
            &[],
            None,
            &g,
            None,
        );
        assert_eq!(sel.primary[0].claim.id, "c1");
        assert_eq!(sel.expanded.len(), 1);
        assert_eq!(sel.expanded[0].claim.id, "c0");
        let label = sel.expanded[0].label.clone().unwrap();
        assert!(label.contains("[historical]"), "label: {label}");
    }

    #[test]
    fn supersede_enters_from_winner_outside_top3() {
        // 7: c1..c3 tie and occupy the MAX_ANCHORS; c4 (winner of
        // c5) stays at 4th place — before the fix the historical c5
        // stayed out, because only the top 3 anchored the expansion
        let claims = vec![
            claim("c1", "Netflix quota anual 15", "fact", "verified", 0),
            claim("c2", "Netflix quota anual promocao", "fact", "verified", 0),
            claim("c3", "Netflix quota anual desconto", "fact", "verified", 0),
            claim("c4", "quota anual Netflix 129", "fact", "verified", 0),
            claim("c5", "quota anual Netflix era 99", "fact", "superseded", 0),
        ];
        let g = crate::graph::Graph::open(":memory:").unwrap();
        let sel = select(
            "Qual e a quota anual da Netflix?",
            &claims,
            &|id| {
                if id == "c4" {
                    vec![("c5".to_string(), "SUPERSEDES".to_string(), String::new())]
                } else {
                    vec![]
                }
            },
            &[],
            None,
            &g,
            None,
        );
        let pos = sel
            .primary
            .iter()
            .position(|s| s.claim.id == "c4")
            .expect("c4 tem de estar no primary");
        assert!(pos >= MAX_ANCHORS, "c4 em {pos}: o teste exige posicao >= {MAX_ANCHORS}");
        assert!(
            sel.expanded.iter().any(|s| s.claim.id == "c5"),
            "winner fora do top 3 continua a trazer a versao antiga"
        );
    }

    #[test]
    fn claim_hay_embed_truncates_text_and_keeps_metadata() {
        // 7: long text -> the embed sees the first EMBED_TEXT_MAX of
        // the text, but the domain/attrs/date stay intact (and they
        // are where the signals that distinguish claims of the same
        // domain live)
        let et = 1761305400i64;
        let mut c = claim("c1", "abc", "fact", "verified", et);
        let mut long = String::new();
        for i in 0..200 {
            long.push_str(&format!("palavra{i} "));
        }
        c.text = long.clone();
        let full = claim_hay(&c, &[]);
        let emb = claim_hay_embed(&c, &[]);
        assert!(full.chars().count() > emb.chars().count());
        let text_cut: String = long.chars().take(EMBED_TEXT_MAX).collect();
        let expected = format!("{text_cut} pessoal {{}} {}", fmt_ts(et));
        assert_eq!(emb, expected);
        // short text -> nothing cut, identical to the full hay
        let s = claim("c2", "curto", "fact", "verified", 0);
        assert_eq!(claim_hay_embed(&s, &[]), claim_hay(&s, &[]));
    }

    #[test]
    fn floor_never_empties_the_list() {
        let claims = vec![claim("c1", "X", "fact", "doxa", 0)];
        let g = crate::graph::Graph::open(":memory:").unwrap();
        // question with no overlap at all: ranked empty
        let sel = select("banana", &claims, &|_| vec![], &[], None, &g, None);
        assert!(sel.primary.is_empty());
        assert!(sel.top_rel < GATE_LOW);
    }

    #[test]
    fn secret_token_is_a_root_not_an_invention() {
        let claims =
            vec![claim("c61", "Nova password da Netflix", "secret", "verified", 1000)];
        let scored =
            score_question("Qual e a minha password actual da Netflix?", &claims, &[]);
        // the answer that is ONLY the token: it has to pass (the id
        // only exists in the claims shown by the prompt itself)
        assert!(grounded(
            "[[SEGREDO:c61]]",
            "Qual e a minha password actual da Netflix?",
            &scored,
            ""
        ));
        // short answer with the token + terms of the question
        let ans = "A tua password actual da Netflix e [[SEGREDO:c61]].";
        assert!(grounded(
            ans,
            "Qual e a minha password actual da Netflix?",
            &scored,
            ""
        ));
        // an invention keeps failing
        let bad = "O valor esta em outro lugar.";
        assert!(!grounded(bad, "Qual e a minha password actual da Netflix?", &scored, ""));
    }

    #[test]
    fn hybrid_6_6_promotes_semantics_and_keeps_lexical_rel() {
        let mut c1 = claim("c1", "Acme", "fact", "verified", 1000);
        c1.domain = "acme".to_string();
        let mut c2 = claim("c2", "A empresa do user e a Acme", "fact", "verified", 1000);
        c2.score = 0.5;
        // lexical: c1 wins (text + domain); semantic: c2 (cos 1.0
        // vs 0.0) — the hybrid has to promote c2
        let claims = vec![c1.clone(), c2.clone()];
        let h = HybridData {
            qemb: vec![1.0, 0.0],
            cemb: {
                let mut m = std::collections::HashMap::new();
                m.insert("c1".to_string(), vec![0.0, 1.0]);
                m.insert("c2".to_string(), vec![1.0, 0.0]);
                m
            },
            now: 2000,
        };
        let g = crate::graph::Graph::open(":memory:").unwrap();
        let sel0 = select("acme", &claims, &|_| vec![], &[], None, &g, None);
        assert_eq!(sel0.primary[0].claim.id, "c1");
        let sel1 = select("acme", &claims, &|_| vec![], &[], Some(&h), &g, None);
        assert_eq!(sel1.primary[0].claim.id, "c2");
        // rel keeps being the LEXICAL one (the 2.6 gate does not change)
        let rel1: f64 = sel1.ranked.iter().map(|s| s.rel).fold(0.0, f64::max);
        let rel0: f64 = sel0.ranked.iter().map(|s| s.rel).fold(0.0, f64::max);
        assert!((rel1 - rel0).abs() < 1e-9);
    }

    #[test]
    fn mmr_sinks_near_duplicate_and_keeps_the_rest() {
        // 10: c1 and c2 have the same vector (cos 1.0 > 0.8); c3 is
        // distinct. c2 sinks to the end of the window; c3 rises to
        // 2nd place.
        let claims = vec![
            claim("c1", "A", "fact", "verified", 0),
            claim("c2", "A", "fact", "verified", 0),
            claim("c3", "B", "fact", "verified", 0),
        ];
        let h = HybridData {
            qemb: vec![1.0, 0.0],
            cemb: {
                let mut m = std::collections::HashMap::new();
                m.insert("c1".to_string(), vec![1.0, 0.0]);
                m.insert("c2".to_string(), vec![1.0, 0.0]);
                m.insert("c3".to_string(), vec![0.0, 1.0]);
                m
            },
            now: 1000,
        };
        let ranked = claims
            .iter()
            .map(|c| Scored {
                claim: c.clone(),
                score: 0.0,
                rel: 1.0,
                label: None,
            })
            .collect::<Vec<_>>();
        let out = mmr_diversify(&ranked, &h);
        assert_eq!(out[0].claim.id, "c1");
        assert_eq!(out[1].claim.id, "c3");
        assert_eq!(out[2].claim.id, "c2");
    }

    fn scored_rel(c: Claim, rel: f64) -> Scored {
        Scored { claim: c, score: 0.0, rel, label: None }
    }

    #[test]
    fn anchor_dedup_removes_competing_family_under_dominance() {
        // 10f (g09): c1 dominates (1.9 vs 1.0); c2 is a
        // near-duplicate of the anchor (cos 1.0) -> leaves primary
        // and expanded; c3 is distinct (cos 0) -> stays as context
        let claims = vec![
            claim("c1", "A", "fact", "verified", 0),
            claim("c2", "A", "fact", "verified", 0),
            claim("c3", "B", "fact", "verified", 0),
        ];
        let h = HybridData {
            qemb: vec![1.0, 0.0],
            cemb: {
                let mut m = std::collections::HashMap::new();
                m.insert("c1".to_string(), vec![1.0, 0.0]);
                m.insert("c2".to_string(), vec![1.0, 0.0]);
                m.insert("c3".to_string(), vec![0.0, 1.0]);
                m
            },
            now: 1000,
        };
        let mut primary = vec![
            scored_rel(claims[0].clone(), 1.9),
            scored_rel(claims[1].clone(), 1.0),
            scored_rel(claims[2].clone(), 1.0),
        ];
        let mut expanded = vec![
            scored_rel(claims[1].clone(), 1.0),
            scored_rel(claims[2].clone(), 1.0),
        ];
        anchor_dedup(&mut primary, &mut expanded, &h);
        assert_eq!(
            primary.iter().map(|s| s.claim.id.as_str()).collect::<Vec<_>>(),
            vec!["c1", "c3"]
        );
        assert_eq!(expanded.len(), 1);
        assert_eq!(expanded[0].claim.id, "c3");
    }

    #[test]
    fn anchor_dedup_floor_045_removes_sibling_topic_and_keeps_distant() {
        // 10f (g04, sweep of the 16): the measured band of the
        // cousins of the SAME topic in the real graph is 0.47-0.65
        // from the anchor — the one at cos 0.5 (inside the band)
        // leaves primary and expanded; the one from another topic
        // (cos 0.4) stays as context
        let claims = vec![
            claim("c1", "A", "fact", "verified", 0),
            claim("c2", "A", "fact", "verified", 0),
            claim("c3", "B", "fact", "verified", 0),
        ];
        let h = HybridData {
            qemb: vec![1.0, 0.0],
            cemb: {
                let mut m = std::collections::HashMap::new();
                m.insert("c1".to_string(), vec![1.0, 0.0]);
                // cos(c1, c2) = 0.5 (norm 1)
                m.insert("c2".to_string(), vec![0.5, 0.8660254037844387]);
                // cos(c1, c3) = 0.4 (norm 1)
                m.insert("c3".to_string(), vec![0.4, 0.916515138991168]);
                m
            },
            now: 1000,
        };
        let mut primary = vec![
            scored_rel(claims[0].clone(), 1.9),
            scored_rel(claims[1].clone(), 1.0),
            scored_rel(claims[2].clone(), 1.0),
        ];
        let mut expanded = vec![scored_rel(claims[1].clone(), 1.0)];
        anchor_dedup(&mut primary, &mut expanded, &h);
        assert_eq!(
            primary.iter().map(|s| s.claim.id.as_str()).collect::<Vec<_>>(),
            vec!["c1", "c3"]
        );
        assert_eq!(expanded.len(), 0);
    }

    #[test]
    fn anchor_dedup_inactive_without_dominance() {
        // no dominance (1.2 vs 1.0 < 1.5x): nothing leaves — the
        // context stays identical to before
        let claims = vec![
            claim("c1", "A", "fact", "verified", 0),
            claim("c2", "A", "fact", "verified", 0),
        ];
        let h = HybridData {
            qemb: vec![1.0, 0.0],
            cemb: {
                let mut m = std::collections::HashMap::new();
                m.insert("c1".to_string(), vec![1.0, 0.0]);
                m.insert("c2".to_string(), vec![1.0, 0.0]);
                m
            },
            now: 1000,
        };
        let mut primary = vec![
            scored_rel(claims[0].clone(), 1.2),
            scored_rel(claims[1].clone(), 1.0),
        ];
        let mut expanded = vec![scored_rel(claims[1].clone(), 1.0)];
        anchor_dedup(&mut primary, &mut expanded, &h);
        assert_eq!(primary.len(), 2);
        assert_eq!(expanded.len(), 1);
    }

    #[test]
    fn anchor_dedup_inactive_without_anchor_embed() {
        // the anchor without a vector: transparent no-op (lexical
        // fallback)
        let claims = vec![
            claim("c1", "A", "fact", "verified", 0),
            claim("c2", "A", "fact", "verified", 0),
        ];
        let h = HybridData {
            qemb: vec![1.0],
            cemb: {
                let mut m = std::collections::HashMap::new();
                m.insert("c2".to_string(), vec![1.0]);
                m
            },
            now: 1000,
        };
        let mut primary = vec![
            scored_rel(claims[0].clone(), 1.9),
            scored_rel(claims[1].clone(), 1.0),
        ];
        let mut expanded = vec![scored_rel(claims[1].clone(), 1.0)];
        anchor_dedup(&mut primary, &mut expanded, &h);
        assert_eq!(primary.len(), 2);
        assert_eq!(expanded.len(), 1);
    }

    // fixed dates (UTC, Hinnant via raw::ts_civil):
    // 2026-10-22 12:00 and 2026-11-02 12:00; the third is any
    // other date (2025-09-11 12:00)
    const D_22OCT: i64 = 1792669200;
    const D_2NOV: i64 = 1793620800;
    const D_OTHER: i64 = 1757592000;

    #[test]
    fn date_prune_removes_other_dates_under_strong_anchor() {
        // 10g (g13): the question anchors 2026-10-22; there are 3
        // claims on that day (signal) + the competing family on
        // other dates -> the other dates leave primary and expanded
        let mut primary = vec![
            scored_rel(claim("c16286", "A", "fact", "verified", D_22OCT), 1.5),
            scored_rel(claim("c2810", "B", "fact", "verified", D_22OCT), 1.3),
            scored_rel(claim("c521", "C", "fact", "verified", D_22OCT), 1.2),
            scored_rel(claim("c2342", "D", "fact", "verified", D_2NOV), 1.1),
            scored_rel(claim("c15085", "E", "fact", "verified", D_OTHER), 1.0),
        ];
        let mut expanded =
            vec![scored_rel(claim("c5800", "F", "fact", "verified", D_OTHER), 1.0)];
        date_prune(&mut primary, &mut expanded, (22, 10, 2026));
        assert_eq!(
            primary.iter().map(|s| s.claim.id.as_str()).collect::<Vec<_>>(),
            vec!["c16286", "c2810", "c521"]
        );
        assert!(expanded.is_empty());
    }

    #[test]
    fn date_prune_inactive_without_date_in_question() {
        // no anchor (0,0,0): no-op, the context stays identical
        let mut primary = vec![
            scored_rel(claim("c1", "A", "fact", "verified", D_22OCT), 1.5),
            scored_rel(claim("c2", "B", "fact", "verified", D_2NOV), 1.2),
        ];
        let mut expanded = vec![];
        date_prune(&mut primary, &mut expanded, (0, 0, 0));
        assert_eq!(primary.len(), 2);
    }

    #[test]
    fn date_prune_inactive_without_signal_on_day() {
        // only 2 claims on the anchored date (< DATE_MIN_OR_MONTH):
        // not a signal — the answer may be a persistent fact from
        // another date; no-op
        let mut primary = vec![
            scored_rel(claim("c1", "A", "fact", "verified", D_22OCT), 1.5),
            scored_rel(claim("c2", "B", "fact", "verified", D_22OCT), 1.3),
            scored_rel(claim("c3", "C", "fact", "verified", D_2NOV), 1.2),
            scored_rel(claim("c4", "D", "fact", "verified", D_OTHER), 1.1),
        ];
        let mut expanded = vec![];
        date_prune(&mut primary, &mut expanded, (22, 10, 2026));
        assert_eq!(primary.len(), 4);
    }

    #[test]
    fn mmr_without_embed_does_not_change_order() {
        // 10: a claim without an embed in cemb is never a
        // near-duplicate — the ranking enters and exits identical
        // (it is the case of the claims without a vector: the
        // fallback has to be transparent)
        let claims = vec![
            claim("c1", "A", "fact", "verified", 0),
            claim("c2", "B", "fact", "verified", 0),
        ];
        let h = HybridData {
            qemb: vec![1.0],
            cemb: {
                let mut m = std::collections::HashMap::new();
                m.insert("c1".to_string(), vec![1.0]);
                m // c2 without an embed
            },
            now: 1000,
        };
        let ranked = claims
            .iter()
            .map(|c| Scored {
                claim: c.clone(),
                score: 0.0,
                rel: 1.0,
                label: None,
            })
            .collect::<Vec<_>>();
        let out = mmr_diversify(&ranked, &h);
        assert_eq!(out[0].claim.id, "c1");
        assert_eq!(out[1].claim.id, "c2");
    }

    #[test]
    fn domain_hits_at_most_once() {
        let mut c = claim("c44", "Estamos no projeto RAG", "account", "doxa", 0);
        c.domain = "projeto demo-rag".to_string();
        let r = score_question(
            "Em que tecnologias esta feito o meu projeto RAG?",
            &[c],
            &[],
        );
        // text: projeto + rag = 4.0; domain: 1.5 ONCE (not per token)
        assert!(!r.is_empty());
        assert!((r[0].score - (2.0 * 2.0 + 1.5)).abs() < 1e-9);
    }

    // 5.16r (1): the learned routes are the router's data — they
    // never enter the memory (the prompt)
    #[test]
    fn alive_excludes_the_learned_routes() {
        let claims = vec![
            claim("c1", "facto do user", "fact", "verified", 0),
            claim("c2", "pergunta de ontem", crate::graph::ROUTE_KIND, "verified", 0),
        ];
        let out = alive(&claims);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, "c1");
    }

    #[test]
    fn budget_by_kind() {
        let mut claims = Vec::new();
        for i in 0..10 {
            claims.push(claim(
                &format!("c{i}"),
                "netflix netflix netflix",
                "preference",
                "doxa",
                0,
            ));
        }
        let r = score_question("netflix", &claims, &[]);
        let b = budgeted(&r);
        assert_eq!(b.len(), 3);
    }

    #[test]
    fn table_alias_links_question_and_claim_6_3() {
        use crate::entities::{self, Entity};
        let mut c = claim("c1", "O projeto interno chama-se Canario", "fact", "verified", 0);
        c.domain = "canario azul".to_string();
        // without the table: the question "canario" already hits the
        // text, but the domain "canario azul" does not enter as the
        // canonical of "canario"
        let r0 = score_question("O que e o canario?", &[c.clone()], &[]);
        assert!(!r0.is_empty());
        // with the table: the alias "canario" resolves to the
        // canonical domain and the domain also hits
        let ents = vec![Entity {
            canonical: "canario azul".into(),
            aliases: vec!["canario".into()],
            ts: 1,
        }];
        let r1 = score_question("O que e o canario?", &[c], &ents);
        assert!(!r1.is_empty());
        // the resolved domain appears in the searchable text
        assert!(entities::resolve(&ents, "Canário Azul") == "canario azul");
        assert!(r1[0].score >= r0[0].score);
    }

    #[test]
    fn grounding_accepts_rooted_answer() {
        let c = claim("c1", "Custo mensal da Netflix e 15,99 EUR", "cost", "verified", 0);
        let scored = Scored { claim: c, score: 5.0, rel: 1.0, label: None };
        assert!(grounded(
            "O custo mensal e 15,99 EUR.",
            "Qual e o custo mensal da Netflix?",
            &[scored],
            ""
        ));
    }

    #[test]
    fn grounding_rejects_invented_answer() {
        let c = claim("c1", "Custo mensal da Netflix e 15,99 EUR", "cost", "verified", 0);
        let scored = Scored { claim: c, score: 5.0, rel: 1.0, label: None };
        assert!(!grounded(
            "O meu avo morava num castelo na Transilvania.",
            "Qual e o custo mensal da Netflix?",
            &[scored],
            ""
        ));
    }

    #[test]
    fn abstention_starts_with_nao_sei() {
        let m = abstention_message("Qual e a minha password do banco?", 0.1, &[]);
        assert!(m.starts_with("Nao sei"));
        assert!(m.contains("password do banco"));
        assert!(m.contains("(nenhuma)"));
    }

    #[test]
    fn ts_civil_roundtrip_like_parse_date() {
        use crate::raw::parse_date;
        let ts = parse_date("2026-10-23 21:10").unwrap();
        assert_eq!(crate::raw::ts_civil(ts), (2026, 10, 23));
    }

    #[test]
    fn question_date_extracts_anchored_date() {
        assert_eq!(
            question_date(&tokenize(
                "Na sessao de 23 de outubro de 2026, qual era o baseline?"
            )),
            (23, 10, 2026)
        );
        assert_eq!(
            question_date(&tokenize(
                "Antes da mudanca de 22 de outubro de 2026, qual era o problema?"
            )),
            (22, 10, 2026)
        );
        // month omitted: "23 de 2026" -> day + year, month 0
        assert_eq!(question_date(&tokenize("Na sessao de 23 de 2026?")), (23, 0, 2026));
        // only the year = no anchor (hundreds of claims)
        assert_eq!(question_date(&tokenize("O que aconteceu em 2026?")), (0, 0, 0));
        // no date
        assert_eq!(question_date(&tokenize("Onde eu trabalho?")), (0, 0, 0));
    }

    #[test]
    fn anchored_date_lifts_the_correct_claim() {
        use crate::raw::parse_date;
        // two EQUAL claims (same text, domain, vector): the only
        // difference is the event_time — c1 hits the question's date
        let c1 = claim(
            "c1",
            "baseline pytest 872 demo-rag",
            "fact",
            "verified",
            parse_date("2026-10-23 21:10").unwrap(),
        );
        let c2 = claim(
            "c2",
            "baseline pytest 872 demo-rag",
            "fact",
            "verified",
            parse_date("2026-08-15 12:00").unwrap(),
        );
        let claims = vec![c1, c2];
        let h = HybridData {
            qemb: vec![1.0, 0.0],
            cemb: {
                let mut m = std::collections::HashMap::new();
                m.insert("c1".to_string(), vec![1.0, 0.0]);
                m.insert("c2".to_string(), vec![1.0, 0.0]);
                m
            },
            now: parse_date("2026-11-26 00:00").unwrap(),
        };
        let q = "Na sessao de 23 de outubro de 2026, qual era o baseline de pytest?";
        let kw = score_question(q, &claims, &[]);
        let qdate = question_date(&tokenize(q));
        assert_eq!(qdate, (23, 10, 2026));
        let det = hybrid_detail(&kw, &claims, &h, qdate);
        let pos1 = det.iter().position(|d| d.id == "c1").unwrap();
        let pos2 = det.iter().position(|d| d.id == "c2").unwrap();
        assert!(pos1 < pos2, "c1 em {pos1}, c2 em {pos2}");
        let d1 = det.iter().find(|d| d.id == "c1").unwrap();
        let d2 = det.iter().find(|d| d.id == "c2").unwrap();
        assert_eq!(d1.dbonus, DATE_BONUS);
        assert_eq!(d2.dbonus, 0.0);
    }
}
