use std::path::PathBuf;

use serde_json::{json, Value};

use super::super::saving::tests::{engine, file, open, refuse_writes, tool};
use super::super::tests::Scratch;
use super::super::{child_chat, ApiErrorMarking, ClaudeFile, ErrorScope, Outcome, Step, Subject};
use super::*;

/// A transcript as the CLI (2.1.358) writes it, row by row.
pub(in crate::session::conversation) struct Transcript {
    _dir: Scratch,
    pub(in crate::session::conversation) path: PathBuf,
    /// What the next row follows.
    pub(in crate::session::conversation) tip: Option<String>,
    /// How many it has, which also says when the next one was written.
    pub(in crate::session::conversation) rows: usize,
}

impl Transcript {
    pub(in crate::session::conversation) fn new() -> Self {
        let dir = Scratch::new();
        let project = dir.0.join(".claude/projects/-work");
        std::fs::create_dir_all(&project).unwrap();
        let path = project.join("one.jsonl");
        std::fs::write(&path, "").unwrap();
        Self {
            _dir: dir,
            path,
            tip: None,
            rows: 0,
        }
    }

    /// Another file of the same folder, which begins with this one's rows.
    pub(in crate::session::conversation) fn copied(&self, name: &str) -> Self {
        let path = self.path.with_file_name(name);
        // Each row names the conversation it is in.
        let rows = std::fs::read_to_string(&self.path).unwrap();
        let named = format!("{{\"sessionId\":\"{name}\",");
        let rows = rows.lines().map(|row| row.replacen('{', &named, 1) + "\n");
        std::fs::write(&path, rows.collect::<String>()).unwrap();
        Self {
            _dir: Scratch::new(),
            path,
            tip: self.tip.clone(),
            rows: self.rows,
        }
    }

    fn time(&self) -> String {
        let (minutes, seconds) = (self.rows / 60, self.rows % 60);
        format!(
            "2026-01-{:02}T{:02}:{:02}:{seconds:02}.000Z",
            1 + minutes / 1440,
            minutes / 60 % 24,
            minutes % 60
        )
    }

    fn row(&mut self, uuid: &str, mut row: Value) {
        row["uuid"] = json!(uuid);
        row["parentUuid"] = json!(self.tip);
        row["isSidechain"] = json!(false);
        row["timestamp"] = json!(self.time());
        self.write(&format!("{row}\n"));
        self.tip = Some(uuid.to_owned());
        self.rows += 1;
    }

    pub(in crate::session::conversation) fn write(&self, text: &str) {
        use std::io::Write;
        let file = std::fs::File::options().append(true).open(&self.path);
        file.unwrap().write_all(text.as_bytes()).unwrap();
    }

    pub(in crate::session::conversation) fn says(&mut self, uuid: &str, text: &str) {
        self.row(
            uuid,
            json!({"type": "user", "message": {"role": "user", "content": text}}),
        );
    }

    pub(in crate::session::conversation) fn replies(&mut self, uuid: &str, text: &str) {
        self.block(uuid, json!({"type": "text", "text": text}));
        self.row(
            &format!("d-{uuid}"),
            json!({"type": "system", "subtype": "turn_duration", "durationMs": 9}),
        );
    }

    fn block(&mut self, uuid: &str, block: Value) {
        self.row(
            uuid,
            json!({"type": "assistant", "message":
                {"id": format!("msg_{uuid}"), "role": "assistant", "content": [block]}}),
        );
    }

    /// The API refused: what Claude writes then instead of a reply.
    pub(in crate::session::conversation) fn fails(&mut self, uuid: &str, why: &str) {
        self.row(
            uuid,
            json!({"type": "assistant", "isApiErrorMessage": true, "message":
                {"id": format!("msg_{uuid}"), "role": "assistant", "model": "<synthetic>",
                 "content": [{"type": "text", "text": why}]}}),
        );
    }

    pub(in crate::session::conversation) fn calls(&mut self, id: &str) {
        let block = json!({"type": "tool_use", "id": id, "name": "Bash", "input": {"command": id}});
        self.block(&format!("c-{id}"), block);
    }

    pub(in crate::session::conversation) fn answers(&mut self, id: &str) {
        self.row(
            &format!("r-{id}"),
            json!({"type": "user", "message": {"role": "user", "content": [
                {"tool_use_id": id, "type": "tool_result", "content": format!("out of {id}")}]}}),
        );
    }

    /// A message that the CLI took into a running turn.
    pub(in crate::session::conversation) fn queued(&mut self, sent_as: &str, text: &str) {
        self.row(
            &format!("q-{sent_as}"),
            json!({"type": "attachment", "attachment": {"type": "queued_command",
                "commandMode": "prompt", "prompt": text, "source_uuid": sent_as}}),
        );
    }

    pub(in crate::session::conversation) fn compacts(&mut self) {
        let after = self.tip.take();
        self.row(
            "boundary",
            json!({"type": "system", "subtype": "compact_boundary", "content": "Conversation compacted",
                "logicalParentUuid": after,
                "compactMetadata": {"trigger": "manual", "preTokens": 9000}}),
        );
        self.row(
            "summary",
            json!({"type": "user", "isCompactSummary": true, "isVisibleInTranscriptOnly": true,
                "message": {"role": "user", "content": "This session is being continued from"}}),
        );
    }

    /// Two turns, one with a tool.
    pub(in crate::session::conversation) fn conversation() -> Self {
        let mut it = Self::new();
        it.says("u1", "one");
        it.replies("a1", "first");
        it.says("u2", "two");
        it.calls("t1");
        it.answers("t1");
        it.replies("a2", "second");
        it
    }

    pub(in crate::session::conversation) fn import(
        &self,
        conv: &ConversationStore,
        key: &str,
    ) -> Imported {
        self.import_with(conv, key, &History::default()).unwrap()
    }

    fn import_with(
        &self,
        conv: &ConversationStore,
        key: &str,
        history: &History,
    ) -> Result<Imported> {
        let child = key.contains('\0');
        let reader =
            || Box::new(ClaudeFile::new(child, ApiErrorMarking::Tailer)) as Box<dyn FileReader>;
        conv.import_chat(key, "claude", &self.path, reader, history)
    }
}

pub(in crate::session::conversation) fn said(conv: &ConversationStore, key: &str) -> Vec<String> {
    let Some(chat) = conv.whole_chat(key).unwrap() else {
        return Vec::new();
    };
    chat.items
        .iter()
        .map(|item| match item {
            ConversationItem::UserMessage { text, .. } => format!("> {text}"),
            ConversationItem::AssistantText { text, .. } => text.clone(),
            ConversationItem::ToolUse { id, .. } => format!("call {id}"),
            ConversationItem::ToolResult { content, .. } => content.clone(),
            ConversationItem::Compaction { .. } => "compacted".into(),
            other => format!("{other:?}"),
        })
        .collect()
}

const CONVERSATION: [&str; 6] = ["> one", "first", "> two", "call t1", "out of t1", "second"];

fn chat() -> ConversationStore {
    engine(&file())
}

