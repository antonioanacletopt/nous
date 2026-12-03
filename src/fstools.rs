/// BUILD 5.10 (A2): as ferramentas de ficheiros do coding agent —
/// o user e developer (80% codigo) e o agente tem de VER e MUDAR o
/// codigo dele.
///
/// Design (o mesmo dos tools builtin, simples e robusto):
/// - functions puras sobre o filesystem, testaveis sem rede
/// - `base` e o CWD do CHAMADOR (o user trabalha aqui; o daemon pode
///   estar em qualquer CWD). Caminhos relativos resolvem contra `base`
/// - o erro e TEXTO para o modelo (o loop continua; o modelo pode
///   corrigir o caminho ou a chamada)
/// - tudo bounded (linhas, bytes, ficheiros, matches): o resultado
///   entra no prompt da ronda seguinte e nao e um dump
use std::path::{Path, PathBuf};

/// leitura: teto de linhas devolvidas por chamada (o modelo pede
/// o resto com offset/limit — o mesmo criterio do read do opencode)
pub const READ_MAX_LINES: usize = 2000;
/// leitura/grep: teto de bytes de um ficheiro (acima disso e binario
/// ou gigante; o user nao quer que o agente le um .git inteiro).
/// 5.12 (P1.4): MEDIDO — o teto antigo (512KB) deixava o agente CEGO
/// ao proprio daemon.rs (542KB): o grep saltava o ficheiro em
/// silencio e o modelo concluia que os simbolos nao existiam. Um
/// ficheiro de codigo de 4MB ja e anormal; o read pagina (2000
/// linhas por chamada), por isso ler ate 4MB em memoria e barato
pub const READ_MAX_BYTES: u64 = 4 * 1024 * 1024;
/// grep: teto de linhas de resultado (o modelo refina o padrao)
pub const GREP_MAX_LINES: usize = 100;
/// grep: teto de chars por linha no resultado (a linha fica legivel)
pub const GREP_LINE_CAP: usize = 200;
/// grep/glob: teto de ficheiros varridos (bounded: nao escanear a
/// maquina inteira)
pub const WALK_MAX_FILES: usize = 5000;
/// glob: teto de matches devolvidos (um padrao largo nao devolve 10k)
pub const GLOB_MAX_MATCHES: usize = 200;

/// os diretorios que o grep/glob NAO varre (ruidosos e sem valor
/// para o user: dependencias, artefactos, o proprio git)
const GREP_SKIP_DIRS: &[&str] = &[
    "node_modules", ".git", "target", "dist", "build", "out", ".venv", "venv",
    "__pycache__",
    // 5.10 (A4): os snapshots dos asks (nao e codigo do user)
    ".nous",
];

/// resolver um caminho contra a `base` (o CWD do chamador).
/// Absoluto passa tal qual; relativo resolve contra a base. Nao ha
/// sandbox (a maquina e do user; o shell ja executa qualquer coisa) —
/// so nao deixamos o CWD vazio virar um erro: vazio = "."
pub fn resolve_path(base: &Path, p: &str) -> PathBuf {
    let t = p.trim();
    let pb = Path::new(if t.is_empty() { "." } else { t });
    if pb.is_absolute() {
        pb.to_path_buf()
    } else {
        base.join(pb)
    }
}

/// o texto de um ficheiro, se for texto leível. None = binario,
/// gigante, inexistente ou erro de leitura (o caller decide o erro)
fn ler_texto(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > READ_MAX_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.iter().take(8192).any(|&b| b == 0) {
        return None; // NUL nos primeiros 8KB = binario
    }
    Some(String::from_utf8_lossy(&bytes).to_string())
}

