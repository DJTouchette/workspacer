//! How long it takes to settle turns, and whether the chat is whole then.
//! WKS_SPEED=<calls> and WKS_SPEED_CASE=<name> pick one.
use std::io::Write;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::session::conversation::{turn_end, CodexFile, ConversationItem, FileReader, History, Step};
use crate::session::ConversationStore;
use crate::store::Db;

const LONG: Duration = Duration::from_secs(600);

fn reader() -> Box<dyn FileReader> {
    Box::new(CodexFile::new(false))
}

fn event(payload: Value) -> Value {
    json!({ "timestamp": "2026-12-31T10:00:00.000Z", "type": "event_msg", "payload": payload })
}

fn response(payload: Value) -> Value {
    json!({ "timestamp": "2026-12-31T10:00:00.000Z", "type": "response_item", "payload": payload })
}

fn user(id: &str) -> (Vec<Value>, ConversationItem) {
    let row = event(json!({ "type": "item_completed", "item": { "type": "UserMessage", "id": format!("i{id}"), "client_id": id, "content": [{ "type": "text", "text": id }] } }));
    (vec![row], ConversationItem::UserMessage { text: id.into(), uuid: Some(id.into()), receipt_uuid: None, message_id: None, timestamp: None })
}

fn call(id: &str, command: &str, output: &str) -> (Vec<Value>, Vec<ConversationItem>) {
    let arguments = json!({ "cmd": command }).to_string();
    let rows = vec![
        response(json!({ "type": "function_call", "name": "exec_command", "call_id": id, "arguments": arguments })),
        event(json!({ "type": "item_completed", "item": { "type": "CommandExecution", "id": id, "command": ["bash", "-lc", command], "status": "completed", "aggregated_output": output, "exit_code": 0 } })),
        response(json!({ "type": "function_call_output", "call_id": id, "output": output })),
    ];
    let items = vec![
        ConversationItem::ToolUse { id: id.into(), name: "shell".into(), input: json!({ "command": command }), timestamp: None },
        ConversationItem::ToolResult { tool_use_id: id.into(), content: output.into(), is_error: false, timestamp: None },
    ];
    (rows, items)
}

fn text(id: &str, text: &str, old: bool) -> (Vec<Value>, ConversationItem) {
    let content = json!([{ "type": "output_text", "text": text }]);
    let rows = if old {
        vec![event(json!({ "type": "agent_message", "message": text })), response(json!({ "type": "message", "role": "assistant", "content": content }))]
    } else {
        vec![
            event(json!({ "type": "item_completed", "item": { "type": "AgentMessage", "id": id, "content": [{ "type": "Text", "text": text }] } })),
            response(json!({ "type": "message", "role": "assistant", "id": id, "content": content })),
        ]
    };
    (rows, ConversationItem::AssistantText { text: text.into(), message_id: Some(id.into()), timestamp: None })
}

fn unheard(id: &str) -> Vec<Value> {
    vec![
        response(json!({ "type": "function_call", "name": "view_image", "call_id": id, "arguments": "{\"path\":\"/x.png\"}" })),
        response(json!({ "type": "function_call_output", "call_id": id, "output": "no such picture" })),
    ]
}

fn starts(turn: usize) -> Value {
    event(json!({ "type": "task_started", "turn_id": format!("t{turn}") }))
}

fn over(turn: usize) -> Value {
    event(json!({ "type": "task_complete", "turn_id": format!("t{turn}") }))
}

fn says(item: &ConversationItem) -> String {
    match item {
        ConversationItem::ToolUse { id, input, .. } => format!("C {id} {input}"),
        ConversationItem::ToolResult { tool_use_id, content, .. } => format!("O {tool_use_id} {}", &content[..content.len().min(40)]),
        ConversationItem::UserMessage { text, .. } => format!("U {text}"),
        ConversationItem::AssistantText { text, .. } => format!("A {} {}", text.len(), &text[..text.len().min(40)]),
        ConversationItem::Compaction { .. } => "compaction".into(),
        other => format!("{other:?}").chars().take(30).collect(),
    }
}

fn rss() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let of = |key: &str| status.lines().find(|l| l.starts_with(key)).and_then(|l| l.split_whitespace().nth(1)).unwrap().parse::<u64>().unwrap() / 1024;
    of("VmRSS:")
}


