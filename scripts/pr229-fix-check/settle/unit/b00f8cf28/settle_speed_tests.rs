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
    let dir = tempfile::tempdir().unwrap();
    let state = Db::open(dir.path().join("state.db")).unwrap();
    let rollout = dir.path().join("rollout.jsonl");
    let mut file = std::io::BufWriter::new(std::fs::File::create(&rollout).unwrap());
    let mut put = |rows: &[Value]| rows.iter().for_each(|row| writeln!(file, "{row}").unwrap());
    put(&[json!({ "timestamp": "2026-12-31T10:00:00.000Z", "type": "session_meta", "payload": { "id": "th" } })]);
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
    println!("SPEED {case} {n} {} items, {}", chat.len(), if chat == wants { "right" } else { "WRONG" });
}

#[test]
fn settle_speed() {
    let Ok(cases) = std::env::var("WKS_SPEED_CASE") else { return };
    for case in cases.split(',') {
        let (case, n) = case.split_once(':').unwrap();
        whole(case, n.parse().unwrap());
    }
}
