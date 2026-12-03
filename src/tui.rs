// build 5: a cara TUI — o ecrã completo (cabecalho, mensagens,
// entrada, rodape) para o terminal interativo. A logica da
// conversa (o cerebro, em main.rs) corre num fio proprio e fala
// com esta cara pela trait Face (face.rs) atraves de um canal: a
// TUI so desenha e recolhe teclas. Sem TTY nao ha TUI: o caller
// cai para a cara de texto.

use crate::face::{Face, Tone};
use anyhow::Result;
use crossterm::event::{
    DisableMouseCapture, EnableMouseCapture, Event as CEvent, KeyCode, KeyEvent,
    KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use crossterm::execute;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

// o tipo do ecrã (no ratatui 0.29 o modulo terminal e privado; o
// Terminal e re-exportado a raiz, generico no backend)
type TScreen = ratatui::Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// o pedido do cerebro para a TUI (o cerebro corre noutro fio; o
/// canal e unidireccional e a resposta de entrada/pergunta usa um
/// canal de uso unico)
pub enum Request {
    Line(Tone, String),
    Thinking(String),
    StopThinking,
    /// 5.10 (B): um delta do stream (appenda a mensagem em stream)
    Delta(String),
    /// 5.10 (B): o texto final do stream (substitui a em stream)
    DeltaEnd(String),
    /// 5.10 (B): o rid do ask em stream (Esc = /v1/cancel); None
    /// = o ask terminou
    Rid(Option<String>),
    /// 5.12 (P1.2): o plano da conversa (a tool do agente) —
    /// (texto, estado); substitui o bloco inteiro
    Todo(Vec<(String, String)>),
    /// 5.13 (T4): o painel de estado (o fio do painel actualiza a
    /// cada 10s; as linhas ja formatadas)
    Info(Vec<String>),
    /// 5.13 (nova sessao): o /novo — a area de mensagens fica
    /// vazia (o contexto novo começa aqui)
    Clear,
    Input { dev: mpsc::Sender<Option<String>> },
    Question { rotulo: String, dev: mpsc::Sender<String> },
    End,
}

/// a Face do cerebro quando a conversa corre para a TUI (fio
/// proprio; as linhas so saem, as entradas bloqueiam ate ao
/// user)
struct Remota {
    tx: mpsc::Sender<Request>,
}

impl Face for Remota {
    fn line(&mut self, tomo: Tone, s: &str) {
        self.tx.send(Request::Line(tomo, s.to_string())).ok();
    }
    fn question(&mut self, rotulo: &str) -> Result<String> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(Request::Question {
                rotulo: rotulo.to_string(),
                dev: tx,
            })
            .map_err(|e| anyhow::anyhow!("a TUI saiu: {e}"))?;
        rx.recv().map_err(|e| anyhow::anyhow!("a TUI saiu antes da resposta: {e}"))
    }
    fn pending_input(&mut self) -> Result<Option<String>> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(Request::Input { dev: tx })
            .map_err(|e| anyhow::anyhow!("a TUI saiu: {e}"))?;
        rx.recv().map_err(|e| anyhow::anyhow!("a TUI saiu antes da resposta: {e}"))
    }
    fn thinking(&mut self, rotulo: &str) {
        self.tx.send(Request::Thinking(rotulo.to_string())).ok();
    }
    fn stop_thinking(&mut self) {
        self.tx.send(Request::StopThinking).ok();
    }
    fn delta(&mut self, s: &str) {
        self.tx.send(Request::Delta(s.to_string())).ok();
    }
    fn delta_end(&mut self, s: &str) {
        self.tx.send(Request::DeltaEnd(s.to_string())).ok();
    }
    fn stream_rid(&mut self, rid: Option<&str>) {
        self.tx
            .send(Request::Rid(rid.map(str::to_string)))
            .ok();
    }
    fn todo(&mut self, tarefas: &[(String, String)]) {
        self.tx
            .send(Request::Todo(tarefas.to_vec()))
            .ok();
    }
    fn clear(&mut self) {
        self.tx.send(Request::Clear).ok();
    }
}

struct Msg {
    tomo: Tone,
    texto: String,
}

/// o estado desenhavel da TUI (a logica da conversa NUNCA toca
/// nele directamente: so os Pedidos do cerebro e as teclas)
///
/// build 5.3: a entrada e MULTI-LINHA (Vec de linhas logicas) —
/// texto longo e visivel por inteiro (quebrado a palavra na
/// largura do ecrã) e editavel; o historico guarda o texto
/// juntado (o mesmo que vai para o cerebro).
struct Tui {
    msgs: Vec<Msg>,
    // linhas logicas da entrada (o \n visivel e uma fronteira)
    input: Vec<String>,
    // cursor: linha logica + byte offset dentro dela (fronteira
    // de char)
    cur_line: usize,
    cur_col: usize,
    history: Vec<String>,
    hist: Option<usize>,
    // a decisao pendente do cerebro (o rotulo vai para o rodape)
    question: Option<(String, mpsc::Sender<String>)>,
    // a entrada principal pendente
    pending_input: Option<mpsc::Sender<Option<String>>>,
    // o indicador "a pensar" (rotulo + quando comecou)
    pensando: Option<(String, Instant)>,
    // linhas de scroll para tras na area de mensagens
    // (0 = no fim; unidades: LINHAS DESENHADAS, ver envolver)
    tras: usize,
    // quando chegou a ultima tecla (detecao de rajada de paste:
    // no Windows o paste chega como centenas de eventos de tecla
    // em milissegundos; um user real nao chega a 30ms entre
    // teclas)
    ultimo: Instant,
    // build 5.3.3 (design do user): o foco — false = prompt
    // (editar/enviar), true = resposta (scroll). TAB alterna;
    // assim as setas servem para o historico no prompt e para
    // linha a linha na resposta, sem conflito
    foco: bool,
    // as rows da area de mensagens do ultimo frame (o tamanho da
    // pagina no scroll por pgup/pgdn)
    vis: usize,
    // build 5.5: mensagem de estado transitoria no rodape (F8 sem
    // imagem no clipboard, etc.) — (texto, quando); o desenho a
    // mostra 4s e limpa
    msg_estado: Option<(String, Instant)>,
    // build 5.7: imagem ANEXADA (conceito do opencode: o anexo e um
    // placeholder na caixa — o caminho NUNCA aparece na entrada; vai
    // com a mensagem no Enter, como linha propria; Esc remove)
    img_anexada: Option<String>,
    // build 5.9: a selecao ativa na area de mensagens —
    // (row_a, col_a, row_b, col_b) em coordenadas ABSOLUTAS das
    // linhas desenhadas (o indice no disp, estavel com o scroll —
    // a selecao acompanha o texto quando o user scrolla). None =
    // sem selecao
    sel: Option<[usize; 4]>,
    // build 5.9: o inicio da janela de mensagens do ultimo frame
    // (o mapa absoluto -> ecrã no rato: row_ecran + ini = row
    // absoluta)
    ini: usize,
    fim: bool,
    // 5.10 (B): stream em curso — a ultima mensagem e a que recebe
    // os deltas (ate ao DeltaFim)
    in_stream: bool,
    // 5.10 (B): o rid do ask em stream (Esc = /v1/cancel no daemon)
    rid_pendente: Option<String>,
    // 5.10 (B): a base do daemon (o /v1/cancel vai para aqui)
    base: String,
    // 5.12 (P1.2): o plano da conversa (texto, estado) — o bloco
    // fixo entre as mensagens e a entrada
    todo: Vec<(String, String)>,
    // 5.13 (T3): o Ctrl+C em duas etapas — a 1a arma (dica no
    // rodape), a 2a (em <2s) sai. O MEDIDO do user: o Ctrl+C de
    // "copiar" saia da TUI a primeiro toque
    ctrl_c_armado: bool,
    ctrl_c_q: Instant,
    // 5.13 (T3): o total de linhas desenhadas e a largura das
    // mensagens do ultimo frame (a selecao por teclado e a copia
    // precisam deles sem recalcular o pipeline do desenho)
    total_disp: usize,
    w_disp: usize,
    // 5.13 (T4): o painel de estado lateral (F3 liga/desliga;
    // esconde em ecras estreitos) + as linhas atuais
    painel: bool,
    info: Vec<String>,
}

impl Tui {
    fn novo() -> Self {
        Tui {
            msgs: Vec::new(),
            input: vec![String::new()],
            cur_line: 0,
            cur_col: 0,
            history: Vec::new(),
            hist: None,
            question: None,
            pending_input: None,
            pensando: None,
            tras: 0,
            ultimo: Instant::now(),
            foco: false,
            vis: 20,
            msg_estado: None,
            img_anexada: None,
            sel: None,
            ini: 0,
            fim: false,
            in_stream: false,
            rid_pendente: None,
            base: String::new(),
            todo: Vec::new(),
            ctrl_c_armado: false,
            ctrl_c_q: Instant::now(),
            total_disp: 0,
            w_disp: 80,
            painel: true,
            info: vec!["(a carregar...)".to_string()],
        }
    }

    /// 5.11 (S4/S10): um Pedido do fio da conversa (extraido do
    /// loop do run para ser testavel). Dois comportamentos novos:
    /// - Linha durante o stream ENCERRA a mensagem em stream (o
    ///   texto parcial fica visivel — a narracao do agente no
    ///   trabalho); o proximo delta cria a mensagem seguinte. Sem
    ///   isto os deltas caiaM na linha meta ([ferramenta: X])
    /// - Fim fecha a TUI (5.10: o Fim do fio so saia do while
    ///   interno e a TUI ficava CONGELADA depois do "sair" — so o
    ///   Ctrl+C fechava)
    fn pedido(&mut self, p: Request) {
        match p {
            Request::Line(tomo, s) => {
                self.in_stream = false;
                self.msg(tomo, s);
            }
            Request::Thinking(s) => self.pensando = Some((s, Instant::now())),
            Request::StopThinking => self.pensando = None,
            // 5.10 (B): delta do stream — appenda a mensagem em
            // stream (cria-a na primeira)
            Request::Delta(s) => {
                if !self.in_stream {
                    self.msgs.push(Msg {
                        tomo: Tone::Body,
                        texto: String::new(),
                    });
                    self.tras = 0;
                    self.in_stream = true;
                }
                if let Some(m) = self.msgs.last_mut() {
                    m.texto.push_str(&s);
                }
            }
            // 5.10 (B): o texto final do stream — substitui o que
            // foi em stream (autoritativo: segredos resolvidos);
            // sem stream em curso, cria a mensagem
            Request::DeltaEnd(s) => {
                if self.in_stream {
                    if let Some(m) = self.msgs.last_mut() {
                        m.texto = s;
                    }
                } else {
                    self.msg(Tone::Body, s);
                }
                self.in_stream = false;
            }
            // 5.10 (B): o rid do ask em stream (Esc = cancel)
            Request::Rid(r) => self.rid_pendente = r,
            // 5.12 (P1.2): o plano mudou — o bloco e substituido
            // por inteiro (a tool envia a lista completa)
            Request::Todo(t) => self.todo = t,
            // 5.13 (T4): o painel de estado actualizou
            Request::Info(l) => self.info = l,
            // 5.13 (nova sessao): o /novo — a area fica vazia e a
            // vista volta ao fim (a confirmacao chega a seguir,
            // como Linha)
            Request::Clear => {
                self.msgs.clear();
                self.ini = 0;
                self.tras = 0;
                self.in_stream = false;
            }
            // o cerebro pede a palavra ao user: o foco volta ao
            // prompt (design 5.3.3)
            Request::Input { dev } => {
                self.pending_input = Some(dev);
                self.foco = false;
            }
            Request::Question { rotulo, dev } => {
                self.question = Some((rotulo, dev));
                self.foco = false;
            }
            Request::End => self.fim = true,
        }
    }

    fn msg(&mut self, tomo: Tone, texto: String) {
        self.msgs.push(Msg { tomo, texto });
        self.tras = 0; // uma mensagem nova volta ao fim
    }

    fn limpar_input(&mut self) {
        self.input = vec![String::new()];
        self.cur_line = 0;
        self.cur_col = 0;
        self.hist = None;
    }

    /// build 5.3.1 (panic medido no screenshot do user): o cursor
    /// pode dessincronizar da linha real (o console entrega
    /// artefactos de paste, ex.: \r como char visivel mas invisivel
    /// no desenho). Reparar antes de usar e registar o estado que
    /// dessincronizou — a TUI NUNCA panica sobre estado de entrada;
    /// a log e a pista para apanhar o gatilho se voltar
    fn sanear(&mut self) {
        if self.input.is_empty() {
            self.input = vec![String::new()];
            self.cur_line = 0;
            self.cur_col = 0;
            return;
        }
        if self.cur_line >= self.input.len() {
            eprintln!(
                "tui: cursor dessincronizado (linha {} com {} linhas) — \
reparado; estado: {input:?}",
                self.cur_line,
                self.input.len(),
                input = self.input
            );
            self.cur_line = self.input.len() - 1;
        }
        let max = self.input[self.cur_line].len();
        if self.cur_col > max {
            eprintln!(
                "tui: cursor dessincronizado (coluna {} em linha de \
{} bytes) — reparado; estado: {input:?}",
                self.cur_col,
                max,
                input = self.input
            );
            self.cur_col = max;
        }
    }

    /// o texto da entrada tal como vai para o cerebro (linhas
    /// juntas com \n; o trim so nas pontas)
    fn texto_input(&self) -> String {
        let t = self.input.join("\n");
        t.trim().to_string()
    }

