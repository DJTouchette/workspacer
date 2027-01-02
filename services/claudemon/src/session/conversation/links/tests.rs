use serde_json::json;

use super::*;
use crate::session::conversation::beside::tests::{result, words as seen};
use crate::session::conversation::saving::tests::{file, open, user, LONG};
use crate::session::conversation::TakenBack;

const PR: &str = "https://github.com/o/r/pull/12";

/// An engine that holds no more than a few items of a chat.
fn engine(path: &std::path::Path) -> ConversationStore {
    let conv = ConversationStore::that_holds(4);
    let db = crate::store::Db::open(path.with_extension("state")).unwrap();
    conv.save_chats_in(path, &db);
    conv
}

fn says(id: &str, text: &str) -> ConversationItem {
    item(json!({"kind": "assistant_text", "text": text, "message_id": id}))
}

fn item(value: Value) -> ConversationItem {
    serde_json::from_value(value).unwrap()
}

fn from_hub(number: u64, action: &str) -> ConversationItem {
    item(json!({
        "kind": "pull_request", "id": format!("github.com/o/r#{number}"), "repo": "o/r",
        "number": number, "action": action, "via": "hub", "by": {"who": "user"},
        "link": {"open": "url", "target": format!("https://github.com/o/r/pull/{number}")},
    }))
}

fn board(revision: u64) -> ConversationItem {
    item(json!({
        "kind": "board", "id": "b1", "title": "Load", "revision": revision, "via": "hub",
        "by": {"who": "agent"}, "link": {"open": "board", "target": "b1"},
    }))
}

fn runs(id: &str, command: Value) -> ConversationItem {
    item(json!({"kind": "tool_use", "id": id, "name": "Bash", "input": {"command": command}}))
}

/// Each link with what is known of it.
fn links(items: &[ConversationItem]) -> Vec<String> {
    let links = items.iter().filter_map(|item| {
        let does = match item {
            ConversationItem::PullRequest { action, .. } => format!("{action:?}"),
            ConversationItem::Ticket { action, .. } => format!("{action:?} ticket"),
            ConversationItem::Board { revision, .. } => format!("Revision {revision}"),
            _ => return None,
        };
        let linked = item.linked()?;
        let by = linked
            .by
            .session
            .as_ref()
            .or(linked.by.tool_use_id.as_ref());
        let by = by.map(|by| format!(" {by}")).unwrap_or_default();
        Some(format!("{does} {} {:?}{by}", linked.id, linked.by.who))
    });
    links.collect()
}

fn chat(conv: &ConversationStore) -> Vec<ConversationItem> {
    match conv.saver() {
        Some(_) => conv.whole_chat("s").unwrap().unwrap().items,
        None => conv.snapshot("s").unwrap().1,
    }
}

#[test]
fn a_message_mentions_what_its_addresses_open() {
    let conv = ConversationStore::new();
    let text = format!("Look at {PR} and https://acme.atlassian.net/browse/PROJ-7, not UTF-8");
    conv.push("s", vec![user(&text)]);
    // In two pieces: only the whole of it says which one.
    conv.push("s", vec![says("m1", "So https://github.com/o/r/pull/1")]);
    conv.push("s", vec![says("m1", "3 is it")]);
    conv.message_over("s");
    let sent = "[fleet] session:abc (Worker) says:\nhttps://github.com/o/r/issues/3";
    conv.push("s", vec![user(sent)]);
    let wanted = [
        "Mentioned github.com/o/r#12 User",
        "Mentioned ticket acme.atlassian.net/PROJ-7 User",
        "Mentioned github.com/o/r#13 Agent",
        "Mentioned ticket github.com/o/r#3 Agent abc",
        "Mentioned github.com/o/r#14 User",
    ];
    let command = json!({"kind": "slash_command", "name": "review", "args": "https://github.com/o/r/pull/14"});
    conv.push("s", vec![item(command)]);
    let chat = chat(&conv);
    assert_eq!(links(&chat), wanted);
    assert!(chat
        .iter()
        .filter_map(ConversationItem::linked)
        .all(|linked| linked.timestamp.is_some() && linked.via == Via::Text));
    let value = serde_json::to_value(&chat[1]).unwrap();
    assert_eq!(value["link"], json!({"open": "url", "target": PR}));
    assert!(value.get("title").is_none(), "{value}");
}

