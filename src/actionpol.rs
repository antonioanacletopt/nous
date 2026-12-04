/// build 2 (g): action policy — by DEFAULT everything asks for
/// authorization; the exceptions live in the graph.
///
/// - exception = claim kind="action-rule" (domain "acoes"); only
///   the "verified" status counts. There is no inference path: the
///   exception is born from the user's "S=always" at the moment of
///   approval (the owner's word, the same discipline as taskrules:
///   behavior rules are approved by a human, never inferred)
/// - deterministic matching in code (zero LLM): normalized
///   equality or prefix with word boundary. The rule
///   "git status" covers "git status --short" but never "git
///   statusx"; the rule "del" never covers "delete"
/// - the default (no rule) is to ask. The exception is the
///   deviation and the deviation must be visible (claim in the
///   graph; audit with `nous rules` / `nous claim <id>`, remove
///   with `nous forget`)
use crate::graph::{Claim, ClaimDraft, Graph};
use crate::raw::now_ts;
use crate::text::norm_pt;
use anyhow::{anyhow, Result};

pub const KIND: &str = "action-rule";
pub const DOMAIN: &str = "acoes";

/// the live exception (verified) that matches the command; None =
/// a plain request, i.e. "asks by default" (the caller asks the user)
pub fn match_rule(g: &Graph, cmd: &str) -> Result<Option<Claim>> {
    let c = norm_pt(cmd);
    if c.is_empty() {
        return Ok(None);
    }
    // the whole graph: the rules may have been born weeks ago
    // (the ask does the same scan on every question; no LLM)
    for r in g.list_claims(100_000)? {
        if r.kind != KIND || r.status != "verified" {
            continue;
        }
        let rule = norm_pt(&r.text);
        if rule.is_empty() {
            continue;
        }
        // normalized equality OR prefix with word boundary
        // (rule + space): "del" does not match "delete" because
        // after the "del" comes "e", not a space
        if c == rule || c.starts_with(&format!("{rule} ")) {
            return Ok(Some(r));
        }
    }
    Ok(None)
}

/// approving "always" at the moment = explicit exception: born
/// verified (the approval is the user's act, not a proposal to
/// confirm again). The duplicate guard (shared with taskrules,
/// generalized by kind) blocks unless force.
pub fn remember(g: &Graph, cmd: &str, force: bool) -> Result<Claim> {
    let cmd = cmd.trim();
    if cmd.is_empty() {
        anyhow::bail!("comando vazio");
    }
    if !force {
        if let Some(d) = crate::taskrules::find_duplicate_kind(g, KIND, cmd, None)? {
            anyhow::bail!(
                "duplicado da regra '{}' ({}). Apaga-a primeiro \
(nous forget) ou usa force",
                d.id,
                d.text
            );
        }
    }
    let id = g.next_claim_id()?;
    let draft = ClaimDraft {
        text: cmd.to_string(),
        status: "verified".into(),
        score: 1.0,
        source: "user".into(),
        domain: DOMAIN.into(),
        kind: KIND.into(),
        sensitivity: "public".into(),
        attrs: serde_json::json!({"tipo": "excecao-acao"}).to_string(),
        event_time: now_ts(),
    };
    g.create_claim(&id, &draft)?;
    Ok(g.claim(&id)?.ok_or_else(|| anyhow!("regra nao ficou criada"))?)
}