#[test]
fn a_chat_from_before_chats_were_saved_is_read_from_its_transcript_whole_and_in_order() {
    let mut transcript = Transcript::new();
    // More than a live log holds.
    let count = crate::session::conversation::MAX_CONVERSATION_ITEMS;
    for n in 0..count {
        transcript.says(&format!("u{n}"), &format!("ask {n}"));
        transcript.replies(&format!("a{n}"), &format!("answer {n}"));
    }
    let path = file();
    let conv = engine(&path);
    assert_eq!(transcript.import(&conv, "s"), Imported::Whole);
    assert!(!conv.has_conversation("s"), "nothing of it stays in memory");
    // As the next engine finds it.
    drop(conv);
    let conv = engine(&path);
    let all = said(&conv, "s");
    assert_eq!(all.len(), 2 * count);
    for (n, turn) in all.chunks(2).enumerate() {
        assert_eq!(turn, [format!("> ask {n}"), format!("answer {n}")]);
    }
    let last = conv.whole_chat("s").unwrap().unwrap().items.pop().unwrap();
    let said_at = serde_json::to_value(&last).unwrap()["timestamp"].clone();
    assert!(said_at
        .as_str()
        .is_some_and(|at| at.starts_with("2026-01-")));
}

/// A terminal's chat may be read before anybody follows its file.
#[test]
fn what_the_hub_said_before_the_import_is_in_the_chat() {
    let conv = chat();
    let board = json!({"kind": "board", "id": "b1", "title": "Plan", "revision": 1,
        "action": "created", "by": {"who": "agent"}, "via": "hub",
        "link": {"open": "board", "target": "b1"}});
    conv.put_beside("s", vec![serde_json::from_value(board).unwrap()]);
    let mut file = Transcript::new();
    file.says("u1", "go");
    for _ in 0..2 {
        assert_eq!(file.import(&conv, "s"), Imported::Whole);
        let items = conv.whole_chat("s").unwrap().unwrap().items;
        let kinds = items.iter().map(|item| {
            let item = serde_json::to_value(item).unwrap();
            item["kind"].as_str().unwrap().to_owned()
        });
        assert_eq!(kinds.collect::<Vec<_>>(), ["user_message", "board"]);
    }
}

#[test]
fn what_was_said_outside_is_added_once() {
    let conv = chat();
    let mut transcript = Transcript::conversation();
    for _ in 0..3 {
        transcript.import(&conv, "s");
        assert_eq!(said(&conv, "s"), CONVERSATION);
    }
    transcript.says("u3", "three, outside");
    transcript.replies("a3", "third");
    for _ in 0..3 {
        transcript.import(&conv, "s");
        assert_eq!(said(&conv, "s")[..6], CONVERSATION);
        assert_eq!(said(&conv, "s")[6..], ["> three, outside", "third"]);
    }
}

#[test]
fn an_import_stopped_anywhere_goes_on_from_there() {
    let mut transcript = Transcript::conversation();
    transcript.says("u3", "three");
    transcript.calls("t2");
    transcript.answers("t2");
    transcript.compacts();
    transcript.says("u4", "four");
    transcript.replies("a4", "fourth");
    let whole = chat();
    transcript.import(&whole, "s");
    let whole = said(&whole, "s");
    let bytes = std::fs::read(&transcript.path).unwrap();
    for cut in (0..bytes.len()).step_by(97) {
        let conv = chat();
        std::fs::write(&transcript.path, &bytes[..cut]).unwrap();
        transcript.import(&conv, "s");
        std::fs::write(&transcript.path, &bytes).unwrap();
        transcript.import(&conv, "s");
        assert_eq!(said(&conv, "s"), whole, "cut at {cut}");
    }
}

/// What a stream session hears of the conversation of [`Transcript::conversation`].
fn hears_conversation(conv: &ConversationStore) {
    let life = conv.from_source("s", "life");
    let frame = |uuid: &str, items: Vec<ConversationItem>| {
        life.begin(Step::Said);
        life.heard(uuid);
        life.push("s", items);
        life.end();
    };
    let said = |uuid: &str, text: &str| ConversationItem::UserMessage {
        text: text.into(),
        uuid: Some(uuid.into()),
        receipt_uuid: None,
        message_id: None,
        timestamp: None,
    };
    let replied = |uuid: &str, text: &str| ConversationItem::AssistantText {
        text: text.into(),
        message_id: Some(format!("msg_{uuid}")),
        timestamp: None,
        error: None,
    };
    frame("u1", vec![said("u1", "one")]);
    frame("a1", vec![replied("a1", "first")]);
    frame("u2", vec![said("u2", "two")]);
    frame("c-t1", vec![tool("t1")]);
    let out = ConversationItem::ToolResult {
        tool_use_id: "t1".into(),
        content: "out of t1".into(),
        is_error: false,
        timestamp: None,
    };
    frame("r-t1", vec![out]);
    frame("a2", vec![replied("a2", "second")]);
}

#[test]
fn a_chat_heard_live_is_not_read_again() {
    let conv = chat();
    open(&conv, "s");
    hears_conversation(&conv);
    let mut transcript = Transcript::conversation();
    assert_eq!(
        transcript.import(&conv, "s"),
        Imported::Not,
        "whoever drives it adds to it"
    );
    conv.end_saved("s");
    transcript.import(&conv, "s");
    assert_eq!(said(&conv, "s"), CONVERSATION);
    // And goes on outside, in the same file or in a copy of it.
    transcript.says("u3", "three");
    let mut other = transcript.copied("other.jsonl");
    transcript.import(&conv, "s");
    other.replies("a3", "third");
    other.import(&conv, "s");
    assert_eq!(said(&conv, "s")[6..], ["> three", "third"]);
}

#[test]
fn a_reply_cut_short_by_the_engine_is_completed_from_the_transcript() {
    // In a word, after one, and between two paragraphs.
    for heard in ["fir", "first, ", "first,", "first, and\n", "first, and\n\n"] {
        let conv = chat();
        open(&conv, "s");
        let life = conv.from_source("s", "life");
        life.begin(Step::Said);
        life.push(
            "s",
            vec![ConversationItem::AssistantText {
                text: heard.into(),
                message_id: Some("msg_a1".into()),
                timestamp: None,
                error: None,
            }],
        );
        life.end();
        conv.end_saved("s");
        let mut transcript = Transcript::new();
        transcript.replies("a1", "first, and\n\nthe rest");
        transcript.import(&conv, "s");
        assert_eq!(said(&conv, "s"), ["first, and\n\nthe rest"], "{heard:?}");
    }
}

#[test]
fn a_call_that_was_missed_beside_one_that_was_heard_gets_its_answer() {
    let conv = chat();
    open(&conv, "s");
    let life = conv.from_source("s", "life");
    life.begin(Step::Said);
    life.push("s", vec![tool("t2")]);
    life.end();
    conv.end_saved("s");
    let mut transcript = Transcript::new();
    for id in ["t1", "t2"] {
        transcript.calls(id);
    }
    for id in ["t1", "t2"] {
        transcript.answers(id);
    }
    transcript.import(&conv, "s");
    let mut has = said(&conv, "s");
    has.sort();
    assert_eq!(has, ["call t1", "call t2", "out of t1", "out of t2"]);
}

