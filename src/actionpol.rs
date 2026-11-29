/// build 2 (g): politica de acao — por DEFECTO tudo pede
/// autorizacao; as excecoes vivem no grafo.
///
/// - excecao = claim kind="action-rule" (dominio "acoes"); so o
///   status "verified" conta. Nao ha caminho de inferencia: a
///   excecao nasce do "S=sempre" do user no momento da aprovar
///   (a palavra do dono, a mesma disciplina do taskrules: regras
///   de comportamento sao aprovadas por humano, nao inferidas)
/// - matching deterministico em codigo (zero LLM): igual
///   normalizado ou prefixo com fronteira de palavra. A regra
///   "git status" cobre "git status --short" mas nunca "git
///   statusx"; a regra "del" nunca cobre "delete"
/// - o default (sem regra) e pedir. A excecao e a desviacao e a
///   desviacao tem de ser visivel (claim no grafo; auditar com
///   `nous rules` / `nous claim <id>`, retirar com `nous forget`)
use crate::graph::{Claim, ClaimDraft, Graph};
use crate::raw::now_ts;
use crate::text::norm_pt;
use anyhow::{anyhow, Result};

pub const KIND: &str = "action-rule";
pub const DOMAIN: &str = "acoes";

/// a excecao viva (verified) que casa com o comando; None =
/// pedido so e "por defeito pede" (o caller pergunta ao user)
pub fn match_rule(g: &Graph, cmd: &str) -> Result<Option<Claim>> {
    let c = norm_pt(cmd);
    if c.is_empty() {
        return Ok(None);
    }
    // o grafo inteiro: as regras podem ter nascido ha semanas
    // (o ask faz o mesmo scan em cada pergunta; sem LLM)
    for r in g.list_claims(100_000)? {
        if r.kind != KIND || r.status != "verified" {
            continue;
        }
        let rule = norm_pt(&r.text);
        if rule.is_empty() {
            continue;
        }
        // igual normalizado OU prefixo com fronteira de palavra
        // (regra + espaco): "del" nao casa com "delete" porque
        // apos o "del" vem "e", nao espaco
        if c == rule || c.starts_with(&format!("{rule} ")) {
            return Ok(Some(r));
        }
    }
    Ok(None)
}

/// aprovar "sempre" no momento = excecao explícita: nasce
/// verified (a aprovacao e o ato do user, nao uma proposta a
/// confirmar de novo). A guarda anti-duplicado (partilhada com o
/// taskrules, generalizada por kind) bloqueia a menos que force.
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

/// build 4: comando DESTRUTIVO (guard de backup; a regra e o gate
/// nivel 2 do user: o sistema SUGERE o backup e o user decide —
/// sistema faz / user faz / nao agora; nunca bloqueia).
/// Deterministico, zero LLM. Apanha o verbo no 1o token (del, rd,
/// rmdir, drop, truncate), os git perigosos, os verbos PowerShell
/// (remove-item, format-) e a redirect de sobrescricao. ">>" e
/// apensar (nao destrutivo); "2>&1" e ">>" nao contam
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
    const VERBOS: [&str; 5] = ["del", "rd", "rmdir", "drop", "truncate"];
    if VERBOS.contains(&first) {
        return true;
    }
    const FRASES: [&str; 6] = [
        "remove-item",
        "format-",
        "git reset --hard",
        "git clean",
        "git push --force",
        "git push -f",
    ];
    if FRASES.iter().any(|f| c.contains(f)) {
        return true;
    }
    // sobrescricao: token isolado ">" ou token que COMECA por ">"
    // e nao e ">>" (apensar nao destrui o ficheiro)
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
    fn matching_igual_e_prefixo_com_fronteira() {
        let (d, g) = temp_graph();
        let r = remember(&g, "git status", false).unwrap();
        // igual (normalizado: maiusculas/acentos nao importam)
        assert!(matches!(&match_rule(&g, "git status").unwrap(), Some(c) if c.id == r.id));
        assert!(matches!(&match_rule(&g, "GIT STATUS").unwrap(), Some(c) if c.id == r.id));
        // prefixo com fronteira de palavra
        assert!(match_rule(&g, "git status --short").unwrap().is_some());
        // fronteira de palavra: "git statusx" NAO casa
        assert!(match_rule(&g, "git statusx").unwrap().is_none());
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn regra_curta_nunca_cobre_token_mais_longo() {
        // o caso que o prefixo ingenuo apanhava: "del" vs "delete"
        let (d, g) = temp_graph();
        remember(&g, "del", false).unwrap();
        assert!(match_rule(&g, "del").unwrap().is_some());
        assert!(match_rule(&g, "del arquivo.txt").unwrap().is_some());
        assert!(match_rule(&g, "delete arquivo.txt").unwrap().is_none());
        assert!(match_rule(&g, "delimitar").unwrap().is_none());
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn destrutivo_apanha_os_padroes_da_regra() {
        // verbos no 1o token (cmd e PowerShell, minusculas)
        assert!(is_destructive("del arquivo.txt"));
        assert!(is_destructive("RD /S /Q old"));
        assert!(is_destructive("rmdir old"));
        assert!(is_destructive("DROP TABLE usuarios"));
        assert!(is_destructive("truncate db.sqlite"));
        // verbos PowerShell
        assert!(is_destructive("Remove-Item .\\build -Recurse"));
        assert!(is_destructive("Format-Volume -DriveLetter D"));
        // git perigosos
        assert!(is_destructive("git reset --hard HEAD~1"));
        assert!(is_destructive("git clean -fd"));
        assert!(is_destructive("git push --force origin main"));
        assert!(is_destructive("git push -f"));
        // sobrescricao
        assert!(is_destructive("echo ola > notas.txt"));
        assert!(is_destructive("cat a.txt > b.txt"));
        // quotes no 1o token
        assert!(is_destructive("\"del\" arquivo.txt"));
    }

    #[test]
    fn destrutivo_nao_apalha_com_inofensivo() {
        // fronteira de token: "del" dentro de outra palavra nao conta
        assert!(!is_destructive("delete-me.txt existe?"));
        assert!(!is_destructive("dir src"));
        assert!(!is_destructive("git status --porcelain"));
        assert!(!is_destructive("git push origin main"));
        assert!(!is_destructive("git commit -m \"fix\""));
        // apensar nao e sobrescrever; 2>&1 nao e ficheiro
        assert!(!is_destructive("echo ola >> log.txt"));
        assert!(!is_destructive("cmd 2>&1"));
        assert!(!is_destructive("git log -p"));
        assert!(!is_destructive(""));
    }

    #[test]
    fn so_verified_conta_e_guarda_anti_duplicado() {
        let (d, g) = temp_graph();
        remember(&g, "dir src", false).unwrap();
        // duplicado (igual normalizado) bloqueia
        let dup = remember(&g, "DIR src", false);
        assert!(dup.is_err(), "a guarda anti-duplicado tem de bloquear");
        // force passa
        let f = remember(&g, "DIR src", true).unwrap();
        // uma regra em estado morto nao autoriza
        g.update_claim(&f.id, Some("superseded"), None).unwrap();
        assert!(match_rule(&g, "dir src\\sub").unwrap().is_none());
        std::fs::remove_dir_all(&d).ok();
    }
}
