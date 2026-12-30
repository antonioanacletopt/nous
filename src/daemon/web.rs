//! The web faces of the house: the chat page (the online TUI), the
//! login page and the canvas pages. Moved out of daemon.rs unchanged.
use super::*;

/// the Mermaid library the chat renders diagrams with (vendored:
/// vendor/web/README.md), served at /static/mermaid.js
pub(super) const MERMAID_VERSION: &str = "11.17.2";
pub(super) const MERMAID_JS: &[u8] = include_bytes!("../../vendor/web/mermaid.min.js");

/// trail B: HTML of the canvas — the on-demand visual surface of the
/// agent (smile + greeting with the user's name). Pure (testable):
/// the daemon only writes the file and opens the browser.
/// 5.9: the smile of the default surface (the greeting; the /v1/
/// canvas and the startup greeting keep it byte for byte)
pub(super) const SMILEY_SVG: &str = "<svg width=\"160\" height=\"160\" viewBox=\"0 0 100 100\" role=\"img\" \
aria-label=\"sorriso\">\
<circle cx=\"50\" cy=\"50\" r=\"46\" fill=\"#ffd166\"/>\
<circle cx=\"35\" cy=\"42\" r=\"5\" fill=\"#101418\"/>\
<circle cx=\"65\" cy=\"42\" r=\"5\" fill=\"#101418\"/>\
<path d=\"M30 62 Q50 78 70 62\" stroke=\"#101418\" stroke-width=\"5\" \
fill=\"none\" stroke-linecap=\"round\"/>\
</svg>";

/// 5.9: the common page of the canvas (dark background, greeting with the
/// user's name, the content = the svg). The smile is the default
/// content; the canvas_draw tool uses the SAME page with the
/// model's drawing (sanitize_svg before)
pub fn canvas_page(name: &str, msg: &str, svg: &str) -> String {
    format!(
        "<!doctype html><html lang=\"pt\"><head><meta charset=\"utf-8\">\
<title>Nous</title><style>\
body{{font-family:system-ui,sans-serif;display:flex;flex-direction:\
column;align-items:center;justify-content:center;height:100vh;\
margin:0;background:#101418;color:#e8eef4;}}\
h1{{font-weight:500;}} p{{max-width:42ch;text-align:center;}}\
</style></head><body>\
{}\
<h1>Ola, {}!</h1>\
<p>{}</p>\
</body></html>",
        svg,
        html_escape(name),
        html_escape(msg),
    )
}

/// trail B: the default canvas (smile + greeting) — /v1/
/// canvas is the greeting
pub fn canvas_html(name: &str, msg: &str) -> String {
    canvas_page(name, msg, SMILEY_SVG)
}

/// 5.17.4: the WEB CHAT — the house's door for the tablet (the user
/// wants to talk to Nous from the phone/tablet like the CLI: "the
/// root is completely useless"). The same rules as the canvas:
/// ONE FILE, no external resource, inline everything (the tunnel
/// serves it byte for byte; the page must work with nothing else).
/// Dark, mobile-first (the device is a phone).
/// 5.18d: the ONLINE TUI — the page speaks the config's language
/// (the base is English; the strings come from the lang's TABLE,
/// the same one of the TUI), and it gains:
/// - the logo: the spiral (the thought unrolling; the same mark is
///   the favicon, as a data URI)
/// - the SIDEBAR: the TUI's panel, as lines — the SAME render
///   (tui::info_lines_from_data) arriving from /v1/painel every 10s,
///   DRAWN WITH THE TUI'S COLORS (5.19e): the label dim, the value
///   in the state's color (the payload's linhas_stil, the shared
///   decision tui::panel_row). Hidden by default on narrow screens;
///   the header's button toggles it
/// - /novo: restarts the GLOBAL session in the daemon (POST
///   /v1/sessao/nova {cwd:"__global__"}) and clears the browser's
///   history (the localStorage) and the canvas (5.19d: the old
///   report is the old conversation)
/// - the COMMANDS (5.19d, the TUI's door in the browser): a line
///   starting with "/" is a command, not a question — /ajuda (the
///   menu), /novo, /cancelar, /mcp (the states), /mcp on|off
///   <name> (the runtime switch), /sessoes (the list), /sessao
///   <n> (reopen a conversation, the browser restores it). The
///   words are typed (EN and PT aliases); the help is the page's
///   language
/// - the CANVAS: when the ask's reply carries an artifact (the
///   report's pointer {tipo:"relatorio", mes}), the report is
///   fetched from the daemon's own route (/v1/financas/relatorio?mes=)
///   and its <body> is put IN THE DOM (the canvas's div). 5.52:
///   the user's decision — the page is HTML inside the chat, not an
///   iframe (HTML-in-HTML: a second document, the 440px squeeze,
///   the scroll and the performance). It is the ONLY content that
///   is not textContent: a code-generated artifact, never the
///   model's text (the mes is sanitized before the fetch)
///   What the page does (all code, no model in the loop):
/// - the chat: POST /v1/ask-stream {pergunta, ctx:"web", snap:true,
///   rid} — the TUI's door (the JSON lines). The events (the tools,
///   the shell's authorization, the diff's review, the tool's
///   approval) are shown as they arrive; the "f" event carries the
///   final answer. The cookie (nous_token) rides with the fetch
///   automatically (same origin)
/// - the STOP (5.19b): the send button becomes "stop" while the ask
///   runs (the Esc too): POST /v1/cancel {rid} + the client leaves
///   (the daemon sees the dead connection and aborts as well)
/// - one question at a time on the door (the button is the stop,
///   not a second ask)
/// - the history: localStorage, cap 60 messages (the oldest leave
///   first; the storage is per browser, per device)
/// - the status dot: GET /health every 10s (green = ok, red =
///   degraded or no reply)
/// - the alerts: GET /v1/tarefas every 10s — the pending alerts
///   (the ending-proc warnings, the tasks) are the tablet's door
///   to the house's announcements; "ok" marks them read (POST
///   {"lido": true})
/// - the door: /logout (the report's door is the canvas)
///   The data never goes through innerHTML (textContent only — the
///   answers are the model's and the page is the user's screen);
///   the clears (innerHTML="") are the exception, like before
///
/// 5.67: `nonce` is THIS response's CSP nonce — it goes in the page's
/// own `<script>` tag AND into the `CSPN` variable (the canvas re-
/// blesses the report's scripts with it when it injects them into the
/// DOM). The daemon sends the matching `script-src 'self' 'nonce-...'`
/// header (webauth::csp_header)
pub fn web_html(idioma: crate::lang::Idioma, nonce: &str) -> String {
    let l = |k: &str| crate::lang::t(idioma, k).to_string();
    WEB_TEMPLATE
        .replace("__LANG__", match idioma {
            crate::lang::Idioma::Pt => "pt",
            _ => "en",
        })
        .replace("__SAIR__", &l("wb_sair"))
        .replace("__NOVO__", &l("wb_novo"))
        .replace("__PAINEL__", &l("wb_painel"))
        .replace("__RASTO__", &l("wb_rasto"))
        .replace("__PH__", &l("wb_ph"))
        .replace("__ENV__", &l("wb_env"))
        .replace("__OK__", &l("wb_ok"))
        .replace("__PENSAR__", &l("wb_pensar"))
        .replace("__SEM_RESP__", &l("wb_sem_resp"))
        .replace("__ERRO_LIG__", &l("wb_erro_lig"))
        .replace("__ERRO_RESP__", &l("wb_erro_resp"))
        .replace("__SEM_LIG__", &l("wb_sem_lig"))
        .replace("__IMG__", &l("wb_img"))
        .replace("__IMG_ERR__", &l("wb_img_err"))
        .replace("__FICHEIRO__", &l("wb_ficheiro"))
        .replace("__ESTADO__", &l("wb_estado"))
        .replace("__RELATORIO__", &l("wb_relatorio"))
        .replace("__NOVO_OK__", &l("wb_novo_ok"))
        .replace("__PARAR__", &l("wb_parar"))
        .replace("__FERR__", &l("wb_ferramenta"))
        .replace("__SUBAG__", &l("wb_subagente"))
        .replace("__MODELO__", &l("wb_modelo"))
        .replace("__MERMAID_V__", MERMAID_VERSION)
        .replace("__APROVAR__", &l("wb_aprovar"))
        .replace("__RECUSAR__", &l("wb_recusar"))
        .replace("__SIM__", &l("wb_sim"))
        .replace("__NAO__", &l("wb_nao"))
        .replace("__SEMPRE__", &l("wb_sempre"))
        .replace("__SHELL__", &l("wb_shell"))
        .replace("__REVISAO__", &l("wb_revisao"))
        .replace("__APROVACAO__", &l("wb_aprovacao"))
        .replace("__A_CORRER__", &l("wb_a_correr"))
        .replace("__PEND__", &l("wb_pend"))
        .replace("__PARADO__", &l("wb_parado"))
        .replace("__AJUDA__", &l("wb_ajuda"))
        .replace("__CMD_NOVO__", &l("wb_cmd_novo"))
        .replace("__CMD_CANCELAR__", &l("wb_cmd_cancelar"))
        .replace("__CMD_MCP__", &l("wb_cmd_mcp"))
        .replace("__CMD_SESSOES__", &l("wb_cmd_sessoes"))
        .replace("__CMD_RASTO__", &l("wb_cmd_rasto"))
        .replace("__SUBAGENTS_LISTA__", &l("wb_subagents_lista"))
        .replace("__TERMINAIS_LISTA__", &l("wb_terminais_lista"))
        .replace("__SESSOES_LISTA__", &l("wb_sessoes_lista"))
        .replace("__SESSAO_ATUAL__", &l("wb_sessao_atual"))
        .replace("__SESSAO_REABERTA__", &l("wb_sessao_reaberta"))
        .replace("__CMD_ERRO__", &l("wb_cmd_erro"))
        .replace("__MCP_PAUSADO__", &l("wb_mcp_pausado"))
        .replace("__MCP_FORA__", &l("wb_mcp_fora"))
        .replace("__FILA__", &l("wb_fila"))
        .replace("__ENVIADA_FILA__", &l("wb_enviada_fila"))
        .replace("__VAULT_TITULO__", &l("wb_vault_titulo"))
        .replace("__VAULT_PP__", &l("wb_vault_pp"))
        .replace("__VAULT_BTN__", &l("wb_vault_btn"))
        .replace("__VAULT_OK__", &l("wb_vault_ok"))
        .replace("__VAULT_ERRO__", &l("wb_vault_erro"))
        .replace("__VAULT_30__", &l("wb_vault_30"))
        .replace("__NONCE__", nonce)
}

