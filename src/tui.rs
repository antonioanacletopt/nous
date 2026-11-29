// build 5: a cara TUI — o ecrã completo (cabecalho, mensagens,
// entrada, rodape) para o terminal interativo. A logica da
// conversa (o cerebro, em main.rs) corre num fio proprio e fala
// com esta cara pela trait Face (face.rs) atraves de um canal: a
// TUI so desenha e recolhe teclas. Sem TTY nao ha TUI: o caller
// cai para a cara de texto.

use crate::face::{Face, Tomo};
use anyhow::Result;
use crossterm::event::{Event as CEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use crossterm::execute;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

// o tipo do ecrã (no ratatui 0.29 o modulo terminal e privado; o
// Terminal e re-exportado a raiz, generico no backend)
type TScreen = ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// o pedido do cerebro para a TUI (o cerebro corre noutro fio; o
/// canal e unidireccional e a resposta de entrada/pergunta usa um
/// canal de uso unico)
pub enum Pedido {
    Linha(Tomo, String),
    Pensar(String),
    PararPensar,
    Entrada { dev: mpsc::Sender<Option<String>> },
    Pergunta { rotulo: String, dev: mpsc::Sender<String> },
    Fim,
}

/// a Face do cerebro quando a conversa corre para a TUI (fio
/// proprio; as linhas so saem, as entradas bloqueiam ate ao
/// user)
struct Remota {
    tx: mpsc::Sender<Pedido>,
}

impl Face for Remota {
    fn linha(&mut self, tomo: Tomo, s: &str) {
        self.tx.send(Pedido::Linha(tomo, s.to_string())).ok();
    }
    fn pergunta(&mut self, rotulo: &str) -> Result<String> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(Pedido::Pergunta {
                rotulo: rotulo.to_string(),
                dev: tx,
            })
            .map_err(|e| anyhow::anyhow!("a TUI saiu: {e}"))?;
        rx.recv().map_err(|e| anyhow::anyhow!("a TUI saiu antes da resposta: {e}"))
    }
    fn entrada(&mut self) -> Result<Option<String>> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(Pedido::Entrada { dev: tx })
            .map_err(|e| anyhow::anyhow!("a TUI saiu: {e}"))?;
        rx.recv().map_err(|e| anyhow::anyhow!("a TUI saiu antes da resposta: {e}"))
    }
    fn pensar(&mut self, rotulo: &str) {
        self.tx.send(Pedido::Pensar(rotulo.to_string())).ok();
    }
    fn parar_pensar(&mut self) {
        self.tx.send(Pedido::PararPensar).ok();
    }
}

struct Msg {
    tomo: Tomo,
    texto: String,
}

/// o estado desenhavel da TUI (a logica da conversa NUNCA toca
/// nele directamente: so os Pedidos do cerebro e as teclas)
struct Tui {
    msgs: Vec<Msg>,
    input: String,
    // byte offset do cursor (sempre em fronteira de char)
    cursor: usize,
    historico: Vec<String>,
    hist: Option<usize>,
    // a decisao pendente do cerebro (o rotulo vai para o rodape)
    pergunta: Option<(String, mpsc::Sender<String>)>,
    // a entrada principal pendente
    entrada: Option<mpsc::Sender<Option<String>>>,
    // o indicador "a pensar" (rotulo + quando comecou)
    pensando: Option<(String, Instant)>,
    // linhas de scroll para tras (0 = no fim)
    tras: usize,
    fim: bool,
}

impl Tui {
    fn novo() -> Self {
        Tui {
            msgs: Vec::new(),
            input: String::new(),
            cursor: 0,
            historico: Vec::new(),
            hist: None,
            pergunta: None,
            entrada: None,
            pensando: None,
            tras: 0,
            fim: false,
        }
    }

    fn msg(&mut self, tomo: Tomo, texto: String) {
        self.msgs.push(Msg { tomo, texto });
        self.tras = 0; // uma mensagem nova volta ao fim
    }