    /// Enter: o texto vai para a decisao pendente (se ha) ou para
    /// a entrada principal do cerebro. build 5.7: se ha imagem
    /// ANEXADA, ela vai como linha propria (entre aspas) APOS o
    /// texto — a deteccao do cerebro extrai o caminho; a caixa, o
    /// historico e a mensagem mostrada ao user NUNCA mostram o path
    /// (so o placeholder [img]; conceito do opencode)
    fn enviar(&mut self) {
        let line = self.texto_input();
        self.limpar_input();
        // a decisao pendente nao leva imagem (o anexo fica; o user
        // pode remove-lo com esc ou enviar de seguida)
        // 5.13 (fix, MEDIDO): o Enter VAZIO com pergunta pendente
        // NAO e resposta — o user nao viu o prompt no rodape e o
        // Enter habitual mandava "", que o client normaliza para
        // "n" (recusa em 2s sem o user decidir nada). So um texto
        // explicito responde
        if self.question.is_some() && line.is_empty() {
            return;
        }
        if let Some((_, dev)) = self.question.take() {
            self.history.push(line.clone());
            self.msg(Tone::User, line.clone());
            dev.send(line).ok();
            return;
        }
        let img = self.img_anexada.take();
        let a_enviar = match (&line, &img) {
            (_, Some(p)) if !line.is_empty() => format!("{line}\n\"{p}\""),
            (_, Some(p)) => format!("\"{p}\""),
            _ => line.clone(),
        };
        if !line.is_empty() {
            self.history.push(line.clone());
            self.msg(
                Tone::User,
                if img.is_some() {
                    format!("{line} [img]")
                } else {
                    line.clone()
                },
            );
        } else if img.is_some() {
            self.msg(Tone::User, "[img]".to_string());
        }
        if let Some(dev) = self.pending_input.take() {
            dev.send(Some(a_enviar)).ok();
        }
    }

    /// Shift+Enter (ou o Enter de uma rajada de paste): nova
    /// linha logica na entrada
    fn nova_linha(&mut self) {
        self.input.insert(self.cur_line + 1, String::new());
        self.cur_line += 1;
        self.cur_col = 0;
        self.hist = None;
    }

    /// build 5.5: clique na caixa de entrada (feedback medido do
    /// user: so as setas para posicionar o cursor era pouco
    /// pratico). (row, col) em coordenadas DESENHADAS da caixa
    /// (col ja desconta o prompt "> "); mapeo = por linha
    /// desenhada (linha logica, char inicial, espacos iniciais
    /// ocultos) — a mesma quebra do desenho. Foca o prompt e
    /// posiciona o cursor; clicar fora da caixa nao faz nada.
    fn clique(&mut self, row: usize, col: usize, mapeo: &[(usize, usize, usize)]) {
        self.foco = false;
        let Some(&(line, start, lead)) = mapeo.get(row) else {
            return;
        };
        let texto = self.input.get(line).cloned().unwrap_or_default();
        let max = texto.chars().count();
        let alvo = (start + lead + col).min(max);
        self.cur_line = line;
        self.cur_col = texto[..alvo].len();
        self.hist = None;
    }

    /// build 5.9: fim do arrastar — extrair o texto selecionado
    /// (as LINHAS DESenhadas, o mesmo pipeline do desenho: o user
    /// copia o que VIU, quebras de linha incluídas) e copiar para
    /// o clipboard (a FFI nativa do clip.rs). A selecao fica
    /// destacada (o user ve o que copiou); o rodape confirma.
    /// Fail-soft: em erro, a mensagem de estado diz
    fn copiar_selecao(&mut self, s: [usize; 4], w: usize) {
        let linhas = linhas_disp(&self.msgs, w);
        let txt = texto_sel(&linhas, s[0], s[1], s[2], s[3]);
        self.sel = Some(s); // manter o destaque
        if txt.trim().is_empty() {
            self.sel = None;
            return;
        }
        match crate::clip::set_text(&txt) {
            Ok(()) => self.msg_estado = Some((
                format!("copiado ({} chars)", txt.chars().count()),
                Instant::now(),
            )),
            Err(e) => self.msg_estado = Some((format!("copiar falhou: {e}"), Instant::now())),
        }
    }

    /// build 5.5/5.6.1: ler o clipboard por ficheiro PowerShell.
    /// O clipboard so se le num processo STA (o console e MTA):
    /// PowerShell -Sta. MEDIDO: o comando tem de correr por
    /// FICHEIRO (-File) — via -Command, o CreateProcess re-cita o
    /// argumento com aspas e o tipo [System.Windows.Forms.Clipboard]
    /// nao resolve; o Add-Type tambem e obrigatorio (o host nao
    /// pre-carrega WinForms). Imagem = guardar o bitmap em PNG no
    /// destino. 5.13 (fix, MEDIDO do user: "nao me permitiu fazer
    /// paste da imagem"): um FICHEIRO de imagem copiado (Explorer)
    /// nao ha bitmap no clipboard (GetImage() = null) — agora e
    /// tomado da lista de ficheiros, copiado para o destino com a
    /// extensao original (o mime do daemon vem da extensao); o
    /// resultado diz o que havia (Imagem/Texto/Nada).
    fn ler_clipboard(&self, destino: &std::path::Path) -> Colado {
        let script = destino.parent().unwrap().join("clip.ps1");
        let ps = "param([string]$destino)\r\n\
try {\r\n\
  Add-Type -AssemblyName System.Windows.Forms\r\n\
  $i = [System.Windows.Forms.Clipboard]::GetImage()\r\n\
  if ($null -ne $i) {\r\n\
    $i.Save($destino, [System.Drawing.Imaging.ImageFormat]::Png)\r\n\
    'IMG'\r\n\
    exit 0\r\n\
  }\r\n\
} catch {}\r\n\
try {\r\n\
  Add-Type -AssemblyName System.Windows.Forms\r\n\
  if ([System.Windows.Forms.Clipboard]::ContainsFileDropList()) {\r\n\
    $f = [System.Windows.Forms.Clipboard]::GetFileDropList()\r\n\
    if ($f.Count -eq 1) {\r\n\
      $p = $f[0]\r\n\
      $e = [System.IO.Path]::GetExtension($p)\r\n\
      if ($e -like '*.png' -or $e -like '*.jpg' -or $e -like '*.jpeg' -or $e -like '*.gif' -or $e -like '*.webp' -or $e -like '*.bmp') {\r\n\
        $t = [System.IO.Path]::ChangeExtension($destino, $e)\r\n\
        Copy-Item $p $t -Force\r\n\
        \"ARQ $t\"\r\n\
        exit 0\r\n\
      }\r\n\
    }\r\n\
  }\r\n\
} catch {}\r\n\
try {\r\n\
  Add-Type -AssemblyName System.Windows.Forms\r\n\
  $t = [System.Windows.Forms.Clipboard]::GetText()\r\n\
  if (-not [string]::IsNullOrEmpty($t)) { 'TXT'; exit 0 }\r\n\
} catch {}\r\n\
'NADA'\r\n\
exit 1\r\n";
        if std::fs::write(&script, ps).is_err() {
            return Colado::Nada;
        }
        let saida = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Sta",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                script.to_string_lossy().as_ref(),
                destino.to_string_lossy().as_ref(),
            ])
            .output()
            .ok()
            .and_then(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .trim()
                    .to_string()
                    .into()
            })
            .unwrap_or_default();
        interpretar_colado(&saida, &destino)
    }

    /// build 5.5/5.6.1/5.7: colar do clipboard. Se ha IMAGEM, guarda
    /// em PNG temporario e ANEXA (build 5.7, conceito do opencode): o
    /// anexo e um placeholder `[img]` na caixa — o caminho NUNCA
    /// aparece na entrada (o user nao deve ver o detalhe do temp);
    /// vai com a mensagem no Enter como linha propria (a deteccao do
    /// cerebro trata do resto). Um anexo de cada vez (colar outra
    /// substitui). Com o flag `texto_por_terminal=true` (o Ctrl+V),
    /// o caso Texto fica em branco: o terminal ja entrega o texto
    /// colado como teclas (a rajada), e lerlo tambem duplicaria.
    /// Sem imagem (F8) = dica no rodape.
    fn colar_clipboard(&mut self, texto_por_terminal: bool) {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join("nous");
        let _ = std::fs::create_dir_all(&dir);
        let destino = dir.join(format!("clip-{ts}.png"));
        match self.ler_clipboard(&destino) {
            Colado::Imagem(p) => {
                self.img_anexada = Some(p);
                self.msg_estado = Some((
                    "imagem anexada [img] — enter envia; esc remove".to_string(),
                    Instant::now(),
                ));
            }
            Colado::Text if texto_por_terminal => {}
            _ => {
                self.msg_estado = Some((
                    "clipboard: sem imagem (clique direito ou F8 colam screenshots ou um ficheiro .png/.jpg copiado)"
                        .to_string(),
                    Instant::now(),
                ));
            }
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
        // build 5.3.1: antes de qualquer operacao, o estado do
        // cursor tem de ser valido (reparar + registar se nao for)
        self.sanear();
        // build 5.3: o Enter de uma RAJADA (paste) nao envia —
        // vira nova linha. MEDIDO: o console do Windows entrega o
        // texto colado como centenas de KEY_EVENT em milissegundos
        // (as quebras de linha como VK_RETURN); um Enter humano
        // vem sempre >30ms depois da tecla anterior
        let agora = Instant::now();
        let rajada = agora.duration_since(self.ultimo) < Duration::from_millis(30);
        self.ultimo = agora;
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            // 5.13 (T3): o Ctrl+C NAO e ja a saida — o MEDIDO do
            // user: ele usa-o para copiar e saia da TUI. Com
            // selecao: copia. Sem: 1o toque arma (dica no rodape),
            // 2o (em <2s) sai
            KeyCode::Char('c') if ctrl => {
                if let Some(s) = self.sel {
                    self.copiar_selecao(s, self.w_disp);
                } else if self.ctrl_c_armado
                    && agora.duration_since(self.ctrl_c_q) < Duration::from_secs(2)
                {
                    self.fim = true;
                } else {
                    self.ctrl_c_armado = true;
                    self.ctrl_c_q = agora;
                    self.msg_estado = Some((
                        "Ctrl+C de novo para sair".to_string(),
                        agora,
                    ));
                }
            }
            // 5.13 (T4): F3 liga/desliga o painel de estado
            KeyCode::F(3) => {
                self.painel = !self.painel;
                self.msg_estado = Some((
                    if self.painel {
                        "painel de estado: ligado"
                    } else {
                        "painel de estado: desligado"
                    }
                    .to_string(),
                    agora,
                ));
            }
            // build 5.5: F8 cola a IMAGEM do clipboard
            KeyCode::F(8) => self.colar_clipboard(false),
            // build 5.6.1: Ctrl+V com screenshot no clipboard cola
            // a IMAGEM (o terminal so entrega texto; o bitmap o
            // TUI tira do clipboard). Com texto, fica em branco:
            // o terminal entrega o texto como teclas (a rajada).
            // 5.13 (fix, MEDIDO do user): o Windows Terminal por
            // defeito RESERVA o Ctrl+V para o paste proprio — com
            // imagem no clipboard nao ha texto para injetar e a
            // tecla e engolida (o evento nunca chega aqui). Por
            // isso a imagem cola pelo CLIQUE DIREITO ou F8 (as
            // dicas dizem-no); este braco so e eficaz em
            // terminais que entregam o Ctrl+V
            KeyCode::Char('v') if ctrl => self.colar_clipboard(true),
            // build 5.3.3: TAB alterna o foco (design do user):
            // prompt <-> resposta. No prompt as setas sao o
            // historico; na resposta, o scroll linha a linha
            KeyCode::Tab => self.foco = !self.foco,
            _ if self.foco => self.tecla_resposta(&k),
            KeyCode::Enter => {
                if k.modifiers.contains(KeyModifiers::SHIFT) || rajada {
                    self.nova_linha();
                } else {
                    self.enviar();
                }
            }
            KeyCode::Backspace => {
                let line = self.input[self.cur_line].clone();
                if self.cur_col > 0 {
                    let start = line[..self.cur_col]
                        .char_indices()
                        .next_back()
                        .map(|(i, _)| i)
                        .unwrap_or(0);
                    let mut l = line;
                    l.replace_range(start..self.cur_col, "");
                    self.input[self.cur_line] = l;
                    self.cur_col = start;
                } else if self.cur_line > 0 {
                    // junta a linha anterior (apaga o \n)
                    let atual = self.input.remove(self.cur_line);
                    let prev = self.cur_line - 1;
                    let fim_prev = self.input[prev].len();
                    self.input[prev].push_str(&atual);
                    self.cur_line = prev;
                    self.cur_col = fim_prev;
                }
                self.hist = None;
            }
            KeyCode::Char(c) => {
                // build 5.3.1: \r como char e um artefacto de paste
                // de alguns terminais (invisivel no desenho mas
                // conta nos offsets) — descarta-se; \n como char e a
                // quebra de linha de outros terminais (incl. paste
                // no Linux) — vira linha logica, nunca literal
                if c == '\r' {
                    return;
                }
                if c == '\n' {
                    self.nova_linha();
                    return;
                }
                let mut l = self.input[self.cur_line].clone();
                l.insert(self.cur_col, c);
                self.input[self.cur_line] = l;
                self.cur_col += c.len_utf8();
                self.hist = None;
            }
            KeyCode::Delete => {
                let line = self.input[self.cur_line].clone();
                if self.cur_col < line.len() {
                    let len = line[self.cur_col..]
                        .chars()
                        .next()
                        .map(|c| c.len_utf8())
                        .unwrap_or(1);
                    let mut l = line;
                    l.replace_range(self.cur_col..self.cur_col + len, "");
                    self.input[self.cur_line] = l;
                } else if self.cur_line + 1 < self.input.len() {
                    let prox = self.input.remove(self.cur_line + 1);
                    self.input[self.cur_line].push_str(&prox);
                }
            }
            KeyCode::Left => {
                if self.cur_col > 0 {
                    let start = self.input[self.cur_line][..self.cur_col]
                        .char_indices()
                        .next_back()
                        .map(|(i, _)| i)
                        .unwrap_or(0);
                    self.cur_col = start;
                } else if self.cur_line > 0 {
                    self.cur_line -= 1;
                    self.cur_col = self.input[self.cur_line].len();
                }
            }
            KeyCode::Right => {
                let line = &self.input[self.cur_line];
                if self.cur_col < line.len() {
                    let next = line[self.cur_col..]
                        .char_indices()
                        .next()
                        .map(|(_, c)| c.len_utf8())
                        .unwrap_or(1);
                    self.cur_col += next;
                } else if self.cur_line + 1 < self.input.len() {
                    self.cur_line += 1;
                    self.cur_col = 0;
                }
            }
            KeyCode::Home => self.cur_col = 0,
            KeyCode::End => self.cur_col = self.input[self.cur_line].len(),
            KeyCode::Esc => {
                // 5.10 (B): ha um ask em stream? o Esc o CANCELA no
                // daemon (/v1/cancel; o cerebro recebe o fim e
                // mostra). Fire-and-forget num fio: a tecla NUNCA
                // bloqueia na rede
                if let Some(rid) = self.rid_pendente.take() {
                    let base = self.base.clone();
                    std::thread::spawn(move || {
                        let _ = reqwest::blocking::Client::builder()
                            .timeout(Duration::from_secs(5))
                            .build()
                            .and_then(|c| {
                                c.post(format!("{base}/v1/cancel"))
                                    .body(format!("{{\"rid\":\"{rid}\"}}"))
                                    .send()
                            })
                            .ok();
                    });
                    self.msg_estado = Some((
                        "a cancelar...".to_string(),
                        Instant::now(),
                    ));
                    return;
                }
                // build 5.7: o Esc remove primeiro o anexo pendente
                // (o conceito do opencode: Esc cancela o
                // paste/anexo); sem anexo, limpa a entrada como
                // antes
                if self.img_anexada.take().is_some() {
                    self.msg_estado = Some((
                        "anexo removido".to_string(),
                        Instant::now(),
                    ));
                    return;
                }
                self.input = vec![String::new()];
                self.cur_line = 0;
                self.cur_col = 0;
            }
            KeyCode::Up if ctrl => {
                if self.cur_line > 0 {
                    self.cur_line -= 1;
                    self.cur_col = self
                        .cur_col
                        .min(self.input[self.cur_line].len());
                }
            }
            KeyCode::Down if ctrl => {
                if self.cur_line + 1 < self.input.len() {
                    self.cur_line += 1;
                    self.cur_col = self
                        .cur_col
                        .min(self.input[self.cur_line].len());
                }
            }
            KeyCode::Up => self.hist_prev(),
            KeyCode::Down => self.hist_next(),
            // build 5.3.3: no prompt nao ha scroll (o user propoeu
            // o foco: tab vai para a resposta, e la que se scrolla)
            _ => {}
        }
    }

    /// build 5.3.3 (design do user): o foco esta na RESPOSTA.
    /// PgUp/PgDn = pagina a pagina; Up/Down = linha a linha;
    /// Home/End = ao inicio/fim da conversa; Esc = voltar ao
    /// prompt. Qualquer outra tecla nao faz nada (o prompt nao
    /// e tocado por engano a ler a resposta)
    fn tecla_resposta(&mut self, k: &KeyEvent) {
        let page = (self.vis / 2).max(5);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        match k.code {
            // 5.13 (T3): Shift+setas = SELECIONAR por teclado (o
            // MEDIDO do user: para copiar muito texto, a selecao
            // morria no fim da pagina e o Shift+seta-nao-deitava
            // nao seguia). O auto-scroll leva o fim da selecao
            // atraz ate ao fim da conversa; Ctrl+C copia
            KeyCode::Down if shift => self.sel_teclado(1, 1),
            KeyCode::Up if shift => self.sel_teclado(-1, 1),
            KeyCode::PageDown if shift => self.sel_teclado(1, page),
            KeyCode::PageUp if shift => self.sel_teclado(-1, page),
            KeyCode::End if shift => self.sel_teclado_fim(true),
            KeyCode::Home if shift => self.sel_teclado_fim(false),
            KeyCode::PageUp => self.tras = self.tras.saturating_add(page),
            KeyCode::PageDown => self.tras = self.tras.saturating_sub(page),
            KeyCode::Up => self.tras = self.tras.saturating_add(1),
            KeyCode::Down => self.tras = self.tras.saturating_sub(1),
            // o valor grande e limitado no desenho a total-vis
            KeyCode::Home => self.tras = self.tras.saturating_add(1_000_000),
            KeyCode::End => self.tras = 0,
            KeyCode::Esc => {
                // 5.13 (T3): o 1o Esc limpa a selecao (o user esta
                // a ler; sair do foco ja e o 2o Esc)
                if self.sel.take().is_some() {
                    return;
                }
                self.foco = false;
            }
            _ => {}
        }
    }

    /// 5.13 (T3): a ponta da selecao anda (o calculo e a funcao
    /// pura sel_mover; aqui so aplico)
    fn sel_teclado(&mut self, passo: i32, page: usize) {
        let (sel, tras) = sel_mover(
            self.sel,
            self.ini,
            self.vis,
            self.total_disp,
            self.tras,
            passo,
            page,
        );
        self.sel = sel;
        self.tras = tras;
    }

    /// 5.13 (T3): Shift+End/Home — a ponta vai ao fim/inicio da
    /// conversa (o auto-scroll tambem)
    fn sel_teclado_fim(&mut self, fim: bool) {
        let total = self.total_disp.max(1);
        let (sel, tras) = match self.sel {
            None => {
                // sem selecao: ancora na 1a linha visivel e estende
                // ate ao destino
                let r = if fim { total - 1 } else { self.ini };
                (Some([self.ini, 0, r, 0]), if fim { 0 } else { self.tras })
            }
            Some(s) => {
                let r = if fim { total - 1 } else { s[0] };
                let tras = if fim {
                    0
                } else if r < self.ini {
                    (total.saturating_sub(self.vis)).saturating_sub(r)
                } else {
                    self.tras
                };
                (Some([s[0], s[1], r, s[3]]), tras)
            }
        };
        self.sel = sel;
        self.tras = tras;
    }

    /// carrega uma entrada do historico para a caixa (o texto
    /// juntado volta a ser linhas no \n)
    fn carregar_hist(&mut self, i: usize) {
        self.input = self.history[i]
            .split('\n')
            .map(|s| s.to_string())
            .collect();
        self.cur_line = self.input.len() - 1;
        self.cur_col = self.input[self.cur_line].len();
    }

    fn hist_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let n = self.history.len();
        let i = match self.hist {
            Some(i) if i > 0 => i - 1,
            Some(_) => 0,
            None => n - 1,
        };
        self.hist = Some(i);
        self.carregar_hist(i);
    }

    fn hist_next(&mut self) {
        if let Some(i) = self.hist {
            if i == 0 {
                self.hist = None;
                self.input = vec![String::new()];
                self.cur_line = 0;
                self.cur_col = 0;
            } else {
                self.hist = Some(i - 1);
                self.carregar_hist(i - 1);
            }
        }
    }
}

