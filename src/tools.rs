/// BUILD 5.7: real kernel tools — the model acts, not just
/// responds.
///
/// MEASURED (direct call to Ollama, nous-qwen3-8b): the native
/// /api/chat endpoint returns `tool_calls` when the request has
/// `tools` (JSON Schema). The response loop (ask_once) runs the
/// calls and returns the result to the model, bounded by
/// MAX_TOOL_ROUNDS.
///
/// Design (simple and robust):
/// - builtin tools are pure functions where possible
///   (the fetch has HTTP, but the contract is tested in the live smoke;
///   the pure parts stay in the unit test)
/// - the result is capped (TOOL_RESULT_CAP): the tool output
///   enters the next round's prompt and the prompt is not a dump
/// - unknown tool = error in TEXT for the model (the loop
///   continues; the model can fix the call)
use serde_json::{json, Value as J};
use sha2::{Digest, Sha256};
use std::sync::OnceLock;
use std::time::Duration;

/// 5.7: maximum tool rounds per question (the loop is
/// bounded: the model can go back and forth, but the kernel is not
/// a while). 5.17: 5 (a statement's import needs the rounds:
/// ingest + the classification + the learned rules; the loop stays
/// bounded either way)
pub const MAX_TOOL_ROUNDS: usize = 5;
/// 5.7: character cap of a tool result (enters the
/// next round's prompt).
pub const TOOL_RESULT_CAP: usize = 4000;
/// 5.7: character cap of a page's text in web_fetch (the
/// same order as /v1/web; the final result is still capped by
/// TOOL_RESULT_CAP).
pub const WEB_FETCH_CAP: usize = 12_000;
/// 5.7: byte cap of the downloaded page (same as /v1/web).
pub const WEB_FETCH_MAX_BYTES: usize = 5 * 1024 * 1024;
/// 5.9: character cap of the canvas tool's SVG (the page is light;
/// the model's output is bounded like everything else).
pub const CANVAS_SVG_MAX: usize = 20_000;
/// 5.17: character cap of read_pdf's result (a statement's pages
/// are long; the prompt is not a dump — for the IMPORT use
/// fin_ingest, which keeps everything in the DB)
pub const READ_PDF_CAP: usize = 20_000;

/// A tool (name + description + JSON Schema of parameters) —
/// the form the Ollama API and the prompt use.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    /// JSON Schema of parameters (Ollama: "parameters")
    #[serde(default)]
    pub parameters: J,
    /// 5.16r (3): does the tool only READ (no state the rest of the
    /// round can observe)? Builtins declare it here, in their own
    /// definition; MCP takes it from the protocol's own annotation
    /// (the server's `annotations.readOnlyHint` — data from the
    /// server, the code never guesses). None = unknown: the call
    /// stays sequential (conservative). Daemon-side data: not
    /// serialized (the wire formats build their fields manually)
    #[serde(default, skip_serializing)]
    pub read_only_hint: Option<bool>,
}

impl ToolDef {
    /// the form the Ollama API expects ("type": "function")
    pub fn to_ollama(&self) -> J {
        json!({
            "type": "function",
            "function": {
                "name": self.name,
                "description": self.description,
                "parameters": self.parameters,
            }
        })
    }
}

