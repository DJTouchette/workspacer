//! How long it takes to settle turns, and whether the chat is whole then.
//! WKS_SPEED=<calls> and WKS_SPEED_CASE=<name> pick one.
use std::io::Write;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::session::conversation::{turn_end, CodexFile, ConversationItem, Decision, FileReader, History, Outcome, Step, Subject};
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

/// A chat of `before` turns of ten calls, and a last turn of `n` calls of which it heard the first half;
/// `first`: the rollout has one it was not told of at the turn's start.
fn a_case(case: &str, n: usize) {
    let dir = tempfile::tempdir().unwrap();
    let state = Db::open(dir.path().join("state.db")).unwrap();
    let rollout = dir.path().join("rollout.jsonl");
    let mut file = std::io::BufWriter::new(std::fs::File::create(&rollout).unwrap());
    let mut put = |rows: &[Value]| rows.iter().for_each(|row| writeln!(file, "{row}").unwrap());
    put(&[json!({ "type": "session_meta", "payload": { "id": "th" } })]);
    let conv = ConversationStore::new();
    conv.save_chats_in(&dir.path().join("chats.db"), &state);
    conv.open_chat("s", "codex", Some("/w"), None);
    let engine = conv.from_source("s", "one");
    engine.caught_up();
    let before = if case == "before" { 1200 } else { usize::from(case != "first") };
    let mut decisions = Vec::new();
    for turn in 0..before {
        put(&[starts(turn)]);
        engine.begin(Step::Said);
        let (rows, item) = user(&format!("u{turn}"));
        put(&rows);
        engine.push("s", vec![item]);
        for nth in 0..10 {
            let (rows, items) = call(&format!("c{turn}x{nth}"), &format!("echo {turn} {nth}"), "done");
            put(&rows);
            engine.push("s", items);
        }
        put(&[over(turn)]);
        engine.heard(&turn_end(&format!("t{turn}")));
        engine.end();
        if turn % 50 == 0 {
            assert!(conv.flush_chats(LONG));
        }
    }
    let turn = before;
    put(&[starts(turn)]);
    let (rows, item) = user("last");
    put(&rows);
    engine.push("s", vec![item]);
    if case != "same_file" {
        put(&unheard("unheard"));
    }
    let big = "x y ".repeat(1 << 18);
    for nth in 0..n {
        let heard = nth < n / 2;
        let id = if case == "same" { "call_0".to_owned() } else { format!("n{nth}") };
        let (rows, items) = match case {
            "old" => {
                let (rows, item) = text(&format!("m{nth}"), &format!("so it is {nth} and so on and on"), true);
                // A call between two, or they are one.
                let (more, mut items) = call(&id, &format!("echo {nth}"), "done");
                items.insert(0, item);
                (rows.into_iter().chain(more).collect(), items)
            }
            "old_big" => {
                let (rows, item) = text(&format!("m{nth}"), &format!("{nth} {big}"), true);
                let (more, mut items) = call(&id, &format!("echo {nth}"), "done");
                items.insert(0, item);
                (rows.into_iter().chain(more).collect(), items)
            }
            "big" => {
                let (rows, item) = text(&format!("m{nth}"), &format!("{nth} {big}"), false);
                let (more, mut items) = call(&id, &format!("echo {nth}"), "done");
                items.insert(0, item);
                (rows.into_iter().chain(more).collect(), items)
            }
            "idless" => {
                let row = json!({ "timestamp": "2026-12-31T10:00:00.000Z", "type": "compacted", "payload": { "message": "a summary" } });
                (vec![row], vec![ConversationItem::Compaction { trigger: None, pre_tokens: None, post_tokens: None, timestamp: None }])
            }
            _ => call(&id, &format!("echo {nth}"), "done"),
        };
        put(&rows);
        if heard {
            engine.push("s", items);
            if case == "decisions" && nth % 2 == 0 {
                let decision = Decision { subject: Subject::Approval, outcome: Outcome::Allowed, request_id: Some(format!("r{nth}")), tool_use_id: Some(id), tool: None, summary: None, rule: None, note: None, questions: Vec::new(), timestamp: Some("2026-12-31T10:00:00Z".into()) };
                decisions.push(decision.clone());
                conv.record_decision("s", decision);
            }
            if nth % 1000 == 999 {
                assert!(conv.flush_chats(LONG));
            }
        }
    }
    if case == "pieces" {
        let whole: String = (0..n).map(|nth| format!("word{nth} ")).collect();
        put(&text("pieces", &whole, false).0);
        for nth in 0..n {
            engine.push("s", vec![text("pieces", &format!("word{nth} "), false).1]);
            if nth % 2 == 0 {
                engine.push("s", vec![ConversationItem::AssistantNotice { text: "a notice".into(), notice: true, timestamp: None }]);
            }
        }
    }
    put(&[over(turn)]);
    drop(put);
    file.flush().unwrap();
    assert!(conv.flush_chats(LONG));
    conv.close_chats_as_killed();
    drop((engine, conv));

    let conv = ConversationStore::new();
    conv.save_chats_in(&dir.path().join("chats.db"), &state);
    conv.set_decisions("s", decisions);
    let chat = conv.load_chat("s");
    conv.open_chat("s", "codex", Some("/w"), chat);
    let engine = conv.from_source("s", "one");
    engine.caught_up();
    // Somebody else's chats, and how long they wait at most.
    let stop = std::sync::atomic::AtomicBool::new(false);
    let waited = std::sync::Mutex::new(Duration::ZERO);
    let (took, before_rss) = std::thread::scope(|scope| {
        for k in 0..2 {
            let (conv, stop, waited) = (&conv, &stop, &waited);
            scope.spawn(move || {
                let mut nth = 0;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let others = format!("other-{k}-{}", nth % 64);
                    nth += 1;
                    let began = Instant::now();
                    conv.push(&others, vec![ConversationItem::AssistantNotice { text: "x".into(), notice: true, timestamp: None }]);
                    let took = began.elapsed();
                    let mut waited = waited.lock().unwrap();
                    *waited = (*waited).max(took);
                    drop(waited);
                    std::thread::sleep(Duration::from_micros(300));
                }
            });
        }
        if case == "busy" {
            let (conv, stop) = (&conv, &stop);
            scope.spawn(move || {
                let mut nth = 0;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    nth += 1;
                    conv.push("s", vec![ConversationItem::AssistantNotice { text: format!("busy {nth}"), notice: true, timestamp: None }]);
                    std::thread::sleep(Duration::from_micros(500));
                }
                println!("pushed {nth}");
            });
        }
        let before_rss = rss();
        let began = Instant::now();
        engine.catch_up("s", &rollout, reader()).unwrap();
        let took = began.elapsed();
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        (took, before_rss)
    });
    let after = rss();
    let began = Instant::now();
    engine.catch_up("s", &rollout, reader()).unwrap();
    let again = began.elapsed();
    assert!(conv.flush_chats(LONG));
    let notes = |items: &[ConversationItem]| items.iter().filter(|i| !matches!(i, ConversationItem::AssistantNotice { .. } | ConversationItem::Decision(_))).map(says).collect::<Vec<_>>();
    let chat = conv.whole_chat("s").unwrap().unwrap();
    let busy: Vec<_> = chat.items.iter().filter_map(|i| match i { ConversationItem::AssistantNotice { text, .. } => text.strip_prefix("busy ")?.parse::<usize>().ok(), _ => None }).collect();
    if case == "busy" {
        println!("has {} of them, in order {}", busy.len(), busy.windows(2).all(|w| w[0] + 1 == w[1]));
    }
    let decided = chat.items.iter().filter(|i| matches!(i, ConversationItem::Decision(_))).count();
    let has = notes(&chat.items);
    let empty = ConversationStore::new();
    empty.save_chats_in(&dir.path().join("empty.db"), &state);
    let began = Instant::now();
    empty.import_chat("s", "codex", &rollout, reader, &History::default()).unwrap();
    let import = began.elapsed();
    let wants = notes(&empty.whole_chat("s").unwrap().unwrap().items);
    let part = has.iter().zip(&wants).position(|(a, b)| a != b).unwrap_or(has.len().min(wants.len()));
    let verdict = if has == wants { "right".to_owned() } else { format!("WRONG from {part}: has {:?} wants {:?}", has.get(part), wants.get(part)) };
    println!("SPEED {case} n={n}: settle {took:?}, again {again:?}, import anew {import:?}, others waited {:?}, rss {before_rss}->{after} MB, items {} of {}, decisions {decided}, truncated {}: {verdict}",
        waited.lock().unwrap(), has.len(), wants.len(), chat.truncated);
}