/// 5.12 (P2.6): o erro de leitura com ORIENTACAO — o erro diz ao
/// modelo o que fazer a seguir, nao so que falhou (o padrao do
/// opencode/codex: o erro e a proxima acao). Puro, testavel
fn ler_erro_caminho(path: &Path) -> String {
    if !path.exists() {
        // a dica do glob com o nome do ficheiro: o caminho errado
        // e a falha classica (o modelo adivinhou o nome)
        let nome = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        if nome.is_empty() {
            format!("ficheiro nao existe: {}", path.display())
        } else {
            format!(
                "ficheiro nao existe: {}. Confere o caminho (usa \
ficheiro_glob, ex.: '**/{nome}')",
                path.display()
            )
        }
    } else if path.is_dir() {
        format!(
            "{} e um diretorio, nao um ficheiro: usa ficheiro_glob \
para lista-lo",
            path.display()
        )
    } else if std::fs::metadata(path)
        .map(|m| m.len() > READ_MAX_BYTES)
        .unwrap_or(false)
    {
        format!(
            "{} e acima do teto ({} KB): usa ficheiro_procurar para \
localizar o conteudo e le janelas com offset/limit",
            path.display(),
            READ_MAX_BYTES / 1024
        )
    } else {
        format!(
            "{} e binario (nao e texto leivel): nao e lavel por \
esta tool",
            path.display()
        )
    }
}

/// A: LER — o ficheiro com prefixo de linha ("N: "), offset/limit
/// 1-based (o mesmo formato que o agente ja conhece do read). Devolve
/// (texto, (inicio, fim, total)) para o caller montar o rodape
pub fn read_file(base: &Path, p: &str, offset: usize, limit: usize) -> Result<String, String> {
    let path = resolve_path(base, p);
    let texto = match ler_texto(&path) {
        Some(t) => t,
        None => return Err(ler_erro_caminho(&path)),
    };
    let lines: Vec<&str> = texto.lines().collect();
    let total = lines.len();
    let off = offset.saturating_sub(1); // 1-based
    if total == 0 {
        return Ok(format!("(ficheiro vazio: {})\n", path.display()));
    }
    if off >= total {
        return Err(format!(
            "offset {} alem do fim do ficheiro ({} linhas)",
            offset,
            total
        ));
    }
    let lim = if limit == 0 { READ_MAX_LINES } else { limit.min(READ_MAX_LINES) };
    let fim = (off + lim).min(total);
    let mut out = String::new();
    for (i, l) in lines[off..fim].iter().enumerate() {
        out.push_str(&format!("{}: {}\n", off + i + 1, l));
    }
    out.push_str(&format!("(linhas {}-{} de {})\n", off + 1, fim, total));
    Ok(out)
}

/// E: ESCREVER — cria os diretores pais e grava (overwrite). O
/// resultado e curto: o modelo sabe o que fez
pub fn write_file(base: &Path, p: &str, content: &str) -> Result<String, String> {
    let path = resolve_path(base, p);
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("nao consigo criar os diretores de {e}: {}", path.display()))?;
        }
    }
    std::fs::write(&path, content)
        .map_err(|e| format!("nao consigo gravar {} ({e})", path.display()))?;
    Ok(format!(
        "gravado {} ({} chars, {} linhas)",
        path.display(),
        content.chars().count(),
        content.lines().count()
    ))
}

/// D: EDITAR — o oldString/newString do opencode. Match EXATO e
/// UNICO por defeito (a chamada sem contexto suficente e a falha
/// classica: o modelo erra o indent ou a linha); replaceAll troca
/// todas. CRLF: se o ficheiro usa \r\n, o old/new alinham a ele
/// (o match e a gravação ficam na terminacao dominante)
pub fn edit_file(
    base: &Path,
    p: &str,
    old: &str,
    new: &str,
    replace_all: bool,
) -> Result<String, String> {
    let path = resolve_path(base, p);
    if !path.is_file() {
        return Err(format!(
            "ficheiro nao existe: {}. Confere o caminho (usa \
ficheiro_glob, ex.: '**/{}')",
            path.display(),
            path.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default()
        ));
    }
    let texto = match ler_texto(&path) {
        Some(t) => t,
        None => {
            return Err(format!(
                "{} e binario ou acima do teto ({} KB) — usa escrever para reescrever",
                path.display(),
                READ_MAX_BYTES / 1024
            ))
        }
    };
    if old.trim().is_empty() {
        return Err("oldString vazio (nada para localizar)".to_string());
    }
    let crlf = texto.contains("\r\n");
    let old_n = if crlf { old.replace('\n', "\r\n") } else { old.to_string() };
    let new_n = if crlf { new.replace('\n', "\r\n") } else { new.to_string() };
    if old_n == new_n {
        return Err("oldString e newString sao identicos (nada a mudar)".to_string());
    }
    let count = texto.matches(&old_n).count();
    if count == 0 {
        return Err(editar_erro_nao_encontrado(&texto, &old_n));
    }
    if count > 1 && !replace_all {
        return Err(format!(
            "oldString aparece {} vezes; torna-o unico (mais contexto nas \
linhas de volta) ou usa replaceAll=true",
            count
        ));
    }
    let novo = if replace_all {
        texto.replace(&old_n, &new_n)
    } else {
        texto.replacen(&old_n, &new_n, 1)
    };
    std::fs::write(&path, novo)
        .map_err(|e| format!("nao consigo gravar {} ({e})", path.display()))?;
    Ok(format!(
        "editado {} ({} ocorrencia(s))",
        path.display(),
        if replace_all { count } else { 1 }
    ))
}