/// the builtin tools (always active; do not depend on config).
/// The description goes to the model: it must say WHEN to use (memory
/// comes first, the tool is the complement).
pub fn builtin_defs() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "web_fetch".to_string(),
            read_only_hint: Some(true),
            description: "Fetches the content of a web page and returns \
the extracted text (no HTML). Use when memory does not have \
the requested fact and a URL is available (or you know which URL might have it)."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": {
                        "type": "string",
                        "description": "the full URL (https://...)"
                    }
                },
                "required": ["url"]
            }),
        },
        ToolDef {
            name: "memory_search".to_string(),
            read_only_hint: Some(true),
            description: "Searches the user's memory (the graph) with a \
free-text query and returns the most relevant memories. Use \
when the claims in the prompt are not enough and the question touches memory."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "the query in free text"
                    }
                },
                "required": ["query"]
            }),
        },
        ToolDef {
            name: "canvas_draw".to_string(),
            read_only_hint: None,
            description: "Shows an SVG DRAWING in the chat's canvas. Use when \
the user asks to SEE a drawing, a figure, a diagram, a sketch. \
Write the complete <svg> element in the 'svg' parameter \
(shapes only: circle, rect, line, path, polygon, polyline, \
text; no scripts, no fonts, no external links). NEVER put \
HTML or SVG in the text response: the drawing appears in the \
canvas below your answer, and your response is just 1 \
confirming sentence. For PHOTOS or REAL IMAGES, use \
canvas_image instead.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "svg": {
                        "type": "string",
                        "description": "the complete <svg> element with the drawing"
                    },
                    "msg": {
                        "type": "string",
                        "description": "a short caption under the drawing (optional)"
                    }
                },
                "required": ["svg"]
            }),
        },
        ToolDef {
            name: "canvas_image".to_string(),
            read_only_hint: None,
            description: "Shows a REAL IMAGE (a photo, a screenshot, a picture) \
in the chat's canvas. The image comes from a URL (http/https) \
or a local file (png, jpg, gif, webp, bmp, svg). Use when the \
user asks to SEE a photo or a real image — NOT a drawing. \
Provide EITHER 'url' (the image's web address) OR 'file' (a \
local path; relative paths resolve against the user's project). \
NEVER fabricate an image: it must come from a real source. If \
the URL fetch fails (404, timeout, 'too busy'), RETRY with a \
DIFFERENT URL or use the 'file' parameter with a local path. \
If ALL attempts fail, tell the user plainly that the image \
could not be fetched — do NOT claim it is in the canvas. \
NEVER put the image data in the text response: the image \
appears in the canvas below your answer, and your response \
is just 1 confirming sentence.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "url": {
                        "type": "string",
                        "description": "the image's http/https URL (fetches it)"
                    },
                    "file": {
                        "type": "string",
                        "description": "a local image file path (png, jpg, gif, webp, bmp, svg)"
                    },
                    "msg": {
                        "type": "string",
                        "description": "a short caption under the image (optional)"
                    }
                }
            }),
        },
        // 5.42: the deep code index — the model indexes the
        // project's code as structured nodes in the graph
        // (functions, files, calls). The user asks to "index
        // the code" or "what does this function call"
        ToolDef {
            name: "code_index".to_string(),
            read_only_hint: None,
            description: "Indexes the project's source code (Rust, Python, \
TypeScript, C#) as structured nodes in the knowledge graph: \
functions, files, call relationships. Use when the user asks \
to index the code, to know what a function calls, or to \
navigate the code structure. The index is incremental (only \
changed files are re-parsed). The result shows how many files \
and functions were indexed.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "the project root (optional; defaults to the user's CWD)"
                    }
                }
            }),
        },
        // 5.10 (A2): the coding agent — the user works in code and
        // the agent must see and change their files. Relative
        // paths resolve against the user's CWD (the daemon knows it)
        ToolDef {
            name: "file_read".to_string(),
            read_only_hint: Some(true),
            description: "Reads a text file and returns the lines \
numbered ('N: '). Use BEFORE editing or when you do not know the exact \
content. 'offset' is the first line (1-based), 'limit' how many lines \
(0 = up to the cap). Large files: use file_search to \
locate the content and read wide windows (avoid small slices). The \
'N: ' prefix is not part of the content: never include it in \
file_edit."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "the file path (relative to the user's CWD or absolute; absolute reads outside the project, without authorization)"
                    },
                    "offset": {
                        "type": "integer",
                        "description": "the first line (1-based; default 1)"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "how many lines (0 = up to the cap; default 0)"
                    }
                },
                "required": ["path"]
            }),
        },
        ToolDef {
            name: "file_write".to_string(),
            read_only_hint: None,
            description: "Creates or REWRITES a text file in \
full (creates any missing directories). Only for new files the \
user asked for (NEVER documents/README on your own initiative) or \
to rewrite an existing file (read it first with file_read). To \
change a piece, prefer file_edit."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "the file path"
                    },
                    "content": {
                        "type": "string",
                        "description": "the complete content of the file"
                    }
                },
                "required": ["path", "content"]
            }),
        },
        ToolDef {
            name: "file_edit".to_string(),
            read_only_hint: None,
            description: "Replaces an EXACT snippet of a file (old_string \
-> new_string). old_string must match exactly once in the file (with \
the right indentation); if it appears several times, add more context to the \
surrounding lines or use replace_all=true. Read the file first (file_read) \
to have the exact text. Never include the 'N: ' line prefix from \
file_read in old_string/new_string."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "the file path"
                    },
                    "old_string": {
                        "type": "string",
                        "description": "the exact text to replace"
                    },
                    "new_string": {
                        "type": "string",
                        "description": "the text that goes in its place"
                    },
                    "replace_all": {
                        "type": "boolean",
                        "description": "true = replace ALL occurrences (default false)"
                    }
                },
                "required": ["path", "old_string", "new_string"]
            }),
        },
        ToolDef {
            name: "file_search".to_string(),
            read_only_hint: Some(true),
            description: "Searches for a text (substring, case-insensitive) in a file or in \
all the files of a directory and returns \
'path:line: text'. Empty 'path' = the user's CWD. Use to find \
where something is defined/used."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": {
                        "type": "string",
                        "description": "the text to search for"
                    },
                    "path": {
                        "type": "string",
                        "description": "the file or directory (empty = user's CWD)"
                    }
                },
                "required": ["pattern"]
            }),
        },
        ToolDef {
            name: "file_glob".to_string(),
            read_only_hint: Some(true),
            description: "Lists the paths that match a \
glob pattern (* = any sequence, ** = any directory, ? = one char) \
relative to the user's CWD. Ex.: 'src/**/*.rs'. Use to discover which \
files exist before reading."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "pattern": {
                        "type": "string",
                        "description": "the glob pattern (ex.: 'src/**/*.rs')"
                    }
                },
                "required": ["pattern"]
            }),
        },
        // 5.10 (A3): the shell as a tool — the agent executes
        // commands (git, cargo, ...) in the user's CWD. Authorization
        // is the policy: allowlisted commands run; the rest ASKS
        // the user (yes/no/always) before running
        ToolDef {
            name: "run".to_string(),
            read_only_hint: None,
            description: "Executes a command in the user's shell (in their \
CWD) and returns the output (head+tail). Use for git, cargo, builds, \
tests, and any terminal command. Commands outside the allowlist \
ask the user for authorization before running; if the user refuses, adapt the \
strategy (do not insist on the same command). Use NON-interactive \
commands (explicit flags like -m or -y): a command that asks \
for confirmation gets blocked and is cut at 120s. git: avoid commands \
that rebase/open an editor; the user may have uncommitted changes \
— never run git reset --hard / git checkout -- without an explicit \
request. background=true for long commands (builds, full \
tests): the command keeps running in the background and you can \
continue; check with process_check and stop with \
process_kill."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "cmd": {
                        "type": "string",
                        "description": "the full command line"
                    },
                    "background": {
                        "type": "boolean",
                        "description": "true = launch in the background \
(long commands: builds, tests) and continue; no id is returned, \
check later with process_check (default false)"
                    }
                },
                "required": ["cmd"]
            }),
        },
        // 5.12 (P1.1): background processes (launched by
        // run with background=true) - query the state/output
        // and kill
        ToolDef {
            name: "process_check".to_string(),
            read_only_hint: Some(true),
            description: "Checks the processes you launched in \
the background (run with background=true). Without 'id' returns the \
table (id, state, pid, command); with 'id' returns the state and the \
captured output (it arrives live: a build in progress already shows what it \
has already produced). Use to follow long builds/tests without \
blocking."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "the process id (ex.: 'proc-1'); \
omit = the table of all"
                    }
                }
            }),
        },
        ToolDef {
            name: "process_kill".to_string(),
            read_only_hint: None,
            description: "Kills a background process by id \
(process_check without id to see the ids). Use when the build/test \
stalled or the user asked to stop."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "the process id (ex.: 'proc-1')"
                    }
                },
                "required": ["id"]
            }),
        },
        // 5.12 (P1.2): the conversation plan (visible to the user in
        // a block on screen; the model creates/updates it)
        ToolDef {
            name: "todo".to_string(),
            read_only_hint: None,
            description: "The conversation's work plan (the user sees \
it in a block on the screen). Tasks with more than 3 steps: create the plan \
BEFORE starting (all 'pending') and keep updating: 1 step \
'in_progress' at a time; 'done' only after verified with a \
tool (build/test/re-read). Always send the COMPLETE list (the \
call replaces the previous one); empty list = clear the plan."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "tasks": {
                        "type": "array",
                        "description": "the COMPLETE list of the plan (replaces the previous one); empty = clear",
                        "items": {
                            "type": "object",
                            "properties": {
                                "text": {
                                    "type": "string",
                                    "description": "the step (short: what to do)"
                                },
                                "state": {
                                    "type": "string",
                                    "enum": ["pending", "in_progress", "done"],
                                    "description": "the state of the step"
                                }
                            },
                            "required": ["text", "state"]
                        }
                    }
                },
                "required": ["tasks"]
            }),
        },
        // 5.12 (P1.4): the sub-agent (opencode's task tool) —
        // the isolated work comes back as a small summary; the main
        // conversation's context stays clean
        ToolDef {
            name: "task".to_string(),
            read_only_hint: None,
            description: "Launches a sub-agent: a CHILD conversation, \
isolated from the main conversation, that executes the request and returns \
a concise summary. Use when the task would spend a lot of context \
(exploring a large repo, mapping/searching across various \
files/modules) or when the sub-task is isolated (testing \
something, summarizing a module). Types: 'explore' (read-only: \
file_read, file_search, file_glob, web_fetch; \
fast) and 'general' (coding: read, write, edit, run only \
the allowed commands, web, memory). Up to 4 in parallel. The \
request must be AUTONOMOUS: the sub-agent does NOT see the \
main conversation — give it everything it needs (paths, context, what to \
return). The 'model' argument is OPTIONAL: when you have a clear reason a \
specific model fits this sub-task (e.g. a free fast model for a simple \
search, a strong one for heavy reasoning), set it; otherwise LEAVE IT \
OUT and the router picks the best model for the sub-agent type from the \
measured metrics (free first, quality/cost, the user's verdicts) — never \
guess a model id you do not know".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "request": {
                        "type": "string",
                        "description": "the complete and autonomous request (the sub-agent does not see the conversation)"
                    },
                    "type": {
                        "type": "string",
                        "enum": ["explore", "general"],
                        "description": "explore = read-only (search/map); general = coding (read/edit/run the allowed)"
                    },
                    "model": {
                        "type": "string",
                        "description": "OPTIONAL: the model for this sub-agent (a known id from the catalog, e.g. 'qwen-3.8-27b' or 'copilot/auto'). Omit it and the router picks the best model for the sub-agent type from the measured metrics"
                    }
                },
                "required": ["request", "type"]
            }),
        },
        // 5.16n: the model registers the BEHAVIOR RULE the user
        // asked it to keep (a promise, a prohibition). MEASURED:
        // the model answered "I cannot store behavior rules in my
        // own system" (the lifecycle proposed->approved->RULES
        // already existed in 4.5; the model was missing the door)
        ToolDef {
            name: "gate_add".to_string(),
            read_only_hint: None,
            description: "Registers a BEHAVIOR RULE the user asked you to \
keep — a promise or a prohibition ('never lie to me', 'always \
answer in Portuguese'). The rule is born PROPOSED: it becomes \
binding only when the USER approves it (the command: \
nous gate-approve <id>). Use it whenever the user asks you to \
keep a promise, a rule or a prohibition: NEVER claim you cannot \
store or keep a rule — this tool exists for exactly that. After \
recording, tell the user the id, the approval command, and that \
the rule is not binding until approved."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "text": {
                        "type": "string",
                        "description": "the rule in one short imperative sentence (in the user's language)"
                    }
                },
                "required": ["text"]
            }),
        },
        // 5.16n: the model records DURABLE information the user
        // told it (MEASURED: the model tried a nonexistent
        // 'memory_record' and claimed it cannot write to memory —
        // only memory_search existed). The record is born doxa
        // (unverified: a candidate, not truth; the user confirms
        // it with set-status or the consolidation verifies it)
        ToolDef {
            name: "memory_record".to_string(),
            read_only_hint: None,
            description: "Records durable information in the user's memory \
(the graph): a fact the user told you, a preference, a decision — \
anything that must survive this conversation ('remember that...', \
'my server is in...'). The record is born unverified (doxa): a \
candidate, not confirmed truth. Use it when the user gives durable \
information; do NOT use it for transient instructions of this \
conversation (they already live in the session). One short record \
per call; call again for each distinct fact."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "text": {
                        "type": "string",
                        "description": "the record in one short sentence (in the user's language)"
                    },
                    "tipo": {
                        "type": "string",
                        "enum": ["fact", "preference", "decision", "lesson", "cost", "idiom"],
                        "description": "the kind of record (default: fact). 'idiom' records how THIS user says things (a phrase and what it means) — use it when the user clarifies the meaning of a request you did not fully understand"
                    }
                },
                "required": ["text"]
            }),
        },
        // 5.16t: the scheduled tasks — the user asked for the long-
        // duration work ("fica atento ao meu inbox e avisa-me").
        // The daemon (always alive) runs the task on its own: the
        // model's job is to CREATE it (this tool) and, while a task
        // runs, to ALERT (notify). Zero vocabulary in the prompt:
        // the actions are the calls
        ToolDef {
            name: "schedule_task".to_string(),
            read_only_hint: None,
            description: "Schedules a RECURRING task that the daemon runs on its own (it survives the window closed and the restarts). Use when the user asks for something that happens AGAIN and AGAIN or to WATCH something ('fica atento ao ...', 'avisa-me a cada ...', 'todos os dias as ...'). 'texto' is the instruction sent on EVERY run: write it complete by itself, in the user's language (the run has no other context than the previous runs of this SAME task). 'frequencia' is 'a cada 15 min', 'a cada 2 h' or 'diario 09:00'. After creating it, confirm in 1 sentence (the id is in the result; the user stops it with the command `tarefa parar <id>`)."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "texto": {
                        "type": "string",
                        "description": "the instruction of each run (complete by itself, in the user's language)"
                    },
                    "frequencia": {
                        "type": "string",
                        "description": "'a cada 15 min', 'a cada 2 h' or 'diario 09:00' (the Portuguese forms; the English ones are accepted too)"
                    }
                },
                "required": ["texto", "frequencia"]
            }),
        },
        // 5.16t: the alert — while a SCHEDULED TASK runs, this is
        // how the model reaches the user: the daemon enqueues the
        // message (the TUI's panel shows it when open; when the
        // TUI is closed a page opens in the browser). The signal is
        // the call itself — never write "I will alert you later":
        // either the alert happens now (the call) or it does not
        ToolDef {
            name: "notify".to_string(),
            read_only_hint: None,
            description: "Sends an ALERT to the user (the TUI's status panel while it is open, a page in the browser otherwise). Use while RUNNING A SCHEDULED TASK when something needs the user's attention (a new email arrived, a failure, a value out of the range, the thing to check is done). The message is SHORT and COMPLETE: it is read without the conversation. Do not use it for normal chat replies (the answer already reaches the user). With 'para' set (5.47), the message goes through the NAMED channel instead ([notify.target] of the config: a contact on Telegram, WhatsApp, ... — the user asked for it: 'envia isso para o Antonio por telegram')."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "mensagem": {
                        "type": "string",
                        "description": "the alert's text (short and complete, in the user's language)"
                    },
                    "para": {
                        "type": "string",
                        "description": "optional: the channel's NAME to send the message to (a [notify.target] of the config, or 'default' = the house's own [notify] channel — the user's telegram/webhook; on an unknown name the error lists the configured ones). When set the panel does NOT get the alert — the message goes to the contact only"
                    },
                    "destino": {
                        "type": "string",
                        "description": "optional: the recipient's ADDRESS when the channel's payload uses {destino} (a Telegram chat_id, a phone number in international format, ...). The user gives it in the message ('para o +351912345678') or it comes from the taught contacts (the graph). Without it a {destino} channel refuses the send"
                    }
                },
                "required": ["mensagem"]
            }),
        },
        // 5.17: the finances (the user's money). read_pdf is the
        // model's eyes on any PDF (the statements, the contracts);
        // the fin_* tools are the model's hands on the tabular
        // layer (the code parses and stores; the model classifies
        // the first time and then TEACHES the rules)
        ToolDef {
            name: "read_pdf".to_string(),
            read_only_hint: Some(true),
            description: "Extracts the TEXT of a PDF file (bank statements, contracts, invoices, any document). Use when you need to READ a .pdf; the path may be absolute. The result is capped (long statements are cut at the end). To IMPORT a statement's lines into the finances use fin_ingest (it stores everything in the database); use this tool to read the document with your own eyes."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "the path of the .pdf file (absolute or relative to the working directory)"
                    }
                },
                "required": ["path"]
            }),
        },
        ToolDef {
            name: "fin_ingest".to_string(),
            read_only_hint: None,
            description: "Imports a BANK STATEMENT (a .pdf) into the financial database: the code recognizes the lines (date, description, amount, balance) and stores them; importing the same file again never creates duplicates. Use when the user gives you a statement to register (a checking account or a credit card). The result lists the lines WITHOUT a category: classify them with fin_set_category (the ids are in the result) and, for the recurring merchants, teach the system with fin_rule_add (a description's fragment, e.g. 'continente') so the NEXT statements classify themselves."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "caminho": {
                        "type": "string",
                        "description": "the path of the statement's .pdf file"
                    },
                    "conta": {
                        "type": "string",
                        "description": "the account's name (created if it does not exist yet, e.g. 'Santander')"
                    },
                    "tipo": {
                        "type": "string",
                        "enum": ["conta", "cartao"],
                        "description": "the account's type: 'conta' (checking) or 'cartao' (credit card)"
                    },
                    "iban": {
                        "type": "string",
                        "description": "the account's IBAN, when the statement shows it (optional, first import only)"
                    }
                },
                "required": ["caminho", "conta", "tipo"]
            }),
        },
        ToolDef {
            name: "fin_add".to_string(),
            read_only_hint: None,
            description: "Registers ONE financial line by hand (a payment the statement's parse did not see, a line you read with read_pdf, a manual entry the user asked for). Use as the fallback when fin_ingest did not capture a line. The amount is in CENTS (15.30 EUR = 1530; a debit/expense is negative)."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "conta": { "type": "string", "description": "the account's name" },
                    "tipo": { "type": "string", "enum": ["conta", "cartao"], "description": "the account's type" },
                    "data": { "type": "string", "description": "the line's date, YYYY-MM-DD" },
                    "descricao": { "type": "string", "description": "what it was (as in the document)" },
                    "montante": { "type": "integer", "description": "the amount in CENTS (negative = a debit/an expense)" },
                    "categoria": { "type": "string", "description": "the category's name, when known (optional)" }
                },
                "required": ["conta", "tipo", "data", "descricao", "montante"]
            }),
        },
        ToolDef {
            name: "fin_list".to_string(),
            read_only_hint: Some(true),
            description: "Lists the registered financial lines (filter by account, month YYYY-MM or category — all optional) with the period's totals and the existing categories. Use when the user asks about their expenses, their month, a merchant or a category."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "conta": { "type": "string", "description": "filter by the account's name (optional)" },
                    "mes": { "type": "string", "description": "filter by the month, YYYY-MM (optional)" },
                    "categoria": { "type": "string", "description": "filter by the category's name (optional)" }
                }
            }),
        },
        ToolDef {
            name: "fin_set_category".to_string(),
            read_only_hint: None,
            description: "Assigns a category to lines (by their ids, the ones fin_ingest and fin_list return). Use to classify the lines that arrived WITHOUT a category (fin_ingest's result lists them). One call per category group: pass ALL the ids that belong to the same category."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "ids": { "type": "array", "items": { "type": "integer" }, "description": "the lines' ids" },
                    "categoria": { "type": "string", "description": "the category's name (created if new, e.g. 'Mercados', 'Energia', 'Salario')" },
                    "tipo": { "type": "string", "enum": ["receita", "despesa"], "description": "the category's type" }
                },
                "required": ["ids", "categoria", "tipo"]
            }),
        },
        ToolDef {
            name: "fin_rule_add".to_string(),
            read_only_hint: None,
            description: "Teaches the system a CLASSIFICATION RULE: a description containing the pattern (a lowercase fragment, e.g. 'continente', 'mb way', 'edp') receives the category on the NEXT imports — the next statements classify themselves without your help. Use after classifying a recurring merchant, so the user does not classify it again."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "padrao": { "type": "string", "description": "a fragment of the description, lowercase (e.g. 'continente')" },
                    "categoria": { "type": "string", "description": "the category's name" },
                    "tipo": { "type": "string", "enum": ["receita", "despesa"], "description": "the category's type" },
                    "conta": { "type": "string", "description": "restrict the rule to one account's name (optional; without it the rule applies to all)" }
                },
                "required": ["padrao", "categoria", "tipo"]
            }),
        },
        ToolDef {
            name: "fin_accounts".to_string(),
            read_only_hint: Some(true),
            description: "Lists the registered financial accounts (checking, credit card, loan) with how many lines each has. Use when the user asks which accounts exist, or before an import to confirm the account's name."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {}
            }),
        },
        // 5.17d: the credits (the loans). The statement's layout is
        // FREE (key-value, table, other — each bank writes its own),
        // so the model READS the pdf (read_pdf) and calls
        // fin_credit_set with what it saw; the code stores the
        // contract's state + the monthly snapshots and compares the
        // balance with the previous statement
        ToolDef {
            name: "fin_credit_set".to_string(),
            read_only_hint: None,
            description: "Registers or updates a CREDIT (a loan: car, house, personal) from its statement. First read the statement's pdf with read_pdf, then call this with what you saw: the institution, the current balance, the monthly installment, the rate, the next due date, the contract end — and, when the statement shows them, the statement's date plus the amount paid and amortized in the period (the monthly snapshot; the history is what makes the amortization curve). Amounts are in CENTS (153.81 EUR = 15381). The same statement imported again never duplicates (upsert). If the user has several credits of the same bank, pass the contract's number."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "instituicao": { "type": "string", "description": "the bank/institution's name (e.g. 'Credibom')" },
                    "contrato": { "type": "string", "description": "the contract's number, when the statement shows it (disambiguates several credits of the same bank)" },
                    "produto": { "type": "string", "description": "the product, when shown (e.g. 'credito automovel', 'credito habitação')" },
                    "saldo": { "type": "integer", "description": "the current balance (what is still owed), in CENTS" },
                    "prestacao": { "type": "integer", "description": "the monthly installment, in CENTS" },
                    "taxa": { "type": "string", "description": "the rate, as shown (e.g. 'TAN 8.3%')" },
                    "vencimento": { "type": "string", "description": "the next installment's due date, YYYY-MM-DD" },
                    "fim_contrato": { "type": "string", "description": "the contract's end date, YYYY-MM-DD" },
                    "data_extrato": { "type": "string", "description": "the statement's date, YYYY-MM-DD (when shown: it registers the monthly snapshot)" },
                    "pago": { "type": "integer", "description": "the amount paid in the period, in CENTS (when the statement shows it)" },
                    "amortizado": { "type": "integer", "description": "the amount amortized in the period, in CENTS (when the statement shows it)" }
                },
                "required": ["instituicao", "saldo", "prestacao"]
            }),
        },
        ToolDef {
            name: "fin_credit_list".to_string(),
            read_only_hint: Some(true),
            description: "Lists the registered credits (loans): each contract's current balance, installment, rate, next due date, contract end, the last statement and the total owed. Use when the user asks what they owe, about a loan or an installment."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {}
            }),
        },
        // 5.17e: the budget (the monthly plan per category) + the
        // report (the CODE computes the plan vs real, the incomes,
        // the expenses, the credits; the daemon renders the HTML and
        // opens it in the browser)
        ToolDef {
            name: "fin_budget_set".to_string(),
            read_only_hint: None,
            description: "Sets the MONTHLY BUDGET (the plan) of a category: how much the user wants to spend on it in a month (e.g. 'Mercados' 400 EUR). Use when the user says they want to plan/limit a monthly spending ('o meu orcamento de mercados e 400 por mes'). Setting it again changes the value (upsert). The month is YYYY-MM (when the user does not say, use the current month)."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "mes": { "type": "string", "description": "the month, YYYY-MM (default in practice: the current month)" },
                    "categoria": { "type": "string", "description": "the category's name (created if new, e.g. 'Mercados', 'Energia')" },
                    "valor": { "type": "integer", "description": "the planned amount for the month, in CENTS (400.00 EUR = 40000)" }
                },
                "required": ["mes", "categoria", "valor"]
            }),
        },
        // 5.21: the CONTRACTED values — the standing monthly values
        // that enter the budget automatically (the rent, the ATL,
        // the utilities). A value that varies (the bill) is set
        // WITHOUT 'valor': the plan follows the real (the code's
        // average of the last months)
        ToolDef {
            name: "fin_recorrente_set".to_string(),
            read_only_hint: None,
            description: "Registers a CONTRACTED / recurring monthly value that enters the budget AUTOMATICALLY (the rent, the child's ATL, the utilities, the sports): from 'desde' (YYYY-MM) until 'ate' (YYYY-MM, optional = open) the category's plan includes this value. Use when the user tells you a standing value and its change ('a renda vai ser 656 a partir de janeiro' = a NEW row from 2027-01; 'o ATL passa a ser 132' = a new row from that month, and the old one should get an 'ate'). WITH 'valor' (cents): the fixed amount. WITHOUT 'valor': the value FOLLOWS the real (the bill varies — the plan is the code's average of the last months with movement). Setting the same nome+desde+ate again changes it (upsert)."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "nome": { "type": "string", "description": "a short name for the standing value (e.g. 'Renda', 'ATL', 'Luz')" },
                    "categoria": { "type": "string", "description": "the category's name (created if new, e.g. 'Renda', 'Energia')" },
                    "valor": { "type": "integer", "description": "the fixed amount in CENTS (656.00 EUR = 65600). ABSENT when the value follows the real (the varying bills)" },
                    "desde": { "type": "string", "description": "the first month the value is active, YYYY-MM" },
                    "ate": { "type": "string", "description": "the last month the value is active, YYYY-MM (absent = open)" },
                    "nota": { "type": "string", "description": "an optional note (e.g. 'mudanca de casa')" }
                },
                "required": ["nome", "categoria", "desde"]
            }),
        },
        ToolDef {
            name: "fin_report".to_string(),
            read_only_hint: Some(true),
            description: "Generates the month's financial report for the chat canvas. Data comes from the financial database; never invent missing amounts. Use when the user asks for a monthly report or financial review. The optional month is YYYY-MM."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "mes": { "type": "string", "description": "the month, YYYY-MM (optional; without it the current month)" }
                }
            }),
        },
        // 5.22 (the generic page builder): the model's door to the
        // page's REQUIREMENTS (the house's knowledge of the spec, in
        // the graph — never hardcoded). The model reads it before it
        // builds the page of that kind
        ToolDef {
            name: "page_requirements".to_string(),
            read_only_hint: Some(true),
            description: "Reads the INSTRUCTIONS of a page kind (its file data/templates/<tipo>/<tipo>.md): what the page shows, its data and its display rules. Call it BEFORE you build, change or summarize a page of that kind (with the financial report, tipo 'relatorio_financeiro', before fin_report)."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "tipo": { "type": "string", "description": "the page's kind (e.g. 'relatorio_financeiro')" }
                },
                "required": ["tipo"]
            }),
        },
        // 5.38: the PAGES are files (data/templates/<tipo>/: the
        // template, the data sources, the instructions). These tools
        // let the assistant read, change, create and show them on the
        // user's request — no code change, no restart
        // 5.38: a category's month rule (the effective month)
        ToolDef {
            name: "fin_category_set".to_string(),
            read_only_hint: None,
            description: "Sets a category's month rule: from which day of the month its movements count for the NEXT month (e.g. the salary that arrives at the end of the month counts for the next one: mes_seguinte_dia 25). Without mes_seguinte_dia the rule is removed (the calendar month). All the reports follow it at once.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "categoria": { "type": "string", "description": "the category's name (e.g. 'Salario')" },
                    "mes_seguinte_dia": { "type": "integer", "description": "the day (1-31) from which a movement counts for the next month; absent = remove the rule" }
                },
                "required": ["categoria"]
            }),
        },
        ToolDef {
            name: "page_get".to_string(),
            read_only_hint: Some(true),
            description: "Lists the pages, or reads one file of a page. A page is a folder data/templates/<tipo>/ with <tipo>.html (the template: Jinja syntax; display filters |eur |data_pt |mes_pt |dia and the test 'is negative'), <tipo>.toml (its data sources: named sources such as fin.report, or read-only sql on the database) and <tipo>.md (its instructions). Without 'tipo': the list. Long files come in parts: pass 'part' (0-based) to read the next ones. Read a file BEFORE you change it.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "tipo": { "type": "string", "description": "the page's name (e.g. 'relatorio_financeiro'); absent = list the pages" },
                    "file": { "type": "string", "enum": ["html", "md", "toml"], "description": "which file (default md)" },
                    "part": { "type": "integer", "description": "the part to read, 0-based (default 0)" }
                }
            }),
        },
        ToolDef {
            name: "page_edit".to_string(),
            read_only_hint: None,
            description: "Changes a page's file by replacing ONE exact piece of text ('old', copied from page_get, with enough context to be unique) with 'new'. The result is validated before it is saved (a template must render with the page's data; a toml must parse) and the previous version is kept. Use for any change the user asks for in a page: layout, columns, formats, sections, texts, data sources. Never put computed money in a template: money comes from the data sources.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "tipo": { "type": "string", "description": "the page's name" },
                    "file": { "type": "string", "enum": ["html", "md", "toml"] },
                    "old": { "type": "string", "description": "the exact text to replace (unique in the file)" },
                    "new": { "type": "string", "description": "the replacement" }
                },
                "required": ["tipo", "file", "old", "new"]
            }),
        },
        ToolDef {
            name: "page_set".to_string(),
            read_only_hint: None,
            description: "Writes a page's whole file (creates a new page, or replaces a file). Validated before it is saved; the previous version is kept. For a NEW page write its toml (data sources) first, then its html, then its md (the instructions). For a small change prefer page_edit.".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "tipo": { "type": "string", "description": "the page's name (letters, digits, '_', '-')" },
                    "file": { "type": "string", "enum": ["html", "md", "toml"] },
                    "content": { "type": "string", "description": "the file's full content" }
                },
                "required": ["tipo", "file", "content"]
            }),
        },
        ToolDef {
            name: "page_show".to_string(),
            read_only_hint: None,
            description: "Renders a page and shows it to the user in the chat's canvas (never write its url or path). 'params' are the page's parameters (e.g. {\"mes\": \"2026-12\"}).".to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "tipo": { "type": "string", "description": "the page's name" },
                    "params": { "type": "object", "description": "the page's parameters (strings)" }
                },
                "required": ["tipo"]
            }),
        },
        // 5.17.3: the bank's automatic door (Enable Banking, PSD2) —
        // the accounts' transactions and balances fetched from the
        // bank and stored (idempotent). The sync also runs by itself
        // (the scheduler); this tool is the user's door (link +
        // on-demand sync)
        ToolDef {
            name: "fin_sync".to_string(),
            read_only_hint: None,
            description: "The BANK'S door (Enable Banking, PSD2): fetches the linked accounts' transactions and balances from the bank and stores them in the financial database (the learned rules classify them; re-syncing never duplicates). WITHOUT the 'codigo' argument: if the bank is not linked yet it opens the bank's approval page in the browser and returns the instructions (the user logs in at the bank and approves; the browser then lands on a page with a one-time code that the user gives you); if it is already linked it runs a sync NOW. WITH the 'aspsp' argument (the bank's name, e.g. 'Santander'): used when several banks are available and the user chooses one. WITH the 'codigo' argument (the one-time code the user gives you after approving): it finishes the link and runs the first sync. Use when the user asks to link the bank ('liga o banco'), to sync the bank ('sincroniza o banco', 'busca os meus movimentos bancarios'), when they choose the bank among several, or when they give you the bank's code. The bank syncs by itself periodically; use this tool for the link and for an on-demand sync."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "codigo": { "type": "string", "description": "the one-time code the user gives you after approving at the bank (ONLY for the link's 2nd step; absent for a normal sync)" },
                    "aspsp": { "type": "string", "description": "the bank's name when several are available and the user chooses one (e.g. 'Santander'); absent for a normal sync or the code's step" }
                }
            }),
        },
        // 5.17.7: the EMAIL's attachments — the mail server's tools
        // return only the metadata (name + MIME; MEASURED: no byte
        // stream). The house closes the gap: the code downloads
        // the file and the model reads it with read_pdf
        ToolDef {
            name: "mail_download".to_string(),
            read_only_hint: None,
            description: "Downloads the ATTACHMENTS of an email message (a .pdf statement, an invoice, any file) into the house's data folder and returns each file's path. Use when an email you found has an attachment you need to READ: the email's tools alone cannot do this (they return only the attachment's name and type, no content). Call it with the message's id or the thread's id, then read the downloaded file with read_pdf and act on what it says."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "messageId": { "type": "string", "description": "the message's id (the one the email's tools returned, e.g. in get_message)" },
                    "threadId": { "type": "string", "description": "the thread's id, when only the thread is at hand (the thread's first message is used)" },
                    "servidor": { "type": "string", "description": "the mail server's name in the config (default: 'gmail')" }
                }
            }),
        },
        // 5.53: the daemon's SELF-UPDATE — the user's "I only want to
        // use the nous to improve the nous". Rebuilds the daemon from
        // the source ([self_update] src), deploys it with a BACKUP of
        // the running binary, probes /health, and ROLLS BACK
        // automatically if the new daemon never comes up. The build
        // goes through the SAME shell authorization as the `run` tool
        // (the user must approve a `cargo` outside the allowlist). No
        // arguments: the source dir and the port come from the config
        ToolDef {
            name: "self_update".to_string(),
            read_only_hint: None,
            description: "Rebuilds and RESTARTS the daemon from its own source, so the user can ask the Nous to change its own Rust code and see it live — no external editor. Steps: cargo build --release in the config's [self_update] src (the build asks the user for authorization, exactly like a shell command), back up the running binary to the data dir, deploy the new one, re-launch the daemon, probe /health. If the new daemon does not come up healthy, it ROLLS BACK to the previous binary automatically (the house never ends dead). Use when the user asks to update, rebuild, deploy, or restart the Nous after a code change ('actualiza o nous', 'recompila', 'faze o deploy do nosso novo codigo', 'reinicia com o novo binario'). It takes no arguments: the source dir and the port come from the config."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {}
            }),
        },
        // 5.53: the PLUGIN RELOAD — re-discovers, re-compiles, and
        // re-loads all the plugins in data/plugins/. The user (or the
        // Nous itself, in the auto-improvement loop) can create a
        // plugin crate in data/plugins/<name>/ and call this tool to
        // activate it WITHOUT restarting the daemon. Fail-soft: a
        // plugin that fails to build or load is logged and left out
        // (the house never falls). Takes no arguments
        ToolDef {
            name: "plugin_reload".to_string(),
            read_only_hint: None,
            description: "Re-discovers, re-compiles, and re-loads all the CODE PLUGINS in data/plugins/ WITHOUT restarting the daemon. Use after creating or editing a plugin crate (a Rust dylib in data/plugins/<name>/ with a Cargo.toml + src/lib.rs that exports the nous_plugin_vtable symbol). The core compiles each plugin (cargo build --release), loads it (libloading), and registers its tools. A plugin that fails to build or load is logged and left out (fail-soft). Returns the names of the plugins that loaded and the reasons for the ones that failed. It takes no arguments."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": {}
            }),
        },
    ]
}