    /// Enter: a linha vai para a decisao pendente (se ha) ou para
    /// a entrada principal do cerebro
    fn enviar(&mut self) {
        let linha = self.input.trim().to_string();
        self.input.clear();
        self.cursor = 0;
        self.hist = None;
        if !linha.is_empty() {
            self.historico.push(linha.clone());
            self.msg(Tomo::Tu, linha.clone());
        }
        if let Some((_, dev)) = self.pergunta.take() {
            dev.send(linha).ok();
        } else if let Some(dev) = self.entrada.take() {
            dev.send(Some(linha)).ok();
        }
    }

    fn tecla(&mut self, k: KeyEvent) {
        // MEDIDO (screenshot do user): no Windows o crossterm
        // entrega a tecla DUAS vezes (Press e Release no campo
        // kind); tratar os dois eventos duplicava cada caracter
        // ("ola" -> "oolláa"). So Press/Repeat inserem
        if k.kind == KeyEventKind::Release {
            return;
        }
        match k.code {
            KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                self.fim = true;
            }
            KeyCode::Enter => self.enviar(),
            KeyCode::Backspace => {
                if self.cursor > 0 {
                    let start = self.input[..self.cursor]
                        .char_indices()
                        .next_back()
                        .map(|(i, _)| i)
                        .unwrap_or(0);
                    self.input.replace_range(start..self.cursor, "");
                    self.cursor = start;
                }
                self.hist = None;
            }
            KeyCode::Char(c) => {
                self.input.insert(self.cursor, c);
                self.cursor += c.len_utf8();
                self.hist = None;
            }
            KeyCode::Left => {
                if self.cursor > 0 {
                    let start = self.input[..self.cursor]
                        .char_indices()
                        .next_back()
                        .map(|(i, _)| i)
                        .unwrap_or(0);
                    self.cursor = start;
                }
            }
            KeyCode::Right => {
                if self.cursor < self.input.len() {
                    let next = self.input[self.cursor..]
                        .char_indices()
                        .next()
                        .map(|(_, c)| c.len_utf8())
                        .unwrap_or(1);
                    self.cursor += next;
                }
            }
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.input.len(),
            KeyCode::Esc => {
                self.input.clear();
                self.cursor = 0;
            }
            KeyCode::Up => self.hist_prev(),
            KeyCode::Down => self.hist_next(),
            KeyCode::PageUp => self.tras = self.tras.saturating_add(10),
            KeyCode::PageDown => self.tras = self.tras.saturating_sub(10),
            _ => {}
        }
    }

    fn hist_prev(&mut self) {
        if self.historico.is_empty() {
            return;
        }
        let n = self.historico.len();
        let i = match self.hist {
            Some(i) if i > 0 => i - 1,
            Some(_) => 0,
            None => n - 1,
        };
        self.hist = Some(i);
        self.input = self.historico[i].clone();
        self.cursor = self.input.len();
    }

    fn hist_next(&mut self) {
        if let Some(i) = self.hist {
            if i == 0 {
                self.hist = None;
                self.input.clear();
                self.cursor = 0;
            } else {
                self.hist = Some(i - 1);
                self.input = self.historico[i - 1].clone();
                self.cursor = self.input.len();
            }
        }
    }
}

fn estilo(tomo: Tomo) -> Style {
    match tomo {
        Tomo::Titulo => Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
        Tomo::Meta => Style::default().add_modifier(Modifier::DIM),
        Tomo::Memoria => Style::default().fg(Color::Blue),
        Tomo::Guard => Style::default().fg(Color::Yellow),
        Tomo::Revisao => Style::default().fg(Color::Magenta),
        Tomo::Ok => Style::default().fg(Color::Green),
        Tomo::Aviso => Style::default().fg(Color::Yellow),
        Tomo::Erro => Style::default().fg(Color::Red),
        Tomo::Saida => Style::default().add_modifier(Modifier::DIM),
        Tomo::Tu | Tomo::Corpo => Style::default(),
    }
}