#[test]
fn what_nobody_said_mentions_nothing() {
    let notice = user(&format!("<task-notification>{PR}</task-notification>"));
    assert!(of_message("s", &notice).is_empty());
    let asked = of_message("s#sub", &user(PR));
    assert_eq!(asked.len(), 1);
}

#[test]
fn a_command_that_makes_a_pull_request_says_which() {
    let made = |command: Value, printed: &str| {
        links(&of_result(&runs("t1", command), &result("t1", printed)))
    };
    let is = ["Created github.com/o/r#12 Agent t1"];
    let printed = format!("Creating pull request for a into main in o/r\n\n{PR}\n");
    for command in [
        json!("git push -u origin a && gh pr create --fill"),
        json!("cd /w; GH_TOKEN=x gh pr create --title 'a; b' --body \"$(cat <<'E'\nwhy\nE\n)\""),
        json!("gh -R o/r pr new -f"),
        json!("gh pr -R o/r create -f"),
        json!(["bash", "-lc", "gh pr create -f"]),
        json!("bash -lc 'gh pr create -f'"),
        json!("/usr/bin/gh pr create -f 2>&1 | tail -3"),
    ] {
        assert_eq!(made(command.clone(), &printed), is, "{command}");
    }
    let gitlab = "!5 Add it (a)\n https://gitlab.com/a/b/-/merge_requests/5\n";
    assert_eq!(
        made(json!("glab mr create --fill"), gitlab),
        ["Created gitlab.com/a/b#5 Agent t1"]
    );
    let enterprise = "https://github.acme.com/o/r/pull/5";
    assert_eq!(
        made(json!("gh pr create --fill"), enterprise),
        ["Created github.acme.com/o/r#5 Agent t1"]
    );
    // What was pushed before prints more, and the address comes last.
    let more = format!("https://github.com/o/r/pull/9\n{PR}\nbranch 'a' already exists\n");
    for command in [
        "./ship.sh && gh pr create --title 'Add --dry-run to sync' --body 'not -w'",
        "gh \\\n  pr create -f",
        "gh pr create -F - <<'E'\nIt's \"done\"; gh pr view\nE",
        "if true; then GH_TOKEN=x gh pr create -f; fi",
        "# Let's open the PR with gh\ngh pr create -f # gh pr view",
        "command -v gh >/dev/null && cd ~/src/gh && gh pr create -f",
        "git commit -m 'a << b'\ngh pr create -f",
        "git commit -F - <<'END-MSG'\ngh pr view\nEND-MSG\ngh pr create -f",
    ] {
        assert_eq!(made(json!(command), &more), is, "{command}");
    }
    let line = json!({"CommandLine": "gh pr create -f"});
    let call = item(json!({"kind": "tool_use", "id": "t1", "name": "run_command", "input": line}));
    assert_eq!(links(&of_result(&call, &result("t1", PR))), is);
    for (command, printed) in [
        ("gh pr view 12", printed.as_str()),
        ("gh pr list --json url # create", &printed),
        ("gh issue create", &printed),
        ("gh pr create --dry-run", &printed),
        ("# gh pr create printed this\ncat url.txt", &printed),
        ("echo gh pr create; cat url.txt", &printed),
        ("echo done", &printed),
        // Which of them printed it?
        ("gh pr view --json url -q .url 2>/dev/null || gh pr create -f", &printed),
        ("gh pr create -f && gh pr list", &printed),
        ("for b in a b; do gh pr create -H $b -f; gh pr create -H $b -f; done", &printed),
        // It only talks of it.
        ("gh pr comment 12 --body 'Run `gh pr create` first'", &printed),
        ("gh pr edit 12 -F - <<'EOF'\nRun\ngh pr create\nEOF", &printed),
        ("gh pr create", "https://github.com/o/r/pull/12#issuecomment-1"),
        ("gh pr create", "see https://github.com/o/r/pull/12 for more"),
        (
            "gh pr create",
            "a pull request for branch \"a\" into branch \"main\" already exists:\nhttps://github.com/o/r/pull/12",
        ),
    ] {
        assert_eq!(made(json!(command), printed), [""; 0], "{command}");
    }
    let mut failed = result("t1", PR);
    if let ConversationItem::ToolResult { is_error, .. } = &mut failed {
        *is_error = true;
    }
    assert!(of_result(&runs("t1", json!("gh pr create")), &failed).is_empty());
}