fn estilo(tomo: Tone) -> Style {
    match tomo {
        Tone::Title => Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
        Tone::Meta => Style::default().add_modifier(Modifier::DIM),
        Tone::Memory => Style::default().fg(Color::Blue),
        Tone::Guard => Style::default().fg(Color::Yellow),
        Tone::Review => Style::default().fg(Color::Magenta),
        Tone::Ok => Style::default().fg(Color::Green),
        Tone::Warning => Style::default().fg(Color::Yellow),
        Tone::Error => Style::default().fg(Color::Red),
        Tone::Output => Style::default().add_modifier(Modifier::DIM),
        // o diff tem a sua propria arm no desenho (cor por linha)
        Tone::Diff => Style::default().add_modifier(Modifier::DIM),
        Tone::User | Tone::Body => Style::default(),
    }
}

/// build 5: o markdown minimo e deterministico das respostas —
/// so o que os modelos na verdade escrevem: titulos, **bold**,
/// `inline code` e blocos ``` (com a lingua). Funcao pura:
// testavel sem terminal.
fn render_markdown(texto: &str) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut em_codigo = false;
    for line in texto.lines() {
        let t = line.trim_end();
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

/// build 5.3: quebra a palavra de uma linha de caracteres numa
/// largura w. Devolve, por linha desenhada: (chars da linha,
/// indice do 1o char consumido na linha original, quantos chars
/// foram consumidos). O espaco usado como ponto de quebra e
/// consumido mas nao desenhado (quebra a palavra); um token
/// inquebravel mais largo que w corta por caracteres. Funcao pura:
/// testavel sem terminal (o scroll das mensagens e a caixa de
/// entrada assentam no mapeamento que esta devolucao garante).
fn envolver(ch: &[(char, Style)], w: usize) -> Vec<(Vec<(char, Style)>, usize, usize)> {
    let mut out: Vec<(Vec<(char, Style)>, usize, usize)> = Vec::new();
    if ch.is_empty() {
        return out;
    }
    let w = w.max(1);
    let mut i = 0usize;
    while i < ch.len() {
        let start = i;
        // espacos no inicio da linha desenhada: consumidos, ocultos
        while i < ch.len() && ch[i].0 == ' ' {
            i += 1;
        }
        if i >= ch.len() {
            break;
        }
        let fim_char = (i + w).min(ch.len());
        let fim = if fim_char == ch.len() {
            fim_char
        } else {
            match (i..fim_char).rev().find(|&p| ch[p].0 == ' ') {
                Some(p) if p > i => p,
                _ => fim_char,
            }
        };
        out.push((ch[i..fim].to_vec(), start, fim - start));
        i = fim;
    }
    out
}

/// o que ha no clipboard (build 5.6.1; a resposta do PowerShell
/// so tem ASCII — sem problema de codificacao no stdout). 5.13
/// (fix): Imagem leva o caminho REAL — o bitmap e guardado no
/// destino, mas um ficheiro colado pode manter a sua extensao
/// (.jpg nao vira .png: o mime do daemon vem da extensao)
#[derive(PartialEq, Debug)]
enum Colado {
    Imagem(String),
    Text,
    Nada,
}

/// 5.13 (fix): a saida do PowerShell -> o que havia (pura,
/// testavel). "IMG" = o bitmap foi guardado no destino;
/// "ARQ <p>" = um ficheiro de imagem copiado foi guardado em
/// <p> (a extensao original); o caminho tem de EXISTIR (o
/// script falhou ou o ficheiro foi movido = Nada, nunca um
/// caminho fantasma); "TXT" = so texto
fn interpretar_colado(saida: &str, destino: &std::path::Path) -> Colado {
    let s = saida.trim();
    if s == "IMG" {
        if destino.exists() {
            return Colado::Imagem(destino.to_string_lossy().into_owned());
        }
    } else if let Some(p) = s.strip_prefix("ARQ ") {
        let pb = std::path::Path::new(p.trim());
        if !pb.as_os_str().is_empty() && pb.exists() {
            return Colado::Imagem(pb.to_string_lossy().into_owned());
        }
    } else if s == "TXT" {
        return Colado::Text;
    }
    Colado::Nada
}

/// a altura maxima (em linhas) da caixa de entrada (5.3; o
/// clique do rato em 5.5 precisa do mesmo valor: o layout e o
/// mesmo)
const MAX_IN: usize = 4;

/// build 5.5: o layout da ecran (cabecalho, mensagens, plano,
/// entrada, rodape) — partilhado pelo desenhar e pelo clique do
/// rato (o clique tem de saber onde esta a caixa de entrada; as
/// constrangas nao se duplicam). 5.12 (P1.2): o bloco do plano
/// (Length 0 = inexistente, o layout segue o de antes)
fn layout_tela(
    area: ratatui::layout::Rect,
    n_in: usize,
    n_todo: usize,
) -> std::rc::Rc<[ratatui::layout::Rect]> {
    Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(2),
            Constraint::Length(n_todo as u16),
            Constraint::Length(n_in as u16),
            Constraint::Length(1),
        ])
        .split(area)
}

/// build 5.3: a caixa de entrada desenhada (as linhas logicas
/// quebradas na largura w, margem 3 para o prompt "> ") + o
/// mapeamento do cursor: (linhas desenhadas, linha desenhada do
/// cursor, coluna do cursor nessa linha, altura total). A janela
/// visivel (max_linhas) e calculada para o cursor ficar sempre a
/// ver. build 5.5: o 4o elemento e, por linha desenhada da
/// janela, (linha logica, char inicial nessa linha, espacos
/// iniciais ocultos) — o mapeio inverso que o clique do rato usa
/// para posicionar o cursor.
fn caixa_input(
    tui: &Tui,
    w: usize,
    max_linhas: usize,
) -> (Vec<String>, usize, usize, Vec<(usize, usize, usize)>) {
    let w = w.saturating_sub(3).max(1);
    let mut disp: Vec<String> = Vec::new();
    let mut mapeo: Vec<(usize, usize, usize)> = Vec::new();
    let mut cur_disp = 0usize;
    let mut cur_col = 0usize;
    for (idx, line) in tui.input.iter().enumerate() {
        let ch: Vec<(char, Style)> = line
            .chars()
            .map(|c| (c, Style::default()))
            .collect();
        if idx == tui.cur_line {
            cur_disp = disp.len();
        }
        if ch.is_empty() {
            disp.push(String::new());
            mapeo.push((idx, 0, 0));
            continue;
        }
        let wrapped = envolver(&ch, w);
        if idx == tui.cur_line {
            // build 5.3.2 (panic medido no screenshot do user): o
            // target so existe para a linha do cursor. Antes
            // aplicava-se o offset do cursor a TODAS as linhas —
            // com a linha 1 mais curta que o offset da linha 2, o
            // slice "linha[..cur_col]" panico fora da guarda
            let target = line[..tui.cur_col].chars().count();
            let mut achou = false;
            for (k, (chars, start, cons)) in wrapped.iter().enumerate() {
                if target < start + cons {
                    // build 5.3.1: a posicao desenhada e contada em
                    // CHARS (aqui contava-se o clamp em BYTES —
                    // txt.len(): um acento e 2 bytes mas 1 char, e o
                    // cursor ficava alem do fim da linha desenhada;
                    // o split em desenhar panico — o bug que o user
                    // mediu). lead = os espacos iniciais consumidos
                    // (a linha desenhada comeca em start+lead, nao
                    // em start)
                    let lead = cons - chars.len();
                    cur_disp = disp.len() + k;
                    cur_col = target.saturating_sub(start + lead).min(chars.len());
                    achou = true;
                    break;
                }
            }
            if !achou {
                // cursor alem do fim (ex.: so espacos no fim) — em
                // CHARS (5.3.1: o mesmo bug de bytes acima)
                if let Some((chars, _, _)) = wrapped.last() {
                    cur_disp = disp.len() + wrapped.len() - 1;
                    cur_col = chars.len();
                }
            }
        }
        for (chars, start, cons) in wrapped {
            disp.push(chars.iter().map(|(c, _)| *c).collect());
            mapeo.push((idx, start, cons - chars.len()));
        }
    }
    let total = disp.len();
    let inicio = if total > max_linhas {
        cur_disp.saturating_sub(max_linhas - 1)
    } else {
        0
    };
    let fim = (inicio + max_linhas).min(total);
    (
        disp[inicio..fim].to_vec(),
        cur_disp - inicio,
        cur_col,
        mapeo[inicio..fim].to_vec(),
    )
}

