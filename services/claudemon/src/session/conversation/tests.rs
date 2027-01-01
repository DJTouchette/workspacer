use super::tail::{
    needs_tail_pass, order_for_pass, stopped_drain_finished, tail_catching_up, tail_one, tail_pass,
    Search, MAX_TAIL_READ_BYTES, STOPPED_DRAIN_SECS, STOPPED_MAX_DRAIN_SECS,
};
use super::tasks::parse_created_task_id;
use super::*;
use crate::session::state::{PlanStatus, SessionState, Transport};
use crate::session::transcript::path_is_allowed;
use crate::session::{SessionMode, SessionStore};
use serde_json::json;

/// A transcript laid out the way Claude Code writes one, under a directory
/// `path_is_allowed` accepts by shape (`<…>/.claude/projects/<proj>/`).
/// A scratch directory removed when dropped (no per-run debris in /tmp).
pub(crate) struct Scratch(pub std::path::PathBuf);
impl Scratch {
    pub(crate) fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("claudemon-replay-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn transcript_fixture(rows: &[Value]) -> (Scratch, String) {
    let dir = Scratch::new();
    let project = dir.0.join(".claude/projects/-work");
    std::fs::create_dir_all(&project).unwrap();
    let path = project.join("resumable.jsonl");
    let body: String = rows.iter().map(|row| format!("{row}\n")).collect();
    std::fs::write(&path, body).unwrap();
    (dir, path.to_string_lossy().into_owned())
}

pub(crate) fn two_turn_rows() -> Vec<Value> {
    vec![
        json!({"type":"user","message":{"role":"user","content":"pick this up later"},"timestamp":"2026-10-07T10:00:00Z"}),
        json!({"type":"assistant","message":{"id":"m1","role":"assistant","model":"claude-sonnet-4-6","content":[{"type":"text","text":"Noted where we left off."}]},"timestamp":"2026-10-07T10:00:05Z"}),
    ]
}

/// Everything that enters a log loses the launch preamble: a resume or
/// fork seed and a live tail alike (the user's own echo is untouched).
#[test]
fn pushed_user_messages_lose_the_recorded_launch_preamble() {
    let conv = ConversationStore::new();
    let preamble = "Role note.\n\nDoctrine with a gap.";
    conv.set_launch_preambles(
        "s1",
        Preambles {
            exact: vec![preamble.into()],
            origins: vec![],
        },
    );
    let user = |text: String| ConversationItem::UserMessage {
        text,
        uuid: None,
        receipt_uuid: None,
        message_id: None,
        timestamp: None,
    };
    conv.push(
        "s1",
        vec![
            user(format!("{preamble}\n\nsay hi")),
            user("Role note. is how I start".into()),
        ],
    );
    let (_, items) = conv.snapshot("s1").unwrap();
    let texts: Vec<_> = items
        .iter()
        .map(|item| match item {
            ConversationItem::UserMessage { text, .. } => text.as_str(),
            _ => "",
        })
        .collect();
    assert_eq!(texts, ["say hi", "Role note. is how I start"]);
    conv.forget("s1");
    assert!(conv.launch_preambles("s1").is_none());
}

#[tokio::test]
async fn replay_transcript_rebuilds_the_timeline_and_refuses_foreign_paths() {
    let (_dir, path) = transcript_fixture(&two_turn_rows());
    let items = replay_transcript(&path).await.unwrap();
    let text = serde_json::to_string(&items).unwrap();
    assert!(text.contains("pick this up later"));
    assert!(text.contains("Noted where we left off."));
    let outside = Scratch::new();
    let foreign = outside.0.join("notes.jsonl");
    std::fs::write(&foreign, format!("{}\n", two_turn_rows()[0])).unwrap();
    let refused = replay_transcript(&foreign.to_string_lossy()).await;
    assert_eq!(
        refused.unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
}

#[tokio::test]
async fn replay_transcript_is_cached_until_the_file_changes() {
    let (_dir, path) = transcript_fixture(&two_turn_rows());
    let first = serde_json::to_string(&replay_transcript(&path).await.unwrap()).unwrap();
    // Same length and mtime: the cached replay answers, not a re-read.
    let stamp = std::fs::metadata(&path).unwrap().modified().unwrap();
    let body = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, body.replace("later", "LATER")).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    let cached = serde_json::to_string(&replay_transcript(&path).await.unwrap()).unwrap();
    assert_eq!(cached, first);
    // Growth is a new key.
    let more = json!({"type":"user","message":{"role":"user","content":"one more thing"},"timestamp":"2026-10-07T10:01:00Z"});
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    std::io::Write::write_all(&mut file, format!("{more}\n").as_bytes()).unwrap();
    drop(file);
    let grown = serde_json::to_string(&replay_transcript(&path).await.unwrap()).unwrap();
    assert!(grown.contains("one more thing"));
    assert!(grown.contains("pick this up LATER"));
}

#[tokio::test]
async fn a_cached_replay_is_shared_not_copied() {
    let (_dir, path) = transcript_fixture(&two_turn_rows());
    let first = replay_transcript_shared(&path).await.unwrap();
    let again = replay_transcript_shared(&path).await.unwrap();
    assert!(Arc::ptr_eq(&first.items, &again.items));
    // The owned form is a copy of the same items.
    assert_eq!(
        serde_json::to_string(&replay_transcript(&path).await.unwrap()).unwrap(),
        serde_json::to_string(first.items.as_ref()).unwrap()
    );
}

#[test]
fn the_replay_cache_drops_the_least_recently_read_past_either_bound() {
    use super::replay::{trim_replays, CachedReplay, MAX_CACHED_REPLAYS, MAX_CACHED_REPLAY_BYTES};
    let entry = |name: usize, bytes: u64| CachedReplay {
        key: (name.to_string(), bytes, std::time::UNIX_EPOCH),
        bytes,
        replay: Default::default(),
    };
    let names = |cache: &std::collections::VecDeque<CachedReplay>| -> Vec<String> {
        cache.iter().map(|cached| cached.key.0.clone()).collect()
    };
    // By count: the oldest go.
    let mut cache: std::collections::VecDeque<_> =
        (0..MAX_CACHED_REPLAYS + 2).map(|n| entry(n, 1)).collect();
    trim_replays(&mut cache);
    assert_eq!(cache.len(), MAX_CACHED_REPLAYS);
    assert_eq!(names(&cache)[0], "2");
    // By bytes: three half-budget tails do not fit, two do.
    let mut cache: std::collections::VecDeque<_> = (0..3)
        .map(|n| entry(n, MAX_CACHED_REPLAY_BYTES / 2))
        .collect();
    trim_replays(&mut cache);
    assert_eq!(names(&cache), ["1", "2"]);
    // One entry over the budget on its own is still kept: it was just read.
    let mut cache: std::collections::VecDeque<_> =
        [entry(0, 1), entry(1, MAX_CACHED_REPLAY_BYTES + 1)].into();
    trim_replays(&mut cache);
    assert_eq!(names(&cache), ["1"]);
}

/// A stopped session's view reads its replay in place. Every answer must be
/// the one a store holding the same items gives: clients page and resync by
/// these sequences.
#[test]
fn a_replayed_log_answers_like_a_store_holding_the_same_items() {
    let preamble = "Role note.";
    let preambles = Preambles {
        exact: vec![preamble.into()],
        origins: vec![],
    };
    let items: Vec<ConversationItem> = (0..7)
        .map(|n| ConversationItem::UserMessage {
            text: if n % 3 == 0 {
                format!("{preamble}\n\nask {n}")
            } else {
                format!("ask {n}")
            },
            uuid: None,
            receipt_uuid: None,
            // One without a name gets a different one in each.
            message_id: Some(format!("m{n}")),
            timestamp: None,
        })
        .collect();
    let store = ConversationStore::new();
    store.set_launch_preambles("s1", preambles.clone());
    store.push("s1", items.clone());
    let log = ReplayedLog::new(Arc::new(items), preambles);
    let text = |items: &[ConversationItem]| serde_json::to_string(items).unwrap();
    let cursors = || std::iter::once(None).chain((0..10).map(Some));
    for since in cursors() {
        for before in cursors() {
            for limit in [None, Some(1), Some(3), Some(100)] {
                let want = store.snapshot_window("s1", since, before, limit).unwrap();
                let got = log.snapshot_window("s1", since, before, limit);
                assert_eq!(
                    (
                        got.seq,
                        got.first_seq,
                        got.window_first_seq,
                        text(&got.items)
                    ),
                    (
                        want.seq,
                        want.first_seq,
                        want.window_first_seq,
                        text(&want.items)
                    ),
                    "since {since:?} before {before:?} limit {limit:?}"
                );
            }
        }
    }
    let (seq, all) = log.snapshot("s1");
    let (want_seq, want_all) = store.snapshot("s1").unwrap();
    assert_eq!((seq, text(&all)), (want_seq, text(&want_all)));
    assert!(!text(&all).contains(preamble), "preambles are taken off");
    assert_eq!(
        serde_json::to_string(&log.summary_source("s1")).unwrap(),
        serde_json::to_string(&store.summary_source("s1").unwrap()).unwrap()
    );
}

#[test]
fn stopped_backlog_drain_has_a_deadline_even_if_its_file_never_recovers() {
    assert!(!stopped_drain_finished(STOPPED_DRAIN_SECS, false));
    assert!(stopped_drain_finished(STOPPED_DRAIN_SECS + 1, false));
    assert!(!stopped_drain_finished(STOPPED_DRAIN_SECS + 1, true));
    assert!(stopped_drain_finished(STOPPED_MAX_DRAIN_SECS + 1, true));
}

#[test]
fn drained_stopped_sessions_without_a_log_are_skipped_before_any_io() {
    let now = time::OffsetDateTime::now_utc();
    let mut state = SessionState::new("s".into(), None);
    let unexpected = || panic!("a live session needs no log lookup");
    assert!(needs_tail_pass(&state, now, unexpected));
    state.mode = SessionMode::Stopped;
    state.updated_at = now - time::Duration::seconds(STOPPED_DRAIN_SECS);
    assert!(needs_tail_pass(&state, now, unexpected));
    state.updated_at = now - time::Duration::seconds(STOPPED_DRAIN_SECS + 1);
    assert!(!needs_tail_pass(&state, now, || false));
    assert!(
        needs_tail_pass(&state, now, || true),
        "its log must still be forgotten"
    );

    let store = SessionStore::new();
    store.register_managed("live", "/project", "claude");
    assert_eq!(store.list_where(|s| s.session_id == "live").len(), 1);
    assert!(store.list_where(|_| false).is_empty());
}

/// A transcript many reads long (a resumed PTY session's whole history) is
/// read to its end in one pass, in order, and its plan is the last one in the
/// file: nothing is skipped to get there.
#[tokio::test]
async fn a_pass_keeps_reading_a_transcript_that_is_behind() {
    let dir = crate::testtmp::dir().join(format!("tail-catch-up-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    super::super::transcript::allow_root(&dir);
    let path = dir.join("long.jsonl");
    let row = |content: &str| {
        json!({ "type": "user", "message": { "role": "user", "content": content } }).to_string()
            + "\n"
    };
    let todo = |content: &str| {
        json!({ "type": "assistant", "message": { "role": "assistant", "content": [{
            "type": "tool_use", "id": format!("todo-{content}"), "name": "TodoWrite",
            "input": { "todos": [{ "content": content, "status": "pending", "activeForm": content }] },
        }] } })
        .to_string()
            + "\n"
    };
    let filler = "y".repeat(40 * 1024);
    let rows = 4 * MAX_TAIL_READ_BYTES as usize / filler.len();
    let mut body = todo("first plan");
    for at in 0..rows {
        body += &row(&format!("{at} {filler}"));
    }
    body += &todo("last plan");
    body += &row("the end");
    assert!(body.len() as u64 > 3 * MAX_TAIL_READ_BYTES);
    std::fs::write(&path, &body).unwrap();

    let store = SessionStore::new();
    store.register_managed("long", "/project", "claude");
    let conv = ConversationStore::new();
    let path = path.to_string_lossy().to_string();

    // With no time to spare a pass is one bounded read, as before.
    tail_catching_up(&store, &conv, "long", &path, std::time::Instant::now())
        .await
        .unwrap();
    assert_eq!(conv.logs.get("long").unwrap().offset, MAX_TAIL_READ_BYTES);
    assert!(conv.logs.get("long").unwrap().main_backlog);

    tail_catching_up(
        &store,
        &conv,
        "long",
        &path,
        std::time::Instant::now() + std::time::Duration::from_secs(30),
    )
    .await
    .unwrap();
    let log = conv.logs.get("long").unwrap();
    assert!(!log.main_backlog, "read to the end in the one pass");
    assert_eq!(log.offset, body.len() as u64);
    drop(log);
    let (_, items) = conv.snapshot("long").unwrap();
    let users: Vec<&str> = items
        .iter()
        .filter_map(|item| match item {
            ConversationItem::UserMessage { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(users.len(), rows + 1);
    assert!(users[0].starts_with("0 ") && users[rows - 1].starts_with(&format!("{} ", rows - 1)));
    assert_eq!(users[rows], "the end");
    let plan = store.get("long").unwrap().plan.expect("a plan was folded");
    let plan = serde_json::to_string(&plan).unwrap();
    assert!(
        plan.contains("last plan") && !plan.contains("first plan"),
        "the plan is the file's last: {plan}"
    );
}

#[tokio::test]
async fn bounded_tail_reads_preserve_split_rows_and_make_incremental_progress() {
    let dir = crate::testtmp::dir().join(format!("tail-budget-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    super::super::transcript::allow_root(&dir);
    let path = dir.join("large.jsonl");
    let text = "x".repeat(MAX_TAIL_READ_BYTES as usize + 73);
    let row = |content: &str| {
        json!({ "type": "user", "message": { "role": "user", "content": content } }).to_string()
            + "\n"
    };
    std::fs::write(&path, row(&text) + &row("last")).unwrap();
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    let mut deltas = conv.subscribe();
    tail_one(&store, &conv, "large", &path.to_string_lossy())
        .await
        .unwrap();
    assert_eq!(conv.logs.get("large").unwrap().offset, MAX_TAIL_READ_BYTES);
    assert!(conv.logs.get("large").unwrap().main_backlog);
    assert!(deltas.try_recv().unwrap().reset);
    assert!(
        conv.snapshot("large").unwrap().1.is_empty(),
        "split JSON row is carried, not parsed prematurely"
    );
    tail_one(&store, &conv, "large", &path.to_string_lossy())
        .await
        .unwrap();
    assert!(!conv.logs.get("large").unwrap().main_backlog);
    let delta = deltas.try_recv().unwrap();
    assert!(!delta.reset);
    assert_eq!(delta.seq, 2);
    assert!(
        matches!(&delta.items[0], ConversationItem::UserMessage { text: got, .. } if got == &text)
    );
    assert!(
        matches!(&delta.items[1], ConversationItem::UserMessage { text, .. } if text == "last")
    );
    tail_one(&store, &conv, "large", &path.to_string_lossy())
        .await
        .unwrap();
    assert!(
        deltas.try_recv().is_err(),
        "unchanged file emits no duplicates"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

/// Finished children beside the parent transcript at `path`, `rows` assistant
/// rows each, every one carrying usage.
fn children_beside(path: &str, children: usize, rows: usize) {
    let dir = std::path::PathBuf::from(path.strip_suffix(".jsonl").unwrap()).join("subagents");
    std::fs::create_dir_all(&dir).unwrap();
    for child in 0..children {
        let body: String = (0..rows)
            .map(|row| {
                json!({"type":"assistant","isSidechain":true,"timestamp":"2026-10-07T10:00:03Z",
                    "message":{"id":format!("c{child}-{row}"),"role":"assistant","model":"claude-sonnet-4-6",
                        "usage":{"input_tokens":1000,"output_tokens":10},
                        "content":[{"type":"text","text":"child narration"}]}})
                .to_string()
                    + "\n"
            })
            .collect();
        std::fs::write(dir.join(format!("agent-a{child}.jsonl")), body).unwrap();
    }
}

/// One tail of `path` into `id`'s live log.
pub(crate) async fn tail_once(
    store: &SessionStore,
    conv: &ConversationStore,
    id: &str,
    path: &str,
) {
    tail_one(store, conv, id, path).await.unwrap();
}

/// `passes` tail passes over one session, as the tail loop runs them.
async fn tail_passes(
    store: &SessionStore,
    conv: &ConversationStore,
    state: &SessionState,
    passes: usize,
) {
    for _ in 0..passes {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        tail_pass(store, conv, vec![state.clone()], deadline, 0).await;
    }
}

fn said(items: &[ConversationItem]) -> Vec<&str> {
    items
        .iter()
        .filter_map(|item| match item {
            ConversationItem::UserMessage { text, .. }
            | ConversationItem::AssistantText { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// Finished children hold thousands of usage rows. None may enter the parent's
/// log: they buried its messages in the newest page and, past the cap, evicted
/// them. What the children cost is counted from their files, as before.
#[tokio::test]
async fn finished_children_leave_a_resumed_chat_and_a_tailed_one_alone() {
    const ROWS: usize = MAX_CONVERSATION_ITEMS / 2;
    let expected = ["pick this up later", "Noted where we left off."];
    for transport in [Transport::Stream, Transport::Pty] {
        let (_dir, path) = transcript_fixture(&two_turn_rows());
        children_beside(&path, 3, ROWS);
        let (store, conv) = (SessionStore::new(), ConversationStore::new());
        let mut state = store.register_managed("parent", "/work", "claude");
        state.transport = transport.clone();
        state.transcript_path = Some(path.clone());
        let mut deltas = conv.subscribe();
        if transport == Transport::Stream {
            // What a resume seeds; the driver narrates the rest.
            conv.push("parent", replay_transcript(&path).await.unwrap());
        }
        tail_passes(&store, &conv, &state, 8).await;
        let window = conv
            .snapshot_window("parent", None, None, Some(50))
            .unwrap();
        assert_eq!(said(&window.items), expected, "{transport:?}");
        assert!(!conv.history_truncated("parent"), "{transport:?}");
        // A live reader gets the parent's own rows and nothing after them.
        assert_eq!(said(&deltas.try_recv().unwrap().items), expected);
        assert!(deltas.try_recv().is_err(), "{transport:?}");

        let spent = crate::session::usage::usage_for_path(Some(&path)).cost_usd;
        let owed = (3 * ROWS) as f64 * (1000.0 * 3.0 + 10.0 * 15.0) / 1e6;
        assert!((spent - owed).abs() < 1e-6, "{spent} is not {owed}");
    }
}

/// Children that report while the parent has no log yet: nothing but usage
/// arrives. The parent still counts as having no conversation, so a resume
/// seeds its history and a read replays it, whichever comes first.
#[tokio::test]
async fn child_usage_alone_is_no_conversation() {
    let (_dir, path) = transcript_fixture(&two_turn_rows());
    children_beside(&path, 1, 3);
    let (store, conv) = (SessionStore::new(), ConversationStore::new());
    let mut state = store.register_managed("parent", "/work", "claude");
    state.transport = Transport::Stream;
    state.transcript_path = Some(path.clone());
    let mut deltas = conv.subscribe();
    tail_passes(&store, &conv, &state, 2).await;
    assert!(!conv.has_conversation("parent"));
    assert_eq!(conv.seq("parent"), 0);
    assert!(deltas.try_recv().is_err());
    // The first thing the log holds is still announced as its beginning.
    conv.push("parent", replay_transcript(&path).await.unwrap());
    assert!(deltas.try_recv().unwrap().reset);
}

#[test]
fn summary_tracks_eviction_without_mistaking_coalescing_for_history_loss() {
    let conv = ConversationStore::new();
    for _ in 0..5 {
        conv.push(
            "stream",
            vec![ConversationItem::AssistantText {
                text: "chunk".into(),
                message_id: None,
                timestamp: None,
            }],
        );
    }
    let source = serde_json::to_value(conv.summary_source("stream").unwrap()).unwrap();
    assert_eq!(source["headTruncated"], false);
    conv.push(
        "retained",
        (0..MAX_CONVERSATION_ITEMS + 1)
            .map(|_| ConversationItem::UserMessage {
                text: "task".into(),
                uuid: None,
                receipt_uuid: None,
                message_id: None,
                timestamp: None,
            })
            .collect(),
    );
    let source = serde_json::to_value(conv.summary_source("retained").unwrap()).unwrap();
    assert_eq!(source["headTruncated"], true);
    conv.logs.get_mut("retained").unwrap().reset_log();
    let source = serde_json::to_value(conv.summary_source("retained").unwrap()).unwrap();
    assert_eq!(source["headTruncated"], false);
}

#[test]
fn push_then_forget_reclaims_the_log() {
    let conv = ConversationStore::new();
    conv.push(
        "s1",
        vec![ConversationItem::AssistantText {
            text: "hi".into(),
            message_id: None,
            timestamp: None,
        }],
    );
    assert!(conv.snapshot("s1").is_some(), "log present after push");
    conv.forget("s1");
    assert!(conv.snapshot("s1").is_none(), "log reclaimed after forget");
    // The next push after forget starts a fresh log that resets late joiners.
    conv.push(
        "s1",
        vec![ConversationItem::AssistantText {
            text: "again".into(),
            message_id: None,
            timestamp: None,
        }],
    );
    assert_eq!(conv.snapshot("s1").map(|(seq, _)| seq), Some(1));
}

#[tokio::test]
async fn a_transcript_outside_every_root_is_never_tailed() {
    // A forged hook can set `transcript_path` to any JSONL-shaped file on
    // disk. The tailer would otherwise stream it, line by line, out through
    // /conversation for as long as the session lives — so the containment
    // has to sit here too, not only on the one-shot /transcript read.
    let dir = std::env::temp_dir().join(format!(
        "wks-tail-outside-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("someone-elses.jsonl");
    std::fs::write(
        &file,
        serde_json::to_string(&json!({
            "type": "assistant",
            "message": { "role": "assistant", "content": "secret" }
        }))
        .unwrap()
            + "\n",
    )
    .unwrap();
    let path = file.to_string_lossy().into_owned();

    if path_is_allowed(&file) {
        // No home dir and no registered roots: nothing to confine to.
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }

    let store = SessionStore::new();
    let conv = ConversationStore::new();
    let err = tail_one(&store, &conv, "s1", &path)
        .await
        .expect_err("out-of-root transcript must be refused");
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    let mut state = store.register_managed("s1", "/work", "claude");
    state.transcript_path = Some(path.clone());
    tail_passes(&store, &conv, &state, 1).await;
    assert!(
        conv.snapshot("s1").is_none(),
        "not one item from a file outside every root"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn push_bounds_the_in_memory_log() {
    // Push well past the cap in one go; the log must retain exactly
    // MAX_CONVERSATION_ITEMS (newest), while seq still counts the true total.
    let conv = ConversationStore::new();
    let over = MAX_CONVERSATION_ITEMS + 250;
    let items: Vec<_> = (0..over)
        .map(|i| ConversationItem::AssistantText {
            text: format!("m{i}"),
            message_id: None,
            timestamp: None,
        })
        .collect();
    conv.push("s", items);

    let (seq, kept) = conv.snapshot("s").unwrap();
    assert_eq!(seq, over as u64, "seq counts every item ever pushed");
    assert_eq!(
        kept.len(),
        MAX_CONVERSATION_ITEMS,
        "in-memory log is bounded"
    );
    // The newest item is retained; the oldest were front-dropped.
    match kept.last().unwrap() {
        ConversationItem::AssistantText { text, .. } => {
            assert_eq!(text, &format!("m{}", over - 1), "newest kept");
        }
        other => panic!("expected AssistantText, got {other:?}"),
    }
    match kept.first().unwrap() {
        ConversationItem::AssistantText { text, .. } => {
            assert_eq!(
                text,
                &format!("m{}", over - MAX_CONVERSATION_ITEMS),
                "oldest surviving item is exactly cap back from the newest"
            );
        }
        other => panic!("expected AssistantText, got {other:?}"),
    }
}

#[test]
fn user_text_row_yields_user_message() {
    let row = json!({
        "type": "user",
        "timestamp": "2026-06-12T10:00:00Z",
        "message": { "role": "user", "content": "hello there" }
    });
    let items = items_from_row(&row, ApiErrorMarking::Tailer);
    assert_eq!(items.len(), 1);
    match &items[0] {
        ConversationItem::UserMessage {
            text, timestamp, ..
        } => {
            assert_eq!(text, "hello there");
            assert_eq!(timestamp.as_deref(), Some("2026-06-12T10:00:00Z"));
        }
        other => panic!("expected UserMessage, got {other:?}"),
    }
}

#[test]
fn injected_meta_user_rows_are_dropped() {
    // A workflow task-notification (and other injected blocks) is transcript
    // plumbing, not a user message — it must not surface as a UserMessage.
    for content in [
        "<task-notification>\n<status>completed</status>\n</task-notification>",
        "<system-reminder>be nice</system-reminder>",
        "<local-command-caveat>Caveat: generated while running local commands</local-command-caveat>",
    ] {
        let row = json!({
            "type": "user",
            "message": { "role": "user", "content": content }
        });
        assert!(
            items_from_row(&row, ApiErrorMarking::Tailer).is_empty(),
            "expected {content:?} to be filtered out"
        );
    }
}

#[test]
fn slash_command_echo_becomes_command_item() {
    // The classic PTY shape: name/message/args triple, args populated.
    let row = json!({
        "type": "user",
        "timestamp": "2026-07-14T10:00:00Z",
        "message": { "role": "user", "content":
            "<command-name>/btw</command-name>\n            <command-message>btw</command-message>\n            <command-args>is this ready?</command-args>" }
    });
    let items = items_from_row(&row, ApiErrorMarking::Tailer);
    assert_eq!(items.len(), 1);
    match &items[0] {
        ConversationItem::SlashCommand {
            name,
            args,
            timestamp,
        } => {
            assert_eq!(name, "btw");
            assert_eq!(args.as_deref(), Some("is this ready?"));
            assert_eq!(timestamp.as_deref(), Some("2026-07-14T10:00:00Z"));
        }
        other => panic!("expected SlashCommand, got {other:?}"),
    }
}

#[test]
fn slash_command_echo_reversed_order_no_args() {
    // The stream-transport custom-command shape: message before name, no
    // args tag at all.
    let row = json!({
        "type": "user",
        "message": { "role": "user", "content":
            "<command-message>pingtest</command-message>\n<command-name>/pingtest</command-name>" }
    });
    let items = items_from_row(&row, ApiErrorMarking::Tailer);
    assert_eq!(items.len(), 1);
    match &items[0] {
        ConversationItem::SlashCommand { name, args, .. } => {
            assert_eq!(name, "pingtest");
            assert!(args.is_none());
        }
        other => panic!("expected SlashCommand, got {other:?}"),
    }
}

#[test]
fn mcp_prompt_echoes_read_as_one_command_name_and_hide_the_expansion() {
    // Transcript rows CLI 2.1.332 wrote for an MCP server `demo` (captured
    // live). Success: the echo names the invoked name, then the expanded
    // prompt body follows as an `isMeta` row.
    let ok = [
        json!({ "type": "user", "timestamp": "2026-11-29T03:30:27Z", "message": { "role": "user", "content":
            "<command-message>mcp__demo__greet</command-message>\n<command-name>/mcp__demo__greet</command-name>\n<command-args>Bob cheerful</command-args>" } }),
        json!({ "type": "user", "isMeta": true, "message": { "role": "user", "content":
            [{ "type": "text", "text": "PROMPT BODY for greet args={\"who\":\"Bob\",\"tone\":\"cheerful\"}" }] } }),
    ];
    let items: Vec<_> = ok
        .iter()
        .flat_map(|r| items_from_row(r, ApiErrorMarking::Tailer))
        .collect();
    assert_eq!(items.len(), 1, "{items:?}");
    assert!(matches!(
        &items[0],
        ConversationItem::SlashCommand { name, args, .. }
            if name == "mcp__demo__greet" && args.as_deref() == Some("Bob cheerful")
    ));
    // Failure: the echo names the prompt's DISPLAY name, and the error
    // rides a `local_command` row.
    let failed = [
        json!({ "type": "user", "message": { "role": "user", "content":
            "<command-name>/demo:review-pr (MCP)</command-name>\n            <command-message>demo:review-pr (MCP)</command-message>\n            <command-args></command-args>" } }),
        json!({ "type": "system", "subtype": "local_command", "isMeta": false, "content":
            "<local-command-stderr>ProtocolError: Missing required argument: pr</local-command-stderr>" }),
    ];
    let items: Vec<_> = failed
        .iter()
        .flat_map(|r| items_from_row(r, ApiErrorMarking::Tailer))
        .collect();
    assert_eq!(items.len(), 2, "{items:?}");
    assert!(matches!(
        &items[0],
        ConversationItem::SlashCommand { name, args: None, .. } if name == "mcp__demo__review-pr"
    ));
    assert!(matches!(
        &items[1],
        ConversationItem::CommandOutput { output, is_error: true, .. }
            if output == "ProtocolError: Missing required argument: pr"
    ));
}

#[test]
fn local_command_stdout_user_row_becomes_output_item_ansi_stripped() {
    let row = json!({
        "type": "user",
        "message": { "role": "user", "content":
            "<local-command-stdout>Set model to \u{1b}[1mOpus 4.8\u{1b}[22m and saved</local-command-stdout>" }
    });
    let items = items_from_row(&row, ApiErrorMarking::Tailer);
    assert_eq!(items.len(), 1);
    match &items[0] {
        ConversationItem::CommandOutput {
            output, is_error, ..
        } => {
            assert_eq!(output, "Set model to Opus 4.8 and saved");
            assert!(!is_error);
        }
        other => panic!("expected CommandOutput, got {other:?}"),
    }
}

#[test]
fn system_local_command_rows_parse_without_message_envelope() {
    // Newer CLIs write both the invocation echo and the output as
    // `system` rows with a top-level `content` string.
    let echo = json!({
        "type": "system",
        "subtype": "local_command",
        "content": "<command-name>/context</command-name>\n            <command-message>context</command-message>\n            <command-args></command-args>",
        "timestamp": "2026-07-14T10:00:01Z"
    });
    let items = items_from_row(&echo, ApiErrorMarking::Tailer);
    assert_eq!(items.len(), 1);
    assert!(matches!(
        &items[0],
        ConversationItem::SlashCommand { name, args, .. }
            if name == "context" && args.is_none()
    ));

    let stdout = json!({
        "type": "system",
        "subtype": "local_command",
        "content": "<local-command-stdout>## Context Usage\n\n**Tokens:** 24.5k</local-command-stdout>"
    });
    let items = items_from_row(&stdout, ApiErrorMarking::Tailer);
    assert_eq!(items.len(), 1);
    assert!(matches!(
        &items[0],
        ConversationItem::CommandOutput { output, is_error: false, .. }
            if output.starts_with("## Context Usage")
    ));

    // Other system subtypes stay ignored.
    let other = json!({ "type": "system", "subtype": "stop_hook_summary" });
    assert!(items_from_row(&other, ApiErrorMarking::Tailer).is_empty());
}

#[test]
fn injected_meta_block_filtered_but_real_text_kept() {
    // A user row carrying both a reminder block and real text keeps only the
    // real text.
    let row = json!({
        "type": "user",
        "message": { "role": "user", "content": [
            { "type": "text", "text": "<system-reminder>noise</system-reminder>" },
            { "type": "text", "text": "actually do this" }
        ]}
    });
    let items = items_from_row(&row, ApiErrorMarking::Tailer);
    assert_eq!(items.len(), 1);
    match &items[0] {
        ConversationItem::UserMessage { text, .. } => assert_eq!(text, "actually do this"),
        other => panic!("expected UserMessage, got {other:?}"),
    }
}

#[test]
fn tool_result_rows_are_results_not_user_messages() {
    let row = json!({
        "type": "user",
        "message": { "role": "user", "content": [
            { "type": "tool_result", "tool_use_id": "tu_1", "content": "42 lines", "is_error": false }
        ]}
    });
    let items = items_from_row(&row, ApiErrorMarking::Tailer);
    assert_eq!(items.len(), 1);
    match &items[0] {
        ConversationItem::ToolResult {
            tool_use_id,
            content,
            is_error,
            ..
        } => {
            assert_eq!(tool_use_id, "tu_1");
            assert_eq!(content, "42 lines");
            assert!(!is_error);
        }
        other => panic!("expected ToolResult, got {other:?}"),
    }
}

#[test]
fn assistant_row_interlaces_usage_text_and_tool_use() {
    let row = json!({
        "type": "assistant",
        "timestamp": "2026-06-12T10:00:01Z",
        "message": {
            "role": "assistant",
            "id": "msg_1",
            "model": "claude-fable-5",
            "usage": { "input_tokens": 10, "output_tokens": 5 },
            "content": [
                { "type": "thinking", "thinking": "hmm" },
                { "type": "text", "text": "I'll read the file." },
                { "type": "tool_use", "id": "tu_2", "name": "Read", "input": { "file_path": "/a.rs" } }
            ]
        }
    });
    let items = items_from_row(&row, ApiErrorMarking::Tailer);
    assert_eq!(
        items.len(),
        3,
        "reasoning + text + tool_use (thinking is its own item, usage is none)"
    );
    assert!(
        matches!(&items[0], ConversationItem::Reasoning { item_id, text, .. } if item_id == "msg_1" && text == "hmm")
    );
    assert!(
        matches!(&items[1], ConversationItem::AssistantText { text, .. } if text == "I'll read the file.")
    );
    assert!(
        matches!(&items[2], ConversationItem::ToolUse { id, name, .. } if id == "tu_2" && name == "Read")
    );
}

#[test]
fn api_error_row_gets_the_shared_agent_error_marker() {
    // PTY transport: no AgentUpdate::Error exists (that's the stream/
    // managed-provider path in providers/mod.rs), so the transcript row's
    // own `isApiErrorMessage` is the only signal. Without marking it, this
    // is indistinguishable from an ordinary reply to workerFailure.ts.
    let row = json!({
        "type": "assistant",
        "isApiErrorMessage": true,
        "message": {
            "role": "assistant",
            "content": [{ "type": "text", "text": "Credit balance is too low." }]
        }
    });
    let items = items_from_row(&row, ApiErrorMarking::Tailer);
    assert_eq!(items.len(), 1);
    match &items[0] {
        ConversationItem::AssistantText { text, .. } => {
            assert_eq!(text, "⚠️ Error: Credit balance is too low.\n");
        }
        other => panic!("expected AssistantText, got {other:?}"),
    }
}

#[tokio::test]
async fn the_tailer_marks_api_errors_only_where_no_driver_does() {
    // ITEM 5 of the credit-balance review: `spawn_tailer` tails ANY session
    // with a transcript path, so marking api-error rows unconditionally made
    // the tailer a SECOND producer of the agent-error marker on managed
    // sessions, whose driver already emits one (providers/mod.rs folds
    // `AgentUpdate::Error` into a marked assistant turn). The desktop
    // coalesces a stream session's assistant text into one bubble, so the
    // two land concatenated whenever the driver's wording and the row's
    // differ. 87 of the 90 api-error rows in a real ~/.claude/projects
    // corpus (2026-09-03) carry `entrypoint: "sdk-cli"`, i.e. the stream
    // transport, so that was the common case, not the rare one.
    use std::io::Write;
    let dir = std::env::temp_dir().join(format!(
        "claudemon-apierror-test-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    crate::session::transcript::allow_root(&dir);
    let row = r#"{"type":"assistant","isApiErrorMessage":true,"message":{"role":"assistant","content":[{"type":"text","text":"You're out of usage credits."}]}}"#;

    let store = SessionStore::new();
    let conv = ConversationStore::new();

    // PTY: a real terminal produces no AgentUpdate at all, so the row is
    // the only failure signal that exists and the tailer must mark it.
    let pty = dir.join("pty.jsonl");
    {
        let mut f = std::fs::File::create(&pty).unwrap();
        writeln!(f, "{row}").unwrap();
    }
    store.register_managed("s-pty", &dir.to_string_lossy(), "claude");
    store.set_transport("s-pty", Transport::Pty);
    tail_one(&store, &conv, "s-pty", &pty.to_string_lossy())
        .await
        .unwrap();
    let (_seq, items) = conv.snapshot("s-pty").unwrap();
    assert_eq!(items.len(), 1, "one assistant turn, marked: {items:?}");
    match &items[0] {
        ConversationItem::AssistantText { text, .. } => {
            assert_eq!(text, "⚠️ Error: You're out of usage credits.\n");
        }
        other => panic!("expected AssistantText, got {other:?}"),
    }

    // STREAM: the driver already emitted its own marked turn for this same
    // failure (pinned by providers/mod.rs's
    // error_marker_matches_the_cross_language_contract). The tailer emits
    // the row's text plainly, exactly as it did before the marking landed.
    let stream = dir.join("stream.jsonl");
    {
        let mut f = std::fs::File::create(&stream).unwrap();
        writeln!(f, "{row}").unwrap();
    }
    store.register_managed("s-stream", &dir.to_string_lossy(), "claude");
    store.set_transport("s-stream", Transport::Stream);
    tail_one(&store, &conv, "s-stream", &stream.to_string_lossy())
        .await
        .unwrap();
    let (_seq, items) = conv.snapshot("s-stream").unwrap();
    assert_eq!(items.len(), 1, "one assistant turn, unmarked: {items:?}");
    match &items[0] {
        ConversationItem::AssistantText { text, .. } => {
            assert_eq!(
                text, "You're out of usage credits.",
                "the tailer must not stamp a marker the driver already stamped"
            );
        }
        other => panic!("expected AssistantText, got {other:?}"),
    }

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn ordinary_assistant_text_is_unmarked() {
    let row = json!({
        "type": "assistant",
        "message": {
            "role": "assistant",
            "content": [{ "type": "text", "text": "All done." }]
        }
    });
    let items = items_from_row(&row, ApiErrorMarking::Tailer);
    match &items[0] {
        ConversationItem::AssistantText { text, .. } => assert_eq!(text, "All done."),
        other => panic!("expected AssistantText, got {other:?}"),
    }
}

#[test]
fn sidechain_rows_are_skipped() {
    // A sub-agent's tool_use (Task tool / workflow agent), tagged
    // isSidechain, must not flatten into the main conversation — those rows
    // belong to the sub-agent's own run, surfaced via the agent cards.
    let tool_use = json!({
        "type": "assistant",
        "isSidechain": true,
        "message": {
            "role": "assistant",
            "content": [
                { "type": "tool_use", "id": "tu_x", "name": "Bash", "input": { "command": "ls" } }
            ]
        }
    });
    assert!(
        items_from_row(&tool_use, ApiErrorMarking::Tailer).is_empty(),
        "sidechain tool_use must be dropped"
    );

    let text = json!({
        "type": "assistant",
        "isSidechain": true,
        "message": { "role": "assistant", "content": [{ "type": "text", "text": "subagent thinking" }] }
    });
    assert!(
        items_from_row(&text, ApiErrorMarking::Tailer).is_empty(),
        "sidechain text must be dropped"
    );

    // The spawning Agent tool_use lives in the MAIN (non-sidechain) turn and
    // must still surface so its card anchors.
    let main_agent = json!({
        "type": "assistant",
        "message": {
            "role": "assistant",
            "content": [
                { "type": "tool_use", "id": "tu_a", "name": "Agent", "input": { "description": "explore" } }
            ]
        }
    });
    let items = items_from_row(&main_agent, ApiErrorMarking::Tailer);
    assert_eq!(items.len(), 1);
    assert!(matches!(&items[0], ConversationItem::ToolUse { name, .. } if name == "Agent"));
}

#[test]
fn only_the_main_threads_usage_is_an_item() {
    // Older transcripts interleave a sub-agent's rows with the parent's. Their
    // spend is folded from the file by `session::usage`, never paged.
    let row = json!({
        "type": "assistant",
        "isSidechain": true,
        "message": {
            "role": "assistant",
            "id": "msg_sub1",
            "model": "claude-haiku-4-5",
            "usage": { "input_tokens": 10, "output_tokens": 20 },
            "content": [
                { "type": "text", "text": "subagent narration" },
                { "type": "tool_use", "id": "tu_x", "name": "Bash", "input": { "command": "ls" } }
            ]
        }
    });
    assert!(items_from_row(&row, ApiErrorMarking::Tailer).is_empty());

    let main = json!({
        "type": "assistant",
        "message": {
            "role": "assistant",
            "id": "msg_main",
            "model": "claude-fable-5",
            "usage": { "input_tokens": 5 },
            "content": []
        }
    });
    assert!(items_from_row(&main, ApiErrorMarking::Tailer).is_empty());
}

#[test]
fn meta_and_summary_rows_are_skipped() {
    assert!(items_from_row(
        &json!({ "type": "user", "isMeta": true, "message": { "content": "x" } }),
        ApiErrorMarking::Tailer
    )
    .is_empty());
    assert!(items_from_row(
        &json!({ "type": "summary", "summary": "..." }),
        ApiErrorMarking::Tailer
    )
    .is_empty());
}

#[test]
fn todowrite_row_yields_plan_with_status_mapping() {
    let row = json!({
        "type": "assistant",
        "timestamp": "2026-07-04T10:00:00Z",
        "message": { "role": "assistant", "content": [
            { "type": "tool_use", "id": "tu_1", "name": "TodoWrite", "input": { "todos": [
                { "content": "read code", "status": "completed", "activeForm": "Reading code" },
                { "content": "write code", "status": "in_progress", "activeForm": "Writing code" },
                { "content": "test", "status": "pending" },
                { "content": "ship", "status": "bogus-status" }
            ]}}
        ]}
    });
    let plan = plan_from_row(&row).expect("TodoWrite row yields a plan");
    assert_eq!(plan.updated_at.as_deref(), Some("2026-07-04T10:00:00Z"));
    assert_eq!(plan.steps.len(), 4);
    assert_eq!(plan.steps[0].status, PlanStatus::Completed);
    assert_eq!(plan.steps[0].active_form.as_deref(), Some("Reading code"));
    assert_eq!(plan.steps[1].status, PlanStatus::InProgress);
    assert_eq!(plan.steps[2].status, PlanStatus::Pending);
    assert_eq!(plan.steps[2].active_form, None);
    // Unknown status maps defensively to Pending.
    assert_eq!(plan.steps[3].status, PlanStatus::Pending);
}

#[test]
fn non_todowrite_and_sidechain_rows_yield_no_plan() {
    // A plain assistant row (no TodoWrite) has no plan.
    assert!(plan_from_row(&json!({
        "type": "assistant",
        "message": { "role": "assistant", "content": [{ "type": "text", "text": "hi" }] }
    }))
    .is_none());
    // A sub-agent's TodoWrite (isSidechain) must not clobber the main plan.
    assert!(plan_from_row(&json!({
        "type": "assistant",
        "isSidechain": true,
        "message": { "role": "assistant", "content": [
            { "type": "tool_use", "id": "t", "name": "TodoWrite", "input": { "todos": [
                { "content": "sub task", "status": "pending" }
            ]}}
        ]}
    }))
    .is_none());
}

#[test]
fn todowrite_empty_todos_is_a_cleared_plan() {
    // An empty list is a legitimate last-write (the plan was cleared), not a
    // "no plan" signal — it must still produce a Plan.
    let plan = plan_from_row(&json!({
        "type": "assistant",
        "message": { "role": "assistant", "content": [
            { "type": "tool_use", "id": "t", "name": "TodoWrite", "input": { "todos": [] }}
        ]}
    }))
    .expect("empty TodoWrite is a cleared plan");
    assert!(plan.steps.is_empty());
}

#[tokio::test]
async fn tail_extracts_and_replaces_plan_from_todowrite_rows() {
    use std::io::Write;
    let dir = std::env::temp_dir().join(format!("claudemon-plan-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // The tailer only reads inside known transcript roots (see
    // transcript::path_is_allowed); a fixture dir has to be declared one the
    // way a spawn's CLAUDE_CONFIG_DIR would be.
    crate::session::transcript::allow_root(&dir);
    let path = dir.join("p.jsonl");
    let path_str = path.to_string_lossy().to_string();

    let store = SessionStore::new();
    store.register_managed("s-plan", &dir.to_string_lossy(), "claude");
    let conv = ConversationStore::new();

    // First TodoWrite: one in-progress step.
    let r1 = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"TodoWrite","input":{"todos":[{"content":"step one","status":"in_progress"}]}}]}}"#;
    {
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(f, "{r1}").unwrap();
    }
    tail_one(&store, &conv, "s-plan", &path_str).await.unwrap();
    let plan = store.get("s-plan").unwrap().plan.expect("plan recorded");
    assert_eq!(plan.steps.len(), 1);
    assert_eq!(plan.steps[0].status, PlanStatus::InProgress);
    // A `plan` conversation item was pushed alongside the tool_use.
    let (_seq, items) = conv.snapshot("s-plan").unwrap();
    assert!(items
        .iter()
        .any(|i| matches!(i, ConversationItem::Plan { steps, .. } if steps.len() == 1)));

    // Second TodoWrite fully replaces the first (last-write-wins).
    let r2 = r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t2","name":"TodoWrite","input":{"todos":[{"content":"step one","status":"completed"},{"content":"step two","status":"pending"}]}}]}}"#;
    {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(f, "{r2}").unwrap();
    }
    tail_one(&store, &conv, "s-plan", &path_str).await.unwrap();
    let plan = store.get("s-plan").unwrap().plan.expect("plan replaced");
    assert_eq!(plan.steps.len(), 2, "plan fully replaced, not merged");
    assert_eq!(plan.steps[0].status, PlanStatus::Completed);

    std::fs::remove_dir_all(&dir).ok();
}

// --- Task-tool folding (TaskCreate / TaskUpdate) ---

fn create_row(tool_id: &str, subject: &str) -> Value {
    json!({"type":"assistant","message":{"role":"assistant","content":[
        {"type":"tool_use","id":tool_id,"name":"TaskCreate",
         "input":{"subject":subject,"description":"details","activeForm":"Working"}}]}})
}

fn create_result_row(tool_id: &str, text: &str, is_error: bool) -> Value {
    json!({"type":"user","message":{"role":"user","content":[
        {"type":"tool_result","tool_use_id":tool_id,"is_error":is_error,"content":text}]}})
}

fn update_row(task_id: &str, patch: Value) -> Value {
    let mut input = patch;
    input["taskId"] = json!(task_id);
    json!({"type":"assistant","message":{"role":"assistant","content":[
        {"type":"tool_use","id":"u1","name":"TaskUpdate","input":input}]}})
}

#[test]
fn task_create_confirms_only_on_result() {
    let mut fold = TaskFold::default();
    assert!(
        !fold.fold_row(&create_row("t1", "Ship it")),
        "create alone is not a visible change"
    );
    assert!(fold.fold_row(&create_result_row(
        "t1",
        "Task #1 created successfully: Ship it",
        false
    )));
    let plan = fold.to_plan(None);
    assert_eq!(plan.steps.len(), 1);
    assert_eq!(plan.steps[0].content, "Ship it");
    assert_eq!(plan.steps[0].status, PlanStatus::Pending);
    assert_eq!(plan.steps[0].active_form.as_deref(), Some("Working"));
}

#[test]
fn task_create_error_result_never_becomes_a_task() {
    let mut fold = TaskFold::default();
    fold.fold_row(&create_row("t1", "Nope"));
    assert!(!fold.fold_row(&create_result_row("t1", "denied", true)));
    assert!(fold.to_plan(None).steps.is_empty());
}

#[test]
fn task_update_status_subject_and_delete() {
    let mut fold = TaskFold::default();
    fold.fold_row(&create_row("t1", "One"));
    fold.fold_row(&create_result_row(
        "t1",
        "Task #1 created successfully: One",
        false,
    ));
    fold.fold_row(&create_row("t2", "Two"));
    fold.fold_row(&create_result_row(
        "t2",
        "Task #2 created successfully: Two",
        false,
    ));

    assert!(fold.fold_row(&update_row("1", json!({"status":"in_progress"}))));
    assert_eq!(fold.to_plan(None).steps[0].status, PlanStatus::InProgress);
    assert!(
        !fold.fold_row(&update_row("1", json!({"status":"in_progress"}))),
        "no-op update emits no plan"
    );
    assert!(fold.fold_row(&update_row("2", json!({"subject":"Two renamed"}))));
    assert_eq!(fold.to_plan(None).steps[1].content, "Two renamed");
    assert!(fold.fold_row(&update_row("1", json!({"status":"deleted"}))));
    let plan = fold.to_plan(None);
    assert_eq!(plan.steps.len(), 1);
    assert_eq!(plan.steps[0].content, "Two renamed");
}

#[test]
fn task_update_unknown_id_and_sidechain_rows_are_ignored() {
    let mut fold = TaskFold::default();
    assert!(!fold.fold_row(&update_row("9", json!({"status":"completed"}))));
    let mut side = create_row("t1", "Private");
    side["isSidechain"] = json!(true);
    assert!(!fold.fold_row(&side));
    assert!(!fold.fold_row(&create_result_row(
        "t1",
        "Task #1 created successfully: Private",
        false
    )));
    assert!(fold.to_plan(None).steps.is_empty());
}

#[test]
fn stream_frames_take_the_structured_task_id_and_task_list_snapshot() {
    let mut fold = TaskFold::default();
    fold.fold_row(&create_row("t1", "One"));
    // Stream shape: the structured result rides as `tool_use_result`, and
    // the text names no id at all.
    let mut result = create_result_row("t1", "created", false);
    result["tool_use_result"] = json!({"task":{"id":"7","subject":"One"}});
    assert!(fold.fold_row(&result));
    assert!(fold.fold_row(&update_row("7", json!({"status":"in_progress"}))));
    // A snake_case numeric id on a TaskUpdate input is read too.
    let mut renamed = update_row("7", json!({"subject":"One!"}));
    let input = &mut renamed["message"]["content"][0]["input"];
    input.as_object_mut().unwrap().remove("taskId");
    input["task_id"] = json!(7);
    assert!(fold.fold_row(&renamed));
    // TaskList replaces the list, keeping a survivor's activeForm.
    let list = json!({"type":"assistant","message":{"content":[
        {"type":"tool_use","id":"l1","name":"TaskList","input":{}}]}});
    assert!(!fold.fold_row(&list));
    let mut listed = create_result_row("l1", "2 tasks", false);
    listed["toolUseResult"] = json!({"tasks":[
        {"id":"7","subject":"One!","status":"completed","blockedBy":[]},
        {"id":"8","subject":"Made elsewhere","status":"pending","blockedBy":[]}]});
    assert!(fold.fold_row(&listed));
    let plan = fold.to_plan(None);
    assert_eq!(plan.steps.len(), 2);
    assert_eq!(plan.steps[0].status, PlanStatus::Completed);
    assert_eq!(plan.steps[0].active_form.as_deref(), Some("Working"));
    assert_eq!(plan.steps[1].content, "Made elsewhere");
    // An identical snapshot is not a change.
    fold.fold_row(&list);
    assert!(!fold.fold_row(&listed));
}

#[test]
fn parse_created_task_id_shapes() {
    assert_eq!(
        parse_created_task_id("Task #12 created successfully: X"),
        Some("12".to_string())
    );
    assert_eq!(parse_created_task_id("created"), None);
}

#[tokio::test]
async fn tail_folds_task_tools_into_plan() {
    use std::io::Write;
    let dir = std::env::temp_dir().join(format!("claudemon-tasks-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Declared as a transcript root, as above — the tailer reads nowhere else.
    crate::session::transcript::allow_root(&dir);
    let path = dir.join("t.jsonl");
    let path_str = path.to_string_lossy().to_string();

    let store = SessionStore::new();
    store.register_managed("s-tasks", &dir.to_string_lossy(), "claude");
    let conv = ConversationStore::new();

    {
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(f, "{}", create_row("t1", "Build the thing")).unwrap();
        writeln!(
            f,
            "{}",
            create_result_row("t1", "Task #1 created successfully: Build the thing", false)
        )
        .unwrap();
    }
    tail_one(&store, &conv, "s-tasks", &path_str).await.unwrap();
    let plan = store.get("s-tasks").unwrap().plan.expect("plan from tasks");
    assert_eq!(plan.steps.len(), 1);
    assert_eq!(plan.steps[0].status, PlanStatus::Pending);

    // The fold state carries across batches: a later status update mutates
    // the task created in the previous read.
    {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(f, "{}", update_row("1", json!({"status":"completed"}))).unwrap();
    }
    tail_one(&store, &conv, "s-tasks", &path_str).await.unwrap();
    let plan = store.get("s-tasks").unwrap().plan.expect("plan updated");
    assert_eq!(plan.steps[0].status, PlanStatus::Completed);

    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn tail_picks_up_appends_and_carries_partial_lines() {
    use std::io::Write;
    let dir = std::env::temp_dir().join(format!("claudemon-tail-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Declared as a transcript root, as above — the tailer reads nowhere else.
    crate::session::transcript::allow_root(&dir);
    let path = dir.join("t.jsonl");
    let path_str = path.to_string_lossy().to_string();

    let store = SessionStore::new();
    let conv = ConversationStore::new();
    let mut rx = conv.subscribe();

    // First write: one complete row + the head of a second row.
    let row1 = r#"{"type":"user","message":{"role":"user","content":"first"}}"#;
    let row2 = r#"{"type":"user","message":{"role":"user","content":"second"}}"#;
    {
        let mut f = std::fs::File::create(&path).unwrap();
        write!(f, "{row1}\n{}", &row2[..20]).unwrap();
    }
    tail_one(&store, &conv, "s1", &path_str).await.unwrap();
    let d1 = rx.try_recv().expect("first delta");
    assert!(d1.reset);
    assert_eq!(d1.seq, 1);
    assert_eq!(d1.items.len(), 1, "partial second row must not parse yet");

    // Second write: the rest of row 2.
    {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(f, "{}", &row2[20..]).unwrap();
    }
    tail_one(&store, &conv, "s1", &path_str).await.unwrap();
    let d2 = rx.try_recv().expect("second delta");
    assert!(!d2.reset);
    assert_eq!(d2.seq, 2);
    assert!(matches!(&d2.items[0], ConversationItem::UserMessage { text, .. } if text == "second"));

    // Snapshot reflects the whole log.
    let (seq, items) = conv.snapshot("s1").unwrap();
    assert_eq!(seq, 2);
    assert_eq!(items.len(), 2);

    std::fs::remove_dir_all(&dir).ok();
}

/// Stream-transport providers push one item per token chunk. Left
/// un-coalesced, MAX_CONVERSATION_ITEMS — which is sized in *messages* —
/// starts evicting the front of the conversation partway through a single
/// long reply, so a client resyncing from `/conversation` adopts a history
/// whose beginning is already gone.
#[test]
fn streamed_assistant_text_folds_into_one_item() {
    let conv = ConversationStore::new();
    for chunk in ["Hel", "lo, ", "world"] {
        conv.push(
            "s1",
            vec![ConversationItem::AssistantText {
                text: chunk.into(),
                message_id: None,
                timestamp: None,
            }],
        );
    }
    let (seq, items) = conv.snapshot("s1").expect("log present");
    assert_eq!(items.len(), 1, "three deltas fold into one message");
    match &items[0] {
        ConversationItem::AssistantText { text, .. } => assert_eq!(text, "Hello, world"),
        other => panic!("expected assistant text, got {other:?}"),
    }
    // seq still counts every delta, so gap detection and resync are intact.
    assert_eq!(seq, 3);
}

#[test]
fn a_tool_use_between_chunks_ends_the_run() {
    let conv = ConversationStore::new();
    conv.push(
        "s1",
        vec![ConversationItem::AssistantText {
            text: "before".into(),
            message_id: None,
            timestamp: None,
        }],
    );
    conv.push(
        "s1",
        vec![ConversationItem::ToolUse {
            id: "t1".into(),
            name: "Bash".into(),
            input: json!({}),
            timestamp: None,
        }],
    );
    conv.push(
        "s1",
        vec![ConversationItem::AssistantText {
            text: "after".into(),
            message_id: None,
            timestamp: None,
        }],
    );
    let (_, items) = conv.snapshot("s1").expect("log present");
    assert_eq!(items.len(), 3, "the tool call is a turn boundary");
}

#[test]
fn a_user_message_is_never_folded_into_assistant_text() {
    let conv = ConversationStore::new();
    conv.push(
        "s1",
        vec![ConversationItem::AssistantText {
            text: "reply".into(),
            message_id: None,
            timestamp: None,
        }],
    );
    conv.push(
        "s1",
        vec![ConversationItem::UserMessage {
            text: "next question".into(),
            uuid: None,
            receipt_uuid: None,
            message_id: None,
            timestamp: None,
        }],
    );
    let (_, items) = conv.snapshot("s1").expect("log present");
    assert_eq!(items.len(), 2);
    assert!(matches!(items[1], ConversationItem::UserMessage { .. }));
}

/// A batch is a real multi-item message, not a token chunk — folding it
/// would merge distinct entries.
#[test]
fn a_multi_item_batch_is_appended_whole() {
    let conv = ConversationStore::new();
    conv.push(
        "s1",
        vec![ConversationItem::AssistantText {
            text: "one".into(),
            message_id: None,
            timestamp: None,
        }],
    );
    conv.push(
        "s1",
        vec![
            ConversationItem::AssistantText {
                text: "two".into(),
                message_id: None,
                timestamp: None,
            },
            ConversationItem::AssistantText {
                text: "three".into(),
                message_id: None,
                timestamp: None,
            },
        ],
    );
    let (_, items) = conv.snapshot("s1").expect("log present");
    assert_eq!(items.len(), 3);
}

/// Folding must not cost live clients their token-by-token stream.
#[test]
fn each_chunk_is_still_broadcast_as_its_own_delta() {
    let conv = ConversationStore::new();
    let mut rx = conv.subscribe();
    for chunk in ["a", "b"] {
        conv.push(
            "s1",
            vec![ConversationItem::AssistantText {
                text: chunk.into(),
                message_id: None,
                timestamp: None,
            }],
        );
    }
    let first = rx.try_recv().expect("first delta");
    assert_eq!(first.items.len(), 1);
    assert!(first.reset, "the first push resets late joiners");
    let second = rx.try_recv().expect("second delta");
    assert_eq!(second.items.len(), 1);
    assert!(!second.reset);
    assert_eq!(second.seq, 2);
}

/// The invariant every consumer of a snapshot depends on: with coalescing,
/// `seq` and `items.len()` diverge, so the first item's sequence must come
/// from the store rather than be reconstructed as `seq - len + 1`.
///
/// The divergence needs an item BEFORE the coalesced run — which is the
/// ordinary shape of a turn (the user's message, then the streamed reply).
#[test]
fn window_returns_the_newest_items_and_marks_older_ones() {
    let conv = ConversationStore::new();
    for i in 0..10 {
        conv.push(
            "s1",
            vec![ConversationItem::UserMessage {
                text: format!("m{i}"),
                uuid: None,
                receipt_uuid: None,
                message_id: None,
                timestamp: None,
            }],
        );
    }
    let text = |w: &ConversationWindow| {
        w.items
            .iter()
            .map(|item| match item {
                ConversationItem::UserMessage { text, .. } => text.clone(),
                _ => String::new(),
            })
            .collect::<Vec<_>>()
    };
    let all = conv.snapshot_window("s1", None, None, None).unwrap();
    assert_eq!(
        (all.seq, all.first_seq, all.window_first_seq),
        (10, 1, Some(1))
    );
    assert_eq!(all.items.len(), 10);
    // The newest page, with the first returned sequence past the log's
    // first: older retained items exist.
    let page = conv.snapshot_window("s1", None, None, Some(3)).unwrap();
    assert_eq!(text(&page), ["m7", "m8", "m9"]);
    assert_eq!(
        (page.seq, page.first_seq, page.window_first_seq),
        (10, 1, Some(8))
    );
    // A limit past the log is the whole log.
    let wide = conv.snapshot_window("s1", None, None, Some(50)).unwrap();
    assert_eq!(wide.window_first_seq, Some(1));
    // `since` and `limit` compose: the newest of the items after since.
    let tail = conv.snapshot_window("s1", Some(5), None, Some(2)).unwrap();
    assert_eq!(text(&tail), ["m8", "m9"]);
    let tail = conv.snapshot_window("s1", Some(8), None, Some(5)).unwrap();
    assert_eq!(text(&tail), ["m8", "m9"], "m8 is sequence 9");
    let caught_up = conv.snapshot_window("s1", Some(10), None, None).unwrap();
    assert!(caught_up.items.is_empty());
    assert_eq!(caught_up.window_first_seq, None);
    assert!(conv
        .snapshot_window("missing", None, None, Some(3))
        .is_none());
}

#[test]
fn first_seq_is_not_the_reconstruction_once_text_coalesces() {
    let conv = ConversationStore::new();
    conv.push(
        "s1",
        vec![ConversationItem::UserMessage {
            text: "go".into(),
            uuid: None,
            receipt_uuid: None,
            message_id: None,
            timestamp: None,
        }],
    );
    // The reply streams in as 50 token fragments that fold into one item.
    for i in 0..50 {
        conv.push(
            "s1",
            vec![ConversationItem::AssistantText {
                text: format!("chunk{i}"),
                message_id: None,
                timestamp: None,
            }],
        );
    }

    let (seq, first_seq, items) = conv.snapshot_windowed("s1").expect("snapshot");
    assert_eq!(items.len(), 2, "one user message + one folded reply");
    assert_eq!(seq, 51, "seq counted every fragment");
    assert_eq!(first_seq, 1, "the user message is still item 0, at seq 1");

    let reconstructed = seq - items.len() as u64 + 1;
    assert_eq!(reconstructed, 50);
    assert_ne!(
        first_seq, reconstructed,
        "reconstructing from the item count lands 49 sequences too far right"
    );

    // In user terms: a client polling from seq 1 already has the user
    // message and wants only the reply. Skipping by the real first_seq
    // drops exactly one item; the reconstruction would have dropped none
    // and re-sent the whole conversation.
    let skip_real = (1u64 + 1).saturating_sub(first_seq) as usize;
    let skip_wrong = (1u64 + 1).saturating_sub(reconstructed) as usize;
    assert_eq!(skip_real, 1);
    assert_eq!(skip_wrong, 0, "the old formula re-sent everything");
}

/// A reset restarts the sequence counter, so the retained per-item sequences
/// must go with it.
///
/// The invariant is `item_seqs.len() == items.len()` — they are parallel, and
/// `item_seqs[i]` describes `items[i]`. Leaving the old sequences behind
/// breaks that correspondence permanently: `extend_bounded` drains equal
/// counts from both, so the stale prefix shifts every later item's label by
/// however many entries were stranded, and `first_seq()` ends up describing
/// an item that no longer exists.
#[test]
fn a_reset_clears_the_item_sequences_with_the_items() {
    let conv = ConversationStore::new();
    let lens = |c: &ConversationStore| -> (usize, usize) {
        let log = c.logs.get("s1").expect("log");
        (log.items.len(), log.item_seqs.len())
    };

    for i in 0..5 {
        conv.push(
            "s1",
            vec![ConversationItem::UserMessage {
                text: format!("m{i}"),
                uuid: None,
                receipt_uuid: None,
                message_id: None,
                timestamp: None,
            }],
        );
    }
    assert_eq!(lens(&conv), (5, 5), "parallel before the reset");

    // A resume re-tails from a new transcript path and resets the log.
    conv.logs.get_mut("s1").expect("log").reset_log();
    assert_eq!(lens(&conv), (0, 0), "and empty straight after it");

    conv.push(
        "s1",
        vec![ConversationItem::UserMessage {
            text: "after".into(),
            uuid: None,
            receipt_uuid: None,
            message_id: None,
            timestamp: None,
        }],
    );

    let (items, seqs) = lens(&conv);
    assert_eq!(
        items, seqs,
        "item_seqs[i] must still describe items[i] — a stranded prefix shifts \
             every later label and never heals"
    );
    let (seq, first_seq, _) = conv.snapshot_windowed("s1").unwrap();
    assert_eq!((seq, first_seq), (1, 1), "the new life starts from one");
}

fn reasoning(item_id: &str, text: &str) -> ConversationItem {
    ConversationItem::Reasoning {
        item_id: item_id.into(),
        text: text.into(),
        timestamp: None,
    }
}

fn user_with(uuid: &str, text: &str) -> ConversationItem {
    ConversationItem::UserMessage {
        text: text.into(),
        uuid: Some(uuid.into()),
        receipt_uuid: None,
        message_id: None,
        timestamp: None,
    }
}

/// The wire shapes the UI renders. Older clients key on `kind` and skip
/// what they do not know; `uuid` is absent unless known.
#[test]
fn history_item_wire_shapes() {
    assert_eq!(
        serde_json::to_value(reasoning("msg_1:0", "hmm")).unwrap(),
        json!({ "kind": "reasoning", "item_id": "msg_1:0", "text": "hmm" })
    );
    assert_eq!(
        serde_json::to_value(ConversationItem::Compaction {
            trigger: Some("auto".into()),
            pre_tokens: Some(180_000),
            post_tokens: None,
            timestamp: None,
        })
        .unwrap(),
        json!({ "kind": "compaction", "trigger": "auto", "pre_tokens": 180000 })
    );
    assert_eq!(
        serde_json::to_value(user_with("u-1", "hi")).unwrap(),
        json!({ "kind": "user_message", "text": "hi", "uuid": "u-1" })
    );
    assert_eq!(
        serde_json::to_value(ConversationItem::UserMessage {
            text: "hi".into(),
            uuid: None,
            receipt_uuid: None,
            message_id: None,
            timestamp: None,
        })
        .unwrap(),
        json!({ "kind": "user_message", "text": "hi" })
    );
}

/// Reasoning fragments fold into the trailing item of the SAME block;
/// another block, or anything in between, starts a new item.
#[test]
fn reasoning_fragments_fold_per_block() {
    let conv = ConversationStore::new();
    for item in [
        reasoning("r1", "Let me "),
        reasoning("r1", "think."),
        reasoning("r2", "Next block."),
    ] {
        conv.push("s", vec![item]);
    }
    conv.push("s", vec![assistant("Answer")]);
    conv.push("s", vec![reasoning("r2", " Late.")]);
    let (seq, items) = conv.snapshot("s").unwrap();
    assert_eq!(seq, 5, "every fragment still counts on the wire");
    let texts: Vec<_> = items
        .iter()
        .map(|i| match i {
            ConversationItem::Reasoning { item_id, text, .. } => format!("{item_id}={text}"),
            ConversationItem::AssistantText { text, .. } => text.clone(),
            _ => String::new(),
        })
        .collect();
    assert_eq!(
        texts,
        vec!["r1=Let me think.", "r2=Next block.", "Answer", "r2= Late."]
    );
    assert!(conv.has_reasoning("s", "r1"));
    assert!(!conv.has_reasoning("s", "r9"));
    // Reasoning never joins assistant text, either way round.
    conv.push("t", vec![assistant("text")]);
    conv.push("t", vec![reasoning("r", "thought")]);
    assert_eq!(conv.snapshot("t").unwrap().1.len(), 2);
}

fn assistant(text: &str) -> ConversationItem {
    ConversationItem::AssistantText {
        text: text.into(),
        message_id: None,
        timestamp: None,
    }
}

#[test]
fn a_boundary_counts_once_per_turn() {
    let conv = ConversationStore::new();
    assert!(!conv.compacted_this_turn("s"));
    conv.push("s", vec![user_with("u1", "go")]);
    assert!(!conv.compacted_this_turn("s"));
    conv.push(
        "s",
        vec![ConversationItem::Compaction {
            trigger: None,
            pre_tokens: None,
            post_tokens: None,
            timestamp: None,
        }],
    );
    conv.push("s", vec![assistant("done")]);
    assert!(conv.compacted_this_turn("s"));
    conv.push("s", vec![user_with("u2", "again")]);
    assert!(!conv.compacted_this_turn("s"), "a new user turn resets it");
}

/// A revert cuts the log before the dropped turn's user message and
/// tells every client to adopt the cut log wholesale.
#[test]
fn truncate_before_user_resets_to_the_kept_prefix() {
    let conv = ConversationStore::new();
    conv.push("s", vec![user_with("u1", "first")]);
    conv.push("s", vec![assistant("one")]);
    conv.push("s", vec![user_with("u2", "second")]);
    conv.push("s", vec![assistant("two")]);
    let mut rx = conv.subscribe();
    assert!(!conv.truncate_before_user("s", "nope"));
    assert!(conv.truncate_before_user("s", "u2"));
    let delta = rx.try_recv().expect("a reset delta");
    assert!(delta.reset);
    assert_eq!(delta.seq, 2);
    assert_eq!(delta.items.len(), 2);
    let (seq, first_seq, items) = conv.snapshot_windowed("s").unwrap();
    assert_eq!((seq, first_seq, items.len()), (2, 1, 2));
    conv.push("s", vec![assistant("after")]);
    assert_eq!(conv.snapshot("s").unwrap().0, 3);
    // The kept items are numbered afresh with the sequence space; "after"
    // folds into "one", which keeps its id.
    let window = conv.snapshot_window("s", None, None, None).unwrap();
    assert_eq!(window.item_ids, vec![1, 2]);
}

#[test]
fn a_call_that_gets_its_input_later_stays_as_it_is_for_those_who_have_it() {
    let call = |id: &str, input: serde_json::Value| ConversationItem::ToolUse {
        id: id.into(),
        name: "bash".into(),
        input,
        timestamp: None,
    };
    let conv = ConversationStore::new();
    conv.push("s", vec![assistant("one")]);
    conv.push("s", vec![call("c", serde_json::json!({}))]);
    conv.push("s", vec![assistant("two")]);
    let ls = serde_json::json!({ "command": "ls" });
    let read = |since| conv.snapshot_window("s", since, None, None).unwrap();
    let before = read(None);
    let mut rx = conv.subscribe();
    assert!(!conv.give_input("s", "other", &ls));
    assert!(conv.give_input("s", "c", &ls));
    assert!(rx.try_recv().is_err(), "nobody is sent the chat again");
    let after = read(None);
    assert!(matches!(&after.items[1], ConversationItem::ToolUse { input, .. } if *input == ls));
    assert_eq!(
        (after.epoch, after.seq, after.item_ids),
        (before.epoch, before.seq, before.item_ids)
    );
    assert!(read(Some(3)).items.is_empty());
    // A chat that is not saved does not know where the agent was started again,
    // and ids may start over there: this is another call.
    for next in [
        ls,
        serde_json::json!({ "command": "pwd" }),
        serde_json::json!({}),
    ] {
        assert!(!conv.give_input("s", "c", &next), "{next}");
    }
    let json = |items| serde_json::to_value::<Vec<_>>(items).unwrap();
    assert_eq!(json(read(None).items), json(after.items));
}

/// Item ids are the sequence an item was first pushed at, whatever folds
/// into it later; a replay numbers one per item.
#[test]
fn item_ids_are_first_push_sequences() {
    let conv = ConversationStore::new();
    conv.push("s", vec![user_with("u1", "first")]);
    conv.push("s", vec![assistant("a")]);
    conv.push("s", vec![assistant("b")]);
    conv.push("s", vec![assistant("c")]);
    conv.push("s", vec![user_with("u2", "second"), assistant("d")]);
    let window = conv.snapshot_window("s", None, None, None).unwrap();
    assert_eq!(window.seq, 6);
    assert_eq!(window.item_ids, vec![1, 2, 5, 6]);
    // A narrower window names the same items the same way.
    let tail = conv.snapshot_window("s", None, None, Some(2)).unwrap();
    assert_eq!(tail.item_ids, vec![5, 6]);
    // `before` pages back over the ids it covers.
    let older = conv
        .snapshot_window("s", None, tail.window_first_seq, Some(5))
        .unwrap();
    assert_eq!(older.item_ids, vec![1, 2]);
    assert_eq!(older.items.len(), older.item_ids.len());

    let replayed = ReplayedLog::new(
        Arc::new(vec![assistant("x"), assistant("y"), assistant("z")]),
        Default::default(),
    );
    assert_eq!(
        replayed.snapshot_window("s", None, None, Some(2)).item_ids,
        vec![2, 3]
    );
    assert_eq!(
        replayed.snapshot_window("s", Some(1), None, None).item_ids,
        vec![2, 3]
    );
}

/// Transcript rows carry what the stream frames do: the user row's uuid,
/// a shown thinking block, and the compaction boundary (camelCase there).
#[test]
fn transcript_rows_carry_uuid_reasoning_and_compaction() {
    let user = items_from_row(
        &json!({"type":"user","uuid":"row-u1","message":{"role":"user","content":"hello"}}),
        ApiErrorMarking::Tailer,
    );
    assert!(
        matches!(&user[..], [ConversationItem::UserMessage { uuid: Some(u), .. }] if u == "row-u1")
    );
    let thinking = items_from_row(
        &json!({"type":"assistant","uuid":"row-a1","message":{"id":"msg_7","role":"assistant","content":[
            {"type":"thinking","thinking":"weigh options","signature":"s"},
            {"type":"thinking","thinking":"","signature":"s"}
        ]}}),
        ApiErrorMarking::Tailer,
    );
    assert!(matches!(&thinking[..],
        [ConversationItem::Reasoning { item_id, text, .. }] if item_id == "msg_7" && text == "weigh options"));
    let boundary = items_from_row(
        &json!({"type":"system","subtype":"compact_boundary","timestamp":"2026-10-14T04:51:08Z",
            "compactMetadata":{"trigger":"auto","preTokens":150000}}),
        ApiErrorMarking::Tailer,
    );
    assert!(matches!(&boundary[..],
        [ConversationItem::Compaction { trigger: Some(t), pre_tokens: Some(150000), post_tokens: None, timestamp: Some(_) }]
            if t == "auto"));
}

/// A fork from BEFORE a user message resumes at that row's chain parent.
#[tokio::test]
async fn transcript_parent_names_the_entry_before_a_message() {
    let rows = vec![
        json!({"type":"user","uuid":"u1","parentUuid":null,"message":{"role":"user","content":"first"}}),
        json!({"type":"assistant","uuid":"a1","parentUuid":"u1","message":{"id":"m1","role":"assistant","content":[{"type":"text","text":"one"}]}}),
        // A turn's system rows chain between the reply and the next prompt.
        json!({"type":"system","subtype":"stop_hook_summary","uuid":"s1","parentUuid":"a1"}),
        json!({"type":"attachment","uuid":"t1","parentUuid":"s1"}),
        json!({"type":"user","uuid":"u2","parentUuid":"t1","message":{"role":"user","content":"second"}}),
    ];
    let (_dir, path) = transcript_fixture(&rows);
    assert_eq!(
        transcript_parent_of(&path, "u2").await.unwrap(),
        Some(Some("a1".into()))
    );
    assert_eq!(transcript_parent_of(&path, "u1").await.unwrap(), Some(None));
    assert_eq!(transcript_parent_of(&path, "zz").await.unwrap(), None);
    assert!(transcript_parent_of("/etc/passwd", "u1").await.is_err());
    let items = replay_transcript(&path).await.unwrap();
    let before = items_before_user(&items, "u2").expect("u2 is a user message");
    assert_eq!(before.len(), 2);
    assert!(
        items_before_user(&items, "a1").is_none(),
        "only user messages are fork points"
    );
}

/// `seq` restarts when a log is rebuilt and can pass through a number it
/// held before, with other items behind it. The epoch is what tells the two
/// apart: it changes with every rebuild and never within one life.
#[test]
fn a_rebuilt_log_counts_in_a_new_epoch_even_at_the_same_sequence() {
    let conv = ConversationStore::new();
    assert_eq!(conv.position("s"), None, "no live log, no position");
    conv.push("s", vec![user_with("u1", "first")]);
    conv.push("s", vec![assistant("one")]);
    conv.push("s", vec![user_with("u2", "second")]);
    conv.push("s", vec![assistant("two")]);
    let (seq, epoch) = conv.position("s").unwrap();
    assert_eq!(seq, 4);
    let window = conv.snapshot_window("s", None, None, None).unwrap();
    assert_eq!((window.seq, window.epoch), (4, Some(epoch)));

    // Growing the log keeps its epoch; the deltas carry it.
    let mut rx = conv.subscribe();
    conv.push("s", vec![assistant("three")]);
    assert_eq!(conv.position("s"), Some((5, epoch)));
    assert_eq!(rx.try_recv().unwrap().epoch, epoch);

    // A revert drops the second turn, and the thread then refills to the
    // very sequence a reader held before: a different log all the same.
    assert!(conv.truncate_before_user("s", "u2"));
    let reset = rx.try_recv().unwrap();
    assert!(reset.reset);
    assert_ne!(reset.epoch, epoch);
    conv.push("s", vec![user_with("u3", "other")]);
    conv.push("s", vec![assistant("reply")]);
    conv.push("s", vec![assistant("more")]);
    let (again, reverted) = conv.position("s").unwrap();
    assert_eq!(again, 5, "the same count as before the revert");
    assert_ne!(reverted, epoch);
    assert_eq!(reverted, reset.epoch, "one epoch for the rebuilt log");

    // Forgotten and seen again: a new life, a new epoch.
    conv.forget("s");
    assert_eq!(conv.position("s"), None);
    conv.push("s", vec![user_with("u1", "first")]);
    let (_, reborn) = conv.position("s").unwrap();
    assert!(reborn != epoch && reborn != reverted);

    // A transcript rebuild (the tailer's reset) is a new epoch too.
    conv.logs.get_mut("s").unwrap().reset_log();
    assert_ne!(conv.position("s").unwrap(), (0, reborn));
    assert_eq!(conv.position("s").unwrap().0, 0);

    // A read-only replay is no live log: it names no epoch.
    let replayed = ReplayedLog::new(Arc::new(vec![assistant("old")]), Default::default());
    assert_eq!(replayed.snapshot_window("s", None, None, None).epoch, None);
}

/// A transcript several bounded reads long, for the pass tests.
fn long_transcript(dir: &std::path::Path, name: &str) -> String {
    let path = dir.join(format!("{name}.jsonl"));
    let filler = "z".repeat(40 * 1024);
    let rows = 3 * MAX_TAIL_READ_BYTES as usize / filler.len();
    let mut body = String::new();
    for at in 0..rows {
        body += &(json!({ "type": "user", "message": { "role": "user", "content": format!("{at} {filler}") } })
            .to_string()
            + "\n");
    }
    std::fs::write(&path, &body).unwrap();
    path.to_string_lossy().to_string()
}

fn pass_target(store: &SessionStore, id: &str, path: &str) -> crate::session::SessionState {
    store.register_managed(id, "/project", "claude");
    let mut state = store.get(id).unwrap();
    state.transcript_path = Some(path.to_string());
    state.transport = crate::session::Transport::Pty;
    state
}

/// The catch-up budget is the pass's, not each session's: once it is spent,
/// every session still gets its one bounded read and no more, however many
/// are behind.
#[tokio::test]
async fn a_spent_pass_budget_leaves_each_session_one_read() {
    let dir = crate::testtmp::dir().join(format!("tail-pass-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    super::super::transcript::allow_root(&dir);
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    let targets: Vec<_> = (0..12)
        .map(|i| {
            let id = format!("behind-{i}");
            let path = long_transcript(&dir, &id);
            pass_target(&store, &id, &path)
        })
        .collect();

    tail_pass(&store, &conv, targets.clone(), std::time::Instant::now(), 0).await;
    for target in &targets {
        let log = conv.logs.get(&target.session_id).unwrap();
        assert_eq!(log.offset, MAX_TAIL_READ_BYTES, "{}", target.session_id);
        assert!(log.main_backlog);
    }

    // With time to spare the same pass reads them all to the end.
    tail_pass(
        &store,
        &conv,
        targets.clone(),
        std::time::Instant::now() + std::time::Duration::from_secs(60),
        0,
    )
    .await;
    for target in &targets {
        assert!(!conv.logs.get(&target.session_id).unwrap().main_backlog);
    }
}

/// Sessions that are behind wait for the ones that are not.
#[tokio::test]
async fn a_pass_serves_sessions_that_are_not_behind_first() {
    let dir = crate::testtmp::dir().join(format!("tail-order-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    super::super::transcript::allow_root(&dir);
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    let path = long_transcript(&dir, "a");
    let a = pass_target(&store, "a", &path);
    tail_catching_up(&store, &conv, "a", &path, std::time::Instant::now())
        .await
        .unwrap();
    assert!(conv.logs.get("a").unwrap().main_backlog);
    // Two that are caught up: a short transcript read to its end.
    let short = dir.join("short.jsonl");
    std::fs::write(
        &short,
        json!({ "type": "user", "message": { "role": "user", "content": "hi" } }).to_string()
            + "\n",
    )
    .unwrap();
    let short = short.to_string_lossy().to_string();
    let b = pass_target(&store, "b", &short);
    let c = pass_target(&store, "c", &short);
    for id in ["b", "c"] {
        tail_catching_up(&store, &conv, id, &short, std::time::Instant::now())
            .await
            .unwrap();
        assert!(!conv.logs.get(id).unwrap().main_backlog);
    }

    let mut targets = vec![a, b, c];
    order_for_pass(&conv, &mut targets, 0);
    let order: Vec<_> = targets.iter().map(|t| t.session_id.as_str()).collect();
    assert_eq!(order, ["b", "c", "a"]);
}

/// A session this tailer has not read yet is behind (its first read starts
/// at byte 0), unless its log is a stream driver's; and the sessions behind
/// take turns at the front of the group from one pass to the next.
#[tokio::test]
async fn a_pass_counts_an_unread_transcript_as_behind_and_rotates_those_behind() {
    let dir = crate::testtmp::dir().join(format!("tail-rotate-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    super::super::transcript::allow_root(&dir);
    let store = SessionStore::new();
    let conv = ConversationStore::new();
    let short = dir.join("short.jsonl");
    std::fs::write(
        &short,
        json!({ "type": "user", "message": { "role": "user", "content": "hi" } }).to_string()
            + "\n",
    )
    .unwrap();
    let short = short.to_string_lossy().to_string();
    let read = pass_target(&store, "read", &short);
    tail_catching_up(&store, &conv, "read", &short, std::time::Instant::now())
        .await
        .unwrap();
    let mut streamed = pass_target(&store, "streamed", &short);
    streamed.transport = crate::session::Transport::Stream;
    let x = pass_target(&store, "x", &short);
    let y = pass_target(&store, "y", &short);
    let z = pass_target(&store, "z", &short);

    let order = |rotation: usize| {
        let mut targets = vec![
            x.clone(),
            read.clone(),
            y.clone(),
            streamed.clone(),
            z.clone(),
        ];
        order_for_pass(&conv, &mut targets, rotation);
        targets
            .iter()
            .map(|t| t.session_id.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(order(0), ["read", "streamed", "x", "y", "z"]);
    assert_eq!(order(1), ["read", "streamed", "y", "z", "x"]);
    assert_eq!(order(2), ["read", "streamed", "z", "x", "y"]);
    assert_eq!(order(3), order(0));
}

/// Looking for a missing transcript through every project folder backs off
/// while its session is idle, and comes back at once when it does something.
#[test]
fn the_search_for_a_missing_transcript_backs_off_only_while_the_session_is_idle() {
    let mut state = SessionState::new("unwritten".into(), None);
    let start = std::time::Instant::now();
    let after = |seconds: u64| start + std::time::Duration::from_secs(seconds);

    let search = Search::first(&state, start);
    assert!(!search.due(&state, after(1)));
    assert!(search.due(&state, after(2)));
    let search = search.again(&state, after(2));
    assert!(!search.due(&state, after(5)));
    assert!(search.due(&state, after(6)));

    let mut search = search;
    for _ in 0..8 {
        search = search.again(&state, start);
    }
    assert!(!search.due(&state, after(29)));
    assert!(search.due(&state, after(30)));

    state.updated_at += time::Duration::seconds(1);
    assert!(!search.due(&state, after(1)));
    assert!(search.due(&state, after(2)));
    // And the waits start over from there.
    let search = search.again(&state, after(2));
    assert!(search.due(&state, after(4)));
}

fn tool_use(id: &str, name: &str, input: Value) -> ConversationItem {
    ConversationItem::ToolUse {
        id: id.into(),
        name: name.into(),
        input,
        timestamp: None,
    }
}

fn approval_card(raw: Value) -> crate::session::Pending {
    crate::session::Pending::Approval {
        tool: Some("Bash".into()),
        summary: Some("cargo test".into()),
        raw,
    }
}

/// The wire shape both clients read, and what a card's answer becomes.
#[test]
fn a_decision_says_what_was_decided_on_its_card() {
    use crate::session::store::{ManagedAnswer, ManagedDecision};
    let card = approval_card(json!({"pending_id":"r1","tool_use_id":"t1",
        "always_options":[{"id":"r1:0","label":"Always allow Bash(cargo test:*) this session"}]}));
    let of = |decision| Decision::of_approval(&card, &decision).unwrap();
    assert_eq!(of(true.into()).outcome, Outcome::Allowed);
    let always = of(ManagedDecision {
        approve: true,
        always_option: Some("r1:0".into()),
        ..Default::default()
    });
    let mut wire = serde_json::to_value(ConversationItem::Decision(always)).unwrap();
    assert!(wire.as_object_mut().unwrap().remove("timestamp").is_some());
    assert_eq!(
        wire,
        json!({"kind":"decision","subject":"approval","outcome":"allowed_always",
            "request_id":"r1","tool_use_id":"t1","tool":"Bash","summary":"cargo test",
            "rule":"Always allow Bash(cargo test:*) this session"})
    );
    let denied = of(ManagedDecision {
        note: Some(" Open a PR instead ".into()),
        ..Default::default()
    });
    assert_eq!(denied.outcome, Outcome::Denied);
    assert_eq!(denied.note.as_deref(), Some("Open a PR instead"));

    let ask = |raw: Value| crate::session::Pending::Question {
        questions: serde_json::from_value(raw).unwrap(),
        raw: json!({"pending_id":"q1"}),
    };
    let card = ask(json!([
        {"question":"Which DB?","header":"DB","options":[{"label":"Postgres"},{"label":"SQLite"}]},
        {"question":"How many?","options":[]},
        {"question":"Token?","options":[],"secret":true}]));
    let answered = Decision::of_answer(
        &card,
        &ManagedAnswer {
            answers: Some(vec!["2".into(), "2".into(), "hunter2".into()]),
            answer_kinds: Some(vec!["option".into(), "text".into(), "text".into()]),
            ..Default::default()
        },
    )
    .unwrap();
    let answers: Vec<_> = answered
        .questions
        .iter()
        .map(|q| q.answer.as_deref())
        .collect();
    assert_eq!(answers, [Some("SQLite"), Some("2"), None]);
    assert!(!serde_json::to_string(&answered)
        .unwrap()
        .contains("hunter2"));

    // An MCP server's form keeps only whether it was sent.
    let crate::session::Pending::Question { mut questions, raw } = ask(json!([
        {"question":"Email?","options":[]},
        {"question":"Send?","options":[{"label":"Submit"},{"label":"Decline"}]}]))
    else {
        unreachable!()
    };
    questions[1].elicitation = Some("github".into());
    let card = crate::session::Pending::Question { questions, raw };
    let sent = |last: &str| {
        let answer = ManagedAnswer {
            answers: Some(vec!["me@example.com".into(), last.into()]),
            ..Default::default()
        };
        Decision::of_answer(&card, &answer).unwrap()
    };
    assert_eq!(sent("Submit").outcome, Outcome::Answered);
    assert_eq!(sent("2").outcome, Outcome::Declined);
    assert!(sent("Submit").questions.is_empty());
}

/// A log that starts over from the provider's transcript, and a read-only
/// replay, both show each decision after the call it settled, once.
#[test]
fn replayed_logs_get_their_decisions_back() {
    let at = |s: &str| Some(format!("2026-10-07T10:00:{s}Z"));
    let decision = |id: &str, call: Option<&str>, when: &str| {
        let mut d = Decision::of_approval(
            &approval_card(json!({"pending_id": id, "tool_use_id": call})),
            &true.into(),
        )
        .unwrap();
        d.timestamp = at(when);
        d
    };
    let known = vec![
        decision("r1", Some("t1"), "02"),
        decision("r2", None, "05"),
        decision("r3", Some("not-here"), "06"),
    ];
    let said = |text: &str, when: &str| ConversationItem::AssistantText {
        text: text.into(),
        message_id: None,
        timestamp: at(when),
    };
    let items = vec![
        said("running", "00"),
        tool_use("t1", "Bash", json!({"command":"cargo test"})),
        tool_use("t2", "Bash", json!({"command":"ls"})),
        said("done", "09"),
    ];
    let order = |items: &[ConversationItem]| -> Vec<String> {
        items
            .iter()
            .map(|i| match i {
                ConversationItem::ToolUse { id, .. } => id.clone(),
                ConversationItem::Decision(d) => d.request_id.clone().unwrap(),
                _ => "text".into(),
            })
            .collect()
    };
    let want = ["text", "t1", "r1", "t2", "r2", "text"];

    let shared = Arc::new(items.clone());
    let log = ReplayedLog::new(shared.clone(), Preambles::default()).with_decisions(&known);
    assert_eq!(order(&log.snapshot("s").1), want);
    assert_eq!(shared.len(), 4, "the cached replay is untouched");
    let window = log.snapshot_window("s", None, None, Some(2));
    assert_eq!((window.seq, window.window_first_seq), (6, Some(5)));

    let conv = ConversationStore::new();
    conv.set_decisions("s", known);
    conv.push("s", items);
    let (seq, live) = conv.snapshot("s").unwrap();
    assert_eq!((order(&live), seq), (want.map(String::from).to_vec(), 6));
}

/// Decisions in the part of a long transcript that is read a page at a time
/// stand where they would were every item at hand, and are numbered with them.
#[tokio::test]
async fn a_long_replay_places_decisions_as_if_it_held_every_item() {
    let time = |n: usize| format!("2026-10-07T{:02}:{:02}:30Z", n / 60, n % 60);
    let filler = "y".repeat(60 * 1024);
    let rows: Vec<Value> = (0..200)
        .map(|n| {
            json!({"type":"assistant","timestamp":time(n),"message":{"role":"assistant","content":[
                {"type":"text","text":format!("{n} {filler}")},
                {"type":"tool_use","id":format!("t{n}"),"name":"Bash","input":{}}]}})
        })
        .collect();
    let (_dir, path) = transcript_fixture(&rows);
    let all: Vec<ConversationItem> = rows
        .iter()
        .flat_map(|row| items_from_row(row, ApiErrorMarking::Tailer))
        .collect();
    let replay = replay_transcript_shared(&path).await.unwrap();
    let seam = all.len() - replay.items.len();
    assert!(seam > 20 && replay.items.len() > 20, "held from {seam}");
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
    let last_before = seam / 2 - 1;
    let known: Vec<Decision> = [
        (Some(3), 3),
        (None, 3),
        (Some(3), 5),
        (None, 3),
        (None, 0),
        (Some(last_before), last_before),
        (None, last_before),
        (Some(last_before + 1), last_before + 1),
        (Some(199), 199),
        (None, 180),
        (Some(999), 7),
        (None, 500),
    ]
    .into_iter()
    .enumerate()
    .map(|(n, (call, at))| decision(format!("r{n}"), call, at))
    .collect();
    let whole = ReplayedLog::new(Arc::new(all), Preambles::default()).with_decisions(&known);
    let paged = ReplayedLog::new(replay, Preambles::default()).with_decisions(&known);
    let text = |items: &[ConversationItem]| serde_json::to_string(items).unwrap();
    for (since, before, limit) in [
        (None, None, None),
        (None, None, Some(7)),
        (None, Some(seam as u64 + 9), Some(12)),
        (None, Some(seam as u64 + 6), Some(1)),
        (None, Some(20), Some(13)),
        (None, Some(9), Some(1)),
        (None, Some(4), Some(50)),
        (Some(5), Some(12), None),
        (Some(1000), None, None),
    ] {
        let (want, got) = (
            whole.snapshot_window("s", since, before, limit),
            paged.snapshot_window("s", since, before, limit),
        );
        let place = |w: &ConversationWindow| (w.seq, w.first_seq, w.window_first_seq);
        assert_eq!(place(&got), place(&want), "{since:?} {before:?} {limit:?}");
        assert!(
            text(&got.items) == text(&want.items),
            "{since:?} {before:?} {limit:?}"
        );
        assert_eq!(got.item_ids, want.item_ids);
    }
}

/// A live decision is one item whichever client answers twice, and a card that
/// names no call is matched to the one that raised it.
#[test]
fn a_live_decision_is_recorded_once_on_its_call() {
    let conv = ConversationStore::new();
    conv.push(
        "s",
        vec![tool_use("t1", "Bash", json!({"command":"cargo test"}))],
    );
    let decide =
        || Decision::of_approval(&approval_card(json!({"pending_id":"r1"})), &true.into()).unwrap();
    let kept = conv.record_decision("s", decide()).unwrap();
    assert_eq!(kept.tool_use_id.as_deref(), Some("t1"));
    assert!(conv.record_decision("s", decide()).is_none());
    // The call arriving again (a tail behind the hook) does not repeat it.
    conv.push(
        "s",
        vec![tool_use("t1", "Bash", json!({"command":"cargo test"}))],
    );
    let decisions = conv.snapshot("s").unwrap().1;
    let decisions = decisions
        .iter()
        .filter(|i| matches!(i, ConversationItem::Decision(_)));
    assert_eq!(decisions.count(), 1);
}

/// A transcript Claude Code 2.1.358 wrote (captured live): while a tool ran,
/// a background shell finished and two messages were sent, one of them a list
/// of blocks. All three are `queued_command` attachments, no `user` rows.
const QUEUED: &str = include_str!("testdata/queued-command-2.1.358.jsonl");

fn queued_rows() -> Vec<Value> {
    QUEUED
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// (text, uuid, receipt uuid) of every user message.
fn user_messages(items: &[ConversationItem]) -> Vec<(String, Option<String>, Option<String>)> {
    items
        .iter()
        .filter_map(|item| match item {
            ConversationItem::UserMessage {
                text,
                uuid,
                receipt_uuid,
                ..
            } => Some((text.clone(), uuid.clone(), receipt_uuid.clone())),
            _ => None,
        })
        .collect()
}

fn user_texts(items: &[ConversationItem]) -> Vec<String> {
    user_messages(items)
        .into_iter()
        .map(|(text, ..)| text)
        .collect()
}

#[tokio::test]
async fn a_message_sent_while_claude_worked_stays_in_the_transcript() {
    let (_dir, path) = transcript_fixture(&queued_rows());
    let items = replay_transcript(&path).await.unwrap();
    let some = |s: &str| Some(s.to_owned());
    assert_eq!(
        user_messages(&items),
        [
            (
                "run the tests".to_owned(),
                some("11111111-1111-4111-8111-111111111111"),
                None
            ),
            // Named as the live log named it, and by nothing a fork could use.
            (
                "also fix the docs".to_owned(),
                None,
                some("22222222-2222-4222-8222-222222222222")
            ),
            (
                "and this block".to_owned(),
                None,
                some("33333333-3333-4333-8333-333333333333")
            ),
        ]
    );
    let whole = serde_json::to_string(&items).unwrap();
    assert!(!whole.contains("task-notification"), "{whole}");
    // It stands where Claude read it: before the reply that follows.
    assert!(matches!(
        items.last(),
        Some(ConversationItem::AssistantText { text, .. }) if text == "All done."
    ));

    // A terminal session's tailer reads the same rows.
    let (store, conv) = (SessionStore::new(), ConversationStore::new());
    tail_one(&store, &conv, "s", &path).await.unwrap();
    assert_eq!(
        user_texts(&conv.snapshot("s").unwrap().1),
        ["run the tests", "also fix the docs", "and this block"]
    );
}

#[tokio::test]
async fn a_queued_message_that_also_has_a_user_row_is_shown_once() {
    let user = |text: &str, uuid: &str| {
        json!({"type":"user","uuid":uuid,"timestamp":"2026-12-26T18:05:30Z",
            "message":{"role":"user","content":text}})
    };
    let reply = json!({"type":"assistant","timestamp":"2026-12-26T18:05:31Z",
        "message":{"role":"assistant","content":[{"type":"text","text":"ok"}]}});
    let mut rows = queued_rows();
    // Both kinds, the user row after the reply; then the same words again as
    // a message of its own, which stays.
    rows.push(user(
        "also fix the docs",
        "22222222-2222-4222-8222-222222222222",
    ));
    rows.push(user(
        "also fix the docs",
        "44444444-4444-4444-8444-444444444444",
    ));
    // An attachment that names no uuid is told by its words.
    rows.push(reply.clone());
    rows.push(user("continue", "55555555-5555-4555-8555-555555555555"));
    rows.push(
        json!({"type":"attachment","timestamp":"2026-12-26T18:05:32Z",
        "attachment":{"type":"queued_command","prompt":"continue"}}),
    );
    rows.push(reply.clone());
    rows.push(
        json!({"type":"attachment","timestamp":"2026-12-26T18:05:33Z",
        "attachment":{"type":"queued_command","prompt":"continue"}}),
    );
    let want = [
        "run the tests",
        "also fix the docs",
        "and this block",
        "also fix the docs",
        "continue",
        "continue",
    ];
    let (_dir, path) = transcript_fixture(&rows);
    assert_eq!(user_texts(&replay_transcript(&path).await.unwrap()), want);

    // The tailer reads them a pass at a time.
    let all: String = rows.iter().map(|row| format!("{row}\n")).collect();
    // Between the reply and the user row that repeats the queued message.
    let cut: usize = rows[..queued_rows().len()]
        .iter()
        .map(|row| row.to_string().len() + 1)
        .sum();
    let (store, conv) = (SessionStore::new(), ConversationStore::new());
    std::fs::write(&path, &all[..cut]).unwrap();
    tail_one(&store, &conv, "s", &path).await.unwrap();
    std::fs::write(&path, &all).unwrap();
    tail_one(&store, &conv, "s", &path).await.unwrap();
    assert_eq!(user_texts(&conv.snapshot("s").unwrap().1), want);
}

/// A repeat in the part of a long transcript that is read a page at a time,
/// where the page does not reach back to the message it repeats.
#[tokio::test]
async fn a_long_transcript_leaves_out_the_same_repeats() {
    let filler = "y".repeat(100 * 1024);
    let said_at = |n: usize| {
        json!({"type":"assistant","message":{"role":"assistant","content":[
            {"type":"text","text":format!("{n} {filler}")}]}})
    };
    let mut rows = queued_rows();
    rows.extend((0..20).map(said_at));
    rows.push(
        json!({"type":"user","uuid":"22222222-2222-4222-8222-222222222222",
        "message":{"role":"user","content":"also fix the docs"}}),
    );
    rows.extend((20..140).map(said_at));
    let (_dir, path) = transcript_fixture(&rows);
    let replay = replay_transcript_shared(&path).await.unwrap();
    assert!(replay.head.is_some(), "longer than what a replay holds");
    let log = ReplayedLog::new(replay, Preambles::default());
    let all = log.snapshot_window("s", None, None, Some(1000));
    assert_eq!(
        user_texts(&all.items),
        ["run the tests", "also fix the docs", "and this block"]
    );
    // Three messages, two calls and their results, a reply, 140 answers.
    assert_eq!(all.seq, 148);
    for before in [26, 29, 31] {
        let page = log.snapshot_window("s", None, Some(before), Some(3));
        assert_eq!(user_texts(&page.items), [""; 0]);
        let last = serde_json::to_string(page.items.last().unwrap()).unwrap();
        let n = before - 10;
        assert!(
            last.contains(&format!("\"{n} yy")),
            "{before}: {}",
            &last[..80]
        );
    }
}