/// A driver is told of it apart from the record, and both can end in between.
#[test]
fn an_error_that_ended_a_turn_is_in_the_chat_once_whether_it_was_heard_or_not() {
    let why = "API Error: 400 no";
    let mut transcript = Transcript::new();
    let mut whole = Vec::new();
    for turn in 0..3 {
        transcript.says(&format!("u{turn}"), "go on");
        transcript.fails(&format!("a{turn}"), why);
        whole.extend(["> go on".to_owned(), format!("⚠️ Error: {why}\n")]);
    }
    // `old`: by an engine that did not write `error` yet.
    for (heard, told, old) in [
        (false, "", true),
        (true, "", false),
        (true, "⚠️ Error: API Error: 400 no\n", true),
        (true, "⚠️ Error: API Error: 400 no\n", false),
        (
            true,
            "⚠️ Error: API Error: 400 {\"message\": \"no\"}\n",
            false,
        ),
    ] {
        let conv = chat();
        open(&conv, "s");
        let life = conv.from_source("s", "life");
        for turn in 0..3 {
            life.begin(Step::Said);
            life.heard(&format!("u{turn}"));
            let sent = ConversationItem::UserMessage {
                text: "go on".into(),
                uuid: Some(format!("u{turn}")),
                receipt_uuid: None,
                message_id: None,
                timestamp: None,
            };
            life.push("s", vec![sent]);
            let text = match turn {
                2 => told,
                _ => "⚠️ Error: API Error: 400 no\n",
            };
            if heard {
                life.heard(&format!("a{turn}"));
            }
            if !text.is_empty() {
                let message = text.strip_prefix("⚠️ Error: ").unwrap().trim_end();
                let id = format!("live {turn}");
                let mut item = ConversationItem::agent_error(id, ErrorScope::Turn, message, None);
                if let (true, ConversationItem::AssistantText { error, .. }) = (old, &mut item) {
                    *error = None;
                }
                life.push("s", vec![item]);
            }
            life.end();
        }
        conv.end_saved("s");
        transcript.import(&conv, "s");
        let chat = said(&conv, "s");
        assert_eq!(chat.len(), 6, "{heard} {told}: {chat:?}");
        assert_eq!(chat[..5], whole[..5]);
        assert!(told.is_empty() || chat[5] == told);
        transcript.import(&conv, "s");
        assert_eq!(said(&conv, "s"), chat);
    }
}

/// They were one item before they had `error`.
#[test]
fn two_errors_that_an_older_engine_made_one_of_are_not_added_again() {
    let (first, second) = ("You've hit your limit", "Please run /login");
    let mut transcript = Transcript::new();
    transcript.says("u0", "go on");
    transcript.fails("a0", first);
    transcript.fails("a1", second);
    let conv = chat();
    open(&conv, "s");
    let life = conv.from_source("s", "life");
    life.begin(Step::Said);
    life.heard("u0");
    let sent = ConversationItem::UserMessage {
        text: "go on".into(),
        uuid: Some("u0".into()),
        receipt_uuid: None,
        message_id: None,
        timestamp: None,
    };
    let text = format!("⚠️ Error: {first}\n⚠️ Error: {second}\n");
    let errors = ConversationItem::AssistantText {
        text: text.clone(),
        message_id: None,
        timestamp: None,
        error: None,
    };
    life.push("s", vec![sent, errors]);
    life.end();
    conv.end_saved("s");
    transcript.import(&conv, "s");
    assert_eq!(said(&conv, "s"), ["> go on".to_owned(), text]);
}

/// Two background agents came back, and each time the API refused.
#[test]
fn a_second_error_in_a_turn_is_in_the_chat_wherever_the_engine_stopped() {
    let why = "API Error: 400 no";
    for rewound in [false, true] {
        for reads in 0..8 {
            let conv = chat();
            let mut transcript = Transcript::new();
            transcript.says("u0", "first");
            if rewound {
                let there = transcript.tip.clone();
                transcript.says("u1", "no");
                transcript.tip = there;
            }
            transcript.says("u2", "go on");
            for nth in 0..3 {
                transcript.fails(&format!("a{nth}"), why);
                if reads & 1 << nth != 0 {
                    transcript.import(&conv, "s");
                }
            }
            transcript.import(&conv, "s");
            let error = format!("⚠️ Error: {why}\n");
            let whole = ["> first> go on", &error, &error, &error].concat();
            assert_eq!(said(&conv, "s").concat(), whole, "{rewound} {reads}");
            transcript.copied("branch.jsonl").import(&conv, "s");
            assert_eq!(said(&conv, "s").concat(), whole, "{rewound} {reads}");
        }
    }
}

/// The results of calls that run side by side come as each is done.
#[test]
fn a_result_stands_where_it_came_whoever_reads_the_file_and_when() {
    for reads in 0..32 {
        let conv = chat();
        let mut transcript = Transcript::new();
        transcript.says("u", "both of you");
        let steps: [&dyn Fn(&mut Transcript); 5] = [
            &|it| it.calls("t1"),
            &|it| it.replies("a", "between"),
            &|it| it.calls("t2"),
            &|it| it.answers("t2"),
            &|it| it.answers("t1"),
        ];
        for (nth, step) in steps.iter().enumerate() {
            step(&mut transcript);
            if reads & 1 << nth != 0 {
                transcript.import(&conv, "s");
            }
        }
        transcript.says("end", "on");
        transcript.import(&conv, "s");
        let whole = ["> both of you", "call t1", "between", "call t2"];
        let whole = [&whole[..], &["out of t2", "out of t1", "> on"]].concat();
        assert_eq!(said(&conv, "s"), whole, "{reads}");
    }
}