/// os chars de uma linha (com o estilo de cada span) — a ponte
/// entre o markdown renderizado e o envolver
fn chars_de(l: &Line<'static>) -> Vec<(char, Style)> {
    l.spans
        .iter()
        .flat_map(|s| s.content.as_ref().chars().map(move |c| (c, s.style)))
        .collect()
}

/// build 5.9: o ponto (row, col) esta dentro da area (funcao
/// pura, testavel)
fn ponto_na_area(row: u16, col: u16, x: u16, y: u16, w: u16, h: u16) -> bool {
    row >= y && row < y + h && col >= x && col < x + w
}

/// build 5.9: as linhas desenhadas das mensagens SO EM CHARS
/// (sem estilo) — o MESMO pipeline do desenho (linhas_mensagens +
/// envolver na largura da area). A selecao copia o texto que o
/// user VIU: as quebras de linha sao as do ecrã
fn linhas_disp(msgs: &[Msg], w: usize) -> Vec<Vec<char>> {
    let logicas = linhas_mensagens(msgs);
    let mut disp: Vec<Vec<char>> = Vec::new();
    for l in &logicas {
        let ch = chars_de(l);
        if ch.is_empty() {
            disp.push(Vec::new());
            continue;
        }
        for (line, _, _) in envolver(&ch, w) {
            disp.push(line.iter().map(|(c, _)| *c).collect());
        }
    }
    disp
}

/// build 5.9: a selecao em (row, col) das linhas desenhadas ->
/// texto (funcao pura, testavel). INCLUSIVE nas duas pontas (a
/// celula onde o user larga pertence a selecao, como nas selecoes
/// de terminal). Normaliza as pontas (o arrastar pode ser em
/// qualquer direcao), clamp aos comprimentos das linhas e inclui
/// os '\n' entre as linhas
fn texto_sel(linhas: &[Vec<char>], ra: usize, ca: usize, rb: usize, cb: usize) -> String {
    if linhas.is_empty() {
        return String::new();
    }
    let (lo, hi) = if (ra, ca) <= (rb, cb) {
        ((ra, ca), (rb, cb))
    } else {
        ((rb, cb), (ra, ca))
    };
    let ultimo = linhas.len() - 1;
    let hi_row = hi.0.min(ultimo);
    let mut out = String::new();
    for i in lo.0..=hi_row {
        let line = &linhas[i];
        let start = if i == lo.0 { lo.1 } else { 0 };
        let end = if i == hi_row {
            if hi.0 > ultimo {
                line.len() // a ponta passa do fim: a linha toda
            } else {
                hi.1.saturating_add(1) // inclusive na ponta final
            }
        } else {
            line.len()
        };
        let start = start.min(line.len());
        let end = end.min(line.len());
        if end > start {
            out.push_str(&line[start..end].iter().collect::<String>());
        }
        if i < hi_row {
            out.push('\n');
        }
    }
    out
}

/// build 5.9: a linha desenhada com a selecao destacada (REVERSE
/// no intervalo desta linha) — a MESMA semantica de texto_sel
/// (inclusive nas pontas: o user ve exatamente o que copia). A
/// juntura de spans quebra quando o estilo muda OU quando se
/// entra/sai da selecao
fn linha_sel(chars: &[(char, Style)], sel: Option<[usize; 4]>, abs: usize) -> Line<'static> {
    let mut range: Option<(usize, usize)> = None;
    if let Some([ra, ca, rb, cb]) = sel {
        let (lo, hi) = if (ra, ca) <= (rb, cb) {
            ((ra, ca), (rb, cb))
        } else {
            ((rb, cb), (ra, ca))
        };
        if abs >= lo.0 && abs <= hi.0 {
            let c0 = if abs == lo.0 { lo.1 } else { 0 };
            // fim aberto no +1: a selcao e inclusive na ponta
            let c1 = if abs == hi.0 {
                hi.1.saturating_add(1)
            } else {
                usize::MAX
            };
            if c1 > c0 {
                range = Some((c0, c1));
            }
        }
    }
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let dentro = range.is_some_and(|(a, b)| i >= a && i < b);
        let mut j = i + 1;
        while j < chars.len() {
            let dj = range.is_some_and(|(a, b)| j >= a && j < b);
            if dj != dentro || chars[j].1 != chars[i].1 {
                break;
            }
            j += 1;
        }
        let txt: String = chars[i..j].iter().map(|(c, _)| c).collect();
        let st = chars[i].1;
        let st = if dentro {
            st.add_modifier(Modifier::REVERSED)
        } else {
            st
        };
        spans.push(Span::styled(txt, st));
        i = j;
    }
    Line::from(spans)
}

/// build 5.3.2: as linhas logicas das mensagens (funcao pura,
/// testavel sem terminal). Entre duas mensagens va SEMPRE uma
/// linha em branco — o user mediu no ecran: sem espaco, o fim de
/// uma resposta colava com a pergunta seguinte e nao se via onde
/// uma acabava e a outra comecava.
fn linhas_mensagens(msgs: &[Msg]) -> Vec<Line<'static>> {
    let mut logicas: Vec<Line<'static>> = Vec::new();
    for m in msgs {
        if !logicas.is_empty() {
            logicas.push(Line::default()); // o espaco entre mensagens
        }
        match m.tomo {
            Tone::User => {
                logicas.push(Line::from(vec![
                    Span::styled(
                        "tu  ",
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(m.texto.clone()),
                ]));
            }
            Tone::Body => {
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
                        logicas.push(Line::from(spans));
                        logicas.extend(it);
                    }
                    None => {
                        logicas.push(Line::from(vec![Span::styled(
                            "nous ",
                            Style::default()
                                .fg(Color::Green)
                                .add_modifier(Modifier::BOLD),
                        )]));
                    }
                }
            }
            // 5.10 (A4): o diff — cor por linha pelo sinal (o
            // git do terminal: + verde, - vermelho, contexto dim)
            Tone::Diff => {
                let st = match m.texto.chars().next() {
                    Some('+') => Style::default().fg(Color::Green),
                    Some('-') => Style::default().fg(Color::Red),
                    _ => Style::default().add_modifier(Modifier::DIM),
                };
                logicas.push(Line::from(Span::styled(
                    m.texto.clone(),
                    st,
                )));
            }
            other => {
                let parts: Vec<&str> = m.texto.lines().collect();
                if parts.is_empty() {
                    logicas.push(Line::default());
                } else {
                    for p in parts {
                        logicas.push(Line::from(Span::styled(
                            p.to_string(),
                            estilo(other),
                        )));
                    }
                }
            }
        }
    }
    logicas
}

/// desenha um frame (a TUI so desenha; nao decide nada)
///
/// build 5.3: as mensagens sao quebradas a NIVEAL de char na
/// largura do ecrã ANTES do draw (o ratatui faz wrap por linha
/// logica e o scroll contava logicas, nao desenhadas — uma
/// resposta longa nao se via por inteiro, nem pelo fim). O
/// scroll (PgUp/PgDn) passa a contar LINHAS DESENHADAS. A caixa
/// de entrada cresce (1..4 linhas) conforme o texto.
/// 5.12 (P1.2): as linhas do bloco do plano — cabecalho com o
/// progresso + as tarefas (teto 7 + marcador). Puro e testavel.
/// Estados: pendente [ ] / em_curso [>] / concluido [x]
fn linhas_todo(tarefas: &[(String, String)]) -> Vec<Line<'static>> {
    if tarefas.is_empty() {
        return Vec::new();
    }
    let feitos = tarefas
        .iter()
        .filter(|(_, e)| e == "concluido")
        .count();
    let mut out = vec![Line::from(vec![
        Span::styled(
            "plano",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" ({}/{})", feitos, tarefas.len()),
            Style::default().add_modifier(Modifier::DIM),
        ),
    ])];
    for (t, e) in tarefas.iter().take(7) {
        let (m, cor) = match e.as_str() {
            "concluido" => ("[x]", Color::Green),
            "em_curso" => ("[>]", Color::Yellow),
            _ => ("[ ]", Color::DarkGray),
        };
        out.push(Line::from(Span::styled(
            format!("{m} {t}"),
            Style::default().fg(cor),
        )));
    }
    if tarefas.len() > 7 {
        out.push(Line::from(Span::styled(
            format!("(+{} mais)", tarefas.len() - 7),
            Style::default().add_modifier(Modifier::DIM),
        )));
    }
    out
}

fn desenhar(t: &mut TScreen, tui: &mut Tui) -> Result<()> {
    // build 5.3.1: o estado e reparado ANTES de qualquer uso — a
    // TUI nunca panica sobre a entrada (a log do sanear apanha o
    // gatilho se a dessincronizacao voltar a acontecer)
    tui.sanear();
    // build 5.5: a dica de estado (F8 sem imagem, etc.) dura 4s
    if let Some((_, d)) = &tui.msg_estado {
        if Instant::now().duration_since(*d) >= Duration::from_secs(4) {
            tui.msg_estado = None;
        }
    }
    let area = t.size()?; // o size e (w,h); o layout quer um Rect
    // 5.13 (T4): o painel de estado lateral (F3) — em ecras
    // estreitos desliga-se sozinho (o chat tem prioridade)
    const PAINEL_W: u16 = 30;
    let (rect, painel) = rect_principal(area.width, area.height, tui.painel);
    // a caixa primeiro: a sua altura muda o layout das mensagens
    let (in_linhas, cur_disp, cur_col, _mapeo) =
        caixa_input(tui, rect.width as usize, MAX_IN);
    // 5.12 (P1.2): o bloco do plano (fixo, entre as mensagens e a
    // entrada; vazio = o layout de antes)
    let todo_lines = linhas_todo(&tui.todo);
    let n_todo = todo_lines.len();
    let partes = layout_tela(rect, in_linhas.len(), n_todo);
    let cab = Line::from(vec![
        Span::styled(
            "nous",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" — somos tu e a memoria", Style::default().add_modifier(Modifier::DIM)),
    ]);
    let logicas = linhas_mensagens(&tui.msgs);
    // quebrar a largura do ecrã (linhas desenhadas) e a janela de
    // scroll (0 = no fim). build 5.3.3: a coluna mais a direita da
    // area e a barra de scroll (1 col), por isso a largura do
    // texto e width-1
    let w = (partes[1].width.saturating_sub(1)).max(1) as usize;
    let mut disp: Vec<Vec<(char, Style)>> = Vec::new();
    for l in &logicas {
        let ch = chars_de(l);
        if ch.is_empty() {
            disp.push(Vec::new());
            continue;
        }
        for (line, _, _) in envolver(&ch, w) {
            disp.push(line);
        }
    }
    let vis = partes[1].height as usize;
    // a pagina do scroll (pgup/pgdn no foco resposta)
    tui.vis = vis;
    let total = disp.len();
    // 5.13 (T3): o estado do frame para as teclas (a selecao por
    // teclado e a copia com Ctrl+C usam estes valores)
    tui.total_disp = total;
    tui.w_disp = w;
    let tras = tui.tras.min(total.saturating_sub(vis));
    let inicio = total.saturating_sub(vis).saturating_sub(tras);
    let fim = (inicio + vis).min(total);
    // build 5.9: a janela em coordenadas absolutas (o mapeo do
    // rato na selecao) + o destaque da selecao ativa
    tui.ini = inicio;
    let janela: Vec<Line<'static>> = disp[inicio..fim]
        .iter()
        .enumerate()
        .map(|(i, chars)| linha_sel(chars, tui.sel, inicio + i))
        .collect();
    // a barra de scroll (nao ha overflow = nao ha barra)
    let barra = scrollbar(total, vis, inicio);
    // a caixa de entrada (o cursor e um bloco; a decisao pendente
    // fica em amarelo; as linhas continuas alinham sob o "> ")
    let decisor = tui.question.is_some();
    let estilo_input = if decisor {
        Style::default().fg(Color::Yellow)
    } else {
        Style::default()
    };
    let bloco_bg = if decisor {
        Color::Yellow
    } else {
        Color::DarkGray
    };
    // build 5.7: o placeholder do anexo (conceito do opencode:
    // [img] depois do texto; o caminho NUNCA se mostra)
    let chip: Option<Span<'static>> = tui.img_anexada.as_ref().map(|_| {
        Span::styled(
            " [img]",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::DIM),
        )
    });
    let pending_input: Vec<Line<'static>> = in_linhas
        .iter()
        .enumerate()
        .map(|(k, txt)| {
            let prompt = if k == 0 {
                Span::styled(
                    "> ",
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                Span::raw("  ")
            };
            let chip_aqui = if k == 0 { chip.clone() } else { None };
            if k == cur_disp {
                let chs: Vec<char> = txt.chars().collect();
                // guarda final (5.3.1): o cursor nunca excede a
                // linha desenhada; com o mapeamento em chars este
                // min nunca dispara — se disparar, a log do sanear
                // ja registou o estado
                let cc = cur_col.min(chs.len());
                let antes: String = chs[..cc].iter().collect();
                let depois: String = chs[cc..].iter().collect();
                let mut spans = vec![
                    prompt,
                    Span::styled(antes, estilo_input.clone()),
                    Span::styled("█", Style::default().bg(bloco_bg)),
                    Span::styled(depois, estilo_input.clone()),
                ];
                if let Some(c) = chip_aqui {
                    spans.push(c);
                }
                Line::from(spans)
            } else {
                let mut spans = vec![prompt, Span::styled(txt.clone(), estilo_input.clone())];
                if let Some(c) = chip_aqui {
                    spans.push(c);
                }
                Line::from(spans)
            }
        })
        .collect();
    // o rodape: a decisao pendente, o indicador, ou a dica
    // (com a entrada multi-linha as teclas mudam — a dica diz)
    // build 5.9: a selecao ativa tem a sua dica (o que o arrastar
    // fez e como o user o confirma/limpa)
    let dica = if tui.sel.is_some() {
        "selecao: shift+setas estende (e segue o scroll); ctrl+c copia; esc limpa"
    } else if tui.foco {
        "shift+setas: selecionar; pgup/pgdn: pagina; setas: linha; tab: prompt"
    } else if tui.input.len() > 1 {
        "shift+enter nova linha; tab: ler a resposta; esc limpar; enter envia"
    } else {
        "tab: ler a resposta; arrastar/shift+setas: copiar; clique direito ou f8: colar imagem; f3: painel"
    };
    let rodape = if let Some((rotulo, _)) = &tui.question {
        Line::from(Span::styled(rotulo.clone(), Style::default().fg(Color::Yellow)))
    } else if let Some((r, desde)) = &tui.pensando {
        let t = (Instant::now().duration_since(*desde).as_millis() / 400) % 4;
        Line::from(Span::styled(
            format!("{r}{}", ".".repeat(t as usize)),
            Style::default().add_modifier(Modifier::DIM),
        ))
    } else if let Some((m, _)) = &tui.msg_estado {
        // build 5.5: a dica de estado (F8 sem imagem) tem
        // precedencia sobre a dica normal
        Line::from(Span::styled(m.clone(), Style::default().add_modifier(Modifier::DIM)))
    } else if tui.img_anexada.is_some() {
        // build 5.7: o anexo ativo tem a sua dica persistente
        // (so o [img] na caixa; o detalhe do temp nunca aparece)
        Line::from(Span::styled(
            "imagem anexada [img] — enter envia; esc remove",
            Style::default().add_modifier(Modifier::DIM),
        ))
    } else {
        Line::from(Span::styled(dica, Style::default().add_modifier(Modifier::DIM)))
    };
    // um unico draw por iteracao do loop (o ratatui so pinta
    // dentro do frame)
    t.draw(|frame| {
        frame.render_widget(Paragraph::new(cab), partes[0]);
        frame.render_widget(Paragraph::new(janela), partes[1]);
        // build 5.3.3: a barra (o polegar e proporcional ao que se
        // ve; a posicao acompanha a janela)
        if let Some((thumb, top)) = barra {
            let bx = partes[1].x + partes[1].width - 1;
            for r in 0..vis {
                let c = if (top..top + thumb).contains(&r) { '█' } else { '░' };
                frame.buffer_mut()[(bx, partes[1].y + r as u16)]
                    .set_char(c)
                    .set_style(Style::default().add_modifier(Modifier::DIM));
            }
        }
        // 5.12 (P1.2): o plano (vazio = rect de altura 0)
        if !todo_lines.is_empty() {
            frame.render_widget(Paragraph::new(todo_lines), partes[2]);
        }
        frame.render_widget(Paragraph::new(pending_input), partes[3]);
        frame.render_widget(Paragraph::new(rodape), partes[4]);
        // 5.13 (T4): o painel de estado lateral — as linhas ja
        // formatadas pelo fio do painel (daemon + mcp + projeto);
        // o estilo (rotulo atenuado, valor a cor do estado) e o
        // do opencode (o pedido do user)
        if painel {
            let pl = linhas_painel(&tui.info);
            frame.render_widget(
                Paragraph::new(pl).block(
                    ratatui::widgets::Block::default()
                        .borders(ratatui::widgets::Borders::LEFT)
                        .title(" estado (F3) "),
                ),
                ratatui::layout::Rect::new(
                    area.width - PAINEL_W,
                    0,
                    PAINEL_W,
                    area.height,
                ),
            );
        }
    })?;
    Ok(())
}

