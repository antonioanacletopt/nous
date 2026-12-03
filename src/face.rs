// build 5: a trait da cara da conversa — "um cerebro, duas
// caras". A logica (ask, !, @, guard, review, canvas) vive em
// funcoes que recebem &mut dyn Face; a cara de texto (pipe, ssh,
// log, fallback) e a cara TUI (terminal interativo) so desenham
// e recolhem. Zero logica duplicada entre as duas caras.

use anyhow::Result;

/// o tom de uma linha (a logica decide o tom; a cara decide a cor)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// a linha do user (a TUI mostra a tag "tu"; o texto ignora)
    User,
    /// um cabecalho de acao (a tarefa do agente, o comando a autorizar)
    Title,
    /// texto de apoio (dicas de uso, confirmacoes brandas)
    Meta,
    /// a voz do modelo (respostas; a TUI faz o markdown)
    Body,
    /// uma consulta de memoria do agente
    Memory,
    /// o guard de backup
    Guard,
    /// o painel de revisao
    Review,
    /// sucesso (excecao criada, exit 0, backup feito)
    Ok,
    /// aviso (limites, falhas brandas, status != ok)
    Warning,
    /// erro
    Error,
    /// a saida bruta de um comando
    Output,
    /// 5.10 (A4): uma linha de diff (a TUI colore por sinal: + / -)
    Diff,
}

/// a cara: a logica manda linhas e perguntas; a cara desenha-as
/// e devolve a entrada do user
pub trait Face {
    /// uma linha de saida
    fn line(&mut self, tomo: Tone, s: &str);
    /// uma decisao (autorizar, backup, palavra final): mostra o
    /// rotulo e devolve a linha do user (trim)
    fn question(&mut self, rotulo: &str) -> Result<String>;
    /// a entrada principal (trim). None = EOF (so a cara de texto)
    fn pending_input(&mut self) -> Result<Option<String>>;
    /// o indicador de trabalho (o daemon a responder)
    fn thinking(&mut self, rotulo: &str);
    fn stop_thinking(&mut self);
    /// 5.10 (B): um delta de texto EM STREAM (o modelo a falar, a
    /// medida que chega). Default: ignorar (a cara de texto nao
    /// faz stream — so a resposta final via delta_fim)
    fn delta(&mut self, _s: &str) {}
    /// 5.10 (B): o texto FINAL do stream (autoritativo: segredos
    /// resolvidos). Substitui o que foi em stream. Default: uma
    /// linha normal (a cara de texto mostra a resposta aqui)
    fn delta_end(&mut self, s: &str) {
        self.line(Tone::Body, s);
    }
    /// 5.10 (B): o rid do ask em stream (para o Esc poder cancelar
    /// no daemon). None = o ask terminou. Default: ignorar
    fn stream_rid(&mut self, _rid: Option<&str>) {}
    /// 5.13 (nova sessao): limpar a area da conversa (o /novo).
    /// Default: nada (a cara de texto e um log que rola — nao ha
    /// area para limpar; so a TUI tem)
    fn clear(&mut self) {}
    /// 5.12 (P1.2): o plano da conversa mudou (a tool do agente).
    /// (texto, estado) — a TUI mostra num bloco fixo; a cara de
    /// texto desenha as linhas (o default)
    fn todo(&mut self, tarefas: &[(String, String)]) {
        let feitos = tarefas
            .iter()
            .filter(|(_, e)| e == "concluido")
            .count();
        if tarefas.is_empty() {
            self.line(Tone::Meta, "plano limpo");
            return;
        }
        self.line(
            Tone::Meta,
            &format!("plano ({}/{})", feitos, tarefas.len()),
        );
        for (t, e) in tarefas {
            let m = match e.as_str() {
                "concluido" => "[x]",
                "em_curso" => "[>]",
                _ => "[ ]",
            };
            self.line(Tone::Meta, &format!("{m} {t}"));
        }
    }
}

/// a cara de texto: o REPL de sempre (pipe, ssh, log, fallback
/// quando a TUI nao corre). Sem cores, sem indicador —
/// exatamente o que o user ja tem
pub struct Text;

impl Face for Text {
    fn line(&mut self, _tomo: Tone, s: &str) {
        println!("{s}");
    }
    fn question(&mut self, rotulo: &str) -> Result<String> {
        print!("{rotulo}");
        std::io::Write::flush(&mut std::io::stdout())?;
        let mut r = String::new();
        std::io::stdin().read_line(&mut r)?;
        Ok(r.trim().to_string())
    }
    fn pending_input(&mut self) -> Result<Option<String>> {
        print!("> ");
        std::io::Write::flush(&mut std::io::stdout())?;
        let mut l = String::new();
        if std::io::stdin().read_line(&mut l)? == 0 {
            return Ok(None);
        }
        Ok(Some(l.trim().to_string()))
    }
    fn thinking(&mut self, _rotulo: &str) {}
    fn stop_thinking(&mut self) {}
}
