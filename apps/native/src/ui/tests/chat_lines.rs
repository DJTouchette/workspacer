//! Where a day and the unseen messages start: what shows, that opening goes
//! there, that it stays while reading, and that rows keep their places.
use super::*;
use wks_native::requests::{ContextRequest, SessionsRequest};

const MINUTE: i64 = 60_000;
const DAY: i64 = 24 * 60 * MINUTE;

/// A message three paragraphs tall, said `ago_ms` ago.
fn item(kind: &str, text: &str, ago_ms: i64) -> Item {
    Item {
        kind: kind.into(),
        text: format!("{text}\n\nMore of it.\n\nAnd the rest."),
        message_id: Some(text.replace(' ', "-")),
        timestamp: chrono::DateTime::from_timestamp_millis(timing::now_ms() - ago_ms)
            .map(|at| at.to_rfc3339()),
        ..Default::default()
    }
}

/// Twelve questions and answers, a minute apart; the last answer `ago_ms` ago.
fn talk(ago_ms: i64) -> Vec<Item> {
    (0..24)
        .map(|i| {
            let (kind, who) = [("user_message", "Question"), ("assistant_text", "Answer")][i % 2];
            item(
                kind,
                &format!("{who} {}", i / 2),
                ago_ms + (23 - i as i64) * MINUTE,
            )
        })
        .collect()
}

fn view(items: &[Item]) -> View {
    let mut view = state("a");
    view.conversation.transcript.snapshot(ConversationSnapshot {
        seq: items.len() as u64,
        first_seq: 1,
        items: items.to_vec(),
    });
    view
}

fn read_up_to(view: &mut View, ago_ms: Option<i64>) {
    let at = ago_ms.map(|ago| timing::now_ms() - ago);
    view.sessions
        .adopt_read(&serde_json::json!({"sessionId": "a", "at": at}));
}

struct Chat {
    workspace: Entity<Workspace>,
    visual: VisualTestContext,
    commands: tokio::sync::mpsc::Receiver<Command>,
    _updates: tokio::sync::watch::Sender<Arc<View>>,
}

impl Chat {
    fn new(cx: &mut TestAppContext) -> Self {
        let (workspace, mut visual, commands, _updates) = fixture(cx);
        visual.update(|window, _| window.activate_window());
        visual.run_until_parked();
        Self {
            workspace,
            visual,
            commands,
            _updates,
        }
    }
    fn show(&mut self, view: &View) {
        let view = Arc::new(view.clone());
        self.visual.update(|window, cx| {
            self.workspace
                .update(cx, |this, cx| this.update_view(view, window, cx))
        });
        self.visual.run_until_parked();
    }
    /// The words of the lines, by the row each stands over.
    fn lines(&self) -> Vec<(usize, String)> {
        self.workspace
            .read_with(&self.visual, |this, _| this.lines.words())
    }
    fn says(&self, lines: &[(usize, &str)]) {
        let shown = self.lines();
        let shown: Vec<_> = shown.iter().map(|(ix, s)| (*ix, s.as_str())).collect();
        assert_eq!(shown, lines);
    }
    fn top(&self) -> ListOffset {
        self.workspace
            .read_with(&self.visual, |this, _| this.list.logical_scroll_top())
    }
    fn follows(&self) -> bool {
        self.workspace
            .read_with(&self.visual, |this, _| this.follow)
    }
    fn wheel(&mut self, y: f32) {
        self.visual.simulate_event(gpui::ScrollWheelEvent {
            position: gpui::point(px(600.), px(300.)),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(y))),
            ..Default::default()
        });
        self.visual.run_until_parked();
    }
    /// What the chat asked about its marks: `None` a read, `Some` a mark.
    fn asked(&mut self) -> Vec<Option<i64>> {
        std::iter::from_fn(|| self.commands.try_recv().ok())
            .filter_map(|command| match command {
                Command::Request(ContextRequest::Sessions(SessionsRequest::Read { .. })) => {
                    Some(None)
                }
                Command::Request(ContextRequest::Sessions(SessionsRequest::MarkRead {
                    at,
                    ..
                })) => Some(Some(at)),
                _ => None,
            })
            .collect()
    }
}

#[gpui::test]
fn opening_reads_the_mark_first_then_goes_to_the_line(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx);
    let items = talk(MINUTE);
    let mut view = view(&items);
    chat.show(&view);
    // Not moved before it is read: that would clear what is unseen.
    assert_eq!(chat.asked(), [None]);
    chat.says(&[]);
    // Seen up to between Question 5 and Answer 5 (rows 10 and 11).
    read_up_to(&mut view, Some(MINUTE * 13 + MINUTE / 2));
    chat.show(&view);
    chat.says(&[(11, "7 new")]);
    assert_eq!(chat.top().item_ix, 11);
    assert!(!chat.follows());
    chat.visual
        .debug_bounds("chat-line:7 new")
        .expect("the line is drawn");
    let asked = chat.asked();
    assert_eq!(asked.len(), 1, "one mark, for all of it: {asked:?}");
    // The mark this window sent comes back, and takes no line away.
    read_up_to(&mut view, Some(0));
    chat.show(&view);
    chat.says(&[(11, "7 new")]);
    assert_eq!(chat.top().item_ix, 11);
}