/// 5.13 (T4): o rect principal (com/sem o painel de estado) — a
/// MESMA conta no desenho e no rato (se divergissem, o clique
/// errava a caixa/a mensagem). Devolve o rect e se o painel esta
/// a caber (em ecras estreitos desliga-se sozinho)
fn rect_principal(area_w: u16, area_h: u16, painel: bool) -> (ratatui::layout::Rect, bool) {
    const PAINEL_W: u16 = 30;
    if painel && area_w > PAINEL_W + 20 {
        (
            ratatui::layout::Rect::new(0, 0, area_w - PAINEL_W, area_h),
            true,
        )
    } else {
        (ratatui::layout::Rect::new(0, 0, area_w, area_h), false)
    }
}

/// 5.13 (T4 fix): o ultimo componente de um caminho para o painel
/// ("C:\a\b\c" -> "c"); raiz/vazio devolve como esta. A largura do
/// painel e 30 — o caminho completo nunca cabe
fn fim_caminho(p: &str) -> String {
    let t = p.trim_end_matches(['\\', '/']);
    match t.rsplit(['\\', '/']).next() {
        Some(c) if !c.is_empty() => c.to_string(),
        _ => p.to_string(),
    }
}

/// 5.13 (T4): as linhas do painel a partir dos dados do daemon
/// (pura, testavel): cerebro + breaker + embed + grafo + sono +
/// asks + MCP + projeto/cwd. Cada seccao e fail-soft (campo
/// ausente = a linha sai, o painel nunca panica). O MEDIDO do
/// user: as linhas longas quebravam feio na largura de 30 —
/// agora cada linha tem <= 28 chars (os detalhes em sub-linhas
/// com 2 espacos)
fn linhas_info_dados(
    stats: &serde_json::Value,
    tools: &serde_json::Value,
    projeto: &str,
    cwd: &str,
) -> Vec<String> {
    let mut l: Vec<String> = Vec::new();
    if let Some(pref) = stats["modelos"]["preferred"].as_str() {
        l.push(format!("cerebro: {pref}"));
        let m = &stats["modelos"]["metricas"][pref];
        if m.is_object() {
            let n = m["n"].as_u64().unwrap_or(0);
            let falhas = m["falhas"].as_u64().unwrap_or(0);
            let media = m["media_ms_sucesso"].as_u64().unwrap_or(0);
            l.push(format!("  {n} chamadas, {falhas} falhas"));
            l.push(format!("  media {media}ms"));
        }
    }
    let abertos = stats["breaker"]["abertos"].as_array().map(|a| a.len()).unwrap_or(0);
    l.push(if abertos == 0 {
        "breaker: fechado".to_string()
    } else {
        format!("breaker: {abertos} ABERTO(S)")
    });
    if let Some(mdl) = stats["embed"]["modelo"].as_str() {
        let ok = stats["embed"]["disponivel"].as_bool().unwrap_or(false);
        l.push(format!("embed: {mdl} {}", if ok { "ok" } else { "fora" }));
    }
    if let Some(c) = stats["claims_total"].as_u64() {
        let pend = stats["pending_raw"].as_u64().unwrap_or(0);
        l.push(format!("grafo: {c} claims"));
        l.push(format!("  {pend} pendentes"));
    }
    l.push(if stats["a_dormir"].as_bool().unwrap_or(false) {
        "sono: a dormir".to_string()
    } else {
        "sono: activo".to_string()
    });
    if let Some(a) = stats["asks"].as_u64() {
        l.push(format!("asks: {a}"));
    }
    l.push(String::new());
    match tools["mcp"].as_array() {
        None => l.push("mcp: (sem dados)".to_string()),
        Some(arr) if arr.is_empty() => l.push("mcp: (nao configurado)".to_string()),
        Some(arr) => {
            l.push(format!("mcp: {} server(s)", arr.len()));
            for s in arr {
                let nome = s["nome"].as_str().unwrap_or("?");
                let ativo = s["ativo"].as_bool().unwrap_or(false);
                let n = s["ferramentas"].as_u64().unwrap_or(0);
                l.push(format!(
                    "  {nome}: {} ({n} tools)",
                    if ativo { "ok" } else { "fora" }
                ));
            }
        }
    }
    l.push(String::new());
    let projeto = if projeto.trim().is_empty() {
        "(sem marcador)".to_string()
    } else {
        projeto.to_string()
    };
    l.push(format!("projeto: {projeto}"));
    l.push(format!("cwd: {}", fim_caminho(cwd)));
    l
}

/// 5.13 (T4 fix): o estilo do painel no modelo do opencode (o
/// MEDIDO do user: "mais bonitinho e profissional") — rotulo
/// atenuado, valor a cor do estado: verde = bem (fechado/ok),
/// vermelho = mal (fora), amarelo = atencao (ABERTO/a dormir).
/// Sub-linhas (2 espacos) e linhas sem ":" ficam atenuadas
fn linhas_painel(linhas: &[String]) -> Vec<Line<'static>> {
    linhas
        .iter()
        .map(|s| {
            if s.is_empty() {
                return Line::default();
            }
            if s.starts_with(' ') {
                return Line::from(Span::styled(
                    s.clone(),
                    Style::default().add_modifier(Modifier::DIM),
                ));
            }
            match s.split_once(": ") {
                None => Line::from(Span::styled(
                    s.clone(),
                    Style::default().add_modifier(Modifier::DIM),
                )),
                Some((rotulo, valor)) => {
                    let cor = if valor.contains("fora") {
                        Some(Color::Red)
                    } else if valor.contains("ABERTO") || valor == "a dormir" {
                        Some(Color::Yellow)
                    } else if valor == "fechado" || valor == "ok" || valor.ends_with(" ok") {
                        Some(Color::Green)
                    } else {
                        None
                    };
                    let mut st = Style::default();
                    if let Some(c) = cor {
                        st = st.fg(c);
                    }
                    Line::from(vec![
                        Span::styled(
                            format!("{rotulo}: "),
                            Style::default().add_modifier(Modifier::DIM),
                        ),
                        Span::styled(valor.to_string(), st),
                    ])
                }
            }
        })
        .collect()
}

/// 5.13 (T4): as linhas do painel (o daemon responde em 10s; se
/// estiver fora, o painel diz — fail-soft, nunca panica)
fn linhas_info(base: &str, projeto: &str, cwd: &str) -> Vec<String> {
    match (
        crate::get_json(base, "/v1/stats").ok(),
        crate::get_json(base, "/v1/tools").ok(),
    ) {
        (Some(s), Some(t)) => linhas_info_dados(&s, &t, projeto, cwd),
        (Some(s), None) => linhas_info_dados(&s, &serde_json::json!({}), projeto, cwd),
        (None, _) => vec![
            "(daemon: fora)".to_string(),
            String::new(),
            format!("projeto: {projeto}"),
            format!("cwd: {cwd}"),
        ],
    }
}

/// 5.13 (T3): a extensao da selecao por Shift+setas (pura,
/// testavel). `passo` +1 = para baixo, -1 = para cima (x `page`:
/// 1 linha ou 1 pagina). Sem selecao: ancora na 1a linha visivel
/// e comeca a estender. A ponta anda e o auto-scroll (o `tras`
/// novo) a segue: para baixo, a ponta fica na ultima linha
/// visivel; para cima, na 1a. Assim a selecao passa do fim da
/// pagina e chega ate ao fim da conversa (o bug MEDIDO do user)
fn sel_mover(
    sel: Option<[usize; 4]>,
    ini: usize,
    vis: usize,
    total: usize,
    tras: usize,
    passo: i32,
    page: usize,
) -> (Option<[usize; 4]>, usize) {
    let vis = vis.max(1);
    let total = total.max(1);
    let delta = passo * page.max(1) as i32;
    match sel {
        None => {
            if passo < 0 {
                return (None, tras);
            }
            let r1 = (ini as i32 + 1).clamp(ini as i32, (total - 1) as i32) as usize;
            (Some([ini, 0, r1, 0]), tras)
        }
        Some(s) => {
            let r1 = (s[2] as i32 + delta).clamp(s[0] as i32, (total - 1) as i32) as usize;
            let tras = if r1 >= ini + vis {
                // a ponta ficou abaixo do fim visivel: descer ate
                // ela ser a ultima linha (tras = total - vis - ini)
                (total.saturating_sub(vis)).saturating_sub((r1 - vis + 1).min(total.saturating_sub(vis)))
            } else if r1 < ini {
                // a ponta ficou acima do inicio visivel: subir ate
                // ela ser a 1a linha
                (total.saturating_sub(vis)).saturating_sub(r1)
            } else {
                tras
            };
            (Some([s[0], s[1], r1, s[3]]), tras)
        }
    }
}

/// build 5.3.3: a geometria da barra de scroll (funcao pura,
/// testavel): sem overflow = None; com, o tamanho do polegar
/// (proporcional a vis/total, minimo 2) e a row do topo,
/// proporcional a posicao da janela. O polegar nunca passa do
/// fim da barra
fn scrollbar(total: usize, vis: usize, inicio: usize) -> Option<(usize, usize)> {
    if vis == 0 || total <= vis {
        return None;
    }
    let thumb = ((vis * vis) / total).max(2).min(vis);
    let max_top = vis.saturating_sub(thumb);
    let top = inicio.saturating_mul(max_top) / (total - vis);
    Some((thumb, top))
}

/// build 5: a porta da TUI. Falha se nao ha terminal (o caller
/// cai para a cara de texto). Em qualquer saida (normal, erro,
/// Ctrl+C) o terminal volta ao estado anterior.
pub fn run(base: &str, cwd: &str, projeto: &str, marker: &str) -> Result<()> {
    let res = run_interno(base, cwd, projeto, marker);
    let mut out = std::io::stdout();
    execute!(out, LeaveAlternateScreen, DisableMouseCapture).ok();
    disable_raw_mode().ok();
    res
}

