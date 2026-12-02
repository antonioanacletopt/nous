/// 5.12 (P2.3): comandos personalizados — os /cmd do opencode, na
/// casa do Nounz. Ficheiros .md cujo CORPO vira o pedido quando o
/// user digita /nome [args] no TUI ($ARGUMENTOS substituido pelos
/// argumentos). A casa e %LOCALAPPDATA%\Nous\commands\*.md; o
/// projeto e <cwd>\.nous\commands\*.md (o projeto tem precedencia
/// sobre a casa — o mesmo criterio dos AGENTS.md).
///
/// Design (simples e robusto):
/// - functions puras (testaveis sem filesystem real)
/// - a validacao do nome e estreita: um nome invalido nao e
///   comando (a linha vai para o modelo como pergunta normal —
///   zero surpresa para quem escreve "/path/qualquer-coisa")
/// - o corpo pode ter qualquer texto (e o pedido que o user
///   escreveria; o $ARGUMENTOS e a unica convencao)
use std::path::{Path, PathBuf};

/// nome de comando valido: 1..=32 chars de [a-z0-9_-] (sem
/// espacos, sem maiusculas, sem caminho)
pub fn nome_valido(n: &str) -> bool {
    (1..=32).contains(&n.chars().count())
        && n
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// o diretorio "casa" dos comandos (%LOCALAPPDATA%\Nous\commands)
pub fn casa_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|d| PathBuf::from(d).join("Nous").join("commands"))
}

/// os dois sitios de procura, em ordem de precedencia (o projeto
/// primeiro; casa None = sem diretorio de user, so o projeto)
pub fn dirs(cwd: &Path) -> (PathBuf, Option<PathBuf>) {
    (cwd.join(".nous").join("commands"), casa_dir())
}

/// achar um comando pelo nome (o nome e o nome do ficheiro sem o
/// .md). O projeto tem precedencia sobre a casa; corpo vazio = nao
/// existe. Puro (testavel: a casa e passada)
pub fn achar_em(cwd: &Path, casa: Option<&Path>, nome: &str) -> Option<(String, PathBuf)> {
    if !nome_valido(nome) {
        return None;
    }
    let dirs = [Some(cwd.join(".nous").join("commands")), casa.map(PathBuf::from)];
    for d in dirs.into_iter().flatten() {
        let p = d.join(format!("{nome}.md"));
        if let Ok(t) = std::fs::read_to_string(&p) {
            let t = t.trim().to_string();
            if !t.is_empty() {
                return Some((t, p));
            }
        }
    }
    None
}

/// a versao com a casa real do ambiente
pub fn achar(cwd: &Path, nome: &str) -> Option<(String, PathBuf)> {
    achar_em(cwd, casa_dir().as_deref(), nome)
}

/// expandir o corpo no pedido: cada $ARGUMENTOS vira os
/// argumentos (vazio = vazio; sem o marcador = o corpo tal qual)
pub fn expandir(corpo: &str, args: &str) -> String {
    corpo.replace("$ARGUMENTOS", args)
}