/// 5.12 (P2.6): o "oldString nao encontrado" com ORIENTACAO — a
/// procura o trecho mais perto (a primeira linha do oldString no
/// ficheiro = "mais perto: linha N") e, se nem isso bater, manda o
/// modelo ler o ficheiro para copiar o texto exato. Puro, testavel
fn editar_erro_nao_encontrado(texto: &str, old: &str) -> String {
    let base = "oldString nao encontrado no ficheiro (confirma o texto \
EXATO, com a indentacao e as linhas certas)";
    // a primeira linha nao vazia do oldString (o trecho mais
    // provavel de bater num linha do ficheiro)
    let primeira = old
        .lines()
        .map(|l| l.trim().to_string())
        .find(|l| !l.is_empty());
    match primeira {
        Some(p) => {
            let trecho: String = p.chars().take(120).collect();
            let line = texto
                .lines()
                .position(|l| l.trim().contains(&trecho));
            match line {
                Some(n) => {
                    let context: String =
                        texto.lines().nth(n).unwrap_or("").chars().take(160).collect();
                    // 1-based (o user conta linhas como o ler mostra)
                    format!(
                        "{base} — mais perto: a linha {} tem \
'{context}' (bate com a 1a linha do oldString). Confere o contexto \
a volta, a indentacao e as quebras; se continuar sem bater, le o \
ficheiro (ficheiro_ler) para copiar o texto exato",
                        n + 1
                    )
                }
                None => format!(
                    "{base} — nenhuma linha do oldString aparece no \
ficheiro: le o ficheiro (ficheiro_ler) para copiar o texto exato"
                ),
            }
        }
        None => format!("{base} — le o ficheiro (ficheiro_ler) para o ver"),
    }
}

/// as linhas de um ficheiro que contem o padrao (case-insensitive),
/// "path:linha: texto", ate o cap global (o caller reparte)
fn grep_ficheiro(path: &Path, padrao: &str, cap: &mut usize) -> String {
    if *cap <= 0 {
        return String::new();
    }
    let texto = match ler_texto(path) {
        Some(t) => t,
        None => return String::new(),
    };
    let low_pat = padrao.to_lowercase();
    let mut out = String::new();
    for (i, l) in texto.lines().enumerate() {
        if *cap <= 0 {
            break;
        }
        if l.to_lowercase().contains(&low_pat) {
            let trecho: String = l.chars().take(GREP_LINE_CAP).collect();
            out.push_str(&format!(
                "{}:{}: {}\n",
                path.display(),
                i + 1,
                trecho.trim_end()
            ));
            *cap -= 1;
        }
    }
    out
}

/// varrer um diretorio recursivo (bounded: WALK_MAX_FILES, sem os
/// diretorios ruidosos). O callback recebe cada ficheiro
fn walk(d: &Path, limite: &mut usize, f: &mut impl FnMut(&Path)) {
    if *limite <= 0 {
        return;
    }
    let rd = match std::fs::read_dir(d) {
        Ok(r) => r,
        Err(_) => return,
    };
    for e in rd.flatten() {
        if *limite <= 0 {
            return;
        }
        let p = e.path();
        if p.is_dir() {
            let nome = e.file_name().to_string_lossy().to_string();
            if !GREP_SKIP_DIRS.contains(&nome.as_str()) {
                walk(&p, limite, f);
            }
        } else if p.is_file() {
            *limite -= 1;
            f(&p);
        }
    }
}