fn run_interno(base: &str, cwd: &str, projeto: &str, marker: &str) -> Result<()> {
    enable_raw_mode()?;
    let mut out = std::io::stdout();
    // build 5.3.3: a captura do rato e do user (a roda faz scroll
    // na area de mensagens). Troca medida e comunicada: no
    // Windows Terminal o clique-direito-para-colar deixa de ser
    // do terminal (o rato passa a ser nosso); o Ctrl+V continua a
    // colar (o console trata-o em baixo do modo de rato)
    execute!(out, EnterAlternateScreen, EnableMouseCapture)?;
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
    let cwd_own = cwd.to_string();
    let (tx, rx) = mpsc::channel::<Request>();
    // 5.13 (T4): o clone do canal para o fio do painel (antes de o
    // original ir para o fio da conversa)
    let tx_painel = tx.clone();
    std::thread::spawn(move || {
        let mut face = Remota { tx };
        let r = crate::conversa(
            &base_own,
            &mut face,
            &ctx,
            std::path::Path::new(&cwd_own),
        );
        if let Err(e) = r {
            face.line(Tone::Error, &format!("erro: {e}"));
        }
        face.tx.send(Request::End).ok();
    });
    // 5.13 (T4): o painel de estado — o fio atualiza as linhas a
    // cada 10s (stats + tools). O Drop guard para-o em qualquer
    // saida da TUI (sem isto o fio vivo impedia o processo de sair)
    let base_p = base.to_string();
    let proj_p = projeto.to_string();
    let cwd_p = cwd.to_string();
    let parar = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    struct PararInfo(std::sync::Arc<std::sync::atomic::AtomicBool>);
    impl Drop for PararInfo {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    let _parar_info = PararInfo(parar.clone());
    std::thread::spawn(move || {
        loop {
            let linhas = linhas_info(&base_p, &proj_p, &cwd_p);
            let _ = tx_painel.send(Request::Info(linhas));
            // 10s, acordando por segundo para ver o parar (a saida
            // da TUI nao fica presa no sleep)
            for _ in 0..10 {
                if parar.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    });
    let mut tui = Tui::novo();
    tui.base = base.to_string();
    // 5.12 (P2.2): o RESTAURO da conversa — as ultimas trocas deste
    // projeto no daemon (o user nao perde a conversa se o TUI
    // fechar/cair; a conversa persiste no RAW). Fail-soft: daemon
    // fora ou erro = arranque limpo (o de antes)
    if let Ok(v) = crate::get_json(base, &format!("/v1/sessao?cwd={cwd}")) {
        if let Some(trocas) = v.get("trocas").and_then(|t| t.as_array()) {
            for t in trocas {
                if let (Some(q), Some(a)) = (
                    t.get("pergunta").and_then(|x| x.as_str()),
                    t.get("resposta").and_then(|x| x.as_str()),
                ) {
                    if !q.trim().is_empty() && !a.trim().is_empty() {
                        tui.msg(Tone::User, q.to_string());
                        tui.msg(Tone::Body, a.to_string());
                    }
                }
            }
        }
    }
    tui.msg(
        Tone::Meta,
        "ajuda para os comandos; a conversa fica no grafo.".to_string(),
    );
    loop {
        while let Ok(p) = rx.try_recv() {
            tui.pedido(p);
        }
        if tui.fim {
            break;
        }
        // build 5.3: esvaziar TODOS os eventos pendentes antes de
        // redesenhar. Um paste e milhares de eventos; trata-los um
        // por frame (50ms + draw) demorava minutos e fazia o
        // ecran tremer. A leitura humana (uma tecla por frame) nao
        // muda; o paste chega inteiro num frame
        let mut tem = crossterm::event::poll(Duration::from_millis(50)).unwrap_or(false);
        while tem {
            match crossterm::event::read() {
                Ok(CEvent::Key(k)) => tui.tecla(k),
                // build 5.3.3: a roda do rato scrolla as mensagens
                // (3 linhas por entada; o clamp e no desenho).
                // Funciona com o foco em qualquer sitio — a roda
                // nao e ambigua
                Ok(CEvent::Mouse(m)) => match m.kind {
                    MouseEventKind::ScrollUp => tui.tras = tui.tras.saturating_add(3),
                    MouseEventKind::ScrollDown => tui.tras = tui.tras.saturating_sub(3),
                    // 5.13 (fix, MEDIDO do user: "nao me permitiu
                    // fazer paste da imagem"): o clique DIREITO cola
                    // a imagem do clipboard (o mesmo que F8/Ctrl+V).
                    // O rato esta capturado pelo TUI, entao o
                    // terminal ja nao faz o "colar" proprio do
                    // clique direito — o evento chegava e nada
                    // acontecia (o gesto natural do user)
                    MouseEventKind::Down(MouseButton::Right) => {
                        tui.colar_clipboard(false)
                    }
                    // build 5.5/5.9: o botao esquerdo — NA caixa de
                    // entrada posiciona o cursor (o "> " de 2 chars
                    // antecede o texto); NA area de mensagens
                    // COMEÇA/ATUALIZA a selecao (o arrastar copia —
                    // a alternate screen + a captura tiraram a
                    // selecao nativa do terminal); NOUTRA ZONA
                    // limpa a selecao. A roda continua global
                    MouseEventKind::Down(MouseButton::Left)
                    | MouseEventKind::Drag(MouseButton::Left)
                    | MouseEventKind::Up(MouseButton::Left) => {
                        if let Ok(area) = terminal.size() {
                            // 5.13 (T4): o MESMO rect do desenho
                            // (o painel ocupa a margem direita)
                            let (rect, _p) =
                                rect_principal(area.width, area.height, tui.painel);
                            let (in_linhas, _, _, mapeo) =
                                caixa_input(&tui, rect.width as usize, MAX_IN);
                            let partes = layout_tela(
                                rect,
                                in_linhas.len(),
                                linhas_todo(&tui.todo).len(),
                            );
                            let caixa = partes[3];
                            let msg_area = partes[1];
                            let na_caixa = ponto_na_area(
                                m.row,
                                m.column,
                                caixa.x,
                                caixa.y,
                                caixa.width,
                                caixa.height,
                            );
                            let na_mensagens = ponto_na_area(
                                m.row,
                                m.column,
                                msg_area.x,
                                msg_area.y,
                                msg_area.width,
                                msg_area.height,
                            );
                            match m.kind {
                                MouseEventKind::Down(MouseButton::Left) => {
                                    if na_caixa {
                                        tui.clique(
                                            (m.row - caixa.y) as usize,
                                            (m.column - caixa.x).saturating_sub(2) as usize,
                                            &mapeo,
                                        );
                                        tui.sel = None;
                                    } else if na_mensagens {
                                        let r = tui.ini.saturating_add(
                                            (m.row - msg_area.y) as usize,
                                        );
                                        let c = m.column.saturating_sub(msg_area.x) as usize;
                                        tui.sel = Some([r, c, r, c]);
                                    } else {
                                        tui.sel = None;
                                    }
                                }
                                MouseEventKind::Drag(MouseButton::Left) => {
                                    // so arrasta se ha selecao em
                                    // curso (o Down a comecou);
                                    // fora da area, a ponta fica
                                    // onde estava
                                    if let (Some(s), true) = (tui.sel, na_mensagens) {
                                        let r = tui.ini
                                            .saturating_add((m.row - msg_area.y) as usize);
                                        let c = m.column.saturating_sub(msg_area.x) as usize;
                                        tui.sel = Some([s[0], s[1], r, c]);
                                    }
                                }
                                MouseEventKind::Up(MouseButton::Left) => {
                                    if let Some(s) = tui.sel.take() {
                                        if s[0] == s[2] && s[1] == s[3] {
                                            // clique curto: limpa
                                        } else {
                                            // a mesma largura do
                                            // desenho (text =
                                            // width-1, a barra de
                                            // scroll ocupa a ultima
                                            // coluna)
                                            let w = (msg_area.width.saturating_sub(1)).max(1)
                                                as usize;
                                            tui.copiar_selecao(s, w);
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                },
                Ok(_) => {}
                Err(_) => break,
            }
            tem = crossterm::event::poll(Duration::from_millis(0)).unwrap_or(false);
        }
        desenhar(&mut terminal, &mut tui)?;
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

    // ===== build 5.3: envolver, caixa multi-linha, paste =====

    fn chs(s: &str) -> Vec<(char, Style)> {
        s.chars().map(|c| (c, Style::default())).collect()
    }

    fn txt(w: &[(Vec<(char, Style)>, usize, usize)]) -> Vec<String> {
        w.iter()
            .map(|(c, _, _)| c.iter().map(|(x, _)| x).collect())
            .collect()
    }

    #[test]
    fn envolver_quebra_a_palavra_e_nao_deixa_espaco_na_frente() {
        // "ola mundo bonito" com w=8: quebra no ultimo espaco que
        // couber; as linhas seguintes comecam com a palavra (sem
        // espaco a frente)
        let w = envolver(&chs("ola mundo bonito"), 8);
        assert_eq!(txt(&w), vec!["ola", "mundo", "bonito"]);
        // o mapeamento cobre todos os chars (contiguo, sem buracos)
        let fim: usize = w.iter().map(|(_, s, c)| s + c).max().unwrap_or(0);
        assert_eq!(fim, "ola mundo bonito".len());
    }

    #[test]
    fn envolver_corta_token_inquebravel() {
        // uma URL longa nao tem espacos: corta por caracteres
        let w = envolver(&chs("abcdefghij"), 3);
        assert_eq!(txt(&w), vec!["abc", "def", "ghi", "j"]);
    }

    #[test]
    fn envolver_curto_e_vazio() {
        assert_eq!(txt(&envolver(&chs("oi"), 8)), vec!["oi"]);
        assert!(envolver(&[], 8).is_empty());
    }

    #[test]
    fn ponto_na_area_testa_as_bordas() {
        // area em (x=2, y=3), 10x5
        assert!(ponto_na_area(3, 2, 2, 3, 10, 5));
        assert!(ponto_na_area(7, 11, 2, 3, 10, 5));
        assert!(!ponto_na_area(2, 2, 2, 3, 10, 5)); // por cima
        assert!(!ponto_na_area(8, 2, 2, 3, 10, 5)); // por baixo
        assert!(!ponto_na_area(3, 1, 2, 3, 10, 5)); // a esquerda
        assert!(!ponto_na_area(3, 12, 2, 3, 10, 5)); // a direita
    }

    #[test]
    fn texto_sel_copia_uma_linha_e_varias() {
        let linha_de = |s: &str| s.chars().collect::<Vec<char>>();
        let linhas = vec![
            linha_de("ola mundo"),
            linha_de(""),
            linha_de("a memoria"),
            linha_de("e o fio"),
        ];
        // meio de uma linha
        assert_eq!(texto_sel(&linhas, 0, 4, 0, 9), "mundo");
        // varias linhas: inclusive nas pontas (a coluna 3 e o
        // espaco de "ola mundo"; a coluna 7 passa do fim da ultima
        // linha = a linha toda) e o '\n' entre as linhas
        assert_eq!(
            texto_sel(&linhas, 0, 3, 3, 7),
            " mundo\n\na memoria\ne o fio"
        );
        // as pontas invertidas (o arrastar para tras) dao o mesmo
        assert_eq!(
            texto_sel(&linhas, 0, 3, 3, 7),
            texto_sel(&linhas, 3, 7, 0, 3)
        );
    }

    #[test]
    fn texto_sel_clampa_o_que_passa_do_fim() {
        let linhas = vec!["curta".chars().collect::<Vec<char>>()];
        // colunas alem do fim da linha nao contam
        assert_eq!(texto_sel(&linhas, 0, 2, 0, 99), "rta");
        // linhas alem do fim tambem nao
        assert_eq!(texto_sel(&linhas, 0, 0, 5, 1), "curta");
        assert_eq!(texto_sel(&[], 0, 0, 0, 1), "");
    }

    #[test]
    fn linhas_disp_e_o_que_o_user_ve() {
        let msgs = vec![Msg {
            tomo: Tone::User,
            texto: "ola".to_string(),
        }];
        // w=80: nao quebra; a linha do "tu" tem o prefixo proprio
        // do tomo — o importante: o texto chega inteiro
        let disp = linhas_disp(&msgs, 80);
        assert!(disp.iter().any(|l| l.iter().collect::<String>().contains("ola")));
        // quebra de linha larga = o texto quebra na largura
        let disp = linhas_disp(&msgs, 6);
        let todo: String = disp
            .iter()
            .map(|l| l.iter().collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(todo.contains("ola"));
        assert!(disp.iter().all(|l| l.len() <= 6));
    }

    #[test]
    fn linha_sel_destaca_so_o_intervalo() {
        let chars = chs("abcdefghij");
        // sem selecao: um unico span, sem REVERSE
        let l = linha_sel(&chars, None, 0);
        assert_eq!(l.spans.len(), 1);
        assert!(!l.spans[0].style.add_modifier.contains(Modifier::REVERSED));
        // selecao nas colunas 2..=6 da linha 0: o texto inteiro
        // chega, so o intervalo fica em REVERSE
        let l = linha_sel(&chars, Some([0, 2, 0, 6]), 0);
        let mut acc = String::new();
        let mut rev = String::new();
        for s in &l.spans {
            let t = s.content.as_ref();
            acc.push_str(t);
            if s.style.add_modifier.contains(Modifier::REVERSED) {
                rev.push_str(t);
            }
        }
        assert_eq!(acc, "abcdefghij");
        // inclusive nas duas pontas: as colunas 2,3,4,5,6
        assert_eq!(rev, "cdefg");
        // outra linha: nada destacado
        let l = linha_sel(&chars, Some([0, 2, 0, 6]), 1);
        for s in &l.spans {
            assert!(!s.style.add_modifier.contains(Modifier::REVERSED));
        }
        // selecao em varias linhas: a linha do meio fica toda
        // (a selecao vai da linha 0 a 2; a linha 1 e interior)
        let l = linha_sel(&chars, Some([0, 2, 2, 5]), 1);
        let rev: String = l
            .spans
            .iter()
            .filter(|s| s.style.add_modifier.contains(Modifier::REVERSED))
            .map(|s| s.content.as_ref().to_string())
            .collect();
        assert_eq!(rev, "abcdefghij");
    }

    #[test]
    fn a_caixa_mostra_toda_a_linha_longa_em_varias_linhas() {
        // o bug do screenshot: uma pergunta longa deixava de se
        // ver. Agora: quebra a largura e a caixa cresce (max 4)
        let mut t = Tui::novo();
        let longa = "qual e a diferenca entre recall e precision num sistema de retrieval";
        t.input = vec![longa.to_string()];
        t.cur_line = 0;
        t.cur_col = longa.len();
        let (linhas, cur_disp, cur_col, _) = caixa_input(&t, 30, 4);
        assert!(linhas.len() > 1, "tem de quebrar: {linhas:?}");
        // o cursor no fim do texto fica na ultima linha desenhada
        assert_eq!(cur_disp, linhas.len() - 1);
        assert_eq!(cur_col, linhas[cur_disp].len());
        // nenhuma palavra se perde na quebra (o espaco de quebra
        // e consumido mas nao desenhado)
        let orig: Vec<&str> = longa.split(' ').collect();
        let juntado = linhas.join(" ");
        let desenhadas: Vec<&str> = juntado.split(' ').filter(|s| !s.is_empty()).collect();
        assert_eq!(orig, desenhadas);
    }

    #[test]
    fn o_cursor_no_meio_de_uma_linha_longa_fica_a_ver() {
        let mut t = Tui::novo();
        let longa = "uma pergunta muito longa que ocupa varias linhas do ecran certo";
        t.input = vec![longa.to_string()];
        t.cur_line = 0;
        t.cur_col = 10; // perto do inicio
        let (linhas, cur_disp, _, _) = caixa_input(&t, 20, 4);
        // a janela (4 linhas) tem de conter a linha do cursor
        assert!(cur_disp < linhas.len());
    }

    #[test]
    fn backspace_no_inicio_da_linha_junta_a_anterior() {
        let mut t = Tui::novo();
        t.input = vec!["ola".into(), "mundo".into()];
        t.cur_line = 1;
        t.cur_col = 0;
        t.tecla(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(t.input.len(), 1);
        assert_eq!(t.input[0], "olamundo");
        assert_eq!(t.cur_col, 3);
    }

    #[test]
    fn paste_de_enter_vira_linha_e_nao_envia() {
        // rajada: o Enter a <30ms da tecla anterior (o paste)
        // nao pode disparar o enviar
        let mut t = Tui::novo();
        t.input = vec![String::new()];
        t.ultimo = Instant::now(); // "ja agora"
        t.tecla(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        t.ultimo = Instant::now(); // a rajada continua
        t.tecla(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(t.input.len(), 2, "o Enter do paste vira linha");
        assert!(t.msgs.is_empty(), "nada foi enviado");
    }

    #[test]
    fn enter_lento_envia() {
        // o Enter humano (>30ms apos a ultima tecla) envia
        let mut t = Tui::novo();
        t.input = vec!["ola".to_string()];
        t.cur_line = 0;
        t.cur_col = 3;
        t.ultimo = Instant::now() - Duration::from_millis(100);
        t.tecla(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(t.msgs.len(), 1);
        assert_eq!(t.msgs[0].texto, "ola");
        assert_eq!(t.input, vec![String::new()]);
    }

    #[test]
    fn shift_enter_faz_linha_sem_ser_rajada() {
        let mut t = Tui::novo();
        t.input = vec!["x".to_string()];
        t.cur_line = 0;
        t.cur_col = 1;
        t.ultimo = Instant::now() - Duration::from_millis(500);
        t.tecla(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
        assert_eq!(t.input.len(), 2);
        assert!(t.msgs.is_empty());
    }

    // ===== build 5.3.1: o panic medido (cursor em bytes vs chars) =====

    #[test]
    fn acento_no_fim_da_linha_nao_parte_o_cursor() {
        // O caso exato do screenshot do user: "ol" + "á". O á e
        // 2 bytes / 1 char; o cursor no fim fica no offset 4 (bytes)
        // mas a linha desenhada tem 3 CHARS — o split do desenho
        // panico com "range start index 4 out of range for slice of
        // length 3". Agora o mapeamento e em chars
        let mut t = Tui::novo();
        t.input = vec!["olá".to_string()];
        t.cur_line = 0;
        t.cur_col = "olá".len(); // 4 bytes
        let (linhas, cur_disp, cur_col, _) = caixa_input(&t, 30, 4);
        // o split que panico, exatamente como em desenhar:
        let chs: Vec<char> = linhas[cur_disp].chars().collect();
        let _antes: String = chs[..cur_col].iter().collect();
        let _depois: String = chs[cur_col..].iter().collect();
        // e o cursor esta mesmo no fim da linha desenhada
        assert_eq!(cur_col, chs.len());
    }

    #[test]
    fn acento_no_meio_da_linha_quebrada_fica_a_ver() {
        // acentos em texto longo que quebra: o mapeamento tem de
        // ser contiguo (o cursor em qualquer byte fronteira cai
        // numa coluna valida da linha desenhada)
        let mut t = Tui::novo();
        let longa = "está a correr o diagnóstico do kernel português?";
        t.input = vec![longa.to_string()];
        t.cur_line = 0;
        for fronteira in longa.char_indices().map(|(i, _)| i) {
            t.cur_col = fronteira;
            let (linhas, cur_disp, cur_col, _) = caixa_input(&t, 12, 4);
            let chs: Vec<char> = linhas[cur_disp].chars().collect();
            let _antes: String = chs[..cur_col].iter().collect();
            let _depois: String = chs[cur_col..].iter().collect();
        }
    }

    #[test]
    fn sanear_repara_coluna_alem_do_fim() {
        let mut t = Tui::novo();
        t.input = vec!["ab".to_string()];
        t.cur_line = 0;
        t.cur_col = 99;
        t.sanear();
        assert_eq!(t.cur_col, "ab".len());
        // e a caixa continua a funcionar sem panico
        let (linhas, cur_disp, cur_col, _) = caixa_input(&t, 30, 4);
        assert!(cur_col <= linhas[cur_disp].len());
    }

    #[test]
    fn sanear_repara_linha_alem_do_fim() {
        let mut t = Tui::novo();
        t.input = vec!["a".to_string(), "b".to_string()];
        t.cur_line = 5;
        t.cur_col = 0;
        t.sanear();
        assert_eq!(t.cur_line, 1);
    }

    #[test]
    fn cr_de_paste_nao_entra_na_entrada() {
        let mut t = Tui::novo();
        t.tecla(KeyEvent::new(KeyCode::Char('\r'), KeyModifiers::NONE));
        assert_eq!(t.input, vec![String::new()]);
        assert_eq!(t.cur_col, 0);
    }

    #[test]
    fn quebra_de_linha_como_char_vira_linha_logica() {
        let mut t = Tui::novo();
        t.input = vec!["a".to_string()];
        t.cur_col = 1;
        t.tecla(KeyEvent::new(KeyCode::Char('\n'), KeyModifiers::NONE));
        assert_eq!(t.input.len(), 2);
        assert_eq!(t.cur_line, 1);
        assert!(t.msgs.is_empty());
    }

    // ===== build 5.3.2: o 2o panic (offset a todas as linhas), o
    // espaco entre mensagens, o scroll as pontas =====

    #[test]
    fn cursor_na_linha_2_nao_toca_a_linha_1_mais_curta() {
        // O caso exato do screenshot do user: 2 linhas na entrada,
        // a 1a mais curta que o offset do cursor na 2a. O mapping
        // aplicava o offset a TODAS as linhas (o slice fora da
        // guarda) e panico com "byte index 59 is out of bounds of
        // 'a que ele armazena'". Sem panico e o split do desenho
        // funciona:
        let mut t = Tui::novo();
        t.input = vec![
            "a que ele armazena".to_string(),
            "os dados em forma de grafos onde os nos representam as entidades".to_string(),
        ];
        t.cur_line = 1;
        t.cur_col = 59; // valido na linha 2, alem da linha 1
        let (linhas, cur_disp, cur_col, _) = caixa_input(&t, 30, 4);
        let chs: Vec<char> = linhas[cur_disp].chars().collect();
        let _antes: String = chs[..cur_col].iter().collect();
        let _depois: String = chs[cur_col..].iter().collect();
        // o cursor fica dentro da linha desenhada
        assert!(cur_col <= chs.len());
    }

    #[test]
    fn ha_linha_em_branca_entre_mensagens() {
        // o user mediu no ecran: sem espaco, a resposta colava com
        // a pergunta seguinte e nao se via onde uma acabava
        let duas = vec![
            Msg { tomo: Tone::User, texto: "ola".into() },
            Msg { tomo: Tone::Body, texto: "tudo bem".into() },
        ];
        let l = linhas_mensagens(&duas);
        assert_eq!(l.len(), 3, "tu + espaco + nous: {l:?}");
        assert!(l[1].spans.is_empty(), "a linha do meio e branca");
        let uma = vec![Msg { tomo: Tone::User, texto: "ola".into() }];
        assert_eq!(linhas_mensagens(&uma).len(), 1);
        assert!(linhas_mensagens(&[]).is_empty());
    }

    // ===== build 5.3.3: foco (design do user) =====

    #[test]
    fn tab_altera_o_foco() {
        let mut t = Tui::novo();
        assert!(!t.foco);
        t.tecla(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert!(t.foco);
        t.tecla(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert!(!t.foco);
    }

    #[test]
    fn no_foco_resposta_as_setas_sao_scroll_linha_a_linha() {
        let mut t = Tui::novo();
        t.foco = true;
        t.tecla(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(t.tras, 1);
        t.tecla(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(t.tras, 0);
        // no fim nao vai para negativo
        t.tecla(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(t.tras, 0);
    }

    #[test]
    fn no_foco_resposta_pgup_pagina_e_home_end_vao_as_pontas() {
        let mut t = Tui::novo();
        t.foco = true;
        t.vis = 20; // a pagina e metade da area, minimo 5
        t.tecla(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
        assert_eq!(t.tras, 10, "pgup = meia pagina");
        t.tecla(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
        assert!(t.tras > 1000, "home vai ao inicio de uma vez (clamp no desenho)");
        t.tecla(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
        assert_eq!(t.tras, 0, "end volta ao fim");
    }

    #[test]
    fn no_foco_resposta_escrever_nao_toca_o_prompt() {
        let mut t = Tui::novo();
        t.foco = true;
        t.tecla(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        t.tecla(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!(t.input, vec![String::new()]);
        assert!(t.msgs.is_empty());
        // esc volta ao prompt
        t.tecla(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!t.foco);
    }

    #[test]
    fn no_foco_prompt_editar_e_historico_continuam() {
        let mut t = Tui::novo();
        t.input = vec!["ola".to_string()];
        t.cur_col = 3;
        t.tecla(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert_eq!(t.input[0], "olax");
        // up = historico (o scroll ja nao compete)
        t.history = vec!["pergunta anterior".to_string()];
        t.tecla(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(t.input, vec!["pergunta anterior".to_string()]);
    }

    #[test]
    fn a_barra_de_scroll_so_existe_com_overflow() {
        assert!(scrollbar(10, 20, 0).is_none(), "sem overflow, sem barra");
        assert_eq!(scrollbar(20, 20, 0), None);
        // 100 linhas, 20 visiveis: polegar de 4 (20*20/100)
        let (thumb, top) = scrollbar(100, 20, 0).unwrap();
        assert_eq!((thumb, top), (4, 0));
        // no meio e no fim o polegar acompanha sem passar do fim
        let (_, meio) = scrollbar(100, 20, 40).unwrap();
        let (thumb, fim_top) = scrollbar(100, 20, 80).unwrap();
        assert!(meio > 0 && meio < 16);
        assert_eq!(fim_top + thumb, 20, "no fim, o polegar encosta ao fundo");
    }

    // build 5.5: o clique posiciona o cursor (feedback medido do
    // user: so as setas era pouco pratico)

    #[test]
    fn o_clique_no_meio_da_linha_posiciona_o_cursor() {
        let mut t = Tui::novo();
        t.input = vec!["ola mundo".to_string()];
        t.cur_col = 8; // no fim
        let (_, _, _, mapeo) = caixa_input(&t, 40, 4);
        // clicar depois do 2o char desenhado ("ol|a mundo")
        t.clique(0, 2, &mapeo);
        assert_eq!(t.cur_line, 0);
        assert_eq!(t.cur_col, "ol".len());
        // o que se escreve a seguir cai no ponto clicado
        t.tecla(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::NONE));
        assert_eq!(t.input[0], "olXa mundo");
    }

    #[test]
    fn o_clique_na_linha_quebrada_vai_a_linha_logica() {
        // a linha logica longa e quebrada em desenhadas: o clique
        // na 2a desenhada posiciona o cursor na logica, depois do
        // conteudo visivel das duas
        let mut t = Tui::novo();
        let longa = "uma pergunta muito longa que ocupa varias linhas do ecran certo";
        t.input = vec![longa.to_string()];
        let (linhas, _, _, mapeo) = caixa_input(&t, 20, 4);
        assert!(linhas.len() > 1, "tem de quebrar: {linhas:?}");
        t.clique(1, linhas[1].len(), &mapeo);
        assert_eq!(t.cur_line, 0, "a linha quebrada e a mesma logica");
        // escrever no ponto: cai no fim do 2o pedaco visivel
        // (antes do espaco de quebra, que existe na linha logica)
        t.tecla(KeyEvent::new(KeyCode::Char('X'), KeyModifiers::NONE));
        assert_eq!(
            t.input[0],
            "uma pergunta muito longa queX ocupa varias linhas do ecran certo"
        );
    }

    #[test]
    fn o_clique_fora_da_janela_nao_toca_o_cursor() {
        let mut t = Tui::novo();
        t.input = vec!["ola".to_string()];
        t.cur_col = 3;
        let (_, _, _, mapeo) = caixa_input(&t, 40, 4);
        t.clique(5, 0, &mapeo); // a row 5 nao existe na caixa
        assert_eq!(t.cur_line, 0);
        assert_eq!(t.cur_col, 3);
    }

    #[test]
    fn o_clique_volta_o_foco_para_o_prompt() {
        // o user esta a ler a resposta (foco resposta) e clica na
        // entrada: volta ao prompt com o cursor no ponto
        let mut t = Tui::novo();
        t.foco = true;
        t.input = vec!["ola mundo".to_string()];
        t.cur_col = 8;
        let (_, _, _, mapeo) = caixa_input(&t, 40, 4);
        t.clique(0, 3, &mapeo);
        assert!(!t.foco);
        assert_eq!(t.cur_col, "ola".len());
    }

    // 5.11 (S4/S10): o Pedido do cerebro — stream + linhas meta +
    // Fim (o "sair" fecha a TUI)

    #[test]
    fn a_linha_meta_no_stream_encerra_a_mensagem_em_stream() {
        let mut t = Tui::novo();
        // 1a ronda em stream
        t.pedido(Request::Delta("vou ler o".into()));
        t.pedido(Request::Delta(" ficheiro".into()));
        assert!(t.in_stream);
        assert_eq!(t.msgs.last().unwrap().texto, "vou ler o ficheiro");
        // a tool corre: linha meta (antes do fix, os deltas da 2a
        // ronda appendavam AQUI)
        t.pedido(Request::Line(Tone::Meta, "[ferramenta: ficheiro_ler a.txt]".into()));
        assert!(!t.in_stream, "a linha meta encerra o stream");
        // 2a ronda: nova mensagem, sem tocar na meta
        t.pedido(Request::Delta("mudei a linha".into()));
        assert!(t.in_stream);
        // o texto final substitui so a ultima
        t.pedido(Request::DeltaEnd("Feito: a linha mudou".into()));
        assert!(!t.in_stream);
        assert_eq!(t.msgs.len(), 3);
        assert_eq!(t.msgs[0].texto, "vou ler o ficheiro");
        assert!(matches!(t.msgs[1].tomo, Tone::Meta));
        assert_eq!(t.msgs[2].texto, "Feito: a linha mudou");
    }

    #[test]
    fn o_delta_fim_sem_stream_em_curso_cria_mensagem() {
        let mut t = Tui::novo();
        t.pedido(Request::DeltaEnd("resposta direta".into()));
        assert_eq!(t.msgs.len(), 1);
        assert_eq!(t.msgs[0].texto, "resposta direta");
        assert!(!t.in_stream);
    }

    #[test]
    fn o_fim_da_conversa_fecha_a_tui() {
        let mut t = Tui::novo();
        t.pedido(Request::End);
        assert!(t.fim, "o Fim do fio da conversa fecha a TUI (S10)");
    }

    // 5.12 (P1.2): o plano da conversa (o bloco fixo)

    #[test]
    fn o_bloco_do_plano_e_substituido_por_inteiro() {
        let mut t = Tui::novo();
        assert!(t.todo.is_empty());
        assert!(linhas_todo(&t.todo).is_empty());
        t.pedido(Request::Todo(vec![
            ("ler o ficheiro".into(), "em_curso".into()),
            ("editar".into(), "pendente".into()),
        ]));
        assert_eq!(t.todo.len(), 2);
        // cabecalho + as 2 tarefas
        assert_eq!(linhas_todo(&t.todo).len(), 3);
        // a 2a chamada SUBSTITUI (a tool envia a lista completa)
        t.pedido(Request::Todo(vec![("editar".into(), "concluido".into())]));
        assert_eq!(t.todo.len(), 1);
        // lista vazia = o bloco desaparece
        t.pedido(Request::Todo(vec![]));
        assert!(t.todo.is_empty());
        assert!(linhas_todo(&t.todo).is_empty());
    }

    #[test]
    fn o_bloco_do_plano_capita_a_sete_tarefas() {
        let ts: Vec<(String, String)> = (0..10)
            .map(|i| (format!("tarefa {i}"), "pendente".to_string()))
            .collect();
        // cabecalho + 7 + o marcador "(+3 mais)"
        assert_eq!(linhas_todo(&ts).len(), 9);
    }

    // ---------- 5.13 (T3): a selecao por Shift+setas ----------

    #[test]
    fn sel_mover_comeca_nas_primeiras_linhas_visiveis() {
        // total 100, vis 20, janela a meio (ini=50, tras=30)
        let (sel, tras) = sel_mover(None, 50, 20, 100, 30, 1, 1);
        assert_eq!(sel, Some([50, 0, 51, 0]), "ancora na 1a visivel");
        assert_eq!(tras, 30, "ainda nao ha motivo para scroll");
        // para cima sem selecao = nada
        let (sel, tras) = sel_mover(None, 50, 20, 100, 30, -1, 1);
        assert_eq!(sel, None);
        assert_eq!(tras, 30);
    }

    #[test]
    fn sel_mover_segue_o_scroll_ate_ao_fim_da_conversa() {
        // o MEDIDO do user: a selecao nao parava no fim da pagina
        let mut sel = Some([50, 0, 69, 0]); // a ponta na ultima visivel
        let mut tras = 30usize; // ini=50, vis=20, total=100
        for _ in 0..35 {
            (sel, tras) = sel_mover(sel, 100 - 20 - tras, 20, 100, tras, 1, 1);
        }
        assert_eq!(sel, Some([50, 0, 99, 0]), "a ponta chega ao fim");
        assert_eq!(tras, 0, "o fim da conversa e a pagina do fim");
    }

    #[test]
    fn sel_mover_subir_nao_passa_da_ancora_e_o_scroll_segue() {
        // a ponta ja esta na ancora: nao anda
        let (sel, _) = sel_mover(Some([10, 0, 10, 0]), 0, 20, 100, 0, -1, 5);
        assert_eq!(sel, Some([10, 0, 10, 0]));
        // para cima: a ponta anda dentro da janela (ini=30, vis=20)
        let (sel, tras) = sel_mover(Some([20, 0, 41, 0]), 30, 20, 100, 0, -1, 10);
        assert_eq!(sel, Some([20, 0, 31, 0]), "41-10; continua visivel");
        assert_eq!(tras, 0);
        // mais: a ponta fica acima da janela e o scroll a acompanha
        let (sel, tras) = sel_mover(Some([20, 0, 31, 0]), 30, 20, 100, 0, -1, 5);
        assert_eq!(sel, Some([20, 0, 26, 0]));
        assert_eq!(tras, 54, "inicio' = 26 (100-20-54)");
    }

    // ---------- 5.13 (T4): o painel de estado ----------

    #[test]
    fn rect_principal_esconde_o_painel_em_ecras_estreitos() {
        let (r, p) = rect_principal(120, 40, true);
        assert!(p, "ecra largo: painel a caber");
        assert_eq!(r.width, 90);
        let (r, p) = rect_principal(40, 40, true);
        assert!(!p, "ecra estreito: o chat tem prioridade");
        assert_eq!(r.width, 40);
        let (r, p) = rect_principal(120, 40, false);
        assert!(!p, "desligado com F3: sem painel");
        assert_eq!(r.width, 120);
    }

    #[test]
    fn linhas_info_dados_montas_as_seccoes_e_e_fail_soft() {
        let stats = serde_json::json!({
            "modelos": {
                "preferred": "gpt-4o-mini",
                "metricas": {
                    "gpt-4o-mini": {"n": 157, "falhas": 11, "media_ms_sucesso": 11953}
                }
            },
            "breaker": {"abertos": []},
            "embed": {"modelo": "bge-m3-cpu", "disponivel": true},
            "claims_total": 12758,
            "pending_raw": 139,
            "a_dormir": false,
            "asks": 56
        });
        let tools = serde_json::json!({
            "mcp": [
                {"nome": "acme", "ferramentas": 63, "ativo": true},
                {"nome": "caido", "ferramentas": 0, "ativo": false}
            ]
        });
        let l = linhas_info_dados(&stats, &tools, "projeto-a", "C:\\x");
        let s = l.join("\n");
        assert!(s.contains("cerebro: gpt-4o-mini"), "{s}");
        // o MEDIDO do user: a linha das metricas quebrava na
        // largura de 30 — agora e sub-linha (<= 28 chars)
        assert!(s.contains("  157 chamadas, 11 falhas"), "{s}");
        assert!(s.contains("  media 11953ms"), "{s}");
        assert!(s.contains("breaker: fechado"), "{s}");
        assert!(s.contains("sono: activo"), "{s}");
        assert!(s.contains("  139 pendentes"), "{s}");
        assert!(s.contains("acme: ok (63 tools)"), "{s}");
        assert!(s.contains("caido: fora (0 tools)"), "{s}");
        assert!(s.contains("projeto: projeto-a"), "{s}");
        // o cwd e o ultimo componente (o caminho nunca cabe em 30)
        assert!(s.contains("cwd: x"), "{s}");
        // NENHUMA linha passa dos 28 chars (a largura util do
        // painel) — o que causou o desenho feio medido
        assert!(
            l.iter()
                .all(|x| x.chars().count() <= 28),
            "uma linha passa de 28: {s}"
        );
        // projeto vazio nao deixa o valor em branco
        let l2 = linhas_info_dados(&stats, &tools, "", "C:\\x");
        let s2 = l2.join("\n");
        assert!(s2.contains("projeto: (sem marcador)"), "{s2}");
        // fail-soft: o JSON vazio nao panica (daemon fora de spec)
        let l = linhas_info_dados(&serde_json::json!({}), &serde_json::json!({}), "p", "c");
        let s = l.join("\n");
        assert!(s.contains("mcp: (sem dados)"), "{s}");
        assert!(s.contains("projeto: p"), "{s}");
    }

    #[test]
    fn fim_caminho_devolve_o_ultimo_componente() {
        assert_eq!(fim_caminho(r"C:\Users\voce\source\AI - Studies"), "AI - Studies");
        assert_eq!(fim_caminho(r"C:\x"), "x");
        assert_eq!(fim_caminho("/a/b/c"), "c");
        // raiz e vazio: como esta
        assert_eq!(fim_caminho(r"C:\"), "C:");
        assert_eq!(fim_caminho(""), "");
        // separadores finais nao contam como componente
        assert_eq!(fim_caminho(r"C:\a\b\"), "b");
    }

    #[test]
    fn linhas_painel_estilo_do_opencode_rotulo_dim_e_valor_a_cor() {
        let l = linhas_painel(&[
            "breaker: fechado".to_string(),
            "  157 chamadas, 11 falhas".to_string(),
            "embed: bge-m3-cpu fora".to_string(),
            "breaker: 1 ABERTO(S)".to_string(),
            "sono: a dormir".to_string(),
            String::new(),
        ]);
        // rotulo atenuado + valor a verde (fechado = bem)
        assert!(
            l[0].spans[0].style.add_modifier.contains(Modifier::DIM),
            "o rotulo e DIM"
        );
        assert_eq!(l[0].spans[1].style.fg, Some(Color::Green));
        // sub-linha: atenuada por inteiro
        assert!(l[1].spans[0].style.add_modifier.contains(Modifier::DIM));
        // fora = vermelho; ABERTO e a dormir = amarelo
        assert_eq!(l[2].spans[1].style.fg, Some(Color::Red));
        assert_eq!(l[3].spans[1].style.fg, Some(Color::Yellow));
        assert_eq!(l[4].spans[1].style.fg, Some(Color::Yellow));
        // linha vazia = vazio
        assert!(l[5].spans.is_empty());
    }

    // ---------- 5.13 (fix): o Enter vazio nao recusa ----------

    #[test]
    fn enter_vazio_com_pergunta_pendente_nao_responde() {
        // o MEDIDO: o user nao viu o prompt no rodape; o Enter
        // por hábito (caixa vazia) mandava "" que o client
        // normaliza para "n" — recusa em 2s sem o user decidir
        let mut t = Tui::novo();
        let (tx, rx) = mpsc::channel::<String>();
        t.question = Some(("[shell] `x`? (s / n)".to_string(), tx));
        // Enter com a caixa vazia: a pergunta fica pendente
        t.enviar();
        assert!(t.question.is_some(), "o Enter vazio nao responde");
        assert!(rx.try_recv().is_err(), "nada foi enviado ao daemon");
        // um texto explicito responde
        t.input = vec!["s".to_string()];
        t.enviar();
        assert!(t.question.is_none(), "a pergunta foi respondida");
        assert_eq!(rx.try_recv().ok().as_deref(), Some("s"));
    }

    // ---------- 5.13 (fix): o paste da imagem ----------

    #[test]
    fn interpretar_colado_bitmap_guardado_no_destino() {
        let dir = std::env::temp_dir().join("nous-teste-interpretar");
        let _ = std::fs::create_dir_all(&dir);
        let destino = dir.join("clip-x.png");
        std::fs::write(&destino, b"x").unwrap();
        assert_eq!(
            interpretar_colado("IMG", &destino),
            Colado::Imagem(destino.to_string_lossy().into_owned())
        );
        // "IMG" sem o ficheiro = o script falhou = Nada
        assert_eq!(
            interpretar_colado("IMG", &dir.join("inexistente.png")),
            Colado::Nada
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn interpretar_colado_ficheiro_copiado_mantem_a_extensao() {
        // o MEDIDO do user: copiar um .jpg no Explorer e colar —
        // nao ha bitmap no clipboard, ha um ficheiro (CF_HDROP)
        let dir = std::env::temp_dir().join("nous-teste-interpretar-arq");
        let _ = std::fs::create_dir_all(&dir);
        let arq = dir.join("clip-x.jpg");
        std::fs::write(&arq, b"x").unwrap();
        let s = format!("ARQ {}", arq.to_string_lossy());
        assert_eq!(
            interpretar_colado(&s, &dir.join("clip-x.png")),
            Colado::Imagem(arq.to_string_lossy().into_owned()),
            "o caminho real (a extensao .jpg) e que conta p/ o mime"
        );
        // sem o ficheiro = Nada (nunca um caminho fantasma)
        assert_eq!(
            interpretar_colado("ARQ C:\\nao\\existe.jpg", &dir.join("clip-x.png")),
            Colado::Nada
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn interpretar_colado_texto_e_nada() {
        assert_eq!(interpretar_colado("TXT", std::path::Path::new("x")), Colado::Text);
        assert_eq!(
            interpretar_colado("NADA", std::path::Path::new("x")),
            Colado::Nada
        );
        assert_eq!(
            interpretar_colado("", std::path::Path::new("x")),
            Colado::Nada,
            "script que nao devolve nada = Nada"
        );
    }
}