#[test]
fn settle_speed() {
    let Ok(cases) = std::env::var("WKS_SPEED_CASE") else { return };
    for case in cases.split(',') {
        let (case, n) = case.split_once(':').unwrap();
        a_case(case, n.parse().unwrap());
    }
}

/// Several sessions at once, each in a store they share.
#[test]
fn settle_speed_together() {
    let Ok(n) = std::env::var("WKS_SPEED_TOGETHER") else { return };
    let n: usize = n.parse().unwrap();
    let began = Instant::now();
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| a_case("early", n));
        }
    });
    println!("SPEED four at once n={n}: {:?}", began.elapsed());
}

/// A chat that cannot be saved, longer than is held, whose engine joins a running turn and hears its end.
#[test]
fn settle_unsaved() {
    let Ok(turns) = std::env::var("WKS_UNSAVED") else { return };
    let turns: usize = turns.parse().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let rollout = dir.path().join("rollout.jsonl");
    let mut rows = vec![json!({ "type": "session_meta", "payload": { "id": "th" } })];
    for turn in 0..turns {
        rows.push(starts(turn));
        rows.extend(user(&format!("u{turn}")).0);
        for nth in 0..10 {
            rows.extend(call(&format!("c{turn}x{nth}"), &format!("echo {turn} {nth}"), "done").0);
        }
        rows.push(over(turn));
    }
    rows.push(starts(turns));
    rows.extend(user("last").0);
    let write = |rows: &[Value]| std::fs::write(&rollout, rows.iter().map(|row| format!("{row}\n")).collect::<String>()).unwrap();
    write(&rows);
    let conv = ConversationStore::new();
    let engine = conv.from_source("s", "one");
    engine.caught_up();
    engine.catch_up("s", &rollout, reader()).unwrap();
    let show = |when: &str| {
        let (seq, items) = conv.snapshot("s").unwrap();
        let users: Vec<_> = items.iter().filter_map(|i| match i { ConversationItem::UserMessage { text, .. } => Some(text.clone()), _ => None }).collect();
        println!("UNSAVED {when}: seq {seq}, {} items, first {:?}, last {:?}, `last` at {:?} of {}", items.len(), users.first(), users.last(), users.iter().position(|u| u == "last"), users.len());
    };
    show("joined");
    rows.extend(call("z", "echo z", "done").0);
    rows.extend(text("m", "the answer", false).0);
    rows.push(over(turns));
    write(&rows);
    engine.catch_up("s", &rollout, reader()).unwrap();
    show("turn over");
}