#[gpui::test]
fn a_line_that_fits_on_the_screen_leaves_the_chat_at_its_end(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx);
    let mut view = view(&talk(MINUTE));
    read_up_to(&mut view, Some(MINUTE * 2 - MINUTE / 2));
    chat.show(&view);
    chat.says(&[(23, "1 new")]);
    chat.visual.update(|window, _| window.refresh());
    chat.visual.run_until_parked();
    assert!(chat.follows(), "everything shows, so it follows the chat");
    chat.visual
        .debug_bounds("last-transcript-row")
        .expect("the end shows");
    chat.visual
        .debug_bounds("chat-line:1 new")
        .expect("so does the line");
}

#[gpui::test]
fn nothing_is_new_in_a_chat_no_one_has_marked(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx);
    let mut view = view(&talk(MINUTE));
    read_up_to(&mut view, None);
    chat.show(&view);
    chat.says(&[]);
    assert!(chat.follows());
}

#[gpui::test]
fn the_line_stays_while_reading_and_goes_with_a_message_sent(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx);
    let mut items = talk(MINUTE);
    let mut first = view(&items);
    read_up_to(&mut first, Some(MINUTE * 13 + MINUTE / 2));
    chat.show(&first);
    let at = chat.top();
    // What comes while they read there is new too, and moves nothing.
    items.push(item("assistant_text", "Answer 12", 0));
    let mut next = view(&items);
    read_up_to(&mut next, Some(MINUTE / 2));
    chat.show(&next);
    chat.says(&[(11, "8 new")]);
    assert_eq!(
        (chat.top().item_ix, chat.top().offset_in_item),
        (at.item_ix, at.offset_in_item)
    );
    // Read to the end, it still stands; and what comes then was watched.
    chat.wheel(-50_000.);
    assert!(chat.follows());
    items.push(item("assistant_text", "Answer 13", 0));
    let mut last = view(&items);
    read_up_to(&mut last, Some(0));
    chat.show(&last);
    chat.says(&[(11, "8 new")]);
    // Their own message ends it.
    last.sessions.pending_messages = vec![wks_native::controller::PendingMessage {
        session: "a".into(),
        text: "Thanks".into(),
        number: 1,
        steered: false,
        now: false,
        queued: false,
        accepted: false,
        uuid: None,
        before: None,
        launch: false,
        up: false,
        after_roster: None,
        listed: false,
        resumed: false,
        unconfirmed: false,
        shown_at: std::time::Instant::now(),
        taken_at: None,
        doubt: None,
    }];
    chat.show(&last);
    chat.says(&[]);
    assert!(chat.follows());
}

#[gpui::test]
fn watched_live_nothing_is_new_and_in_the_background_it_is(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx);
    let mut items = talk(MINUTE);
    let mut first = view(&items);
    read_up_to(&mut first, Some(0));
    chat.show(&first);
    items.push(item("assistant_text", "Answer 12", 0));
    let mut next = view(&items);
    read_up_to(&mut next, Some(0));
    chat.show(&next);
    chat.says(&[]);
    chat.asked();

    chat.visual.deactivate_window();
    chat.visual.run_until_parked();
    // The reader's own message, sent from another client, is not new.
    items.push(item("user_message", "Question 13", -1));
    for n in 13..22 {
        items.push(item("assistant_text", &format!("Answer {n}"), -2 - n));
    }
    let mut away = view(&items);
    read_up_to(&mut away, Some(0));
    chat.show(&away);
    chat.says(&[(26, "9 new")]);
    assert_eq!(chat.asked(), [], "not marked while nobody looks");
    // Back: taken to where it starts, and marked.
    chat.visual.update(|window, _| window.activate_window());
    chat.visual.run_until_parked();
    assert_eq!(chat.top().item_ix, 26);
    assert_eq!(chat.asked().len(), 1);
}

#[gpui::test]
fn scrolled_up_new_messages_are_new_and_the_reader_stays_put(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx);
    let mut items = talk(MINUTE);
    let mut first = view(&items);
    read_up_to(&mut first, Some(0));
    chat.show(&first);
    chat.wheel(400.);
    assert!(!chat.follows());
    let at = chat.top();
    chat.asked();
    items.push(item("assistant_text", "Answer 12", -MINUTE));
    let mut next = view(&items);
    read_up_to(&mut next, Some(0));
    chat.show(&next);
    chat.says(&[(24, "1 new")]);
    assert_eq!(
        (chat.top().item_ix, chat.top().offset_in_item),
        (at.item_ix, at.offset_in_item)
    );
    assert_eq!(chat.asked(), []);
    // Scrolling down to it is what marks it.
    chat.wheel(-50_000.);
    assert_eq!(chat.asked().len(), 1);
}