#[test]
fn a_chat_names_each_thing_once_and_again_only_for_more() {
    let conv = ConversationStore::new();
    conv.push("s", vec![user(PR), user(PR)]);
    conv.put_beside(
        "s",
        vec![from_hub(12, "attached"), from_hub(12, "attached")],
    );
    conv.push("s", vec![says("m1", PR)]);
    conv.message_over("s");
    conv.push("s", vec![runs("t1", json!("gh pr create"))]);
    conv.push("s", vec![result("t1", PR)]);
    conv.put_beside("s", vec![from_hub(12, "attached")]);
    conv.put_beside("s", vec![board(2), board(1), board(3)]);
    let wanted = [
        "Mentioned github.com/o/r#12 User",
        "Attached github.com/o/r#12 User",
        "Created github.com/o/r#12 Agent t1",
        "Revision 2 b1 Agent",
        "Revision 3 b1 Agent",
    ];
    assert_eq!(links(&chat(&conv)), wanted);
}

/// Of a chat that is only in the store, in part or in whole.
#[test]
fn what_is_only_saved_is_known_too() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![user("go")]);
    conv.put_beside("s", vec![from_hub(12, "attached")]);
    for n in 0..30 {
        conv.push("s", vec![user(&format!("more {n}"))]);
        assert!(conv.flush_chats(LONG));
    }
    assert!(conv
        .snapshot("s")
        .unwrap()
        .1
        .iter()
        .all(|i| i.linked().is_none()));
    conv.push("s", vec![user(PR)]);
    conv.put_beside(
        "s",
        vec![from_hub(12, "attached"), from_hub(13, "attached")],
    );
    let wanted = [
        "Attached github.com/o/r#12 User",
        "Attached github.com/o/r#13 User",
    ];
    assert_eq!(links(&chat(&conv)), wanted);
    assert!(conv.flush_chats(LONG));
    drop(conv);

    // Nobody runs it any more, and no log is left behind for nothing.
    let conv = engine(&path);
    conv.put_beside("s", vec![from_hub(12, "attached")]);
    assert_eq!(links(&chat(&conv)), wanted);
    conv.put_beside("s", vec![from_hub(12, "created")]);
    assert_eq!(links(&chat(&conv)).len(), 3);
    assert!(conv.flush_chats(LONG));
    assert!(
        conv.snapshot("s").is_none(),
        "the log goes once it is saved"
    );
}

#[test]
fn what_was_taken_back_may_be_named_again() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    let named =
        |uuid: &str, text: &str| item(json!({"kind": "user_message", "text": text, "uuid": uuid}));
    conv.push("s", vec![named("u1", "go"), named("u2", PR)]);
    for n in 0..30 {
        conv.push("s", vec![user(&format!("more {n}"))]);
        assert!(conv.flush_chats(LONG));
    }
    // The store's part was read by now.
    conv.put_beside("s", vec![from_hub(12, "mentioned")]);
    assert_eq!(links(&chat(&conv)).len(), 1);
    let back = TakenBack {
        uuid: "u2".into(),
        at: None,
        with: None,
    };
    conv.go_back("s", &back, &Default::default());
    assert_eq!(seen(&chat(&conv)), [">go"]);
    conv.push("s", vec![user(PR)]);
    assert_eq!(links(&chat(&conv)), ["Mentioned github.com/o/r#12 User"]);
}