/// The CLI writes the results of calls that were cut off as it is resumed, and
/// tells its driver of none.
#[test]
fn a_result_learned_late_goes_behind_its_call() {
    // Answered before it was cut off, and how much was said since. A log does
    // not hold the calls any more where that is a lot.
    for (answered, turns) in [(&["t2"][..], 1), (&[], 3), (&["t1"], 300), (&[], 0)] {
        let conv = chat();
        open(&conv, "s");
        let life = conv.from_source("s", "life");
        let mut transcript = Transcript::new();
        let hears = |rows: Vec<(String, ConversationItem)>| {
            for (uuid, item) in rows {
                life.begin(Step::Said);
                life.heard(&uuid);
                life.push("s", vec![item]);
                life.end();
            }
        };
        let said = |uuid: &str, text: &str| ConversationItem::UserMessage {
            text: text.into(),
            uuid: Some(uuid.into()),
            receipt_uuid: None,
            message_id: None,
            timestamp: None,
        };
        let replied = |uuid: &str, text: &str| ConversationItem::AssistantText {
            text: text.into(),
            message_id: Some(format!("msg_{uuid}")),
            timestamp: None,
            error: None,
        };
        let out = |id: &str| ConversationItem::ToolResult {
            tool_use_id: id.into(),
            content: format!("out of {id}"),
            is_error: false,
            timestamp: None,
        };
        transcript.says("u", "both of you");
        hears(vec![("u".into(), said("u", "both of you"))]);
        for id in ["t1", "t2"] {
            transcript.calls(id);
            hears(vec![(format!("c-{id}"), tool(id))]);
        }
        for id in answered {
            transcript.answers(id);
            hears(vec![(format!("r-{id}"), out(id))]);
        }
        for id in ["t1", "t2"].iter().filter(|id| !answered.contains(id)) {
            transcript.answers(id);
        }
        for n in 0..turns {
            let (u, a) = (format!("u{n}"), format!("a{n}"));
            transcript.says(&u, "on");
            transcript.replies(&a, &a);
            hears(vec![
                (u.clone(), said(&u, "on")),
                (a.clone(), replied(&a, &a)),
            ]);
        }
        conv.end_saved("s");
        transcript.import(&conv, "s");
        let whole = chat();
        transcript.import(&whole, "s");
        let whole = super::tests::said(&whole, "s");
        assert_eq!(whole.len(), 5 + 2 * turns);
        assert_eq!(
            super::tests::said(&conv, "s"),
            whole,
            "{answered:?} {turns}"
        );
        transcript.says("end", "three");
        transcript.import(&conv, "s");
        assert_eq!(super::tests::said(&conv, "s").len(), whole.len() + 1);
    }
}

#[test]
fn what_a_rewind_outside_took_back_goes_from_the_chat() {
    let conv = chat();
    let mut transcript = Transcript::new();
    transcript.says("u1", "one");
    transcript.replies("a1", "first");
    let there = transcript.tip.clone();
    transcript.says("u2", "two");
    transcript.replies("a2", "second");
    transcript.import(&conv, "s");
    assert_eq!(said(&conv, "s"), ["> one", "first", "> two", "second"]);
    transcript.tip = there;
    transcript.says("u3", "two, better");
    transcript.replies("a3", "second, better");
    let rewound = ["> one", "first", "> two, better", "second, better"];
    transcript.import(&conv, "s");
    assert_eq!(said(&conv, "s"), rewound);
    // One that finds it all done.
    let conv = chat();
    transcript.import(&conv, "s");
    assert_eq!(said(&conv, "s"), rewound);
}

#[test]
fn a_compaction_leaves_what_came_before_it() {
    let conv = chat();
    let mut transcript = Transcript::conversation();
    transcript.compacts();
    transcript.says("u3", "three");
    transcript.import(&conv, "s");
    assert_eq!(said(&conv, "s")[..6], CONVERSATION);
    assert_eq!(said(&conv, "s")[6..], ["compacted", "> three"]);
}

#[test]
fn a_fork_has_the_part_of_its_parent_once_under_its_own_id() {
    let path = file();
    let conv = engine(&path);
    let parent = Transcript::conversation();
    parent.import(&conv, "s");
    // From before the second message, and from the end.
    conv.copy_chat("s", "early", Some("u2"), Some("a1"))
        .unwrap();
    conv.copy_chat("s", "late", None, None).unwrap();
    assert_eq!(said(&conv, "early"), CONVERSATION[..2]);
    assert_eq!(said(&conv, "late"), CONVERSATION);
    // Their files begin with copies of the parent's rows.
    let mut late = parent.copied("late.jsonl");
    late.says("u9", "from here");
    late.import(&conv, "late");
    assert_eq!(said(&conv, "late")[..6], CONVERSATION);
    assert_eq!(said(&conv, "late")[6..], ["> from here"]);
    let mut early = Transcript::new();
    early.says("u1", "one");
    early.replies("a1", "first");
    early.says("u8", "another way");
    early.import(&conv, "early");
    assert_eq!(said(&conv, "early"), ["> one", "first", "> another way"]);
    // The parent can go.
    conv.delete_chat("s").finish().unwrap();
    assert_eq!(said(&conv, "late").len(), 7);
    assert!(!conv.has_saved("s"));
}

/// An engine that saves no Claude chats reads the transcript into this one as
/// it resumes the session.
#[test]
fn what_an_older_engine_added_to_the_chat_again_is_taken_out() {
    let path = file();
    let conv = engine(&path);
    let mut transcript = Transcript::conversation();
    transcript.import(&conv, "s");
    let before = conv
        .seq("s")
        .max(conv.saver().unwrap().head("s").unwrap().seq);
    transcript.says("u3", "three");
    let again = super::super::tests::chat_in(&transcript.path.to_string_lossy());
    open(&conv, "s");
    conv.push("s", again);
    // What it heard itself had ids of its own, and came in pieces.
    let said_live = |id: &str, text: &str| ConversationItem::AssistantText {
        text: text.into(),
        message_id: Some(id.into()),
        timestamp: None,
        error: None,
    };
    transcript.replies("a3", "the third");
    conv.push(
        "s",
        vec![said_live("l-1", "th"), said_live("l-2", "e third")],
    );
    // Asked without an id, and answered in it only.
    let asked = super::super::saving::tests::user("three");
    conv.push(
        "s",
        vec![asked, said_live("l-3", "never got to the transcript")],
    );
    assert!(conv.flush_chats(WRITE_WAIT));
    let sql = format!("UPDATE items SET source = NULL WHERE id > {before}");
    conv.hold_writer().connection().execute(&sql, []).unwrap();
    drop(conv);
    let conv = engine(&path);
    assert!(!conv.is_up_to("s", &transcript.path).unwrap());
    transcript.import(&conv, "s");
    let chat = said(&conv, "s");
    assert_eq!(chat[..6], CONVERSATION);
    let rest = ["never got to the transcript", "> three", "the third"];
    assert_eq!(chat[6..], rest);
    assert!(conv.is_up_to("s", &transcript.path).unwrap());
}

#[test]
fn a_fork_of_a_running_session_has_all_that_was_said() {
    let conv = chat();
    open(&conv, "s");
    hears_conversation(&conv);
    conv.copy_chat("s", "fork", None, None).unwrap();
    assert_eq!(said(&conv, "fork"), CONVERSATION);
    let mut transcript = Transcript::conversation();
    transcript.says("u3", "on its own");
    transcript.import(&conv, "fork");
    assert_eq!(said(&conv, "fork")[6..], ["> on its own"]);
}