/// build 4: DESTRUCTIVE command (backup guard; the rule is the
/// user's level 2 gate: the system SUGGESTS the backup and the
/// user decides — system does / user does / not now; never
/// blocks).
/// Deterministic, zero LLM. Catches the verb in the 1st token
/// (del, rd, rmdir, drop, truncate), the dangerous git ones, the
/// PowerShell verbs (remove-item, format-) and the overwrite
/// redirect. ">>" is append (not destructive); "2>&1" and ">>"
/// do not count
pub fn is_destructive(cmd: &str) -> bool {
    let c = norm_pt(cmd);
    if c.is_empty() {
        return false;
    }
    let first = c
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_matches(|ch| matches!(ch, '"' | '\'' | '`'));
    const VERBS: [&str; 5] = ["del", "rd", "rmdir", "drop", "truncate"];
    if VERBS.contains(&first) {
        return true;
    }
    const PHRASES: [&str; 6] = [
        "remove-item",
        "format-",
        "git reset --hard",
        "git clean",
        "git push --force",
        "git push -f",
    ];
    if PHRASES.iter().any(|f| c.contains(f)) {
        return true;
    }
    // overwrite: isolated token ">" or token that STARTS with ">"
    // and is not ">>" (append does not destroy the file)
    c.split_whitespace().any(|t| {
        let b = t.as_bytes();
        b.first() == Some(&b'>') && (t == ">" || (b.len() > 1 && b.get(1) != Some(&b'>')))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    static TMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn temp_graph() -> (std::path::PathBuf, Graph) {
        let n = TMP.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let d = std::env::temp_dir().join(format!(
            "nous-ap-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&d).ok();
        let p = d.join("g.rl");
        let g = Graph::open(p.to_str().unwrap()).unwrap();
        (d, g)
    }

    #[test]
    fn matching_equal_and_prefix_with_boundary() {
        let (d, g) = temp_graph();
        let r = remember(&g, "git status", false).unwrap();
        // equal (normalized: case/accents don't matter)
        assert!(matches!(&match_rule(&g, "git status").unwrap(), Some(c) if c.id == r.id));
        assert!(matches!(&match_rule(&g, "GIT STATUS").unwrap(), Some(c) if c.id == r.id));
        // prefix with word boundary
        assert!(match_rule(&g, "git status --short").unwrap().is_some());
        // word boundary: "git statusx" does NOT match
        assert!(match_rule(&g, "git statusx").unwrap().is_none());
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn short_rule_never_covers_longer_token() {
        // the case the naive prefix caught: "del" vs "delete"
        let (d, g) = temp_graph();
        remember(&g, "del", false).unwrap();
        assert!(match_rule(&g, "del").unwrap().is_some());
        assert!(match_rule(&g, "del arquivo.txt").unwrap().is_some());
        assert!(match_rule(&g, "delete arquivo.txt").unwrap().is_none());
        assert!(match_rule(&g, "delimitar").unwrap().is_none());
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn destructive_catches_the_rule_patterns() {
        // verbs in the 1st token (cmd and PowerShell, lowercase)
        assert!(is_destructive("del arquivo.txt"));
        assert!(is_destructive("RD /S /Q old"));
        assert!(is_destructive("rmdir old"));
        assert!(is_destructive("DROP TABLE usuarios"));
        assert!(is_destructive("truncate db.sqlite"));
        // PowerShell verbs
        assert!(is_destructive("Remove-Item .\\build -Recurse"));
        assert!(is_destructive("Format-Volume -DriveLetter D"));
        // dangerous git
        assert!(is_destructive("git reset --hard HEAD~1"));
        assert!(is_destructive("git clean -fd"));
        assert!(is_destructive("git push --force origin main"));
        assert!(is_destructive("git push -f"));
        // overwrite
        assert!(is_destructive("echo ola > notas.txt"));
        assert!(is_destructive("cat a.txt > b.txt"));
        // quotes in the 1st token
        assert!(is_destructive("\"del\" arquivo.txt"));
    }

    #[test]
    fn destructive_does_not_flag_harmless() {
        // token boundary: "del" inside another word does not count
        assert!(!is_destructive("delete-me.txt existe?"));
        assert!(!is_destructive("dir src"));
        assert!(!is_destructive("git status --porcelain"));
        assert!(!is_destructive("git push origin main"));
        assert!(!is_destructive("git commit -m \"fix\""));
        // append is not overwrite; 2>&1 is not a file
        assert!(!is_destructive("echo ola >> log.txt"));
        assert!(!is_destructive("cmd 2>&1"));
        assert!(!is_destructive("git log -p"));
        assert!(!is_destructive(""));
    }

    #[test]
    fn only_verified_counts_and_duplicate_guard() {
        let (d, g) = temp_graph();
        remember(&g, "dir src", false).unwrap();
        // duplicate (normalized equal) blocks
        let dup = remember(&g, "DIR src", false);
        assert!(dup.is_err(), "a guarda anti-duplicado tem de bloquear");
        // force passes through
        let f = remember(&g, "DIR src", true).unwrap();
        // a rule in dead state does not authorize
        g.update_claim(&f.id, Some("superseded"), None).unwrap();
        assert!(match_rule(&g, "dir src\\sub").unwrap().is_none());
        std::fs::remove_dir_all(&d).ok();
    }
}