#[gpui::test]
fn days_are_named_and_meet_the_unseen_line_in_one(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx);
    let mut items = vec![
        item("user_message", "Long ago", 3 * DAY),
        item("assistant_text", "Then", 3 * DAY - 1),
        item("user_message", "Later", DAY),
        item("assistant_text", "Reply", DAY - 1),
    ];
    // No time of its own: it starts nothing.
    items.push(Item {
        timestamp: None,
        ..item("assistant_text", "Untimed", 0)
    });
    items.push(item("assistant_text", "Overnight", 0));
    let mut view = view(&items);
    read_up_to(&mut view, Some(DAY / 2));
    chat.show(&view);
    let first = timing::day_label(timing::now_ms() - 3 * DAY, timing::now_ms());
    chat.says(&[(0, &first), (2, "Yesterday"), (5, "Today · 1 new")]);
    chat.visual
        .debug_bounds("chat-line:Today · 1 new")
        .expect("one line says both");
}

#[gpui::test]
fn a_chat_from_today_has_no_day_until_midnight_passes(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx);
    let mut view = view(&[
        item("user_message", "Hello", DAY + 1),
        item("assistant_text", "Hi", DAY),
    ]);
    read_up_to(&mut view, Some(0));
    chat.workspace
        .update(&mut chat.visual, |this, _| this.lines.pretend_day(1));
    chat.show(&view);
    chat.says(&[]);
    chat.workspace.update(&mut chat.visual, |this, cx| {
        this.lines.pass_midnight();
        cx.notify();
    });
    chat.visual.run_until_parked();
    chat.says(&[(0, "Yesterday")]);
    chat.visual
        .debug_bounds("chat-line:Yesterday")
        .expect("drawn as the day ends");
}

#[gpui::test]
fn older_pages_are_read_until_the_line_is_found(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx);
    let items = talk(MINUTE);
    let page = |from: usize| {
        let mut view = view(&[]);
        view.conversation.transcript.snapshot_page(
            ConversationSnapshot {
                seq: items.len() as u64,
                first_seq: 1,
                items: items[from..].to_vec(),
            },
            (from > 0).then_some(from as u64 + 1),
            false,
        );
        read_up_to(&mut view, Some(MINUTE * 13 + MINUTE / 2));
        view
    };
    let newest = page(16);
    assert!(newest.conversation.transcript.has_older);
    chat.show(&newest);
    chat.says(&[]);
    assert!(
        std::iter::from_fn(|| chat.commands.try_recv().ok())
            .any(|command| matches!(command, Command::LoadOlder)),
        "the line is further back"
    );
    chat.show(&page(0));
    chat.says(&[(11, "7 new")]);
    assert_eq!(chat.top().item_ix, 11);
}

/// Work folded away still carries the line that stands over it, and every row
/// keeps its index.
#[gpui::test]
fn a_line_shows_over_folded_work(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx);
    chat.workspace.update(&mut chat.visual, |this, _| {
        this.settings.simplified_chat = true;
    });
    let call = |id: &str, ago| {
        let at = item("tool_use", id, ago);
        [
            Item {
                id: id.into(),
                name: "Bash".into(),
                input: serde_json::json!({"command": "ls"}),
                ..at.clone()
            },
            Item {
                kind: "tool_result".into(),
                tool_use_id: id.into(),
                content: "ok".into(),
                ..at
            },
        ]
    };
    let mut items = vec![item("user_message", "Go", DAY)];
    items.extend(call("one", 5 * MINUTE));
    items.extend(call("two", 4 * MINUTE));
    items.push(item("assistant_text", "Done", MINUTE));
    let mut view = view(&items);
    read_up_to(&mut view, Some(DAY / 2));
    chat.show(&view);
    // Over "Worked for", which stands on the first call.
    chat.says(&[(0, "Yesterday"), (1, "Today · 1 new")]);
    let line = bounds_of(&mut chat.visual, "chat-line:Today · 1 new");
    let work = bounds_of(&mut chat.visual, "work-line");
    assert!(line.bottom() <= work.top() + px(1.));
}

/// The mark is kept without the reader asking, so one that cannot be sent says
/// nothing, and is tried again.
#[gpui::test]
fn a_mark_that_cannot_be_sent_shows_no_notice(cx: &mut TestAppContext) {
    let mut chat = Chat::new(cx);
    chat.commands.close();
    let mut view = view(&talk(MINUTE));
    chat.show(&view);
    read_up_to(&mut view, Some(10 * MINUTE));
    chat.show(&view);
    chat.workspace.read_with(&chat.visual, |this, _| {
        assert_eq!(this.local_notice, "");
    });
    assert!(chat.visual.debug_bounds("title-island").is_none());
}
