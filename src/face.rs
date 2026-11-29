// build 5: a trait da cara da conversa — "um cerebro, duas
// caras". A logica (ask, !, @, guard, review, canvas) vive em
// funcoes que recebem &mut dyn Face; a cara de texto (pipe, ssh,
// log, fallback) e a cara TUI (terminal interativo) so desenham
// e recolhem. Zero logica duplicada entre as duas caras.

use anyhow::Result;

/// o tom de uma linha (a logica decide o tom; a cara decide a cor)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tomo {
    /// a linha do user (a TUI mostra a tag "tu"; o texto ignora)
    Tu,
    /// um cabecalho de acao (a tarefa do agente, o comando a autorizar)
    Titulo,
    /// texto de apoio (dicas de uso, confirmacoes brandas)
    Meta,
    /// a voz do modelo (respostas; a TUI faz o markdown)
    Corpo,
    /// uma consulta de memoria do agente
    Memoria,
    /// o guard de backup
    Guard,
    /// o painel de revisao
    Revisao,
    /// sucesso (excecao criada, exit 0, backup feito)
    Ok,
    /// aviso (limites, falhas brandas, status != ok)
    Aviso,
    /// erro
    Erro,
    /// a saida bruta de um comando
    Saida,
}

/// a cara: a logica manda linhas e perguntas; a cara desenha-as
/// e devolve a entrada do user
pub trait Face {
    /// uma linha de saida
    fn linha(&mut self, tomo: Tomo, s: &str);
    /// uma decisao (autorizar, backup, palavra final): mostra o
    /// rotulo e devolve a linha do user (trim)
    fn pergunta(&mut self, rotulo: &str) -> Result<String>;
    /// a entrada principal (trim). None = EOF (so a cara de texto)
    fn entrada(&mut self) -> Result<Option<String>>;
    /// o indicador de trabalho (o daemon a responder)
    fn pensar(&mut self, rotulo: &str);
    fn parar_pensar(&mut self);
}

/// a cara de texto: o REPL de sempre (pipe, ssh, log, fallback
/// quando a TUI nao corre). Sem cores, sem indicador —
/// exatamente o que o user ja tem
pub struct Texto;

impl Face for Texto {
    fn linha(&mut self, _tomo: Tomo, s: &str) {
        println!("{s}");
    }
    fn pergunta(&mut self, rotulo: &str) -> Result<String> {
        print!("{rotulo}");
        std::io::Write::flush(&mut std::io::stdout())?;
        let mut r = String::new();
        std::io::stdin().read_line(&mut r)?;
        Ok(r.trim().to_string())
    }
    fn entrada(&mut self) -> Result<Option<String>> {
        print!("> ");
        std::io::Write::flush(&mut std::io::stdout())?;
        let mut l = String::new();
        if std::io::stdin().read_line(&mut l)? == 0 {
            return Ok(None);
        }
        Ok(Some(l.trim().to_string()))
    }
    fn pensar(&mut self, _rotulo: &str) {}
    fn parar_pensar(&mut self) {}
}