#[test]
fn a_transcript_cut_replaced_or_gone_takes_nothing_from_the_chat() {
    let conv = chat();
    let transcript = Transcript::conversation();
    let bytes = std::fs::read(&transcript.path).unwrap();
    transcript.import(&conv, "s");
    // Cut in the middle of a row.
    std::fs::write(&transcript.path, &bytes[..bytes.len() / 2]).unwrap();
    transcript.import(&conv, "s");
    assert_eq!(said(&conv, "s"), CONVERSATION);
    // Written anew, with the last turn alone and one more.
    let mut anew = Transcript::new();
    std::fs::rename(&anew.path, &transcript.path).unwrap();
    anew.path = transcript.path.clone();
    anew.says("u2", "two");
    anew.calls("t1");
    anew.answers("t1");
    anew.replies("a2", "second");
    anew.says("u3", "three");
    anew.import(&conv, "s");
    assert_eq!(said(&conv, "s")[..6], CONVERSATION);
    assert_eq!(said(&conv, "s")[6..], ["> three"]);
    std::fs::remove_file(&transcript.path).unwrap();
    let gone = anew.import_with(&conv, "s", &History::default());
    assert!(gone.is_err());
    assert_eq!(said(&conv, "s").len(), 7);
}

#[test]
fn a_transcript_that_was_moved_is_the_same_one() {
    let conv = chat();
    let transcript = Transcript::conversation();
    transcript.import(&conv, "s");
    let moved = transcript.path.with_file_name("moved.jsonl");
    std::fs::rename(&transcript.path, &moved).unwrap();
    assert!(conv.is_up_to("s", &moved).unwrap());
}

#[test]
fn a_new_transcript_of_a_cleared_session_is_added_to_the_chat() {
    let conv = chat();
    Transcript::conversation().import(&conv, "s");
    let mut cleared = Transcript::new();
    cleared.says("v1", "a new start");
    cleared.replies("b1", "yes");
    cleared.import(&conv, "s");
    assert_eq!(said(&conv, "s")[..6], CONVERSATION);
    assert_eq!(said(&conv, "s")[6..], ["> a new start", "yes"]);
}

#[test]
fn a_message_sent_into_a_turn_is_there_once_whatever_the_cli_named_it() {
    let conv = chat();
    open(&conv, "s");
    hears_conversation(&conv);
    let sent = ConversationItem::UserMessage {
        text: "and be quick".into(),
        uuid: None,
        receipt_uuid: Some("ours".into()),
        message_id: None,
        timestamp: None,
    };
    conv.push("s", vec![sent]);
    conv.end_saved("s");
    let mut transcript = Transcript::conversation();
    transcript.says("theirs", "and be quick");
    transcript.replies("a3", "quick");
    transcript.import(&conv, "s");
    assert_eq!(said(&conv, "s")[6..], ["> and be quick", "quick"]);
}

/// What Claude's terminal makes of a long message.
fn marked(text: &str) -> String {
    format!("\n\n<pasted_content id=\"da83\">\n{text}\n</pasted_content id=\"da83\">\n")
}

#[test]
fn a_long_message_is_there_once_and_without_claudes_mark() {
    let conv = chat();
    open(&conv, "s");
    hears_conversation(&conv);
    // A terminal changes tabs.
    let sent = |text: &str, id: &str| ConversationItem::UserMessage {
        text: text.into(),
        uuid: None,
        receipt_uuid: Some(id.into()),
        message_id: None,
        timestamp: None,
    };
    conv.push("s", vec![sent("one\n\ttwo", "ours")]);
    conv.end_saved("s");
    let mut transcript = Transcript::conversation();
    transcript.says("theirs", &marked("one\n    two"));
    transcript.replies("a3", "third");
    transcript.says("u4", &marked("from elsewhere"));
    transcript.queued("u5", &marked("and this"));
    transcript.says("u6", &format!("see {}", marked("it")));
    transcript.import(&conv, "s");
    let typed = format!("> see {}", marked("it"));
    let want = [
        "> one\n\ttwo",
        "third",
        "> from elsewhere",
        "> and this",
        &typed,
    ];
    assert_eq!(said(&conv, "s")[6..], want);
}

/// A chat that an engine saved which did not know of the mark.
#[test]
fn a_chat_saved_with_claudes_mark_is_shown_without_it_and_not_written_again() {
    let path = file();
    let conv = engine(&path);
    let mut transcript = Transcript::conversation();
    transcript.says("u3", &marked("three"));
    transcript.replies("a3", "third");
    transcript.import(&conv, "s");
    let body = json!({ "text": marked("three"), "uuid": "u3" }).to_string();
    let was = "UPDATE items SET body = ?1 WHERE source = 'u:u3'";
    conv.hold_writer()
        .connection()
        .execute(was, [body])
        .unwrap();
    drop(conv);

    let rows = |conv: &ConversationStore| -> Vec<(i64, String)> {
        let writer = conv.hold_writer();
        let all = "SELECT id, body FROM items ORDER BY id";
        let mut all = writer.connection().prepare(all).unwrap();
        let rows = all.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        rows.map(Result::unwrap).collect()
    };
    let conv = engine(&path);
    let before = rows(&conv);
    assert!(before.iter().any(|row| row.1.contains("pasted_content")));
    assert_eq!(said(&conv, "s")[6..], ["> three", "third"]);
    transcript.import(&conv, "s");
    assert_eq!(rows(&conv), before);
    // All of the file, as when nothing is known of how far it was read.
    let forget = "UPDATE chats SET cursor = NULL";
    conv.hold_writer().connection().execute(forget, []).unwrap();
    drop(conv);
    let conv = engine(&path);
    transcript.import(&conv, "s");
    assert_eq!(rows(&conv), before);
    // It goes on behind it.
    transcript.says("u4", "four");
    transcript.import(&conv, "s");
    assert_eq!(said(&conv, "s")[6..], ["> three", "third", "> four"]);
    assert_eq!(rows(&conv)[..before.len()], before);
}

#[test]
fn a_subagents_chat_is_read_beside_its_parents_and_deleted_with_it() {
    let conv = chat();
    let transcript = Transcript::conversation();
    transcript.import(&conv, "s");
    let mut child = Transcript::new();
    child.says("k1", "look at this");
    child.replies("k2", "looked");
    let text = std::fs::read_to_string(&child.path).unwrap();
    let marked = text.replace("\"isSidechain\":false", "\"isSidechain\":true");
    std::fs::write(&child.path, marked).unwrap();
    let key = child_chat("s", "agent-7");
    child.import(&conv, &key);
    child.import(&conv, &key);
    assert_eq!(said(&conv, &key), ["> look at this", "looked"]);
    assert_eq!(said(&conv, "s"), CONVERSATION);
    conv.delete_chat("s").finish().unwrap();
    assert!(said(&conv, &key).is_empty() && said(&conv, "s").is_empty());
    // Nor do they come back, by an import that was about to begin.
    child.import(&conv, &key);
    transcript.import(&conv, "s");
    assert!(said(&conv, &key).is_empty() && said(&conv, "s").is_empty());
}

#[test]
fn a_deleted_chat_is_not_imported_until_its_session_is_used_again() {
    let conv = chat();
    let transcript = Transcript::conversation();
    transcript.import(&conv, "s");
    conv.delete_chat("s").finish().unwrap();
    conv.forget_import("s");
    // The transcript is there, and who looked the session up before that may
    // still ask.
    transcript.import(&conv, "s");
    conv.note_import("s", Some(ImportNote::Gone));
    assert_eq!(conv.import_note("s"), None);
    conv.clear_import_notes();
    transcript.import(&conv, "s");
    assert!(said(&conv, "s").is_empty());
    open(&conv, "s");
    conv.end_saved("s");
    transcript.import(&conv, "s");
    assert_eq!(said(&conv, "s"), CONVERSATION);
}