/// build 5: o markdown minimo e deterministico das respostas —
/// so o que os modelos na verdade escrevem: titulos, **bold**,
/// `inline code` e blocos ``` (com a lingua). Funcao pura:
// testavel sem terminal.
fn render_markdown(texto: &str) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut em_codigo = false;
    for linha in texto.lines() {
        let t = linha.trim_end();
        if let Some(rest) = t.strip_prefix("```") {
            if em_codigo {
                em_codigo = false;
            } else {
                em_codigo = true;
                let lang = rest.trim();
                if !lang.is_empty() {
                    out.push(Line::from(Span::styled(
                        format!("[{lang}]"),
                        Style::default().add_modifier(Modifier::DIM),
                    )));
                }
            }
            continue;
        }
        if em_codigo {
            out.push(Line::from(vec![
                Span::styled("| ", Style::default().add_modifier(Modifier::DIM)),
                Span::styled(
                    t.to_string(),
                    Style::default().fg(Color::Rgb(255, 200, 87)),
                ),
            ]));
            continue;
        }
        if let Some(h) = t
            .strip_prefix("### ")
            .or_else(|| t.strip_prefix("## "))
            .or_else(|| t.strip_prefix("# "))
        {
            out.push(Line::from(Span::styled(
                h.to_string(),
                Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            )));
            continue;
        }
        out.push(Line::from(inline(t)));
    }
    out
}

/// os segmentos inline de uma linha (bold **x** e inline code `x`)
fn inline(s: &str) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut normal = String::new();
    let mut i = 0usize;
    while i < s.len() {
        let c = s[i..].chars().next().unwrap();
        if c == '*' && s[i..].starts_with("**") {
            if let Some(fim) = s[i + 2..].find("**") {
                if !normal.is_empty() {
                    spans.push(Span::raw(std::mem::take(&mut normal)));
                }
                spans.push(Span::styled(
                    s[i + 2..i + 2 + fim].to_string(),
                    Style::default().add_modifier(Modifier::BOLD),
                ));
                i += fim + 4;
                continue;
            }
        }
        if c == '`' {
            if let Some(fim) = s[i + 1..].find('`') {
                if !normal.is_empty() {
                    spans.push(Span::raw(std::mem::take(&mut normal)));
                }
                spans.push(Span::styled(
                    s[i + 1..i + 1 + fim].to_string(),
                    Style::default().add_modifier(Modifier::DIM),
                ));
                i += fim + 2;
                continue;
            }
        }
        normal.push(c);
        i += c.len_utf8();
    }
    if !normal.is_empty() {
        spans.push(Span::raw(normal));
    }
    spans
}

