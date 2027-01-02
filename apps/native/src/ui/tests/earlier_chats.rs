//! Session history telling how far the hub is with saving the chats of
//! earlier sessions from their transcripts.
use super::*;
use serde_json::{Value, json};
use std::time::Duration;
use wks_native::kernel::methods;
use wks_native::requests::SessionsRequest;

fn status(summary: &str, running: bool, failed: Vec<Value>) -> Value {
    json!({"running": running, "saved": 3, "gone": 0, "waiting": 0, "failed": failed,
        "problem": null, "summary": summary})
}

fn opened(
    cx: &mut TestAppContext,
    allowed: &[&str],
) -> (
    Entity<Workspace>,
    VisualTestContext,
    tokio::sync::mpsc::Receiver<Command>,
) {
    let (workspace, mut visual, commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            let mut view = View::default();
            view.shell.connected = true;
            view.shell.methods = Some(Arc::new(
                allowed.iter().map(|name| (*name).to_owned()).collect(),
            ));
            this.update_view(Arc::new(view), window, cx);
            this.open_feature(Screen::Recent, window, cx);
        })
    });
    (workspace, visual, commands)
}

/// The looks asked for: `true` for "again now".
fn looks(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Vec<bool> {
    effects(commands)
        .into_iter()
        .filter_map(|command| match command {
            Command::Request(ContextRequest::Sessions(SessionsRequest::ChatImport { again })) => {
                Some(again)
            }
            _ => None,
        })
        .collect()
}

fn answer(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    number: u64,
    value: Value,
) {
    let asked = ContextRequest::Sessions(SessionsRequest::ChatImport { again: false });
    request_state(workspace, visual, asked, number, value);
}

fn wait(visual: &mut VisualTestContext) {
    visual.executor().advance_clock(Duration::from_secs(4));
    visual.run_until_parked();
}

const BOTH: [&str; 3] = [
    methods::SESSIONS_HISTORY,
    methods::SESSIONS_CHAT_IMPORT,
    methods::SESSIONS_IMPORT_CHATS,
];

#[gpui::test]
fn history_follows_the_chats_being_saved_until_they_are(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands) = opened(cx, &BOTH);
    assert_eq!(looks(&mut commands), [false]);
    let going = status("3 done, 4 to go.", true, vec![]);
    answer(&workspace, &mut visual, 1, going);
    assert!(visual.debug_bounds("history-chat-import").is_some());
    assert!(visual.debug_bounds("history-chat-import-again").is_none());
    wait(&mut visual);
    assert_eq!(looks(&mut commands), [false]);
    let done = status("The chats of 7 sessions are saved.", false, vec![]);
    answer(&workspace, &mut visual, 2, done);
    wait(&mut visual);
    assert!(looks(&mut commands).is_empty());
}

#[gpui::test]
fn what_could_not_be_read_is_tried_again_by_hand(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands) = opened(cx, &BOTH);
    let failed = json!({"session_id": "a", "title": "Fix it", "why": "permission denied"});
    let failed = status("1 session could not be read.", false, vec![failed]);
    answer(&workspace, &mut visual, 1, failed);
    let _ = looks(&mut commands);
    click(&mut visual, "history-chat-import-again");
    assert_eq!(looks(&mut commands), [true]);
}

#[gpui::test]
fn a_view_only_link_sees_it_and_an_older_hub_is_not_asked(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands) = opened(cx, &BOTH[..2]);
    assert_eq!(looks(&mut commands), [false]);
    let done = status("The chats of 7 sessions are saved.", false, vec![]);
    answer(&workspace, &mut visual, 1, done);
    assert!(visual.debug_bounds("history-chat-import").is_some());
    assert!(visual.debug_bounds("history-chat-import-again").is_none());
    let (_, _, mut commands) = opened(cx, &BOTH[..1]);
    assert!(looks(&mut commands).is_empty());
}