/// What the CLI puts in as a message shows nothing itself, and a user can send
/// a picture alone, or begin with a tag.
#[test]
fn going_back_takes_the_reply_along_whatever_was_sent() {
    let reminder = "<system-reminder>\nToday is Monday.\n</system-reminder>";
    let picture = json!([{"type": "image", "source": {"type": "base64", "data": "AAAA"}}]);
    let sent = [
        (vec![json!(reminder), json!("two")], "> two"),
        (vec![picture], "> [Image]"),
        (
            vec![json!("<system-reminder> is a tag. Why?")],
            "> <system-reminder> is a tag. Why?",
        ),
        (
            vec![json!("What is <task-notification>?")],
            "> What is <task-notification>?",
        ),
    ];
    for (rows, shown) in sent {
        for at_once in [false, true] {
            let conv = chat();
            let mut transcript = Transcript::new();
            transcript.says("u1", "one");
            transcript.replies("a1", "first");
            let there = transcript.tip.clone();
            for (n, content) in rows.iter().enumerate() {
                let message = json!({"role": "user", "content": content});
                transcript.row(
                    &format!("u2-{n}"),
                    json!({"type": "user", "message": message}),
                );
            }
            transcript.replies("a2", "second");
            if !at_once {
                transcript.import(&conv, "s");
                assert_eq!(said(&conv, "s"), ["> one", "first", shown, "second"]);
            }
            transcript.tip = there;
            transcript.says("u3", "instead");
            transcript.import(&conv, "s");
            assert_eq!(said(&conv, "s"), ["> one", "first", "> instead"], "{shown}");
        }
    }
}

#[test]
fn going_back_twice_or_to_before_a_compaction_takes_all_of_it() {
    let conv = chat();
    let mut transcript = Transcript::new();
    transcript.says("u1", "one");
    transcript.replies("a1", "first");
    let there = transcript.tip.clone();
    transcript.says("u2", "two");
    transcript.import(&conv, "s");
    transcript.tip = there.clone();
    transcript.says("u3", "three");
    transcript.import(&conv, "s");
    transcript.tip = there.clone();
    transcript.says("u4", "four");
    transcript.replies("a4", "fourth");
    transcript.import(&conv, "s");
    assert_eq!(said(&conv, "s"), ["> one", "first", "> four", "fourth"]);
    transcript.compacts();
    transcript.says("u5", "five");
    transcript.import(&conv, "s");
    assert_eq!(said(&conv, "s")[4..], ["compacted", "> five"]);
    transcript.tip = there;
    transcript.says("u6", "six");
    for conv in [conv, chat()] {
        transcript.import(&conv, "s");
        assert_eq!(said(&conv, "s"), ["> one", "first", "> six"]);
    }
}

/// One terminal goes on where another one, or a rewind, seemed to have left
/// nothing.
#[test]
fn two_branches_that_both_go_on_are_both_in_the_chat() {
    let first_branch = ["> here", "to here", "> more here", "more to here"];
    for imports in 0..4 {
        let conv = chat();
        let mut transcript = Transcript::new();
        transcript.says("u1", "one");
        transcript.replies("a1", "first");
        let fork = transcript.tip.clone();
        transcript.says("u2", "here");
        transcript.replies("a2", "to here");
        let here = transcript.tip.clone();
        if imports > 0 {
            transcript.import(&conv, "s");
        }
        transcript.tip = fork;
        transcript.says("u3", "there");
        transcript.replies("a3", "to there");
        if imports > 1 {
            transcript.import(&conv, "s");
            assert_eq!(said(&conv, "s"), ["> one", "first", "> there", "to there"]);
        }
        let there = transcript.tip.take();
        transcript.tip = here;
        transcript.says("u4", "more here");
        if imports > 2 {
            transcript.import(&conv, "s");
        }
        transcript.replies("a4", "more to here");
        transcript.tip = there;
        transcript.says("u5", "more there");
        for _ in 0..2 {
            transcript.import(&conv, "s");
            let all = said(&conv, "s");
            assert_eq!(all.len(), 9, "{all:?}");
            let here = all
                .iter()
                .filter(|one| one.contains("here") && !one.contains("there"));
            assert_eq!(
                here.collect::<Vec<_>>(),
                first_branch.iter().collect::<Vec<_>>()
            );
        }
    }
}

/// The CLI writes each part of a message as it is done.
#[test]
fn a_message_that_was_still_being_written_gets_its_later_parts() {
    let part = |uuid: &str, block: Value| {
        (
            uuid.to_owned(),
            json!({"type": "assistant", "message":
                {"id": "msg_1", "role": "assistant", "content": [block]}}),
        )
    };
    let thinks = |text: &str| json!({"type": "thinking", "thinking": text, "signature": "x"});
    let says = |text: &str| json!({"type": "text", "text": text});
    let parts = [
        part("p1", thinks("first thought")),
        part("p2", says("Let me look at it.")),
        part("p3", thinks("second thought")),
        part("p4", says("It is broken.")),
        part("p5", says("It is fixed.")),
    ];
    let mut want = Vec::new();
    for known in 0..=parts.len() {
        let conv = chat();
        let mut transcript = Transcript::new();
        transcript.says("u1", "go");
        for (at, (uuid, row)) in parts.iter().enumerate() {
            if at >= known {
                transcript.import(&conv, "s");
            }
            transcript.row(uuid, row.clone());
        }
        transcript.import(&conv, "s");
        transcript.import(&conv, "s");
        let all = said(&conv, "s").concat();
        if known == 0 {
            want.push(all.clone());
        }
        assert_eq!(all, want[0], "{known} of its parts at once");
    }
    assert!(want[0].contains("second thought") && want[0].contains("It is broken"));
}

/// A model behind a gateway may name its calls `call_0` in every turn.
#[test]
fn calls_that_share_an_id_are_all_in_the_chat() {
    let mut transcript = Transcript::new();
    for n in 0..3 {
        transcript.says(&format!("u{n}"), &format!("ask {n}"));
        let call = json!({"type": "tool_use", "id": "call_0", "name": "Bash", "input": {}});
        transcript.block(&format!("c{n}"), call);
        let answer = json!([{"tool_use_id": "call_0", "type": "tool_result", "content": "ok"}]);
        let message = json!({"role": "user", "content": answer});
        transcript.row(
            &format!("r{n}"),
            json!({"type": "user", "message": message}),
        );
        transcript.replies(&format!("a{n}"), &format!("answer {n}"));
    }
    let bytes = std::fs::read(&transcript.path).unwrap();
    let conv = chat();
    transcript.import(&conv, "s");
    let whole = said(&conv, "s");
    assert_eq!(whole.len(), 12);
    let ends = bytes.iter().enumerate().filter(|(_, byte)| **byte == b'\n');
    for (cut, _) in ends {
        let conv = chat();
        std::fs::write(&transcript.path, &bytes[..=cut]).unwrap();
        transcript.import(&conv, "s");
        // The CLI goes on in a copy.
        let copy = transcript.copied("copy.jsonl");
        std::fs::write(&copy.path, &bytes).unwrap();
        copy.import(&conv, "s");
        transcript.import(&conv, "s");
        assert_eq!(said(&conv, "s"), whole, "cut at {cut}");
    }
}