/// Where the end of a chat is put in order by its file: what is before it, and
/// what stays of it, is known.
#[test]
fn what_is_put_in_order_names_nothing_twice() {
    let conv = engine(&file());
    open(&conv, "s");
    conv.push("s", vec![user("https://github.com/o/r/pull/1")]);
    for n in 0..30 {
        conv.push("s", vec![user(&format!("more {n}"))]);
        assert!(conv.flush_chats(LONG));
    }
    conv.push("s", vec![user("https://github.com/o/r/pull/2")]);
    let last = conv.seq("s");
    conv.push("s", vec![user("https://github.com/o/r/pull/3")]);
    let settle = |from: u64| {
        let new = (1..=5).map(|number| from_hub(number, "mentioned"));
        let mut items: Vec<_> = [from_hub(4, "mentioned")].into_iter().chain(new).collect();
        // The first one stays, and the others are new.
        let mut were = vec![last; 1];
        were.resize(items.len(), 0);
        let ends = conv.keep_news_of("s", Some(from), (&mut items, &mut were), 3);
        let ids = items.iter().map(|item| item.linked().unwrap().id.clone());
        let ids: Vec<_> = ids
            .map(|id| id.rsplit('#').next().unwrap().to_owned())
            .collect();
        (ids.join(" "), were.len(), ends)
    };
    assert_eq!(settle(last + 1), ("4 3 5".into(), 3, 1));
    assert_eq!(settle(last - 1), ("4 2 3 5".into(), 4, 2));
    assert_eq!(settle(1), ("4 1 2 3 5".into(), 5, 3));
}

/// A terminal's chat is opened once its file is known, which is after the Hub
/// says what the session was started with.
#[test]
fn what_came_before_the_chat_was_opened_is_kept() {
    let conv = engine(&file());
    conv.put_beside("s", vec![from_hub(12, "attached")]);
    open(&conv, "s");
    conv.push("s", vec![user("go")]);
    assert_eq!(seen(&chat(&conv)), ["@github.com/o/r#12", ">go"]);
    conv.forget("s");
    assert!(conv.flush_chats(LONG));
    assert_eq!(seen(&chat(&conv)), ["@github.com/o/r#12", ">go"]);
}

/// Something may be attached to a chat that nobody runs, just before it goes on.
#[test]
fn a_chat_that_goes_on_keeps_its_place_in_its_files() {
    let path = file();
    let conv = engine(&path);
    open(&conv, "s");
    conv.push("s", vec![user("go")]);
    {
        let mut log = conv.logs.get_mut("s").unwrap();
        let saved = log.saved.as_mut().unwrap();
        saved.cursor.get_or_insert_default().from = 7;
        saved.cursor_saved = false;
    }
    assert!(conv.flush_chats(LONG));
    drop(conv);
    let conv = engine(&path);
    let writer = conv.hold_writer();
    conv.put_beside("s", vec![from_hub(12, "attached")]);
    drop(writer);
    open(&conv, "s");
    let log = conv.logs.get("s").unwrap();
    let cursor = log.saved.as_ref().unwrap().cursor.as_ref();
    assert_eq!(cursor.map(|cursor| cursor.from), Some(7));
}

#[test]
fn a_link_stays_behind_the_message_it_is_in() {
    let conv = ConversationStore::new();
    conv.push("s", vec![runs("t1", json!("gh pr create"))]);
    conv.push("s", vec![says("m1", "Hel")]);
    conv.push(
        "s",
        vec![user(PR), result("t1", "https://github.com/o/r/pull/9")],
    );
    assert!(conv.push_before("s", "m1", Vec::new()));
    let said = format!(">{PR}");
    let wanted = [
        "!t1",
        "=t1",
        "@github.com/o/r#9",
        "\"Hel",
        &said,
        "@github.com/o/r#12",
    ];
    assert_eq!(seen(&chat(&conv)), wanted);
}