/// 5.9: sanitize the SVG the model sends to the canvas (pure,
/// testable). REJECTS (does not try to "repair") anything that can do
/// more than draw: scripts, event handlers (on*=), URLs
/// javascript:, and external references (http/https in a drawing
/// is not legitimate art). Rejected = error in text for the model
/// (the loop continues; the model can send a clean SVG).
pub fn sanitize_svg(svg: &str) -> Result<String, String> {
    let s = svg.trim();
    if s.is_empty() {
        return Err("empty svg: write the complete <svg> element".to_string());
    }
    if s.chars().count() > CANVAS_SVG_MAX {
        return Err(format!(
            "svg over the cap ({CANVAS_SVG_MAX} chars) — simplify the drawing"
        ));
    }
    let low = s.to_lowercase();
    const BANNED: &[&str] = &[
        "<script",
        "javascript:",
        "vbscript:",
        "<iframe",
        "<object",
        "<embed",
        "<form",
        "<link",
        "<meta",
        "<import",
        "http://",
        "https://",
    ];
    for b in BANNED {
        if low.contains(b) {
            return Err(format!("content not allowed in the svg: {b}"));
        }
    }
    if has_on_handler(&low) {
        return Err("event handler (on*=) not allowed in the svg".to_string());
    }
    Ok(s.to_string())
}