/// desenha um frame (a TUI so desenha; nao decide nada)
fn desenhar(t: &mut TScreen, tui: &Tui) -> Result<()> {
    let area = t.size()?; // o size e (w,h); o layout quer um Rect
    let partes = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .split(ratatui::layout::Rect::new(0, 0, area.width, area.height));
    let cab = Line::from(vec![
        Span::styled(
            "nous",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" — somos tu e a memoria", Style::default().add_modifier(Modifier::DIM)),
    ]);
    // as mensagens (as do user com a tag "tu"; as do modelo com a
    // tag "nous" + o markdown; as de estado com o estilo do tom)
    let mut linhas: Vec<Line<'static>> = Vec::new();
    for m in &tui.msgs {
        match m.tomo {
            Tomo::Tu => {
                linhas.push(Line::from(vec![
                    Span::styled(
                        "tu  ",
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(m.texto.clone()),
                ]));
            }
            Tomo::Corpo => {
                let corpo = render_markdown(&m.texto);
                let mut it = corpo.into_iter();
                match it.next() {
                    Some(first) => {
                        let mut spans = vec![
                            Span::styled(
                                "nous",
                                Style::default()
                                    .fg(Color::Green)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::raw(" "),
                        ];
                        spans.extend(first);
                        linhas.push(Line::from(spans));
                        linhas.extend(it);
                    }
                    None => {
                        linhas.push(Line::from(vec![Span::styled(
                            "nous ",
                            Style::default()
                                .fg(Color::Green)
                                .add_modifier(Modifier::BOLD),
                        )]));
                    }
                }
            }
            other => {
                let parts: Vec<&str> = m.texto.lines().collect();
                if parts.is_empty() {
                    linhas.push(Line::default());
                } else {
                    for p in parts {
                        linhas.push(Line::from(Span::styled(
                            p.to_string(),
                            estilo(other),
                        )));
                    }
                }
            }
        }
    }
    let vis = partes[1].height as usize;
    let inicio = linhas.len().saturating_sub(vis).saturating_sub(tui.tras);
    let janela: Vec<Line<'static>> = linhas[inicio..].to_vec();
    // a caixa de entrada (o cursor e um bloco; a decisao pendente
    // fica em amarelo)
    let decisor = tui.pergunta.is_some();
    let estilo_input = if decisor {
        Style::default().fg(Color::Yellow)
    } else {
        Style::default()
    };
    let antes: String = tui.input[..tui.cursor].chars().collect();
    let depois: String = tui.input[tui.cursor..].chars().collect();
    let entrada = Line::from(vec![
        Span::styled(
            "> ",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(antes, estilo_input.clone()),
        Span::styled(
            "█",
            Style::default().bg(if decisor {
                Color::Yellow
            } else {
                Color::DarkGray
            }),
        ),
        Span::styled(depois, estilo_input),
    ]);
    // o rodape: a decisao pendente, o indicador, ou a dica
    let rodape = if let Some((rotulo, _)) = &tui.pergunta {
        Line::from(Span::styled(rotulo.clone(), Style::default().fg(Color::Yellow)))
    } else if let Some((r, desde)) = &tui.pensando {
        let t = (Instant::now().duration_since(*desde).as_millis() / 400) % 4;
        Line::from(Span::styled(
            format!("{r}{}", ".".repeat(t as usize)),
            Style::default().add_modifier(Modifier::DIM),
        ))
    } else {
        Line::from(Span::styled(
            "ajuda para os comandos; ! cmd, @ tarefa, canvas, abrir, sair",
            Style::default().add_modifier(Modifier::DIM),
        ))
    };
    // um unico draw por iteracao do loop (o ratatui so pinta
    // dentro do frame)
    t.draw(|frame| {
        frame.render_widget(Paragraph::new(cab), partes[0]);
        frame.render_widget(
            Paragraph::new(janela).wrap(Wrap { trim: true }),
            partes[1],
        );
        frame.render_widget(Paragraph::new(entrada), partes[2]);
        frame.render_widget(Paragraph::new(rodape), partes[3]);
    })?;
    Ok(())
}

/// build 5: a porta da TUI. Falha se nao ha terminal (o caller
/// cai para a cara de texto). Em qualquer saida (normal, erro,
/// Ctrl+C) o terminal volta ao estado anterior.
pub fn run(base: &str, cwd: &str, projeto: &str, marker: &str) -> Result<()> {
    let res = run_interno(base, cwd, projeto, marker);
    let mut out = std::io::stdout();
    execute!(out, LeaveAlternateScreen).ok();
    disable_raw_mode().ok();
    res
}

fn run_interno(base: &str, cwd: &str, projeto: &str, marker: &str) -> Result<()> {
    enable_raw_mode()?;
    let mut out = std::io::stdout();
    execute!(out, EnterAlternateScreen)?;
    let backend = ratatui::backend::CrosstermBackend::new(std::io::stdout());
    let mut terminal = ratatui::Terminal::new(backend)?;
    // a logica da conversa corre no seu fio (o ask demora 15-25s
    // e a TUI tem de continuar a desenhar o "a pensar...")
    let ctx = format!(
        "TUI interativa. CWD: {cwd}{}",
        if projeto.is_empty() {
            String::new()
        } else {
            format!(". Projeto atual: {projeto} (detetado por {marker})")
        }
    );
    let base_own = base.to_string();
    let (tx, rx) = mpsc::channel::<Pedido>();
    std::thread::spawn(move || {
        let mut face = Remota { tx };
        let r = crate::conversa(&base_own, &mut face, &ctx);
        if let Err(e) = r {
            face.linha(Tomo::Erro, &format!("erro: {e}"));
        }
        face.tx.send(Pedido::Fim).ok();
    });
    let mut tui = Tui::novo();
    tui.msg(
        Tomo::Meta,
        "ajuda para os comandos; a conversa fica no grafo.".to_string(),
    );
    loop {
        while let Ok(p) = rx.try_recv() {
            match p {
                Pedido::Linha(tomo, s) => tui.msg(tomo, s),
                Pedido::Pensar(s) => tui.pensando = Some((s, Instant::now())),
                Pedido::PararPensar => tui.pensando = None,
                Pedido::Entrada { dev } => tui.entrada = Some(dev),
                Pedido::Pergunta { rotulo, dev } => tui.pergunta = Some((rotulo, dev)),
                Pedido::Fim => break,
            }
        }
        if tui.fim {
            break;
        }
        if crossterm::event::poll(Duration::from_millis(50)).unwrap_or(false) {
            if let CEvent::Key(k) = crossterm::event::read()? {
                tui.tecla(k);
            }
        }
        desenhar(&mut terminal, &tui)?;
        if tui.fim {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texto_de(l: &Line<'static>) -> String {
        l.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn o_markdown_faz_blocos_de_codigo() {
        let l = render_markdown("```\ncode x\n```");
        assert_eq!(l.len(), 1);
        assert!(texto_de(&l[0]).contains("code x"));
    }

    #[test]
    fn o_markdown_mostra_a_lingua_do_bloco() {
        let l = render_markdown("```rust\nlet x = 1;\n```");
        assert_eq!(l.len(), 2);
        assert_eq!(texto_de(&l[0]), "[rust]");
        assert!(texto_de(&l[1]).contains("let x = 1;"));
    }

    #[test]
    fn o_inline_faz_bold_e_code() {
        let s = inline("**a** b `c`");
        assert_eq!(s.len(), 3);
        assert!(s[0].style.add_modifier.contains(Modifier::BOLD));
        assert!(s[2].style.add_modifier.contains(Modifier::DIM));
        assert_eq!(s[0].content.as_ref(), "a");
        assert_eq!(s[1].content.as_ref(), " b ");
        assert_eq!(s[2].content.as_ref(), "c");
    }

    #[test]
    fn o_inline_sem_markdown_e_um_span_so() {
        let s = inline("ola mundo");
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].content.as_ref(), "ola mundo");
    }

    #[test]
    fn o_markdown_faz_titulos() {
        let l = render_markdown("# Titulo\n## Sub\n### Mais");
        assert_eq!(l.len(), 3);
        assert_eq!(texto_de(&l[0]), "Titulo");
        assert_eq!(texto_de(&l[2]), "Mais");
    }

    #[test]
    fn o_markdown_preserva_acentos_e_caracteres() {
        // pt-PT com caracteres fora do ASCII nao pode partir a
        // posicao de cursor (o avancio e por char, nao por byte)
        let s = inline("**ç** é `õ`");
        assert_eq!(s.len(), 3);
        assert!(s[0].style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(s[0].content.as_ref(), "ç");
        assert_eq!(s[1].content.as_ref(), " é ");
        assert_eq!(s[2].content.as_ref(), "õ");
    }
}