/// P: PROCURAR (grep) — substring case-insensitive num ficheiro ou
/// num diretorio (varrido, bounded). `caminho` vazio = a base (o
/// CWD do user)
pub fn search_text(base: &Path, padrao: &str, caminho: Option<&str>) -> Result<String, String> {
    if padrao.trim().is_empty() {
        return Err("padrao de procura vazio".to_string());
    }
    let alvo = match caminho {
        Some(c) if !c.trim().is_empty() => resolve_path(base, c),
        _ => base.to_path_buf(),
    };
    if !alvo.exists() {
        return Err(format!(
            "caminho nao existe: {}. Confere o caminho (usa \
ficheiro_glob, ex.: '**/{}')",
            alvo.display(),
            alvo.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default()
        ));
    }
    let mut cap = GREP_MAX_LINES;
    let mut out = String::new();
    if alvo.is_file() {
        out = grep_ficheiro(&alvo, padrao, &mut cap);
    } else {
        let mut files = WALK_MAX_FILES;
        walk(&alvo, &mut files, &mut |f| {
            out.push_str(&grep_ficheiro(f, padrao, &mut cap));
        });
    }
    if out.trim().is_empty() {
        // 5.12 (P2.6): sem resultados e tambem orientacao (o
        // modelo refina em vez de repetir a mesma procura)
        Ok(format!(
            "nenhum resultado para {padrao:?} em {}. A procura e sem \
distincao de caixa; tenta um trecho mais curto ou confere a grafia",
            alvo.display()
        ))
    } else {
        Ok(out)
    }
}

/// G: GLOB — o padrao de caminhos (*, **, ?) contra a base. Devolve
/// os caminhos relativos, um por linha, ate GLOB_MAX_MATCHES
pub fn glob_search(base: &Path, padrao: &str) -> Result<String, String> {
    if padrao.trim().is_empty() {
        return Err("padrao glob vazio".to_string());
    }
    let pats: Vec<String> = padrao
        .split(['/', '\\'])
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let mut matches: Vec<String> = Vec::new();
    let mut files = WALK_MAX_FILES;
    walk(base, &mut files, &mut |f| {
        if matches.len() >= GLOB_MAX_MATCHES {
            return;
        }
        let rel = f.strip_prefix(base).unwrap_or(f);
        let comps: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_string())
            .collect();
        if rec_glob(&pats, &comps) {
            matches.push(rel.to_string_lossy().to_string());
        }
    });
    if matches.is_empty() {
        // 5.12 (P2.6): sem matches e orientacao (o padrao e a
        // variavel classica: a pasta pode nao existir)
        Ok(format!(
            "nenhum caminho para {padrao:?} em {}. Confere o padrao \
(ex.: 'src/**/*.rs') e que a pasta existe",
            base.display()
        ))
    } else {
        Ok(matches.join("\n"))
    }
}

/// match de glob por segmentos: "**" = zero ou mais segmentos, o
/// resto e wildcard simples (* = qualquer sequecia, ? = um char)
fn rec_glob(pat: &[String], comps: &[String]) -> bool {
    match (pat.first(), comps.first()) {
        (None, None) => true,
        (Some(p), _) if p == "**" => {
            if rec_glob(&pat[1..], comps) {
                return true;
            }
            !comps.is_empty() && rec_glob(pat, &comps[1..])
        }
        (Some(p), Some(c)) => seg_match(p, c) && rec_glob(&pat[1..], &comps[1..]),
        _ => false,
    }
}

