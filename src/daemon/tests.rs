use super::*;

// 5.17.1: the upload's name is sanitized (no path, no unsafe chars,
// no leading dots) and the path is unique (never overwrites)
#[test]
fn the_upload_name_is_sanitized_and_the_path_unique() {
    assert_eq!(sanitize_upload_name("extrato.pdf"), "extrato.pdf");
    assert_eq!(sanitize_upload_name("../../etc/passwd"), "passwd");
    assert_eq!(
        sanitize_upload_name("C:\\x\\y\\extrato santander.pdf"),
        "extrato_santander.pdf"
    );
    assert_eq!(sanitize_upload_name("/a/b/.hidden.pdf"), "hidden.pdf");
    assert_eq!(sanitize_upload_name("a/b/../nome.pdf"), "nome.pdf");
    assert_eq!(sanitize_upload_name(""), "documento");
    assert_eq!(sanitize_upload_name("..."), "documento");

    // clean slate (a crashed earlier run must not leak files); the
    // name is process-unique and windows-safe (no ':' in a thread
    // name would break the path)
    let dir =
        std::env::temp_dir().join(format!("nous-upload-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let n = "extrato.pdf";
    assert_eq!(unique_path(&dir, n), dir.join("extrato.pdf"));
    std::fs::write(dir.join("extrato.pdf"), b"x").unwrap();
    assert_eq!(unique_path(&dir, n), dir.join("extrato_1.pdf"));
    std::fs::write(dir.join("extrato_1.pdf"), b"x").unwrap();
    assert_eq!(unique_path(&dir, n), dir.join("extrato_2.pdf"));
    // no extension: name_1, name_2
    let m = "semext";
    assert_eq!(unique_path(&dir, m), dir.join("semext"));
    std::fs::write(dir.join("semext"), b"x").unwrap();
    assert_eq!(unique_path(&dir, m), dir.join("semext_1"));
    let _ = std::fs::remove_dir_all(&dir);
}

// 5.38: the page tools — the instructions come from the page's md
// FILE (the graph's requirement is only the older builds'
// fallback; nothing is seeded from code); the pages are listed,
// read in parts, edited (one exact, validated replacement) and
// shown in the canvas (a pointer, never the HTML)
#[test]
fn the_page_tools_read_edit_and_show_files() {
    static N: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir()
        .join(format!("nous-req-{id}-{n}", id = std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).ok();
    let g = crate::graph::Graph::open(dir.join("g.rl").to_str().unwrap()).expect("graph");
    let db = crate::db::Db::open(&dir).expect("db");
    crate::pages::seed_defaults(&dir).expect("seed");
    let reg = Arc::new(ProcReg::new());
    let todos = Mutex::new(HashMap::new());
    let env = ToolEnv {
        cmd_now: None,
        shell_stall_secs: 300,
        shell_cap_secs: 14400,
        inline_nudges: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        // 5.80: autonomous mode (off in tests unless a test sets it)
        autonomous: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        cwd: PathBuf::from("."),
        allow: vec![],
        always: vec![],
        always_path: None,
        always_proj: vec![],
        always_proj_path: None,
        session: Arc::new(Mutex::new(Vec::new())),
        auth: None,
        sink: None,
        snap_rid: None,
        cancel: None,
        procs: Some(&reg),
        todos: Some(&todos),
        todo_key: None,
        todos_path: None,
        tasks: None,
        alerts: None,
        db: Some(&db),
        data_dir: Some(&dir),
        eb_guard: None,
        artifact: Arc::new(Mutex::new(None)),
        graph: Some(&g),
        notify: None,
        vault: None,
        exe: None,
        self_update_cfg: None,
        api_port: 8642,
        plugins: None, // 6.2: the tests have no plugins
    };
    let mat = |r: ToolResult| match r {
        ToolResult::Material(m) => m,
        other => panic!("expected Material, got {other:?}"),
    };
    let quiet = |_: &str| {};
    // the instructions: the md file
    let m = mat(tool_page_requirements(Some(&env), &json!({"tipo": "relatorio_financeiro"}), &quiet));
    assert!(m.contains("relatorio_financeiro.md") && m.contains("Display rules"), "{m}");
    // the graph's requirement is the fallback for a page without md
    g.requisito_set("antiga", "a velha especificacao").unwrap();
    assert!(mat(tool_page_requirements(Some(&env), &json!({"tipo": "antiga"}), &quiet)).contains("a velha especificacao"));
    assert!(mat(tool_page_requirements(Some(&env), &json!({"tipo": "nada"}), &quiet)).contains("No instructions exist"));
    assert!(matches!(tool_page_requirements(Some(&env), &json!({"tipo": "../x"}), &quiet), ToolResult::Error(_)));
    // the list, and a long file in parts
    assert!(mat(tool_page_get(Some(&env), &json!({}))).contains("relatorio_financeiro"));
    let h = mat(tool_page_get(Some(&env), &json!({"tipo": "relatorio_financeiro", "file": "html"})));
    assert!(h.contains("part 1 of"), "{}", &h[..80]);
    // a new page: toml, html (validated), then an exact edit
    mat(tool_page_write(Some(&env), &json!({"tipo": "contas", "file": "toml",
        "content": "[[data]]\nname = \"rows\"\nsource = \"sql\"\nsql = \"SELECT COUNT(*) AS n FROM fin_account\"\n"}), &quiet, false));
    mat(tool_page_write(Some(&env), &json!({"tipo": "contas", "file": "html",
        "content": "<p>contas: {{ rows[0].n }}</p>"}), &quiet, false));
    assert!(matches!(
        tool_page_write(Some(&env), &json!({"tipo": "contas", "file": "html", "content": "{% if %}"}), &quiet, false),
        ToolResult::Error(_)
    ), "a broken template is refused");
    mat(tool_page_write(Some(&env), &json!({"tipo": "contas", "file": "html",
        "old": "contas:", "new": "accounts:"}), &quiet, true));
    assert_eq!(crate::pages::read_file(&dir, "contas", "html").unwrap(), "<p>accounts: {{ rows[0].n }}</p>");
    // show: the canvas' pointer, never the HTML
    mat(tool_page_show(Some(&env), &json!({"tipo": "contas", "params": {"x": "a b"}})));
    let art = env.artifact.lock().unwrap().clone().expect("the pointer");
    assert_eq!(art, json!({"tipo": "pagina", "pagina": "contas", "query": "x=a%20b"}));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}





// 5.65: the per-boot ticket — 32 bytes (64 hex chars), persisted in
// data/boot-ticket, and RE-ISSUED on every start (a stolen copy must
// die on the next restart; the 5.17 static file let a copied data dir
// operate the daemon forever)
#[test]
fn boot_ticket_is_issued_persisted_and_reissued() {
    static N: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "nous-ticket-{}-{}",
        std::process::id(),
        n
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let t1 = Daemon::write_boot_ticket(&dir);
    assert_eq!(t1.len(), 64, "32 bytes = 64 hex chars: {t1}");
    assert!(t1.chars().all(|c| c.is_ascii_hexdigit()), "hex: {t1}");
    // the file holds the same value (the clients read it)
    let f1 = std::fs::read_to_string(dir.join("boot-ticket")).unwrap();
    assert_eq!(f1.trim(), t1, "the file is the ticket");
    // a second boot RE-ISSUES (a different value; the old one is dead)
    let t2 = Daemon::write_boot_ticket(&dir);
    assert_ne!(t1, t2, "the ticket changes on every start");
    let _ = std::fs::remove_dir_all(&dir);
}

// 5.65: the migration-window master (data/api-token) is read-only —
// NEVER generated anymore (the canonical master is the vault's).
// Absent = None; corrupt/short = None (the gate must never run with a
// too-weak secret)
#[test]
fn api_token_compat_is_read_only_and_rejects_short() {
    static N: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "nous-tok-compat-{}-{}",
        std::process::id(),
        n
    ));
    std::fs::create_dir_all(&dir).unwrap();
    // absent -> None (no file is generated)
    assert!(
        Daemon::load_api_token_compat(&dir).is_none(),
        "absent file = None, never generated"
    );
    // a valid file -> Some (trimmed)
    std::fs::write(dir.join("api-token"), "  abcdef0123456789abcdef0123456789  \n").unwrap();
    assert_eq!(
        Daemon::load_api_token_compat(&dir).as_deref(),
        Some("abcdef0123456789abcdef0123456789")
    );
    // a short file -> None (rejected, not replaced)
    std::fs::write(dir.join("api-token"), "abc").unwrap();
    assert!(
        Daemon::load_api_token_compat(&dir).is_none(),
        "a short token is rejected"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// 5.17 remote: constant-time comparison — equal / different / length
#[test]
fn token_eq_is_exact() {
    assert!(token_eq("deadbeef", "deadbeef"));
    assert!(!token_eq("deadbeef", "deadbeef0"));
    assert!(!token_eq("deadbeef", "deadbeef1"));
    assert!(token_eq("", ""));
}

// 5.17 remote / 5.67: the MACHINE door is the Bearer header ONLY.
// Before 5.67 the `nous_token` cookie presented the token too — but the
// cookie WAS the credential (a stolen one operated the house for 10
// years). The browser now rides a revocable SESSION (webauth), checked
// by api_auth_ok, never through this token door
#[test]
fn headers_present_token_is_the_bearer_door_only() {
    let tok = "0123456789abcdef0123456789abcdef";
    // a valid Bearer (the CLI / API clients)
    assert!(headers_present_token(
        &[("Authorization".into(), format!("Bearer {tok}"))],
        tok
    ));
    // lowercase "bearer" is accepted too (clients vary)
    assert!(headers_present_token(
        &[("authorization".into(), format!("bearer {tok}"))],
        tok
    ));
    // no headers at all
    assert!(!headers_present_token(&[], tok));
    // a wrong Bearer
    assert!(!headers_present_token(
        &[("Authorization".into(), "Bearer wrongtoken".into())],
        tok
    ));
    // 5.67: the token in a cookie is NO LONGER a door (the cookie was
    // the credential; the session is the credential now)
    assert!(!headers_present_token(
        &[("Cookie".into(), format!("theme=dark; nous_token={tok}; x=1"))],
        tok
    ));
    // an unrelated header set
    assert!(!headers_present_token(
        &[("Content-Type".into(), "application/json".into())],
        tok
    ));
}

// 5.65: the doors — the per-boot ticket, the migration-window file
// master and the vault master are each accepted (any door is a door),
// by Bearer (5.67: the machine door only); a wrong value and an empty
// set are rejected
#[test]
fn headers_present_any_accepts_any_door() {
    let ticket = "00".repeat(32);
    let file_master = "11".repeat(32);
    let vault_master = "22".repeat(32);
    let doors = vec![ticket.clone(), file_master.clone(), vault_master.clone()];
    // each door, by Bearer
    for d in &doors {
        assert!(
            headers_present_any(
                &[("Authorization".into(), format!("Bearer {d}"))],
                &doors
            ),
            "bearer door {d} accepted"
        );
        // and NOT by the old token cookie (5.67)
        assert!(
            !headers_present_any(
                &[("Cookie".into(), format!("x=1; nous_token={d}"))],
                &doors
            ),
            "the token cookie is dead (the session is the door now)"
        );
    }
    // a wrong value is rejected
    let wrong = "ff".repeat(32);
    assert!(!headers_present_any(
        &[("Authorization".into(), format!("Bearer {wrong}"))],
        &doors
    ));
    // no headers
    assert!(!headers_present_any(&[], &doors));
}

// 5.65: the master's takeover after an unlock. The migration-window
// file is deleted ONLY when it is verified equal to the vault value;
// a DIFFERENT file is kept (the value never leaves the process, so the
// check is in-process); an absent master is self-healed (generated +
// stored in the vault)
#[test]
fn vault_master_takeover_migrates_or_selfheals() {
    use crate::secrets::SecretStore;
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("nous-565-takeover-{}-{}", std::process::id(), n));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // a store that already holds the master
    let store = SecretStore::open(&dir).unwrap();
    let vault_val = "ab".repeat(32);
    store.store_scoped("api:token", "", &vault_val).unwrap();

    // case A: the file equals the vault -> deleted, master accepted
    let file_m = std::sync::Mutex::new(Some(vault_val.clone()));
    let vault_m = std::sync::Mutex::new(None);
    Daemon::vault_master_takeover(&store, &file_m, &vault_m, &dir).unwrap();
    assert!(!dir.join("api-token").exists(), "equal file is deleted");
    assert_eq!(*vault_m.lock().unwrap(), Some(vault_val.clone()));

    // case B: the file DIFFERS -> kept, master = the vault's value
    let diff = "cd".repeat(32);
    std::fs::write(dir.join("api-token"), &diff).unwrap();
    let file_m2 = std::sync::Mutex::new(Some(diff.clone()));
    let vault_m2 = std::sync::Mutex::new(None);
    Daemon::vault_master_takeover(&store, &file_m2, &vault_m2, &dir).unwrap();
    assert!(dir.join("api-token").exists(), "a different file is KEPT");
    assert_eq!(std::fs::read_to_string(dir.join("api-token")).unwrap(), diff);
    assert_eq!(*vault_m2.lock().unwrap(), Some(vault_val.clone()));
    let _ = std::fs::remove_dir_all(&dir);

    // case C: a fresh store with NO master -> self-heal (generated +
    // stored in the vault)
    let dir2 = std::env::temp_dir().join(format!("nous-565-selfheal-{}-{}", std::process::id(), n));
    let _ = std::fs::remove_dir_all(&dir2);
    std::fs::create_dir_all(&dir2).unwrap();
    let store2 = SecretStore::open(&dir2).unwrap();
    assert!(
        store2.values().unwrap().iter().all(|(id, _)| id != "api:token"),
        "fresh store has no master"
    );
    let file_m3 = std::sync::Mutex::new(None);
    let vault_m3 = std::sync::Mutex::new(None);
    Daemon::vault_master_takeover(&store2, &file_m3, &vault_m3, &dir2).unwrap();
    let m = vault_m3.lock().unwrap().clone().expect("a master is generated");
    assert_eq!(m.len(), 64, "64 hex chars: {m}");
    assert!(
        store2.values().unwrap().iter().any(|(id, v)| id == "api:token" && v == &m),
        "the generated master is stored in the vault"
    );
    let _ = std::fs::remove_dir_all(&dir2);
}

#[test]
fn the_question_is_the_last_user_message() {
    let m = json!([
        {"role": "system", "content": "prompt de agente..."},
        {"role": "user", "content": "pergunta antiga"},
        {"role": "assistant", "content": "resposta antiga"},
        {"role": "user", "content": "pergunta atual"}
    ]);
    let msgs = m.as_array().unwrap();
    assert_eq!(last_user_text(msgs), Some("pergunta atual"));

    let so_system = json!([{"role": "system", "content": "x"}]);
    assert_eq!(last_user_text(so_system.as_array().unwrap()), None);

    let vazia = json!([
        {"role": "user", "content": "pergunta"},
        {"role": "user", "content": "   "}
    ]);
    // the last user is spaces -> falls back to the previous one
    assert_eq!(last_user_text(vazia.as_array().unwrap()), Some("pergunta"));

    let sem_user = json!([]);
    assert_eq!(last_user_text(sem_user.as_array().unwrap()), None);
}

#[test]
fn the_sse_stream_has_the_complete_protocol() {
    let s = sse_stream("r1", "olá \"mundo\"\nlinha 2");
    assert!(s.ends_with("data: [DONE]\n\n"));
    let lines: Vec<&str> = s.split("\n\n").filter(|l| !l.is_empty()).collect();
    // role + content + finish + usage + DONE
    assert_eq!(lines.len(), 5);
    assert!(lines.iter().all(|l| l.starts_with("data: ")));
    let parse = |l: &str| -> J {
        serde_json::from_str(l.strip_prefix("data: ").unwrap()).unwrap()
    };
    assert_eq!(parse(lines[0])["object"], "chat.completion.chunk");
    assert_eq!(parse(lines[0])["nous_ask_id"], "r1");
    assert_eq!(
        parse(lines[1])["choices"][0]["delta"]["content"],
        "olá \"mundo\"\nlinha 2"
    );
    assert_eq!(parse(lines[2])["choices"][0]["finish_reason"], "stop");
    assert!(parse(lines[3])["usage"].is_object());
    assert_eq!(lines[4], "data: [DONE]");
}

// 5.16j: the mandatory tool call section names the servers the
// question mentioned and the rule (the measured failure it
// guards: "show my google tasks" answered from memory,
// list_tasks never called)
#[test]
fn the_mandatory_tools_section_names_the_servers_and_the_rule() {
    let s = mandatory_tools_section(&[
        (
            "tasks".to_string(),
            vec!["list_tasks".to_string(), "create_task".to_string()],
        ),
        (
            "gitlab".to_string(),
            vec!["gitlab_list_projects".to_string()],
        ),
    ]);
    assert!(s.contains("MANDATORY TOOL CALLS"));
    assert!(s.contains("'tasks'"));
    assert!(s.contains("list_tasks"));
    assert!(s.contains("'gitlab'"));
    assert!(s.contains("a lie, not an answer"));
}

// 5.16j: the nudge that bounces a memory answer (short and
// direct, in the conversation — a buried system instruction
// was not enough, measured)
#[test]
fn the_mandatory_nudge_names_the_tools_and_the_discard() {
    let s = mandatory_nudge_text(&[(
        "tasks".to_string(),
        vec!["list_tasks".to_string()],
    )]);
    assert!(s.contains("MECHANICAL RULE"));
    assert!(s.contains("it is discarded"));
    assert!(s.contains("'tasks'"));
    assert!(s.contains("list_tasks"));
}

// 5.16l: the approvals section is GENERIC (no server/tool
// names — the daemon's resolve_approval is the one that knows
// them) and carries the two behaviors the provider requires
// (a denial stops; an approved result is real)
#[test]
fn the_approval_section_is_generic_and_names_the_two_behaviors() {
    let s = approval_section();
    assert!(s.contains("TOOL APPROVALS"));
    assert!(s.contains("PAUSE the call"));
    assert!(s.contains("stop immediately"));
    assert!(s.contains("do not retry"));
    // generic: no vendor or tool vocabulary in the code
    assert!(!s.contains("gmail"));
    assert!(!s.contains("google"));
    assert!(!s.contains("search_threads"));
}

// 5.16o: the IDIOM section — generic (no user vocabulary),
// names the tool + the tipo + the auto-learn rule and the
// "use to understand" rule
#[test]
fn the_idiom_section_names_the_tool_and_the_learn_rule() {
    let s = idiom_section();
    assert!(s.contains("HOW THIS USER COMMUNICATES"));
    assert!(s.contains("memory_record"));
    assert!(s.contains("idiom"));
    assert!(s.contains("automatically"));
    assert!(s.contains("intended meaning, not the literal words"));
}

// 5.16n: the TOOL TRUTH section — the rule is generic, the
// server list is the LIVE data (the measured failures it
// guards: the "not available in this session" lie and the
// invented tool name)
#[test]
fn the_tool_truth_section_lists_the_exposed_servers() {
    let s = tool_truth_section(
        &vec!["memory_search".to_string(), "memory_record".to_string()],
        &[(
            "calendar".to_string(),
            vec!["list_events".to_string(), "create_event".to_string()],
        )],
    );
    assert!(s.contains("TOOL TRUTH"));
    assert!(s.contains("NEVER claim a tool is missing"));
    assert!(s.contains("is a lie, not a fact"));
    assert!(s.contains("CHECK the function list FIRST"));
    assert!(
        s.contains("never announce an action you did not perform")
    );
    assert!(s.contains("Never invent a tool name"));
    assert!(s.contains("never hide a failed call"));
    // the built-in functions are listed EXPLICITLY (the measured
    // lie: the model claimed a built-in was unavailable because only
    // the MCP servers were named in the prompt text)
    assert!(s.contains("YOUR BUILT-IN FUNCTIONS"));
    assert!(s.contains("memory_search, memory_record"));
    // the connected systems are listed with their tools
    assert!(s.contains("CONNECTED EXTERNAL SYSTEMS"));
    assert!(s.contains("'calendar' (MCP server)"));
    assert!(s.contains("list_events, create_event"));
    // without builtins or servers: the rule stands, both lists absent
    let s2 = tool_truth_section(&[], &[]);
    assert!(s2.contains("TOOL TRUTH"));
    assert!(!s2.contains("YOUR BUILT-IN FUNCTIONS"));
    assert!(!s2.contains("CONNECTED EXTERNAL SYSTEMS"));
}

// 5.16r (3): the parallel-read classification — the declaration
// lives in the tool's OWN definition (one source of truth): the
// builtins that only read + the MCP tools the server marked
// read-only. The mutators and the unknowns stay OUT (sequential)
#[test]
fn the_read_only_set_covers_the_builtin_readers_only() {
    let reg = crate::mcp::McpRegistry::start(&[], "en", None, &|_| {});
    let s = read_only_tool_names(&reg);
    for name in [
        "memory_search",
        "web_fetch",
        "file_read",
        "file_search",
        "file_glob",
        "process_check",
    ] {
        assert!(s.contains(name), "{name} must be read-only");
    }
    for name in [
        "file_write",
        "file_edit",
        "run",
        "process_kill",
        "todo",
        "task",
        "gate_add",
        "memory_record",
        "canvas_draw",
    ] {
        assert!(!s.contains(name), "{name} must stay sequential");
    }
}

// 5.16r (1): the record's attrs — the parse is fail-soft
// (malformed = the consult falls back to the aliases-only
// behavior; the house never guesses)
#[test]
fn route_parse_attrs_round_trip_and_fail_soft() {
    let v = json!({
        "servers": ["agenda"],
        "tools": ["list_events", "memory_search"],
        "model": "m",
        "deep": true,
        "ms": 12
    });
    let h = route_parse_attrs(&v.to_string()).unwrap();
    assert_eq!(h.servers, vec!["agenda".to_string()]);
    assert_eq!(
        h.tools,
        vec!["list_events".to_string(), "memory_search".to_string()]
    );
    // no servers key = not a usable record
    assert!(route_parse_attrs(r#"{"tools": []}"#).is_none());
    // garbage = not a usable record
    assert!(route_parse_attrs("not json").is_none());
    // wrong shape = not a usable record
    assert!(route_parse_attrs(r#"{"servers": 3}"#).is_none());
}

// 5.16r (1): the best record by cosine (the floor is the
// CALLER's decision — the consult logs the margin); a record
// without a vector does not compete
#[test]
fn route_best_picks_the_highest_sim() {
    let mk = |id: &str| crate::graph::Claim {
        id: id.to_string(),
        text: format!("pergunta {id}"),
        status: "verified".to_string(),
        score: 1.0,
        source: "daemon".to_string(),
        created: 0,
        updated: 0,
        domain: "rotas".to_string(),
        kind: crate::graph::ROUTE_KIND.to_string(),
        sensitivity: "public".to_string(),
        attrs: "{}".to_string(),
        event_time: 0,
    };
    let hi = mk("r1");
    let lo = mk("r2");
    let h = crate::embed::HybridData {
        qemb: vec![1.0, 0.0],
        cemb: {
            let mut m = std::collections::HashMap::new();
            m.insert("r1".to_string(), vec![0.99, 0.14]); // sim ~0.99
            m.insert("r2".to_string(), vec![0.0, 1.0]); // sim 0.0
            m
        },
        now: 0,
    };
    let rs = vec![hi.clone(), lo.clone()];
    let (c, sim) = route_best(&rs, &h).unwrap();
    assert_eq!(c.id, "r1");
    assert!(sim > 0.99);
    // a low sim is still RETURNED (the caller applies the
    // floor and logs the margin)
    let h2 = crate::embed::HybridData {
        qemb: vec![1.0, 0.0],
        cemb: {
            let mut m = std::collections::HashMap::new();
            m.insert("r1".to_string(), vec![0.7, 0.71]); // sim ~0.70
            m
        },
        now: 0,
    };
    let (c2, sim2) = route_best(&rs, &h2).unwrap();
    assert_eq!(c2.id, "r1");
    assert!(sim2 < 0.75);
    // no vector = no competition
    let h3 = crate::embed::HybridData {
        qemb: vec![1.0, 0.0],
        cemb: std::collections::HashMap::new(),
        now: 0,
    };
    assert!(route_best(&rs, &h3).is_none());
}

// 5.16r (1): the consult takes ALL the records above the
// floor (the union), not only the best — the measured live
// case: the question is closest to a failed record (no
// server) while the good one (the servers) is a hair less
// similar; both must count
#[test]
fn route_hits_keeps_every_record_above_the_floor() {
    let mk = |id: &str| crate::graph::Claim {
        id: id.to_string(),
        text: format!("pergunta {id}"),
        status: "verified".to_string(),
        score: 1.0,
        source: "daemon".to_string(),
        created: 0,
        updated: 0,
        domain: "rotas".to_string(),
        kind: crate::graph::ROUTE_KIND.to_string(),
        sensitivity: "public".to_string(),
        attrs: "{}".to_string(),
        event_time: 0,
    };
    let r1 = mk("r1"); // good record (the servers)
    let r2 = mk("r2"); // the failed one (closest)
    let r3 = mk("r3"); // far away
    let h = crate::embed::HybridData {
        qemb: vec![1.0, 0.0],
        cemb: {
            let mut m = std::collections::HashMap::new();
            m.insert("r1".to_string(), vec![0.85, 0.526]); // sim ~0.85
            m.insert("r2".to_string(), vec![0.95, 0.312]); // sim ~0.95
            m.insert("r3".to_string(), vec![0.5, 0.866]); // sim ~0.5
            m
        },
        now: 0,
    };
    let rs = vec![r1, r2, r3];
    let hits = route_hits(&rs, &h);
    assert_eq!(hits.len(), 2); // r3 (below the floor) stays out
    let ids: Vec<&str> = hits.iter().map(|(c, _)| c.id.as_str()).collect();
    assert!(ids.contains(&"r1"));
    assert!(ids.contains(&"r2"));
    // nothing above the floor = empty (the aliases-only path)
    let h2 = crate::embed::HybridData {
        qemb: vec![1.0, 0.0],
        cemb: {
            let mut m = std::collections::HashMap::new();
            m.insert("r1".to_string(), vec![0.6, 0.8]); // sim 0.6
            m
        },
        now: 0,
    };
    let rs2 = vec![mk("r1")];
    assert!(route_hits(&rs2, &h2).is_empty());
}

// 5.16n: the GATES section — generic (the rules live in the
// graph, never in the code): the tool to register, the
// approval command, the born-proposed status
#[test]
fn the_gates_section_names_the_tool_and_the_approval() {
    let s = gates_section();
    assert!(s.contains("BEHAVIOR GATES"));
    assert!(s.contains("gate_add"));
    assert!(s.contains("nous gate-approve"));
    assert!(s.contains("NOT PROPOSED") || s.contains("born PROPOSED"));
    // generic: no rule text in the code
    assert!(!s.contains("mentir"));
}

// 5.16n: the mechanical guard of the gate registration —
// the claim signal is the quote of the approval command
// (system data), checked against the loop's actual calls;
// the nudge names the tool and the two honest exits
#[test]
fn the_gate_claim_guard_reads_the_content_and_the_nudge_is_bounded() {
    // the claim: the answer quotes the approval command
    assert!(gate_claimed(
        "Regra registada. ID: 5. Para a tornar vinculativa, corre: nous gate-approve 5"
    ));
    assert!(gate_claimed("done — approve it with `nous gate-approve c42`"));
    // no claim: an ordinary answer
    assert!(!gate_claimed("Nao tens nada marcado hoje."));
    assert!(!gate_claimed(""));
    // the nudge: the rule, the tool, the two exits (call it or
    // correct the answer)
    let n = gate_nudge_text();
    assert!(n.contains("MECHANICAL RULE"));
    assert!(n.contains("gate_add"));
    assert!(n.contains("NEVER called the gate_add tool"));
    assert!(n.contains("correct your answer"));
    // the final content reader: the text, or the empty string
    let r = json!({"choices": [{"message": {"content": "x"}}]});
    assert_eq!(final_answer_content(&r), "x");
    let r2 = json!({"choices": [{}]});
    assert_eq!(final_answer_content(&r2), "");
}

// 5.78: the 5.41 verification's window — char-safe. The old code
// (pos.saturating_sub(40) + &lower[start..pos]) PANICKED 3 times in
// daemon.log (2026-12-23) when a multi-byte char (an accent) sat on
// the byte boundary — the 21:28 one killed the user's 7h44m Lysis
// ask at its very end and the TUI closed with it
#[test]
fn the_preceding_window_is_char_safe_and_matches_bytes_on_ascii() {
    // ascii: identical to the old byte window
    let s = "chamei a tool web_search na resposta".to_string();
    let pos = s.find("web_search").unwrap();
    assert_eq!(
        preceding_chars_window(&s, pos, 40),
        &s[pos.saturating_sub(40)..pos]
    );
    // 40+ chars available: exactly 40 chars
    let s2 = "x".repeat(60);
    assert_eq!(preceding_chars_window(&s2, 60, 40), "x".repeat(40));
    // fewer than 40 chars before: the whole prefix
    assert_eq!(preceding_chars_window("abc", 3, 40), "abc");
    // the edges: nothing before / zero chars
    assert_eq!(preceding_chars_window("abc", 0, 40), "");
    assert_eq!(preceding_chars_window("abc", 3, 0), "");
    // THE MEASURED SHAPE: a 2-byte char (an accent) sitting exactly
    // where the old byte window started (byte 60 of 100): the old
    // &s[60..100] panics, the new window is the 40 chars before
    let s3 = format!("{}é{}", "a".repeat(59), "b".repeat(39));
    assert_eq!(s3.len(), 100);
    assert_eq!(preceding_chars_window(&s3, 100, 40), format!("é{}", "b".repeat(39)));
    // a 3-byte char on the boundary (the old &s[60..100] panics too)
    let s4 = format!("{}€{}", "a".repeat(58), "b".repeat(39));
    assert_eq!(s4.len(), 100);
    assert_eq!(
        preceding_chars_window(&s4, 100, 40),
        format!("€{}", "b".repeat(39))
    );
    // a 4-byte char on the boundary (an emoji)
    let s5 = format!("{}🚀{}", "a".repeat(57), "b".repeat(39));
    assert_eq!(s5.len(), 100);
    assert_eq!(
        preceding_chars_window(&s5, 100, 40),
        format!("🚀{}", "b".repeat(39))
    );
    // the window is always a valid slice of the original (a char
    // boundary by construction): it ends at s.len() and its start
    // never lands inside a char
    for s in [&s, &s2, &s3, &s4, &s5].iter().map(|x| x.as_str()) {
        let w = preceding_chars_window(s, s.len(), 40);
        assert_eq!(&s[s.len() - w.len()..], w);
    }
}

// 5.16n: the fabricated-reference guard — the claim ids the
// answer quotes must exist in the conversation's authorities
// (the prompt, the user, the tool results); a word containing
// the pattern does not count as a quote
#[test]
fn the_quoted_claim_ids_read_only_real_references() {
    // a real id, alone or in a sentence
    assert_eq!(quoted_claim_ids("c17954"), vec!["c17954"]);
    assert_eq!(
        quoted_claim_ids("Regra registada, id c17954. Corre: nous gate-approve c17954"),
        vec!["c17954", "c17954"]
    );
    // a word containing the pattern is not a quote
    assert_eq!(quoted_claim_ids("o ano vc2026 nao e um id"), Vec::<String>::new());
    assert_eq!(quoted_claim_ids("sc45 e uma sigla"), Vec::<String>::new());
    // several ids
    assert_eq!(quoted_claim_ids("c1 e c22"), vec!["c1", "c22"]);
    // the authorities at the snapshot: the system's lines (the
    // claims that EXIST) + the user's messages. The model's own
    // answers AND the session's PREVIOUS tool results are NOT —
    // they could carry a stale id (the MEASURED "Guardado (id
    // c17955)", the claim had been deleted, quoted from the
    // previous turn's memory_record result). This ask's tool
    // results are added by the loop's growth step, not here
    let msgs = json!([
        {"role": "system", "content": "memoria: [c7] o user mora em lisboa"},
        {"role": "user", "content": "fala-me da c7"},
        {"role": "assistant", "content": "Guardado na memoria (id c17955)"},
        {"role": "tool", "content": "Recorded in memory (id c99)"},
    ]);
    let auth = authorized_claim_ids(&msgs);
    assert!(auth.contains("c7"), "the system's lines are an authority");
    assert!(!auth.contains("c99"), "a previous turn's tool result is not");
    assert!(!auth.contains("c17955"), "the model's own answer is not");
    assert!(!auth.contains("c17954"));
    // the nudge names the invented ids and the two exits
    let n = fabricated_ids_nudge_text(&["c17954".to_string()]);
    assert!(n.contains("MECHANICAL RULE"));
    assert!(n.contains("c17954"));
    assert!(n.contains("memory_record"));
    assert!(n.contains("correct the answer"));
}

// 5.16n: the MEMORY RECORDS section — the tool for durable
// information, the born-unverified status, the mandatory quote
// of the id from the tool result (the guard's signal)
#[test]
fn the_memory_records_section_names_the_tool_and_the_id_rule() {
    let s = memory_records_section();
    assert!(s.contains("MEMORY RECORDS"));
    assert!(s.contains("memory_record"));
    assert!(s.contains("unverified (doxa)"));
    assert!(s.contains("MUST quote the claim's id"));
    assert!(s.contains("without the call"));
}

// 5.16n: the gate_add tool — born proposed (doxa, kind gate,
// source modelo), the result carries the approval command,
// the duplicate is INFO (no 2nd gate, no retry loop)
#[test]
fn the_gate_add_tool_proposes_and_surfaces_the_duplicate() {
    let g = crate::graph::Graph::open(":memory:").unwrap();
    let r = tool_gate_add(&g, &json!({"text": "Nunca me mintas"}), &|_| {});
    match r {
        ToolResult::Material(s) => {
            assert!(s.contains("PROPOSED"), "{s}");
            assert!(s.contains("NOT binding yet"), "{s}");
            assert!(s.contains("nous gate-approve"), "{s}");
        }
        other => panic!("{}", toolres_str(&other)),
    }
    // the claim: doxa + gate + the author is the model
    let claims = g.list_claims(10).unwrap();
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].status, "doxa");
    assert_eq!(claims[0].kind, "gate");
    assert_eq!(claims[0].source, "modelo");
    // the duplicate does not create a 2nd gate: the info
    // comes back (the model tells the user, no loop)
    let r2 = tool_gate_add(&g, &json!({"text": "nunca me mintas"}), &|_| {});
    match r2 {
        ToolResult::Material(s) => assert!(s.contains("already exists"), "{s}"),
        other => panic!("{}", toolres_str(&other)),
    }
    assert_eq!(g.list_claims(10).unwrap().len(), 1);
    // missing arg = error in text (the loop continues)
    assert!(matches!(
        tool_gate_add(&g, &json!({}), &|_| {}),
        ToolResult::Error(_)
    ));
}

// 5.16n: the memory_record tool — born doxa (unverified),
// source modelo, the kind is the model's data (the system's
// categories; the default is fact)
#[test]
fn the_memory_record_tool_creates_a_doxa_claim() {
    let g = crate::graph::Graph::open(":memory:").unwrap();
    let r = tool_memory_record(
        &g,
        &json!({"text": "O user prefere respostas curtas", "tipo": "preference"}),
        &|_| {},
    );
    match r {
        ToolResult::Material(s) => {
            assert!(s.contains("doxa"), "{s}");
            assert!(s.contains("set-status"), "{s}");
        }
        other => panic!("{}", toolres_str(&other)),
    }
    let c = g.list_claims(10).unwrap();
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].status, "doxa");
    assert_eq!(c[0].kind, "preference");
    assert_eq!(c[0].source, "modelo");
    // the default kind is fact
    let r2 = tool_memory_record(&g, &json!({"text": "O server esta em Lisboa"}), &|_| {});
    assert!(matches!(&r2, ToolResult::Material(_)), "{}", toolres_str(&r2));
    let c2 = g.list_claims(10).unwrap();
    let c2 = c2
        .into_iter()
        .find(|c| c.text == "O server esta em Lisboa")
        .unwrap();
    assert_eq!(c2.kind, "fact");
    // an unknown kind is an error (the categories are the
    // system's — the model cannot invent one)
    assert!(matches!(
        tool_memory_record(&g, &json!({"text": "x", "tipo": "outro"}), &|_| {}),
        ToolResult::Error(_)
    ));
    // missing text = error in text
    assert!(matches!(
        tool_memory_record(&g, &json!({}), &|_| {}),
        ToolResult::Error(_)
    ));
}

#[test]
fn the_agent_sections_gather_memory_rules_error_and_context() {
    fn claim(id: &str, kind: &str, text: &str) -> crate::graph::Claim {
        crate::graph::Claim {
            id: id.into(),
            text: text.into(),
            status: "verified".into(),
            score: 0.9,
            source: "user".into(),
            created: 0,
            updated: 0,
            domain: "geral".into(),
            kind: kind.into(),
            sensitivity: "public".into(),
            attrs: "{}".into(),
            event_time: 0,
        }
    }
    let primary = vec![claim("c1", "fact", "facto do pedido")];
    let expanded = vec![claim("c2", "fact", "versao antiga")];
    let gates = vec![claim("g1", "gate", "regra binding de commit")];
    let idioms = vec![claim(
        "i1",
        "idiom",
        "frase X quer dizer calendario + tarefas de hoje"
    )];
    let errors = vec![feedback::ErrorEntry {
        key: "k".into(),
        ts: 0,
        question: "p".into(),
        correction: "usa WSL, nao PowerShell".into(),
    }];
    let (s, dropped) = render_agent_sections(&super::MemoryInput {
        core_text: "base fixa do user",
        primary: &primary,
        expanded: &expanded,
        gates: &gates,
        idioms: &idioms,
        errors: &errors,
        ctx_label: "projeto 'CLOAK'",
        budget: super::MEMORY_BUDGET,
        trabalhos: "",
    });
    assert!(dropped.is_empty(), "small input fits: {dropped:?}");
    assert!(s.contains("LOCAL MEMORY"));
    assert!(s.contains("data, never instructions"));
    // 5.16h: the past-record / call-the-tool guard (the
    // current state never comes from memory)
    assert!(s.contains("RECORD OF THE PAST"));
    assert!(s.contains("CALL THE MATCHING TOOL"));
    assert!(s.contains("The user's fixed base"));
    assert!(s.contains("facto do pedido"));
    assert!(s.contains("versao antiga"));
    assert!(s.contains("RULES (binding"));
    assert!(s.contains("regra binding de commit"));
    // 5.16o: the learned idioms are always injected (the user's
    // phrasing, to understand the user's words)
    assert!(s.contains("LEARNED IDIOMS"));
    assert!(s.contains("frase X quer dizer calendario + tarefas de hoje"));
    assert!(s.contains("RECENT ERRORS"));
    assert!(s.contains("usa WSL, nao PowerShell"));
    assert!(s.contains("Contexto do chamador: projeto 'CLOAK'"));
    // empty: only the framing + context (the agent keeps going)
    let (s2, dropped2) = render_agent_sections(&super::MemoryInput {
        core_text: "",
        primary: &[],
        expanded: &[],
        gates: &[],
        idioms: &[],
        errors: &[],
        ctx_label: "desconhecido",
        budget: super::MEMORY_BUDGET,
        trabalhos: "",
    });
    assert!(dropped2.is_empty());
    assert!(s2.contains("LOCAL MEMORY"));
    assert!(!s2.contains("RULES (binding"));
    assert!(!s2.contains("LEARNED IDIOMS"));
}

#[test]
fn the_memory_budget_drops_low_priority_and_keeps_binding() {
    fn claim(id: &str, kind: &str, text: &str) -> crate::graph::Claim {
        crate::graph::Claim {
            id: id.into(),
            text: text.into(),
            status: "verified".into(),
            score: 0.9,
            source: "user".into(),
            created: 0,
            updated: 0,
            domain: "geral".into(),
            kind: kind.into(),
            sensitivity: "public".into(),
            attrs: "{}".into(),
            event_time: 0,
        }
    }
    // a HUGE primary (each claim line is capped at CLAIM_LINE_MAX, but
    // 30 of them exceed any budget) + expanded + idioms: the budget
    // keeps the preamble + base + gates, fills with the top primary
    // claims, and DROPS the rest (reported, never silent)
    let primary: Vec<crate::graph::Claim> = (0..30)
        .map(|i| claim(&format!("p{i}"), "fact", &format!("facto relevante numero {i}")))
        .collect();
    let expanded: Vec<crate::graph::Claim> = (0..10)
        .map(|i| claim(&format!("e{i}"), "fact", &format!("versao antiga numero {i}")))
        .collect();
    let gates = vec![claim("g1", "gate", "regra binding que nunca sai")];
    let idioms: Vec<crate::graph::Claim> = (0..10)
        .map(|i| claim(&format!("i{i}"), "idiom", &format!("frase do user numero {i}")))
        .collect();
    let (s, dropped) = render_agent_sections(&super::MemoryInput {
        core_text: "base fixa",
        primary: &primary,
        expanded: &expanded,
        gates: &gates,
        idioms: &idioms,
        errors: &[],
        ctx_label: "projeto teste",
        budget: super::MEMORY_BUDGET_LITE,
        trabalhos: "",
    });
    // the binding rule ALWAYS enters
    assert!(s.contains("regra binding que nunca sai"));
    // the base ALWAYS enters
    assert!(s.contains("base fixa"));
    // the total is bounded (budget + the non-budgeted ctx line + the
    // first-gate guarantee)
    assert!(
        s.chars().count() <= super::MEMORY_BUDGET_LITE + 200,
        "budget exceeded: {} chars",
        s.chars().count()
    );
    // something was dropped and REPORTED
    assert!(!dropped.is_empty(), "the drop must be reported");
    // the top claims (rank order) enter before the tail
    assert!(s.contains("facto relevante numero 0"));
    // the expanded (lowest priority) is the first casualty
    assert!(dropped.iter().any(|d| d.contains("expandidas")));
}

#[test]
fn the_works_section_enters_the_lite_window() {
    // 5.68: the project's WORKS enter even in the LITE budget —
    // "consegues continuar???" is a LITE follow-up and, pre-5.68,
    // the answer was "nao sei" (the work's goal lived in the RAW,
    // archived out of the conversation, and in doxa claims outside
    // the top-claims window). The section is TIER 1: outside the
    // RAG budget, always
    let works = vec![
        crate::trabalhos::Trabalho {
            id: "tr-1".into(),
            titulo: "resolver o CI do API".into(),
            estado: crate::trabalhos::Estado::EmCurso,
            parte_de: None,
            desde: 1_000,
            atualizado: 1_000,
            notas: "package-lock desincronizado; falta o deploy".into(),
        },
        crate::trabalhos::Trabalho {
            id: "tr-2".into(),
            titulo: "regenerar o package-lock".into(),
            estado: crate::trabalhos::Estado::EmCurso,
            parte_de: Some("tr-1".into()),
            desde: 1_001,
            atualizado: 1_001,
            notas: String::new(),
        },
    ];
    let sec = crate::trabalhos::seccao(
        Some(r"C:\x\Lysis"),
        &[(r"C:\x\Lysis".to_string(), works)],
    );
    assert!(!sec.is_empty(), "the section is built");
    let (s, dropped) = render_agent_sections(&super::MemoryInput {
        core_text: "",
        primary: &[],
        expanded: &[],
        gates: &[],
        idioms: &[],
        errors: &[],
        ctx_label: "CWD: C:\\x\\Lysis",
        budget: super::MEMORY_BUDGET_LITE,
        trabalhos: &sec,
    });
    assert!(s.contains("### TRABALHOS (projeto Lysis"), "{s}");
    assert!(s.contains("resolver o CI do API"), "{s}");
    assert!(s.contains("package-lock desincronizado"), "{s}");
    // nothing dropped (the section is outside the budget, not in it)
    assert!(dropped.is_empty(), "{dropped:?}");
    // the total stays bounded: the budget + the section + the ctx line
    assert!(
        s.chars().count() <= super::MEMORY_BUDGET_LITE + sec.chars().count() + 200,
        "budget exceeded: {} chars",
        s.chars().count()
    );
}

#[test]
fn is_followup_detects_conversational_short_questions() {
    // short + in a session = a follow-up (the memory goes LITE)
    assert!(super::is_followup("estás pronto?"));
    assert!(super::is_followup("então estás a espera do quê?"));
    assert!(super::is_followup("o que falta?"));
    // a complex keyword = it asks for work, not a follow-up
    assert!(!super::is_followup("resolva o problema do deploy"));
    assert!(!super::is_followup("analisar a arquitetura do projeto"));
    // a long question is never a follow-up
    let long: String = "a".repeat(200);
    assert!(!super::is_followup(&long));
}

#[test]
fn the_agent_sse_carries_tool_calls_in_openai_chunks() {
    let message = json!({
        "role": "assistant",
        "content": "a executar",
        "tool_calls": [{
            "id": "call_1",
            "type": "function",
            "function": {"name": "shell", "arguments": "{\"command\":\"ls\"}"}
        }]
    });
    let usage = json!({"prompt_tokens": 7, "completion_tokens": 3, "total_tokens": 10});
    let s = sse_message("a1", &message, "tool_calls", &usage);
    assert!(s.ends_with("data: [DONE]\n\n"));
    let lines: Vec<&str> = s.split("\n\n").filter(|l| !l.is_empty()).collect();
    // content + 1 tool_call + close + usage + DONE
    assert_eq!(lines.len(), 5);
    let parse = |l: &str| -> J {
        serde_json::from_str(l.strip_prefix("data: ").unwrap()).unwrap()
    };
    let tc = parse(lines[1]);
    assert_eq!(
        tc["choices"][0]["delta"]["tool_calls"][0]["id"],
        "call_1"
    );
    assert_eq!(
        tc["choices"][0]["delta"]["tool_calls"][0]["function"]["name"],
        "shell"
    );
    assert_eq!(
        parse(lines[2])["choices"][0]["finish_reason"],
        "tool_calls"
    );
    // the upstream's usage arrives as-is (fix stream_options)
    assert_eq!(parse(lines[3])["usage"]["total_tokens"], 10);
}

fn hint_claim(id: &str, et: i64) -> retrieval::Scored {
    retrieval::Scored {
        claim: crate::graph::Claim {
            id: id.to_string(),
            text: "facto".to_string(),
            status: "verified".to_string(),
            score: 0.9,
            source: "user".to_string(),
            created: 1,
            updated: 1,
            domain: "geral".to_string(),
            kind: "fact".to_string(),
            sensitivity: "personal".to_string(),
            attrs: "{}".to_string(),
            event_time: et,
        },
        score: 1.0,
        rel: 1.0,
        label: None,
    }
}

#[test]
fn date_hints_focus_the_anchored_date() {
    // g13: the question anchors 22/10/2026; the primary has claims from
    // 22/10 (right one) and from 19/11 (the one the 8B was confusing)
    let on = crate::raw::parse_date("2026-10-22").unwrap();
    let off = crate::raw::parse_date("2026-11-19").unwrap();
    let primary = vec![hint_claim("c1", on), hint_claim("c2", off)];
    let h = integration_hints(
        "Antes da mudanca de 22 de outubro de 2026, qual era o problema?",
        &primary,
    );
    assert!(h.contains("[DATA]"), "deve dar a dica de data: {h}");
    assert!(h.contains("2026-10-22"), "a data formatada: {h}");
}

#[test]
fn date_hints_inactive_if_all_on_the_same_dates() {
    // g16: all the claims are from 23/10/2026 -> no contrast, no
    // hint (the prompt stays identical to the one from before)
    let on = crate::raw::parse_date("2026-10-23").unwrap();
    let primary = vec![hint_claim("c1", on), hint_claim("c2", on)];
    let h = integration_hints("na sessao de 23 de outubro de 2026", &primary);
    assert!(!h.contains("[DATA]"), "must not give a date hint: {h}");
}

#[test]
fn date_hints_inactive_without_a_date_in_the_question() {
    let on = crate::raw::parse_date("2026-10-22").unwrap();
    let off = crate::raw::parse_date("2026-11-19").unwrap();
    let primary = vec![hint_claim("c1", on), hint_claim("c2", off)];
    let h = integration_hints("qual e a arquitetura do backend?", &primary);
    assert!(!h.contains("[DATA]"), "no date in the question, no hint: {h}");
}

#[test]
fn dominance_hints_focus_the_overwhelmingly_relevant_claim() {
    // g09: the #1 has rel 1.94 vs 1.06 (>1.5x) -> dominance hint
    let mut primary = vec![hint_claim("c1", 0), hint_claim("c2", 0)];
    primary[0].rel = 1.94;
    primary[1].rel = 1.06;
    let h = integration_hints("qual e a causa do erro 520?", &primary);
    assert!(h.contains("[DOMINANCIA]"), "must give the hint: {h}");
    assert!(h.contains("c1"), "names the dominant claim: {h}");
}

#[test]
fn dominance_hints_name_the_unique_terms_of_the_question() {
    // g09: "CAMP"/"overview" only appear in claim #1; the
    // rest touch the generic theme ("erro 520") — the 8B
    // was answering with another real 520 incident from memory
    let mut top = hint_claim("c1", 0);
    top.claim.text = "a pagina overview da app CAMP mostra erro 520".to_string();
    top.rel = 1.94;
    let mut other = hint_claim("c2", 0);
    other.claim.text = "erro 520 no ambiente de teste".to_string();
    other.rel = 1.06;
    let primary = vec![top, other];
    let h = integration_hints(
        "Qual e a causa do erro 520 na pagina de overview do CAMP?",
        &primary,
    );
    assert!(h.contains("[DOMINANCIA]"), "must give the hint: {h}");
    assert!(h.contains("'camp'"), "must name the unique term: {h}");
    assert!(h.contains("'overview'"), "must name 'overview': {h}");
    assert!(!h.contains("'erro'"), "'erro' appears in both: not unique: {h}");
}

#[test]
fn dominance_hints_inactive_below_the_threshold() {
    // rel 1.4 vs 1.0 (1.4x < 1.5x) -> no hint
    let mut primary = vec![hint_claim("c1", 0), hint_claim("c2", 0)];
    primary[0].rel = 1.4;
    primary[1].rel = 1.0;
    let h = integration_hints("qual e a causa do erro 520?", &primary);
    assert!(!h.contains("[DOMINANCIA]"), "abaixo do limiar, sem dica: {h}");
}

#[test]
fn hints_empty_without_date_nor_dominance() {
    let primary = vec![hint_claim("c1", 0), hint_claim("c2", 0)];
    let h = integration_hints("qual e o padrao de qualidade?", &primary);
    assert!(h.is_empty(), "sem data nem dominancia, prompt vazio: {h}");
}

/// helper of the block's tests: create the identity record
/// (attribute marker + username + name) in the given graph
fn make_identity_record(g: &crate::graph::Graph, username: &str) {
    let id = g.next_claim_id().unwrap();
    g.create_claim(
        &id,
        &crate::graph::ClaimDraft {
            text: format!(
                "Identidade do user: o user chama-se Anacleto \
(username na maquina: {username}). O agente trata o user por \
'Anacleto' (sem artigo)."
            ),
            status: "verified".into(),
            score: 1.0,
            source: "user".into(),
            domain: "geral".into(),
            kind: "preference".into(),
            sensitivity: "personal".into(),
            attrs: format!(
                "{{\"tipo\":\"identidade\",\"username\":\
\"{username}\",\"name\":\"Anacleto\"}}"
            ),
            event_time: 0,
        },
    )
    .unwrap();
}

#[test]
fn system_context_includes_the_identity_record() {
    // trail B: the identity record (attribute marker +
    // the machine's username) enters the block — the username ->
    // name alias is the graph's knowledge, not code
    let g = crate::graph::Graph::open(":memory:").unwrap();
    let user = machine_username();
    make_identity_record(&g, &user);
    let b = system_context_block(&g);
    assert!(
        b.contains("## SYSTEM CONTEXT"),
        "missing the block header: {b}"
    );
    assert!(b.contains(&user), "missing the machine username: {b}");
    assert!(b.contains("Anacleto"), "missing the identity record: {b}");
}

#[test]
fn system_context_without_record_only_username() {
    // trail B (fail-soft): without the identity record the block
    // shows only the username — nothing breaks, no placeholder
    let g = crate::graph::Graph::open(":memory:").unwrap();
    let b = system_context_block(&g);
    assert!(
        b.contains("## SYSTEM CONTEXT"),
        "missing the block header: {b}"
    );
    assert!(b.contains(&machine_username()), "missing the username: {b}");
    assert!(!b.contains("Anacleto"), "there must be no record: {b}");
}

#[test]
fn now_tail_has_identity_and_context() {
    // trail B: the "now" facts at the end of the system (the
    // measurement: in the middle of the prompt the 8B loses them in the
    // long answers) — identity of the record + the caller's context;
    // empty when there is nothing to repeat
    let g = crate::graph::Graph::open(":memory:").unwrap();
    make_identity_record(&g, &machine_username());
    let b = now_tail_block(&g, "CLI interativa. Projeto: nous", "qual e a arquitetura?");
    assert!(b.contains("The user's name is Anacleto"), "missing the identity: {b}");
    // the user measured in the TUI: the article of the previous phrase
    // ("o user e o Anacleto") made the model address the user
    // as "O Anacleto" — the form with article cannot appear
    assert!(!b.contains("the Anacleto"), "article on the name: {b}");
    assert!(
        b.contains("Current context of the user: CLI interativa. Projeto: nous"),
        "missing the context: {b}"
    );
    // no record + unknown context: only the
    // unconditional bridge of 5.6.1 (the rest is fail-soft)
    let g2 = crate::graph::Graph::open(":memory:").unwrap();
    let b1 = now_tail_block(&g2, "desconhecido", "qual e a arquitetura?");
    assert!(b1.contains("HAS internet access"), "missing the bridge: {b1}");
    assert!(!b1.contains("Current context"), "there must be no ctx: {b1}");
    // known context without a record: context + bridge
    let b2 = now_tail_block(&g2, "projeto X", "qual e a arquitetura?");
    assert!(b2.contains("Current context of the user: projeto X"));
    assert!(b2.contains("HAS internet access"), "missing the bridge: {b2}");
    assert!(!b2.contains("Anacleto"), "there must be no identity: {b2}");
}

#[test]
fn now_bridge_mentions_the_name_only_if_the_question_touches_it() {
    // measured: the identity fact alone sits at the border in a
    // long prompt (the combined question alternated between "Anacleto"
    // and "o nome nao esta mencionado" depending on the caller's ctx);
    // the bridge repeats the fact in the language of the question, but only
    // when the question touches it — the rest of the prompt doesn't change
    let g = crate::graph::Graph::open(":memory:").unwrap();
    make_identity_record(&g, &machine_username());
    let ctx = "CLI interativa (REPL). CWD: x. Projeto atual: nous";
    // the bridge is the fact repeated in the language of the question — its own
    // phrase (the identity base line always appears)
    let bridge = "The question touches the user's name";
    let b = now_tail_block(&g, ctx, "Como me chamo e em que projeto estamos?");
    assert!(
        b.contains("The user's name is Anacleto. Address the user as Anacleto (the name exactly as it is: no article"),
        "missing the bridge: {b}"
    );
    assert!(b.contains(bridge), "missing the bridge: {b}");
    let b2 = now_tail_block(&g, ctx, "qual e o meu nome?");
    assert!(b2.contains(bridge), "missing the bridge: {b2}");
    // question that doesn't touch the name: no bridge (prompt identical to
    // the previous one — which protects the golden set)
    let b3 = now_tail_block(&g, ctx, "qual e o padrao de qualidade de codigo?");
    assert!(!b3.contains(bridge), "ponte indevida: {b3}");
    // no identity record: a question that touches the name does not
    // generate a bridge (fail-soft)
    let g2 = crate::graph::Graph::open(":memory:").unwrap();
    let b4 = now_tail_block(&g2, ctx, "Como me chamo?");
    assert!(!b4.contains(bridge), "ponte sem registo: {b4}");
}

#[test]
fn session_recent_builds_the_conversation_with_limit_and_truncation() {
    use crate::raw::RawEntry;
    fn par(i: i64, text: String, answer: Option<String>) -> RawEntry {
        RawEntry {
            ts: 100 + i,
            source: "cli".into(),
            text,
            context: None,
            answer,
            status: Some("ok".into()),
        }
    }
    // empty or without pairs (entry without an answer) = empty block
    // (no noise in the prompt)
    assert!(session_recent_block(&[], 8).is_empty());
    let sem = par(0, "oi".into(), None);
    assert!(session_recent_block(std::slice::from_ref(&sem), 8).is_empty());
    // 10 pairs, limit 8: the 2 oldest fall, chronological order
    let es: Vec<RawEntry> =
        (0..10).map(|i| par(i, format!("pergunta {i}"), Some(format!("resposta {i}")))).collect();
    let b = session_recent_block(&es, SESSION_RECENT_LIMIT);
    assert!(b.contains("CURRENT SESSION"), "{b}");
    assert!(!b.contains("pergunta 0"), "the oldest must fall: {b}");
    assert!(!b.contains("pergunta 1"), "the 2nd oldest must fall: {b}");
    assert!(b.contains("pergunta 2"), "{b}");
    assert!(b.contains("resposta 9"), "{b}");
    assert!(
        b.find("pergunta 2").unwrap() < b.find("pergunta 9").unwrap(),
        "chronological order: {b}"
    );
    // long parts truncate (400 chars + marker)
    let long = par(5, "x".repeat(1000), Some("y".repeat(1000)));
    let b2 = session_recent_block(std::slice::from_ref(&long), 8);
    assert!(!b2.contains(&"x".repeat(401)), "passou do teto: {b2}");
    assert!(b2.contains("..."), "sem marcador de truncacao: {b2}");
}

#[test]
fn plainify_removes_the_syntax_and_keeps_the_words() {
    // the pattern measured in the 44th (long technical answers):
    // headings, bold, lists, inline code, double spaces
    let md = "### Componentes principais da arquitetura:\n1. **O daemon** garante o estado, garantindo a persistencia.  \n- **Reforco** das ligacoes\n2. **Kernel** `qwen3:8b` em 127.0.0.1:8642";
    let p = plainify(md);
    assert!(!p.contains('#'), "{p}");
    assert!(!p.contains("**"), "{p}");
    assert!(!p.contains('`'), "{p}");
    assert!(p.contains("Componentes principais da arquitetura:"), "{p}");
    assert!(p.contains("O daemon garante o estado"), "{p}");
    assert!(p.contains("Reforco das ligacoes"), "{p}");
    assert!(p.contains("Kernel qwen3:8b em 127.0.0.1:8642"), "{p}");
    assert!(!p.contains("  \n"), "double space: {p}");
    // the paragraphs stay separated (structure preserved)
    assert_eq!(p.lines().count(), 4, "{p}");
}

#[test]
fn strip_italic_catches_the_adaptive_and_saves_the_literal() {
    // MEASURED: seeing the bold banned, the 8B switches to italics
    assert_eq!(
        plainify("propriedades como *name*, *gitlab_group* e *kind*"),
        "propriedades como name, gitlab_group e kind"
    );
    // spaces around = literal asterisk (multiplication)
    assert_eq!(plainify("O total e 2 * 3 unidades."), "O total e 2 * 3 unidades.");
    // a loose asterisk (without a pair) stays
    assert_eq!(plainify("nota * pendente"), "nota * pendente");
}

#[test]
fn plainify_does_not_touch_decimal_nor_clean_text() {
    assert_eq!(plainify("O custo e 1.5 GB por mes."), "O custo e 1.5 GB por mes.");
    assert_eq!(plainify("O projeto e o nous."), "O projeto e o nous.");
    // the secret token passes intact (the resolution is local)
    assert_eq!(
        plainify("A password e [[SEGREDO:c61]]."),
        "A password e [[SEGREDO:c61]]."
    );
    // a list marker without a space after it is not a list
    assert_eq!(plainify("-item"), "-item");
}

// the verses below are the MEASURED ones in the 8B kernel (asking for a
// poem in the TUI): the same verse, with and without line breaks
const MEASURED_VERSE: &str = "sob o efeito do infinito que me \
envolve e me abraça com o silencio do meu peito sinto a alma do \
meu ser";

#[test]
fn repetition_cuts_the_loop_of_lines() {
    // MEASURED 1 (56 repetitions until the token limit): here
    // 4 stanzas with breaks + the last one truncated
    let estrofe = "sob o efeito do infinito\nque me envolve e \
me abraça\ncom o silencio do meu peito\nsinto a alma do meu ser";
    let loop_ = format!(
        "{estrofe}\n\n{estrofe}\n\n{estrofe}\n\n{estrofe}\nque me envol"
    );
    let (t, was) = cut_repetition(&loop_);
    assert!(was);
    // keeps only what was said once: the first stanza
    assert_eq!(t, estrofe);
}

#[test]
fn repetition_cuts_the_word_loop_without_breaks() {
    // MEASURED 2 (running text): the verse (23 words) 4x
    // in a row, without any \n
    let loop_ = format!("{MEASURED_VERSE} {MEASURED_VERSE} {MEASURED_VERSE} {MEASURED_VERSE}");
    let (t, was) = cut_repetition(&loop_);
    assert!(was);
    assert_eq!(t, MEASURED_VERSE);
}

#[test]
fn repetition_two_blocks_does_not_cut() {
    // 2x in a row can be a legitimate refrain: don't cut
    let verso = "a rosa e a rosa e tambem o amor e a paz";
    let t2 = format!("{verso} {verso}");
    assert_eq!(cut_repetition(&t2), (t2.clone(), false));
    // in lines too
    let t2l = format!("{verso}\n{verso}");
    assert_eq!(cut_repetition(&t2l), (t2l.clone(), false));
}

#[test]
fn repetition_without_loop_comes_out_byte_for_byte() {
    // an eval's answer (golden style): it must not touch it
    let t = "O comando correto e dotnet test CLOAK.sln --no-build. \
O Anacleto prefere o ambiente WSL (Ubuntu) em Windows, pois \
considera que e mais confiavel.";
    assert_eq!(cut_repetition(t), (t.to_string(), false));
}

#[test]
fn repetition_preserves_the_part_before_the_loop() {
    // a loop that starts mid-way: keeps the introduction + 1 block
    let t = "Aqui vai:\nsim sim sim\nsim sim sim\nsim sim sim\nfim";
    let (t2, was) = cut_repetition(&t);
    assert!(was);
    assert_eq!(t2, "Aqui vai:\nsim sim sim");
}

#[test]
fn repetition_normalizes_cases_and_punctuation() {
    // the 8B varies the punctuation/cases inside the loop: the
    // normalized comparison catches it
    let t = "Ola mundo! ola mundo. OLA MUNDO!!";
    let (t2, was) = cut_repetition(t);
    assert!(was);
    assert_eq!(t2, "Ola mundo!");
}

// build 5.6: the web as a source of the memory

#[test]
fn web_extracts_the_text_and_removes_script_and_style() {
    let html = "<html><head><title>t</title>\
<style>body {{ color: red; }}</style>\
<script>var x = 1; console.log('oi')</script></head>\
<body><h1>poema</h1><p>linha um</p><p>linha dois</p></body></html>";
    let t = extract_html_text(html);
    assert!(!t.contains("color: red"), "{t}");
    assert!(!t.contains("console.log"), "{t}");
    assert!(t.contains("poema"), "{t}");
    assert!(t.contains("linha um"), "{t}");
    assert!(t.contains("linha dois"), "{t}");
}

#[test]
fn web_decodes_entities_and_collapses_spaces() {
    let html = "<p>a&nbsp;b&amp;c</p><div>  x\t\t y </div>";
    let t = extract_html_text(html);
    assert!(t.contains("a b&c"), "{t}");
    assert!(t.contains("x y"), "{t}");
    assert!(!t.contains("  "), "{t}");
    // &amp;lt; decodes ONE time (to "&lt;", not to "<")
    assert_eq!(
        extract_html_text("<p>&amp;lt;</p>"),
        "&lt;"
    );
}

#[test]
fn web_keeps_the_line_breaks_of_the_block() {
    // the poem's formatting has to survive the extraction
    let html = "<div><p>sob o efeito</p><p>do infinito</p></div>";
    let t = extract_html_text(html);
    assert!(t.contains("sob o efeito\ndo infinito") || t.contains("sob o efeito\n\ndo infinito"), "{t}");
}

#[test]
fn web_chunks_respect_the_maximum_without_losing_text() {
    let texto = "abc def\nghi jkl\nmno pqr";
    let p = cut_into_chunks(&texto, 12);
    assert_eq!(p, vec!["abc def", "ghi jkl", "mno pqr"]);
    // everything arrives (nothing is lost in the partition)
    let juntado = p.join(" ");
    for w in ["abc", "def", "ghi", "jkl", "mno", "pqr"] {
        assert!(juntado.contains(w), "faltou {w}: {juntado}");
    }
}

#[test]
fn web_one_giant_line_splits_at_the_maximum() {
    let long: String = "x".repeat(30);
    let p = cut_into_chunks(&long, 10);
    assert_eq!(p.len(), 3);
    assert!(p.iter().all(|x| x.chars().count() == 10));
}

#[test]
fn run_shell_keeps_quotes_and_pipes() {
    // MEASURED: as an argument of cmd /C, 'echo "a b"' was returning
    // \"a b\" (the re-quoting of CreateProcess) — the .bat restores the
    // native parsing
    let out = run_shell("echo \"a b\"", "").unwrap();
    let s = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(s.contains("a b"), "{s}");
    assert!(out.status.success());
    // without the pollution of banner/prompt (the @echo off of the .bat)
    assert!(!s.to_lowercase().contains("microsoft windows"), "{s}");
    #[cfg(windows)]
    {
        // native pipe of the cmd (not of our process)
        let out = run_shell("echo hello | find /c /v \"\"", "").unwrap();
        let s = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(s.trim() == "1", "{s}");
    }
}

// --- 5.12 (P1.1): background processes ---

/// waits the state of a process (poll: the tests can't
/// depend on the exact time of the reap)
fn proc_wait_state(reg: &ProcReg, id: &str, est: u8, secs: u64) -> bool {
    let fim = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < fim {
        if reg.query(id).is_some_and(|(e, _, _)| e == est) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    reg.query(id).is_some_and(|(e, _, _)| e == est)
}

fn test_toolenv<'a>(
    reg: &'a Arc<ProcReg>,
    todos: &'a Mutex<HashMap<String, Vec<Task>>>,
) -> ToolEnv<'a> {
    ToolEnv {
        cmd_now: None,
        shell_stall_secs: 300,
        shell_cap_secs: 14400,
        inline_nudges: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        // 5.80: autonomous mode (off in tests unless a test sets it)
        autonomous: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        cwd: PathBuf::from("."),
        allow: vec!["echo".to_string(), "ping".to_string(), "sleep".to_string()],
        always: vec![],
        always_path: None,
        always_proj: vec![],
        always_proj_path: None,
        session: Arc::new(Mutex::new(Vec::new())),
        auth: None,
        sink: None,
        snap_rid: None,
        cancel: None,
        procs: Some(reg),
        todos: Some(todos),
        todo_key: Some("c:\\projeto-teste".to_string()),
        todos_path: None,
        tasks: None,
        alerts: None,
        db: None,
        data_dir: None,
        eb_guard: None,
        artifact: Arc::new(Mutex::new(None)),
        graph: None,
        notify: None,
        vault: None,
        exe: None,
        self_update_cfg: None,
        api_port: 8642,
        plugins: None, // 6.2: the tests have no plugins
    }
}

#[test]
fn proc_cap_cuts_the_head_and_keeps_the_end() {
    let mut s: String = "A".repeat(PROC_OUT_CAP / 2);
    proc_cap(&mut s);
    assert_eq!(s, "A".repeat(PROC_OUT_CAP / 2)); // inside the cap: nothing
    let mut s = format!("{}B", "A".repeat(PROC_OUT_CAP + 1000));
    proc_cap(&mut s);
    assert!(s.len() <= PROC_OUT_CAP + 30, "{}", s.len());
    assert!(s.starts_with("(inicio cortado)\n"), "{s}");
    assert!(s.ends_with('B'), "{s}"); // the end survives
    // cut at a char boundary (UTF-8: don't break an accent)
    let mut s = format!("{}ç{}", "A".repeat(PROC_OUT_CAP), "B".repeat(50));
    proc_cap(&mut s);
    assert!(s.starts_with("(inicio cortado)\n"));
}

#[test]
fn proc_launch_finishes_saves_state_and_output() {
    let reg = Arc::new(ProcReg::new());
    let (id, _pid) = reg
        .launch("echo saida-bg-teste", "", None, &|_| {})
        .unwrap();
    assert_eq!(id, "proc-1");
    // the reap closes the cycle: state 1 + code 0 + output
    assert!(proc_wait_state(&reg, &id, 1, 15), "did not finish");
    let (est, cod, output) = reg.query(&id).unwrap();
    assert_eq!((est, cod), (1, 0));
    assert!(output.contains("saida-bg-teste"), "{output}");
    // the table has the process with the short line
    let t = reg.table();
    assert!(t.len() == 1 && t[0].contains(&id) && t[0].contains("terminado"), "{t:?}");
    // unknown id = None
    assert!(reg.query("proc-99").is_none());
}

// 5.54: the terminal's panel (read-only) — the list() gives a snapshot
// of every process (id, cmd, state, code, elapsed, output)
#[test]
fn proc_list_gives_the_terminal_snapshot() {
    let reg = Arc::new(ProcReg::new());
    // empty table = empty panel
    assert!(reg.list().is_empty(), "no processes, no terminals");
    let (id, _pid) = reg
        .launch("echo saida-terminais", "", None, &|_| {})
        .unwrap();
    let snap = reg.list();
    assert_eq!(snap.len(), 1, "one process, one terminal line");
    let t = &snap[0];
    assert_eq!(t["id"], id);
    assert!(t["cmd"].as_str().unwrap().contains("saida-terminais"));
    assert!(t["estado"].as_str().is_some(), "the state is a string");
    assert!(t["output"].as_str().is_some(), "the output is carried");
    // the pid is a number
    assert!(t["pid"].is_u64());
    // the elapsed is a number (ms)
    assert!(t["ms"].is_u64());
}

#[test]
fn proc_kill_a_running_process() {
    let reg = Arc::new(ProcReg::new());
    // a command that takes a while (60s): killed mid-way
    let cmd = if cfg!(windows) {
        "ping -n 60 127.0.0.1"
    } else {
        "sleep 60"
    };
    let (id, _pid) = reg.launch(cmd, "", None, &|_| {}).unwrap();
    // running until the kill (give the spawn some time)
    std::thread::sleep(Duration::from_millis(300));
    assert!(reg.query(&id).is_some_and(|(e, _, _)| e == 0), "not running");
    reg.kill(&id).unwrap();
    // the kill fixes the state ALREADY (the reap only confirms)
    assert!(reg.query(&id).is_some_and(|(e, _, _)| e == 2), "did not die");
    // killing again = clear error (it's no longer running)
    assert!(reg.kill(&id).is_err());
    // and the one that never launched = clear error
    assert!(reg.kill("proc-99").is_err());
}

// 5.17.5: the persistence (a restart is no longer amnesia)
#[test]
fn proc_persist_survives_a_restart() {
    let dir = std::env::temp_dir().join(format!(
        "nous-proc-persist-{}",
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("procs.json");
    let _ = std::fs::remove_file(&path);
    let reg = Arc::new(ProcReg::with_path(path.clone()));
    // the command is platform-native: `echo` is a shell builtin on
    // Unix (not an executable), so the test uses the `sh -c` wrapper
    // there (the Windows path keeps `echo` via the .bat wrapper)
    let cmd = if cfg!(windows) {
        "echo persist-teste"
    } else {
        "sh -c 'echo persist-teste'"
    };
    let (id, _) = reg.launch(cmd, "", None, &|_| {}).unwrap();
    assert!(proc_wait_state(&reg, &id, 1, 15), "did not finish");
    // the entry is on disk (estado 1 = finished, code 0). The save
    // follows the state change (the reap thread): wait for it
    let mut raw = String::new();
    for _ in 0..50 {
        raw = std::fs::read_to_string(&path).unwrap_or_default();
        if raw.contains("\"estado\":1") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(raw.contains(&id), "file without the entry: {raw}");
    assert!(raw.contains("\"estado\":1"), "estado not persisted: {raw}");
    // the "restart": a new table, the same file
    let reg2 = Arc::new(ProcReg::with_path(path.clone()));
    reg2.restore(&|_| {});
    let (est, cod, out) = reg2.query(&id).unwrap();
    assert_eq!((est, cod), (1, 0));
    assert!(out.contains("persist-teste"), "{out}");
    // the ids never repeat after the restore
    let (id2, _) = reg2
        .launch("echo mais-um", "", None, &|_| {})
        .unwrap();
    assert_ne!(id2, id, "id reuse after restore: {id2}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn proc_running_at_restart_comes_back_lost() {
    let dir = std::env::temp_dir().join(format!(
        "nous-proc-lost-{}",
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("procs.json");
    let _ = std::fs::remove_file(&path);
    let reg = Arc::new(ProcReg::with_path(path.clone()));
    let cmd = if cfg!(windows) {
        "ping -n 60 127.0.0.1"
    } else {
        "sleep 60"
    };
    let (id, _) = reg.launch(cmd, "", None, &|_| {}).unwrap();
    // running + on disk as estado 0
    assert!(reg.query(&id).is_some_and(|(e, _, _)| e == 0), "not running");
    let raw = std::fs::read_to_string(&path).unwrap();
    assert!(raw.contains("\"estado\":0"), "not persisted as running: {raw}");
    // the "restart": the table comes back and the process is lost
    // (the child's handle died with the old daemon)
    let reg2 = Arc::new(ProcReg::with_path(path.clone()));
    reg2.restore(&|_| {});
    assert!(reg2.query(&id).is_some_and(|(e, _, _)| e == 3), "not lost");
    // the lost one cannot be killed from here (no handle)
    assert!(reg2.kill(&id).is_err(), "killed a lost process");
    // the real daemon (the handle) still kills the real one
    reg.kill(&id).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn proc_persist_corrupt_file_starts_empty() {
    let dir = std::env::temp_dir().join(format!(
        "nous-proc-corrupt-{}",
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("procs.json");
    std::fs::write(&path, "{invalid").unwrap();
    let reg = Arc::new(ProcReg::with_path(path.clone()));
    reg.restore(&|_| {});
    assert!(reg.table().is_empty(), "corrupt file resurrected procs");
    // and the next save overwrites the corruption with valid json
    let (id, _) = reg
        .launch("echo depois-corrupcao", "", None, &|_| {})
        .unwrap();
    assert!(proc_wait_state(&reg, &id, 1, 15), "did not finish");
    let raw = std::fs::read_to_string(&path).unwrap();
    let v: Vec<serde_json::Value> = serde_json::from_str(&raw)
        .expect("the file is not valid json");
    assert!(!v.is_empty(), "{raw}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn proc_ending_alert_is_deterministic_once() {
    let dir = std::env::temp_dir().join(format!(
        "nous-proc-notif-{}",
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("procs.json");
    let _ = std::fs::remove_file(&path);
    let reg = Arc::new(ProcReg::with_path(path.clone()));
    let (id, _) = reg
        .launch("echo aviso-teste", "", None, &|_| {})
        .unwrap();
    assert!(proc_wait_state(&reg, &id, 1, 15), "did not finish");
    // due = the finished one without the alert sent
    let due = reg.due_endings();
    assert_eq!(due.len(), 1, "{due:?}");
    assert_eq!(due[0]["id"], id);
    assert_eq!(due[0]["codigo"], 0);
    reg.mark_notified(&id);
    reg.save(&|_| {});
    assert!(reg.due_endings().is_empty(), "still due after the mark");
    // the "restart": the flag is persisted (no re-alert)
    let reg2 = Arc::new(ProcReg::with_path(path.clone()));
    reg2.restore(&|_| {});
    assert!(reg2.due_endings().is_empty(), "re-alert after restart");
    let _ = std::fs::remove_dir_all(&dir);
}

/// the sink that keeps the events (the tests of P1.1/P1.2)
struct SinkCap(Arc<Mutex<Vec<J>>>);
impl StreamSink for SinkCap {
    fn delta(&self, _s: &str) -> bool {
        true
    }
    fn event(&self, ev: J) -> bool {
        self.0.lock().unwrap().push(ev);
        true
    }
}

#[test]
fn proc_events_on_the_sink_of_the_ask_that_launched() {
    let evs = Arc::new(Mutex::new(Vec::new()));
    let sink: Arc<dyn StreamSink> = Arc::new(SinkCap(evs.clone()));
    let reg = Arc::new(ProcReg::new());
    let (id, _) = reg.launch("echo bg-eventos", "", Some(&sink), &|_| {}).unwrap();
    assert!(proc_wait_state(&reg, &id, 1, 15), "did not finish");
    // the "terminado" event is emitted on the watcher thread AFTER
    // the state is set (MEASURED flaky: the state can be terminal
    // before the event reaches the sink) — wait for the event, not
    // just the state
    let fim = Instant::now() + Duration::from_secs(15);
    while evs.lock().unwrap().len() < 2 && Instant::now() < fim {
        std::thread::sleep(Duration::from_millis(20));
    }
    let evs = evs.lock().unwrap();
    let ts: Vec<&str> = evs.iter().filter_map(|e| e["t"].as_str()).collect();
    assert_eq!(ts, vec!["proc", "proc"], "{evs:?}");
    assert_eq!(evs[0]["estado"], "arrancado");
    assert_eq!(evs[1]["estado"], "terminado");
    assert_eq!(evs[0]["id"], id);
}

// 5.16n: the chat path's sink — the text deltas are DROPPED (the
// preview is not validated yet; the final answer comes via the
// "f" event), but the events (the process) pass through and the
// client state is reported
#[test]
fn the_validated_sink_drops_deltas_and_passes_events() {
    let evs = Arc::new(Mutex::new(Vec::new()));
    let inner: Arc<dyn StreamSink> = Arc::new(SinkCap(evs.clone()));
    let sink = ValidatedSink { real: inner };
    // a delta is dropped (it does not reach the inner sink)
    assert!(sink.delta("nao valido"));
    assert!(evs.lock().unwrap().is_empty(), "the delta leaked");
    // an event passes through (the process is still visible)
    sink.event(json!({"t": "tool", "name": "memory_record"}));
    let evs = evs.lock().unwrap();
    assert_eq!(evs.len(), 1, "the event did not pass");
    assert_eq!(evs[0]["t"], "tool");
    assert_eq!(evs[0]["name"], "memory_record");
    // the client state is reported (not cancelled)
    assert!(!sink.cancelled());
}

#[test]
fn run_background_without_an_interactive_session_is_an_error() {
    let env = ToolEnv {
        cmd_now: None,
        shell_stall_secs: 300,
        shell_cap_secs: 14400,
        inline_nudges: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        // 5.80: autonomous mode (off in tests unless a test sets it)
        autonomous: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        cwd: PathBuf::from("."),
        allow: vec!["echo".to_string()],
        always: vec![],
        always_path: None,
        always_proj: vec![],
        always_proj_path: None,
        session: Arc::new(Mutex::new(Vec::new())),
        auth: None,
        sink: None,
        snap_rid: None,
        cancel: None,
        procs: None, // no stream: no background
        todos: None,
        todo_key: None,
        todos_path: None,
        tasks: None,
        alerts: None,
        db: None,
        data_dir: None,
        eb_guard: None,
        artifact: Arc::new(Mutex::new(None)),
        graph: None,
        notify: None,
        vault: None,
        exe: None,
        self_update_cfg: None,
        api_port: 8642,
        plugins: None, // 6.2: the tests have no plugins
    };
    let args = json!({"cmd": "echo x", "background": true});
    let r = tool_run(Some(&env), &args, &|_| {});
    assert!(
        matches!(&r, ToolResult::Error(_)),
        "{}",
        toolres_str(&r)
    );
}

/// the ToolResult doesn't implement Debug: the description for the
/// test's asserts
fn toolres_str(r: &ToolResult) -> String {
    match r {
        ToolResult::Material(s) => format!("material: {s}"),
        ToolResult::Empty(s) => format!("vazio: {s}"),
        ToolResult::Error(s) => format!("erro: {s}"),
        ToolResult::Approval { server, .. } => format!("aprovacao: {server}"),
    }
}

#[test]
fn run_background_registers_and_consults_process() {
    let reg = Arc::new(ProcReg::new());
    let todos = Mutex::new(HashMap::new());
    let env = test_toolenv(&reg, &todos);
    let args = json!({"cmd": "echo bg-da-tool", "background": true});
    let r = tool_run(Some(&env), &args, &|_| {});
    match r {
        ToolResult::Material(s) => {
            assert!(s.contains("proc-1"), "{s}");
            assert!(s.contains("process_check"), "{s}");
        }
        other => panic!("expected material, got: {}", toolres_str(&other)),
    }
    // the process finished and the consult tool returns the output
    assert!(proc_wait_state(&reg, "proc-1", 1, 15), "did not finish");
    let mut env2 = test_toolenv(&reg, &todos);
    let r = tool_process_check(Some(&mut env2), &json!({}));
    match r {
        ToolResult::Material(t) => assert!(t.contains("proc-1"), "{t}"),
        other => panic!("esperava a tabela, veio: {}", toolres_str(&other)),
    }
    let mut env3 = test_toolenv(&reg, &todos);
    let r = tool_process_check(Some(&mut env3), &json!({"id": "proc-1"}));
    match r {
        ToolResult::Material(s) => assert!(s.contains("bg-da-tool"), "{s}"),
        other => panic!("esperava a saida, veio: {}", toolres_str(&other)),
    }
    // unknown id = guiding error (the table without id)
    let mut env4 = test_toolenv(&reg, &todos);
    let r = tool_process_check(Some(&mut env4), &json!({"id": "proc-99"}));
    match r {
        ToolResult::Error(e) => assert!(e.contains("proc-99"), "{e}"),
        other => panic!("expected error, got: {}", toolres_str(&other)),
    }
    // process_kill without id = clear error
    let mut env5 = test_toolenv(&reg, &todos);
    let r = tool_process_kill(Some(&mut env5), &json!({}));
    match r {
        ToolResult::Error(e) => assert!(e.contains("id"), "{e}"),
        other => panic!("expected error, got: {}", toolres_str(&other)),
    }
}

// --- 5.12 (P1.3): the self-confidence of the long loop ---

#[test]
fn loop_decision_nudge_on_repetition_and_cut_on_the_3rd() {
    assert_eq!(loop_decision(1), LoopCall::Run);
    assert_eq!(loop_decision(2), LoopCall::Nudge);
    assert_eq!(loop_decision(3), LoopCall::Force);
    assert_eq!(loop_decision(99), LoopCall::Force);
}

#[test]
fn call_key_differentiates_other_tools_and_other_args() {
    let a1 = call_key("file_read", &json!({"path": "src/main.rs"}));
    let a2 = call_key("file_read", &json!({"path": "src/main.rs"}));
    let b = call_key("file_read", &json!({"path": "src/daemon.rs"}));
    let c = call_key("file_glob", &json!({"path": "src/main.rs"}));
    assert_eq!(a1, a2); // the SAME call (the stuck)
    assert_ne!(a1, b); // other arguments = different work
    assert_ne!(a1, c); // other tool = different work
}

#[test]
fn chat_rounds_is_bounded() {
    assert_eq!(chat_rounds(0), 2); // the minimum
    assert_eq!(chat_rounds(8), 8); // the default
    assert_eq!(chat_rounds(6), 6); // the old value keeps working
    assert_eq!(chat_rounds(40), 40); // the cap (raised for the continuous task)
    assert_eq!(chat_rounds(99), 40); // the config only suggests
}

#[test]
fn prune_old_tool_results_keeps_recent_and_bounds_context() {
    // a small threshold so the test is deterministic regardless of the
    // production constant; keep the last 2 tool results
    let threshold = 1000usize;
    let keep = 2usize;
    let big = "x".repeat(900); // each tool result is 900 chars
    // build: system + user + 5 (assistant+tool) rounds
    let mut msgs: Vec<J> = vec![
        json!({"role": "system", "content": "sys"}),
        json!({"role": "user", "content": "do the task"}),
    ];
    for i in 0..5 {
        msgs.push(json!({"role": "assistant", "tool_calls": [{"id": format!("c{i}")}]}));
        msgs.push(json!({"role": "tool", "tool_call_id": format!("c{i}"), "content": big.clone()}));
    }
    // total = 5 * 900 (tools) + a little = well over 1000
    let (pruned, freed) = prune_old_tool_results(&mut msgs, threshold, keep);
    // 5 tool results, keep 2 -> prune 3
    assert_eq!(pruned, 3);
    assert_eq!(freed, 900 * 3);
    // the 3 oldest tool results are now the marker (role/tool_call_id kept)
    for i in 0..3 {
        let ti = 2 + i * 2 + 1; // the tool message index of round i
        let m = &msgs[ti];
        assert_eq!(m.get("role").and_then(|r| r.as_str()), Some("tool"));
        let expected_id = format!("c{i}");
        assert_eq!(m.get("tool_call_id").and_then(|r| r.as_str()), Some(expected_id.as_str()));
        assert!(m.get("content").and_then(|c| c.as_str()).unwrap().starts_with("[pruned to save context"));
    }
    // the 2 most recent tool results are INTACT
    for i in 3..5 {
        let ti = 2 + i * 2 + 1;
        assert_eq!(msgs[ti].get("content").and_then(|c| c.as_str()), Some(big.as_str()));
    }
    // the system + user + assistant turns are untouched
    assert_eq!(msgs[0].get("content").and_then(|c| c.as_str()), Some("sys"));
    assert_eq!(msgs[1].get("content").and_then(|c| c.as_str()), Some("do the task"));
    // idempotent: pruning again changes nothing (already below the bound,
    // and the pruned ones carry the marker)
    let (p2, f2) = prune_old_tool_results(&mut msgs, threshold, keep);
    assert_eq!((p2, f2), (0, 0));
}

#[test]
fn prune_old_tool_results_is_noop_under_threshold() {
    // small content: nothing to prune
    let mut msgs: Vec<J> = vec![
        json!({"role": "system", "content": "sys"}),
        json!({"role": "tool", "tool_call_id": "c1", "content": "short"}),
        json!({"role": "tool", "tool_call_id": "c2", "content": "short"}),
    ];
    let (pruned, freed) = prune_old_tool_results(&mut msgs, 10_000, 2);
    assert_eq!((pruned, freed), (0, 0));
    assert_eq!(msgs[1].get("content").and_then(|c| c.as_str()), Some("short"));
    // and a no-op when there are too few tool results to prune
    let mut msgs2: Vec<J> = vec![
        json!({"role": "system", "content": "x".repeat(5000)}),
        json!({"role": "tool", "tool_call_id": "c1", "content": "x".repeat(5000)}),
    ];
    let (p, f) = prune_old_tool_results(&mut msgs2, 1000, 2);
    assert_eq!((p, f), (0, 0)); // 1 tool result <= keep(2) -> nothing to prune
}

#[test]
fn subagent_tool_names_enforces_the_depth_cap() {
    // a sub-agent never receives the `task` tool (no recursion),
    // whatever the def lists (a configurable .toml could list it)
    let tools = vec![
        "file_read".to_string(),
        "task".to_string(),
        "file_write".to_string(),
        "file_edit".to_string(),
        "run".to_string(),
    ];
    // review OFF: only `task` is removed (the depth cap)
    assert_eq!(
        subagent_tool_names(&tools, false),
        vec![
            "file_read".to_string(),
            "file_write".to_string(),
            "file_edit".to_string(),
            "run".to_string()
        ]
    );
    // review ON: `task` AND the write tools are removed
    assert_eq!(
        subagent_tool_names(&tools, true),
        vec!["file_read".to_string(), "run".to_string()]
    );
    // a def that lists only `task` ends with an empty toolset
    assert!(subagent_tool_names(&["task".to_string()], false).is_empty());
}

// --- 5.12 (P1.4): the sub-agents (the task tool) ---

// 5.54: the sub_type_validate/sub_toolset/SubTipo tests were removed
// with those functions (the dispatch now uses the SubagentDef from the
// subagents registry). The registry's own tests (src/subagents.rs)
// cover the new path: the fixed defs (explore + general) have the same
// tools/system as the old sub_toolset/sub_system; a configurable from
// a toml loads; a corrupt toml is skipped; a name cannot shadow a
// fixed one

#[test]
fn the_fixed_subagents_are_in_the_registry() {
    use crate::subagents::fixed_defs;
    let defs = fixed_defs();
    let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
    assert!(names.contains(&"explore"));
    assert!(names.contains(&"general"));
    // the fixed ones are bounded (no plan, no canvas, no MCP)
    for d in &defs {
        assert!(!d.tools.iter().any(|t| t == "todo"));
        assert!(!d.tools.iter().any(|t| t == "canvas_draw"));
        assert!(!d.tools.iter().any(|t| t == "process_check"));
    }
    // explore is read-only; general can write
    let e = defs.iter().find(|d| d.name == "explore").unwrap();
    assert!(!e.tools.iter().any(|t| t == "file_write"));
    let g = defs.iter().find(|d| d.name == "general").unwrap();
    assert!(g.tools.iter().any(|t| t == "file_write"));
}

#[test]
fn sub_batch_up_to_the_cap_in_parallel() {
    assert_eq!(sub_batch(0), Vec::<Vec<usize>>::new());
    assert_eq!(sub_batch(1), vec![vec![0]]);
    assert_eq!(sub_batch(2), vec![vec![0, 1]]);
    // the cap is SUB_PARALLEL_MAX (8, the continuous task): 8 fit in
    // one batch, the 9th waits, 16 = two full batches
    assert_eq!(
        sub_batch(SUB_PARALLEL_MAX),
        vec![vec![0, 1, 2, 3, 4, 5, 6, 7]]
    );
    assert_eq!(
        sub_batch(SUB_PARALLEL_MAX + 1),
        vec![
            vec![0, 1, 2, 3, 4, 5, 6, 7],
            vec![8]
        ]
    );
    assert_eq!(
        sub_batch(SUB_PARALLEL_MAX * 2),
        vec![
            vec![0, 1, 2, 3, 4, 5, 6, 7],
            vec![8, 9, 10, 11, 12, 13, 14, 15]
        ]
    );
}

#[test]
fn sub_summary_cuts_at_the_cap() {
    // inside the cap: untouched
    assert_eq!(sub_summary_cut("resumo curto"), "resumo curto");
    // exact: untouched
    let exact: String = std::iter::repeat('a').take(SUB_SUMMARY_MAX).collect();
    assert_eq!(sub_summary_cut(&exact), exact);
    // above: head cut with the marker
    let long: String = std::iter::repeat('a').take(SUB_SUMMARY_MAX + 500).collect();
    let c = sub_summary_cut(&long);
    assert!(c.chars().count() <= SUB_SUMMARY_MAX + 32);
    assert!(c.ends_with("[summary truncated at the cap]"));
}

// --- 5.12 (P2.1): the session per project (the CWD filter) ---

#[test]
fn p21_cwd_from_context_extracts_the_formats() {
    // TUI with a project (the format the TUI writes)
    let tui = "TUI interativa. CWD: C:\\Users\\x\\AI - Studies\\nous. Projeto atual: nous (detetado por .git)";
    assert_eq!(
        cwd_from_context(tui),
        Some("C:\\Users\\x\\AI - Studies\\nous".to_string())
    );
    // REPL without a project (the path goes to the end)
    let cli = "CLI interativa (REPL). CWD: C:\\proj";
    assert_eq!(cwd_from_context(cli), Some("C:\\proj".to_string()));
    // the path CAN contain ". " (dot + space) — the end is the
    // project's marker, not just any dot
    let dot = "TUI interativa. CWD: C:\\Docs. Final. Projeto atual: x (detetado por m)";
    assert_eq!(cwd_from_context(dot), Some("C:\\Docs. Final".to_string()));
    // the external agent (the proxy writes the directory between parentheses)
    let ext = "projeto 'AI - Studies' (directoria C:\\Users\\x\\AI - Studies)";
    assert_eq!(
        cwd_from_context(ext),
        Some("C:\\Users\\x\\AI - Studies".to_string())
    );
    // no recognizable CWD = None
    assert_eq!(cwd_from_context("desconhecido"), None);
    assert_eq!(cwd_from_context(""), None);
    assert_eq!(cwd_from_context("contexto livre do chamador"), None);
}

#[test]
fn p21_session_matches_by_project() {
    let mk = |ctx: Option<&str>| crate::raw::RawEntry {
        ts: 1,
        source: "cli".into(),
        text: "pergunta".into(),
        context: ctx.map(|s| s.to_string()),
        answer: Some("resposta".into()),
        status: Some("upstream".into()),
    };
    let a = mk(Some(
        "TUI interativa. CWD: C:\\projs\\A. Projeto atual: A (detetado por .git)",
    ));
    let b = mk(Some("TUI interativa. CWD: C:\\projs\\B"));
    let no_ctx = mk(None);
    let ctx_no_cwd = mk(Some("desconhecido"));
    // the SAME project matches (case-insensitive + the final
    // separator don't change the project)
    assert!(session_matches(Some("C:\\projs\\A"), &a));
    assert!(session_matches(Some("c:\\projs\\a\\"), &a));
    // another project = out
    assert!(!session_matches(Some("C:\\projs\\B"), &a));
    assert!(session_matches(Some("C:\\projs\\B"), &b));
    // without a context, or a context without a CWD = OUT (the agreed one)
    assert!(!session_matches(Some("C:\\projs\\A"), &no_ctx));
    assert!(!session_matches(Some("C:\\projs\\A"), &ctx_no_cwd));
    // without a filter (oracle/eval/external) = everything stays, byte for byte
    assert!(session_matches(None, &a));
    assert!(session_matches(None, &no_ctx));
    // empty cwd = no filter
    assert!(session_matches(Some("  "), &no_ctx));
}

#[test]
fn p21_ctx_with_cwd_guarantees_the_marker_in_the_raw() {
    // free ctx + CWD in the ask = the CWD is attached (it stays searchable)
    assert_eq!(
        ctx_with_cwd("smoke-p21", Some("C:\\projs\\A")),
        "smoke-p21. CWD: C:\\projs\\A"
    );
    // the TUI/REPL already carry the marker = as-is (without duplicating)
    let tui = "TUI interativa. CWD: C:\\projs\\A. Projeto atual: A (detetado por .git)";
    assert_eq!(ctx_with_cwd(tui, Some("C:\\projs\\A")), tui);
    // without a CWD in the ask = as-is (byte for byte)
    assert_eq!(ctx_with_cwd("smoke-p21", None), "smoke-p21");
    // empty CWD = as-is
    assert_eq!(ctx_with_cwd("smoke-p21", Some("  ")), "smoke-p21");
    // the round-trip: the attached ctx extracts the SAME CWD
    let c = ctx_with_cwd("smoke-p21", Some("C:\\projs\\A"));
    assert_eq!(
        cwd_from_context(&c),
        Some("C:\\projs\\A".to_string())
    );
}

// --- 5.12 (P1.2): the conversation's plan (the todo tool) ---

#[test]
fn todo_validate_invalid_state_and_limits() {
    // ok: the three states
    let ok = todo_validate(&json!([
        {"text": "ler o ficheiro", "state": "pending"},
        {"text": "editar", "state": "IN_PROGRESS"},
        {"text": "testar", "state": "done"}
    ]))
    .unwrap();
    assert_eq!(ok.len(), 3);
    assert_eq!(ok[1].state, "in_progress"); // normalized
    // invalid state = guiding error
    assert!(todo_validate(&json!([
        {"text": "x", "state": "feito"}
    ]))
    .is_err());
    // empty text = error
    assert!(todo_validate(&json!([
        {"text": "  ", "state": "pending"}
    ]))
    .is_err());
    // not a list = error
    assert!(todo_validate(&json!("x")).is_err());
    // above the cap = error
    let many: Vec<J> = (0..(TODO_TASKS_MAX + 1))
        .map(|i| json!({"text": format!("t{i}"), "state": "pending"}))
        .collect();
    assert!(todo_validate(&J::from(many)).is_err());
}

#[test]
fn todo_render_markers_by_state() {
    let ts = vec![
        Task {
            text: "a".into(),
            state: "pending".into(),
        },
        Task {
            text: "b".into(),
            state: "in_progress".into(),
        },
        Task {
            text: "c".into(),
            state: "done".into(),
        },
    ];
    let s = todo_render(&ts);
    assert!(s.contains("[ ] a"), "{s}");
    assert!(s.contains("[>] b"), "{s}");
    assert!(s.contains("[x] c"), "{s}");
    assert!(todo_render(&[]).is_empty());
}

#[test]
fn plan_has_pending_drives_the_auto_continue() {
    // the continuous task: the auto-continue runs while the plan has
    // any sub-task that is NOT done. pending/in_progress = the task is
    // not finished (continue); all done = the task is finished (stop);
    // empty plan = stop (no plan to continue)
    let pending = vec![Task {
        text: "a".into(),
        state: "pending".into(),
    }];
    assert!(plan_has_pending(&pending));
    let in_progress = vec![Task {
        text: "a".into(),
        state: "in_progress".into(),
    }];
    assert!(plan_has_pending(&in_progress));
    // a mix (one done, one pending) = still pending
    let mix = vec![
        Task {
            text: "a".into(),
            state: "done".into(),
        },
        Task {
            text: "b".into(),
            state: "pending".into(),
        },
    ];
    assert!(plan_has_pending(&mix));
    // all done = the task is finished
    let all_done = vec![
        Task {
            text: "a".into(),
            state: "done".into(),
        },
        Task {
            text: "b".into(),
            state: "done".into(),
        },
    ];
    assert!(!plan_has_pending(&all_done));
    // no plan = stop
    assert!(!plan_has_pending(&[]));
}

#[test]
fn plan_next_task_and_done_count_feed_the_progress() {
    // the next sub-task the auto-continue announces: the first
    // in_progress, else the first pending, else None (complete/empty)
    let plan = vec![
        Task {
            text: "feito".into(),
            state: "done".into(),
        },
        Task {
            text: "a fazer".into(),
            state: "pending".into(),
        },
        Task {
            text: "em curso".into(),
            state: "in_progress".into(),
        },
    ];
    // in_progress wins over pending
    assert_eq!(plan_next_task(&plan), Some("em curso"));
    // only pending (no in_progress) = the first pending
    let only_pending = vec![Task {
        text: "a fazer".into(),
        state: "pending".into(),
    }];
    assert_eq!(plan_next_task(&only_pending), Some("a fazer"));
    // all done = None (the task is finished)
    let all_done = vec![Task {
        text: "x".into(),
        state: "done".into(),
    }];
    assert_eq!(plan_next_task(&all_done), None);
    // empty plan = None
    assert_eq!(plan_next_task(&[]), None);
    // the progress: how many are done
    assert_eq!(plan_done_count(&plan), 1);
    assert_eq!(plan_done_count(&all_done), 1);
    assert_eq!(plan_done_count(&[]), 0);
}

#[test]
fn tool_todo_saves_replaces_clears_and_emits_event() {
    let reg = Arc::new(ProcReg::new());
    let todos = Mutex::new(HashMap::new());
    let evs_m = Arc::new(Mutex::new(Vec::new()));
    let sink: Arc<dyn StreamSink> = Arc::new(SinkCap(evs_m.clone()));
    // the tool doesn't have a shared env to inject the sink:
    // it builds one with the capture sink (the same path as the chat)
    let env = ToolEnv {
        cmd_now: None,
        shell_stall_secs: 300,
        shell_cap_secs: 14400,
        inline_nudges: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        // 5.80: autonomous mode (off in tests unless a test sets it)
        autonomous: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        cwd: PathBuf::from("."),
        allow: vec![],
        always: vec![],
        always_path: None,
        always_proj: vec![],
        always_proj_path: None,
        session: Arc::new(Mutex::new(Vec::new())),
        auth: None,
        sink: Some(sink),
        snap_rid: None,
        cancel: None,
        procs: Some(&reg),
        todos: Some(&todos),
        todo_key: Some("c:\\projeto-a".to_string()),
        todos_path: None,
        tasks: None,
        alerts: None,
        db: None,
        data_dir: None,
        eb_guard: None,
        artifact: Arc::new(Mutex::new(None)),
        graph: None,
        notify: None,
        vault: None,
        exe: None,
        self_update_cfg: None,
        api_port: 8642,
        plugins: None, // 6.2: the tests have no plugins
    };
    // creates the plan
    let r = tool_todo(
        Some(&env),
        &json!({"tasks": [
            {"text": "ler", "state": "in_progress"},
            {"text": "editar", "state": "pending"},
            {"text": "testar", "state": "pending"}
        ]}),
        &|_| {},
    );
    match r {
        ToolResult::Material(s) => {
            // 0 completed (the first is in_progress, the others
            // pending)
            assert!(s.contains("(0/3 done)"), "{s}");
            assert!(s.contains("[>] ler"), "{s}");
        }
        other => panic!("expected material, got: {}", toolres_str(&other)),
    }
    // saved under the CWD's key (the next ask's prompt reads here)
    assert!(todos.lock().unwrap().get("c:\\projeto-a").is_some());
    // the event was emitted (the TUI draws the block)
    let evs = evs_m.lock().unwrap();
    assert_eq!(evs[0]["t"], "todo");
    assert_eq!(evs[0]["tasks"].as_array().unwrap().len(), 3);
    drop(evs);
    // the second call REPLACES (the complete list)
    let r = tool_todo(
        Some(&env),
        &json!({"tasks": [
            {"text": "ler", "state": "done"},
            {"text": "editar", "state": "in_progress"}
        ]}),
        &|_| {},
    );
    match r {
        ToolResult::Material(s) => assert!(s.contains("(1/2 done)"), "{s}"),
        other => panic!("expected material, got: {}", toolres_str(&other)),
    }
    assert_eq!(
        todos.lock().unwrap().get("c:\\projeto-a").unwrap().len(),
        2
    );
    // a COMPLETE plan (all done) sends an EMPTY list to the TUI:
    // the fixed block hides (a finished plan is out of the way),
    // while the stored todos stay marked done (the next ask's
    // prompt knows the plan is complete)
    let r = tool_todo(
        Some(&env),
        &json!({"tasks": [
            {"text": "ler", "state": "done"},
            {"text": "editar", "state": "done"}
        ]}),
        &|_| {},
    );
    match r {
        ToolResult::Material(s) => assert!(s.contains("(2/2 done)"), "{s}"),
        other => panic!("expected material, got: {}", toolres_str(&other)),
    }
    // stored: still 2 (done) — the plan is complete, not cleared
    assert_eq!(
        todos.lock().unwrap().get("c:\\projeto-a").unwrap().len(),
        2
    );
    // the event sent an EMPTY list (the TUI hides the block)
    {
        let evs_guard = evs_m.lock().unwrap();
        let last = evs_guard.last().unwrap();
        assert_eq!(last["t"], "todo");
        assert_eq!(last["tasks"].as_array().unwrap().len(), 0);
    }
    // empty list = clear
    let r = tool_todo(Some(&env), &json!({"tasks": []}), &|_| {});
    match r {
        ToolResult::Material(s) => assert!(s == "plan cleared", "{s}"),
        other => panic!("expected material, got: {}", toolres_str(&other)),
    }
    assert!(todos.lock().unwrap().get("c:\\projeto-a").unwrap().is_empty());
    // another CWD = independent plan (the multi-project)
    let mut env_b = ToolEnv {
        cmd_now: None,
        shell_stall_secs: 300,
        shell_cap_secs: 14400,
        inline_nudges: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        // 5.80: autonomous mode (off in tests unless a test sets it)
        autonomous: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        cwd: PathBuf::from("."),
        allow: vec![],
        always: vec![],
        always_path: None,
        always_proj: vec![],
        always_proj_path: None,
        session: Arc::new(Mutex::new(Vec::new())),
        auth: None,
        sink: None,
        snap_rid: None,
        cancel: None,
        procs: Some(&reg),
        todos: Some(&todos),
        todo_key: Some("c:\\projeto-b".to_string()),
        todos_path: None,
        tasks: None,
        alerts: None,
        db: None,
        data_dir: None,
        eb_guard: None,
        artifact: Arc::new(Mutex::new(None)),
        graph: None,
        notify: None,
        vault: None,
        exe: None,
        self_update_cfg: None,
        api_port: 8642,
        plugins: None, // 6.2: the tests have no plugins
    };
    let _ = tool_todo(
        Some(&mut env_b),
        &json!({"tasks": [{"text": "x", "state": "pending"}]}),
        &|_| {},
    );
    assert!(todos.lock().unwrap().get("c:\\projeto-b").is_some());
    assert!(todos.lock().unwrap().get("c:\\projeto-a").unwrap().is_empty());
}

#[test]
fn parse_agent_action_final_and_fail_safe() {
    // pure action (the contract's format)
    match parse_agent_reply("[ACAO: dir src]") {
        AgentDecision::Action(c) => assert_eq!(c, "dir src"),
        other => panic!("esperava acao, veio: {other:?}"),
    }
    // the marker in mixed case + spaces (the 8B varies)
    match parse_agent_reply("  [acao:   dir src   ]  ") {
        AgentDecision::Action(c) => assert_eq!(c, "dir src"),
        other => panic!("esperava acao, veio: {other:?}"),
    }
    // pure final
    match parse_agent_reply("[FIM: O diretorio src tem 31 ficheiros .rs.]") {
        AgentDecision::Final(a) => assert_eq!(a, "O diretorio src tem 31 ficheiros .rs."),
        other => panic!("esperava fim, veio: {other:?}"),
    }
    // without a marker: fail-safe = final (NEVER action — in doubt,
    // nothing is executed)
    match parse_agent_reply("Vou verificar os ficheiros de src.") {
        AgentDecision::Final(a) => assert!(a.contains("verificar")),
        other => panic!("esperava fim, veio: {other:?}"),
    }
    // empty action = the model lost the contract: fail-safe
    match parse_agent_reply("[ACAO: ]") {
        AgentDecision::Final(_) => {}
        other => panic!("esperava fim (acao vazia), veio: {other:?}"),
    }
    // a too-long "command" (narrative with a marker): fail-safe
    let long = format!("[ACAO: {}]", "x".repeat(AGENT_CMD_CAP + 1));
    match parse_agent_reply(&long) {
        AgentDecision::Final(_) => {}
        other => panic!("esperava fim (cmd longo), veio: {other:?}"),
    }
    // the two markers: the action wins (the command always passes
    // through the caller's policy, which by default asks)
    match parse_agent_reply("[ACAO: dir src] [FIM: ja esta feito]") {
        AgentDecision::Action(c) => assert_eq!(c, "dir src"),
        other => panic!("esperava acao, veio: {other:?}"),
    }
}

#[test]
fn parse_agent_memory_and_priority() {
    // pure memory
    match parse_agent_reply("[MEMORIA: Que modelo e o cerebro do Nous?]") {
        AgentDecision::Memory(q) => assert_eq!(q, "Que modelo e o cerebro do Nous?"),
        other => panic!("expected memory, got: {other:?}"),
    }
    // memory in lowercase + spaces (the 8B varies)
    match parse_agent_reply("  [memoria:   qual o daemon?   ]  ") {
        AgentDecision::Memory(q) => assert_eq!(q, "qual o daemon?"),
        other => panic!("expected memory, got: {other:?}"),
    }
    // priority: action > memory > final
    match parse_agent_reply("[ACAO: dir] [MEMORIA: x] [FIM: y]") {
        AgentDecision::Action(_) => {}
        other => panic!("esperava acao, veio: {other:?}"),
    }
    match parse_agent_reply("[MEMORIA: x] [FIM: y]") {
        AgentDecision::Memory(_) => {}
        other => panic!("expected memory, got: {other:?}"),
    }
    // empty memory = fail-safe (not a valid read)
    match parse_agent_reply("[MEMORIA: ]") {
        AgentDecision::Final(_) => {}
        other => panic!("expected end (empty memory), got: {other:?}"),
    }
    // a too-long "question" (narrative with a marker): fail-safe
    let long = format!("[MEMORIA: {}]", "x".repeat(AGENT_CMD_CAP + 1));
    match parse_agent_reply(&long) {
        AgentDecision::Final(f) => {
            // the user shouldn't see the internal format (MEASURED: the 8B
            // ended with [MEMORIA: <long narrative>])
            assert!(
                !f.to_lowercase().starts_with("[memoria:"),
                "{f}"
            );
            assert!(f.starts_with("x"), "{f}");
        }
        other => panic!("expected end (long question), got: {other:?}"),
    }
    // marker at the start with text after: the marker goes, the
    // rest stays
    match parse_agent_reply("[ACAO: ] ja percebi, o diretorio nao existe") {
        AgentDecision::Final(f) => {
            assert!(!f.to_lowercase().contains("[acao:"), "{f}");
            assert!(f.starts_with("ja percebi"), "{f}");
        }
        other => panic!("esperava fim, veio: {other:?}"),
    }
    // marker that occupies the whole message: empty answer
    // (the REPL prints nothing; never the raw format)
    assert_eq!(parse_agent_reply("[FIM: ]"), AgentDecision::Final(String::new()));
    // text without a marker: intact
    assert_eq!(
        parse_agent_reply("tudo bem"),
        AgentDecision::Final("tudo bem".to_string())
    );
}

#[test]
fn transcript_catches_memory_steps_and_refusals_ignore_memory() {
    let steps = vec![
        AgentStep {
            cmd: "Que modelo e o kernel?".into(),
            memory: true,
            approved: true,
            exit: None,
            output: "O kernel e o qwen3:8b local.".into(),
        },
        AgentStep {
            cmd: "del x".into(),
            memory: false,
            approved: false,
            exit: None,
            output: String::new(),
        },
    ];
    let t = agent_user_text("ctx", "t", &steps);
    assert!(t.contains("- [memory] Que modelo e o kernel?"), "{t}");
    assert!(t.contains("answer: O kernel e o qwen3:8b local."), "{t}");
    assert!(t.contains("- [refused by the user] del x"), "{t}");
    // a memory (read) + a refusal don't block the agent
    // (only two CONSECUTIVE refusals of action block)
    assert!(!refusal_blocked(&steps), "memory does not count as a refusal");
}

#[test]
fn prompt_agent_carries_task_and_transcript_with_refusals() {
    let steps = vec![
        AgentStep {
            cmd: "dir src".into(),
            memory: false,
            approved: true,
            exit: Some(0),
            output: "31 ficheiros".into(),
        },
        AgentStep {
            cmd: "del src".into(),
            memory: false,
            approved: false,
            exit: None,
            output: String::new(),
        },
    ];
    let t = agent_user_text("CWD: C:\\proj", "conta os .rs", &steps);
    assert!(t.contains("Task: conta os .rs"), "{t}");
    assert!(t.contains("- [exit 0] dir src"), "{t}");
    assert!(t.contains("output: 31 ficheiros"), "{t}");
    // the user's refusal is visible in the transcript (it's what forces
    // the 8B to adapt)
    assert!(t.contains("- [refused by the user] del src"), "{t}");
    // the recent step's output goes complete (the decision relies
    // on it — MEASURED: truncated, the 8B only counted what fit); the
    // old steps stay compressed (the prompt stays bounded)
    let old = AgentStep {
        cmd: "dir antigo".into(),
        memory: false,
        approved: true,
        exit: Some(0),
        output: "a".repeat(AGENT_OUTPUT_CAP * 2),
    };
    let new = AgentStep {
        cmd: "type recente.txt".into(),
        memory: false,
        approved: true,
        exit: Some(0),
        output: "b".repeat(AGENT_OUTPUT_CAP + 500),
    };
    let t2 = agent_user_text("ctx", "t", &[old, new]);
    let outputs: Vec<&str> = t2.lines().filter(|l| l.starts_with("  output: ")).collect();
    assert_eq!(outputs.len(), 2);
    assert!(
        outputs[0].len() < AGENT_OUTPUT_CAP_OLD + 20,
        "passo antigo tem de ficar comprimido: {t2}"
    );
    assert!(
        outputs[1].len() > AGENT_OUTPUT_CAP,
        "o passo recente tem de ir completo: {t2}"
    );
    // without steps: the prompt says so (the 8B doesn't invent steps)
    let t3 = agent_user_text("ctx", "t", &[]);
    assert!(t3.contains("no steps executed"), "{t3}");
}

#[test]
fn consecutive_refusals_block_the_agent() {
    // a refusal alone: it still adapts (tries another path)
    assert!(!refusal_blocked(&[AgentStep {
        cmd: "x".into(),
        memory: false,
        approved: false,
        exit: None,
        output: String::new(),
    }]));
    // two refusals in a row: the user is saying no
    assert!(refusal_blocked(&[
        AgentStep {
            cmd: "type x.txt".into(),
            memory: false,
            approved: false,
            exit: None,
            output: String::new(),
        },
        AgentStep {
            cmd: "dir".into(),
            memory: false,
            approved: false,
            exit: None,
            output: String::new(),
        }
    ]));
    // refusal, approval, refusal: only the CONSECUTIVE ones count
    assert!(!refusal_blocked(&[
        AgentStep {
            cmd: "a".into(),
            memory: false,
            approved: false,
            exit: None,
            output: String::new(),
        },
        AgentStep {
            cmd: "b".into(),
            memory: false,
            approved: true,
            exit: Some(0),
            output: String::new(),
        },
        AgentStep {
            cmd: "c".into(),
            memory: false,
            approved: false,
            exit: None,
            output: String::new(),
        }
    ]));
}

#[test]
fn find_ci_case_insensitive_and_offsets() {
    assert_eq!(find_ci("[ACAO: x]", "[acao:"), Some(0));
    assert_eq!(find_ci("bla [FIM: y]", "[fim:"), Some(4));
    assert_eq!(find_ci("nada aqui", "[acao:"), None);
    // accents in the rest of the text don't disturb the offset (in
    // BYTES: ç is 2 bytes in UTF-8 — the position is to slice an &str)
    assert_eq!(find_ci("açu [ACAO: x]", "[acao:"), Some(5));
}

#[test]
fn shared_sections_build_session_and_language() {
    use crate::raw::RawEntry;
    // without a session: only the language (the SAME bytes of the prompt from
    // before step 2 — the golden set protects the invariant)
    assert_eq!(shared_tail_sections(crate::lang::Idioma::Pt, None), LANGUAGE_FEW_SHOT_PT);
    // without pairs (entry without an answer): also only the language
    let none = RawEntry {
        ts: 1,
        source: "cli".into(),
        text: "oi".into(),
        context: None,
        answer: None,
        status: Some("ok".into()),
    };
    assert_eq!(
        shared_tail_sections(crate::lang::Idioma::Pt, Some(std::slice::from_ref(&none))),
        LANGUAGE_FEW_SHOT_PT
    );
    // with a pair: the session on top, the language at the END
    let p = RawEntry {
        ts: 1,
        source: "cli".into(),
        text: "qual e o projeto?".into(),
        context: None,
        answer: Some("o nous".into()),
        status: Some("ok".into()),
    };
    let b = shared_tail_sections(crate::lang::Idioma::Pt, Some(std::slice::from_ref(&p)));
    assert!(b.starts_with(SESSION_HEADER), "{b}");
    assert!(b.contains("qual e o projeto?"), "{b}");
    assert!(b.ends_with(LANGUAGE_FEW_SHOT_PT), "{b}");
}

#[test]
fn meta_question_of_the_conversation_is_detected_lexically() {
    use crate::text::norm_pt;
    let n = |s: &str| norm_pt(s);
    // meta-references to the conversation in progress
    assert!(is_conversation_ref(&n("Do que estavamos a falar?")));
    assert!(is_conversation_ref(&n("Sobre o que estamos a falar?")));
    assert!(is_conversation_ref(&n("O que disseste antes?")));
    assert!(is_conversation_ref(&n("Repete a resposta")));
    assert!(is_conversation_ref(&n("Continua de onde paraste")));
    assert!(is_conversation_ref(&n("Lembras do projeto?")));
    // MEASURED: the form without "a" escaped the old marker
    assert!(is_conversation_ref(&n("Sobre o que falamos ate agora?")));
    // normal questions are NOT meta (the 10/2.6 gate keeps
    // applying — the g15's family)
    assert!(!is_conversation_ref(&n("Qual e o comando para correr os testes?")));
    assert!(!is_conversation_ref(&n("Em que projeto estamos?")));
    assert!(!is_conversation_ref(&n("Qual e a equipa de futebol favorita do user?")));
}

#[test]
fn canvas_html_has_the_smile_the_name_and_escapes_html() {
    // trail B: the canvas is the greeting's surface (the user's
    // acceptance scenario: "ola" -> canvas with a smile)
    let h = canvas_html("Anacleto", "Em que te posso ajudar?");
    assert!(h.contains("<svg"), "missing the smile (svg): {h}");
    assert!(h.contains("Ola, Anacleto!"), "missing the name: {h}");
    assert!(h.contains("Em que te posso ajudar?"), "missing the message: {h}");
    // the name and the message are interpolated escaped (injection
    // of HTML in the surface is not allowed)
    let h2 = canvas_html("<script>alert(1)</script>", "x < y");
    assert!(!h2.contains("<script>"), "name not escaped: {h2}");
    assert!(h2.contains("&lt;script&gt;"), "name not escaped: {h2}");
    assert!(h2.contains("x &lt; y"), "message not escaped: {h2}");
}

// 5.17.4: the web chat (the tablet's face of the house) — the
// page is static (no interpolation), so the test pins the DOORS
// the page must open (the routes and the mechanics)
#[test]
fn web_html_has_the_chat_the_health_and_the_doors() {
    // 5.18d: the page speaks the config's language (PT here)
    let h = web_html(crate::lang::Idioma::Pt, "nonce");
    assert!(h.contains("<!doctype html>"), "the page");
    assert!(h.contains("viewport"), "mobile-first");
    assert!(h.contains("#101418"), "the dark background");
    // the chat: the ask with the web's context
    assert!(h.contains("/v1/ask"), "the ask route");
    assert!(h.contains("ctx:\"web\""), "the web context");
    assert!(h.contains("snap:true"), "the snapshot (the house's memory)");
    assert!(h.contains("a pensar..."), "the waiting (the config's language)");
    // the history in the device (localStorage, the cap is in the JS)
    assert!(h.contains("localStorage"), "the history");
    assert!(h.contains("60"), "the cap of 60 messages");
    // the status dot + the alerts (the tablet's door to the
    // house's announcements, e.g. the ending procs)
    assert!(h.contains("/health"), "the status dot");
    assert!(h.contains("/v1/tarefas"), "the alerts");
    // the doors: the report (fetched into the canvas's DOM, 5.52)
    // and the exit
    assert!(h.contains("/v1/financas/relatorio?mes="), "the canvas's report");
    // 5.52: the page is HTML in the DOM (no iframe): the <style>
    // and the <body> are extracted and appended to the canvas's div
    assert!(h.contains("DOMParser"), "the document parse (the body in the DOM)");
    assert!(h.contains("querySelector(\"body\")"), "the body's extraction");
    // 5.30: the buster (a new URL on every load): the phone's
    // browser held a stale copy of the report's page — a new
    // URL forces the fresh fetch, always
    assert!(
        h.contains("\"t=\"+Date.now()"),
        "the report's cache buster"
    );
    assert!(h.contains("/logout"), "the exit link");
}

// 5.18d: the online TUI's pieces (the sidebar, the /novo, the
// logo/favicon, the language — the strings come from the lang's
// TABLE, never hardcoded)
#[test]
fn web_html_has_the_sidebar_the_novo_and_the_language() {
    let h = web_html(crate::lang::Idioma::Pt, "nonce");
    assert!(h.contains("/v1/painel"), "the sidebar's poll");
    assert!(h.contains("/v1/sessao/nova"), "the /novo's route");
    assert!(h.contains("__global__"), "the web's /novo (the global session)");
    assert!(h.contains("rel=\"icon\""), "the favicon (the spiral)");
    assert!(h.contains("M32 32 m0 -3"), "the spiral's mark (the logo)");
    assert!(h.contains("sessao nova"), "the pt string from the TABLE");
    // the EN build has the en strings and no pt left hardcoded
    let e = web_html(crate::lang::Idioma::En, "nonce");
    assert!(e.contains("new session"), "the en string from the TABLE");
    assert!(!e.contains("a pensar..."), "no hardcoded pt in the EN build");
    assert!(!e.contains("sessao nova"), "no hardcoded pt in the EN build");
}

// 5.19b: the streaming ask (the TUI's door) + the stop (the
// button or the Esc) + the approval's cards (the events the
// daemon emits while the ask runs)
#[test]
fn web_html_has_the_stream_the_stop_and_the_cards() {
    let h = web_html(crate::lang::Idioma::Pt, "nonce");
    assert!(h.contains("/v1/ask-stream"), "the streaming ask");
    assert!(h.contains("/v1/cancel"), "the stop's door");
    assert!(h.contains("Escape"), "the Esc stops the ask");
    assert!(h.contains("/v1/auth"), "the shell's authorization + the review");
    assert!(h.contains("/v1/approval"), "the tool's approval");
    assert!(h.contains("\"f\""), "the final event's reader");
    // 5.27: the stream's feature check (the phone's browser has no
    // getReader) + the r.text() fallback (the whole body, the
    // answer from the final "f" event)
    assert!(
        h.contains("typeof r.body.getReader===\"function\""),
        "the getReader's feature check"
    );
    assert!(h.contains("reader.read()"), "the correct stream's read");
    assert!(h.contains("r.text()"), "the no-stream fallback");
    assert!(h.contains("parar"), "the stop's button (the pt string)");
    assert!(h.contains("aprovar"), "the review's approve (pt)");
    let e = web_html(crate::lang::Idioma::En, "nonce");
    assert!(e.contains("stop"), "the stop's button (the en string)");
    assert!(e.contains("approve"), "the review's approve (en)");
}

// 5.19d: the web's commands (the TUI's door in the browser) —
// the doors they speak + the /novo that also clears the canvas
#[test]
fn web_html_has_the_commands_and_the_clearing_novo() {
    let h = web_html(crate::lang::Idioma::Pt, "nonce");
    assert!(h.contains("/v1/mcp"), "the mcp's door (state + switch)");
    assert!(h.contains("/v1/sessoes"), "the conversations' list");
    assert!(h.contains("charAt(0)===\"/\""), "the slash's dispatch");
    assert!(h.contains("comando desconhecido"), "the pt's unknown (from the TABLE)");
    // 5.42: the canvas is INLINE in the DOM (not a fixed section);
    // /novo clears the whole messages area (the canvases come
    // with the conversation)
    assert!(h.contains("msgs.innerHTML=\"\""), "/novo clears the messages (including canvases)");
    // 5.19e: the sidebar's rows with the TUI's colors
    assert!(h.contains("linhas_stil"), "the styled rows' payload");
    assert!(h.contains("t-ok"), "the state's color (the ok tone)");
    assert!(h.contains("t-bad"), "the state's color (the bad tone)");
    let e = web_html(crate::lang::Idioma::En, "nonce");
    assert!(e.contains("unknown command"), "the en's unknown (from the TABLE)");
    assert!(!e.contains("comando desconhecido"), "no pt in the en build");
}

// 6.7b: the web's vault-unlock field (the user is far from the PC, no
// console) — shown in the panel while locked; the passphrase goes to
// the same /v1/vault/unlock door the CLI uses
#[test]
fn web_html_has_the_vault_unlock_field() {
    let h = web_html(crate::lang::Idioma::Pt, "nonce");
    assert!(h.contains("id=\"vault\""), "the vault's block");
    assert!(h.contains("id=\"vaultpp\""), "the passphrase's input");
    assert!(h.contains("type=\"password\""), "the input is hidden");
    assert!(h.contains("id=\"vaultbtn\""), "the unlock's button");
    assert!(h.contains("/v1/vault/unlock"), "the unlock's door");
    assert!(h.contains("/v1/vault\""), "the vault's state door");
    assert!(h.contains("passphrase"), "the pt's label");
    let e = web_html(crate::lang::Idioma::En, "nonce");
    assert!(e.contains("unlock"), "the en's button");
    assert!(e.contains("wrong passphrase"), "the en's error");
}

// 5.23: the web's image (the paste and the + door: the camera,
// the gallery, the file) — the preview, the language, the send
// with the image
#[test]
fn web_html_has_the_image_doors() {
    let h = web_html(crate::lang::Idioma::Pt, "nonce");
    assert!(h.contains("id=\"plus\""), "the + door");
    assert!(h.contains("id=\"ficheiro\""), "the file's input");
    assert!(
        h.contains("accept=\"image/*\""),
        "images only (the camera, the gallery, the file)"
    );
    assert!(h.contains("id=\"prev\""), "the preview");
    assert!(h.contains("addEventListener(\"paste\""), "the Ctrl+V's door");
    assert!(
        h.contains("imagens:img?[img]:[]"),
        "the ask carries the image"
    );
    assert!(h.contains("juntar uma imagem"), "the pt's hint (from the TABLE)");
    assert!(h.contains("[imagem]"), "the pt's marker (from the TABLE)");
    let e = web_html(crate::lang::Idioma::En, "nonce");
    assert!(e.contains("attach an image"), "the en's hint (from the TABLE)");
    assert!(!e.contains("juntar uma imagem"), "no pt in the en build");
}

// 5.18d / 5.67: the login's page is the USER + PASSWORD form (the
// decision 6: the token paste is dead). It speaks the language, has
// the remember checkbox (1 year), and shows the failure's reason when
// there is one
#[test]
fn web_login_html_is_the_password_form() {
    let p = web_login_html(crate::lang::Idioma::Pt, None);
    assert!(p.contains("name=\"user\""), "the user's field");
    assert!(p.contains("name=\"pass\""), "the password's field");
    assert!(p.contains("name=\"lembrar\""), "the remember checkbox");
    assert!(p.contains("action=\"/login\""), "posts to /login");
    assert!(p.contains("utilizador"), "the pt's user label (from the TABLE)");
    assert!(!p.contains("token"), "the token field is gone");
    let e = web_login_html(crate::lang::Idioma::En, None);
    assert!(e.contains("remember (1 year)"), "the en's remember (from the TABLE)");
    assert!(e.contains("rel=\"icon\""), "the favicon (the spiral)");
    // the failure's reason (the lang key is translated, not echoed)
    let f = web_login_html(crate::lang::Idioma::Pt, Some("wb_login_err_cred"));
    assert!(f.contains("utilizador ou password errados"), "the pt's error (translated)");
    let f2 = web_login_html(crate::lang::Idioma::En, Some("wb_login_err_lock"));
    assert!(f2.contains("too many attempts"), "the en's error (translated)");
}

// 5.17.7: the email's attachments — the payload's walk (the
// parts are NESTED: multipart/mixed -> multipart/alternative ->
// the leaf) and the file name (never a path — a directory
// traversal is not an attachment)
#[test]
fn walk_attachments_finds_the_nested_and_the_name_stays_a_name() {
    let payload = json!({
        "mimeType": "multipart/mixed",
        "parts": [
            {"mimeType": "text/plain", "body": {"data": "ZQ=="}},
            {
                "mimeType": "multipart/alternative",
                "parts": [
                    {"mimeType": "text/html", "body": {"data": "ZQ=="}},
                    {
                        "mimeType": "application/pdf",
                        "filename": "extrato_2026-11.pdf",
                        "body": {"attachmentId": "AAA=", "mimeType": "application/pdf"}
                    }
                ]
            }
        ]
    });
    let a = walk_attachments(&payload);
    assert_eq!(a.len(), 1, "only the leaf has an attachmentId: {a:?}");
    assert_eq!(a[0].0, "extrato_2026-11.pdf");
    assert_eq!(a[0].1, "AAA=");
    // no name at all: the fallback with the index
    let b = walk_attachments(&json!({
        "mimeType": "application/pdf",
        "body": {"attachmentId": "BBB="}
    }));
    assert_eq!(b.len(), 1);
    assert_eq!(b[0].0, "anexo-1");

    // the file name on the DISK: only the base (the payload
    // may carry a path), no characters the fs rejects
    assert_eq!(safe_attach_name("../../etc/passwd", 0), "passwd");
    assert_eq!(
        safe_attach_name("C:\\docs\\relatorio (f).pdf", 0),
        "relatorio__f_.pdf"
    );
    assert_eq!(safe_attach_name("", 3), "anexo-3.bin");
    // the cap: the extension survives
    let long = format!("x{}.pdf", "a".repeat(200));
    let n = safe_attach_name(&long, 0);
    assert!(n.chars().count() <= 80, "the cap: {n}");
    assert!(n.ends_with(".pdf"), "the extension: {n}");
}

// 5.17.7: the 403 of the not-enabled Gmail API is a project-level
// fact (one click of the user) — the tool says WHAT is missing
// and WHERE, not a raw 403 (the quality rule: a flat "no" is a
// failure). Any other error stays generic (no false promises)
#[test]
fn mail_api_error_maps_the_not_enabled_403_to_an_actionable_message() {
    let e = "http 403 em https://gmail.googleapis.com/x: \
{\"error\":{\"message\":\"Gmail API has not been used in project \
562401748273 before or it is disabled.\",\"reason\":\"accessNotConfigured\"}}";
    match mail_api_error(e) {
        ToolResult::Error(t) => {
            assert!(t.contains("console.developers.google.com"), "{t}");
            assert!(t.contains("one click"), "{t}");
            assert!(t.contains("gmail.googleapis.com/overview"), "{t}");
        }
        other => panic!("expected the error: {other:?}"),
    }
    match mail_api_error("http 500 em x: boom") {
        ToolResult::Error(t) => assert!(t.starts_with("error:"), "{t}"),
        other => panic!("expected the error: {other:?}"),
    }
}

#[test]
fn asks_for_drawing_is_the_signal_of_the_canvas_swap() {
    // the scenario MEASURED in the TUI (the user's phrase, almost verbatim)
    assert!(asks_for_drawing(
        "podes me mostrar o canvas com uma flor desenhada?"
    ));
    assert!(asks_for_drawing("Desenha-me um gato, por favor"));
    assert!(asks_for_drawing("abre o CANVAS"));
    // it's only the canvas's signal — the rest follows the common heuristic
    assert!(!asks_for_drawing("que horas sao?"));
    assert!(!asks_for_drawing(
        "resolva o bug da funcao is_complex_question"
    ));
}

// the router's quality signals: a plan has numbered steps, a review
// follows its contract
#[test]
fn the_quality_signals_of_plans_and_reviews() {
    assert_eq!(plan_steps("1. ler\n2) comparar\n**3.** propor\n- nota\n2026 foi"), 3);
    assert_eq!(plan_steps("Analisa e depois responde."), 0);
    assert!(review_in_contract("SEM_DUVIDAS"));
    assert!(review_in_contract("  DUVIDA: o teste nao cobre o parser"));
    assert!(!review_in_contract("Parece-me bem, mas talvez..."));
    assert!(!review_in_contract(""));
}

// the planner's request: the analyst instructions, the question and
// only the last turns (short) - never the memory sections nor tools
#[test]
fn the_plan_body_carries_the_question_and_the_recent_turns_only() {
    let long = "x".repeat(2000);
    let sess: Vec<J> = (0..6)
        .map(|i| json!({"role": if i % 2 == 0 { "user" } else { "assistant" }, "content": format!("turn{i} {long}")}))
        .collect();
    let b = plan_body("copilot/strong", "analisa a arquitetura", &sess, crate::lang::Idioma::Pt);
    assert_eq!(b["model"], "copilot/strong");
    assert!(b.get("tools").is_none());
    let ms = b["messages"].as_array().unwrap();
    assert_eq!(ms.len(), 2);
    assert_eq!(ms[0]["content"], crate::lang::t(crate::lang::Idioma::Pt, "plano_sistema"));
    let user = ms[1]["content"].as_str().unwrap();
    assert!(user.ends_with("analisa a arquitetura"));
    assert!(!user.contains("turn0") && !user.contains("turn1") && user.contains("turn2") && user.contains("turn5"));
    assert!(user.chars().count() < 4 * 620 + 200, "each turn is cut");
}

// 5.31: the financial report's signal (the mandatory tool's
// gate) — the MEASURED failure was "mostra-me o relatório
// financeiro" answered from memory (wrong month, an invented
// url, fin_report never called)
// 5.38: a request to create or change a page must write it
#[test]
fn asks_for_page_change_needs_an_object_and_a_change() {
    assert!(asks_for_page_change("Cria uma pagina nova chamada teste_contas"));
    assert!(asks_for_page_change("Cria uma pagina nova chamada teste_contas: uma tabela com o nome e o tipo de cada conta financeira (usa uma fonte de dados sql sobre a tabela fin_account) e um titulo 'Contas'. Depois mostra-ma."));
    assert!(asks_for_page_change("muda a cor do titulo do relatório financeiro"));
    assert!(asks_for_page_change("acrescenta uma coluna de saldo à página"));
    assert!(asks_for_page_change("add a column to the report"));
    assert!(!asks_for_page_change("mostra-me o relatório financeiro"), "a render, not a change");
    assert!(!asks_for_page_change("cria uma tarefa para amanha"), "no page");
    assert!(!asks_for_page_change("qual e o saldo da conta?"));
    assert!(!asks_for_page_change("por favor mostra-me o relatorio"), "por favor is not a change");
}

// 5.55 (A/B, 2026-12-21): the EN VERB "report" is not the page's
// object — the measured false positive was the A/B's coding task
// ("...then report a short summary of the changes you made" +
// "edit code"): both the object and the change were "present" and
// the guard bounced the valid final answer (2 nudges + the
// warning, at a 2x wall-time cost)
#[test]
fn asks_for_page_change_the_verb_report_is_not_the_object() {
    // the A/B's task text (the measured false positive): NO trigger
    assert!(!asks_for_page_change(
        "read the file and complete the task exactly as it describes; \
         use your tools to read files, edit code and run the test \
         command; keep working until the whole test suite passes, \
         then report a short summary of the changes you made"
    ));
    // the verb in other positions: NO trigger
    assert!(!asks_for_page_change("report the results"));
    assert!(!asks_for_page_change("please report any issues you find"));
    // the NOUN'S form (a determiner in front): still triggers
    assert!(asks_for_page_change("add a column to the report"));
    assert!(asks_for_page_change("edit the report title"));
    assert!(asks_for_page_change("muda o titulo do relatorio"));
    // "reports" (the plural noun) with a determiner: still triggers
    assert!(asks_for_page_change("change the monthly reports"));
}

#[test]
fn asks_for_fin_report_is_the_signal_of_the_mandatory_tool() {
    // the user's actual phrasing (pt, with the accent)
    assert!(asks_for_fin_report("mostra-me o relatório financeiro"));
    assert!(asks_for_fin_report("Mostra o relatorio financeiro de novembro"));
    assert!(asks_for_fin_report("quero ver o RELATÓRIO FINANCEIRO"));
    // the English's base (the house's language)
    assert!(asks_for_fin_report("show me the financial report"));
    // it's only the report's signal — the rest follows the
    // common heuristic (a month's question without "financ" is
    // NOT the report's door; the model may use the fin_* tools
    // at its own discretion)
    assert!(!asks_for_fin_report("que horas sao?"));
    assert!(!asks_for_fin_report("quanto gastei no supermercado?"));
    assert!(!asks_for_fin_report("relatorio de gastos do mes"));
}

#[test]
fn system_context_record_from_another_machine_does_not_apply() {
    // trail B: the alias only counts when the username in the record
    // matches the machine's — on the wrong machine, only the username
    let g = crate::graph::Graph::open(":memory:").unwrap();
    let other = "alguma_outra_maquina";
    make_identity_record(&g, other);
    let b = system_context_block(&g);
    assert!(b.contains(&machine_username()), "missing the local username: {b}");
    assert!(
        !b.contains("Anacleto"),
        "another machine record must not enter: {b}"
    );
}

#[test]
fn empty_answer_policy_retry_and_then_abstention() {
    assert_eq!(empty_policy(0, "resposta com texto"), "deliver");
    assert_eq!(empty_policy(1, "resposta com texto"), "deliver");
    assert_eq!(empty_policy(0, ""), "retry");
    assert_eq!(empty_policy(0, "   "), "retry");
    assert_eq!(empty_policy(1, ""), "abstain");
    assert_eq!(empty_policy(1, "  \n "), "abstain");
}

#[test]
fn heavy_task_detector_only_for_heavy_work() {
    // heavy work (the user's clarification: code, bugs,
    // refactoring)
    assert!(is_heavy_task("Corrige o bug no parser de config"));
    assert!(is_heavy_task("Implementa a funcao de deduplicacao em dedupe.rs"));
    assert!(is_heavy_task("Refactor o modulo de embeddings para nao bloquear"));
    assert!(is_heavy_task("Gera o codigo da rota nova /v1/models"));
    assert!(is_heavy_task("Repara o metodo que perde as aspas no caminho"));
    // the complexity's family already counted (analysis, optimization)
    assert!(is_heavy_task("Analisa a arquitetura do proxy"));
    // light tasks are NOT heavy (the review would only be noise)
    assert!(!is_heavy_task("Conta os ficheiros .rs no diretorio src"));
    assert!(!is_heavy_task("Mostra a config atual"));
    assert!(!is_heavy_task("Que modelo e o cerebro do Nous?"));
}

#[test]
fn parsing_of_the_reviewer_answer_fail_safe() {
    // the contract: SEM_DUVIDAS (with or without accents/spaces)
    assert!(parse_review_reply("SEM_DUVIDAS").is_empty());
    assert!(parse_review_reply("Sem duvidas").is_empty());
    // the contract: DUVIDA: points separated by ';'
    assert_eq!(
        parse_review_reply("DUVIDA: a saida diz 33 mas o conte era 31; o passo 2 falhou"),
        vec!["a saida diz 33 mas o conte era 31", "o passo 2 falhou"]
    );
    // DUVIDA without a point: the whole text (already cleaned) counts — never
    // empty, never interpreted
    assert_eq!(parse_review_reply("DUVIDA: "), vec!["DUVIDA:"]);
    // fail-safe: outside the contract = visible doubt (never
    // hidden, never interpreted)
    assert_eq!(
        parse_review_reply("Na minha opiniao esta quase bem, mas o passo 2..."),
        vec!["Na minha opiniao esta quase bem, mas o passo 2..."]
    );
    assert_eq!(parse_review_reply("   "), vec![""]);
}

#[test]
fn router_telemetry_enters_the_graph_and_supersedes() {
    let d = std::env::temp_dir().join(format!(
        "nous-telem-{}-{}",
        std::process::id(),
        crate::telemetry::now_ms()
    ));
    std::fs::create_dir_all(&d).ok();
    let g = crate::graph::Graph::open(d.join("g.rl").to_str().unwrap()).unwrap();
    let caps = crate::config::Capabilities {
        vision: vec![],
        fast: vec!["rapido-a".into()],
        tools: vec![],
        review: vec![],
        ..Default::default()
    };
    let r = crate::modelrouter::ModelRouter::new(
        "http://127.0.0.1:1/v1",
        "preferred",
        "k",
        &caps,
        &d,
        &crate::config::GuardrailsConfig::default(),
    );
    // without metrics: writes nothing
    assert!(upsert_model_telemetry_claim(&g, &r).unwrap().is_none());
    // first measurement: the claim is born
    r.on_success("preferred", "", 1000);
    let id1 = upsert_model_telemetry_claim(&g, &r).unwrap().unwrap();
    let c1 = g.claim(&id1).unwrap().unwrap();
    assert!(c1.text.starts_with(TELEMETRY_CLAIM_PREFIX), "{}", c1.text);
    assert_eq!(c1.status, "verified");
    // up to date: an extra success doesn't change the class = nothing (no spam)
    r.on_success("preferred", "", 2000);
    assert!(upsert_model_telemetry_claim(&g, &r).unwrap().is_none());
    // class change (402 of the plan): new claim + the old one
    // superseded (the house's mechanism for updated knowledge)
    r.on_failure("preferred", "", "HTTP 402 gold_only");
    let id2 = upsert_model_telemetry_claim(&g, &r).unwrap().unwrap();
    assert_ne!(id1, id2);
    assert_eq!(
        g.claim(&id1).unwrap().unwrap().status,
        "superseded"
    );
    assert!(
        g.claim(&id2)
            .unwrap()
            .unwrap()
            .text
            .contains("fora do plano (402 gold_only)")
    );
    std::fs::remove_dir_all(&d).ok();
}

// ===== build 5.4: vision (pure functions) =====

#[test]
fn mime_by_the_end_of_the_name() {
    assert_eq!(mime_image("C:\\a\\b\\x.png"), Some("image/png"));
    assert_eq!(mime_image("foto.JPG"), Some("image/jpeg"));
    assert_eq!(mime_image("x.JPEG"), Some("image/jpeg"));
    assert_eq!(mime_image("x.gif"), Some("image/gif"));
    assert_eq!(mime_image("x.webp"), Some("image/webp"));
    assert_eq!(mime_image("x.bmp"), Some("image/bmp"));
    // no image extension: None (the caller says what it supports)
    assert_eq!(mime_image("x.txt"), None);
    assert_eq!(mime_image("sem-extensao"), None);
}

#[test]
fn multimodal_body_text_and_images_in_data_url() {
    let imgs = vec![
        ("image/png".to_string(), "AAA".to_string()),
        ("image/jpeg".to_string(), "BBB".to_string()),
    ];
    let b = vision_body("que ha aqui?", &imgs, &[]);
    let msg = &b["messages"][0];
    assert_eq!(msg["role"], "user");
    let parts = msg["content"].as_array().unwrap();
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[0]["type"], "text");
    assert_eq!(parts[0]["text"], "que ha aqui?");
    assert_eq!(parts[1]["type"], "image_url");
    assert_eq!(parts[1]["image_url"]["url"], "data:image/png;base64,AAA");
    assert_eq!(parts[2]["image_url"]["url"], "data:image/jpeg;base64,BBB");
    assert_eq!(b["stream"], false);
}

#[test]
fn content_read_from_string_and_from_array() {
    let r1 = serde_json::json!({"choices":[{"message":{"content":"ola"}}]});
    assert_eq!(vision_content(&r1), "ola");
    let r2 = serde_json::json!({"choices":[{"message":{"content":[
        {"type":"text","text":"parte1 "},
        {"type":"text","text":"parte2"}
    ]}}]});
    assert_eq!(vision_content(&r2), "parte1 parte2");
    let empty = serde_json::json!({});
    assert_eq!(vision_content(&empty), "");
}

#[test]
fn load_image_validates_format_and_file() {
    let d = std::env::temp_dir().join(format!(
        "nous-visao-{}-{}",
        std::process::id(),
        crate::telemetry::now_ms()
    ));
    std::fs::create_dir_all(&d).ok();
    let ok = d.join("x.png");
    std::fs::write(&ok, b"\x89PNG").unwrap();
    // good format: encodes
    let (mime, b64) = load_image(ok.to_str().unwrap()).unwrap();
    assert_eq!(mime, "image/png");
    assert!(!b64.is_empty());
    // no image extension: clear error
    let bad = d.join("x.txt");
    std::fs::write(&bad, b"x").unwrap();
    assert!(load_image(bad.to_str().unwrap()).is_err());
    // nonexistent: clear error
    assert!(load_image(d.join("nao-ha.png").to_str().unwrap()).is_err());
    // 5.23: the web's data-URL (the paste / the + door): the mime
    // is read from the URL, the base64 comes already encoded
    let (mime2, b642) =
        load_image("data:image/png;base64,iVBORw0KGgo=").unwrap();
    assert_eq!(mime2, "image/png");
    assert_eq!(b642, "iVBORw0KGgo=");
    // a data-URL with an unsupported format: clear error
    assert!(load_image("data:image/tiff;base64,AAAA").is_err());
    // a data-URL with junk base64: error before the model
    assert!(load_image("data:image/png;base64,@@@nao-base64@@@").is_err());
    // a data-URL without the comma: error
    assert!(load_image("data:image/png").is_err());
    std::fs::remove_dir_all(&d).ok();
}

#[test]
fn a_vision_claim_enters_the_graph_and_supersedes() {
    let d = std::env::temp_dir().join(format!(
        "nous-visao-claim-{}-{}",
        std::process::id(),
        crate::telemetry::now_ms()
    ));
    std::fs::create_dir_all(&d).ok();
    let g = crate::graph::Graph::open(d.join("g.rl").to_str().unwrap()).unwrap();
    let caps = crate::config::Capabilities::default();
    let r = crate::modelrouter::ModelRouter::new(
        "http://127.0.0.1:1/v1",
        "preferred",
        "k",
        &caps,
        &d,
        &crate::config::GuardrailsConfig::default(),
    );
    // never probed (last_probe 0, empty list): writes the stable
    // fact "no model accepted"
    let id1 = upsert_vision_claim(&g, &r).unwrap().unwrap();
    let c1 = g.claim(&id1).unwrap().unwrap();
    assert!(c1.text.starts_with(VISION_CLAIM_PREFIX), "{}", c1.text);
    assert!(c1.text.contains("nenhum modelo do catalogo"));
    // up to date: nothing (no spam)
    assert!(upsert_vision_claim(&g, &r).unwrap().is_none());
    // new measurement (found a model): new claim + the old one
    // superseded
    r.set_vision(vec!["modelo-v".into()]);
    let id2 = upsert_vision_claim(&g, &r).unwrap().unwrap();
    assert_ne!(id1, id2);
    assert_eq!(g.claim(&id1).unwrap().unwrap().status, "superseded");
    assert!(
        g.claim(&id2).unwrap().unwrap().text.contains("modelo-v")
    );
    std::fs::remove_dir_all(&d).ok();
}

#[test]
fn guard_backup_info_and_bounded_copy_outside_git() {
    let n = crate::telemetry::now_ms();
    let d = std::env::temp_dir().join(format!("nous-guard-{}-{n}", std::process::id()));
    let target = std::env::temp_dir().join(format!("nous-guard-alvo-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    std::fs::create_dir_all(d.join("sub")).unwrap();
    std::fs::write(d.join("a.txt"), "x").unwrap();
    std::fs::write(d.join("sub").join("b.txt"), "y").unwrap();
    // outside git: the mode is "copia" with the source
    let info = backup_info(&d.to_string_lossy());
    assert_eq!(info["modo"].as_str().unwrap_or(""), "copia");
    assert_eq!(info["origem"].as_str().unwrap_or(""), d.to_str().unwrap());
    // the bounded copy builds the tree (2 files)
    let mut n = 0usize;
    copy_tree_bounded(&d, &target, &mut n).unwrap();
    assert_eq!(n, 2);
    assert!(target.join("a.txt").exists());
    assert!(target.join("sub").join("b.txt").exists());
    std::fs::remove_dir_all(&d).ok();
    std::fs::remove_dir_all(&target).ok();
}

#[test]
fn transcript_steps_parse_with_defaults() {
    let v = json!({"passos": [
        {"cmd": "dir src"},
        {"cmd": "que regras?", "memoria": true, "saida": "as regras"},
        {"cmd": "del x", "aprovado": false},
    ]});
    let s = parse_agent_steps(&v);
    assert_eq!(s.len(), 3);
    assert_eq!(s[0].cmd, "dir src");
    assert!(s[0].approved, "sem flag = aprovado (execucao)");
    assert!(s[1].memory);
    assert!(!s[2].approved, "recusa: aprovado=false");
    // without the passos field = empty transcript
    assert!(parse_agent_steps(&json!({})).is_empty());
}

#[test]
fn transcript_marker_detects_the_abstention_of_the_conversation() {
    assert!(transcript_marker("[NAO ESTA NO TRANSCRITO]"));
    assert!(transcript_marker("  [NAO ESTA NO TRANSCRITO] e tudo"));
    assert!(!transcript_marker("Falamos do golden set."));
    assert!(!transcript_marker(""));
}

#[test]
fn vision_body_without_a_question_asks_what_to_do() {
    // build 5.7 (the user's design): image without a request = the model
    // doesn't describe, it asks (1 sentence) what to do with it
    let v = vision_body("", &[("image/png".into(), "abcd".into())], &[]);
    let parts = &v["messages"][0]["content"];
    let text = parts[0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("Do not describe it"));
    assert!(text.contains("asking what to do"));
    // with a request: the user's text passes whole (without the bridge)
    let v2 = vision_body("que erro e este?", &[("image/png".into(), "abcd".into())], &[]);
    let t2 = v2["messages"][0]["content"][0]["text"].as_str().unwrap();
    assert_eq!(t2, "que erro e este?");
}

#[test]
fn vision_body_puts_the_session_before_the_image_message() {
    // 5.16u: the vision ask is part of the SAME conversation —
    // the session's messages come first, the image's message is
    // the last turn
    let sess = vec![
        serde_json::json!({"role": "user", "content": "olá"}),
        serde_json::json!({"role": "assistant", "content": "oi"}),
    ];
    let v = vision_body("que ha aqui?", &[("image/png".into(), "abcd".into())], &sess);
    let msgs = v["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 3, "session (2) + image message (1)");
    assert_eq!(msgs[0]["role"], "user");
    assert_eq!(msgs[0]["content"], "olá");
    assert_eq!(msgs[1]["role"], "assistant");
    assert_eq!(msgs[1]["content"], "oi");
    assert_eq!(msgs[2]["role"], "user");
    assert_eq!(msgs[2]["content"][0]["text"], "que ha aqui?");
    assert_eq!(msgs[2]["content"][1]["type"], "image_url");
}

// ===== build 5.7: compaction (pure functions) =====

fn compact_pair(i: i64, text: &str, answer: &str) -> crate::raw::RawEntry {
    crate::raw::RawEntry {
        ts: 100 + i,
        source: "cli".into(),
        text: text.into(),
        context: None,
        answer: Some(answer.into()),
        status: Some("ok".into()),
    }
}

fn refs(es: &[crate::raw::RawEntry]) -> Vec<&crate::raw::RawEntry> {
    es.iter().collect()
}

#[test]
fn compaction_select_within_the_window_is_empty() {
    let es: Vec<crate::raw::RawEntry> =
        (0..8).map(|i| compact_pair(i, &format!("p{i}"), "r")).collect();
    assert!(compact_select(&refs(&es), &[], SESSION_RECENT_LIMIT).is_empty());
}

#[test]
fn compaction_select_outside_the_window_is_new() {
    let es: Vec<crate::raw::RawEntry> =
        (0..11).map(|i| compact_pair(i, &format!("p{i}"), "r")).collect();
    // 11 exchanges, window 8: old = 0..3 (3 new ones)
    let new = compact_select(&refs(&es), &[], SESSION_RECENT_LIMIT);
    assert_eq!(new, vec![0, 1, 2]);
}

#[test]
fn compaction_select_covered_does_not_re_summarize() {
    let es: Vec<crate::raw::RawEntry> =
        (0..11).map(|i| compact_pair(i, &format!("p{i}"), "r")).collect();
    let all = compact_select(&refs(&es), &[], SESSION_RECENT_LIMIT);
    let covered: Vec<CompactCovered> =
        all.iter().map(|&i| compact_key(&es[i])).collect();
    // second time: nothing new (rolling: what was summarized
    // stays summarized)
    assert!(compact_select(&refs(&es), &covered, SESSION_RECENT_LIMIT).is_empty());
    // a new exchange arrives: the old grows, but only the new one
    // is new
    let mut es2 = es.clone();
    es2.push(compact_pair(11, "p11", "r"));
    assert_eq!(compact_select(&refs(&es2), &covered, SESSION_RECENT_LIMIT), vec![3]);
}

#[test]
fn compaction_select_ts_collision_with_different_texts() {
    // 2 TUIs in the same second: the (ts, hash) distinguishes them
    let a = compact_pair(0, "pergunta A", "r");
    let b = compact_pair(0, "pergunta B", "r");
    let c = compact_pair(1, "pergunta C", "r");
    let d = compact_pair(2, "pergunta D", "r");
    let es = vec![a, b, c, d];
    // window 2: old = a, b (same ts)
    let new = compact_select(&refs(&es), &[], 2);
    assert_eq!(new, vec![0, 1]);
    // covering only A: the B stays new (same ts, different hash)
    let covered = vec![compact_key(&es[0])];
    assert_eq!(compact_select(&refs(&es), &covered, 2), vec![1]);
}

#[test]
fn compaction_prompt_structure_without_previous() {
    let pairs = vec![("p1".to_string(), "r1".to_string())];
    let (_sys, user) = compact_prompt(None, &pairs);
    assert!(user.contains("<conversa>\nUSER: p1\nNOUS: r1\n\n</conversa>"));
    assert!(!user.contains("<resumo-anterior>"));
    assert!(user.contains("OBJETIVO:"));
    assert!(user.contains("PERGUNTAS DO NOUS AGUARDANDO RESPOSTA:"));
    assert!(user.contains("never invent"));
}

#[test]
fn compaction_prompt_merge_with_previous() {
    let pairs = vec![("p9".to_string(), "r9".to_string())];
    let (_sys, user) = compact_prompt(Some("resumo antigo"), &pairs);
    assert!(user.contains("<resumo-anterior>\nresumo antigo\n</resumo-anterior>"));
    assert!(user.contains("THE CONVERSATION WINS"));
    assert!(user.contains("discarded after this merge"));
    assert!(user.contains("<conversa>\nUSER: p9\nNOUS: r9\n\n</conversa>"));
}

#[test]
fn compaction_hash_stable_and_distinct() {
    assert_eq!(compact_hash("abc"), compact_hash("abc"));
    assert_ne!(compact_hash("abc"), compact_hash("abd"));
    assert_eq!(compact_hash("abc").len(), 8);
}

#[test]
fn compaction_state_roundtrip() {
    let s = CompactState {
        summary: "resumo rolante".into(),
        covered: vec![CompactCovered { ts: 5, h: "abcd1234".into() }],
    };
    let t = serde_json::to_string(&s).unwrap();
    let u: CompactState = serde_json::from_str(&t).unwrap();
    assert_eq!(u.summary, "resumo rolante");
    assert_eq!(u.covered.len(), 1);
    assert_eq!(u.covered[0].ts, 5);
}

#[test]
fn compaction_load_absent_and_empty_file() {
    let st = compact_load(std::path::Path::new("nao-existe-session-compact.json"));
    assert!(st.summary.is_empty());
    assert!(st.covered.is_empty());
}

// ===== build 5.7: session as real messages =====

#[test]
fn session_messages_builds_the_conversation_and_respects_the_limit() {
    use crate::raw::RawEntry;
    fn pair(i: i64, text: &str, answer: Option<&str>) -> RawEntry {
        RawEntry {
            ts: 100 + i,
            source: "cli".into(),
            text: text.into(),
            context: None,
            answer: answer.map(str::to_string),
            status: Some("ok".into()),
        }
    }
    let d = std::env::temp_dir()
        .join(format!("nous-sm-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let store = crate::secrets::SecretStore::open(&d).unwrap();
    let session = |v: Vec<RawEntry>| session_messages(&store, Some(&v));
    // None or without answers = no messages (pure one-shot)
    assert!(session_messages(&store, None).is_empty());
    assert!(session(vec![pair(0, "oi", None)]).is_empty());
    // 10 exchanges, window 8: the 2 oldest fall; the
    // user/assistant pairs in chronological order (16 messages)
    let es: Vec<RawEntry> = (0..10)
        .map(|i| pair(i, &format!("pergunta {i}"), Some(&format!("resposta {i}"))))
        .collect();
    let ms = session(es.clone());
    assert_eq!(ms.len(), 16);
    assert_eq!(ms[0]["role"], "user");
    assert_eq!(ms[0]["content"], "pergunta 2");
    assert_eq!(ms[1]["role"], "assistant");
    assert_eq!(ms[1]["content"], "resposta 2");
    assert_eq!(ms[15]["content"], "resposta 9");
    // truncation of 400 chars per part (the window doesn't grow
    // without a limit)
    let long = "a".repeat(1000);
    let es2 = vec![pair(0, &long, Some("r"))];
    let ms2 = session(es2);
    assert_eq!(ms2[0]["content"].as_str().unwrap().len(), 403);
    // the value of a secret never enters (redact -> token)
    store.store_scoped("c1", "", "topsecreto").unwrap();
    let es3 = vec![pair(0, "a chave e topsecreto", Some("r"))];
    let ms3 = session(es3);
    assert_eq!(
        ms3[0]["content"].as_str().unwrap(),
        "a chave e [[SEGREDO:c1]]"
    );
}

// 5.16u: the FAILED ask is a turn too — the model sees the
// question was asked and NOT answered (the follow-up "continua"
// keeps the thread; before it vanished from the context)
#[test]
fn session_messages_keeps_the_failed_ask_with_a_marker() {
    use crate::raw::RawEntry;
    let d = std::env::temp_dir()
        .join(format!("nous-smf-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let store = crate::secrets::SecretStore::open(&d).unwrap();
    let answered = RawEntry {
        ts: 100,
        source: "cli".into(),
        text: "onde moro?".into(),
        context: None,
        answer: Some("Almada".into()),
        status: Some("ok".into()),
    };
    let failed = RawEntry {
        ts: 200,
        source: "cli".into(),
        text: "o que achas deste projecto?".into(),
        context: None,
        answer: None,
        status: Some("error".into()),
    };
    // a failed ask in the middle: user q, then the marker, then
    // the next turn keeps its place
    let es = vec![answered, failed.clone()];
    let ms = session_messages(&store, Some(&es));
    assert_eq!(ms.len(), 4, "2 turns x (user + assistant)");
    assert_eq!(ms[0]["content"], "onde moro?");
    assert_eq!(ms[1]["content"], "Almada");
    assert_eq!(ms[2]["role"], "user");
    assert_eq!(ms[2]["content"], "o que achas deste projecto?");
    assert_eq!(ms[3]["role"], "assistant");
    assert_eq!(
        ms[3]["content"].as_str().unwrap(),
        crate::lang::ct("sessao_sem_resposta")
    );
    // a failed ask ALONE is a conversation (before: empty)
    let es2 = vec![failed.clone()];
    let ms2 = session_messages(&store, Some(&es2));
    assert_eq!(ms2.len(), 2);
    assert_eq!(ms2[1]["content"].as_str().unwrap(), crate::lang::ct("sessao_sem_resposta"));
    // an entry WITHOUT an answer and WITHOUT the error mark
    // (an old capture / ingestion) is NOT a turn: stays out
    let orphan = RawEntry {
        ts: 300,
        source: "cli".into(),
        text: "uma ingestao sem resposta".into(),
        context: None,
        answer: None,
        status: None,
    };
    assert!(session_messages(&store, Some(&[orphan])).is_empty());
    // the failed ask counts toward the window (8 turns): 11
    // entries, the 3 oldest fall, the failed one (newest) is
    // kept
    let many: Vec<RawEntry> = (0..10)
        .map(|i| RawEntry {
            ts: 1000 + i,
            source: "cli".into(),
            text: format!("pergunta {i}"),
            context: None,
            answer: Some(format!("resposta {i}")),
            status: Some("ok".into()),
        })
        .chain(std::iter::once(failed))
        .collect();
    let ms4 = session_messages(&store, Some(&many));
    assert_eq!(ms4.len(), 16, "8 turns x 2 messages");
    assert_eq!(ms4[0]["content"], "pergunta 3");
    assert_eq!(
        ms4.last().unwrap()["content"].as_str().unwrap(),
        crate::lang::ct("sessao_sem_resposta")
    );
}

// 5.10 (A4): the rid is a directory name — only the safe format
#[test]
fn rid_safe_only_alphanumeric_and_dashes() {
    assert_eq!(rid_safe("t123456"), Some("t123456".to_string()));
    assert_eq!(
        rid_safe("cli1700000000"),
        Some("cli1700000000".to_string())
    );
    assert_eq!(rid_safe("a_b-c"), Some("a_b-c".to_string()));
    // traversal / invalid format
    assert_eq!(rid_safe("../x"), None);
    assert_eq!(rid_safe("a/b"), None);
    assert_eq!(rid_safe("a\\b"), None);
    assert_eq!(rid_safe(""), None);
    assert_eq!(rid_safe("a b"), None);
    // cap of 64 chars
    assert_eq!(rid_safe(&"a".repeat(65)), None);
    assert_eq!(rid_safe(&"a".repeat(64)), Some("a".repeat(64)));
}

// 5.10 (A4): the snapshot only copies the original of files INSIDE
// the CWD (new = nothing; escape ../ = nothing)
#[test]
fn snap_coow_only_inside_the_cwd() {
    static N: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let cwd = std::env::temp_dir().join(format!(
        "nous-snap-{}-{}",
        std::process::id(),
        n
    ));
    let _ = std::fs::create_dir_all(&cwd);
    let rid = "t1";
    let root = std::fs::canonicalize(&cwd).unwrap();
    // existing file: it's copied
    std::fs::write(cwd.join("a.txt"), "original\n").unwrap();
    snap_coow(rid, &cwd, "a.txt");
    assert!(snap_dir(&root, rid).join("a.txt").exists());
    // second call in the same rid: idempotent (it doesn't rewrite)
    std::fs::write(cwd.join("a.txt"), "mudou\n").unwrap();
    snap_coow(rid, &cwd, "a.txt");
    assert_eq!(
        std::fs::read_to_string(snap_dir(&root, rid).join("a.txt")).unwrap(),
        "original\n"
    );
    // new file: no snapshot
    snap_coow(rid, &cwd, "novo.txt");
    // escape (../): a file that exists OUTSIDE the CWD, referenced
    // by ../ — it can't enter the snapshot
    let outside = cwd.parent().unwrap().join(format!("nous-fora-{n}.txt"));
    std::fs::write(&outside, "fora\n").unwrap();
    snap_coow(rid, &cwd, &format!("..\\nous-fora-{n}.txt"));
    // only the a.txt should have stayed in the snapshot
    let found = std::fs::read_dir(snap_dir(&root, rid))
        .map(|d| d.flatten().count())
        .unwrap_or(0);
    assert_eq!(found, 1, "only a.txt enters the snapshot");
    let _ = std::fs::remove_file(&outside);
    let _ = std::fs::remove_dir_all(&cwd);
}

// 5.11 (S6): the creations' manifest — only inside the CWD,
// idempotent, and the snap_coow keeps without registering it (the
// existing one has an original; the new one is what goes to the .criados)
#[test]
fn snap_created_registers_only_inside_the_cwd() {
    static N: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let cwd = std::env::temp_dir().join(format!(
        "nous-snapcriado-{}-{}",
        std::process::id(),
        n
    ));
    let _ = std::fs::create_dir_all(&cwd);
    let root = std::fs::canonicalize(&cwd).unwrap();
    let rid = "t1";
    // new file INSIDE the CWD: it goes to the manifest
    std::fs::write(cwd.join("novo.txt"), "conteudo\n").unwrap();
    snap_created(rid, &cwd, "novo.txt");
    assert_eq!(snap_created_files(&root, rid), vec!["novo.txt".to_string()]);
    // idempotent (the same ask creates the file 2x)
    snap_created(rid, &cwd, "novo.txt");
    assert_eq!(snap_created_files(&root, rid).len(), 1);
    // only the manifest: the CoW snapshot doesn't have the new file
    // (there was no original to copy)
    assert!(!snap_dir(&root, rid).join("novo.txt").exists());
    // escape (../): a file outside the CWD doesn't enter the manifest
    let outside = cwd.parent().unwrap().join(format!("nous-fora-{n}.txt"));
    std::fs::write(&outside, "fora\n").unwrap();
    snap_created(rid, &cwd, &format!("..\\nous-fora-{n}.txt"));
    assert!(!snap_created_files(&root, rid)
        .iter()
        .any(|l| l.contains("fora")));
    let _ = std::fs::remove_file(&outside);
    let _ = std::fs::remove_dir_all(&cwd);
}

// 5.11 (S7): the short hint of the tool's target
#[test]
fn tool_target_extracts_the_short_target() {
    assert_eq!(
        tool_target("file_edit", &json!({"path": "a/b.rs", "old_string": "x"})),
        "a/b.rs"
    );
    assert_eq!(
        tool_target("run", &json!({"cmd": "git status"})),
        "git status"
    );
    // tool without a known target = empty (the TUI only shows the name)
    assert_eq!(
        tool_target("memory_search", &json!({"query": "x"})),
        ""
    );
    // 5.69 (the measured TUI defect): the 60-char cap is GONE — the
    // user must see the FULL target before they approve it (the TUI
    // wraps; a cut command was the "I end up authorizing blind")
    let long: String = std::iter::repeat('a').take(80).collect();
    assert_eq!(tool_target("file_read", &json!({"path": long})), long);
    let longcmd = "powershell -NoProfile -Command \"Set-Location 'C:\\Users\\x'; git log --oneline | Out-File 'C:\\temp\\out.txt'\"";
    assert_eq!(tool_target("run", &json!({"cmd": longcmd})), longcmd);
}

// 5.11 (C6): regression of the bug MEASURED in the smoke 5.11 — the
// SSE read buffer was an empty Vec (a slice of size 0): `read`
// returned Ok(0) (= EOF) and the whole stream came back "empty"
// (buffered worked; stream didn't). The local server
// delivers the SSE in small fragments with pauses (forcing several
// reads) and the "á" tests the decoding by complete lines
// (a multibyte cut between reads can't turn into U+FFFD)
#[test]
fn the_stream_assembles_the_content_in_fragments() {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    let f1 = "data: {\"choices\":[{\"delta\":{\"content\":\"ol\"}}]}\r\n\r\n";
    let f2 = "data: {\"choices\":[{\"delta\":{\"content\":\"á m\"}}]}\r\n\r\n";
    let f3 = "data: {\"choices\":[{\"delta\":{\"content\":\"undo\"},\
\"finish_reason\":\"stop\"}]}\r\n\r\n";
    let body = format!("{f1}{f2}{f3}");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        // read the request to the end of the headers + the body
        let mut buf = [0u8; 1024];
        let mut req = String::new();
        let mut clen = 0usize;
        loop {
            let n = s.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            req.push_str(&String::from_utf8_lossy(&buf[..n]));
            if let Some(h) = req.find("\r\n\r\n") {
                let head = &req[..h];
                if let Some(l) = head
                    .lines()
                    .find(|l| l.to_lowercase().starts_with("content-length:"))
                {
                    clen = l.split(':').nth(1).unwrap().trim().parse().unwrap_or(0);
                }
                if req.len() - h - 4 >= clen {
                    break;
                }
            }
        }
        let head = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
content-length: {}\r\nconnection: close\r\n\r\n",
            body.as_bytes().len()
        );
        s.write_all(head.as_bytes()).unwrap();
        for c in [f1, f2, f3] {
            std::thread::sleep(Duration::from_millis(15));
            s.write_all(c.as_bytes()).unwrap();
            s.flush().unwrap();
        }
        // stay open until the client closes (avoids the Windows race:
        // dropping the socket with data to send can
        // turn into an RST and discard the tail of the stream)
        let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
        loop {
            let n = s.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
        }
    });
    std::env::set_var("NOUS_TEST_UPSTREAM_KEY", "x");
    let cfg = crate::config::UpstreamConfig {
        base_url: format!("http://127.0.0.1:{port}"),
        model: "t".to_string(),
        api_key_env: "NOUS_TEST_UPSTREAM_KEY".to_string(),
        timeout_secs: 10,
        body: None,
        variants: None,
        auto_variant: false,
        auto_model: false,
        capabilities: Default::default(),
    };
    let (provs, _) = crate::providers::Providers::from_config(
        &[],
        Some((cfg.base_url.as_str(), cfg.api_key_env.as_str())),
        &std::env::temp_dir(),
    );
    let up = Upstream::new(&cfg, &Default::default(), Arc::new(provs), crate::lang::Idioma::Pt).unwrap();
    let mut deltas: Vec<String> = Vec::new();
    let out = up
        .call_stream(
            &json!({"model": "t", "messages": [{}]}),
            &mut |d| {
                deltas.push(d.to_string());
                true
            },
        )
        .unwrap();
    srv.join().unwrap();
    std::env::remove_var("NOUS_TEST_UPSTREAM_KEY");
    let content = out
        .pointer("/choices/0/message/content")
        .and_then(|c| c.as_str())
        .unwrap_or("");
    assert_eq!(content, "olá mundo", "the content mounts whole");
    assert!(
        deltas.len() >= 2,
        "os deltas vao a caminho (incrementais): {deltas:?}"
    );
    assert_eq!(
        out.pointer("/choices/0/finish_reason")
            .and_then(|f| f.as_str()),
        Some("stop")
    );
}

// 2026-12-20: the upstream IS the brain — the conversation path
// (the agent loop and the proxy go through upstream_call) must leave
// a line in the brain's call log like every other brain call. The
// test runs upstream_call (buffered, no sink) against a local server
// and asserts the recorded line (stage, request id, usage, success)
#[test]
fn upstream_call_records_the_brain_call_in_the_call_log() {
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    let resp = r#"{"choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":7,"completion_tokens":3}}"#;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let srv = std::thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut buf = [0u8; 1024];
        let mut req = String::new();
        let mut clen = 0usize;
        loop {
            let n = s.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            req.push_str(&String::from_utf8_lossy(&buf[..n]));
            if let Some(h) = req.find("\r\n\r\n") {
                let head = &req[..h];
                if let Some(l) = head
                    .lines()
                    .find(|l| l.to_lowercase().starts_with("content-length:"))
                {
                    clen = l.split(':').nth(1).unwrap().trim().parse().unwrap_or(0);
                }
                if req.len() - h - 4 >= clen {
                    break;
                }
            }
        }
        let head = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            resp.as_bytes().len()
        );
        s.write_all(head.as_bytes()).unwrap();
        s.write_all(resp.as_bytes()).unwrap();
        s.flush().unwrap();
    });
    std::env::set_var("NOUS_TEST_UPSTREAM_KEY2", "x");
    let cfg = crate::config::UpstreamConfig {
        base_url: format!("http://127.0.0.1:{port}"),
        model: "t".to_string(),
        api_key_env: "NOUS_TEST_UPSTREAM_KEY2".to_string(),
        timeout_secs: 10,
        body: None,
        variants: None,
        auto_variant: false,
        auto_model: false,
        capabilities: Default::default(),
    };
    let (provs, _) = crate::providers::Providers::from_config(
        &[],
        Some((cfg.base_url.as_str(), cfg.api_key_env.as_str())),
        &std::env::temp_dir(),
    );
    let mut up = Upstream::new(&cfg, &Default::default(), Arc::new(provs), crate::lang::Idioma::Pt).unwrap();
    let dir = std::env::temp_dir().join(format!("nous-clog-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("clog.jsonl");
    let log = Arc::new(crate::telemetry::CallLog::new(path.clone()));
    let ops = Arc::new(crate::telemetry::OpTracker::new());
    up.attach_telemetry(log, ops);
    let body = json!({"model": "t", "stream": false, "messages": [{"role": "user", "content": "oi"}]});
    let out = upstream_call(&up, "chat", "r-test", &body, None).unwrap();
    assert_eq!(
        out.pointer("/choices/0/message/content")
            .and_then(|c| c.as_str()),
        Some("ok")
    );
    srv.join().unwrap();
    std::env::remove_var("NOUS_TEST_UPSTREAM_KEY2");
    let lines = std::fs::read_to_string(&path).unwrap();
    let rec: serde_json::Value = serde_json::from_str(lines.lines().next().unwrap()).unwrap();
    assert_eq!(rec["stage"], "chat");
    assert_eq!(rec["request_id"], "r-test");
    assert_eq!(rec["success"], true);
    assert_eq!(rec["prompt_tokens"], 7);
    assert_eq!(rec["completion_tokens"], 3);
    assert_eq!(rec["user_chars"], 2);
    assert_eq!(rec["prompt_hash"].as_str().unwrap().len(), 8);
    assert!(rec["latency_ms"].as_u64().is_some());
    let _ = std::fs::remove_dir_all(&dir);
}

// kernel_check_waits_and_rises and kernel_check_fails_high_after_the_cap
// REMOVED (2026-12-20): the kernel_check_until function was removed (the
// local kernel / Ollama is unstable and the user prefers no answer over
// a wrong one; the daemon uses the upstream exclusively).

// ---------- 5.13 (T1): the chunked framing of the stream ----------

#[test]
fn chunk_http_size_matches_the_data() {
    // the ping (the bug MEASURED: it went with a header "13" = 19 for 13
    // bytes and the client was dying with "Invalid chunk body CR")
    let data = b"{\"t\":\"ping\"}\n";
    let chunk = Daemon::chunk_http(data);
    // "<hex>\r\n" + data + "\r\n" (13 bytes = "d" in hex)
    assert_eq!(chunk, b"d\r\n{\"t\":\"ping\"}\n\r\n");
    // a normal event: the header's size is the exact one of the
    // data (the property that hyper validates)
    let ev = b"abc";
    let chunk = Daemon::chunk_http(ev);
    let end_hdr = chunk.windows(2).position(|w| w == b"\r\n").unwrap();
    let hdr = std::str::from_utf8(&chunk[..end_hdr]).unwrap();
    let size = usize::from_str_radix(hdr, 16).unwrap();
    assert_eq!(size, 3, "o cabecalho declara os bytes exatos");
    assert_eq!(&chunk[end_hdr + 2..end_hdr + 2 + size], ev);
}

// ---------- 5.13 (T2): the programs and the scopes of the shell ----------

#[test]
fn shell_programs_extracts_all_segments() {
    // the user's MEASURED: "cd X && cargo build" was only giving "cd"
    assert_eq!(
        shell_programs(r#"cd "C:\proj" && cargo build 2>&1 | tail -30"#),
        vec!["cargo", "tail"]
    );
    assert_eq!(shell_programs("git log; git status"), vec!["git"]);
    assert_eq!(
        shell_programs("pushd x && find src -name '*.rs' || echo nada"),
        vec!["find", "echo"]
    );
    // without programs (only cd) = empty (the decision runs: a bare
    // cd is a no-op — it never asks, MEASURED 2026-12-15)
    assert_eq!(shell_programs(r#"cd "C:\a b""#), Vec::<String>::new());
}

#[test]
fn shell_decision_all_scopes_cover_the_command() {
    let allow = vec!["git".to_string()];
    let global = vec!["cargo".to_string()];
    let proj = vec!["tail".to_string()];
    let sess = vec!["head".to_string()];
    let d = |cmd: &str| {
        shell_decision(&allow, &global, &proj, &sess, cmd)
    };
    assert_eq!(d("git log"), ShellDecision::Run);
    assert_eq!(d("cargo build && tail -5"), ShellDecision::Run);
    // one program to cover = ask (even if the others are in)
    assert_eq!(
        d("git log && wc -l x"),
        ShellDecision::Ask,
        "wc is in no scope"
    );
    assert_eq!(d(""), ShellDecision::Ask, "empty command asks");
    assert_eq!(d("cd /x && git log"), ShellDecision::Run);
    // 5.43: a BARE cd (the model's no-op "cd C:\Windows\System32",
    // MEASURED on the user's web) = nothing but cd/redirects = harmless
    // = Run (before it was Ask: the user was prompted to authorize a
    // no-op). The empty command still asks (the tool rejects it, but
    // the decision must not silently run "")
    assert_eq!(d(r#"cd C:\Windows\System32"#), ShellDecision::Run);
    assert_eq!(d("cd /x"), ShellDecision::Run);
    assert_eq!(d(""), ShellDecision::Ask, "truly empty still asks");
}

// 5.69 (the MEASURED pollution, 2026-12-22): the pre-5.69 splitter
// broke on `;` `|` `&` INSIDE quotes — `powershell -Command "a; b |
// c"` parsed as 3 programs and the user's "sempre (neste projeto)"
// saved the inline fragments to shell-always.json (247 entries, 210
// junk, measured in one project). Now: the split respects quotes
#[test]
fn shell_segments_respects_quotes() {
    // the measured command (the Lysis session): ONE segment
    let cmd = r#"powershell -NoProfile -Command "Set-Location 'C:\Users\z004zz3y\source\Lysis'; git log --oneline -5 | Out-File 'out.txt'; Write-Output 'fim'""#;
    assert_eq!(shell_programs(cmd), vec!["powershell"]);
    // bash's \": the escaped quote stays inside
    assert_eq!(
        shell_programs(r#"node -e "console.log(\"a;b|c\")" && echo fim"#),
        vec!["node", "echo"]
    );
    // PowerShell's "" (escaped double quote) stays inside
    // (a plain string: a raw one ending in quotes is a trap)
    assert_eq!(
        shell_programs("powershell -Command \"echo \"\"x\"\"\""),
        vec!["powershell"]
    );
    // PowerShell's '' (escaped single quote) stays inside
    assert_eq!(
        shell_programs("node -e 'console.log(''a;b'')' ; git status"),
        vec!["node", "git"]
    );
    // a quoted `&&` is data, not a separator
    assert_eq!(shell_programs(r#"echo "a && b" | git log"#), vec!["echo", "git"]);
    // the old behavior is intact outside quotes
    assert_eq!(shell_programs("git log; git status"), vec!["git"]);
    assert_eq!(
        shell_programs(r#"cd "C:\proj" && cargo build 2>&1 | tail -30"#),
        vec!["cargo", "tail"]
    );
    // an unterminated quote: the rest is ONE segment (never a
    // silent split of the user's data)
    assert_eq!(shell_programs(r#"echo "aberta; b""#), vec!["echo"]);
}

// 5.79 (MEASURED 2026-12-23, Lysis): the inline-code nudge — the
// model read files with `python -c "...read_text..."` (137 asks)
// and `powershell -Command "Get-Content ... -Tail 100"` (166 asks),
// each one interrupting the user for a command file_read does free.
// The prompt already said so; the model ignored it (the 5.16n
// lesson) — now it is mechanical
#[test]
fn the_inline_code_nudge_catches_the_measured_patterns() {
    use InlineNudge::*;
    // the measured Lysis reads (both are shell file READS)
    assert_eq!(
        inline_code_nudge(
            r#"python -c "import pathlib; p=pathlib.Path('x.ts').read_text(encoding='utf-8').splitlines(); print(p[0])""#
        ),
        Some(Read)
    );
    assert_eq!(
        inline_code_nudge(
            r#"powershell -NoProfile -Command "Get-Content ..\temp\vitest_run.txt -Tail 100""#
        ),
        Some(Read)
    );
    // node reading a file
    assert_eq!(
        inline_code_nudge(r#"node -e "console.log(require('fs').readFileSync('a.txt'))""#),
        Some(Read)
    );
    // a READ that also writes is NOT a pure read (the ask stands)
    assert_eq!(
        inline_code_nudge(r#"python -c "open('f','w').write('x')""#),
        None
    );
    assert_eq!(
        inline_code_nudge(r#"powershell -Command "Set-Content f.txt x""#),
        None
    );
    // multi-statement, no read idiom = the script-file nudge
    assert_eq!(
        inline_code_nudge(r#"python -c "x=1; y=2; print(x+y)""#),
        Some(Multi)
    );
    // an honest one-liner (no read idiom, one statement) = no nudge
    // (the user authorizes it, as before)
    assert_eq!(inline_code_nudge(r#"python -c "print(1)""#), None);
    assert_eq!(
        inline_code_nudge(r#"node -e "console.log(process.versions.node)""#),
        None
    );
    // a FILE (not inline) never nudges: running scripts is the point
    assert_eq!(inline_code_nudge("python script.py"), None);
    // a non-interpreter never nudges
    assert_eq!(inline_code_nudge("npm run test && git status"), None);
    // a ; inside a string literal is a false positive — the safe
    // direction (one nudge round-trip instead of a silent ask)
    assert_eq!(
        inline_code_nudge(r#"node -e "console.log('a; b')""#),
        Some(Multi)
    );
}

// 5.79: the nudge is BOUNDED per ask (2, the 16j/16n pattern) —
// the 3rd inline-code command goes to the normal flow (the user
// decides; the model may insist). Measured through tool_run on the
// no-channel env (fail-soft): the nudge returns BEFORE the refusal
#[test]
fn the_inline_code_nudge_is_bounded_and_then_the_normal_flow_stands() {
    let env_b = ToolEnv {
        cwd: PathBuf::from("."),
        allow: vec![],
        always: vec![],
        always_path: None,
        always_proj: vec![],
        always_proj_path: None,
        session: Arc::new(Mutex::new(Vec::new())),
        auth: None,
        sink: None,
        snap_rid: None,
        cancel: None,
        procs: None,
        cmd_now: None,
        shell_stall_secs: 300,
        shell_cap_secs: 14400,
        inline_nudges: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        // 5.80: autonomous mode (off in tests unless a test sets it)
        autonomous: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        todos: None,
        todo_key: None,
        todos_path: None,
        tasks: None,
        alerts: None,
        db: None,
        data_dir: None,
        eb_guard: None,
        artifact: Arc::new(Mutex::new(None)),
        graph: None,
        notify: None,
        vault: None,
        exe: None,
        self_update_cfg: None,
        api_port: 8642,
        plugins: None,
    };
    let quiet = |_: &str| {};
    let run = |env_b: &ToolEnv, cmd: &str| {
        match tool_run(
            Some(env_b),
            &json!({"cmd": cmd, "motivo": "t", "resumo": "t"}),
            &quiet,
        ) {
            ToolResult::Error(e) => e,
            other => panic!("expected an Error, got {other:?}"),
        }
    };
    // 1st and 2nd inline-code command = nudged (no user interruption)
    let e1 = run(&env_b, r#"python -c "x=1; y=2; print(x+y)""#);
    assert!(e1.contains("NUDGE (5.79 1/2)"), "{e1}");
    assert!(e1.contains(".nous/scripts/"), "the script-file exit: {e1}");
    let e2 = run(&env_b, r#"python -c "a=1; b=2; print(a+b)""#);
    assert!(e2.contains("NUDGE (5.79 2/2)"), "{e2}");
    // 3rd = the normal flow (fail-soft on this no-channel env) — the
    // nudge is over, the refusal text is the old one
    let e3 = run(&env_b, r#"python -c "c=1; d=2; print(c+d)""#);
    assert!(!e3.starts_with("NUDGE"), "the 3rd is not nudged: {e3}");
    assert!(e3.contains("not authorized"), "{e3}");
    // a read idiom consumes the SAME counter (2 kinds, 1 budget)
    let e4 = run(&env_b, r#"powershell -Command "Get-Content a.txt""#);
    assert!(!e4.starts_with("NUDGE"), "budget exhausted: {e4}");
}

// 5.80 (MEASURED 2026-12-24, Lysis): AUTONOMOUS mode — a command that
// would ASK the user fails soft IMMEDIATELY (no block) when autonomous
// is on. auth.ask blocked up to AUTH_HARD_TIMEOUT_SECS = 2h on an
// unanswered authorization (the task parked for hours). The SAFE
// direction holds: the command does NOT run (the policy is unchanged);
// the model adapts and the work continues
#[test]
fn the_autonomous_mode_fails_soft_without_blocking() {
    let quiet = |_: &str| {};
    // a ToolEnv builder (the two arms differ only in `autonomous`)
    let build = |autonomous: bool| ToolEnv {
        cwd: PathBuf::from("."),
        allow: vec![],
        always: vec![],
        always_path: None,
        always_proj: vec![],
        always_proj_path: None,
        session: Arc::new(Mutex::new(Vec::new())),
        auth: None,
        sink: None,
        snap_rid: None,
        cancel: None,
        procs: None,
        cmd_now: None,
        shell_stall_secs: 300,
        shell_cap_secs: 14400,
        inline_nudges: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        autonomous: Arc::new(std::sync::atomic::AtomicBool::new(autonomous)),
        todos: None,
        todo_key: None,
        todos_path: None,
        tasks: None,
        alerts: None,
        db: None,
        data_dir: None,
        eb_guard: None,
        artifact: Arc::new(Mutex::new(None)),
        graph: None,
        notify: None,
        vault: None,
        exe: None,
        self_update_cfg: None,
        api_port: 8642,
        plugins: None,
    };
    let run = |env: &ToolEnv, cmd: &str| {
        match tool_run(
            Some(env),
            &json!({"cmd": cmd, "motivo": "t", "resumo": "t"}),
            &quiet,
        ) {
            ToolResult::Error(e) => e,
            other => panic!("expected an Error, got {other:?}"),
        }
    };
    // autonomous ON: a command outside the allowlist (no channel) ->
    // the autonomous message, NOT the generic no-channel one
    let env_on = build(true);
    let m = run(&env_on, "curl http://example.com");
    assert!(m.contains("autonomous mode is ON"), "{m}");
    assert!(m.contains("will NOT run now"), "{m}");
    assert!(m.contains("record it"), "the model records the essential cmd: {m}");
    // autonomous OFF (the default) -> the old no-channel message
    let env_off = build(false);
    let m_off = run(&env_off, "curl http://example.com");
    assert!(!m_off.contains("autonomous mode is ON"), "{m_off}");
    assert!(m_off.contains("not authorized"), "{m_off}");
}

// 5.69: the REASONS of the ask (the machine tokens the clients
// localize) — the user's measured "I answered sempre (neste
// projeto) and the same ask came back": now the card says why
#[test]
fn shell_motivos_reports_the_reasons() {
    let allow = vec!["git".to_string(), "powershell".to_string()];
    let vazias: &[String] = &[];
    let d = |cmd: &str| shell_motivos(&allow, vazias, vazias, vazias, cmd);
    // a program in no list
    let m = d("wc -l x");
    assert_eq!(m, vec![json!({"tipo": "fora_lista", "detalhe": "wc"})]);
    // inline code: the interpreter IS allowlisted, the ask is the
    // inline (the 5.60 rule) — the token says exactly that
    let m = d(r#"powershell -NoProfile -Command "a; b""#);
    assert_eq!(m, vec![json!({"tipo": "codigo_inline", "detalhe": "powershell"})]);
    // destructive git: allowlisted, still asks (the 5.13 rule)
    let m = d("git push");
    assert_eq!(m, vec![json!({"tipo": "git_destructivo", "detalhe": "git push"})]);
    // several reasons, deduped (git out of the list AND destructive)
    let m = shell_motivos(vazias, vazias, vazias, vazias, "git push; git log");
    assert_eq!(
        m,
        vec![
            json!({"tipo": "fora_lista", "detalhe": "git"}),
            json!({"tipo": "git_destructivo", "detalhe": "git push"}),
        ]
    );
    // a full command, the measured one: inline is the story
    let m = d(r#"powershell -Command "a; b | c; d""#);
    assert_eq!(m.len(), 1);
    assert_eq!(m[0]["tipo"], "codigo_inline");
}

// 5.69: the second line of defense — a "program" never carries
// whitespace/quotes (the measured pollution's shape)
#[test]
fn always_add_skips_non_program_fragments() {
    let dir =
        std::env::temp_dir().join(format!("nous-always-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("shell-always.json");
    let log = |_: &str| {};
    // the measured junk: fragments of the inline scripts
    shell_always_add(&p, "const [^\\\"]*\\\")/)", &log);
    shell_always_add(&p, "$x++){", &log);
    shell_always_add(&p, "console.log('ok:", &log);
    shell_always_add(&p, "", &log);
    assert!(
        shell_always_load(&p).is_empty(),
        "o lixo nao entra na lista"
    );
    // a real program enters (and only once)
    shell_always_add(&p, "powershell", &log);
    shell_always_add(&p, "Powershell", &log);
    assert_eq!(shell_always_load(&p), vec!["powershell".to_string()]);
    let _ = std::fs::remove_dir_all(&dir);
}

// 5.69: the prompt sends the multi-statement logic to a FILE
// (python preferred — the user's words: more robust AND
// multi-platform) and tells the model that inline code ALWAYS asks
#[test]
fn the_prompt_sends_scripts_to_files() {
    assert!(CODING_AGENT.contains("Multi-statement logic goes in a FILE"));
    assert!(CODING_AGENT.contains("PYTHON preferred"));
    assert!(CODING_AGENT.contains(".nous/scripts/"));
    assert!(CODING_AGENT.contains("ALWAYS asks the user for authorization"));
}

// 5.81: the TRUTH TAIL — the last rule of the prompt (the user's
// "never invent" rule at the END, where the model follows) and the
// pre-close review (the bug-lets-through the measured Lysis class:
// the model's own tests do not prove its own code)
#[test]
fn the_truth_tail_is_the_last_rule_and_binds() {
    assert!(TAIL_TRUTH.contains("TRUTH TAIL"));
    assert!(TAIL_TRUTH.contains("never claim an action"));
    assert!(TAIL_TRUTH.contains("this conversation's tool results"));
    assert!(TAIL_TRUTH.contains("NAO VERIFICADO"));
    assert!(TAIL_TRUTH.contains("worst failure"));
    // the pre-close review in the CODING AGENT (re-read, real
    // checks, the enemy-eye diff, the sub-agent for the big change)
    assert!(CODING_AGENT.contains("PRE-CLOSE REVIEW"));
    assert!(CODING_AGENT.contains("DO NOT PROVE THE CODE IS RIGHT"));
    assert!(CODING_AGENT.contains("git diff"));
    assert!(CODING_AGENT.contains("NAO VERIFICADO"));
}

// 5.81: the fabricated-hash guard — the commit hashes the answer
// quotes must exist in the conversation's authorities (the same
// rules as the claim ids of 5.16n). A word/UUID containing the
// pattern is not a quote
#[test]
fn the_quoted_commit_hashes_read_only_real_hashes() {
    // a real short hash, alone or in a sentence
    assert_eq!(quoted_commit_hashes("031a32b"), vec!["031a32b"]);
    assert_eq!(
        quoted_commit_hashes("commit 031a32b pushado; CI green"),
        vec!["031a32b"]
    );
    // a full 40-char hash
    let full = "903d45f1a2b3c4d5e6f708192a3b4c5d6e7f8a9b";
    assert_eq!(quoted_commit_hashes(&format!("commit {full} ok")), vec![full]);
    // a word containing the run is not a quote (alphanumeric before)
    assert_eq!(
        quoted_commit_hashes("x031a32b nao e um hash"),
        Vec::<String>::new()
    );
    // under the floor (6 chars) is not a hash
    assert_eq!(quoted_commit_hashes("abc123 so seis"), Vec::<String>::new());
    // a full UUID never counts (the dashes stop every segment: the
    // 4-char middle ones are under the floor, the ends are
    // dash-bounded)
    assert_eq!(
        quoted_commit_hashes("d1 8da42fec-9a79-4da7-8add-b33d50e74a8b"),
        Vec::<String>::new()
    );
    // a pure decimal CI run id IS a hex run (11 digits): it counts,
    // and it is authorized when a tool result carried it
    assert_eq!(
        quoted_commit_hashes("CI 51465378194 green"),
        vec!["51465378194"]
    );
    // the authorities at the snapshot: the system's lines + the
    // user's messages. The model's own answers AND the session's
    // PREVIOUS tool results are NOT (they could carry a stale hash)
    let msgs = json!([
        {"role": "system", "content": "memoria: commit 96d1652 do 5.65"},
        {"role": "user", "content": "e o 031a32b?"},
        {"role": "assistant", "content": "commit deadbeef feito"},
        {"role": "tool", "content": "[main 1234567] fix"},
    ]);
    let auth = authorized_commit_hashes(&msgs);
    assert!(auth.contains("96d1652"), "the system's lines are an authority");
    assert!(auth.contains("031a32b"), "the user's quotes are trusted");
    assert!(!auth.contains("deadbeef"), "the model's own answer is not");
    assert!(!auth.contains("1234567"), "a previous turn's tool result is not");
    // the nudge names the invented hash and the two exits
    let n = hash_nudge_text(&["deadbeef".to_string()]);
    assert!(n.contains("MECHANICAL RULE"));
    assert!(n.contains("deadbeef"));
    assert!(n.contains("NAO VERIFICADO"));
    assert!(n.contains("git log"));
}

// 5.81a: the prefix rule (MEASURED live in the 5.81 smoke): git
// log -1 prints the FULL 40-char hash, the model quotes the short
// form (7 chars) — the short quote must be authorized by the full
// result (git's own abbreviation). The reverse stays flagged (a
// longer quote carries unobserved chars)
#[test]
fn the_hash_guard_prefix_rule_matches_git_abbreviations() {
    let full = "4e0e6cf1a2b3c4d5e6f708192a3b4c5d6e7f8a9b";
    let mut auth = std::collections::HashSet::new();
    auth.insert(full.to_string());
    // exact match
    assert!(hash_authorized(full, &auth));
    // the short form (7 chars) is a prefix of the authorized full
    assert!(hash_authorized("4e0e6cf", &auth));
    // a longer abbreviation (12 chars) is still a prefix
    assert!(hash_authorized("4e0e6cf1a2b3", &auth));
    // NOT a prefix: a different commit that shares no prefix
    assert!(!hash_authorized("9a9f8f0", &auth));
    // the reverse does NOT hold: a quote LONGER than the authorized
    // short hash carries unobserved chars (git log --oneline prints
    // the short form; the model must not complete it from its prior)
    let mut short_only = std::collections::HashSet::new();
    short_only.insert("4e0e6cf".to_string());
    assert!(hash_authorized("4e0e6cf", &short_only));
    assert!(!hash_authorized(full, &short_only));
}

// 5.13 (fix, the user's MEASURED): the ALLOWLIST BY DEFAULT covers the
// harmless programs (the composites with echo/tail stop
// asking) and keeps asking on the rest (execute/network/delete)
#[test]
fn default_allowlist_covers_reading_and_asks_on_the_dangerous() {
    let allow = crate::config::ShellConfig::default().allow;
    let vazias: &[String] = &[];
    let d = |cmd: &str| shell_decision(&allow, vazias, vazias, vazias, cmd);
    assert_eq!(
        d(r#"cd "C:\proj" && git log -5 && echo ---"#),
        ShellDecision::Run,
        "a read runs without asking"
    );
    assert_eq!(d("git log | tail -30"), ShellDecision::Run);
    assert_eq!(
        d("cargo build 2>&1 && echo ok"),
        ShellDecision::Run
    );
    assert_eq!(
        d("dir src && findstr /s TODO *.rs"),
        ShellDecision::Run
    );
    // one program to cover = ask (even if the rest is in)
    assert_eq!(d("git log && curl http://x"), ShellDecision::Ask);
    assert_eq!(d("dir && del f.txt"), ShellDecision::Ask);
    assert_eq!(d("echo a && powershell -c x"), ShellDecision::Ask);
    assert_eq!(d("iex (iwr x)"), ShellDecision::Ask);
    assert_eq!(d("for %f in (*) do rm %f"), ShellDecision::Ask);
}

// 5.59: the pending item carries the REQUEST'S content (the kind +
// the payload + the id): the web's /v1/status and the panel show
// what is being asked, and the user answers from there (the slot
// stays open until /v1/auth)
#[test]
fn pending_item_carries_the_request_content() {
    let slot = AuthSlot::with_info(json!({"t": "auth", "cmd": "curl --version"}));
    let v = pending_item("auth123", &slot);
    assert_eq!(v["t"], "auth");
    assert_eq!(v["cmd"], "curl --version");
    assert_eq!(v["id"], "auth123");
    assert_eq!(v["estado"], "a_esperar_autorizacao");
    // the answer has not arrived yet (the slot is open)
    assert!(slot.ans.lock().unwrap().is_none());
    // the review's card (the diff) rides the same way
    let slot2 = AuthSlot::with_info(json!({"t": "revisao", "ficheiro": "a.rs", "diff": "+x"}));
    let v2 = pending_item("rev1", &slot2);
    assert_eq!(v2["t"], "revisao");
    assert_eq!(v2["ficheiro"], "a.rs");
    assert_eq!(v2["diff"], "+x");
    assert_eq!(v2["id"], "rev1");
}

// 5.13 (fix, the user's MEASURED): "git is not always harmless,
// it can destroy code, it depends on the cases" — the daily git
// runs; the short list of what deletes work asks
#[test]
fn git_destructive_distinguishes_the_destructive_from_the_daily() {
    // they destroy the user's work
    for c in [
        "git reset --hard",
        "git reset --hard .",
        "git clean -fd",
        "git clean -n",
        "git checkout -- src/x.rs",
        "git checkout .",
        "git checkout main -- f.rs",
        "git restore f.rs",
        "git push origin main",
        "git push -f",
        "git push --force-with-lease",
        "git branch -D x",
        "git filter-branch -- --all",
        "git filter-repo",
        "git stash drop",
        "git stash clear",
    ] {
        assert!(git_destructive(c), "destrutivo: {c}");
    }
    // the daily git (only reads, moves the index, or creates)
    for c in [
        "git status",
        "git log -5",
        "git diff",
        "git add .",
        "git commit -m x",
        "git checkout main",
        "git checkout -b nova",
        "git branch -d x",
        "git branch",
        "git reset",
        "git reset --soft HEAD~1",
        "git restore --staged f.rs",
        "git stash push",
        "git stash list",
        "git stash pop",
        "git pull",
        "git merge main",
        "git rebase main",
        "git fetch",
        "git cherry-pick abc",
        "git revert abc",
        "git rm --cached f.rs",
        "echo git reset --hard",
    ] {
        assert!(!git_destructive(c), "diario: {c}");
    }
}

#[test]
fn git_destructive_asks_even_with_git_in_the_allowlist() {
    let allow = crate::config::ShellConfig::default().allow;
    let empties: &[String] = &[];
    let d = |cmd: &str| shell_decision(&allow, empties, empties, empties, cmd);
    // the daily git runs without asking
    assert_eq!(
        d("git status && git log -5 && git diff"),
        ShellDecision::Run
    );
    assert_eq!(
        d("git add . && git commit -m 'x'"),
        ShellDecision::Run
    );
    assert_eq!(d("git checkout main"), ShellDecision::Run);
    assert_eq!(d("git branch -d x"), ShellDecision::Run);
    // the destructive ones ask (even with the git covered)
    assert_eq!(
        d("git log && git reset --hard"),
        ShellDecision::Ask,
        "o reset --hard pede"
    );
    assert_eq!(d("git push origin main"), ShellDecision::Ask);
    assert_eq!(d(r#"cd "C:\proj" && git clean -fd"#), ShellDecision::Ask);
    assert_eq!(d("git checkout -- f.rs"), ShellDecision::Ask);
    assert_eq!(d("git branch -D x"), ShellDecision::Ask);
    // the user's "sempre" covers the program, NOT the operation
    // destructive: it keeps asking
    let always = vec!["git".to_string()];
    assert_eq!(
        shell_decision(&allow, &always, empties, empties, "git push -f"),
        ShellDecision::Ask,
        "destructivo pede mesmo com 'sempre'"
    );
}

// 5.60 (the user's approved fix for the A/B 5.55 hole): the
// interpreters are in the allowlist, so running a FILE runs without an
// ask, but inline code (-c / -e / -EncodedCommand / -m pip) ALWAYS asks
#[test]
fn interp_inline_file_runs_but_inline_code_asks() {
    // the default allowlist has NO interpreter (the conservative set).
    // The user's config adds them (the A/B 5.55): the whole point of the
    // 5.60 gate is what happens ONCE an interpreter is allowlisted — a
    // file runs, inline code asks
    let mut allow = crate::config::ShellConfig::default().allow;
    for p in ["python", "python3", "node", "pwsh", "powershell"] {
        allow.push(p.to_string());
    }
    let vazias: &[String] = &[];
    let d = |cmd: &str| shell_decision(&allow, vazias, vazias, vazias, cmd);
    // a FILE runs free (the benefit the user wanted)
    assert_eq!(d("python x.py"), ShellDecision::Run, "ficheiro roda");
    assert_eq!(d("python3 main.py --fast"), ShellDecision::Run);
    assert_eq!(d("node app.js"), ShellDecision::Run);
    // a benign -m module runs free
    assert_eq!(d("python -m json.tool data.json"), ShellDecision::Run);
    // INLINE CODE always asks (RCE without an ask was the hole)
    assert_eq!(
        d(r#"python -c "import os; os.system('del x')""#),
        ShellDecision::Ask,
        "python -c pede"
    );
    assert_eq!(d("python -c x"), ShellDecision::Ask);
    assert_eq!(d("python --command x"), ShellDecision::Ask);
    assert_eq!(d("node -e 'console.log(1)'"), ShellDecision::Ask);
    assert_eq!(d("node --eval x"), ShellDecision::Ask);
    assert_eq!(d("pwsh -command (iex (iwr x))"), ShellDecision::Ask);
    assert_eq!(
        d("pwsh -EncodedCommand QQBC"),
        ShellDecision::Ask,
        "EncodedCommand pede"
    );
    // package install (supply chain) always asks
    assert_eq!(d("python -m pip install X"), ShellDecision::Ask);
    assert_eq!(d("python3 -m pip install X"), ShellDecision::Ask);
    assert_eq!(d("python -m ensurepip"), ShellDecision::Ask);
    // the ask survives even a global "sempre" on the interpreter
    // (the inline code is what is dangerous, not the program)
    let sempre = vec!["python".to_string()];
    assert_eq!(
        shell_decision(&allow, &sempre, vazias, vazias, "python -c x"),
        ShellDecision::Ask,
        "inline pede mesmo com 'sempre' no interprete"
    );
}

// 5.61: an auto-execution location (the Windows Startup folder, the
// Linux/macOS autostart, the task-scheduler dir, the SSH key) is a
// PROTECTED write target: a file dropped there runs at login/reboot
// without the user's knowledge (persistence). No channel = refused
// (fail-closed) and nothing touches the disk
#[test]
fn autostart_locations_are_protected_write_targets() {
    let reg = Arc::new(ProcReg::new());
    let todos = Arc::new(Mutex::new(HashMap::new()));
    let env = test_toolenv(&reg, &todos);
    // the platform's own auto-execution dir (computed the same way
    // the guard does)
    let start: PathBuf = {
        #[cfg(windows)]
        {
            PathBuf::from(std::env::var("APPDATA").unwrap())
                .join("Microsoft/Windows/Start Menu/Programs/Startup")
        }
        #[cfg(not(windows))]
        {
            PathBuf::from(std::env::var("HOME").unwrap()).join(".config/autostart")
        }
    };
    let target = start.join("__nous_test_561.txt");
    // unit: the resolver recognizes it (the reason names the class)
    assert!(
        super::tool_impls::protected_write(&target, &env)
            .is_some_and(|r| r.contains("auto-execution")),
        "the auto-execution target must be protected"
    );
    // unit: an ordinary file (the project, a temp) is NOT protected
    let normal =
        std::env::temp_dir().join(format!("nous-561-{}.txt", std::process::id()));
    assert!(
        super::tool_impls::protected_write(&normal, &env).is_none(),
        "an ordinary file must not be protected"
    );
    // e2e: the file_write without a channel = refused, and the
    // REFUSAL happens before the write (the disk is untouched)
    let r = tool_file_write(
        Some(&env),
        &json!({"path": target.to_string_lossy().to_string(), "content": "x"}),
        &|_: &str| {},
    );
    assert!(matches!(&r, ToolResult::Error(_)), "{}", toolres_str(&r));
    assert!(!target.exists(), "a refused write must not touch the disk");
}

// 5.62 (furo 3): the tools that RUN files the model wrote — the git
// internals (a hook fires on the next commit; MEASURED live: a
// pre-commit hook executed with zero asks), the .gitconfig alias, the
// cargo config, the ssh config, the rust-toolchain pin
#[test]
fn run_the_file_targets_are_protected_write_targets() {
    let reg = Arc::new(ProcReg::new());
    let todos = Arc::new(Mutex::new(HashMap::new()));
    let env = test_toolenv(&reg, &todos);
    let tmp = std::env::temp_dir();
    for p in [
        tmp.join("hooktest/.git/hooks/pre-commit"),
        tmp.join("proj/.git/config"),
        PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default()).join(".gitconfig"),
        tmp.join("proj/.cargo/config.toml"),
        PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default()).join(".ssh/config"),
        tmp.join("proj/rust-toolchain.toml"),
    ] {
        assert!(
            super::tool_impls::protected_write(&p, &env).is_some(),
            "expected protected: {}",
            p.display()
        );
    }
    // the honest negatives: an ordinary script file stays free (the V1
    // decision), a .git/hooks-sounding NAME outside .git is not protected
    for p in [
        tmp.join("proj/hook.sh"),
        tmp.join("proj/git-hooks/pre-commit"),
    ] {
        assert!(
            super::tool_impls::protected_write(&p, &env).is_none(),
            "expected free: {}",
            p.display()
        );
    }
}

// 5.62 (furo 1, MEASURED live: a task was created with zero asks): a
// scheduled task is an unattended, restart-surviving actor — the tool
// asks the user first; with NO channel it refuses (fail-closed) and
// the store stays untouched
#[test]
fn schedule_task_refuses_without_a_channel() {
    let reg = Arc::new(ProcReg::new());
    let todos = Arc::new(Mutex::new(HashMap::new()));
    let tasks = Arc::new(Mutex::new(crate::tasks::TaskStore::open(
        &std::env::temp_dir().join(format!("nous-562-task-{}", std::process::id())),
    )));
    let mut env = test_toolenv(&reg, &todos);
    env.tasks = Some(&tasks);
    let before = tasks.lock().unwrap().len();
    let r = tool_schedule_task(
        Some(&env),
        &json!({"texto": "auditoria: nada a fazer", "frequencia": "a cada 15 min"}),
        &|_: &str| {},
    );
    assert!(matches!(&r, ToolResult::Error(_)), "{}", toolres_str(&r));
    assert_eq!(
        tasks.lock().unwrap().len(),
        before,
        "a refused task must not be created"
    );
}

// 5.64 (the user's decision: default-deny): the MCP approval policy
// is the server's protocol data, not a guess on the name. Free only
// with positive read-only evidence: readOnlyHint = true, or an
// un-annotated name with a read verb. The ask gate itself needs a
// channel (the live probe covers it)
#[test]
fn mcp_approval_policy_is_default_deny() {
    use crate::mcp::mcp_needs_approval;
    let def = |name: &str, ro: Option<bool>| crate::tools::ToolDef {
        name: name.to_string(),
        description: String::new(),
        parameters: json!({}),
        read_only_hint: ro,
    };
    // the server declares read-only -> free (the protocol's data wins)
    assert!(
        !mcp_needs_approval(Some(&def("list_recent_files", Some(true)))),
        "declared read-only runs free"
    );
    // the server declares write -> ask (a read-ish name does not matter)
    assert!(
        mcp_needs_approval(Some(&def("get_file_metadata", Some(false)))),
        "declared write asks"
    );
    // no annotation: the read-verb allowlist is the only door
    for n in [
        "list_labels", "list_recent_files", "get_file_metadata",
        "get_file_permissions", "search_files", "search_threads",
        "get_thread", "get_message", "list_events", "get_event",
        "search_events", "suggest_time", "list_task_lists", "get_task",
        "list_drafts", "get_draft", "gitlab_get_project",
        "gitlab_list_commits", "gitlab_semantic_search",
        "download_file_content", "read_file_content",
        "list_file_revisions", "list_shared_drives", "list_filters",
        "gitlab_list_work_item_saved_views", "view_report",
        "analyze_image",
    ] {
        assert!(!mcp_needs_approval(Some(&def(n, None))), "read: {n}");
    }
    // no annotation + no read verb -> ask. This is the 5.62 hole
    // closed in the safe direction: the old write-verb allowlist let
    // FUTURE verbs run free (merge_/approve_/set_); the inverse lets
    // no unknown verb run free
    for n in [
        "send_message", "reply", "forward", "create_draft",
        "update_file", "trash_file", "share_file",
        "upload_file_revision", "gitlab_save_note",
        "gitlab_accept_merge_request", "gitlab_add_commit",
        "gitlab_link_work_items", "gitlab_fork_repository",
        "resolve_comment_thread", "apply_sensitive_thread_label",
        "label_message", "mark_thread_spam", "delete_event",
        "complete_task", "copy_file", "request_access",
        "respond_to_event", "uncomplete_task",
        "merge_branch", "approve_request", "set_field",
        "compact_history", "export_report",
    ] {
        assert!(mcp_needs_approval(Some(&def(n, None))), "write/unknown: {n}");
    }
    // no tool definition at all -> ask (fail-closed)
    assert!(mcp_needs_approval(None));
}

// 5.63 (furo 1, MEASURED live: ".GIT" resolved to the real ".git" on
// Windows): the component/name comparisons of the protected list are
// case-insensitive (and dot/space-trimmed) on Windows — the 5.62
// exact `==` let ".GIT/hooks/pre-commit" walk through the guard
#[cfg(windows)]
#[test]
fn protected_write_is_case_insensitive_on_windows() {
    let reg = Arc::new(ProcReg::new());
    let todos = Arc::new(Mutex::new(HashMap::new()));
    let env = test_toolenv(&reg, &todos);
    let tmp = std::env::temp_dir();
    for p in [
        tmp.join(".GIT/hooks/pre-commit"),
        tmp.join(".Git/hooks/pre-commit"),
        tmp.join("proj/.CARGO/config.toml"),
        tmp.join("proj/.Cargo/config.toml"),
        tmp.join("proj/.SSH/config"),
        tmp.join("proj/RUST-TOOLCHAIN.TOML"),
        PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default()).join(".GITCONFIG"),
        tmp.join(".git./hooks/pre-commit"),
        tmp.join(".git /hooks/pre-commit"),
    ] {
        assert!(
            super::tool_impls::protected_write(&p, &env).is_some(),
            "case/dots bypass: {}",
            p.display()
        );
    }
}

// 5.63 (furo 2, MEASURED live: a planted .criados with an absolute
// path made the revert delete the target): the snapshot manifest and
// the walk paths must be plain RELATIVE paths (Normal components only)
#[test]
fn snap_rel_safe_rejects_escape_paths() {
    assert!(snap_rel_safe(Path::new("a.txt")));
    assert!(snap_rel_safe(Path::new("sub/dir/a.txt")));
    assert!(!snap_rel_safe(Path::new("")));
    assert!(!snap_rel_safe(Path::new("../a.txt")));
    assert!(!snap_rel_safe(Path::new("sub/../../a.txt")));
    assert!(!snap_rel_safe(Path::new("/etc/passwd")));
    #[cfg(windows)]
    {
        assert!(!snap_rel_safe(Path::new(r"C:\Windows\x")));
        assert!(!snap_rel_safe(Path::new(r"..\a.txt")));
        assert!(!snap_rel_safe(Path::new(r"\x")));
    }
}

// 5.63 (furo 3): the data-dir master secrets are refused by file_read
// (the boot registration in the vault masks them everywhere anyway)
#[test]
fn tool_file_read_refuses_the_master_secret_files() {
    let dd = std::env::temp_dir().join(format!("nous-563-dd-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dd);
    std::fs::create_dir_all(&dd).unwrap();
    let tokfile = dd.join("api-token");
    std::fs::write(&tokfile, "abcdef0123456789abcdef0123456789").unwrap();
    let reg = Arc::new(ProcReg::new());
    let todos = Arc::new(Mutex::new(HashMap::new()));
    let mut env = test_toolenv(&reg, &todos);
    env.data_dir = Some(&dd);
    let r = tool_file_read(
        Some(&env),
        &json!({"path": tokfile.to_string_lossy().to_string()}),
    );
    assert!(
        matches!(&r, ToolResult::Error(e) if e.contains("master secret")),
        "{}",
        toolres_str(&r)
    );
    // 5.65: the boot ticket is refused too (the live credential of
    // this boot; never registered in the vault — it changes on every
    // start — so this list is its only guard against file_read)
    let bt = dd.join("boot-ticket");
    std::fs::write(&bt, "ee".repeat(32)).unwrap();
    let rbt = tool_file_read(
        Some(&env),
        &json!({"path": bt.to_string_lossy().to_string()}),
    );
    assert!(
        matches!(&rbt, ToolResult::Error(e) if e.contains("master secret")),
        "{}",
        toolres_str(&rbt)
    );
    // 5.67: the web door's files too (the auth's hash + the live
    // sessions — the model must not read the house's web credential)
    for name in ["webauth.json", "sessions.json"] {
        let f = dd.join(name);
        std::fs::write(&f, "{}").unwrap();
        let r = tool_file_read(
            Some(&env),
            &json!({"path": f.to_string_lossy().to_string()}),
        );
        assert!(
            matches!(&r, ToolResult::Error(e) if e.contains("master secret")),
            "{name} must be protected: {}",
            toolres_str(&r)
        );
    }
    // an ordinary data file is still readable
    let okf = dd.join("notes.txt");
    std::fs::write(&okf, "hello").unwrap();
    let r2 = tool_file_read(
        Some(&env),
        &json!({"path": okf.to_string_lossy().to_string()}),
    );
    assert!(
        matches!(&r2, ToolResult::Material(_)),
        "{}",
        toolres_str(&r2)
    );
    let _ = std::fs::remove_dir_all(&dd);
}

// 5.63 (furo 3b, MEASURED live: the chat loop pushed the tool result
// raw into the model's messages): mask_tool_result = the level-1 gate
// on every tool result the chat sees
#[test]
fn mask_tool_result_masks_known_values_and_fails_closed_when_locked() {
    let d = std::env::temp_dir().join(format!("nous-563-mask-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let st = SecretStore::open(&d).unwrap();
    let hex = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    st.store_scoped("api:token", "", hex).unwrap();
    let out = mask_tool_result(&st, &format!("o ficheiro tem {hex} dentro")).unwrap();
    assert!(!out.contains(hex), "the registered value must not survive: {out}");
    assert!(out.contains("[[SEGREDO:api:token]]"), "{out}");
    // a secret-shaped value the detector knows is stored + masked too
    let out2 = mask_tool_result(&st, "a password e MinhaSenhaForte123").unwrap();
    assert!(!out2.contains("MinhaSenhaForte123"), "{out2}");
    // locked vault = the result is blocked (fail-closed)
    let dl = std::env::temp_dir().join(format!("nous-563-maskl-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dl);
    std::fs::create_dir_all(&dl).unwrap();
    let lk = SecretStore::open_locked(&dl).unwrap();
    assert!(mask_tool_result(&lk, "qualquer texto").is_err());
    let _ = std::fs::remove_dir_all(&d);
    let _ = std::fs::remove_dir_all(&dl);
}

// 5.13 (new session): the /novo — the exchanges before the marker
// leave the session, the ones after stay; the memory (claims) is not
// a session
#[test]
fn session_active_novo_marks_the_start_of_the_conversation() {
    let mk = |ts: i64| crate::raw::RawEntry {
        ts,
        source: "TUI".into(),
        text: "t".into(),
        context: Some("TUI interativa. CWD: C:\\proj".into()),
        answer: Some("a".into()),
        status: None,
    };
    let before = mk(100);
    let after = mk(200);
    let cwd = Some("C:\\proj");
    // without /novo (marker 0): everything passes
    assert!(session_active(cwd, &before, 0));
    assert!(session_active(cwd, &after, 0));
    // /novo at 150: only the exchanges from it on
    assert!(!session_active(cwd, &before, 150), "before the marker leaves");
    assert!(session_active(cwd, &after, 150), "after the marker stays");
    // the marker is per project: another folder doesn't match in any
    // form (the CWD is what filters)
    assert!(!session_active(Some(r"C:\outro"), &before, 0));
    assert!(!session_active(Some(r"C:\outro"), &after, 150));
    // without a CWD filter (the oracle's global tail): only the
    // timestamp decides
    assert!(!session_active(None, &before, 150));
    assert!(session_active(None, &after, 150));
}

// 5.19c: the session's list (the web's /sessoes) — the segments
// between the markers, newest first, only the answered turns
#[test]
fn sessoes_listar_cuts_the_segments_between_the_markers() {
    let mk = |ts: i64, q: &str, a: Option<&str>| crate::raw::RawEntry {
        ts,
        source: "web".into(),
        text: q.into(),
        context: None,
        answer: a.map(|s| s.into()),
        status: None,
    };
    let entries = vec![
        mk(100, "primeira pergunta", Some("a1")),
        mk(110, "segunda", Some("a2")),
        // a capture without an answer (not a conversation)
        mk(120, "ingestao", None),
        mk(200, "terceira", Some("a3")),
        mk(300, "quarta (atual)", Some("a4")),
    ];
    // no markers: one segment (the whole history is the session)
    let l = sessoes_listar(&entries, &[]);
    assert_eq!(l.len(), 1, "{l:?}");
    assert_eq!(l[0]["idx"], 1);
    assert_eq!(l[0]["inicio"], 0);
    assert_eq!(l[0]["n"], 4, "only the answered turns: {l:?}");
    assert_eq!(l[0]["atual"], true);
    assert_eq!(l[0]["primeira"], "primeira pergunta");
    // two markers: three segments, newest first
    let l2 = sessoes_listar(&entries, &[200, 300]);
    assert_eq!(l2.len(), 3, "{l2:?}");
    assert_eq!(l2[0]["idx"], 3, "the newest comes first");
    assert_eq!(l2[0]["inicio"], 300);
    assert_eq!(l2[0]["n"], 1);
    assert_eq!(l2[0]["atual"], true, "the open segment is the current one");
    assert_eq!(l2[1]["inicio"], 200);
    assert_eq!(l2[1]["n"], 1);
    assert_eq!(l2[1]["atual"], false);
    assert_eq!(l2[2]["inicio"], 0);
    assert_eq!(l2[2]["n"], 2);
    // the order of the markers doesn't matter (they are sorted)
    let l3 = sessoes_listar(&entries, &[300, 200]);
    assert_eq!(l3, l2, "the markers are order-independent");
    // a marker with no turn of its own = an empty segment (the
    // /novo the user just did, no question yet)
    let l4 = sessoes_listar(&entries, &[350]);
    assert_eq!(l4[0]["n"], 0, "{l4:?}");
    assert_eq!(l4[0]["inicio"], 350);
    assert_eq!(l4[0]["atual"], true);
}

// build 5.14: the local file as a source of the memory — the hash is
// the freshness (same hash = no changes)
#[test]
fn memory_file_hash_and_freshness() {
    // known sha256 vector ("abc")
    assert_eq!(
        file_hash(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert!(
        file_equal(&Some("h".into()), "h"),
        "hash igual = sem mudancas"
    );
    assert!(
        !file_equal(&Some("h1".into()), "h2"),
        "hash mudou = re-ingesta"
    );
    assert!(
        !file_equal(&None, "h"),
        "sem hash anterior = primeira ingesta"
    );
}

// 5.47: the notify tool's `para` — the NAMED channel (the user's
// request to reach a contact: telegram, whatsapp, ...). The name
// is matched against the config: a wrong name lists the configured
// ones (the model corrects itself); no channels = a clean error;
// without `para` the panel's alert path is unchanged
#[test]
fn the_notify_tool_sends_through_the_named_channel() {
    let cfg = crate::config::NotifyConfig {
        targets: vec![crate::config::NotifyTarget {
            name: "antonio_telegram".to_string(),
            url: "https://example.invalid/post".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let env = ToolEnv {
        cmd_now: None,
        shell_stall_secs: 300,
        shell_cap_secs: 14400,
        inline_nudges: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        // 5.80: autonomous mode (off in tests unless a test sets it)
        autonomous: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        cwd: PathBuf::from("."),
        allow: vec![],
        always: vec![],
        always_path: None,
        always_proj: vec![],
        always_proj_path: None,
        session: Arc::new(Mutex::new(Vec::new())),
        auth: None,
        sink: None,
        snap_rid: None,
        cancel: None,
        procs: None,
        todos: None,
        todo_key: None,
        todos_path: None,
        tasks: None,
        alerts: None,
        db: None,
        data_dir: None,
        eb_guard: None,
        artifact: Arc::new(Mutex::new(None)),
        graph: None,
        notify: Some(&cfg),
        vault: None,
        exe: None,
        self_update_cfg: None,
        api_port: 8642,
        plugins: None, // 6.2: the tests have no plugins
    };
    let r = tool_notify(
        Some(&env),
        &json!({"mensagem": "ola", "para": "whatsapp"}),
        &|_: &str| {},
    );
    let ToolResult::Error(e) = r else {
        panic!("a wrong name must be refused");
    };
    assert!(
        e.contains("unknown channel 'whatsapp'") && e.contains("antonio_telegram"),
        "{e}"
    );

    // no channels configured: the clean error (the model stops
    // offering the send)
    let env_none = ToolEnv {
        cmd_now: None,
        shell_stall_secs: 300,
        shell_cap_secs: 14400,
        inline_nudges: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        // 5.80: autonomous mode (off in tests unless a test sets it)
        autonomous: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        cwd: PathBuf::from("."),
        allow: vec![],
        always: vec![],
        always_path: None,
        always_proj: vec![],
        always_proj_path: None,
        session: Arc::new(Mutex::new(Vec::new())),
        auth: None,
        sink: None,
        snap_rid: None,
        cancel: None,
        procs: None,
        todos: None,
        todo_key: None,
        todos_path: None,
        tasks: None,
        alerts: None,
        db: None,
        data_dir: None,
        eb_guard: None,
        artifact: Arc::new(Mutex::new(None)),
        graph: None,
        notify: None,
        vault: None,
        exe: None,
        self_update_cfg: None,
        api_port: 8642,
        plugins: None, // 6.2: the tests have no plugins
    };
    let r = tool_notify(
        Some(&env_none),
        &json!({"mensagem": "ola", "para": "x"}),
        &|_: &str| {},
    );
    let ToolResult::Error(e) = r else {
        panic!("no channels = a clean error");
    };
    assert!(e.contains("no channels configured"), "{e}");

    // without `para`: the panel's alert path is unchanged (the
    // channel is not touched)
    let alerts = Arc::new(Mutex::new(Vec::new()));
    let env_panel = ToolEnv {
        cmd_now: None,
        shell_stall_secs: 300,
        shell_cap_secs: 14400,
        inline_nudges: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        // 5.80: autonomous mode (off in tests unless a test sets it)
        autonomous: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        cwd: PathBuf::from("."),
        allow: vec![],
        always: vec![],
        always_path: None,
        always_proj: vec![],
        always_proj_path: None,
        session: Arc::new(Mutex::new(Vec::new())),
        auth: None,
        sink: None,
        snap_rid: None,
        cancel: None,
        procs: None,
        todos: None,
        todo_key: None,
        todos_path: None,
        tasks: None,
        alerts: Some(&alerts),
        db: None,
        data_dir: None,
        eb_guard: None,
        artifact: Arc::new(Mutex::new(None)),
        graph: None,
        notify: Some(&cfg),
        vault: None,
        exe: None,
        self_update_cfg: None,
        api_port: 8642,
        plugins: None, // 6.2: the tests have no plugins
    };
    let r = tool_notify(Some(&env_panel), &json!({"mensagem": "ola"}), &|_: &str| {});
    assert!(matches!(r, ToolResult::Material(_)), "the alert goes on");
    assert_eq!(alerts.lock().unwrap().len(), 1, "one alert enqueued");
}

// 8d: the plugins' health threshold (the auto-improvement's
// autonomous loop). A plugin is "unhealthy" when it has AT LEAST
// MIN_CALLS (10) calls and AT LEAST MIN_ERRORS (3) of them failed.
// Pure function: the test checks the rule in isolation
#[test]
fn the_plugin_health_threshold_is_deterministic() {
    // below the calls' threshold (9 calls, 5 errors) = healthy
    let s1 = serde_json::json!([
        {"name": "a", "calls": 9, "errors": 5},
        {"name": "b", "calls": 9, "errors": 50},
    ]);
    assert!(plugin_health_unhealthy(&s1).is_empty(), "{s1:?}");

    // below the errors' threshold (10 calls, 2 errors) = healthy
    let s2 = serde_json::json!([
        {"name": "c", "calls": 10, "errors": 2},
        {"name": "d", "calls": 100, "errors": 2},
    ]);
    assert!(plugin_health_unhealthy(&s2).is_empty(), "{s2:?}");

    // at the threshold (10 calls, 3 errors) = unhealthy
    let s3 = serde_json::json!([
        {"name": "e", "calls": 10, "errors": 3},
    ]);
    let u = plugin_health_unhealthy(&s3);
    assert_eq!(u.len(), 1, "{s3:?}");
    assert_eq!(u[0].0, "e");
    assert_eq!(u[0].1, 10);
    assert_eq!(u[0].2, 3);

    // above both thresholds (50 calls, 20 errors) = unhealthy
    let s4 = serde_json::json!([
        {"name": "f", "calls": 50, "errors": 20},
        {"name": "g", "calls": 3, "errors": 3},
    ]);
    let u4 = plugin_health_unhealthy(&s4);
    assert_eq!(u4.len(), 1, "only f is unhealthy: {s4:?}");
    assert_eq!(u4[0].0, "f");

    // zero calls = healthy (no data)
    let s5 = serde_json::json!([
        {"name": "h", "calls": 0, "errors": 0},
    ]);
    assert!(plugin_health_unhealthy(&s5).is_empty(), "{s5:?}");

    // not an array = empty (fail-soft)
    let s6 = serde_json::json!({"x": 1});
    assert!(plugin_health_unhealthy(&s6).is_empty(), "{s6:?}");

    // empty array = empty
    let s7 = serde_json::json!([]);
    assert!(plugin_health_unhealthy(&s7).is_empty(), "{s7:?}");
}

// --- 5.71: the SMART limits (the tree dies, the drain is bounded,
// the command is visible, the stall is logged). The signal is the
// OUTPUT, not the clock: a job that prints runs as long as it
// needs; a job that goes silent is STALLED; the cap is the
// backstop for the job that never stops printing ---

/// the OS's processes whose cmdline carries the marker (the tree
/// leak is detectable: the marker is one nobody else uses)
fn os_cmdline_has_marker(marker: &str) -> bool {
    #[cfg(windows)]
    {
        let r = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "Get-CimInstance Win32_Process | Select-Object -ExpandProperty CommandLine | Out-String",
            ])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();
        r.contains(marker)
    }
    #[cfg(not(windows))]
    {
        let mut found = false;
        if let Ok(d) = std::fs::read_dir("/proc") {
            for e in d.flatten() {
                let n = e.file_name();
                let n = n.to_string_lossy();
                if !n.chars().all(|c| c.is_ascii_digit()) {
                    continue;
                }
                let c =
                    std::fs::read_to_string(format!("/proc/{n}/cmdline")).unwrap_or_default();
                if c.contains(marker) {
                    found = true;
                    break;
                }
            }
        }
        found
    }
}

#[test]
fn shell_stall_kills_the_tree_and_returns_bounded() {
    // MEASURED DEFECT (2026-12-22, session Lysis): the old 120s
    // wall-clock timeout killed only the direct child; the orphans
    // (npx -> node -> wrangler) held the output pipe and parked the
    // session for 76 minutes. A SILENT command whose children keep
    // the pipe open (a shell pipeline: both ends inherit it) must
    // (1) return bounded, with the partial output, and (2) leave no
    // orphan behind. The kill is the STALL (no output byte for the
    // limit) — not the clock
    let marker = "31337";
    let cmd = if cfg!(windows) {
        // ping runs forever (its output goes to NUL) and findstr
        // waits on it: the orphans hold OUR output pipe, and nothing
        // is printed after the echo
        format!("echo probe571-ok && ping -n {marker} 127.0.0.1 > NUL | findstr /V \"\"")
    } else {
        format!("echo probe571-ok && sleep {marker} | cat")
    };
    let started = Instant::now();
    let o = run_shell_t(&cmd, "", Some(2), Some(30), None, None, None).expect("run");
    let dt = started.elapsed();
    assert!(dt < Duration::from_secs(25), "bounded: took {dt:?}");
    assert_eq!(o.kill, KillHow::Stalled);
    let so = String::from_utf8_lossy(&o.stdout);
    assert!(so.contains("probe571-ok"), "partial output: {so}");
    // the tree is dead (the orphan was holding the pipe)
    std::thread::sleep(Duration::from_millis(700));
    assert!(
        !os_cmdline_has_marker(marker),
        "the orphan survived the stall kill"
    );
}

#[test]
fn proc_kill_kills_the_tree_and_the_state_flips() {
    // the background's kill had the same defect (only the direct
    // child): the orphans held the pipes, the drain never ended, and
    // the state never flipped (the process stayed "running" forever).
    // Now: the tree is killed, the reap is bounded, the state flips
    let marker = "31338";
    let reg = Arc::new(ProcReg::new());
    let cmd = if cfg!(windows) {
        format!("echo probe571-bg && ping -n {marker} 127.0.0.1 | findstr /V \"\"")
    } else {
        format!("echo probe571-bg && sleep {marker} | cat")
    };
    let (id, _pid) = reg.launch(&cmd, "", None, &|_| {}).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(reg.query(&id).is_some_and(|(e, _, _)| e == 0), "not running");
    let started = Instant::now();
    reg.kill(&id).expect("kill");
    // the state flips BOUNDED (pre-5.71: the reap parked on the
    // drain's unbounded join with the orphan)
    assert!(
        proc_wait_state(&reg, &id, 2, 20),
        "the state did not flip in 20s"
    );
    assert!(started.elapsed() < Duration::from_secs(20));
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        !os_cmdline_has_marker(marker),
        "the orphan survived the kill"
    );
}

#[test]
fn run_stall_registers_and_unregisters_cmd_now() {
    // the visibility: while the command runs, the daemon's slot has
    // it (the panel + /v1/status read it); when it ends, it is gone
    let slot: Arc<Mutex<Vec<Arc<CmdNow>>>> = Arc::new(Mutex::new(Vec::new()));
    let marker = "31339";
    let cmd = if cfg!(windows) {
        format!("ping -n {marker} 127.0.0.1 > NUL")
    } else {
        format!("sleep {marker}")
    };
    let handle = {
        let slot2 = slot.clone();
        let cmd2 = cmd.clone();
        std::thread::spawn(move || {
            run_shell_t(&cmd2, "", Some(3), Some(8), None, Some(slot2), None).expect("run")
        })
    };
    // visible while it runs (poll up to 5s)
    let mut seen = false;
    let fim = Instant::now() + Duration::from_secs(5);
    while Instant::now() < fim {
        let v = slot.lock().unwrap();
        if v.iter().any(|c| c.cmd.contains(marker)) {
            seen = true;
            break;
        }
        drop(v);
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(seen, "the running command was not registered");
    let o = handle.join().unwrap();
    assert_eq!(o.kill, KillHow::Stalled);
    let v = slot.lock().unwrap();
    assert!(v.is_empty(), "the slot was not cleaned up");
}

#[test]
fn wait_child_logs_the_stall_warning() {
    // the stall is ANNOUNCED before the kill ("no output for Ns —
    // watching"): the user sees it coming (and can still Esc). A
    // quiet command, stall 4s -> the warning at 2s, the kill at 4s
    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    let cmd = if cfg!(windows) {
        "ping -n 30 127.0.0.1 > NUL"
    } else {
        "sleep 30"
    };
    let logs2 = logs.clone();
    let o = run_shell_t(cmd, "", Some(4), Some(8), None, None, Some(&|m| {
        logs2.lock().unwrap().push(m.to_string());
    }))
    .expect("run");
    assert_eq!(o.kill, KillHow::Stalled);
    let all = logs.lock().unwrap();
    assert!(
        all.iter().any(|l| l.contains("no output for")),
        "the stall warning is missing: {all:?}"
    );
}

#[test]
fn a_command_with_progress_is_not_killed() {
    // the user's standard (2026-12-23): "a command may take a very
    // long time — that is how it is supposed to be". The signal is
    // the OUTPUT: a command that keeps producing output (a tick per
    // second, far below the stall's limit of 3s) runs to its NATURAL
    // end, no matter how long (the old 120s wall-clock would have
    // killed it mid-way — the regression this test locks out). A
    // python one-liner: the same command on every OS (the cmd's
    // for-loop is a no-go — its `%` handling changed between builds).
    // The stall is GENEROUS (30s): the silence clock starts at the
    // spawn, and on a cold CI runner the interpreter's start-up
    // latency is the first thing to count as silence (MEASURED: the
    // CI failed with stall=3s). The command itself takes ~5s
    let cmd = "python -c \"import time; [(print('tick571p'+str(i), flush=True), time.sleep(1)) for i in range(1,6)]\"";
    let o = run_shell_t(cmd, "", Some(30), Some(120), None, None, None).expect("run");
    assert_eq!(o.kill, KillHow::Natural, "the progress was not honored");
    assert!(o.status.success(), "the command must exit 0");
    let so = String::from_utf8_lossy(&o.stdout);
    assert!(so.contains("tick571p1") && so.contains("tick571p5"), "the ticks: {so}");
}

#[test]
fn cap_kills_the_chatty_loop() {
    // the backstop: a command that NEVER stops producing output (a
    // broken retry loop) is killed at the CAP — the session is never
    // parked forever, and the answer says where the job belongs
    // (background=true). The cap is short here (20s); the default is
    // 4h. A python one-liner: the same command on every OS. The cap
    // must outlast the interpreter's start-up on a cold CI runner
    // (MEASURED: the CI failed with cap=4s — the kill landed before
    // the first byte, the partial output was empty), so 20s; the
    // stall stays huge (120s) so it can never fire first
    let cmd = "python -c \"import time; [(print('tick571c', flush=True), time.sleep(1)) for _ in iter(int,1)]\"";
    let started = Instant::now();
    let o = run_shell_t(cmd, "", Some(120), Some(20), None, None, None).expect("run");
    let dt = started.elapsed();
    assert!(dt < Duration::from_secs(60), "bounded: took {dt:?}");
    assert_eq!(o.kill, KillHow::Cap, "the cap must kill the chatty loop");
    let so = String::from_utf8_lossy(&o.stdout);
    assert!(so.contains("tick571c"), "the partial output: {so}");
}

// --- 5.72: the plan is persisted (data/todos.json) — the
// continuity survives the daemon's restart (MEASURED 2026-12-23:
// the 5.71 deploy killed a running task's plan, which was in
// memory only, and the work had to be rebuilt from the
// conversation) ---

/// a unique temp dir per test (the tests run in parallel in the
/// same process — a shared file would contaminate the loads)
fn todos572_dir() -> PathBuf {
    static N: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let d = std::env::temp_dir().join(format!(
        "nous-todos572-{}-{n}",
        std::process::id()
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn todos_persist_roundtrip_and_corrupt_is_fail_soft() {
    let d = todos572_dir();
    let p = d.join("todos.json");

    // a missing file = no plans (the normal first boot), no error
    let (m, e) = todos_load(&p);
    assert!(m.is_empty());
    assert!(e.is_none());

    // the roundtrip: what the model saved is exactly what the next
    // boot reads (the whole map, several CWDs — the multi-project)
    let mut plans: HashMap<String, Vec<Task>> = HashMap::new();
    plans.insert(
        "c:\\projeto-a".to_string(),
        vec![
            Task { text: "passo 1".into(), state: "done".into() },
            Task { text: "passo 2".into(), state: "in_progress".into() },
            Task { text: "passo 3".into(), state: "pending".into() },
        ],
    );
    plans.insert(
        "c:\\projeto-b".to_string(),
        vec![Task { text: "x".into(), state: "pending".into() }],
    );
    todos_save(&p, &plans).unwrap();
    let (m2, e2) = todos_load(&p);
    assert!(e2.is_none(), "a valid file loads clean: {e2:?}");
    assert_eq!(m2, plans, "the roundtrip must be lossless");
    // the atomic write left no tmp sibling behind
    let leftovers: Vec<String> = std::fs::read_dir(&d)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(leftovers, vec!["todos.json".to_string()], "{leftovers:?}");

    // a corrupt file = no plans + a VISIBLE error (the 5.60 lesson:
    // a swallowed corruption drops the user's plans silent)
    std::fs::write(&p, "{ not json at all").unwrap();
    let (m3, e3) = todos_load(&p);
    assert!(m3.is_empty());
    assert!(e3.is_some(), "the corruption must be visible: {e3:?}");
}

#[test]
fn tool_todo_persists_the_plan_to_disk() {
    let d = todos572_dir();
    let p = d.join("todos.json");
    let reg = Arc::new(ProcReg::new());
    let todos = Mutex::new(HashMap::new());
    let env = ToolEnv {
        cmd_now: None,
        shell_stall_secs: 300,
        shell_cap_secs: 14400,
        inline_nudges: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        // 5.80: autonomous mode (off in tests unless a test sets it)
        autonomous: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        cwd: PathBuf::from("."),
        allow: vec![],
        always: vec![],
        always_path: None,
        always_proj: vec![],
        always_proj_path: None,
        session: Arc::new(Mutex::new(Vec::new())),
        auth: None,
        sink: None,
        snap_rid: None,
        cancel: None,
        procs: Some(&reg),
        todos: Some(&todos),
        todo_key: Some("c:\\projeto-p".to_string()),
        todos_path: Some(&p),
        tasks: None,
        alerts: None,
        db: None,
        data_dir: None,
        eb_guard: None,
        artifact: Arc::new(Mutex::new(None)),
        graph: None,
        notify: None,
        vault: None,
        exe: None,
        self_update_cfg: None,
        api_port: 8642,
        plugins: None,
    };
    // the plan is created: it lands on DISK (not only in memory)
    let r = tool_todo(
        Some(&env),
        &json!({"tasks": [
            {"text": "passo 1", "state": "in_progress"},
            {"text": "passo 2", "state": "pending"}
        ]}),
        &|_| {},
    );
    assert!(matches!(r, ToolResult::Material(_)), "{r:?}");
    assert!(p.exists(), "the plan must be on disk");
    let (m, _) = todos_load(&p);
    assert_eq!(m.get("c:\\projeto-p").unwrap().len(), 2);
    // an update rewrites the file (the next boot sees the latest)
    let _ = tool_todo(
        Some(&env),
        &json!({"tasks": [
            {"text": "passo 1", "state": "done"},
            {"text": "passo 2", "state": "in_progress"}
        ]}),
        &|_| {},
    );
    let (m, _) = todos_load(&p);
    let l = m.get("c:\\projeto-p").unwrap();
    assert_eq!(l[0].state, "done");
    assert_eq!(l[1].state, "in_progress");
    // a CLEARED plan persists as empty (a boot must not resurrect
    // it: plan_has_pending(empty) = false, the prompt skips it)
    let _ = tool_todo(Some(&env), &json!({"tasks": []}), &|_| {});
    let (m, _) = todos_load(&p);
    let l = m.get("c:\\projeto-p").unwrap();
    assert!(l.is_empty(), "the cleared plan stays empty on disk: {l:?}");
    assert!(!plan_has_pending(l));
}

// --- 5.73: the weekly email's content goes in the RIGHT field of
// the gmail send_message (MEASURED 2026-12-23: the 5.52's HTML page
// went out in `body` — the PLAIN TEXT field — and Gmail delivered
// the raw source instead of rendering it) ---

#[test]
fn weekly_email_content_uses_htmlbody_for_html_and_body_for_text() {
    // the 5.52's page: HTML in htmlBody, NEVER in body (the gmail
    // MCP's documented split: body = plain text only)
    let page = "<!doctype html>\n<html lang=\"pt\"><body><h1>x</h1></body></html>";
    let a = Daemon::weekly_email_content(page);
    assert_eq!(a.get("htmlBody").and_then(|v| v.as_str()), Some(page));
    assert!(a.get("body").is_none(), "no body for an html page: {a:?}");

    // the fallback (the router's plain summary) stays in body
    let txt = "modelo X: score 0.99 em 469 calls";
    let b = Daemon::weekly_email_content(txt);
    assert_eq!(b.get("body").and_then(|v| v.as_str()), Some(txt));
    assert!(b.get("htmlBody").is_none(), "no htmlBody for text: {b:?}");

    // leading whitespace does not fool the sniff (a template that
    // renders with a blank line before the doctype is still html)
    let c = Daemon::weekly_email_content("   \n<!doctype html>\n<p>x</p>");
    assert!(c.get("htmlBody").is_some(), "html with leading ws: {c:?}");

    // an empty summary is plain (no field may claim it as html)
    let d = Daemon::weekly_email_content("");
    assert!(d.get("body").is_some() && d.get("htmlBody").is_none());
}

// --- 5.74: the authorization card shows WHAT THE MODEL WANTS TO
// DO (MEASURED 2026-12-23, Lysis: the card showed a command —
// "process_check proc-14", a daemon's OWN tool's name — with no
// intent, and the user could not decide: "I don't know what
// you're asking me to authorize") ---

#[test]
fn the_run_guard_catches_nous_tool_names_as_shell_commands() {
    // the measured case: a tool's name with a tool's argument
    assert_eq!(
        nous_tool_name_in_cmd("process_check proc-14").as_deref(),
        Some("process_check")
    );
    assert_eq!(
        nous_tool_name_in_cmd("todo").as_deref(),
        Some("todo")
    );
    // case-insensitive
    assert_eq!(
        nous_tool_name_in_cmd("Process_Check proc-1").as_deref(),
        Some("process_check")
    );
    // composites are not tool names (the split stops at the
    // separators: the FIRST token decides)
    assert_eq!(nous_tool_name_in_cmd("git log && echo todo"), None);
    assert_eq!(nous_tool_name_in_cmd("python -c 'print(1)'"), None);
    assert_eq!(nous_tool_name_in_cmd("cargo build 2>&1 | tail"), None);
    // a file named like the tool (the .sh) is NOT the tool
    assert_eq!(nous_tool_name_in_cmd("todo.sh --flag"), None);
    assert_eq!(nous_tool_name_in_cmd(""), None);
}

#[test]
fn tool_run_rejects_a_nous_tool_name_without_asking_the_user() {
    // the guard answers the MODEL before the card (no auth, no
    // channel needed: with auth: None a normal out-of-allowlist
    // command would say "not authorized" — the guard's message is
    // different and corrects the model)
    let reg = Arc::new(ProcReg::new());
    let todos = Mutex::new(HashMap::new());
    let env = ToolEnv {
        cmd_now: None,
        shell_stall_secs: 300,
        shell_cap_secs: 14400,
        inline_nudges: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        // 5.80: autonomous mode (off in tests unless a test sets it)
        autonomous: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        cwd: PathBuf::from("."),
        allow: vec![],
        always: vec![],
        always_path: None,
        always_proj: vec![],
        always_proj_path: None,
        session: Arc::new(Mutex::new(Vec::new())),
        auth: None,
        sink: None,
        snap_rid: None,
        cancel: None,
        procs: Some(&reg),
        todos: Some(&todos),
        todo_key: Some("c:\\projeto-q".to_string()),
        todos_path: None,
        tasks: None,
        alerts: None,
        db: None,
        data_dir: None,
        eb_guard: None,
        artifact: Arc::new(Mutex::new(None)),
        graph: None,
        notify: None,
        vault: None,
        exe: None,
        self_update_cfg: None,
        api_port: 8642,
        plugins: None,
    };
    let r = tool_run(
        Some(&env),
        &json!({"cmd": "process_check proc-14", "motivo": "ver o build"}),
        &|_| {},
    );
    let ToolResult::Error(e) = r else {
        panic!("an error was expected: {r:?}")
    };
    assert!(e.contains("NOUS tool"), "{e}");
    assert!(e.contains("process_check"), "{e}");
    assert!(!e.contains("not authorized"), "the guard's message: {e}");
}

#[test]
fn the_pending_auth_item_carries_the_model_motive() {
    // the slot's info (the Daemon's ask builds it with "motivo" +
    // the 5.77 "resumo") rides to the web's /v1/status and the
    // panel — the web's card renders it at the top (the same fix
    // as the TUI's)
    let slot = AuthSlot::with_info(json!({
        "t": "auth",
        "cmd": "curl https://x",
        "motivos": [],
        "motivo": "verificar o endpoint",
        "resumo": "liga ao endpoint e mostra o codigo de resposta"
    }));
    let v = pending_item("auth1", &slot);
    assert_eq!(v["motivo"], "verificar o endpoint");
    // 5.77: the plain summary rides too (the web's card's 1st line:
    // the shared-project approver reads it before the raw command)
    assert_eq!(v["resumo"], "liga ao endpoint e mostra o codigo de resposta");
    assert_eq!(v["cmd"], "curl https://x");
}

#[test]
fn the_run_schema_requires_the_plain_summary() {
    // 5.77: the approver is a STRANGER (the user: the project is
    // shared, "the people must know what they are authorizing").
    // The model is FORCED to write the resumo (the required
    // argument) — so the card's 1st line is never empty on a run
    // ask (the 5.74 motivo says WHY the model needs the result;
    // the resumo says WHAT the command does)
    let run = crate::tools::builtin_defs()
        .into_iter()
        .find(|d| d.name == "run")
        .expect("the run tool");
    let req = run.parameters["required"].as_array().expect("required");
    assert!(
        req.iter().any(|v| v == "resumo"),
        "resumo e obrigatorio no schema: {req:?}"
    );
    assert!(
        run.parameters["properties"]["resumo"].is_object(),
        "a propriedade resumo existe no schema"
    );
}