/// scans for event handlers (onerror=, onclick =,
/// ...): "on" preceded by a separator (space or <) and followed by
/// lowercase letters and '='. A false positive (text with "on =")
/// is rejected on the safe side: the canvas only draws
fn has_on_handler(s: &str) -> bool {
    let ch: Vec<char> = s.chars().collect();
    let n = ch.len();
    let mut i = 0;
    while i + 2 < n {
        if ch[i] == 'o'
            && ch[i + 1] == 'n'
            && (i == 0 || ch[i - 1] == ' ' || ch[i - 1] == '<')
        {
            let mut j = i + 2;
            while j < n && ch[j].is_ascii_lowercase() {
                j += 1;
            }
            if j > i + 2 {
                let mut k = j;
                while k < n && ch[k] == ' ' {
                    k += 1;
                }
                if k < n && ch[k] == '=' {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

/// 5.7: the fingerprint of the ACTIVE tools list (enters the
/// anscache fingerprint: the set of tools changes
/// without the claims changing — the same lesson as the prompt bridges:
/// everything that is part of prompt generation must invalidate the
/// cache).
pub fn tool_list_hash(defs: &[J]) -> String {
    let mut names: Vec<String> = defs
        .iter()
        .filter_map(|d| {
            d.get("function")
                .and_then(|f| f.get("name"))
                .and_then(|n| n.as_str())
                .map(|s| s.to_string())
        })
        .collect();
    names.sort();
    let mut h = Sha256::new();
    h.update(names.join("\n").as_bytes());
    let d = h.finalize();
    format!("{:02x}{:02x}{:02x}{:02x}", d[0], d[1], d[2], d[3])
}

/// a capped tool result. 5.10 (learning from codex):
/// truncate the MIDDLE, not the tail — the head (70%) keeps the start
/// (context: headers, the first part of the file) and the tail
/// (30%) keeps the end (the conclusion, the error, the last result).
/// The marker is explicit: the model knows there is omitted material
/// and can ask for the rest (read with offset/limit, web <url>)
pub fn truncate_result(s: &str) -> String {
    let total = s.chars().count();
    if total <= TOOL_RESULT_CAP {
        return s.to_string();
    }
    let ch: Vec<char> = s.chars().collect();
    let head = (TOOL_RESULT_CAP * 7) / 10;
    let tail = TOOL_RESULT_CAP - head;
    let omitted = total - head - tail;
    let mut out: String = ch[..head].iter().collect();
    out.push_str(&format!("\n[{} chars omitidos no meio]\n", omitted));
    out.extend(ch[total - tail..].iter());
    out
}

/// the HTTP client of web_fetch (one per process; 30s timeout; the
/// user_agent is the same as /v1/web — the personal memory, declared)
fn http() -> &'static reqwest::blocking::Client {
    static CLIENT: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent("Mozilla/5.0 (compatible; nous; memoria pessoal)")
            .build()
            .expect("web_fetch: criar cliente HTTP")
    })
}

/// fetches a page and returns the extracted text (the same extractor
/// as /v1/web — one single path for "web to memory"). The error is
/// a String: the loop returns it to the model in text (the model can
/// try another URL).
pub fn web_fetch(url: &str) -> Result<String, String> {
    let url = url.trim();
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return Err(format!(
            "invalid url (it must start with http:// or https://): {url}"
        ));
    }
    let resp = http()
        .get(url)
        .send()
        .map_err(|e| format!("fetch: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("http: status {} on the server", resp.status().as_u16()));
    }
    if let Some(cl) = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok())
    {
        if cl > WEB_FETCH_MAX_BYTES {
            return Err("page over the cap (5 MB)".to_string());
        }
    }
    let bytes = resp.bytes().map_err(|e| format!("fetch: {e}"))?;
    if bytes.len() > WEB_FETCH_MAX_BYTES {
        return Err("page over the cap (5 MB)".to_string());
    }
    let text = crate::daemon::extract_html_text(&String::from_utf8_lossy(&bytes));
    let text: String = text.chars().take(WEB_FETCH_CAP).collect();
    if text.trim().is_empty() {
        // 5.12 (P2.6): no text = orientation (the next step, not
        // the end of the line)
        return Err(
            "no extractable text on the page (JS only?). Try another URL \
(or the www version) or search the fact in memory (memory_search)"
                .to_string(),
        );
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_defs_has_all_and_valid_shape() {
        let defs = builtin_defs();
        // web_fetch + memory_search + memory_record + canvas_draw +
        // the 5 file tools (read/write/edit/search/glob) + run +
        // process_check + process_kill + todo + task + gate_add +
        // schedule_task + notify (5.16t)
        // 5.17: +7 (read_pdf + the six fin_ tools)
        // 5.17d: +2 (fin_credit_set + fin_credit_list)
        // 5.17e: +2 (fin_budget_set + fin_report)
        // 5.17.3: +1 (fin_sync — the bank's door, Enable Banking)
        // 5.17.7: +1 (mail_download — the email's attachments)
        // 5.21: +1 (fin_recorrente_set — the contracted values)
        // 5.22: +1 (page_requirements — the generic page builder's
        // requirements' door, in the graph)
        // 5.38: +4 (page_get, page_edit, page_set, page_show)
        // + 1 (fin_category_set — a category's month rule)
        // 5.42: +2 (canvas_image — the real image's door;
        // code_index — the deep code index's door)
        // 5.53: +1 (self_update — the daemon's rebuild + rollback)
        // 5.53: +1 (plugin_reload — the plugins' re-discover + reload)
        assert_eq!(defs.len(), 41);
        let v = defs[0].to_ollama();
        assert_eq!(v["type"], "function");
        assert_eq!(v["function"]["name"], "web_fetch");
        assert!(v["function"]["parameters"].is_object());
        let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
        for n in [
            "memory_search",
            "memory_record",
            "canvas_draw",
            "file_read",
            "file_write",
            "file_edit",
            "file_search",
            "file_glob",
            "run",
            "process_check",
            "process_kill",
            "todo",
            "task",
            "gate_add",
            "schedule_task",
            "notify",
            "read_pdf",
            "fin_ingest",
            "fin_add",
            "fin_list",
            "fin_set_category",
            "fin_rule_add",
            "fin_accounts",
            "fin_credit_set",
            "fin_credit_list",
            "fin_budget_set",
            "fin_recorrente_set",
            "fin_report",
            "fin_sync",
            "page_requirements",
            "mail_download",
            "canvas_image",
            "code_index",
            "self_update",
            "plugin_reload",
        ] {
            assert!(names.contains(&n), "missing tool {n}");
        }
    }

    #[test]
    fn sanitize_svg_accepts_clean_drawing() {
        let svg = "<svg width=\"100\" height=\"100\"><circle cx=\"50\" \
cy=\"50\" r=\"40\" fill=\"red\"/><path d=\"M10 80 Q50 95 90 80\" \
stroke=\"blue\" fill=\"none\"/></svg>";
        assert_eq!(sanitize_svg(svg).unwrap(), svg);
        // trim applies (outer whitespace does not count)
        assert_eq!(sanitize_svg(&format!("  {svg}  ")).unwrap(), svg);
    }

    #[test]
    fn sanitize_svg_rejects_dangerous_content() {
        assert!(sanitize_svg("").is_err());
        assert!(sanitize_svg("<svg onload='x'></svg>").is_err());
        assert!(sanitize_svg("<svg><script>x</script></svg>").is_err());
        assert!(sanitize_svg("<svg><a href=\"javascript:alert(1)\">a</a></svg>").is_err());
        assert!(sanitize_svg("<svg><image href=\"http://x/y.png\"/></svg>").is_err());
        assert!(sanitize_svg("<svg><iframe src=\"z\"></iframe></svg>").is_err());
        // the handler only counts with the separator (font-family passes)
        let ok = "<svg font-family=\"sans\"><text>on de verde</text></svg>";
        assert!(sanitize_svg(ok).is_ok());
    }

    #[test]
    fn sanitize_svg_caps_the_size() {
        let long = format!("<svg><circle r=\"1\"/>{}</svg>", "x".repeat(CANVAS_SVG_MAX));
        assert!(sanitize_svg(&long).is_err());
    }

    #[test]
    fn tool_list_hash_stable_and_sensitive() {
        let a = vec![json!({"function": {"name": "b"}}), json!({"function": {"name": "a"}})];
        let b = vec![json!({"function": {"name": "a"}}), json!({"function": {"name": "b"}})];
        assert_eq!(tool_list_hash(&a), tool_list_hash(&b)); // order does not matter
        let c = vec![json!({"function": {"name": "a"}})];
        assert_ne!(tool_list_hash(&a), tool_list_hash(&c));
        assert_eq!(tool_list_hash(&a).len(), 8);
        assert_eq!(tool_list_hash(&[]), tool_list_hash(&[]));
    }

    #[test]
    fn truncate_result_cuts_the_middle_with_head_and_tail() {
        assert_eq!(truncate_result("curto"), "curto");
        // distinct lines: the head has the first, the tail the
        // last, the middle stays in the marker
        let mut s = String::new();
        let n = TOOL_RESULT_CAP / 3 + 50;
        for i in 0..n {
            s.push_str(&format!("linha{:04}\n", i));
        }
        let t = truncate_result(&s);
        assert!(t.starts_with("linha0000"));
        assert!(t.contains("chars omitidos no meio"));
        assert!(t.ends_with(&format!("linha{:04}\n", n - 1)));
        assert!(t.chars().count() < s.chars().count());
        // the cap covers head+tail (the marker is the remainder)
        let marker = t.chars().count() - TOOL_RESULT_CAP;
        assert!(marker < 60);
    }

    #[test]
    fn web_fetch_rejects_invalid_url_without_network() {
        assert!(web_fetch("ftp://x").is_err());
        assert!(web_fetch("nao-uma-url").is_err());
    }
}
