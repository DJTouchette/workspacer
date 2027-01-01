//! What a start opens: the chat, or the split, that was open last time, and
//! nothing the user did not open.
use super::split::{Fixture, four};
use super::*;

/// A window of a fresh start, on the settings in `path`.
fn start(cx: &mut TestAppContext, path: &std::path::Path) -> Fixture {
    let mut f = Fixture::idle(cx, 1700., Some(path.to_owned()));
    f.visual.update(|window, _| window.activate_window());
    f
}

/// What the hub lists before anything is open.
fn listed() -> View {
    let mut view = four("a");
    view.sessions.selected = None;
    view
}

fn show(f: &mut Fixture, view: View) -> Vec<String> {
    f.show_view(&f.window.clone(), view);
    f.selects()
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("wks-last-chat-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("native-settings.json")
}

fn archive(view: &mut View, ids: &[&str]) {
    let archived: serde_json::Map<_, _> = ids.iter().map(|id| (id.to_string(), 1.into())).collect();
    let doc = serde_json::json!({"version": 1, "archived": archived});
    let set = wks_native::wire::dto::session_sets::archive_set(&doc);
    view.sessions.set_archive(Some(set.unwrap()));
}

#[gpui::test]
fn a_start_opens_the_last_chat_and_no_other(cx: &mut TestAppContext) {
    let path = scratch("reopens");
    // A first run: nothing was open, so nothing opens and nothing is read.
    let mut f = start(cx, &path);
    let mut view = listed();
    view.sessions
        .set_unseen(super::finished_turns::unseen(1, &["a", "b"]));
    assert!(show(&mut f, view).is_empty());
    assert!(show(&mut f, four("c")).is_empty(), "opened by the user");
    drop(f);

    let mut f = start(cx, &path);
    let mut away = listed();
    away.shell.connected = false;
    assert!(show(&mut f, away).is_empty());
    let mut reading = listed();
    reading.sessions.loading = true;
    assert!(show(&mut f, reading).is_empty());
    assert_eq!(show(&mut f, listed()), ["c"]);
    assert!(show(&mut f, listed()).is_empty(), "asked for once");
    // What is opened next is the last one from then on.
    show(&mut f, four("b"));
    drop(f);
    let mut f = start(cx, &path);
    assert_eq!(show(&mut f, listed()), ["b"]);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[gpui::test]
fn a_last_chat_that_was_archived_stays_closed(cx: &mut TestAppContext) {
    let path = scratch("archived");
    let mut f = start(cx, &path);
    show(&mut f, four("b"));
    drop(f);
    let mut f = start(cx, &path);
    let mut view = listed();
    archive(&mut view, &["b"]);
    assert!(show(&mut f, view).is_empty());
    // Nor does it open when it is taken off the archive later.
    let mut view = listed();
    archive(&mut view, &[]);
    assert!(show(&mut f, view).is_empty());
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// A linked machine's sessions are listed once it answers.
#[gpui::test]
fn a_last_chat_on_a_linked_machine_is_waited_for(cx: &mut TestAppContext) {
    let path = scratch("linked");
    let there = || {
        let mut view = four("a");
        Arc::make_mut(&mut view.sessions.roster).push(Session {
            id: "hub:studio/s1".into(),
            ..Default::default()
        });
        view.sessions.selected = None;
        view
    };
    let mut f = start(cx, &path);
    let mut view = there();
    view.sessions.selected = Some("hub:studio/s1".into());
    show(&mut f, view);
    drop(f);
    let mut f = start(cx, &path);
    assert!(show(&mut f, listed()).is_empty());
    // Its row is kept while the machine is away: nothing could be read.
    let mut away = there();
    let link = |connected| wks_native::topology::federation::Link {
        connected,
        ..Default::default()
    };
    let links = &mut away.topology.peers.links;
    links.insert("studio".into(), link(false));
    assert!(show(&mut f, away.clone()).is_empty());
    away.topology
        .peers
        .links
        .insert("studio".into(), link(true));
    assert_eq!(show(&mut f, away), ["hub:studio/s1"]);
    drop(f);

    // Not once the user is in another chat.
    let mut f = start(cx, &path);
    show(&mut f, listed());
    show(&mut f, four("a"));
    assert!(show(&mut f, there()).is_empty());
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[gpui::test]
fn a_split_left_open_comes_back_in_place_of_the_last_chat(cx: &mut TestAppContext) {
    let path = scratch("split");
    let mut f = start(cx, &path);
    show(&mut f, four("d"));
    show(&mut f, four("a"));
    f.open("b");
    drop(f);
    let mut f = start(cx, &path);
    let selects = show(&mut f, listed());
    assert!(!selects.contains(&"d".to_owned()), "{selects:?}");
    assert_eq!(f.split().unwrap().chats, ["a", "b"]);
    assert!(f.drawn("split"));
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// A window for one session neither opens the last chat nor becomes it.
#[gpui::test]
fn a_window_for_one_session_leaves_the_last_chat_alone(cx: &mut TestAppContext) {
    let path = scratch("session");
    let mut f = start(cx, &path);
    show(&mut f, four("b"));
    drop(f);
    let mut f = start(cx, &path);
    let window = f.window.clone();
    window.update(&mut f.visual, |this, _| this.open_session(Some("c".into())));
    assert_eq!(show(&mut f, listed()), ["c"]);
    show(&mut f, four("c"));
    drop(f);
    let mut f = start(cx, &path);
    assert_eq!(show(&mut f, listed()), ["b"]);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

/// Opening a chat writes that alone: what another copy of the app keeps
/// beside it is not put back to what this one read at its start.
#[gpui::test]
fn opening_a_chat_leaves_another_copys_splits(cx: &mut TestAppContext) {
    let path = scratch("copies");
    let mut first = start(cx, &path);
    show(&mut first, four("a"));
    let mut second = start(cx, &path);
    show(&mut second, four("c"));
    second.open("d");
    show(&mut first, four("b"));
    drop((first, second));
    let mut f = start(cx, &path);
    show(&mut f, listed());
    assert_eq!(f.split().unwrap().chats, ["c", "d"]);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}