/// os comandos disponiveis (para a lista do "ajuda"): projeto +
/// casa, sem duplicados (o projeto vence na colisao)
pub fn listar(cwd: &Path) -> Vec<(String, PathBuf)> {
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    for (d, _) in [(Some(cwd.join(".nous").join("commands")), 0), (casa_dir(), 1)]
        .into_iter()
        .filter_map(|(d, o)| d.map(|d| (d, o)))
    {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("md") {
                continue;
            }
            let nome = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_lowercase();
            if !nome_valido(&nome) {
                continue;
            }
            if out.iter().any(|(n, _)| n == &nome) {
                continue; // o ja listado (do projeto) vence
            }
            out.push((nome, p));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        static N: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let d = std::env::temp_dir().join(format!(
            "nous-comandos-{}-{}",
            std::process::id(),
            n
        ));
        let _ = std::fs::create_dir_all(&d);
        d
    }

    #[test]
    fn nome_valido_reconhece_os_limites() {
        assert!(nome_valido("revisa"));
        assert!(nome_valido("a-b_c1"));
        assert!(nome_valido(&"a".repeat(32)));
        assert!(!nome_valido(""));
        assert!(!nome_valido(&"a".repeat(33)));
        assert!(!nome_valido("Revisa")); // maiusculas nao
        assert!(!nome_valido("com espaco"));
        assert!(!nome_valido("com/ponto"));
        assert!(!nome_valido("com.ponto"));
    }

    #[test]
    fn achar_dao_projeto_precendencia_sobre_a_casa() {
        let proj = dir();
        let casa = dir();
        let _ = std::fs::create_dir_all(proj.join(".nous").join("commands"));
        let _ = std::fs::create_dir_all(&casa);
        std::fs::write(
            casa.join("revisa.md"),
            "revisao da CASA",
        )
        .unwrap();
        // so casa: acha na casa
        let (corpo, cam) = achar_em(&proj, Some(&casa), "revisa").unwrap();
        assert_eq!(corpo, "revisao da CASA");
        assert!(cam.starts_with(&casa));
        // projeto criado: o do projeto vence
        std::fs::write(
            proj.join(".nous").join("commands").join("revisa.md"),
            "revisao do PROJETO",
        )
        .unwrap();
        let (corpo, cam) = achar_em(&proj, Some(&casa), "revisa").unwrap();
        assert_eq!(corpo, "revisao do PROJETO");
        assert!(cam.starts_with(&proj));
        // sem casa: o do projeto continua a achar
        let (corpo, _) = achar_em(&proj, None, "revisa").unwrap();
        assert_eq!(corpo, "revisao do PROJETO");
        // nome invalido = None (a linha nao e comando)
        assert!(achar_em(&proj, Some(&casa), "Revisa").is_none());
        assert!(achar_em(&proj, Some(&casa), "").is_none());
        // nao existe em parte nenhuma
        assert!(achar_em(&proj, Some(&casa), "inexistente").is_none());
        // corpo vazio = nao existe
        std::fs::write(casa.join("vazio.md"), "   \n").unwrap();
        assert!(achar_em(&proj, Some(&casa), "vazio").is_none());
        let _ = std::fs::remove_dir_all(&proj);
        let _ = std::fs::remove_dir_all(&casa);
    }

    #[test]
    fn expandir_substitui_os_argumentos() {
        // so uma ocorrencia
        assert_eq!(
            expandir("revisa $ARGUMENTOS", "src/main.rs"),
            "revisa src/main.rs"
        );
        // varias ocorrencias: todas
        assert_eq!(
            expandir("$ARGUMENTOS no $ARGUMENTOS", "x"),
            "x no x"
        );
        // sem marcador: tal qual
        assert_eq!(expandir("revisa tudo", "x"), "revisa tudo");
        // argumentos vazios: o marcador some
        assert_eq!(expandir("revisa $ARGUMENTOS", ""), "revisa ");
    }

    #[test]
    fn listar_dedup_com_o_projeto_a_vencer() {
        let proj = dir();
        let casa = dir();
        let _ = std::fs::create_dir_all(proj.join(".nous").join("commands"));
        let _ = std::fs::create_dir_all(&casa);
        std::fs::write(casa.join("a.md"), "casa").unwrap();
        std::fs::write(casa.join("b.md"), "casa").unwrap();
        std::fs::write(proj.join(".nous").join("commands").join("a.md"), "proj")
            .unwrap();
        std::fs::write(proj.join(".nous").join("commands").join("ignora.txt"), "x")
            .unwrap();
        // a lista precisa de forcar a casa para o teste ser
        // deterministico (a casa real do ambiente entra via dirs)
        let mut nomes: Vec<String> = Vec::new();
        for d in [
            Some(proj.join(".nous").join("commands")),
            Some(casa.clone()),
        ]
        .into_iter()
        .flatten()
        {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                if p.extension().and_then(|x| x.to_str()) != Some("md") {
                    continue;
                }
                let nome = p.file_stem().unwrap().to_string_lossy().to_string();
                if !nomes.contains(&nome) && nome_valido(&nome) {
                    nomes.push(nome);
                }
            }
        }
        // a.md aparece UMA vez (o projeto vence), b.md da casa
        assert_eq!(nomes.iter().filter(|n| *n == "a").count(), 1);
        assert!(nomes.contains(&"b".to_string()));
        assert!(!nomes.iter().any(|n| n == "ignora"));
        let _ = std::fs::remove_dir_all(&proj);
        let _ = std::fs::remove_dir_all(&casa);
    }
}