/// A chat of so many items in turns of ten, and a turn that runs, of which an engine missed the second half.
fn whole(case: &str, n: usize) {
    let (case, broken) = case.split_once('+').unwrap_or((case, ""));
    let dir = tempfile::tempdir().unwrap();
    let state = Db::open(dir.path().join("state.db")).unwrap();
    let rollout = dir.path().join("rollout.jsonl");
    let mut file = std::io::BufWriter::new(std::fs::File::create(&rollout).unwrap());
    let mut put = |rows: &[Value]| rows.iter().for_each(|row| writeln!(file, "{row}").unwrap());
    put(&[json!({ "timestamp": "2026-12-31T10:00:00.000Z", "type": "session_meta", "payload": match broken { "gone" => json!({ "id": "th", "history_base": { "thread_id": "01999999-0000-7000-8000-000000000001", "end_byte_offset": 4000 } }), _ => json!({ "id": "th" }) } })]);
    let conv = ConversationStore::new();
    conv.save_chats_in(&dir.path().join("chats.db"), &state);
    conv.open_chat("s", "codex", Some("/w"), None);
    let engine = conv.from_source("s", "one");
    engine.caught_up();
    let turns = n / 10;
    for turn in 0..=turns {
        put(&[starts(turn)]);
        let (rows, item) = user(&format!("u{turn}"));
        put(&rows);
        if turn == turns {
            put(&unheard("unheard"));
        }
        engine.begin(Step::Said);
        engine.push("s", vec![item]);
        for nth in 0..4 {
            let id = if case == "allsame" { "call_0".to_owned() } else if case == "counted" { format!("call_{nth}") } else { format!("c{turn}x{nth}") };
            let says = if case == "allsame" { "echo same".to_owned() } else if case == "counted" && turn % 3 == 0 { "echo same".to_owned() } else { format!("echo {turn} {nth}") };
            let (rows, items) = call(&id, &says, "done and so on and on, for some more words of it");
            put(&rows);
            if turn < turns || nth < 2 {
                engine.push("s", items);
            }
        }
        let (rows, item) = match case {
            // An old Codex, which names nothing, and an agent that always says the same.
            "allsame" => text(&format!("m{turn}"), "done", true),
            "old" => text(&format!("m{turn}"), &format!("answer {turn} with some words"), true),
            _ => text(&format!("m{turn}"), &format!("answer {turn} with some words"), false),
        };
        if turn < turns {
            put(&rows);
            put(&[over(turn)]);
            engine.push("s", vec![item]);
            engine.heard(&turn_end(&format!("t{turn}")));
        }
        engine.end();
        if turn % 200 == 0 {
            assert!(conv.flush_chats(LONG));
        }
    }
    drop(put);
    if broken == "torn" {
        write!(file, "{}", r#"{"timestamp":"2026-12-31T10:00:00.000Z","type":"event_msg","payl"#).unwrap();
    }
    file.flush().unwrap();
    assert!(conv.flush_chats(LONG));
    conv.close_chats_as_killed();
    drop((engine, conv));
    let conv = ConversationStore::new();
    conv.save_chats_in(&dir.path().join("chats.db"), &state);
    let chat = conv.load_chat("s");
    conv.open_chat("s", "codex", Some("/w"), chat);
    let engine = conv.from_source("s", "one");
    engine.caught_up();
    let settle = |what: &str, lost: bool| {
        if lost {
            engine.loses_place("s");
        }
        let stop = std::sync::atomic::AtomicBool::new(false);
        let (others, own) = (std::sync::Mutex::new(Duration::ZERO), std::sync::Mutex::new(Duration::ZERO));
        let most = std::sync::atomic::AtomicU64::new(0);
        std::thread::scope(|scope| {
            let (conv, stop, others, own, most) = (&conv, &stop, &others, &own, &most);
            let going = move || !stop.load(std::sync::atomic::Ordering::Relaxed);
            scope.spawn(move || {
                let mut nth = 0;
                while going() {
                    nth += 1;
                    let began = Instant::now();
                    conv.push(&format!("other-{}", nth % 64), vec![ConversationItem::AssistantNotice { text: "x".into(), notice: true, timestamp: None }]);
                    let took = began.elapsed();
                    let mut others = others.lock().unwrap();
                    *others = (*others).max(took);
                    drop(others);
                    std::thread::sleep(Duration::from_micros(500));
                }
            });
            // A reader of the same chat.
            scope.spawn(move || {
                while going() {
                    let began = Instant::now();
                    let _ = conv.seq("s");
                    let took = began.elapsed();
                    let mut own = own.lock().unwrap();
                    *own = (*own).max(took);
                    drop(own);
                    std::thread::sleep(Duration::from_micros(500));
                }
            });
            scope.spawn(move || {
                while going() {
                    most.fetch_max(rss(), std::sync::atomic::Ordering::Relaxed);
                    std::thread::sleep(Duration::from_millis(10));
                }
            });
            let (before, began) = (rss(), Instant::now());
            let settled = engine.catch_up("s", &rollout, &*reader()).unwrap();
            let took = began.elapsed();
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            let _ = settled;
            println!("SPEED {case} {n} {what}: {took:?}, others waited {:?}, a reader of it {:?}, rss {before} -> at most {} MB", others.lock().unwrap(), own.lock().unwrap(), most.load(std::sync::atomic::Ordering::Relaxed));
        });
        assert!(conv.flush_chats(LONG));
    };
    settle("joined", false);
    settle("whole", true);
    settle("whole again", true);
    for nth in 0..4 {
        settle("after that", false);
        println!("SPEED {case}+{broken} {n} may_lack {}", engine.may_lack("s"));
        let turn = 1_000_000 + nth;
        let mut file = std::fs::File::options().append(true).open(&rollout).unwrap();
        let mut rows = vec![starts(turn)];
        rows.extend(user(&format!("u{turn}")).0);
        rows.extend(text(&format!("m{turn}"), &format!("answer {turn} with some words"), false).0);
        rows.push(over(turn));
        if nth == 0 && broken == "torn" {
            writeln!(file).unwrap();
        }
        rows.iter().for_each(|row| writeln!(file, "{row}").unwrap());
        settle("a turn more that no engine heard", false);
    }
    let began = Instant::now();
    let due = engine.has_loose_ends("s");
    println!("SPEED {case} {n} has_loose_ends {due} {:?}", began.elapsed());
    let began = Instant::now();
    engine.is_unsettled("s");
    println!("SPEED {case} {n} is_unsettled {:?}", began.elapsed());
    let chat: Vec<_> = conv.whole_chat("s").unwrap().unwrap().items.iter().map(says).collect();
    let empty = ConversationStore::new();
    empty.save_chats_in(&dir.path().join("empty.db"), &state);
    let began = Instant::now();
    empty.import_chat("s", "codex", &rollout, reader, &History::default()).unwrap();
    println!("SPEED {case} {n} import into an empty store {:?}", began.elapsed());
    let wants: Vec<_> = empty.whole_chat("s").unwrap().unwrap().items.iter().map(says).collect();
    conv.close_chats(false, LONG);
    drop((engine, conv));
    let conv = ConversationStore::new();
    conv.save_chats_in(&dir.path().join("chats.db"), &state);
    for nth in 0..4 {
        let began = Instant::now();
        let is = conv.is_up_to("s", &rollout).unwrap();
        println!("SPEED {case}+{broken} {n} opened: is up to it {is} {:?}", began.elapsed());
        let began = Instant::now();
        conv.import_chat("s", "codex", &rollout, reader, &History::default()).unwrap();
        println!("SPEED {case}+{broken} {n} import {nth} of the chat {:?}", began.elapsed());
        if nth == 2 {
            let mut file = std::fs::File::options().append(true).open(&rollout).unwrap();
            [starts(5_000_000)].iter().chain(&user("u5").0).chain([&over(5_000_000)]).for_each(|row| writeln!(file, "{row}").unwrap());
        }
    }
    println!("SPEED {case}+{broken} {n} {} items, {}", chat.len(), if chat == wants { "right" } else { "WRONG" });
}

#[test]
fn settle_speed() {
    let Ok(cases) = std::env::var("WKS_SPEED_CASE") else { return };
    for case in cases.split(',') {
        let (case, n) = case.split_once(':').unwrap();
        whole(case, n.parse().unwrap());
    }
}

/// How long it takes to see that nothing is new, among so many rollouts.
#[test]
fn settle_scale() {
    let n = std::env::var("WKS_SCALE").ok().and_then(|n| n.parse::<usize>().ok());
    let Some(n) = n else { return };
    let home = tempfile::tempdir().unwrap();
    let _home = crate::providers::codex_rollout::HomeInUse::new(home.path());
    let of = |nth: usize| {
        let dir = home.path().join(format!("sessions/2026/{:02}/{:02}", nth % 360 / 30 + 1, nth % 30 + 1));
        std::fs::create_dir_all(&dir).unwrap();
        let id = format!("01999999-0000-7000-8000-{nth:012}");
        (dir.join(format!("rollout-2026-01-01T00-00-00-{id}.jsonl")), id)
    };
    for nth in 0..n {
        let (path, id) = of(nth);
        let mut rows = vec![json!({ "timestamp": "2026-12-31T10:00:00.000Z", "type": "session_meta", "payload": { "id": id } }), starts(1)];
        rows.extend(user("u1").0);
        rows.extend(text("m1", "an answer", false).0);
        rows.push(over(1));
        std::fs::write(path, rows.iter().map(|row| format!("{row}\n")).collect::<String>()).unwrap();
    }
    std::thread::sleep(Duration::from_secs(3));
    let state = Db::open(home.path().join("state.db")).unwrap();
    let conv = ConversationStore::new();
    conv.save_chats_in(&home.path().join("chats.db"), &state);
    let key = |nth: usize| format!("s{nth}");
    for (what, all) in [("import", 200), ("is up to it", 200), ("is up to it", 200)] {
        let began = Instant::now();
        for nth in 0..all {
            let path = of(nth * (n / 200).max(1) % n).0;
            match what {
                "import" => drop(conv.import_chat(&key(nth), "codex", &path, reader, &History::default()).unwrap()),
                _ => assert!(conv.is_up_to(&key(nth), &path).unwrap()),
            }
        }
        println!("SPEED of {n} rollouts, {what}: {:?} each", began.elapsed() / all as u32);
    }
}

/// A file of the thread comes and goes while the chat is read, and then is there.
#[test]
fn settle_race() {
    let n = std::env::var("WKS_RACE").ok().and_then(|n| n.parse::<usize>().ok());
    let Some(n) = n else { return };
    let home = tempfile::tempdir().unwrap();
    let _home = crate::providers::codex_rollout::HomeInUse::new(home.path());
    let dir = home.path().join("sessions/2026/01/01");
    std::fs::create_dir_all(&dir).unwrap();
    let state = Db::open(home.path().join("state.db")).unwrap();
    let conv = ConversationStore::new();
    conv.save_chats_in(&home.path().join("chats.db"), &state);
    let turn = |nth: usize| {
        let mut rows = vec![starts(nth)];
        rows.extend(user(&format!("u{nth}")).0);
        rows.extend(text(&format!("m{nth}"), &format!("answer {nth}"), false).0);
        rows.push(over(nth));
        rows
    };
    let lines = |rows: Vec<Value>| rows.iter().map(|row| format!("{row}\n")).collect::<String>();
    let meta = |id: &str, base: Value| json!({ "timestamp": "2026-12-31T10:00:00.000Z", "type": "session_meta", "payload": { "id": id, "history_base": base } });
    let (mut stuck, mut moment, mut shown) = (0, 0, Vec::new());
    for nth in 0..n {
        let id = format!("01999999-0000-7000-8000-{nth:012}");
        let other = format!("01999999-1111-7000-8000-{nth:012}");
        let first = lines([vec![meta(&id, Value::Null)], turn(1), turn(2)].concat());
        let base = json!({ "thread_id": id, "end_byte_offset": first.len() });
        let second = lines([vec![meta(&id, base)], turn(4)].concat());
        let one = dir.join(format!("rollout-2026-01-01T00-00-00-{id}.jsonl"));
        let two = dir.join(format!("rollout-2026-01-01T00-00-01-{id}_{other}.jsonl"));
        std::fs::write(&one, &first).unwrap();
        std::fs::write(&two, &second).unwrap();
        let away = one.with_extension("away");
        std::fs::rename(&one, &away).unwrap();
        // The last tenth: it comes only once the chat was read.
        let late = nth >= n - n / 10;
        let wait = Duration::from_micros(if late { 300_000 } else { (nth % 100 * 20) as u64 });
        let key = format!("s{nth}");
        std::thread::scope(|scope| {
            let (one, away) = (&one, &away);
            scope.spawn(move || {
                std::thread::sleep(wait);
                std::fs::rename(away, one).unwrap();
            });
            conv.import_chat(&key, "codex", &two, reader, &History::default()).unwrap();
        });
        let of = || conv.whole_chat(&key).unwrap().unwrap().items.iter().filter(|item| matches!(item, ConversationItem::UserMessage { .. })).count();
        moment += usize::from(of() < 3);
        for _ in 0..3 {
            let _ = conv.is_up_to(&key, &two).unwrap();
            conv.import_chat(&key, "codex", &two, reader, &History::default()).unwrap();
        }
        if of() != 3 {
            stuck += 1;
            shown.push((nth, of()));
        }
        std::fs::remove_file(&one).unwrap();
        std::fs::remove_file(&two).unwrap();
    }
    println!("RACE {n} chats, {moment} read without the file, {stuck} of them never right after it was there: {shown:?}");
}