/// The disk refuses while somebody opens an old chat, or resumes it.
#[test]
fn a_chat_that_cannot_be_written_is_held_whole_for_who_needs_it_now() {
    let filler = "y".repeat(100);
    let mut transcript = Transcript::new();
    for n in 0..3 * super::super::Most::default().part() {
        transcript.says(&format!("u{n}"), &format!("{n} {filler}"));
    }
    let conv = chat();
    refuse_writes(&conv, true);
    let slowly = History {
        slowly: true,
        ..History::default()
    };
    let hold = History {
        hold: true,
        ..History::default()
    };
    assert!(transcript.import_with(&conv, "s", &slowly).is_err());
    assert!(conv.is_part("s"), "it says that this is not all");
    transcript.import_with(&conv, "s", &hold).unwrap();
    assert!(!conv.is_part("s"));
    assert_eq!(
        said(&conv, "s").len(),
        3 * super::super::Most::default().part()
    );
    // Who goes on with it now comes after all of that.
    open(&conv, "s");
    conv.push("s", vec![super::super::saving::tests::user("next")]);
    refuse_writes(&conv, false);
    assert!(conv.flush_chats(WRITE_WAIT));
    conv.end_saved("s");
    transcript.import(&conv, "s");
    let chat = said(&conv, "s");
    assert_eq!(chat.len(), 3 * super::super::Most::default().part() + 1);
    assert_eq!(chat.last().unwrap(), "> next");
}

/// Deleted while its import is at any point of its work.
#[test]
fn a_chat_that_is_deleted_during_its_import_stays_deleted() {
    let filler = "y".repeat(20 * 1024);
    let mut transcript = Transcript::new();
    for n in 0..600 {
        transcript.says(&format!("u{n}"), &format!("{n} {filler}"));
    }
    let conv = chat();
    for n in 0..20u64 {
        let id = format!("s{n}");
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for _ in 0..2 {
                    transcript.import(&conv, &id);
                }
            });
            std::thread::sleep(Duration::from_millis(n * 3));
            conv.delete_chat(&id).finish().unwrap();
            conv.forget_import(&id);
        });
        assert!(conv.flush_chats(WRITE_WAIT));
        assert!(!conv.has_saved(&id) && !conv.logs.contains_key(&id), "{id}");
    }
}

#[test]
fn a_delete_that_was_called_off_leaves_the_chat_to_be_imported() {
    let conv = chat();
    let mut transcript = Transcript::conversation();
    transcript.import(&conv, "s");
    transcript.says("u3", "three");
    let delete = conv.delete_chat("s");
    transcript.import(&conv, "s");
    assert!(said(&conv, "s").is_empty());
    drop(delete);
    transcript.import(&conv, "s");
    assert_eq!(said(&conv, "s")[6..], ["> three"]);
}

#[test]
fn many_who_want_the_same_chat_get_it_once() {
    let conv = chat();
    let transcript = Transcript::conversation();
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                transcript.import(&conv, "s");
                assert_eq!(said(&conv, "s"), CONVERSATION);
            });
        }
    });
    assert!(conv.imports.is_empty());
}

#[test]
fn a_launch_preamble_is_taken_off_what_is_read() {
    let conv = chat();
    let mut transcript = Transcript::new();
    transcript.says("u1", "Role note.\n\nsay hi");
    let history = History {
        preambles: Preambles {
            exact: vec!["Role note.".into()],
            origins: vec![],
        },
        ..History::default()
    };
    transcript.import_with(&conv, "s", &history).unwrap();
    assert_eq!(said(&conv, "s"), ["> say hi"]);
}

#[test]
fn words_that_were_queued_once_are_a_message_again_when_they_are_typed_again() {
    let mut transcript = Transcript::conversation();
    transcript.queued("s1", "continue");
    transcript.replies("a3", "third");
    let conv = chat();
    transcript.import(&conv, "s");
    transcript.says("u4", "continue");
    transcript.replies("a4", "fourth");
    transcript.import(&conv, "s");
    let end = ["> continue", "third", "> continue", "fourth"];
    assert_eq!(said(&conv, "s")[6..], end);
    // And one a driver sent is found once: under the id of its receipt, or by
    // its words alone.
    for known in [true, false] {
        let conv = chat();
        open(&conv, "s");
        hears_conversation(&conv);
        let sent = |receipt: &str| ConversationItem::UserMessage {
            text: "continue".into(),
            uuid: None,
            receipt_uuid: Some(receipt.into()),
            message_id: None,
            timestamp: None,
        };
        conv.push("s", vec![sent("s1")]);
        conv.end_saved("s");
        let mut transcript = Transcript::conversation();
        transcript.queued(if known { "s1" } else { "of its own" }, "continue");
        transcript.replies("a3", "third");
        transcript.import(&conv, "s");
        transcript.says("u4", "continue");
        transcript.import(&conv, "s");
        let chat = said(&conv, "s");
        let times = chat.iter().filter(|said| *said == "> continue").count();
        assert_eq!(times, 2, "{chat:?}");
    }
}

/// A long transcript is read in parts, and what was decided in it stands where
/// it would were every item at hand.
#[test]
fn an_import_in_parts_places_decisions_as_if_it_held_every_item() {
    let time = |n: usize| format!("2026-10-07T{:02}:{:02}:30Z", n / 60, n % 60);
    let filler = "y".repeat(60 * 1024);
    let rows: Vec<Value> = (0..200)
        .map(|n| {
            json!({"type":"assistant","timestamp":time(n),"message":{"role":"assistant","content":[
                {"type":"text","text":format!("{n} {filler}")},
                {"type":"tool_use","id":format!("t{n}"),"name":"Bash","input":{}}]}})
        })
        .collect();
    let transcript = Transcript::new();
    rows.iter()
        .for_each(|row| transcript.write(&format!("{row}\n")));
    let len = std::fs::metadata(&transcript.path).unwrap().len();
    assert!(len > 2 * PART_BYTES, "more than one part");
    let decision = |id: String, call: Option<usize>, at: usize| Decision {
        subject: Subject::Approval,
        outcome: Outcome::Allowed,
        request_id: Some(id),
        tool_use_id: call.map(|n| format!("t{n}")),
        tool: None,
        summary: None,
        rule: None,
        note: None,
        questions: vec![],
        // Between this turn and the next.
        timestamp: Some(time(at).replace(":30Z", ":45Z")),
    };
    let mut known: Vec<Decision> = (0..200)
        .map(|n| decision(format!("r{n}"), (n % 3 > 0).then_some(n), n))
        .collect();
    known.push(decision("no such call".into(), Some(999), 7));
    let mut want = super::super::tests::chat_in(&transcript.path.to_string_lossy());
    super::super::decisions::place(&mut want, &known);
    let conv = chat();
    let history = History {
        decisions: known,
        ..History::default()
    };
    transcript.import_with(&conv, "s", &history).unwrap();
    let names = |items: &[ConversationItem]| -> Vec<String> {
        let name = |item: &ConversationItem| match item {
            ConversationItem::AssistantText { text, .. } => text[..4].to_owned(),
            ConversationItem::ToolUse { id, .. } => id.clone(),
            ConversationItem::Decision(decision) => decision.request_id.clone().unwrap(),
            other => format!("{other:?}"),
        };
        items.iter().map(name).collect()
    };
    // One after the end is known only when nothing follows it.
    let want = names(&want);
    assert_eq!(names(&conv.whole_chat("s").unwrap().unwrap().items), want);
}