// ----- 5.70: the rasto's page (the agent's action trail) -----

/// a per-request element id (two canvases with the same page in the
/// same DOM must not collide: the canvas re-runs the page's script
/// on injection, and getElementById would find the first one)
static RASTO_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn rasto_token() -> String {
    let n = RASTO_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("r{}{}", std::process::id(), n)
}

/// 5.70: the rasto's page (the action trail). A FIXED page of the
/// house (in the binary, never the model's text) — standalone (the
/// browser's /v1/rasto, the cookie rides) and as a canvas (the chat
/// re-blesses its script with the main page's nonce). The data
/// (the targets, the outputs) is the daemon's /v1/rasto.json —
/// every field goes through esc() (the shell's output is not
/// trusted HTML)
pub fn rasto_page(idioma: crate::lang::Idioma, nonce: &str) -> String {
    let l = |k: &str| crate::lang::t(idioma, k).to_string();
    RASTO_TEMPLATE
        .replace("__LANG__", match idioma {
            crate::lang::Idioma::Pt => "pt",
            _ => "en",
        })
        .replace("__TOK__", &rasto_token())
        .replace("__TITULO__", &l("rasto_web_titulo"))
        .replace("__VAZIO__", &l("rasto_web_vazio"))
        .replace("__ATUAL__", &l("rasto_web_atualizado"))
        .replace("__ALVO__", &l("rasto_web_alvo"))
        .replace("__SAIDA__", &l("rasto_web_saida"))
        .replace("__DIFF__", &l("rasto_web_diff"))
        .replace("__NONCE__", nonce)
}

