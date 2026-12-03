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
    /// 5.10 (A4): uma linha de diff (a TUI colore por sinal: + / -)
    Diff,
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
    /// 5.10 (B): um delta de texto EM STREAM (o modelo a falar, a
    /// medida que chega). Default: ignorar (a cara de texto nao
    /// faz stream — so a resposta final via delta_fim)
    fn delta(&mut self, _s: &str) {}
    /// 5.10 (B): o texto FINAL do stream (autoritativo: segredos
    /// resolvidos). Substitui o que foi em stream. Default: uma
    /// linha normal (a cara de texto mostra a resposta aqui)
    fn delta_fim(&mut self, s: &str) {
        self.linha(Tomo::Corpo, s);
    }
    /// 5.10 (B): o rid do ask em stream (para o Esc poder cancelar
    /// no daemon). None = o ask terminou. Default: ignorar
    fn stream_rid(&mut self, _rid: Option<&str>) {}
    /// 5.13 (nova sessao): limpar a area da conversa (o /novo).
    /// Default: nada (a cara de texto e um log que rola — nao ha
    /// area para limpar; so a TUI tem)
    fn limpar(&mut self) {}
    /// 5.12 (P1.2): o plano da conversa mudou (a tool do agente).
    /// (texto, estado) — a TUI mostra num bloco fixo; a cara de
    /// texto desenha as linhas (o default)
    fn todo(&mut self, tarefas: &[(String, String)]) {
        let feitos = tarefas
            .iter()
            .filter(|(_, e)| e == "concluido")
            .count();
        if tarefas.is_empty() {
            self.linha(Tomo::Meta, "plano limpo");
            return;
        }
        self.linha(
            Tomo::Meta,
            &format!("plano ({}/{})", feitos, tarefas.len()),
        );
        for (t, e) in tarefas {
            let m = match e.as_str() {
                "concluido" => "[x]",
                "em_curso" => "[>]",
                _ => "[ ]",
            };
            self.linha(Tomo::Meta, &format!("{m} {t}"));
        }
    }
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