/// As when it needs more memory than there is.
#[test]
fn a_file_that_ends_the_engine_again_and_again_is_left_out() {
    let transcript = Transcript::conversation();
    let path = file();
    // An engine that is killed leaves it noted that it was reading.
    let killed = |far: u64, goes_on: bool| {
        let conv = engine(&path);
        let most = LEFT_OUT_AFTER + u32::from(goes_on);
        assert!(conv.hold_writer().begin_reading("s", far, most).unwrap());
    };
    killed(0, false);
    killed(0, false);
    // That one got further than those before.
    killed(10, false);
    killed(10, false);
    let conv = engine(&path);
    let fails = |goes_on: bool| {
        let history = History {
            goes_on,
            ..History::default()
        };
        let why = transcript.import_with(&conv, "s", &history).unwrap_err();
        assert!(said(&conv, "s").is_empty());
        why.to_string()
    };
    for _ in 0..3 {
        let why = fails(false);
        assert!(why.starts_with("Workspacer stopped 2 times"), "{why}");
    }
    // A session that is resumed needs it now: it is read once more for that.
    killed(10, true);
    let why = fails(true);
    assert!(why.starts_with("Workspacer stopped 3 times"), "{why}");
    // By hand it is tried again, and what ends well is no longer noted.
    conv.clear_import_notes();
    transcript.import(&conv, "s");
    assert_eq!(said(&conv, "s"), CONVERSATION);
    assert!(conv.hold_writer().begin_reading("s", 0, 1).unwrap());
}

/// The session goes on, so its chat grows. Its file is no better for it.
#[test]
fn a_file_that_was_left_out_stays_so_once_its_session_was_used() {
    let transcript = Transcript::conversation();
    let conv = engine(&file());
    for _ in 0..2 {
        conv.hold_writer().begin_reading("s", 0, 2).unwrap();
    }
    for used in [false, true] {
        if used {
            open(&conv, "s");
            conv.push("s", vec![super::super::saving::tests::user("more")]);
            conv.end_saved("s");
        }
        let why = transcript.import_with(&conv, "s", &History::default());
        let why = why.unwrap_err().to_string();
        assert!(why.starts_with("Workspacer stopped 2 times"), "{why}");
    }
    assert_eq!(said(&conv, "s"), ["> more"]);
}

/// A queued message that also has a row of its own, many parts later.
#[test]
fn a_repeat_far_apart_in_a_long_transcript_is_left_out() {
    let filler = "y".repeat(100 * 1024);
    let mut transcript = Transcript::new();
    transcript.says("u1", "run the tests");
    transcript.queued("sent", "also fix the docs");
    for n in 0..70 {
        transcript.replies(&format!("a{n}"), &format!("{n} {filler}"));
    }
    transcript.says("sent", "also fix the docs");
    let conv = chat();
    transcript.import(&conv, "s");
    let users: Vec<_> = said(&conv, "s")
        .into_iter()
        .filter(|s| s.starts_with('>'))
        .collect();
    assert_eq!(users, ["> run the tests", "> also fix the docs"]);
}

/// Codex before it wrote events.
#[test]
fn what_codex_told_the_model_is_not_the_users_message() {
    let says = |text: &str| {
        let content = json!([{"type": "input_text", "text": text}]);
        let payload = json!({"type": "message", "role": "user", "content": content});
        json!({"type": "response_item", "payload": payload})
    };
    let rows = [
        json!({"type": "session_meta", "payload": {"id": "t", "cwd": "/w"}}),
        says("<environment_context>\n<cwd>/w</cwd>"),
        says("one"),
        says("<turn_aborted>\nThe user interrupted the previous turn\n</turn_aborted>"),
        says("<skill>\n<name>tidy</name>\n</skill>"),
        says("<subagent_notification>\n{}\n</subagent_notification>"),
        says("<skill> is a tag, why?"),
        says("two"),
    ];
    let dir = Scratch::new();
    let path = dir.0.join("rollout-1-t.jsonl");
    let rows: String = rows.iter().map(|row| format!("{row}\n")).collect();
    std::fs::write(&path, rows).unwrap();
    let conv = chat();
    let reader = || Box::new(super::super::CodexFile::new(false)) as Box<dyn FileReader>;
    let done = conv.import_chat("s", "codex", &path, reader, &History::default());
    done.unwrap();
    let users = ["> one", "> <skill> is a tag, why?", "> two"];
    assert_eq!(said(&conv, "s"), users);
}

/// Codex 0.80 wrote neither ids nor turns, and a message before its event.
#[test]
fn an_old_rollout_read_line_by_line_has_what_it_has_at_the_end() {
    let event = |payload: Value| json!({"type": "event_msg", "payload": payload});
    let says = |role: &str, text: &str| {
        let content = json!([{"type": "input_text", "text": text}]);
        let payload = json!({"type": "message", "role": role, "content": content});
        json!({"type": "response_item", "payload": payload})
    };
    let mut rows = vec![json!({"type": "session_meta", "payload": {"id": "t", "cwd": "/w"}})];
    for (n, text) in ["one", "two", "three", "four"].into_iter().enumerate() {
        let answer = format!("answer {n}");
        rows.push(says("user", text));
        rows.push(event(json!({"type": "user_message", "message": text})));
        rows.push(event(json!({"type": "agent_message", "message": answer})));
        rows.push(says("assistant", &answer));
        if n == 1 || n == 2 {
            rows.push(event(json!({"type": "thread_rolled_back", "num_turns": 1})));
        }
    }
    let dir = Scratch::new();
    let path = dir.0.join("rollout-1-t.jsonl");
    let (conv, mut text) = (chat(), String::new());
    for row in rows {
        text += &format!("{row}\n");
        std::fs::write(&path, &text).unwrap();
        let reader = || Box::new(super::super::CodexFile::new(false)) as Box<dyn FileReader>;
        let done = conv.import_chat("s", "codex", &path, reader, &History::default());
        done.unwrap();
    }
    assert_eq!(
        said(&conv, "s"),
        ["> one", "answer 0", "> four", "answer 3"]
    );
}