/// 5.70: the rasto's page, template (EN/PT via the __KEY__ holes).
/// The __*__ tokens are the only double underscores in the template
const RASTO_TEMPLATE: &str = r##"<!doctype html>
<html lang="__LANG__"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Nous — __TITULO__</title>
<style>
:root{color-scheme:dark}
*{box-sizing:border-box}
body{margin:0;background:#101418;color:#e8eef4;font-family:system-ui,sans-serif}
#rasto-p{padding:1rem;font:13px/1.5 ui-monospace,Consolas,monospace;max-width:900px}
#rasto-p h1{font-size:1rem;font-weight:600;margin:0 0 .4rem}
#rasto-p .at{color:#6e7681;font-size:11px;margin:0 0 10px}
#rasto-p .vz{color:#79b8ff}
#rasto-p .e{border:1px solid #232b33;border-radius:8px;padding:.45rem .7rem;margin:0 0 .6rem;background:rgba(33,38,45,.6)}
#rasto-p .e.er{border-color:#da3633}
#rasto-p .e.rp{opacity:.75}
#rasto-p .h{margin-bottom:.15rem}
#rasto-p .h b{color:#79b8ff}
#rasto-p .h .st{color:#3fb950;font-size:11px}
#rasto-p .e.er .h .st{color:#f85149}
#rasto-p .h i{color:#6e7681;font-style:normal;font-size:11px}
#rasto-p .h u{color:#6e7681;text-decoration:none;font-size:11px}
#rasto-p .a{font-size:12px}
#rasto-p .a code{white-space:pre-wrap;word-break:break-all}
#rasto-p pre{margin:.3rem 0 0;padding:.4rem .55rem;background:#0d1117;border-radius:6px;overflow-x:auto;white-space:pre-wrap;word-break:break-all;font-size:12px}
#rasto-p pre.d .g{color:#3fb950}
#rasto-p pre.d .r{color:#f85149}
#rasto-p details{margin-top:.25rem}
#rasto-p details summary{cursor:pointer;color:#6e7681;font-size:11px}
</style></head><body>
<div id="rasto-p" data-r="__TOK__">
<h1>Nous — __TITULO__</h1>
<p class="vz">__VAZIO__</p>
</div>
<script nonce="__NONCE__">
(function(){
var root=document.querySelector('[data-r="__TOK__"]');
if(!root){return}
var L={vazio:"__VAZIO__",alvo:"__ALVO__",saida:"__SAIDA__",atual:"__ATUAL__"};
function esc(s){var d=document.createElement("div");d.textContent=String(s);return d.innerHTML}
function hms(ts){var d=new Date(ts*1000);function p(n){return(n<10?"0":"")+n}
return p(d.getHours())+":"+p(d.getMinutes())+":"+p(d.getSeconds())}
function render(){
fetch("/v1/rasto.json?limit=100").then(function(r){return r.json()}).then(function(d){
var list=(d.rasto||[]).slice().reverse(); // chronological
var html="<h1>Nous — "+L.titulo+"</h1>";
html+="<p class='at'>"+L.atual.replace("{}",new Date().toLocaleTimeString())+"</p>";
if(!list.length){root.innerHTML=html+"<p class='vz'>"+L.vazio+"</p>";return}
list.forEach(function(e){
var cls=e.estado==="erro"?"er":(e.estado==="repetida"||e.estado==="recusada"?"rp":"ok");
html+="<div class='e "+cls+"'>";
html+="<div class='h'>"+hms(e.ts)+" <b>"+esc(e.ferramenta)+"</b> <span class='st'>"+esc(e.estado)+"</span> <i>"+(e.dur_ms||0)+"ms</i> <u>"+esc(e.rid)+"</u></div>";
if(e.alvo){html+="<div class='a'>"+L.alvo+": <code>"+esc(e.alvo)+"</code></div>"}
if(e.diff){html+="<pre class='d'>"+esc(e.diff)+"</pre>"}
if(e.saida){html+="<details><summary>"+L.saida+"</summary><pre>"+esc(e.saida)+"</pre></details>"}
html+="</div>"});
root.innerHTML=html;
root.querySelectorAll("pre.d").forEach(function(p){
p.innerHTML=p.textContent.split("\n").map(function(l){
if(l.charAt(0)==="+"){return "<span class='g'>"+esc(l)+"</span>"}
if(l.charAt(0)==="-"){return "<span class='r'>"+esc(l)+"</span>"}
return esc(l)}).join("\n")})}).catch(function(){}}
// the page does not know its own title's key (the holes are the
// labels): the h1 comes from the server, the refresh keeps the
// list (the title is static per language)
var t0=document.querySelector("#rasto-p h1");
if(t0){L.titulo=t0.textContent.replace(/^Nous — /,"")}
render();
setInterval(render,4000);
})();
</script>
</body></html>
"##;

/// 5.18d: the WEB's page, template (EN/PT via the __KEY__ holes —
/// web_html fills them with the config's language). The __*__
/// tokens are the only double underscores in the template.
/// r##" because the template carries "# (the logo's stroke)
const WEB_TEMPLATE: &str = r##"<!doctype html>
<html lang="__LANG__"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Nous</title>
<link rel="icon" href="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 64 64'%3E%3Cpath d='M32 32 m0 -3 a3 3 0 0 1 3 3 a6 6 0 0 1 -6 6 a10 10 0 0 1 -10 -10 a15 15 0 0 1 15 -15 a21 21 0 0 1 21 21 a28 28 0 0 1 -28 28' fill='none' stroke='%2379b8ff' stroke-width='5' stroke-linecap='round'/%3E%3Ccircle cx='32' cy='32' r='5' fill='%23e8eef4'/%3E%3C/svg%3E">
<style>
:root{color-scheme:dark}
*{box-sizing:border-box}
html,body{height:100%}
body{margin:0;background:#101418;color:#e8eef4;font-family:system-ui,sans-serif;
display:flex;flex-direction:column;height:100dvh}
header{display:flex;align-items:center;gap:.6rem;padding:.7rem 1rem;
border-bottom:1px solid #232b33;background:#141a20;flex:none}
.dot{width:.7rem;height:.7rem;border-radius:50%;background:#8b949e;flex:none}
.dot.ok{background:#3fb950}
.dot.bad{background:#f85149}
header svg{flex:none}
header h1{font-size:1rem;font-weight:600;margin:0}
nav{flex:1;display:flex;justify-content:flex-end;align-items:center;gap:.5rem}
nav button{background:#21262d;color:#e8eef4;border:1px solid #232b33;
border-radius:8px;padding:.35rem .8rem;font-size:.8rem;cursor:pointer}
nav a{color:#79b8ff;text-decoration:none;font-size:.85rem}
#row{flex:1;display:flex;min-height:0}
#side{flex:none;width:290px;border-right:1px solid #232b33;background:#0d1117;
overflow-y:auto;padding:.8rem}
#side[hidden]{display:none}
#side{font-size:.78rem;line-height:1.55}
#side .prow{white-space:pre-wrap}
#side .plb{color:#5c7285}
#side .pvl{color:#e8eef4}
#side .t-dim .pvl{color:#5c7285;padding-left:1rem}
#side .t-ok .pvl{color:#3fb950}
#side .t-bad .pvl{color:#f85149}
#side .t-warn .pvl{color:#d29922}
/* 6.7b: the vault-unlock field (top of the panel; shown only while the
   vault is locked — the user is far from the PC, no console) */
#vault{margin-bottom:.8rem;padding:.6rem .7rem;border:1px solid #d29922;
border-radius:8px;background:rgba(210,153,34,.08)}
#vault[hidden]{display:none}
#vault .vt{color:#d29922;font-weight:600;margin-bottom:.5rem}
#vault .vr{display:flex;gap:.4rem}
#vault input{flex:1;min-width:0;background:#0d1117;border:1px solid #30363d;
border-radius:6px;color:#e8eef4;padding:.35rem .5rem;font-size:.78rem}
#vault button{background:#238636;border:1px solid #2ea043;border-radius:6px;
color:#fff;padding:.35rem .6rem;font-size:.78rem;cursor:pointer;white-space:nowrap}
#vault button:hover{background:#2ea043}
#vault .vm{margin-top:.45rem;color:#5c7285;font-size:.72rem;min-height:1em}
#vault .vm.ok{color:#3fb950}
#vault .vm.bad{color:#f85149}
#col{flex:1;display:flex;flex-direction:column;min-width:0}
#alertas{flex:none}
.alert{display:flex;align-items:center;gap:.6rem;padding:.5rem 1rem;
background:#3a2d14;border-bottom:1px solid #57431f;font-size:.85rem}
.alert span{flex:1}
.alert button{background:#57431f;color:#e8eef4;border:0;border-radius:8px;
padding:.3rem .8rem;font-size:.8rem;cursor:pointer}
#msgs{flex:1;overflow-y:auto;padding:1rem;display:flex;
flex-direction:column;gap:.7rem;-webkit-overflow-scrolling:touch}
.msg{max-width:88%;padding:.55rem .8rem;border-radius:12px;white-space:pre-wrap;
word-wrap:break-word;font-size:.95rem;line-height:1.45}
.user{align-self:flex-end;background:rgba(31,111,235,.2);border:1px solid rgba(31,111,235,.4)}
.nous{align-self:flex-start;background:#1c232b;border:1px solid #232b33}
.md{white-space:normal;max-width:100%;width:100%}
.md>:first-child{margin-top:0}.md>:last-child{margin-bottom:0}
.md p{margin:.4rem 0}.md h1,.md h2,.md h3,.md h4{margin:.7rem 0 .35rem;line-height:1.25;color:#e8eef4}
.md h1{font-size:1.2rem}.md h2{font-size:1.08rem}.md h3,.md h4{font-size:.98rem}
.md strong{color:#ffd166;font-weight:600}.md em{color:#c9d6e3}
.md ul,.md ol{margin:.3rem 0;padding-left:1.3rem}.md li{margin:.15rem 0}
.md a{color:#58a6ff}.md hr{border:0;border-top:1px solid #30363d;margin:.6rem 0}
.md blockquote{margin:.4rem 0;padding:.2rem .7rem;border-left:3px solid #1f6feb;color:#a9b8c6}
.md code{background:#0d1117;border:1px solid #30363d;border-radius:5px;padding:0 .25rem;font-size:.85em}
.md pre{background:#0d1117;border:1px solid #30363d;border-radius:8px;padding:.55rem .7rem;
overflow-x:auto;white-space:pre;font-size:.8rem}
.md pre code{border:0;padding:0;background:none}
.md table{border-collapse:collapse;margin:.45rem 0;font-size:.85rem;width:100%;table-layout:auto}
.md th,.md td{border:1px solid #30363d;padding:.25rem .5rem;text-align:left}
.md th{background:#161b22;color:#8fa3b5}.md tr:nth-child(even) td{background:rgba(255,255,255,.02)}
.md pre.mermaid{background:#f6f8fa;color:#24292f;white-space:pre;text-align:center}
.md img.svg{max-width:100%;height:auto;background:#fff;border-radius:8px;display:block;margin:.4rem 0}
.err{align-self:flex-start;color:#f85149;font-size:.85rem}
.sys{align-self:center;color:#8fa3b5;font-size:.8rem}
/* the "thinking" indicator: something that MOVES while the brain
works (the user's "show me it is working, like opencode's thinking").
A small animated dot + the live status line (the tools as they run) */
@keyframes nspin{0%{opacity:.25;transform:translateY(0)}
45%{opacity:1;transform:translateY(-4px)}
100%{opacity:.25;transform:translateY(0)}}
.thinking{align-self:flex-start;display:flex;align-items:center;gap:.55rem;
background:#161d24;border:1px solid #232b33;border-radius:12px;
padding:.5rem .8rem;color:#8fa3b5;font-size:.85rem}
.thinking .d{display:inline-flex;gap:.18rem}
.thinking .d i{width:.4rem;height:.4rem;border-radius:50%;background:#58a6ff;
display:inline-block;animation:nspin 1.1s infinite ease-in-out}
.thinking .d i:nth-child(2){animation-delay:.18s}
.thinking .d i:nth-child(3){animation-delay:.36s}
.thinking .st{color:#c7d5e2}
.card{align-self:stretch;background:#161b22;border:1px solid #30363d;
border-radius:12px;padding:.7rem}
.card h4{margin:0 0 .4rem;font-size:.85rem;color:#8fa3b5}
.card .txt{font-size:.85rem;white-space:pre-wrap;margin:0 0 .5rem}
.card pre{white-space:pre-wrap;font-size:.75rem;background:#0d1117;
padding:.5rem;border-radius:8px;max-height:240px;overflow-y:auto;margin:0 0 .5rem}
.card .btns{display:flex;gap:.5rem;flex-wrap:wrap}
.card button{background:#21262d;color:#e8eef4;border:1px solid #30363d;
border-radius:8px;padding:.3rem .8rem;font-size:.8rem;cursor:pointer}
.msg.canvas{background:#101418;border:1px solid #232b33;border-radius:10px;
padding:.75rem;margin:.5rem 0;max-width:100%;width:100%}
/* 5.52: the page in the DOM (the <body> of the document the daemon
serves) — the page's <style> scopes its own classes (.card, .bar,
details.catrow, ...); the table's width:100% now uses the canvas's
full width (the iframe's 440px squeeze is gone). 5.53: the page's
<style> is SCOPED to the canvas before injection (the page's
body{...} and element rules no longer leak over the chat); the
canvas CONTAINS the page (no max-height, no overflow): the content
grows without limit and the #msgs's scroll shows it all — the next
message comes AFTER the page, never over it */
.msg.canvas{position:relative;max-height:none;overflow:visible}
.msg.canvas .cv-close{float:right;background:none;border:0;color:#8b949e;
font-size:1.1rem;cursor:pointer;padding:0 .25rem}
.msg.canvas .cv-close:hover{color:#e8eef4}
footer{display:flex;gap:.5rem;padding:.7rem;border-top:1px solid #232b33;
background:#141a20;flex:none}
textarea{flex:1;resize:none;background:#0d1117;color:#e8eef4;border:1px solid #232b33;
border-radius:10px;padding:.6rem;font:inherit;line-height:1.35;max-height:128px}
button#env{background:#238636;color:#fff;border:0;border-radius:10px;
padding:0 1.1rem;font-size:1rem;cursor:pointer}
button#env:disabled{opacity:.5}
button#plus{flex:none;background:#21262d;color:#e8eef4;border:1px solid #30363d;
border-radius:10px;padding:0 .9rem;font-size:1.25rem;line-height:1;cursor:pointer}
button#plus:disabled{opacity:.5}
#prev{display:flex;gap:.6rem;padding:0 .7rem .5rem;background:#141a20;flex:none}
#prev[hidden]{display:none}
#fila{padding:.25rem .9rem;font-size:.72rem;color:#9aa4af;background:#101720;
border-top:1px solid #1b232b;flex:none}
#fila[hidden]{display:none}
#prev .item{position:relative;flex:none}
#prev img{width:56px;height:56px;object-fit:cover;border-radius:8px;border:1px solid #30363d}
#prev .x{position:absolute;top:-7px;right:-7px;width:18px;height:18px;border-radius:50%;
background:#da3633;color:#fff;border:0;font-size:.7rem;line-height:18px;
text-align:center;cursor:pointer;padding:0}
.msg.user img.uimg{max-width:180px;max-height:180px;border-radius:8px;display:block;
margin-bottom:.3rem}
@media (max-width:860px){#side{width:240px}}
</style></head><body>
<header>
<span class="dot" id="dot" title="__ESTADO__"></span>
<svg width="22" height="22" viewBox="0 0 64 64" aria-hidden="true">
<path d="M32 32 m0 -3 a3 3 0 0 1 3 3 a6 6 0 0 1 -6 6 a10 10 0 0 1 -10 -10 a15 15 0 0 1 15 -15 a21 21 0 0 1 21 21 a28 28 0 0 1 -28 28"
fill="none" stroke="#79b8ff" stroke-width="5" stroke-linecap="round"/>
<circle cx="32" cy="32" r="5" fill="#e8eef4"/>
</svg>
<h1>Nous</h1>
<nav>
<button id="novo" type="button">__NOVO__</button>
<button id="sideb" type="button">__PAINEL__</button>
<button id="rastob" type="button">__RASTO__</button>
<a href="/logout">__SAIR__</a>
</nav>
</header>
<div id="row">
<aside id="side" hidden>
<div id="vault" hidden>
<div class="vt">__VAULT_TITULO__</div>
<div class="vr">
<input id="vaultpp" type="password" autocomplete="off" placeholder="__VAULT_PP__">
<button id="vaultbtn" type="button">__VAULT_BTN__</button>
</div>
<div class="vm" id="vaultmsg"></div>
</div>
<div id="panel"></div>
</aside>
<div id="col">
<div id="alertas"></div>
<div id="msgs"></div>
<div id="prev" hidden></div>
<div id="fila" hidden></div>
<footer>
<button id="plus" type="button" title="__FICHEIRO__">+</button>
<textarea id="q" rows="1" placeholder="__PH__" enterkeyhint="send"></textarea>
<button id="env" type="button">__ENV__</button>
<input id="ficheiro" type="file" accept="image/*" hidden>
</footer>
</div>
</div>
<script nonce="__NONCE__">
var CSPN="__NONCE__";
var L={pensar:"__PENSAR__",sem_resp:"__SEM_RESP__",erro_lig:"__ERRO_LIG__",
erro_resp:"__ERRO_RESP__",
sem_lig:"__SEM_LIG__",ok:"__OK__",relatorio:"__RELATORIO__",novo_ok:"__NOVO_OK__",
parar:"__PARAR__",ferr:"__FERR__",subag:"__SUBAG__",modelo:"__MODELO__",aprovar:"__APROVAR__",
recusar:"__RECUSAR__",sim:"__SIM__",nao:"__NAO__",sempre:"__SEMPRE__",
shell:"__SHELL__",revisao:"__REVISAO__",aprovacao:"__APROVACAO__",
a_correr:"__A_CORRER__",pend:"__PEND__",
parado:"__PARADO__",env:"__ENV__",
img:"__IMG__",img_err:"__IMG_ERR__",ficheiro:"__FICHEIRO__",
ajuda:"__AJUDA__",cmd_novo:"__CMD_NOVO__",cmd_cancelar:"__CMD_CANCELAR__",
cmd_mcp:"__CMD_MCP__",cmd_sessoes:"__CMD_SESSOES__",cmd_rasto:"__CMD_RASTO__",
subagents_lista:"__SUBAGENTS_LISTA__",
terminais_lista:"__TERMINAIS_LISTA__",
sessoes_lista:"__SESSOES_LISTA__",sessao_atual:"__SESSAO_ATUAL__",
sessao_reaberta:"__SESSAO_REABERTA__",cmd_erro:"__CMD_ERRO__",
mcp_pausado:"__MCP_PAUSADO__",mcp_fora:"__MCP_FORA__",
fila:"__FILA__",enviada_fila:"__ENVIADA_FILA__",
vault_pp:"__VAULT_PP__",vault_ok:"__VAULT_OK__",
vault_erro:"__VAULT_ERRO__",vault_30:"__VAULT_30__",erro_resp:"__ERRO_RESP__"};
var K="nous-web-chat";
function load(){try{var a=JSON.parse(localStorage.getItem(K)||"[]");
return Array.isArray(a)?a:[]}catch(e){return[]}}
function save(a){while(a.length>60){a.shift()}
try{localStorage.setItem(K,JSON.stringify(a))}catch(e){}}
var msgs=document.getElementById("msgs");
queueEl=document.getElementById("fila");
function add(r,t){var d=document.createElement("div");
d.className="msg "+r;d.textContent=t;msgs.appendChild(d);
msgs.scrollTop=msgs.scrollHeight;return d}
// the "thinking" indicator (something that MOVES while the brain
// works). Returns {root, st}: root is the bubble, st the status span
// the stream's events (tool, subagent, model) update as they arrive
function addThinking(){
var root=document.createElement("div");root.className="thinking";
var d=document.createElement("span");d.className="d";
d.innerHTML="<i></i><i></i><i></i>";root.appendChild(d);
var st=document.createElement("span");st.className="st";
st.textContent=L.pensar;root.appendChild(st);
msgs.appendChild(root);msgs.scrollTop=msgs.scrollHeight;
return{root:root,st:st}}
// the answer's Markdown, already rendered AND sanitized by the daemon
// (src/markdown.rs); the diagrams load the local Mermaid on demand
function addHtml(r,h){var d=document.createElement("div");
d.className="msg md "+r;d.innerHTML=h;msgs.appendChild(d);
mermaidRun(d);msgs.scrollTop=msgs.scrollHeight;return d}
var mmP=null;
function mermaidRun(el){var ns=el.querySelectorAll("pre.mermaid");
if(!ns.length){return}
if(!mmP){mmP=new Promise(function(ok,ko){var s=document.createElement("script");
s.src="/static/mermaid.js?v=__MERMAID_V__";
s.onload=function(){try{mermaid.initialize({startOnLoad:false,securityLevel:"strict",theme:"default"});ok()}catch(e){ko(e)}};
s.onerror=ko;document.head.appendChild(s)})}
mmP.then(function(){return mermaid.run({nodes:ns,suppressErrors:true})})
.then(function(){msgs.scrollTop=msgs.scrollHeight}).catch(function(){})}
function render(){var a=load();msgs.innerHTML="";
var cls={u:"user",n:"nous"};
a.forEach(function(m){var r=cls[m.r]||m.r;if(m.h){addHtml(r,m.h)}else{add(r,m.t)}})}
// 5.19b: the approval's card (the authorization, the review, the
// choice — the daemon's stream events, answered in the same page)
function card(titulo){var c=document.createElement("div");
c.className="card";var h=document.createElement("h4");
h.textContent=titulo;c.appendChild(h);msgs.appendChild(c);
msgs.scrollTop=msgs.scrollHeight;return c}
function btns(parent,items){var b=document.createElement("div");
b.className="btns";items.forEach(function(it){
var x=document.createElement("button");x.type="button";
x.textContent=it[0];
x.onclick=function(){x.disabled=true;it[1]()};b.appendChild(x)});
parent.appendChild(b)}
var q=document.getElementById("q"),env=document.getElementById("env");
// 5.23: the image (the paste and the + door). One image at a time,
// read as a data URL (base64) and sent with the ask. The preview is
// a thumbnail with a remove button; the data never leaves the page
// except through the ask's own POST
var pend=null,IMG_MAX=8*1024*1024;
var prev=document.getElementById("prev"),
fi=document.getElementById("ficheiro"),
plus=document.getElementById("plus");
function renderPrev(){
if(!pend){prev.hidden=true;prev.innerHTML="";return}
prev.hidden=false;prev.innerHTML="";
var it=document.createElement("div");it.className="item";
var im=document.createElement("img");im.src=pend;it.appendChild(im);
var x=document.createElement("button");x.className="x";x.type="button";
x.textContent="x";x.onclick=function(){pend=null;renderPrev()};
it.appendChild(x);prev.appendChild(it)}
function setImg(url){
if(!url||url.indexOf("data:image")!==0){add("err",L.img_err);return}
pend=url;renderPrev()}
function readFile(f){
if(!f||f.size>IMG_MAX){add("err",L.img_err);return}
var rd=new FileReader();
rd.onload=function(){setImg(rd.result)};
rd.onerror=function(){add("err",L.img_err)};
rd.readAsDataURL(f)}
plus.onclick=function(){fi.click()};
fi.onchange=function(){var f=fi.files&&fi.files[0];
if(f){readFile(f)}fi.value=""};
q.addEventListener("paste",function(e){
var items=(e.clipboardData&&e.clipboardData.items)||[];
for(var i=0;i<items.length;i++){
if(items[i].type&&items[i].type.indexOf("image")===0){
var f=items[i].getAsFile();
if(f){e.preventDefault();readFile(f)}
break}}});
// the user's message with its image (the thumbnail, then the text)
function addUser(t,img){
var d=document.createElement("div");d.className="msg user";
if(img){var im=document.createElement("img");
im.className="uimg";im.src=img;d.appendChild(im)}
var sp=document.createElement("span");sp.textContent=t;
d.appendChild(sp);msgs.appendChild(d);
msgs.scrollTop=msgs.scrollHeight;return d}
// the CANVAS: the ask's artifact (the report, the page, the SVG).
// 5.42: INLINE in the DOM, right after the last message (not a
// fixed section that squeezes the chat). The user can close it
// with the x; it scrolls with the conversation. The ONLY content
// that is not textContent: a code-generated artifact, never the
// model's text (the iframe points at the daemon's own route and
// the mes is sanitized before the src)
function mesPt(m){return /^[0-9]{4}-[0-9]{2}$/.test(m)?m.slice(5)+"-"+m.slice(0,4):m}
function newCanvas(){
 var c=document.createElement("div");
 c.className="msg canvas nous";
 var x=document.createElement("button");
 x.type="button";x.className="cv-close";x.textContent="x";
 x.onclick=function(){c.remove();msgs.scrollTop=msgs.scrollHeight};
 c.appendChild(x);
 msgs.appendChild(c);
 return c}
function showReport(mes){
 if(!/^[0-9]{4}-[0-9]{2}$/.test(mes)){return}
 showDoc("/v1/financas/relatorio?mes="+encodeURIComponent(mes));}
// 5.38: ANY page in the canvas (the page_show tool's pointer: the
// page's name + its query, built by the daemon; the name is checked
// before the src)
function showPage(nome,query){
 if(!/^[A-Za-z0-9_-]{1,64}$/.test(nome)){return}
 if(!/^[A-Za-z0-9_.~%=&-]*$/.test(query||"")){query=""}
 showDoc("/v1/paginas/"+nome+"?"+(query?query+"&":""))}
// 5.40: the SVG in the canvas (the canvas_draw tool's pointer: the
// sanitized SVG + the message, built by the daemon; the SVG is
// inserted as-is — it was sanitized server-side by sanitize_svg)
function showSvg(svg,msg){
 if(typeof svg!=="string"||!svg){return}
 var c=newCanvas();
 if(msg){var p=document.createElement("p");
 p.textContent=msg;p.style.cssText="max-width:42ch;text-align:center;margin:8px 0";
 c.appendChild(p)}
 c.insertAdjacentHTML("beforeend",svg);
 c.scrollIntoView({behavior:"smooth"});}
// 5.52: the page in the DOM (the user's decision: the page is HTML
// inside the chat — an iframe is HTML-in-HTML for nothing, a second
// document, the scroll, the 440px squeeze, the performance). The
// daemon serves the FULL document (the standalone open); here we
// keep only its <body> (the <style> too — the page's look) and put
// it in the canvas's div. The buster (5.30) stays: the phone's
// browser held a STALE copy (an old page, the values missing)
// 5.53: scope the page's <style> to the canvas's class. The page is a
// FULL document (its own body{...}, h1/h2/table rules); injected into
// the chat UNSCOPED, those rules leak over the chat (the app's body
// picks up the page's max-width/margin — the report "cuts" the
// container and the next message lands over it). Rewriting each
// top-level selector to ".pg <sel>" keeps the page's look but only
// inside the canvas. Comments are dropped; @keyframes/@font-face/
// @charset/@import/@namespace pass through; @media/@supports keep
// their block verbatim (the pages do not use media queries).
function scopeCss(css,cls){
  var out=[],i=0,n=css.length,depth=0,sel="";
  function pushSel(){sel=sel.replace(/[{}\s]+$/,"");
   if(sel){var p=sel.split(",");
    out.push(p.map(function(s){return cls+" "+s.trim()}).join(", "))}
   sel=""}
  while(i<n){
   var ch=css.charAt(i);
   if(depth==0){
    if(ch=="/"&&css.charAt(i+1)=="*"){var e=css.indexOf("*/",i+2);
     i=e<0?n:e+2;continue}
    if(ch=="@"){var j=i+1;
     while(j<n&&css.charAt(j)!=="{"&&css.charAt(j)!==";"&&css.charAt(j)!=="\n")j++;
     if(j>=n||css.charAt(j)==";"){out.push(css.slice(i,j));i=j;continue}
     var nm=(css.slice(i,j).trim().split(/\s+/)[0]||"");
     if(nm.indexOf("keyframes")<0&&nm.indexOf("font-face")<0
      &&nm.indexOf("charset")<0&&nm.indexOf("import")<0
      &&nm.indexOf("namespace")<0){depth++;out.push(css.slice(i,j+1));i=j+1;continue}
     out.push(css.slice(i));i=n;break}
    if(ch=="{"){pushSel();depth++;out.push("{");i++;continue}
    if(ch=="}"){i++;continue}
    sel+=ch;i++;continue
   }
   if(ch=="{"){depth++;out.push("{");i++;continue}
   if(ch=="}"){depth--;out.push("}");i++;continue}
   out.push(ch);i++
  }
  return out.join("")}
function showDoc(url){
 var c=newCanvas();
 fetch(url+(url.indexOf("?")<0?"?":"&")+"t="+Date.now()+"&r="+Math.random())
 .then(function(r){if(!r.ok){throw new Error("HTTP "+r.status)}return r.text()})
 .then(function(html){
  var doc;
  try{doc=new DOMParser().parseFromString(html,"text/html")}catch(e){return}
  var st=doc.querySelector("style");
  if(st){c.classList.add("pg");var sc=scopeCss(st.textContent||"",".pg");if(sc){var ns=document.createElement("style");ns.textContent=sc;c.appendChild(ns)}}
  var bd=doc.querySelector("body");
  if(bd){bd.querySelectorAll("script").forEach(function(s){s.remove()});
  // the page's own scripts (the month picker, the tabs): same-origin
  // code only (the daemon serves the page — the user's own house, not
  // the model's text). 5.67: NO eval (the nonce CSP forbids it) — the
  // code runs in a <script> element re-blessed with THIS page's nonce
  // (the report's own nonce does not work in the chat's DOM)
  var js=[];doc.querySelectorAll("script").forEach(function(s){
   if(s.textContent&&s.textContent.trim()){js.push(s.textContent)}});
  c.appendChild(bd)}
  try{js.forEach(function(code){
   var s=document.createElement("script");
   s.setAttribute("nonce",CSPN);
   s.textContent=code;
   document.head.appendChild(s)})}catch(e){}
  // the page's own close door (the template's button posts
  // {tipo:'fechar_relatorio'}): the window's message listener
  // removes the last canvas (5.42)
  c.scrollIntoView({behavior:"smooth"});
 })
 .catch(function(e){
  var p=document.createElement("p");
  p.textContent=L.erro_lig+" ("+e.message+")";
  c.appendChild(p);});}
// 5.42: the IMAGE in the canvas (the canvas_image tool's pointer:
// a data URL built by the daemon; the image is inserted as-is —
// it was validated server-side (content-type / extension))
function showImage(src,msg){
 if(typeof src!=="string"||src.indexOf("data:image")!==0){return}
 var c=newCanvas();
 if(msg){var p=document.createElement("p");
 p.textContent=msg;p.style.cssText="max-width:42ch;text-align:center;margin:8px 0";
 c.appendChild(p)}
 var im=document.createElement("img");
 im.src=src;im.alt="imagem";
 im.style.cssText="max-width:100%;max-height:480px;border-radius:10px;display:block;margin:0 auto";
 c.appendChild(im);
 c.scrollIntoView({behavior:"smooth"});}
// 5.19b: the streaming ask (the TUI's door: /v1/ask-stream). The
// events (the tools, the authorizations, the approvals) are shown
// as they arrive; the "f" event carries the final answer. The
// STOP (the button or the Esc) = /v1/cancel + the client leaves
// (the daemon sees the dead connection and aborts too)
var curRid=null,curCtrl=null,curSt=null;
// 5.43: the input queue (the OpenCode behavior, the TUI's 5.16s in
// the web). While an ask is running, the user's new messages are NOT
// lost and NOT a stop: they go to the queue (visible, "na fila: N")
// and are delivered in order when the ask ends (same session). The
// input box stays ACTIVE always (Enter = send/queue); only the
// "parar" button cancels
var pendingQ=[];
var queueEl=null;
function showQueue(){
if(!queueEl){return}
if(pendingQ.length){queueEl.hidden=false;
queueEl.textContent=L.fila.replace("{}",String(pendingQ.length))}
else{queueEl.hidden=true}}
function stop(){
// a full stop: cancel the running ask AND clear the queue (the
// user stops when the current thing is wrong; the queued follow-ups
// would be wrong too)
pendingQ.length=0;showQueue();
if(!curRid){return}
var r=curRid;curRid=null;
fetch("/v1/cancel",{method:"POST",
headers:{"Content-Type":"application/json"},
body:JSON.stringify({rid:r})}).catch(function(){});
if(curCtrl){try{curCtrl.abort()}catch(e){}}}
// 5.19d: the commands (the TUI's door, in the browser). The
// words are TYPED, not translated (the EN and PT aliases both
// work); the help's lines come from the TABLE (the page's
// language)
function ajuda(){
add("sys",L.ajuda);
add("sys",L.cmd_novo);
add("sys",L.cmd_cancelar);
add("sys",L.cmd_mcp);
add("sys","/subagents - lista (fixo + user)");
add("sys","/terminais - processos em curso (so leitura)");
add("sys",L.cmd_sessoes);
add("sys",L.cmd_rasto)}
function mcpLine(s){
var st=s.pausado?L.mcp_pausado:(s.ativo?L.ok:L.mcp_fora);
return s.nome+": "+st+" ("+s.ferramentas+" tools)"}
function mcpList(){
fetch("/v1/mcp").then(function(r){return r.json()}).then(function(d){
(d.mcp||[]).forEach(function(s){add("sys",mcpLine(s))})
if(!(d.mcp||[]).length){add("sys","mcp: -")}})
.catch(function(){add("err",L.erro_lig)})}
function mcpToggle(nome,ativo){
fetch("/v1/mcp",{method:"POST",headers:{"Content-Type":"application/json"},
body:JSON.stringify({nome:nome,ativo:ativo})})
.then(function(r){return r.json()}).then(function(d){
if(d&&d.ok){(d.mcp||[]).forEach(function(s){add("sys",mcpLine(s))})}
else{add("err",((d&&d.error)||L.sem_resp))}})
.catch(function(){add("err",L.erro_lig)})}
function sessoesList(){
fetch("/v1/sessoes").then(function(r){return r.json()}).then(function(d){
add("sys",L.sessoes_lista);
(d.sessoes||[]).forEach(function(s){
add("sys","#"+s.idx+" "+(s.atual?L.sessao_atual:"   ")+
s.n+" - "+s.primeira)})})
.catch(function(){add("err",L.erro_lig)})}
function sessaoRestore(n){
fetch("/v1/sessao",{method:"POST",headers:{"Content-Type":"application/json"},
body:JSON.stringify({idx:n})})
.then(function(r){return r.json()}).then(function(d){
if(d&&d.ok){
try{localStorage.removeItem(K)}catch(e){}
var a=[];
(d.trocas||[]).forEach(function(tr){
a.push({r:"u",t:tr.pergunta});a.push({r:"n",t:tr.resposta})});
save(a);render();
var msg=L.sessao_reaberta.replace("{}",String(n));
a.push({r:"sys",t:msg});save(a);add("sys",msg)}
else{add("err",((d&&d.error)||L.sem_resp))}})
.catch(function(){add("err",L.erro_lig)})}
function terminaisList(){
fetch("/v1/terminais").then(function(r){return r.json()}).then(function(d){
add("sys",L.terminais_lista);
(d.terminais||[]).forEach(function(t){
var st=t.estado;
var line=t.id+": ["+st+"] "+t.cmd;
if(t.codigo!=="")line+=" (codigo "+t.codigo+")";
add("sys",line);
if(t.output){
var o=t.output.trim();
if(o){var lines=o.split("\n");
lines.slice(-12).forEach(function(l){add("sys","   "+l)})}}});
if(!(d.terminais||[]).length){add("sys","terminais: -")}})
.catch(function(){add("err",L.erro_lig)})}
function subagentsList(){
fetch("/v1/subagents").then(function(r){return r.json()}).then(function(d){
add("sys",L.subagents_lista);
(d.subagents||[]).forEach(function(s){
var tag=s.fixo?"[fixo]":"[user]";
add("sys",tag+" "+s.nome+": "+(s.descricao||"-")+
" ("+(s.ferramentas||[]).length+" tools, "+s.rodadas+" rounds)");
if(s.modelo){add("sys","   modelo: "+s.modelo)}});
if(!(d.subagents||[]).length){add("sys","subagents: -")}})
.catch(function(){add("err",L.erro_lig)})}
function cmd(t){
var p=t.split(/\s+/);
var c=p[0].toLowerCase();
if(c==="/ajuda"||c==="/help"){ajuda();return}
if(c==="/novo"||c==="/new"){novo();return}
if(c==="/cancelar"||c==="/cancel"){
if(curRid){stop();add("sys",L.parado)}
else{add("sys",L.sem_resp)}
return}
if(c==="/mcp"){
if(p.length>=3&&(p[1]==="on"||p[1]==="off")){
mcpToggle(p.slice(2).join(" "),p[1]==="on");return}
if(p.length>1){add("sys",L.cmd_mcp);return}
mcpList();return}
if(c==="/subagents"||c==="/subagentes"){subagentsList();return}
if(c==="/terminais"||c==="/terminal"){terminaisList();return}
if(c==="/sessoes"||c==="/sessions"){sessoesList();return}
if(c==="/sessao"||c==="/session"){
var n=parseInt(p[1],10);
if(!n||n<1){add("sys",L.cmd_sessoes);return}
sessaoRestore(n);return}
add("sys",L.cmd_erro)}
function ask(){
var t=q.value.trim();
if(!t&&!pend){return}
if(t.charAt(0)==="/"){cmd(t);return}
// 5.43: an ask in progress = QUEUE, not stop (the OpenCode behavior).
// The box never blocks: Enter always sends; while busy it enqueues
// (visible) and the brain picks it up in order when the ask ends.
// Only the "parar" button cancels. Commands (/...) run immediately
// (they are local, not an LLM ask)
if(curRid){
q.value="";q.style.height="auto";
var qimg=pend;pend=null;renderPrev();
pendingQ.push({t:t,img:qimg});
showQueue();
add("sys",L.fila.replace("{}",String(pendingQ.length)));
return}
// 5.71b: the daemon is BUSY (an ask from any client, or a task) and
// this browser has no ask in flight (and no attached image — the
// queue is text): the message is a CORRECTION for the running work.
// It goes to the daemon's queue: the loop reads it at its NEXT step
// (it does not wait for the task to end — the user's standard: an
// input given at minute 5 must reach the model at minute 5, not at
// the end). The panel shows "na fila: N" meanwhile
if(!curRid&&!pend&&lastStatus&&
((lastStatus.asks_activos||0)>0||lastStatus.task_a_correr)){
q.value="";q.style.height="auto";
add("sys",L.enviada_fila);
fetch("/v1/queue",{method:"POST",
headers:{"Content-Type":"application/json"},
body:JSON.stringify({msg:t})}).catch(function(){})
return}
q.value="";q.style.height="auto";
var img=pend;pend=null;renderPrev();
var a=load();a.push({r:"u",t:(img?L.img+" ":"")+t});save(a);
addUser(t,img);
// the animated thinking indicator (something that MOVES): the bubble
// lives until settle() removes it; the status line is updated by the
// stream's events as they arrive (the tools, the sub-agents, the model)
var th=addThinking();
curSt={root:th.root,st:th.st,remove:function(){
if(curSt.root){curSt.root.remove();curSt.root=null;curSt.st=null}}};
curRid="web"+Date.now()+""+Math.floor(Math.random()*1e4);
var rid=curRid;
curCtrl=new AbortController();
env.textContent=L.parar;
var closed=false;
function settle(){
if(closed){return}
closed=true;
if(curSt){curSt.remove();curSt=null}
curRid=null;curCtrl=null;
env.textContent=L.env;env.disabled=false;q.focus();
// 5.43: the queue drains in order (the OpenCode behavior): the next
// queued message runs now; it re-enters ask() with curRid null, so it
// fires (and re-queues if the user typed more while this one ran). A
// stopped ask cleared the queue in stop(), so nothing fires here
if(pendingQ.length){
var nx=pendingQ.shift();
showQueue();
q.value=nx.t||"";
pend=nx.img;renderPrev();
ask()}}
function finish(d){
if(closed){return}
settle();
var dl=load();
if(d&&d.resposta){
if(d.resposta_html){dl.push({r:"n",t:d.resposta,h:d.resposta_html});save(dl);
addHtml("nous",d.resposta_html)}
else{dl.push({r:"n",t:d.resposta});save(dl);
add("nous",d.resposta)}
var cv=d.canvas||{};
if(cv.tipo==="relatorio"&&cv.mes){
add("nous",L.relatorio+" "+mesPt(cv.mes));
showReport(cv.mes)}
else if(cv.tipo==="pagina"&&cv.pagina){
add("nous",cv.pagina);
showPage(cv.pagina,cv.query)}
else if(cv.tipo==="svg"&&cv.svg){
add("nous",cv.msg||"desenho");
showSvg(cv.svg,cv.msg)}
else if(cv.tipo==="imagem"&&cv.src){
add("nous",cv.msg||"imagem");
showImage(cv.src,cv.msg)}}
else{var e=(d&&d.error)||L.sem_resp;
dl.push({r:"err",t:e});save(dl);add("err",e)}}
function handle(line){
var j;try{j=JSON.parse(line)}catch(e){return}
if(j.t==="ping"){return}
if(j.t==="tool"){
if(curSt&&curSt.st){curSt.st.textContent=L.ferr.replace("{}",j.name||"")}}
// 5.70: the tool ENDED (the result as it arrives: the user follows
// the agent working — the OpenCode style). The status line shows
// the state; the full output + the diff are the /rasto's canvas
else if(j.t==="tool_fim"){
if(curSt&&curSt.st){curSt.st.textContent=L.ferr.replace("{}",((j.name||"")+" "+(j.estado||"")))}}
else if(j.t==="subagente"){
if(curSt&&curSt.st){curSt.st.textContent=L.subag.replace("{}",(j.tipo||"")+" "+(j.estado||""))}}
else if(j.t==="modelo"){
if(curSt&&curSt.st){curSt.st.textContent=L.modelo.replace("{}",j.etapa||"").replace("{}",j.modelo||"")}}
// 5.60 (B13): an event without an id registered the card under
// pendIds["undefined"] (a map key, no way to answer or sync it)
else if(j.t==="auth"){if(!j.id){return}
var el=authCard(j);if(el){pendPut(j.id,el)}}
else if(j.t==="revisao"){if(!j.id){return}
el=revCard(j);if(el){pendPut(j.id,el)}}
else if(j.t==="aprovacao"){if(!j.id){return}
el=aprCard(j);if(el){pendPut(j.id,el)}}
else if(j.t==="f"){finish(j.payload||{})}}
fetch("/v1/ask-stream",{method:"POST",signal:curCtrl.signal,
headers:{"Content-Type":"application/json"},
body:JSON.stringify({pergunta:t,imagens:img?[img]:[],ctx:"web",snap:true,rid:rid})})
.then(function(r){
if(!r.ok){
return r.json().then(function(d){
finish((d&&d.error)?{error:d.error}:{});
return})}
// 5.27 (MEASURED on the user's phone: "TypeError r.body.getReader
// is not a function"): not every browser can stream. And the old
// code was broken even on the browsers that can: it called .then()
// on the reader itself (getReader() returns a reader, not a
// promise) — the correct call is reader.read(). So the stream never
// worked in any browser (the probes were Python, not this JS). Now:
// reader.read() for the browsers that can stream (the live UX), and
// r.text() for the ones that can't (the whole body comes back when
// the ask ends; the answer is read from the final "f" event; the
// daemon's pings keep the connection alive meanwhile)
if(r.body&&typeof r.body.getReader==="function"){
var reader=r.body.getReader();
var dec=new TextDecoder("utf-8"),buf="";
function pump(){
return reader.read().then(function(res){
if(res.done){if(buf){handle(buf);buf=""}return}
buf+=dec.decode(res.value,{stream:true});
var i;
while((i=buf.indexOf("\n"))>=0){
var line=buf.slice(0,i);buf=buf.slice(i+1);
if(line){handle(line)}}
return pump()})}
return pump().then(function(){finish({})})}
return r.text().then(function(txt){
var lines=txt.split("\n"),fin=null;
for(var i=lines.length-1;i>=0;i--){
var s=lines[i].trim();
if(!s){continue}
try{var j=JSON.parse(s);
if(j.t==="f"){fin=j.payload;break}}catch(e){}}
finish(fin||{})})})
.catch(function(e){
if(e&&e.name==="AbortError"){
settle();
var dl=load();dl.push({r:"sys",t:L.parado});save(dl);
add("sys",L.parado)}
else{
settle();
// 5.26: the ACTUAL error (the generic message was hiding where the
// path breaks — reset, refused, timeout, which client). Copy this
// line to the report and the daemon.log's "stream:" line pins the
// break to one side of the connection
var m=L.erro_lig+" ("+((e&&e.name)||"erro")+" "+((e&&e.message)||"")+")";
var dl=load();dl.push({r:"err",t:m});save(dl);add("err",m)}});}
// GLOBAL (not inside ask()): the auth/review/approval cards are
// built by authCard/revCard/aprCard (global scope) when the stream's
// events arrive — before they lived in ask()'s scope, so an auth
// request raised a ReferenceError ("answer is not defined") and the
// card broke (MEASURED on the user's phone: "erro de ligacao
// (ReferenceError answer is not defined)"). answer() takes no closure
// state, so global is safe
// 5.60 (B1): a FAILED answer (the server refused, the network
// dropped) used to remove the card anyway (.then/.catch both rm()):
// the pending authorization was stuck in the daemon, the user had no
// card to click, and /v1/status showed it forever. Now: success
// removes; failure shows the error INSIDE the card and keeps the
// buttons (the user retries; the pending stays alive and honest)
function answer(url,body,cardEl,rm){return function(){
fetch(url,{method:"POST",headers:{"Content-Type":"application/json"},
body:JSON.stringify(body)}).then(function(r){
if(r.ok){rm();return}
var e=document.createElement("div");e.className="err";
e.textContent=L.erro_resp;cardEl.appendChild(e)})
.catch(function(){
var e=document.createElement("div");e.className="err";
e.textContent=L.erro_resp;cardEl.appendChild(e)})}}
function authCard(j){
var c=card(L.shell);
// 5.77: WHAT THE COMMAND DOES (plain words, the user's language)
// — the FIRST line: the project is shared, the approver must
// understand the command without reading it (the model's intent
// below says WHY it is needed)
if(j.resumo){var rr=document.createElement("div");rr.className="txt";
rr.textContent="the command does: "+j.resumo;c.appendChild(rr)}
// 5.74: the model's intent at the TOP (the same fix as the TUI
// card: the user decides on WHAT the model wants to do, not only
// on the raw command — MEASURED 2026-12-23, Lysis)
if(j.motivo){var mm=document.createElement("div");mm.className="txt";
mm.textContent="the model wants to: "+j.motivo;c.appendChild(mm)}
// 5.69: the REASONS of the ask (the daemon's machine tokens; the
// web is the operator console, English) — the user sees WHY it
// asks, not only WHAT (the full command below)
var mo={fora_lista:"program not in the list: ",
codigo_inline:"inline code in the interpreter: ",
git_destructivo:"git operation that can destroy work: "};
(j.motivos||[]).forEach(function(m){
var d=document.createElement("div");d.className="txt";
d.textContent=(mo[m.tipo]||"")+(m.detalhe||"");c.appendChild(d)});
if((j.motivos||[]).some(function(m){return m.tipo==="codigo_inline"})){
var h=document.createElement("div");h.className="txt";
h.textContent="the 'always' lists do not cover inline code (safety). to stop being asked: write the script to a file (python preferred) and run the file.";
c.appendChild(h)}
var p=document.createElement("pre");p.textContent=j.cmd||"";
c.appendChild(p);
var id=j.id;
var rm=function(){c.remove();if(pendIds[id]===c){delete pendIds[id]}};
btns(c,[[L.sim,answer("/v1/auth",{id:id,resposta:"s"},c,rm)],
[L.sempre,answer("/v1/auth",{id:id,resposta:"sempre"},c,rm)],
[L.nao,answer("/v1/auth",{id:id,resposta:"n"},c,rm)]]);
return c}
function revCard(j){
var c=card(L.revisao+" - "+(j.ficheiro||""));
var p=document.createElement("pre");p.textContent=j.diff||"";
c.appendChild(p);
var id=j.id;
var rm=function(){c.remove();if(pendIds[id]===c){delete pendIds[id]}};
btns(c,[[L.aprovar,answer("/v1/auth",{id:id,resposta:"s"},c,rm)],
[L.recusar,answer("/v1/auth",{id:id,resposta:"n"},c,rm)]]);
return c}
function aprCard(j){
var c=card(j.titulo||L.aprovacao);
if(j.mensagem){var m=document.createElement("div");m.className="txt";
m.textContent=j.mensagem;c.appendChild(m)}
var id=j.id;
var rm=function(){c.remove();if(pendIds[id]===c){delete pendIds[id]}};
var items=[];
(j.escolhas||[]).forEach(function(e,i){
items.push([e.n||(""+(i+1)),answer("/v1/approval",{id:id,escolha:""+i},c,rm)])});
items.push([L.recusar,answer("/v1/approval",{id:id,escolha:"-1"},c,rm)]);
btns(c,items);
return c}
env.addEventListener("click",ask);
q.addEventListener("keydown",function(e){
if(e.key==="Enter"&&!e.shiftKey){e.preventDefault();ask()}});
// 5.34: the report's CLOSE (the user's "if I no longer need the
// report, how do I close it? just ask, or is there a cross?"): the
// page's button posts {tipo:'fechar_relatorio'} — the chat's page
// hides the canvas (the report is gone, the chat remains).
// 5.52: the page lives in the DOM now (no iframe): the template's
// button still uses window.parent.postMessage — in the DOM that is
// a postMessage to the SAME window, so this listener receives it
// (e.origin is the host, as before)
window.addEventListener("message",function(e){
// 5.38: only the house's own pages may close it
if(e.origin!==location.protocol+"//"+location.host){return}
try{
var d=JSON.parse(typeof e.data==="string"?e.data:"{}");
if(d.tipo==="fechar_relatorio"){
// 5.42: the canvas is inline in the DOM; find the LAST canvas
// and remove it (the report is gone, the chat remains)
var cvs=msgs.querySelectorAll(".msg.canvas");
if(cvs.length){cvs[cvs.length-1].remove();msgs.scrollTop=msgs.scrollHeight}}
}catch(x){}});
// the Esc (the TUI's cancel): the stop, from anywhere on the page
window.addEventListener("keydown",function(e){
if(e.key==="Escape"){stop()}});
q.addEventListener("input",function(){q.style.height="auto";
q.style.height=Math.min(q.scrollHeight,128)+"px"});
// /novo (the button and the command, one door): restart the
// GLOBAL session in the daemon and clear the browser's history
// (the client's door). 5.19d: the canvas comes with the
// conversation (the old report is the old conversation)
function novo(){
fetch("/v1/sessao/nova",{method:"POST",
headers:{"Content-Type":"application/json"},
body:JSON.stringify({cwd:"__global__"})})
.then(function(r){return r.json()})
.then(function(d){try{localStorage.removeItem(K)}catch(e){}
msgs.innerHTML="";
Object.keys(pendIds).forEach(function(id){delete pendIds[id]});
add("sys",(d&&d.ok)?L.novo_ok:((d&&d.error)||L.sem_resp))})
.catch(function(){add("err",L.erro_lig)});
q.focus();}
document.getElementById("novo").addEventListener("click",novo);
// the SIDEBAR: the TUI's panel, as lines (the SAME render, via
// /v1/painel). Hidden by default on narrow screens; the button
// toggles it
var side=document.getElementById("side"),panel=document.getElementById("panel");
side.hidden=window.matchMedia("(max-width:860px)").matches;
document.getElementById("sideb").addEventListener("click",function(){
side.hidden=!side.hidden;});
// 5.70: the rasto's door (the action trail: the tools, the
// targets, the states, the outputs, the diffs) — a canvas, like
// the report (the page re-blesses its script with the main's nonce)
document.getElementById("rastob").addEventListener("click",function(){
showDoc("/v1/rasto")});
// 5.19e: the sidebar's rows with the TUI's colors (the label is
// dim, the value in the state's color — the same decision the
// daemon draws in the TUI, panel_row; "t" is the tone: dim, ok,
// bad, warn, plain). No styled payload (an old daemon) = the
// plain text, as before
function pollPanel(){
fetch("/v1/painel").then(function(r){return r.json()}).then(function(d){
var rows=d.linhas_stil;
if(!rows){panel.textContent=(d.linhas||[]).join("\n")}
else{panel.innerHTML="";
rows.forEach(function(x){
var row=document.createElement("div");
row.className="prow t-"+x.t;
if(x.l){var lb=document.createElement("span");
lb.className="plb";lb.textContent=x.l+": ";row.appendChild(lb)}
var vl=document.createElement("span");
vl.className="pvl";vl.textContent=x.v;row.appendChild(vl);
panel.appendChild(row)})}
}).catch(function(){});}
// 6.7b: the vault-unlock field — shown in the panel while the vault is
// LOCKED (the user is far from the PC, no console to re-run a command).
// The passphrase goes to /v1/vault/unlock (the same door the CLI uses).
var vaultEl=document.getElementById("vault");
var vaultPp=document.getElementById("vaultpp");
var vaultMsg=document.getElementById("vaultmsg");
var vaultBusy=false;
function pollVault(){
fetch("/v1/vault").then(function(r){return r.json()}).then(function(d){
if(d.bloqueado&&d.modo==="passphrase"){vaultEl.hidden=false}
else{vaultEl.hidden=true;vaultPp.value="";vaultMsg.textContent="";
vaultMsg.className="vm"}
}).catch(function(){vaultEl.hidden=true});}
function vaultSet(m,cls){vaultMsg.textContent=m;
vaultMsg.className="vm"+(cls?(" "+cls):"");}
document.getElementById("vaultbtn").addEventListener("click",vaultUnlock);
vaultPp.addEventListener("keydown",function(e){
if(e.key==="Enter"){e.preventDefault();vaultUnlock()}});
function vaultUnlock(){
if(vaultBusy)return;
var pp=vaultPp.value;
if(!pp){vaultSet(L.vault_pp,"bad");return}
vaultBusy=true;
vaultSet("");
fetch("/v1/vault/unlock",{method:"POST",
headers:{"Content-Type":"application/json"},
body:JSON.stringify({passphrase:pp})})
.then(function(r){return r.json().then(function(j){return{ok:r.ok,j:j}})})
.then(function(x){
if(x.ok){vaultSet(L.vault_ok+" ("+L.vault_30+")","ok");
vaultPp.value="";setTimeout(function(){pollVault()},1500)}
else{vaultSet(L.vault_erro+(x.j&&x.j.erro?(" — "+x.j.erro):""),"bad")}
})
.catch(function(){vaultSet(L.erro_resp,"bad")})
.finally(function(){vaultBusy=false});}
// 5.59: the pending authorizations from ANY client — the cards of
// this stream are already in the chat (they register in pendIds);
// the poll renders the ones that arrived elsewhere (TUI, OpenCode,
// phone) so the user can unblock from this page, and the dot shows
// what is running (asks active + the pending count)
var dot=document.getElementById("dot");
// 5.60 (B10): pendN was written every tick and read nowhere — gone
var pendIds={};
// 5.71b: the last /v1/status (the ask's busy check: "is there work
// running that this message should CORRECT?")
var lastStatus=null;
// 5.60 (B2): a card whose element LEFT the DOM (an old /novo, a
// manual remove) is a dead registration: re-putting it would keep a
// map entry with no element (orphan with live buttons, or a map
// entry the answer() can never find). Drop it — the next pendSync
// re-renders the card from the server's list
function pendPut(id,el){
if(!el||!el.isConnected){delete pendIds[id];return}
pendIds[id]=el}
function pendSync(d){
var pend=(d.autorizacoes_pendentes)||[];
Object.keys(pendIds).forEach(function(id){
var el=pendIds[id];
var live=el&&el.isConnected;
if(!live||!pend.some(function(p){return p.id===id})){
if(live){el.remove()}
delete pendIds[id]}});
pend.forEach(function(p){
if(pendIds[p.id]){return}
var el=null;
if(p.t==="auth"){el=authCard(p)}
else if(p.t==="revisao"){el=revCard(p)}
else if(p.t==="aprovacao"){el=aprCard(p)}
if(el){pendPut(p.id,el)}});
return pend}
// 5.60 (B9): the tick's RESPONSES RACE. A slow /v1/status that
// STARTED before the user answered (or before the card was removed)
// can RETURN after the answer and carry a stale list — the old
// code then re-rendered the answered card from the stale entry
// (a ghost card, buttons included). A sequence token discards any
// response that is not from the NEWEST tick
var tickSeq=0;
function tick(){
var seq=++tickSeq;
fetch("/health").then(function(r){return r.json()})
.then(function(h){
return fetch("/v1/status").then(function(r){return r.json()})
.then(function(d){
if(seq!==tickSeq){return}
lastStatus=d;
var pend=pendSync(d);
dot.className="dot "+((h.status==="ok"&&pend.length===0)?"ok":"bad");
// 5.71: the command running RIGHT NOW (the phone: "is it working,
// or is it stuck since when?") + the user's queued messages (the
// input is not lost: it is read at the next step of the work)
var cc=(d.comandos_em_curso)||[];
dot.title=String(h.status)+": "+String(h.model||"")+" | "+
L.a_correr+": "+(d.asks_activos||0)+" | "+L.pend+": "+pend.length+
(cc.length?(" | cmd: "+cc[0].cmd.slice(0,40)+" ("+cc[0].segs_a_correr+"s, sem saida "+cc[0].sem_saida_ha+"s)"):"")+
((d.na_fila||0)?(" | fila: "+d.na_fila):"");
}).catch(function(){
if(seq===tickSeq){dot.className="dot bad";dot.title=L.sem_lig}})})
.catch(function(){
if(seq===tickSeq){dot.className="dot bad";dot.title=L.sem_lig}});
var a=document.getElementById("alertas");
fetch("/v1/tarefas").then(function(r){return r.json()}).then(function(d){
a.innerHTML="";
(d.alertas||[]).forEach(function(x){
var row=document.createElement("div");row.className="alert";
var tx=document.createElement("span");tx.textContent=x.texto;
var b=document.createElement("button");b.textContent=L.ok;
b.onclick=function(){fetch("/v1/tarefas",{method:"POST",
headers:{"Content-Type":"application/json"},
body:JSON.stringify({lido:true})}).then(function(){tick()})};
row.appendChild(tx);row.appendChild(b);a.appendChild(row)})}).
catch(function(){a.innerHTML=""});
pollPanel();pollVault();}
tick();
setInterval(tick,10000);
render();
q.focus();
</script>
</body></html>"##;

/// 5.18d: the login's page (the same language as the chat's page)
/// 5.67: `err` is the reason's lang key (the form is shown again after
/// a failed login, with the message). None = the plain form
pub fn web_login_html(idioma: crate::lang::Idioma, err: Option<&str>) -> String {
    let l = |k: &str| crate::lang::t(idioma, k).to_string();
    let err_html = match err {
        Some(k) => format!(
            "<p style=\"color:#b00\">{}</p>",
            l(k)
        ),
        None => String::new(),
    };
    WEB_LOGIN_TEMPLATE
        .replace("__LANG__", match idioma {
            crate::lang::Idioma::Pt => "pt",
            _ => "en",
        })
        .replace("__TITULO__", &l("wb_login_titulo"))
        .replace("__P__", &l("wb_login_p"))
        .replace("__ERR__", &err_html)
        .replace("__USER__", &l("wb_login_user"))
        .replace("__PASS__", &l("wb_login_pass"))
        .replace("__LEMBRAR__", &l("wb_login_lembrar"))
        .replace("__ENTRAR__", &l("wb_entrar"))
}

const WEB_LOGIN_TEMPLATE: &str = r##"<!doctype html><html lang="__LANG__"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>__TITULO__</title>
<link rel="icon" href="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 64 64'%3E%3Cpath d='M32 32 m0 -3 a3 3 0 0 1 3 3 a6 6 0 0 1 -6 6 a10 10 0 0 1 -10 -10 a15 15 0 0 1 15 -15 a21 21 0 0 1 21 21 a28 28 0 0 1 -28 28' fill='none' stroke='%2379b8ff' stroke-width='5' stroke-linecap='round'/%3E%3Ccircle cx='32' cy='32' r='5' fill='%23e8eef4'/%3E%3C/svg%3E">
</head>
<body style="font-family:system-ui,sans-serif;max-width:420px;margin:4rem auto;padding:0 1rem;line-height:1.5">
<h1 style="font-size:1.4rem;display:flex;align-items:center;gap:.5rem">
<svg width="22" height="22" viewBox="0 0 64 64" aria-hidden="true">
<path d="M32 32 m0 -3 a3 3 0 0 1 3 3 a6 6 0 0 1 -6 6 a10 10 0 0 1 -10 -10 a15 15 0 0 1 15 -15 a21 21 0 0 1 21 21 a28 28 0 0 1 -28 28"
fill="none" stroke="#79b8ff" stroke-width="5" stroke-linecap="round"/>
<circle cx="32" cy="32" r="5" fill="#e8eef4"/>
</svg>Nous</h1>
<p>__P__</p>
__ERR__
<form method="post" action="/login">
<input name="user" type="text" placeholder="__USER__" autofocus autocomplete="username"
 style="width:100%;box-sizing:border-box;padding:.6rem;font-size:1rem;margin-bottom:.6rem">
<input name="pass" type="password" placeholder="__PASS__" autocomplete="current-password"
 style="width:100%;box-sizing:border-box;padding:.6rem;font-size:1rem">
<br>
<label style="display:flex;gap:.4rem;align-items:center;margin-top:.5rem;font-size:.85rem;opacity:.85">
<input name="lembrar" type="checkbox" value="on" style="width:auto"> __LEMBRAR__
</label>
<br><br>
<button type="submit" style="padding:.6rem 1.4rem;font-size:1rem">__ENTRAR__</button>
</form>
</body></html>"##;