/// um segmento: wildcard (* / ?) sobre o nome do ficheiro/diretorio
fn seg_match(pat: &str, name: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let n: Vec<char> = name.chars().collect();
    let (mut i, mut j, mut star, mut m) = (0usize, 0usize, None::<usize>, 0usize);
    while j < n.len() {
        if i < p.len() && (p[i] == n[j] || p[i] == '?') {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == '*' {
            star = Some(i);
            m = j;
            i += 1;
        } else if let Some(s) = star {
            i = s + 1;
            m += 1;
            j = m;
        } else {
            return false;
        }
    }
    while i < p.len() && p[i] == '*' {
        i += 1;
    }
    i == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> PathBuf {
        // unico por chamada: os testes correm em paralelo no mesmo
        // processo e um diretorio partilhado contamina os walks
        // (um .txt de outro teste bate num glob deste)
        static N: std::sync::atomic::AtomicU64 =
            std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let d = std::env::temp_dir().join(format!(
            "nous-fstools-{}-{}",
            std::process::id(),
            n
        ));
        let _ = std::fs::create_dir_all(&d);
        d
    }

    #[test]
    fn resolver_junta_relativo_e_passa_absoluto() {
        let base = Path::new("C:\\proj");
        assert_eq!(resolve_path(base, "src\\a.rs"), PathBuf::from("C:\\proj\\src\\a.rs"));
        assert_eq!(resolve_path(base, "C:\\outro\\b.rs"), PathBuf::from("C:\\outro\\b.rs"));
        // vazio = a propria base (".")
        assert!(resolve_path(base, "").to_string_lossy().contains("proj"));
    }

    #[test]
    fn ler_mostra_linhas_com_prefixo_e_rodape() {
        let d = dir();
        let p = d.join("a.txt");
        std::fs::write(&p, "alpha\nbravo\ncarola\ndelta\n").unwrap();
        let out = read_file(&d, "a.txt", 1, 0).unwrap();
        assert!(out.contains("1: alpha"));
        assert!(out.contains("4: delta"));
        assert!(out.contains("(linhas 1-4 de 4)"));
        // offset 2, limit 2 = so o meio
        let out = read_file(&d, "a.txt", 2, 2).unwrap();
        assert!(out.contains("2: bravo"));
        assert!(out.contains("3: carola"));
        assert!(!out.contains("alpha"));
        assert!(out.contains("(linhas 2-3 de 4)"));
    }

    #[test]
    fn ler_rejeita_inexistente_e_offset_alem() {
        let d = dir();
        assert!(read_file(&d, "nao-existe.txt", 1, 0).is_err());
        std::fs::write(d.join("b.txt"), "x\n").unwrap();
        assert!(read_file(&d, "b.txt", 5, 0).is_err());
    }

    #[test]
    fn escrever_cria_os_pais_e_grava() {
        let d = dir();
        let out = write_file(&d, "sub\\novo\\c.txt", "ola\n").unwrap();
        assert!(out.contains("gravado"));
        assert_eq!(std::fs::read_to_string(d.join("sub\\novo\\c.txt")).unwrap(), "ola\n");
    }

    #[test]
    fn editar_troca_o_unico_e_rejeita_ambiguo() {
        let d = dir();
        let p = d.join("e.txt");
        std::fs::write(&p, "let a = 1;\nlet b = 2;\nlet a = 3;\n").unwrap();
        // unico
        edit_file(&d, "e.txt", "let b = 2;", "let b = 20;", false).unwrap();
        assert!(std::fs::read_to_string(&p).unwrap().contains("let b = 20;"));
        // ambiguo (dois "let a =") sem replaceAll = erro
        assert!(edit_file(&d, "e.txt", "let a", "let z", false).is_err());
        // replaceAll troca tudo
        edit_file(&d, "e.txt", "let a", "let z", true).unwrap();
        let fim = std::fs::read_to_string(&p).unwrap();
        assert_eq!(fim.matches("let z").count(), 2);
        assert!(!fim.contains("let a"));
        // old nao encontrado = erro
        assert!(edit_file(&d, "e.txt", "nao-ha", "x", false).is_err());
        // identico = erro
        assert!(edit_file(&d, "e.txt", "let z", "let z", false).is_err());
    }

    #[test]
    fn editar_alinha_o_crlf_do_ficheiro() {
        let d = dir();
        let p = d.join("c.txt");
        std::fs::write(&p, "linha1\r\nalvo\r\nlinha3\r\n").unwrap();
        // o old envia \n; o ficheiro e \r\n — tem de bater
        edit_file(&d, "c.txt", "alvo", "TROCA", false).unwrap();
        let fim = std::fs::read(&p).unwrap();
        let s = String::from_utf8_lossy(&fim).to_string();
        assert!(s.contains("linha1\r\nTROCA\r\nlinha3\r\n"));
    }

    #[test]
    fn procurar_acha_em_ficheiro_e_em_diretorio() {
        let d = dir();
        std::fs::write(d.join("x.rs"), "fn main() {\n  // alvo aqui\n}\n").unwrap();
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("sub\\y.rs"), "pub struct Alvo;\n").unwrap();
        // num ficheiro
        let out = search_text(&d, "alvo", Some("x.rs")).unwrap();
        assert!(out.contains("x.rs"));
        assert!(out.contains("alvo aqui"));
        // no diretorio (varre o sub)
        let out = search_text(&d, "alvo", None).unwrap();
        assert!(out.contains("x.rs"));
        assert!(out.contains("y.rs"));
        // sem resultados
        let out = search_text(&d, "zzz-nao-ha", None).unwrap();
        assert!(out.contains("nenhum resultado"));
    }

    #[test]
    fn procurar_acha_em_ficheiro_grande_acima_do_antigo_teto() {
        // 5.12 (P1.4): regressao do MEDIDO — o teto antigo (512KB)
        // deixava o grep cego ao daemon.rs (542KB): saltava em
        // silencio e o modelo concluia que os simbolos nao existiam.
        // Um ficheiro de ~600KB (acima do teto antigo, abaixo do
        // novo) tem de ser procuravel
        let d = dir();
        let p = d.join("grande.rs");
        let mut s = String::new();
        // ~600KB de linhas de recheio + o simbolo no fim (o caso do
        // daemon.rs: o simbolo existe, so que o ficheiro e grande)
        while s.len() < 600 * 1024 {
            s.push_str("fn recheio() { /* linha de recheio do arquivo */ }\n");
        }
        s.push_str("fn simbolo_escondido_no_fim() {}\n");
        std::fs::write(&p, s).unwrap();
        let out = search_text(&d, "simbolo_escondido", None).unwrap();
        assert!(out.contains("grande.rs"), "{out}");
        assert!(out.contains("simbolo_escondido_no_fim"), "{out}");
    }

    #[test]
    fn glob_bate_as_padroes() {
        let d = dir();
        std::fs::create_dir_all(d.join("src\\deeper")).unwrap();
        std::fs::write(d.join("src\\a.rs"), "").unwrap();
        std::fs::write(d.join("src\\deeper\\b.rs"), "").unwrap();
        std::fs::write(d.join("src\\c.txt"), "").unwrap();
        let out = glob_search(&d, "**/*.rs").unwrap();
        assert!(out.contains("src\\a.rs"));
        assert!(out.contains("src\\deeper\\b.rs"));
        assert!(!out.contains("c.txt"));
        let out = glob_search(&d, "src/*.rs").unwrap();
        assert!(out.contains("src\\a.rs"));
        assert!(!out.contains("deeper"));
        // so na raiz; c.txt esta em src = sem match (a mensagem do
        // "nenhum" ecoa o padrao — o marcador e a prova)
        let out = glob_search(&d, "*.txt").unwrap();
        assert!(out.contains("nenhum caminho"));
        assert!(glob_search(&d, "src/c.txt").unwrap().contains("c.txt"));
    }

    // --- 5.12 (P2.6): os erros orientam o modelo (a proxima acao) ---

    #[test]
    fn p26_ler_distingue_as_causas_do_erro() {
        let d = dir();
        // inexistente: a dica do glob com o nome do ficheiro
        let e = read_file(&d, "nao-ha.txt", 1, 0).unwrap_err();
        assert!(e.contains("ficheiro nao existe"), "{e}");
        assert!(e.contains("ficheiro_glob"), "{e}");
        assert!(e.contains("**/nao-ha.txt"), "{e}");
        // diretorio: manda para o glob
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let e = read_file(&d, "sub", 1, 0).unwrap_err();
        assert!(e.contains("e um diretorio"), "{e}");
        assert!(e.contains("ficheiro_glob"), "{e}");
        // binario (NUL nos primeiros bytes)
        std::fs::write(d.join("b.bin"), [0u8, 1, 2, 3]).unwrap();
        let e = read_file(&d, "b.bin", 1, 0).unwrap_err();
        assert!(e.contains("binario"), "{e}");
        // acima do teto (4MB): manda para o procurar + janelas
        std::fs::write(
            d.join("grande.txt"),
            "x".repeat((READ_MAX_BYTES as usize) + 16),
        )
        .unwrap();
        let e = read_file(&d, "grande.txt", 1, 0).unwrap_err();
        assert!(e.contains("acima do teto"), "{e}");
        assert!(e.contains("ficheiro_procurar"), "{e}");
    }

    #[test]
    fn p26_editar_diz_o_que_fazer_quando_nao_bate() {
        let d = dir();
        let p = d.join("e.rs");
        // inexistente: a dica do glob
        let e = edit_file(&d, "nao-ha.rs", "a", "b", false).unwrap_err();
        assert!(e.contains("ficheiro nao existe"), "{e}");
        assert!(e.contains("ficheiro_glob"), "{e}");
        // oldString sem bater, mas a 1a linha bate numa linha =
        // "mais perto: a linha N"
        std::fs::write(
            &p,
            "fn main() {\n    let x = 1;\n    // comentario\n}\n",
        )
        .unwrap();
        // o old INTEIRO nao bate (a 2a linha esta sem a indentacao
        // certa), mas a 1a linha bate numa linha do ficheiro
        let e = edit_file(
            &d,
            "e.rs",
            "let x = 1;\n// comentario",
            "let x = 2;\n// comentario",
            false,
        )
        .unwrap_err();
        assert!(e.contains("nao encontrado"), "{e}");
        assert!(e.contains("mais perto"), "{e}");
        assert!(e.contains("linha 2"), "{e}");
        // nem a 1a linha bate = manda ler o ficheiro
        let e = edit_file(&d, "e.rs", "let z = 999;", "y", false).unwrap_err();
        assert!(e.contains("nenhuma linha do oldString"), "{e}");
        assert!(e.contains("ficheiro_ler"), "{e}");
        // ambiguo: a orientacao ja existia (mais contexto / replaceAll)
        std::fs::write(&p, "let a = 1;\nlet a = 2;\n").unwrap();
        let e = edit_file(&d, "e.rs", "let a", "let b", false).unwrap_err();
        assert!(e.contains("2 vezes"), "{e}");
        assert!(e.contains("replaceAll"), "{e}");
    }

    #[test]
    fn p26_procurar_e_glob_orientam_sem_resultados() {
        let d = dir();
        // procurar: caminho inexistente = dica do glob
        let e = search_text(&d, "x", Some("pasta-nao-ha")).unwrap_err();
        assert!(e.contains("caminho nao existe"), "{e}");
        assert!(e.contains("ficheiro_glob"), "{e}");
        // procurar: sem resultados = refina (trecho mais curto)
        std::fs::write(d.join("a.rs"), "fn main() {}\n").unwrap();
        let out = search_text(&d, "zzz-nao-ha", None).unwrap();
        assert!(out.contains("nenhum resultado"), "{out}");
        assert!(out.contains("tenta um trecho mais curto"), "{out}");
        // glob: sem matches = confere o padrao
        let out = glob_search(&d, "*.nao-ha").unwrap();
        assert!(out.contains("nenhum caminho"), "{out}");
        assert!(out.contains("Confere o padrao"), "{out}");
    }

    #[test]
    fn seg_match_faz_wildcard() {
        assert!(seg_match("*.rs", "a.rs"));
        assert!(seg_match("*.rs", "ab.rs"));
        assert!(!seg_match("*.rs", "a.txt"));
        assert!(seg_match("a?c", "abc"));
        assert!(!seg_match("a?c", "abbc"));
        assert!(seg_match("abc", "abc"));
        assert!(seg_match("a*c*e", "axxxcyyyze"));
        assert!(!seg_match("a*c*e", "axxxc"));
    }
}
