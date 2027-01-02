use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc, time::Duration};
use tokio::{net::TcpListener, sync::mpsc, time::timeout};
use tokio_tungstenite::{accept_async, tungstenite::Message};
use wks_native::requests::ContextRequest;
use wks_native::{
    controller::{Action, Command, Controller, View},
    dev::fixture_hub::event,
    wire::bus::{Client, Config, Event},
};
use workspacer_kernel::HUB_PROTOCOL;

const DEADLINE: Duration = Duration::from_secs(5);

struct Frame {
    value: Value,
    send: mpsc::Sender<Message>,
}
impl Frame {
    async fn result(&self, value: Value) {
        self.send
            .send(Message::Text(
                json!({"op":"result", "id":self.value["id"], "result":value}).to_string(),
            ))
            .await
            .unwrap();
    }
    async fn event(&self, topic: &str, value: Value) {
        self.send.send(event(topic, value)).await.unwrap();
    }
}

/// The model alias table is one per process, and every connection in this
/// binary forgets its guessed names. A test that reads those names holds
/// it alone ([`Hub::alone`]); every other test that connects shares it, so
/// none connects while such a test runs. That is every test here that
/// connects anything: through [`Hub`], or with [`alias_turn`] when it
/// serves its own socket.
static ALIAS_TABLE: std::sync::LazyLock<Arc<tokio::sync::RwLock<()>>> =
    std::sync::LazyLock::new(Default::default);

#[allow(dead_code)]
enum AliasGuard {
    Shared(tokio::sync::OwnedRwLockReadGuard<()>),
    Alone(tokio::sync::OwnedRwLockWriteGuard<()>),
}

/// One test's turn at the alias table, shared by every hub it makes: a
/// second hub in the same test never waits for the lock again (behind a
/// test queued for it alone, that wait would be on itself).
struct AliasTurn {
    alone: bool,
    _guard: AliasGuard,
}

thread_local! {
    /// The turn the test on this thread holds. Each test runs on its own
    /// current-thread runtime, so its hubs (and tasks) share this thread.
    static TURN: std::cell::RefCell<std::sync::Weak<AliasTurn>> =
        const { std::cell::RefCell::new(std::sync::Weak::new()) };
}

/// This test's turn at the alias table: the one it already holds, or a
/// new one once no test that holds it alone (`alone`: once none holds it
/// at all) is connected.
async fn alias_turn(alone: bool) -> Arc<AliasTurn> {
    if let Some(turn) = TURN.with(|held| held.borrow().upgrade()) {
        assert!(
            turn.alone || !alone,
            "Hub::alone must be the first hub of its test: this test already shares the alias table, and waiting to hold it alone would wait on itself"
        );
        return turn;
    }
    let guard = if alone {
        AliasGuard::Alone(ALIAS_TABLE.clone().write_owned().await)
    } else {
        AliasGuard::Shared(ALIAS_TABLE.clone().read_owned().await)
    };
    let turn = Arc::new(AliasTurn {
        alone,
        _guard: guard,
    });
    TURN.with(|held| *held.borrow_mut() = Arc::downgrade(&turn));
    turn
}

struct Hub {
    config: Config,
    frames: mpsc::Receiver<Frame>,
    task: tokio::task::JoinHandle<()>,
    _aliases: Arc<AliasTurn>,
}
impl Drop for Hub {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Hub {
    async fn new() -> Self {
        Self::serving(false, alias_turn(false).await).await
    }
    /// Serves every accepted client at once, for several controllers on one hub.
    async fn shared() -> Self {
        Self::serving(true, alias_turn(false).await).await
    }
    /// A hub for a test that reads the process-wide alias names: no other
    /// test in this binary is connected while it lives. It must be the
    /// test's first hub (a later one shares its turn).
    async fn alone() -> Self {
        Self::serving(false, alias_turn(true).await).await
    }
    async fn serving(concurrent: bool, aliases: Arc<AliasTurn>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config =
            Config::new(format!("ws://{}/bus", listener.local_addr().unwrap()), None).unwrap();
        let (send, frames) = mpsc::channel(128);
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let connection = serve_connection(stream, send.clone());
                if concurrent {
                    tokio::spawn(connection);
                } else {
                    connection.await;
                }
            }
        });
        Self {
            config,
            frames,
            task,
            _aliases: aliases,
        }
    }
    async fn frame(&mut self, op: &str, method: Option<&str>) -> Frame {
        timeout(DEADLINE, async {
            loop {
                let frame = self.frames.recv().await.unwrap();
                if !frame.send.is_closed()
                    && frame.value["op"] == op
                    && method.is_none_or(|m| frame.value["method"] == m)
                {
                    return frame;
                }
            }
        })
        .await
        .expect("expected protocol frame")
    }

    /// The next `launch.models` call for `provider` (`None`: Claude's
    /// catalog, which every connect also reads), skipping the others.
    async fn models(&mut self, provider: Option<&str>) -> Frame {
        loop {
            let frame = self.frame("call", Some("launch.models")).await;
            if frame.value["params"]["provider"].as_str() == provider {
                return frame;
            }
        }
    }
}

async fn serve_connection(stream: tokio::net::TcpStream, send: mpsc::Sender<Frame>) {
    serve_saying(
        stream,
        send,
        json!({"op":"hello","hubProtocol":HUB_PROTOCOL}),
    )
    .await
}

async fn serve_saying(stream: tokio::net::TcpStream, send: mpsc::Sender<Frame>, hello: Value) {
    let Ok(mut socket) = accept_async(stream).await else {
        return;
    };
    socket.send(Message::Text(hello.to_string())).await.unwrap();
    let (tx, mut rx) = mpsc::channel(128);
    loop {
        tokio::select! {
            message = socket.next() => match message {
                Some(Ok(Message::Text(text))) => {
                    let value = serde_json::from_str(&text).unwrap();
                    if send.send(Frame {value, send:tx.clone()}).await.is_err() { return; }
                }
                Some(Ok(Message::Ping(p))) => { let _ = socket.send(Message::Pong(p)).await; }
                _ => break,
            },
            Some(message) = rx.recv() => {
                let close = matches!(message, Message::Close(_));
                if socket.send(message).await.is_err() { break; }
                if close {
                    // Finish the close handshake as a real hub does. Dropping
                    // the socket at once resets it under a client still
                    // writing its connect-time calls, which can then read the
                    // reset before the close code (a 4001 pause seen as a
                    // plain disconnect). What it sent meanwhile predates the
                    // close and is not forwarded.
                    let _ = timeout(Duration::from_secs(2), async {
                        while let Some(Ok(_)) = socket.next().await {}
                    })
                    .await;
                    break;
                }
            }
        }
    }
}

async fn connected(events: &async_channel::Receiver<Event>) {
    timeout(DEADLINE, async {
        while !matches!(events.recv().await.unwrap(), Event::Connected) {}
    })
    .await
    .unwrap();
}

/// The next queued frame sent on a connection that is still open. A call the
/// client sent just before the hub closed it (a connect-time read the drain
/// did not catch yet) arrives late on the closed connection; it did not wake
/// a paused host, so it is skipped, as `Hub::frame` skips it.
fn live_frame(hub: &mut Hub) -> Option<Frame> {
    while let Ok(frame) = hub.frames.try_recv() {
        if !frame.send.is_closed() {
            return Some(frame);
        }
    }
    None
}

async fn view(controller: &Controller, predicate: impl Fn(&View) -> bool) -> Arc<View> {
    let mut views = controller.views.clone();
    timeout(DEADLINE, async {
        loop {
            let next = views.borrow_and_update().clone();
            if predicate(&next) {
                return next;
            }
            views.changed().await.unwrap();
        }
    })
    .await
    .expect("expected controller view")
}

/// A controller whose user opens `id` as soon as it is listed: a fleet read
/// opens nothing by itself.
fn opening(config: Config, id: &'static str) -> Controller {
    let controller = Controller::start(config);
    let user = controller.clone();
    tokio::spawn(async move {
        view(&user, |v| v.sessions.roster.iter().any(|s| s.id == *id)).await;
        user.command(Command::Select(id.into())).unwrap();
    });
    controller
}

fn session(id: &str) -> Value {
    json!({"sessionId":id,"mode":"input","transport":"stream","cwd":"/test"})
}
fn snapshot(seq: u64, text: &str) -> Value {
    json!({"seq":seq,"first_seq":1,"items":[{"kind":"assistant_text","text":text}]})
}

/// A second hub in one test shares the turn the first took at the alias
/// table: it never waits for the lock again, even behind a test queued to
/// hold it alone (which waits for this one, so that wait would never end).
#[tokio::test]
async fn a_second_hub_in_a_test_shares_its_turn_at_the_alias_table() {
    let first = Hub::new().await;
    let (queued, waiting) = std::sync::mpsc::channel();
    let alone = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async move {
                let _ = queued.send(());
                let _turn = alias_turn(true).await;
            });
    });
    waiting.recv().unwrap();
    // Until that test's wait for the table alone is queued behind this one.
    timeout(DEADLINE, async {
        while ALIAS_TABLE.try_read().is_ok() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the other test queued");
    let second = timeout(DEADLINE, Hub::shared())
        .await
        .expect("a second hub does not wait on its own test");
    drop((first, second));
    alone.join().unwrap();
}

/// A test that needs the alias table alone asks for it first: asked after
/// a shared hub, it fails at once and says so instead of waiting forever.
#[tokio::test]
#[should_panic(expected = "Hub::alone must be the first hub of its test")]
async fn a_hub_alone_after_a_shared_one_fails_fast() {
    let _shared = Hub::new().await;
    // Bounded: without the check this would wait on its own test, and a
    // wait that ends without the panic fails the test instead of hanging.
    let _alone = timeout(DEADLINE, Hub::alone()).await;
}

#[tokio::test]
async fn bounded_calls_timeout_and_false_success_is_an_error() {
    let mut hub = Hub::new().await;
    hub.config.call_timeout = Duration::from_millis(100);
    let (client, events) = Client::start(hub.config.clone());
    connected(&events).await;
    let c = client.clone();
    let call = tokio::spawn(async move {
        c.call("sessions.sendMessage", json!({"text":"hello"}))
            .await
    });
    let frame = hub.frame("call", None).await;
    frame
        .result(json!({"ok":false,"error":"session stopped"}))
        .await;
    assert!(
        call.await
            .unwrap()
            .unwrap_err()
            .to_string()
            .contains("session stopped")
    );
    let c = client.clone();
    let call = tokio::spawn(async move { c.call("sessions.sendMessage", json!({})).await });
    let _frame = hub.frame("call", None).await;
    let error = call.await.unwrap().unwrap_err().to_string();
    assert!(error.contains("unknown"), "{error}");
}

#[tokio::test]
async fn disconnect_fails_mutation_and_never_replays_it() {
    let mut hub = Hub::new().await;
    let (client, events) = Client::start(hub.config.clone());
    connected(&events).await;
    client
        .topics(BTreeSet::from(["sessions.snapshot".into()]))
        .await
        .unwrap();
    let c = client.clone();
    let call =
        tokio::spawn(async move { c.call("sessions.sendMessage", json!({"text":"once"})).await });
    let frame = hub.frame("call", None).await;
    frame.send.send(Message::Close(None)).await.unwrap();
    assert!(
        call.await
            .unwrap()
            .unwrap_err()
            .to_string()
            .contains("unknown")
    );
    connected(&events).await;
    let subscription = hub.frame("subscribe", None).await;
    assert_eq!(subscription.value["topics"], json!(["sessions.snapshot"]));
    let c = client.clone();
    let read = tokio::spawn(async move { c.call("sessions.snapshots", json!({})).await });
    let next = hub.frame("call", None).await;
    assert_eq!(next.value["method"], "sessions.snapshots");
    next.result(json!([])).await;
    read.await.unwrap().unwrap();
}

#[tokio::test]
async fn session_loading_and_read_retry_follow_actual_replies() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    view(&controller, |v| v.shell.connected && v.sessions.loading).await;
    fleet.result(json!([session("a")])).await;
    let read = hub.frame("call", Some("sessions.conversation")).await;
    view(&controller, |v| {
        !v.sessions.loading && v.conversation.loading
    })
    .await;
    read.send
        .send(Message::Text(
            json!({"op":"error", "id":read.value["id"], "error":"Read failed"}).to_string(),
        ))
        .await
        .unwrap();
    view(&controller, |v| {
        !v.conversation.loading && v.shell.notice.starts_with("Conversation unavailable:")
    })
    .await;
    controller.command(Command::Refresh).unwrap();
    let retry_fleet = hub.frame("call", Some("sessions.snapshots")).await;
    let retry_read = hub.frame("call", Some("sessions.conversation")).await;
    view(&controller, |v| {
        v.sessions.loading && v.conversation.loading
    })
    .await;
    retry_fleet.result(json!([session("a")])).await;
    retry_read
        .result(snapshot(1, "Recovered conversation"))
        .await;
    let recovered = view(&controller, |v| {
        !v.sessions.loading && !v.conversation.loading && !v.conversation.transcript.rows.is_empty()
    })
    .await;
    assert!(recovered.shell.notice.is_empty());
}

fn page(seq: u64, first: u64, count: u64) -> Value {
    let items: Vec<Value> = (first..first + count)
        .map(|n| json!({"kind":"user_message","text":format!("message {n}")}))
        .collect();
    json!({"seq":seq,"first_seq":1,"window_first_seq":first,"items":items})
}

/// A `beforeSeq` reply: the page, with the cursor echoed.
fn older_page(seq: u64, first: u64, count: u64, before: u64) -> Value {
    let mut value = page(seq, first, count);
    value["before"] = json!(before);
    value
}

#[tokio::test]
async fn conversations_open_on_the_newest_page_and_page_back_by_cursor() {
    use wks_native::controller::CONVERSATION_PAGE;
    let page_size = CONVERSATION_PAGE as u64;
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([session("a")]))
        .await;
    let read = hub.frame("call", Some("sessions.conversation")).await;
    assert_eq!(read.value["params"]["limit"], CONVERSATION_PAGE);
    assert!(read.value["params"]["beforeSeq"].is_null());
    // 500 retained items; the newest page starts at 301.
    read.result(page(500, 500 - page_size + 1, page_size)).await;
    let opened = view(&controller, |v| {
        !v.conversation.loading && !v.conversation.transcript.rows.is_empty()
    })
    .await;
    assert!(opened.conversation.transcript.has_older);
    assert_eq!(opened.conversation.transcript.rows.len(), CONVERSATION_PAGE);
    controller.command(Command::LoadOlder).unwrap();
    // The page before the window held, not the window again.
    let older = hub.frame("call", Some("sessions.conversation")).await;
    assert_eq!(older.value["params"]["beforeSeq"], 301);
    assert_eq!(older.value["params"]["limit"], CONVERSATION_PAGE);
    view(&controller, |v| v.conversation.loading_older).await;
    older.result(older_page(500, 101, page_size, 301)).await;
    let widened = view(&controller, |v| {
        !v.conversation.loading_older && v.conversation.transcript.rows.len() > CONVERSATION_PAGE
    })
    .await;
    assert!(widened.conversation.transcript.has_older);
    assert_eq!(
        widened.conversation.transcript.rows.len(),
        2 * CONVERSATION_PAGE
    );
    assert_eq!(
        widened.conversation.transcript.rows.front().unwrap().text,
        "message 101"
    );
    // Rows already on screen keep their keys, so the reader's anchor holds.
    let newest = opened.conversation.transcript.rows.back().unwrap().key;
    assert_eq!(
        widened.conversation.transcript.rows.back().unwrap().key,
        newest
    );
    controller.command(Command::LoadOlder).unwrap();
    let rest = hub.frame("call", Some("sessions.conversation")).await;
    assert_eq!(rest.value["params"]["beforeSeq"], 101);
    assert_eq!(rest.value["params"]["limit"], CONVERSATION_PAGE);
    rest.result(older_page(500, 1, 100, 101)).await;
    let all = view(&controller, |v| {
        !v.conversation.loading_older && v.conversation.transcript.rows.len() == 500
    })
    .await;
    assert!(
        !all.conversation.transcript.has_older,
        "the whole log is loaded"
    );
    assert!(!all.conversation.transcript.omitted);
    let texts: Vec<String> = all
        .conversation
        .transcript
        .rows
        .iter()
        .map(|r| r.text.clone())
        .collect();
    let expected: Vec<String> = (1..=500).map(|n| format!("message {n}")).collect();
    assert_eq!(
        texts, expected,
        "every item once, in order, across both seams"
    );
}

#[tokio::test]
async fn a_hub_without_the_cursor_pages_by_rereading_a_larger_window() {
    use wks_native::controller::CONVERSATION_PAGE;
    let page_size = CONVERSATION_PAGE as u64;
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([session("a")]))
        .await;
    hub.frame("call", Some("sessions.conversation"))
        .await
        .result(page(500, 500 - page_size + 1, page_size))
        .await;
    let opened = view(&controller, |v| {
        !v.conversation.loading && !v.conversation.transcript.rows.is_empty()
    })
    .await;
    controller.command(Command::LoadOlder).unwrap();
    // It ignores `beforeSeq`: the newest page again, and no echo.
    let ignored = hub.frame("call", Some("sessions.conversation")).await;
    assert_eq!(ignored.value["params"]["beforeSeq"], 301);
    ignored
        .result(page(500, 500 - page_size + 1, page_size))
        .await;
    // So the client asks the old way, without leaving the reader waiting.
    let wider = hub.frame("call", Some("sessions.conversation")).await;
    assert!(wider.value["params"]["beforeSeq"].is_null());
    assert_eq!(wider.value["params"]["limit"], 2 * CONVERSATION_PAGE);
    wider
        .result(page(500, 500 - 2 * page_size + 1, 2 * page_size))
        .await;
    let widened = view(&controller, |v| {
        !v.conversation.loading_older
            && v.conversation.transcript.rows.len() == 2 * CONVERSATION_PAGE
    })
    .await;
    assert!(widened.conversation.transcript.has_older);
    let newest = opened.conversation.transcript.rows.back().unwrap().key;
    assert_eq!(
        widened.conversation.transcript.rows.back().unwrap().key,
        newest
    );
    // And does not try the cursor on this hub again.
    controller.command(Command::LoadOlder).unwrap();
    let rest = hub.frame("call", Some("sessions.conversation")).await;
    assert!(rest.value["params"]["beforeSeq"].is_null());
    assert_eq!(rest.value["params"]["limit"], 3 * CONVERSATION_PAGE);
    rest.result(page(500, 1, 500)).await;
    let all = view(&controller, |v| {
        !v.conversation.loading_older && v.conversation.transcript.rows.len() == 500
    })
    .await;
    assert!(!all.conversation.transcript.has_older);
}

#[tokio::test]
async fn daemons_without_paging_read_completely_and_never_offer_older_pages() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([session("a")]))
        .await;
    hub.frame("call", Some("sessions.conversation"))
        .await
        .result(snapshot(3, "An older daemon ignores limit"))
        .await;
    let v = view(&controller, |v| {
        !v.conversation.loading && !v.conversation.transcript.rows.is_empty()
    })
    .await;
    assert!(!v.conversation.transcript.has_older);
    controller.command(Command::LoadOlder).unwrap();
    // No read follows; the next frame is the next unrelated call, if any.
    assert!(
        timeout(
            Duration::from_millis(300),
            hub.frame("call", Some("sessions.conversation"))
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn subagent_view_reads_the_child_ignores_parent_deltas_and_returns() {
    use wks_native::controller::ChildTarget;
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let mut parent = session("a");
    parent["subagents"] = json!([{"id":"task-1","description":"Audit","status":"running"}]);
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([parent]))
        .await;
    let read = hub.frame("call", Some("sessions.conversation")).await;
    read.result(snapshot(5, "Parent reply")).await;
    view(&controller, |v| {
        v.conversation
            .transcript
            .rows
            .iter()
            .any(|r| r.text == "Parent reply")
    })
    .await;

    controller
        .command(Command::ViewChild(Some(ChildTarget {
            parent: "a".into(),
            agent: "task-1".into(),
        })))
        .unwrap();
    let child = hub
        .frame("call", Some("sessions.subagentConversation"))
        .await;
    assert_eq!(child.value["params"]["sessionId"], "a");
    assert_eq!(child.value["params"]["agentId"], "task-1");
    child
        .result(
            json!({"session_id":"a","agent_id":"task-1","seq":2,"first_seq":1,
            "items":[{"kind":"assistant_text","text":"Child finding"}]}),
        )
        .await;
    let v = view(&controller, |v| {
        v.sessions.child.is_some()
            && v.conversation
                .transcript
                .rows
                .iter()
                .any(|r| r.text == "Child finding")
    })
    .await;
    assert!(
        !v.conversation
            .transcript
            .rows
            .iter()
            .any(|r| r.text == "Parent reply")
    );
    // Parent deltas while the child is shown never land in its transcript.
    child
        .event(
            "sessions.conversation.a",
            json!({"session_id":"a","seq":6,"items":[{"kind":"assistant_text","text":"Parent moved on"}]}),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let v = controller.views.borrow().clone();
    assert!(
        !v.conversation
            .transcript
            .rows
            .iter()
            .any(|r| r.text == "Parent moved on")
    );

    controller.command(Command::ViewChild(None)).unwrap();
    let back = hub.frame("call", Some("sessions.conversation")).await;
    assert_eq!(back.value["params"]["sessionId"], "a");
    back.result(snapshot(6, "Parent moved on")).await;
    let v = view(&controller, |v| {
        v.sessions.child.is_none()
            && v.conversation
                .transcript
                .rows
                .iter()
                .any(|r| r.text == "Parent moved on")
    })
    .await;
    assert!(
        !v.conversation
            .transcript
            .rows
            .iter()
            .any(|r| r.text == "Child finding")
    );
}

fn child_reply(agent: &str, seq: u64, texts: &[&str]) -> Value {
    json!({"session_id":"a","agent_id":agent,"seq":seq,"first_seq":1,
        "items":texts.iter().map(|t| json!({"kind":"assistant_text","text":t})).collect::<Vec<_>>()})
}

fn shows(v: &View, child: Option<&str>, text: &str) -> bool {
    v.sessions.child.as_ref().map(|c| c.agent.as_str()) == child
        && v.conversation
            .transcript
            .rows
            .iter()
            .any(|r| r.text == text)
}

/// While a subagent runs its transcript is polled for what is new in it, not
/// sent whole every time; a hub that does not know to is still understood.
#[tokio::test]
async fn a_running_child_is_polled_only_for_what_came_after() {
    use wks_native::controller::ChildTarget;
    const READ: &str = "sessions.subagentConversation";
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let mut parent = session("a");
    parent["subagents"] = json!([{"id":"t1","description":"Audit","status":"running"}]);
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([parent]))
        .await;
    hub.frame("call", Some("sessions.conversation"))
        .await
        .result(snapshot(5, "Parent reply"))
        .await;
    view(&controller, |v| shows(v, None, "Parent reply")).await;
    controller
        .command(Command::ViewChild(Some(ChildTarget {
            parent: "a".into(),
            agent: "t1".into(),
        })))
        .unwrap();
    let rest = |since: u64, seq: u64, texts: &[&str]| {
        let mut reply = child_reply("t1", seq, texts);
        reply["since"] = json!(since);
        reply
    };
    let texts = |v: &View| -> Vec<String> {
        let rows = &v.conversation.transcript.rows;
        rows.iter().map(|r| r.text.clone()).collect()
    };

    // Entered: whole.
    let read = hub.frame("call", Some(READ)).await;
    assert_eq!(read.value["params"].get("sinceSeq"), None);
    read.result(child_reply("t1", 2, &["one", "two"])).await;
    view(&controller, |v| shows(v, Some("t1"), "two")).await;

    // Polled: only what came after, which lands behind the rows held.
    let read = hub.frame("call", Some(READ)).await;
    assert_eq!(read.value["params"]["sinceSeq"], 2);
    read.result(rest(2, 3, &["three"])).await;
    let v = view(&controller, |v| shows(v, Some("t1"), "three")).await;
    assert_eq!(texts(&v), ["one", "two", "three"]);

    // Nothing new, and then a hub that sent the whole of it all the same.
    let read = hub.frame("call", Some(READ)).await;
    assert_eq!(read.value["params"]["sinceSeq"], 3);
    read.result(rest(3, 3, &[])).await;
    let read = hub.frame("call", Some(READ)).await;
    assert_eq!(read.value["params"]["sinceSeq"], 3);
    read.result(child_reply("t1", 4, &["one", "two", "three", "four"]))
        .await;
    let v = view(&controller, |v| shows(v, Some("t1"), "four")).await;
    assert_eq!(texts(&v), ["one", "two", "three", "four"]);

    // Items that do not follow on from the rows held: read whole at once.
    let read = hub.frame("call", Some(READ)).await;
    assert_eq!(read.value["params"]["sinceSeq"], 4);
    read.result(rest(4, 9, &["nine"])).await;
    let read = hub.frame("call", Some(READ)).await;
    assert_eq!(read.value["params"].get("sinceSeq"), None);
    read.result(child_reply("t1", 2, &["new one", "new two"]))
        .await;
    let v = view(&controller, |v| shows(v, Some("t1"), "new two")).await;
    assert_eq!(texts(&v), ["new one", "new two"]);

    // Asked for by hand: the whole of it.
    controller.command(Command::Refresh).unwrap();
    let read = hub.frame("call", Some(READ)).await;
    assert_eq!(read.value["params"].get("sinceSeq"), None);
}

#[tokio::test]
async fn returning_to_a_parent_or_child_shows_it_at_once_and_still_reconciles() {
    use wks_native::controller::ChildTarget;
    let target = |agent: &str| {
        Command::ViewChild(Some(ChildTarget {
            parent: "a".into(),
            agent: agent.into(),
        }))
    };
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let mut parent = session("a");
    parent["subagents"] = json!([
        {"id":"t1","description":"First","status":"complete"},
        {"id":"t2","description":"Second","status":"complete"}
    ]);
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([parent]))
        .await;
    hub.frame("call", Some("sessions.conversation"))
        .await
        .result(snapshot(5, "Parent reply"))
        .await;
    view(&controller, |v| shows(v, None, "Parent reply")).await;

    controller.command(target("t1")).unwrap();
    // Never seen before: nothing to show until its read lands.
    let v = view(&controller, |v| v.sessions.child.is_some()).await;
    assert!(v.conversation.loading && v.conversation.transcript.rows.is_empty());
    hub.frame("call", Some("sessions.subagentConversation"))
        .await
        .result(child_reply("t1", 1, &["First finding"]))
        .await;
    view(&controller, |v| shows(v, Some("t1"), "First finding")).await;

    controller.command(target("t2")).unwrap();
    hub.frame("call", Some("sessions.subagentConversation"))
        .await
        .result(child_reply("t2", 1, &["Second finding"]))
        .await;
    view(&controller, |v| shows(v, Some("t2"), "Second finding")).await;

    // Back to the first child: its held rows show before the hub answers,
    // and the read it still issues folds into them.
    controller.command(target("t1")).unwrap();
    let v = view(&controller, |v| {
        v.sessions.child.as_ref().is_some_and(|c| c.agent == "t1")
    })
    .await;
    assert!(
        !v.conversation.loading,
        "a held child shows without a loading state"
    );
    assert_eq!(
        v.conversation
            .transcript
            .rows
            .iter()
            .map(|r| r.text.as_str())
            .collect::<Vec<_>>(),
        ["First finding"],
        "only that child's own rows"
    );
    let read = hub
        .frame("call", Some("sessions.subagentConversation"))
        .await;
    assert_eq!(read.value["params"]["agentId"], "t1");
    read.result(child_reply("t1", 2, &["First finding", "First, continued"]))
        .await;
    let v = view(&controller, |v| shows(v, Some("t1"), "First, continued")).await;
    assert_eq!(v.conversation.transcript.rows.len(), 2);

    // The parent too, with its reconciling read of the same window.
    controller.command(Command::ViewChild(None)).unwrap();
    let v = view(&controller, |v| v.sessions.child.is_none()).await;
    assert!(!v.conversation.loading);
    assert!(shows(&v, None, "Parent reply"));
    assert!(!shows(&v, None, "First finding"));
    let read = hub.frame("call", Some("sessions.conversation")).await;
    assert_eq!(read.value["params"]["sessionId"], "a");
    read.result(json!({"seq":7,"first_seq":1,"items":[
        {"kind":"assistant_text","text":"Parent reply"},
        {"kind":"user_message","text":"Continue"},
        {"kind":"assistant_text","text":"Parent moved on"}
    ]}))
    .await;
    view(&controller, |v| shows(v, None, "Parent moved on")).await;

    // Held rows never outlive their connection.
    controller.command(target("t2")).unwrap();
    let read = hub
        .frame("call", Some("sessions.subagentConversation"))
        .await;
    read.result(child_reply("t2", 1, &["Second finding"])).await;
    view(&controller, |v| shows(v, Some("t2"), "Second finding")).await;
    read.send.send(Message::Close(None)).await.unwrap();
    view(&controller, |v| !v.shell.connected).await;
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([parent]))
        .await;
    hub.frame("call", Some("sessions.subagentConversation"))
        .await
        .result(child_reply("t2", 1, &["Second finding"]))
        .await;
    view(&controller, |v| {
        v.shell.connected && shows(v, Some("t2"), "Second finding")
    })
    .await;
    controller.command(target("t1")).unwrap();
    let v = view(&controller, |v| {
        v.sessions.child.as_ref().is_some_and(|c| c.agent == "t1")
    })
    .await;
    assert!(v.conversation.loading && v.conversation.transcript.rows.is_empty());
}

/// A session shown earlier in this connection comes back at once (no
/// loader), with the pages the user had loaded, and is still reconciled by
/// the usual read. One never settled, or from an earlier connection, is not.
#[tokio::test]
async fn returning_to_a_session_shows_its_held_rows_at_once_and_still_reconciles() {
    let texts = |v: &View| {
        v.conversation
            .transcript
            .rows
            .iter()
            .map(|r| r.text.clone())
            .collect::<Vec<_>>()
    };
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([session("a"), session("b"), session("c")]))
        .await;
    let read = hub.frame("call", Some("sessions.conversation")).await;
    assert_eq!(read.value["params"]["sessionId"], "a");
    read.result(page(400, 201, 200)).await;
    let v = view(&controller, |v| v.conversation.transcript.rows.len() == 200).await;
    assert!(v.conversation.transcript.has_older);
    // One older page, so the window held is wider than a fresh open's.
    controller.command(Command::LoadOlder).unwrap();
    let older = hub.frame("call", Some("sessions.conversation")).await;
    older.result(older_page(400, 1, 200, 201)).await;
    view(&controller, |v| v.conversation.transcript.rows.len() == 400).await;

    // Never shown before: a loader until its read lands.
    controller.command(Command::Select("b".into())).unwrap();
    let v = view(&controller, |v| v.selected_id() == Some("b")).await;
    assert!(v.conversation.loading && v.conversation.transcript.rows.is_empty());
    hub.frame("call", Some("sessions.conversation"))
        .await
        .result(snapshot(3, "Session B"))
        .await;
    view(&controller, |v| texts(v) == ["Session B"]).await;

    // Left while still loading: nothing of "c" is held.
    controller.command(Command::Select("c".into())).unwrap();
    let unanswered = hub.frame("call", Some("sessions.conversation")).await;
    assert_eq!(unanswered.value["params"]["sessionId"], "c");

    // Back to "a": its rows show before the hub answers.
    controller.command(Command::Select("a".into())).unwrap();
    let v = view(&controller, |v| v.selected_id() == Some("a")).await;
    assert!(!v.conversation.loading, "a held session shows no loader");
    assert_eq!(v.conversation.transcript.rows.len(), 400);
    let keys = v
        .conversation
        .transcript
        .rows
        .iter()
        .map(|r| r.key)
        .collect::<Vec<_>>();
    let read = hub.frame("call", Some("sessions.conversation")).await;
    assert_eq!(read.value["params"]["sessionId"], "a");
    assert_eq!(
        read.value["params"]["limit"], 400,
        "the reconciling read keeps the pages loaded"
    );
    // The answer for "c" lands late and is fenced out.
    unanswered.result(snapshot(9, "Session C")).await;
    read.result(page(401, 2, 400)).await;
    let v = view(&controller, |v| {
        v.conversation.transcript.seq == Some(401) && !v.conversation.loading
    })
    .await;
    assert!(!texts(&v).contains(&"Session C".to_owned()));
    assert_eq!(v.conversation.transcript.rows.len(), 400);
    assert_eq!(v.conversation.transcript.rows[399].text, "message 401");
    assert_eq!(
        v.conversation.transcript.rows[398].key, keys[399],
        "rows keep their identity through the reconciling read"
    );

    // "c" was never settled, so it loads again; "b" is still held.
    controller.command(Command::Select("c".into())).unwrap();
    let v = view(&controller, |v| v.selected_id() == Some("c")).await;
    assert!(v.conversation.loading && v.conversation.transcript.rows.is_empty());
    let read = hub.frame("call", Some("sessions.conversation")).await;
    read.result(snapshot(9, "Session C")).await;
    view(&controller, |v| texts(v) == ["Session C"]).await;
    controller.command(Command::Select("b".into())).unwrap();
    let v = view(&controller, |v| v.selected_id() == Some("b")).await;
    assert!(!v.conversation.loading);
    assert_eq!(texts(&v), ["Session B"]);
    let read = hub.frame("call", Some("sessions.conversation")).await;
    read.result(snapshot(3, "Session B")).await;

    // Held rows never outlive their connection.
    read.send.send(Message::Close(None)).await.unwrap();
    view(&controller, |v| !v.shell.connected).await;
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([session("a"), session("b"), session("c")]))
        .await;
    hub.frame("call", Some("sessions.conversation"))
        .await
        .result(snapshot(3, "Session B"))
        .await;
    view(&controller, |v| {
        v.shell.connected && texts(v) == ["Session B"]
    })
    .await;
    controller.command(Command::Select("a".into())).unwrap();
    let v = view(&controller, |v| v.selected_id() == Some("a")).await;
    assert!(v.conversation.loading && v.conversation.transcript.rows.is_empty());
}

#[tokio::test]
async fn controller_reconciles_snapshot_races_gaps_and_stale_selection() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    fleet
        .event(
            "sessions.snapshot",
            json!({"sessionId":"a","label":"Fresh label"}),
        )
        .await;
    fleet.result(json!([session("a"), session("b")])).await;
    let initial = hub.frame("call", Some("sessions.conversation")).await;
    assert_eq!(initial.value["params"]["sessionId"], "a");
    initial
        .event(
            "sessions.conversation.a",
            json!({"seq":11,"items":[{"kind":"assistant_text","text":" world"}]}),
        )
        .await;
    initial.result(snapshot(10, "hello")).await;
    let next = view(&controller, |v| v.conversation.transcript.seq == Some(11)).await;
    assert_eq!(next.conversation.transcript.rows[0].text, "hello world");
    assert_eq!(next.sessions.roster[0].label, "Fresh label");

    initial
        .event(
            "sessions.conversation.a",
            json!({"seq":13,"items":[{"kind":"assistant_text","text":" gap"}]}),
        )
        .await;
    let resync = hub.frame("call", Some("sessions.conversation")).await;
    controller.command(Command::Select("b".into())).unwrap();
    let changed = hub.frame("call", Some("sessions.conversation")).await;
    assert_eq!(changed.value["params"]["sessionId"], "b");
    changed.result(snapshot(2, "Session B")).await;
    view(&controller, |v| {
        v.selected_id() == Some("b") && v.conversation.transcript.seq == Some(2)
    })
    .await;
    resync.result(snapshot(13, "Stale session A")).await;
    changed
        .event(
            "sessions.conversation.b",
            json!({"seq":3,"items":[{"kind":"assistant_text","text":" stays selected"}]}),
        )
        .await;
    let next = view(&controller, |v| v.conversation.transcript.seq == Some(3)).await;
    assert_eq!(
        next.conversation.transcript.rows[0].text,
        "Session B stays selected"
    );
}

// #29: an older fleet read must not roll a finished child back to running, or
// drop a newer one, until the next event arrives.
#[tokio::test]
async fn fleet_reads_keep_child_status_from_events_seen_while_pending() {
    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    let mut newer = session("a");
    newer["totalToolCalls"] = json!(9);
    newer["workflows"] = json!([{ "runId":"w", "status":"completed" }]);
    newer["subagents"] = json!([
        {"id":"t1","status":"complete","startedAt":1000,"completedAt":2000},
        {"id":"t2","status":"running","startedAt":3000}
    ]);
    fleet.event("sessions.snapshot", newer).await;
    let mut older = session("a");
    older["totalToolCalls"] = json!(2);
    older["workflows"] = json!([{ "runId":"w", "status":"running" }]);
    older["subagents"] = json!([{"id":"t1","status":"running","startedAt":1000}]);
    fleet.result(json!([older, session("b")])).await;
    let v = view(&controller, |v| v.sessions.roster.len() == 2).await;
    let parent = v.sessions.roster.iter().find(|s| s.id == "a").unwrap();
    assert_eq!(
        parent.telemetry.tool_calls,
        Some(9),
        "new work evidence must not roll back"
    );
    assert_eq!(parent.workflows[0].status.as_deref(), Some("completed"));
    let children = &parent.subagents;
    assert_eq!(children.len(), 2, "{children:?}");
    assert_eq!(children[0].status(), "complete");
    assert_eq!(children[0].telemetry.completed_at_ms, Some(2000));
    assert_eq!(children[1].id.as_deref(), Some("t2"));
}

/// The engine's refusal of a message to a session that has ended, as the
/// hub passes it on.
const ENDED_REFUSAL: &str = r#"message delivery rejected: daemon returned 409 Conflict: {"error":"session has ended and cannot accept chat input","expected":"input","mode":"stopped"}"#;

/// A paused session takes a model pick: it goes to the hub, which keeps it
/// for the next start, and the notice says when it applies. Its access does
/// not change that way, and nothing is sent for it.
#[tokio::test]
async fn a_paused_session_takes_a_model_pick_for_its_next_message() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    let mut row = session("a");
    row["provider"] = json!("claude");
    row["mode"] = json!("stopped");
    fleet.result(json!([row])).await;
    let conversation = hub.frame("call", Some("sessions.conversation")).await;
    conversation.result(snapshot(1, "Done.")).await;
    view(&controller, |v| v.conversation.transcript.seq == Some(1)).await;
    controller
        .command(Command::Act {
            session: "a".into(),
            action: Action::SetModel {
                model: "sonnet".into(),
                context_window: None,
                effort: None,
            },
        })
        .unwrap();
    let model = hub.frame("call", Some("sessions.setModel")).await;
    assert_eq!(model.value["params"]["model"], "sonnet");
    model
        .result(json!({"ok":true,"model":"sonnet","disposition":"next-start"}))
        .await;
    let done = view(&controller, |v| {
        v.sessions.receipt.is_some() && !v.shell.busy
    })
    .await;
    assert!(
        done.shell.notice.ends_with("from your next message"),
        "{}",
        done.shell.notice
    );
    controller
        .command(Command::Act {
            session: "a".into(),
            action: Action::SetPermission {
                mode: "plan".into(),
                label: "Plan".into(),
            },
        })
        .unwrap();
    view(&controller, |v| v.shell.notice.contains("nothing was sent")).await;
}

/// End → type → send → the hub's refusal → the client's resume: a message
/// to a session ended with the app's End reaches the hub (it was refused
/// here unseen before, with nothing sent and nothing said), the hub's
/// "ended" refusal comes back on its receipt and in the notice, and the
/// resume the window makes of it carries the message once: exactly one
/// user message is delivered.
#[tokio::test]
async fn a_message_to_an_ended_session_reaches_the_hub_and_resumes_it_once() {
    use wks_native::requests::SessionsRequest;
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    let mut row = session("a");
    row["provider"] = json!("claude");
    fleet.result(json!([row])).await;
    let conversation = hub.frame("call", Some("sessions.conversation")).await;
    conversation.result(snapshot(1, "Done.")).await;
    view(&controller, |v| v.conversation.transcript.seq == Some(1)).await;

    // End: the hub stops it, and says so.
    controller
        .command(Command::Request(ContextRequest::Sessions(
            SessionsRequest::EndSession {
                session: "a".into(),
                processes: false,
            },
        )))
        .unwrap();
    let end = hub.frame("call", Some("sessions.signal")).await;
    let params = json!({"sessionId":"a","signal":"SIGTERM"});
    assert_eq!(end.value["params"], params);
    end.result(json!({"ok":true})).await;
    // And with what it started, when that was asked for.
    controller
        .command(Command::Request(ContextRequest::Sessions(
            SessionsRequest::EndSession {
                session: "a".into(),
                processes: true,
            },
        )))
        .unwrap();
    let end = hub.frame("call", Some("sessions.signal")).await;
    assert_eq!(end.value["params"]["processes"], true);
    end.result(json!({"ok":true})).await;
    let mut stopped = row.clone();
    stopped["mode"] = json!("stopped");
    end.event("sessions.snapshot", stopped).await;
    view(&controller, |v| {
        v.sessions
            .roster
            .iter()
            .any(|s| s.id.as_str() == "a" && s.stopped())
    })
    .await;

    // Type, send: the message goes to the hub, which refuses it as ended.
    controller
        .command(Command::Act {
            session: "a".into(),
            action: Action::Send("carry on".into()),
        })
        .unwrap();
    let send = hub.frame("call", Some("sessions.sendMessage")).await;
    assert_eq!(send.value["params"]["sessionId"], "a");
    assert_eq!(send.value["params"]["text"], "carry on");
    send.send
        .send(Message::Text(
            json!({"op":"error","id":send.value["id"],"error":ENDED_REFUSAL,"code":"ended"})
                .to_string(),
        ))
        .await
        .unwrap();
    let refused = view(&controller, |v| {
        v.sessions
            .receipt
            .as_ref()
            .is_some_and(|r| r.error.is_some())
    })
    .await;
    let receipt = refused.sessions.receipt.as_ref().unwrap();
    assert_eq!(receipt.session.as_str(), "a");
    assert!(matches!(&receipt.action, Action::Send(text) if text == "carry on"));
    assert!(
        receipt.error.as_deref().unwrap().contains("has ended"),
        "{receipt:?}"
    );
    assert_eq!(
        receipt.refusal.as_deref(),
        Some(workspacer_kernel::refusal::ENDED),
        "the hub's typed refusal, not its words, is what resumes it"
    );
    assert!(refused.shell.notice.contains("has ended"), "said");
    assert!(
        refused.sessions.pending_messages.is_empty(),
        "the refused message is no bubble"
    );

    // The window resumes it with that message (`resume_after_refusal`).
    controller
        .command(Command::Create(wks_native::controller::NewSession {
            provider: "claude".into(),
            cwd: "/test".into(),
            message: "carry on".into(),
            resume_session_id: Some("a".into()),
            ..Default::default()
        }))
        .unwrap();
    let resume = hub.frame("call", Some("launch.spawn")).await;
    assert_eq!(resume.value["params"]["resumeSessionId"], "a");
    assert_eq!(resume.value["params"]["message"], "carry on");
    resume
        .result(json!({"sessionId":"a","messageQueued":true}))
        .await;
    view(&controller, |v| {
        v.launch
            .spawn_receipt
            .as_ref()
            .is_some_and(|r| r.error.is_none())
    })
    .await;
    // Nothing else carried it: the refused send was the only other try.
    while let Some(frame) = live_frame(&mut hub) {
        assert_ne!(
            frame.value["method"], "sessions.sendMessage",
            "sent once, by the resume"
        );
        assert_ne!(frame.value["method"], "launch.spawn", "resumed once");
    }
}

#[tokio::test]
async fn approval_contract_send_receipt_and_reconnect_reseed_use_real_websocket() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    let mut row = session("a");
    row["pendingApproval"] = json!({"toolName":"Bash"});
    fleet.result(json!([row])).await;
    let conversation = hub.frame("call", Some("sessions.conversation")).await;
    conversation.result(snapshot(1, "Start")).await;
    view(&controller, |v| v.conversation.transcript.seq == Some(1)).await;
    controller
        .command(Command::Act {
            session: "a".into(),
            action: Action::Approve(true, None),
        })
        .unwrap();
    let approval = hub.frame("call", Some("sessions.approve")).await;
    assert_eq!(
        approval.value["params"],
        json!({"sessionId":"a","decision":"yes"})
    );
    approval.result(json!({"ok":true})).await;
    view(&controller, |v| {
        v.sessions
            .receipt
            .as_ref()
            .is_some_and(|r| r.error.is_none())
    })
    .await;
    // Close with read requests in flight; old results may not revive old state.
    approval.send.send(Message::Close(None)).await.unwrap();
    view(&controller, |v| !v.shell.connected).await;
    let reseed = hub.frame("call", Some("sessions.snapshots")).await;
    reseed.result(json!([session("a")])).await;
    let conversation = hub.frame("call", Some("sessions.conversation")).await;
    conversation.result(snapshot(20, "After reconnect")).await;
    view(&controller, |v| {
        v.shell.connected && v.conversation.transcript.seq == Some(20)
    })
    .await;
}

#[tokio::test]
async fn decisions_carry_their_card_and_a_stale_card_is_reread_not_retried() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    let mut row = session("a");
    row["pendingRequestId"] = json!("req-1");
    row["pendingApproval"] = json!({"toolName":"Bash","requestId":"req-1"});
    fleet.result(json!([row])).await;
    let conversation = hub.frame("call", Some("sessions.conversation")).await;
    conversation.result(snapshot(1, "Start")).await;
    let v = view(&controller, |v| v.conversation.transcript.seq == Some(1)).await;
    let card = v.sessions.roster[0].card();
    assert_eq!(card.as_ref().map(|id| id.as_str()), Some("req-1"));
    controller
        .command(Command::Act {
            session: "a".into(),
            action: Action::Approve(true, card),
        })
        .unwrap();
    let approval = hub.frame("call", Some("sessions.approve")).await;
    assert_eq!(
        approval.value["params"],
        json!({"sessionId":"a","decision":"yes","requestId":"req-1"})
    );
    approval
        .send
        .send(Message::Text(
            json!({"op":"error","id":approval.value["id"],
                "error":"daemon returned 409 Conflict: {\"error\":\"that card is no longer the one awaiting the user\",\"requestId\":\"req-1\",\"current\":\"req-2\"}"})
            .to_string(),
        ))
        .await
        .unwrap();
    let v = view(&controller, |v| {
        v.sessions
            .receipt
            .as_ref()
            .is_some_and(|r| r.error.is_some())
    })
    .await;
    assert_eq!(
        v.shell.notice,
        wks_native::sessions::session_controls::STALE_NOTICE
    );
    // The current card is read again; nothing is resent.
    let reread = hub.frame("call", Some("sessions.snapshots")).await;
    let mut row = session("a");
    row["pendingRequestId"] = json!("req-2");
    row["pendingApproval"] = json!({"toolName":"Write","requestId":"req-2"});
    reread.result(json!([row])).await;
    let v = view(&controller, |v| {
        v.sessions.roster[0].card().as_ref().map(|id| id.as_str()) == Some("req-2")
    })
    .await;
    assert_eq!(
        v.sessions.roster[0].approval.as_ref().unwrap().label,
        "Write"
    );
}

#[tokio::test]
async fn a_newer_rewind_preview_supersedes_one_in_flight_but_a_real_rewind_is_never_recalled() {
    use wks_native::requests::SessionsRequest;

    use wks_native::requests::ContextRequest;
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    fleet.result(json!([session("a")])).await;
    let conversation = hub.frame("call", Some("sessions.conversation")).await;
    conversation.result(snapshot(1, "Start")).await;
    view(&controller, |v| v.conversation.transcript.seq == Some(1)).await;
    let rewind = |message: &str, preview: bool| {
        Command::Request(ContextRequest::Sessions(SessionsRequest::RewindFiles {
            session: "a".into(),
            message: message.into(),
            preview,
        }))
    };
    controller.command(rewind("u-1", true)).unwrap();
    let first = hub.frame("call", Some("sessions.rewindFiles")).await;
    assert_eq!(first.value["params"]["userMessageId"], "u-1");
    // The first preview never answers; another message's preview still goes.
    controller.command(rewind("u-2", true)).unwrap();
    let second = hub.frame("call", Some("sessions.rewindFiles")).await;
    assert_eq!(second.value["params"]["userMessageId"], "u-2");
    assert_eq!(second.value["params"]["preview"], true);
    second
        .result(json!({"ok":true,"result":{"canRewind":true,"filesChanged":["/w/a"]}}))
        .await;
    view(&controller, |v| {
        v.sessions.rewind.status().is_some_and(|s| {
            !s.loading
                && matches!(s.request, SessionsRequest::RewindFiles { message, .. } if message == "u-2")
        })
    })
    .await;
    // A real rewind in flight is not recalled by a later preview.
    controller.command(rewind("u-2", false)).unwrap();
    let real = hub.frame("call", Some("sessions.rewindFiles")).await;
    assert_eq!(real.value["params"]["preview"], false);
    controller.command(rewind("u-1", true)).unwrap();
    let v = view(&controller, |v| v.sessions.rewind.is_loading()).await;
    assert!(matches!(
        &v.sessions.rewind.request,
        Some(SessionsRequest::RewindFiles { preview: false, .. })
    ));
    real.result(json!({"ok":true,"result":{"canRewind":true}}))
        .await;
    view(&controller, |v| {
        v.sessions.rewind.status().is_some_and(|s| !s.loading)
    })
    .await;
}

#[tokio::test]
async fn demo_fixture_completes_a_streaming_send_round_trip() {
    let _aliases = alias_turn(false).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = Config::new(format!("ws://{}/bus", listener.local_addr().unwrap()), None).unwrap();
    let server = tokio::spawn(wks_native::dev::fixture_hub::serve(listener, 100, 100));
    let controller = opening(config, "demo-0000");
    view(&controller, |v| {
        v.shell.connected && v.conversation.transcript.seq == Some(100)
    })
    .await;
    controller
        .command(Command::Act {
            session: "demo-0000".into(),
            action: Action::Send("integration test".into()),
        })
        .unwrap();
    let v = view(&controller, |v| {
        v.conversation.transcript.seq.is_some_and(|seq| seq > 102) && v.sessions.receipt.is_some()
    })
    .await;
    assert!(
        v.conversation
            .transcript
            .rows
            .iter()
            .any(|r| r.text == "integration test")
    );
    assert!(
        v.conversation
            .transcript
            .rows
            .back()
            .unwrap()
            .text
            .contains("Streaming native text")
    );
    assert!(!v.shell.busy);
    assert!(
        v.shell.notice.is_empty(),
        "routine send acknowledgements do not add a banner"
    );
    server.abort();
}

#[tokio::test]
async fn reset_during_snapshot_requires_a_read_after_the_reset() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    fleet.result(json!([session("a")])).await;
    let first = hub.frame("call", Some("sessions.conversation")).await;
    first
        .event(
            "sessions.conversation.a",
            json!({"reset":true,"seq":1,"items":[{"kind":"assistant_text","text":"reset start"}]}),
        )
        .await;
    // This response may be newer than the reset, or from the old generation.
    // The client must not guess from these sequence numbers.
    first.result(snapshot(3, "newer than reset")).await;
    let after_reset = hub.frame("call", Some("sessions.conversation")).await;
    after_reset.result(snapshot(3, "newer than reset")).await;
    let v = view(&controller, |v| v.conversation.transcript.seq == Some(3)).await;
    assert_eq!(v.conversation.transcript.rows[0].text, "newer than reset");
}

#[tokio::test]
async fn readiness_closes_the_gap_after_the_initial_snapshot() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    fleet.result(json!([session("a")])).await;
    let first = hub.frame("call", Some("sessions.conversation")).await;
    first.result(snapshot(1, "before subscription")).await;
    view(&controller, |v| v.conversation.transcript.seq == Some(1)).await;
    // No delta for seq2 reaches this client: it occurred before demand became
    // active, and the session is now idle. Ready must trigger recovery itself.
    first
        .event("sessions.conversation.a", json!({"ready":true}))
        .await;
    let after_ready = hub.frame("call", Some("sessions.conversation")).await;
    after_ready
        .result(snapshot(2, "final answer during subscription gap"))
        .await;
    let v = view(&controller, |v| v.conversation.transcript.seq == Some(2)).await;
    assert_eq!(
        v.conversation.transcript.rows[0].text,
        "final answer during subscription gap"
    );
}

#[tokio::test]
async fn readiness_during_an_inflight_read_queues_a_new_read() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    fleet.result(json!([session("a")])).await;
    let first = hub.frame("call", Some("sessions.conversation")).await;
    first
        .event("sessions.conversation.a", json!({"ready":true}))
        .await;
    first
        .result(snapshot(1, "snapshot taken before demand"))
        .await;
    let after_ready = hub.frame("call", Some("sessions.conversation")).await;
    after_ready.result(snapshot(2, "after demand")).await;
    view(&controller, |v| v.conversation.transcript.seq == Some(2)).await;
}

/// A read that names its log epoch, as a current engine's does.
fn snapshot_in(epoch: u64, seq: u64, text: &str) -> Value {
    let mut reply = snapshot(seq, text);
    reply["epoch"] = json!(epoch);
    reply
}

async fn no_conversation_read(hub: &mut Hub) {
    assert!(
        timeout(
            Duration::from_millis(300),
            hub.frame("call", Some("sessions.conversation"))
        )
        .await
        .is_err(),
        "no read follows a ready that names the position already read"
    );
}

/// `ready` says where the hub's live log stood. A read that ended at that
/// sequence in that log epoch missed nothing, so it is not made again:
/// whether the ready came after the read or overtook it.
#[tokio::test]
async fn a_ready_at_the_position_already_read_needs_no_second_read() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    fleet.result(json!([session("a"), session("b")])).await;
    let first = hub.frame("call", Some("sessions.conversation")).await;
    first.result(snapshot_in(9, 1, "read before ready")).await;
    view(&controller, |v| v.conversation.transcript.seq == Some(1)).await;
    first
        .event(
            "sessions.conversation.a",
            json!({"ready":true,"seq":1,"epoch":9}),
        )
        .await;
    no_conversation_read(&mut hub).await;
    // The stream is live from there: the next fragment folds on.
    first
        .event(
            "sessions.conversation.a",
            json!({"seq":2,"epoch":9,"items":[{"kind":"assistant_text","text":"streamed"}]}),
        )
        .await;
    let v = view(&controller, |v| v.conversation.transcript.seq == Some(2)).await;
    let shown: String = v
        .conversation
        .transcript
        .rows
        .iter()
        .map(|row| row.text.as_str())
        .collect();
    assert!(
        shown.contains("read before ready") && shown.contains("streamed"),
        "{shown}"
    );

    // The ready overtakes the read of another session.
    controller.command(Command::Select("b".into())).unwrap();
    let second = hub.frame("call", Some("sessions.conversation")).await;
    second
        .event(
            "sessions.conversation.b",
            json!({"ready":true,"seq":4,"epoch":11}),
        )
        .await;
    second
        .result(snapshot_in(11, 4, "b as ready found it"))
        .await;
    let v = view(&controller, |v| {
        !v.conversation.loading && v.conversation.transcript.seq == Some(4)
    })
    .await;
    assert_eq!(
        v.conversation.transcript.rows[0].text,
        "b as ready found it"
    );
    no_conversation_read(&mut hub).await;
}

/// Anything short of the same epoch and the same sequence reads again, as
/// before: a rebuilt log that came round to the same count, a different
/// sequence, and a ready or a read that names no epoch.
#[tokio::test]
async fn a_ready_elsewhere_or_without_an_epoch_still_reads_again() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    fleet.result(json!([session("a")])).await;
    let first = hub.frame("call", Some("sessions.conversation")).await;
    first.result(snapshot_in(9, 5, "before the revert")).await;
    view(&controller, |v| v.conversation.transcript.seq == Some(5)).await;
    // A revert cut the log and it refilled to the very same count while
    // this client was not listening: the same sequence, another epoch.
    first
        .event(
            "sessions.conversation.a",
            json!({"ready":true,"seq":5,"epoch":10}),
        )
        .await;
    let reread = hub.frame("call", Some("sessions.conversation")).await;
    reread.result(snapshot_in(10, 5, "after the revert")).await;
    let v = view(&controller, |v| {
        v.conversation.transcript.rows[0].text == "after the revert"
    })
    .await;
    assert_eq!(v.conversation.transcript.seq, Some(5));
    // The same epoch, further on.
    reread
        .event(
            "sessions.conversation.a",
            json!({"ready":true,"seq":6,"epoch":10}),
        )
        .await;
    let reread = hub.frame("call", Some("sessions.conversation")).await;
    reread.result(snapshot_in(10, 6, "one more")).await;
    view(&controller, |v| v.conversation.transcript.seq == Some(6)).await;
    // A ready that names a sequence but no epoch, and one that names nothing.
    for ready in [json!({"ready":true,"seq":6}), json!({"ready":true})] {
        reread.event("sessions.conversation.a", ready).await;
        let again = hub.frame("call", Some("sessions.conversation")).await;
        again.result(snapshot_in(10, 6, "one more")).await;
    }
    // A read that named no epoch (an older engine, a replay) matches nothing.
    reread
        .event("sessions.conversation.a", json!({"ready":true}))
        .await;
    let old = hub.frame("call", Some("sessions.conversation")).await;
    old.result(snapshot(6, "one more")).await;
    old.event(
        "sessions.conversation.a",
        json!({"ready":true,"seq":6,"epoch":10}),
    )
    .await;
    let again = hub.frame("call", Some("sessions.conversation")).await;
    again.result(snapshot_in(10, 6, "one more")).await;
    // A ready that overtakes a read ending somewhere else.
    again
        .event("sessions.conversation.a", json!({"ready":true}))
        .await;
    let pending = hub.frame("call", Some("sessions.conversation")).await;
    pending
        .event(
            "sessions.conversation.a",
            json!({"ready":true,"seq":7,"epoch":10}),
        )
        .await;
    pending.result(snapshot_in(10, 6, "one more")).await;
    let caught_up = hub.frame("call", Some("sessions.conversation")).await;
    caught_up.result(snapshot_in(10, 7, "caught up")).await;
    view(&controller, |v| v.conversation.transcript.seq == Some(7)).await;
}

/// A read with no live log that replayed a file names what it served
/// (`idle_epoch`), as a ready with no live log names what a read would
/// serve. The same name on both, with no epoch on either, needs no second
/// read, whichever came first; another name, or an epoch on one side only,
/// reads again.
#[tokio::test]
async fn a_ready_naming_the_replay_already_read_needs_no_second_read() {
    let idle = |idle: u64, seq: u64, text: &str| {
        let mut reply = snapshot(seq, text);
        reply["idle_epoch"] = json!(idle);
        reply
    };
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    fleet.result(json!([session("a")])).await;
    let first = hub.frame("call", Some("sessions.conversation")).await;
    first.result(idle(41, 3, "replayed")).await;
    view(&controller, |v| v.conversation.transcript.seq == Some(3)).await;
    first
        .event(
            "sessions.conversation.a",
            json!({"ready":true,"seq":0,"idle_epoch":41}),
        )
        .await;
    no_conversation_read(&mut hub).await;

    // The file changed since: another name.
    first
        .event(
            "sessions.conversation.a",
            json!({"ready":true,"seq":0,"idle_epoch":42}),
        )
        .await;
    let reread = hub.frame("call", Some("sessions.conversation")).await;
    // A ready overtakes it, naming what it then serves.
    reread
        .event(
            "sessions.conversation.a",
            json!({"ready":true,"seq":0,"idle_epoch":42}),
        )
        .await;
    reread.result(idle(42, 4, "replayed again")).await;
    view(&controller, |v| v.conversation.transcript.seq == Some(4)).await;
    no_conversation_read(&mut hub).await;

    // A live log began: a ready with an epoch never matches a replay.
    reread
        .event(
            "sessions.conversation.a",
            json!({"ready":true,"seq":4,"epoch":12}),
        )
        .await;
    let live = hub.frame("call", Some("sessions.conversation")).await;
    live.result(snapshot_in(12, 4, "live")).await;
    view(&controller, |v| {
        v.conversation.transcript.rows[0].text == "live"
    })
    .await;
    // Nor does a ready naming only a replay match a read of a live log.
    live.event(
        "sessions.conversation.a",
        json!({"ready":true,"seq":0,"idle_epoch":42}),
    )
    .await;
    let again = hub.frame("call", Some("sessions.conversation")).await;
    again.result(idle(42, 4, "replayed again")).await;
}

fn replay(idle: u64, seq: u64, text: &str) -> Value {
    let mut reply = snapshot(seq, text);
    reply["idle_epoch"] = json!(idle);
    reply
}

/// A ready naming the replay already read says nothing new only while the
/// transcript is still as that read left it: once a delta has moved it on,
/// the same `idle_epoch` reads again.
#[tokio::test]
async fn a_ready_naming_the_replay_reads_again_once_the_transcript_moved() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    fleet.result(json!([session("a")])).await;
    let first = hub.frame("call", Some("sessions.conversation")).await;
    first.result(replay(41, 3, "replayed")).await;
    view(&controller, |v| v.conversation.transcript.seq == Some(3)).await;
    first
        .event(
            "sessions.conversation.a",
            json!({"session_id":"a","seq":4,"items":[{"kind":"user_message","text":"moved on"}]}),
        )
        .await;
    view(&controller, |v| v.conversation.transcript.seq == Some(4)).await;
    first
        .event(
            "sessions.conversation.a",
            json!({"ready":true,"seq":0,"idle_epoch":41}),
        )
        .await;
    let reread = hub.frame("call", Some("sessions.conversation")).await;
    assert_eq!(reread.value["params"]["sessionId"], "a");
}

/// A ready is judged only against a read made for the selection shown.
/// Back from a subagent (before its read was answered) the parent shows
/// its held rows, read for an earlier selection; with the read behind them
/// failed, a ready naming what that earlier read served still reads again.
#[tokio::test]
async fn a_ready_after_switching_back_to_held_rows_reads_again() {
    use wks_native::controller::ChildTarget;
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let mut parent = session("a");
    parent["subagents"] = json!([{"id":"task-1","description":"Audit","status":"running"}]);
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    fleet.result(json!([parent])).await;
    let first = hub.frame("call", Some("sessions.conversation")).await;
    first.result(replay(41, 3, "Parent reply")).await;
    view(&controller, |v| v.conversation.transcript.seq == Some(3)).await;

    controller
        .command(Command::ViewChild(Some(ChildTarget {
            parent: "a".into(),
            agent: "task-1".into(),
        })))
        .unwrap();
    // Back before the child's read is answered (a child read landing says
    // the transcript shown is no reading of the session's log).
    hub.frame("call", Some("sessions.subagentConversation"))
        .await;
    controller.command(Command::ViewChild(None)).unwrap();
    let back = hub.frame("call", Some("sessions.conversation")).await;
    back.send
        .send(Message::Text(
            json!({"op":"error", "id":back.value["id"], "error":"Read failed"}).to_string(),
        ))
        .await
        .unwrap();
    view(&controller, |v| {
        v.sessions.child.is_none()
            && v.shell.notice.starts_with("Conversation unavailable:")
            && v.conversation
                .transcript
                .rows
                .iter()
                .any(|r| r.text == "Parent reply")
    })
    .await;
    back.event(
        "sessions.conversation.a",
        json!({"ready":true,"seq":0,"idle_epoch":41}),
    )
    .await;
    let reread = hub.frame("call", Some("sessions.conversation")).await;
    assert_eq!(reread.value["params"]["sessionId"], "a");
}

#[tokio::test]
async fn a_reset_processed_after_a_completed_snapshot_cannot_overwrite_it() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    fleet.result(json!([session("a")])).await;
    let first = hub.frame("call", Some("sessions.conversation")).await;
    first.result(snapshot(3, "newer snapshot")).await;
    view(&controller, |v| v.conversation.transcript.seq == Some(3)).await;
    first
        .event(
            "sessions.conversation.a",
            json!({"reset":true,"seq":1,"items":[{"kind":"assistant_text","text":"older reset"}]}),
        )
        .await;
    let after_reset = hub.frame("call", Some("sessions.conversation")).await;
    after_reset.result(snapshot(3, "newer snapshot")).await;
    let v = view(&controller, |v| {
        !v.conversation.loading && v.conversation.transcript.seq == Some(3)
    })
    .await;
    assert_eq!(v.conversation.transcript.rows[0].text, "newer snapshot");
}

#[tokio::test]
// Tungstenite requires this unboxed HTTP response as its handshake callback error.
#[allow(clippy::result_large_err)]
async fn authentication_failure_is_visible_without_disclosing_the_credential() {
    let _aliases = alias_turn(false).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = Config::new(
        format!("ws://{}/bus", listener.local_addr().unwrap()),
        Some("private-test-token".into()),
    )
    .unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let _ = tokio_tungstenite::accept_hdr_async(
            stream,
            |request: &tokio_tungstenite::tungstenite::handshake::server::Request, _response| {
                assert_eq!(
                    request.headers()["Authorization"],
                    "Bearer private-test-token"
                );
                Err(tokio_tungstenite::tungstenite::http::Response::builder()
                    .status(401)
                    .body(Some("unauthorized".into()))
                    .unwrap())
            },
        )
        .await;
    });
    let (_client, events) = Client::start(config);
    let Event::Disconnected(reason) = timeout(DEADLINE, events.recv()).await.unwrap().unwrap()
    else {
        panic!("expected authentication failure")
    };
    assert!(reason.contains("HTTP 401"));
    assert!(!reason.contains("private-test-token"));
    server.await.unwrap();
}

#[tokio::test]
async fn live_harness_targets_and_cleans_up_only_its_disposable_session() {
    let _aliases = alias_turn(false).await;
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = Config::new(format!("ws://{}/bus", listener.local_addr().unwrap()), None).unwrap();
    let followup = Arc::new(AtomicBool::new(false));
    let mutations = Arc::new(Mutex::new(Vec::new()));
    let recorded = mutations.clone();
    let server = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let followup = followup.clone();
            let mutations = mutations.clone();
            tokio::spawn(async move {
                let mut ws = accept_async(stream).await.unwrap();
                ws.send(Message::Text(
                    json!({"op":"hello","hubProtocol":HUB_PROTOCOL}).to_string(),
                ))
                .await
                .unwrap();
                while let Some(Ok(Message::Text(text))) = ws.next().await {
                    let f: Value = serde_json::from_str(&text).unwrap();
                    if f["op"] != "call" {
                        continue;
                    }
                    let method = f["method"].as_str().unwrap();
                    let result = match method {
                        "launch.spawn" => json!({"sessionId":"disposable"}),
                        "sessions.snapshots" => {
                            json!([session("aaa-existing"), session("disposable")])
                        }
                        "sessions.conversation" => {
                            if f["params"]["sessionId"] != "disposable" {
                                snapshot(99, "Unrelated existing conversation")
                            } else if followup.load(Ordering::SeqCst) {
                                snapshot(2, "NATIVE_FOLLOWUP_OK")
                            } else {
                                snapshot(1, "NATIVE_TEST_READY")
                            }
                        }
                        "sessions.sendMessage" => {
                            mutations
                                .lock()
                                .unwrap()
                                .push((method.to_owned(), f["params"]["sessionId"].clone()));
                            followup.store(true, Ordering::SeqCst);
                            json!({"ok":true})
                        }
                        "sessions.signal" => {
                            assert_eq!(f["params"]["signal"], "SIGTERM");
                            mutations
                                .lock()
                                .unwrap()
                                .push((method.to_owned(), f["params"]["sessionId"].clone()));
                            json!({"ok":true})
                        }
                        "usage.report" => json!({"providers":[]}),
                        // The sidebar's install check, also read on connect.
                        "launch.providers" => json!([]),
                        // Read on every connect; archiving is never a mutation here.
                        "sessionArchive.get" => json!({"version":0,"archived":{}}),
                        // So is the shared open set (what reads as Paused).
                        "sessionOpen.get" => json!({"version":0,"open":{},"ended":{}}),
                        // And the finished-turn marks (what reads as Finished).
                        "sessionSeen.get" => json!({"version":0,"unseen":{}}),
                        // And the pins and Later/Done marks (the Triage view's).
                        "sessionTriage.get" => json!({"version":0}),
                        // And what the clients share about the sidebar.
                        "sidebar.settings" => {
                            json!({"version":0,"view":null,"firstTidyDecided":false,"cleared":{}})
                        }
                        // The Lookout's status, read on connect; answered as
                        // a hub without the Lookout.
                        "lookout.status" => {
                            json!({"ok":false,"error":"unknown method lookout.status"})
                        }
                        // The New Agent host picker's targets, read on connect;
                        // answered as a hub without the work queue.
                        "queue.targets" => {
                            json!({"ok":false,"error":"no provider for queue.targets"})
                        }
                        // Read on connect for the aliases' versions.
                        "launch.models" => json!({"aliases":[]}),
                        // The Tickets page's trackers, read on connect:
                        // none configured.
                        "tickets.providers" => json!([]),
                        // What agents propose to change there: nothing.
                        "tickets.proposals" => json!({"proposals":[]}),
                        // The jobs, read for the menu's count: none.
                        "jobs.list" => json!({"jobs":[]}),
                        // The linked machines, read with the fleet: none.
                        "federation.peers" => json!([]),
                        // Sessions on their way between them, read on connect: none.
                        "sessions.moves" => json!({"moves":[]}),
                        other => panic!("unexpected live harness method {other}"),
                    };
                    if ws
                        .send(Message::Text(
                            json!({"op":"result","id":f["id"],"result":result}).to_string(),
                        ))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            });
        }
    });
    let result = timeout(
        Duration::from_secs(10),
        wks_native::dev::live::run(config, "claude".into(), std::env::temp_dir(), false),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(result["session_id"], "disposable");
    assert_eq!(result["fresh_client_reseed_verified"], true);
    assert_eq!(
        *recorded.lock().unwrap(),
        vec![
            ("sessions.sendMessage".into(), json!("disposable")),
            ("sessions.signal".into(), json!("disposable"))
        ]
    );
    server.abort();
}

fn launch_request() -> wks_native::controller::NewSession {
    wks_native::controller::NewSession {
        provider: "codex".into(),
        cwd: "/work/project".into(),
        label: "My session".into(),
        model: String::new(),
        message: "Please inspect the project".into(),
        ..Default::default()
    }
}

/// A launch into an isolated worktree asks for one, and the new session's
/// row is where the agent runs: the worktree, or the project folder after a
/// fallback, which the notice explains.
#[tokio::test]
async fn worktree_launches_show_where_the_agent_runs() {
    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([]))
        .await;
    view(&controller, |v| v.shell.connected).await;
    for (id, receipt, cwd, notice) in [
        (
            "isolated",
            json!({"projectCwd": "/work/project", "executionCwd": "/trees/project/fix",
                "requested": true, "allocated": true, "fallback": false, "branch": "wks/fix"}),
            "/trees/project/fix",
            "Session created in an isolated worktree on wks/fix",
        ),
        (
            "fallback",
            json!({"projectCwd": "/work/project", "executionCwd": "/work/project",
                "requested": true, "allocated": false, "fallback": true,
                "error": "the repository has no commits"}),
            "/work/project",
            "Session created in the project folder: no isolated worktree (the repository has no commits)",
        ),
    ] {
        let mut request = launch_request();
        request.worktree = true;
        controller.command(Command::Create(request)).unwrap();
        let spawn = hub.frame("call", Some("launch.spawn")).await;
        assert_eq!(spawn.value["params"]["worktree"], true);
        spawn
            .result(json!({"sessionId": id, "messageQueued": true, "worktree": receipt}))
            .await;
        let created = view(&controller, |v| {
            v.launch
                .spawn_receipt
                .as_ref()
                .is_some_and(|r| r.session.as_ref().is_some_and(|s| s.as_str() == id))
        })
        .await;
        let row = created.sessions.roster.iter().find(|s| s.id == id).unwrap();
        assert_eq!(row.cwd.as_str(), cwd, "{id}");
        assert_eq!(created.shell.notice, notice, "{id}");
    }
}

#[tokio::test]
async fn create_session_uses_real_capability_and_survives_stale_fleet() {
    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    let old_fleet = hub.frame("call", Some("sessions.snapshots")).await;
    view(&controller, |v| v.shell.connected).await;
    controller
        .command(Command::Create(launch_request()))
        .unwrap();
    let spawn = hub.frame("call", Some("launch.spawn")).await;
    let mut params = spawn.value["params"].clone();
    let proposed = proposed_id(&params);
    params.as_object_mut().unwrap().remove("sessionId");
    // The first message has an id too, by which to ask whether it was read.
    let message = params.as_object_mut().unwrap().remove("messageUuid");
    proposed_id(&json!({"sessionId": message}));
    assert_eq!(
        params,
        json!({"provider":"codex","cwd":"/work/project",
        "label":"My session","transport":"stream","skipPermissions":false,"permissionMode":"ask","message":"Please inspect the project"})
    );
    // A second click while the acknowledgement is outstanding cannot launch twice.
    controller
        .command(Command::Create(launch_request()))
        .unwrap();
    spawn
        .result(json!({"sessionId":"new","messageQueued":true}))
        .await;
    let created = view(&controller, |v| v.launch.spawn_receipt.is_some()).await;
    assert_eq!(created.selected_id(), Some("new"));
    assert!(!created.launch.creating);
    // This hub named the session itself: what was shown under the proposed
    // id moved to the real one, and nothing is left under the old.
    assert!(created.launch.shown.is_none());
    assert!(!created.sessions.roster.iter().any(|s| s.id == proposed));
    assert_eq!(created.sessions.pending_messages.len(), 1);
    assert_eq!(created.sessions.pending_messages[0].session, "new");
    assert!(created.sessions.pending_messages[0].accepted);
    assert!(
        created
            .launch
            .spawn_receipt
            .as_ref()
            .unwrap()
            .unsent_message
            .is_none()
    );
    old_fleet.result(json!([])).await;
    let conversation = hub.frame("call", Some("sessions.conversation")).await;
    conversation.result(snapshot(1, "Ready")).await;
    let ready = view(&controller, |v| {
        !v.conversation.loading && !v.conversation.transcript.rows.is_empty()
    })
    .await;
    assert_eq!(ready.selected_id(), Some("new"));
    assert!(ready.sessions.roster.iter().any(|s| s.id == "new"));
    // The roster is read again after the receipt; it lists neither id yet.
    // The real one is kept as just made; the proposed one is not.
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([]))
        .await;
    let settled = view(&controller, |v| {
        !v.sessions.loading && v.sessions.roster.iter().any(|s| s.id == "new")
    })
    .await;
    assert!(
        !settled.sessions.roster.iter().any(|s| s.id == proposed),
        "no phantom row under the proposed id"
    );
    while let Ok(frame) = hub.frames.try_recv() {
        assert_ne!(frame.value["method"], "launch.spawn", "duplicate launch");
    }
}

/// An unnamed launch asks the owning hub to name it (`autoTitle`), and the
/// name it later publishes is what the session shows. A typed label is sent
/// as the name instead and never asks for one (see the test above).
#[tokio::test]
async fn unnamed_launch_requests_a_hub_title_and_shows_it_when_published() {
    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    fleet.result(json!([])).await;
    view(&controller, |v| v.shell.connected).await;
    let mut request = launch_request();
    request.label = "   ".into();
    controller.command(Command::Create(request)).unwrap();
    let spawn = hub.frame("call", Some("launch.spawn")).await;
    assert_eq!(spawn.value["params"]["autoTitle"], true);
    assert!(spawn.value["params"].get("label").is_none());
    spawn
        .result(json!({"sessionId":"new","messageQueued":true}))
        .await;
    spawn
        .event(
            "sessions.snapshot",
            json!({"sessionId":"new","provider":"codex","cwd":"/work/project","mode":"responding","autoTitle":{"state":"pending"}}),
        )
        .await;
    let pending = view(&controller, |v| {
        v.sessions.roster.iter().any(|s| s.id == "new")
    })
    .await;
    assert_eq!(
        pending
            .sessions
            .roster
            .iter()
            .find(|s| s.id == "new")
            .unwrap()
            .label,
        ""
    );
    spawn
        .event(
            "sessions.snapshot",
            json!({"sessionId":"new","mode":"input","label":"Inspect the project","autoTitle":{"state":"titled","source":"model"}}),
        )
        .await;
    view(&controller, |v| {
        v.sessions
            .roster
            .iter()
            .any(|s| s.id == "new" && s.label == "Inspect the project")
    })
    .await;
}

#[tokio::test]
async fn create_session_retains_unconfirmed_prompt_without_resending() {
    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([]))
        .await;
    view(&controller, |v| v.shell.connected).await;
    controller
        .command(Command::Create(launch_request()))
        .unwrap();
    hub.frame("call", Some("launch.spawn"))
        .await
        .result(json!({"sessionId":"new","messageQueued":false}))
        .await;
    let created = view(&controller, |v| v.launch.spawn_receipt.is_some()).await;
    let receipt = created.launch.spawn_receipt.as_ref().unwrap();
    assert_eq!(
        receipt.unsent_message.as_deref(),
        Some("Please inspect the project")
    );
    assert_eq!(receipt.session.as_ref().map(|id| id.as_str()), Some("new"));
    assert!(receipt.error.is_none());
    assert!(created.shell.notice.contains("not confirmed"));
}

#[tokio::test]
async fn disconnected_spawn_is_reported_and_never_replayed() {
    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([]))
        .await;
    view(&controller, |v| v.shell.connected).await;
    controller
        .command(Command::Create(launch_request()))
        .unwrap();
    let spawn = hub.frame("call", Some("launch.spawn")).await;
    let proposed = proposed_id(&spawn.value["params"]);
    view(&controller, |v| v.launch.shown.is_some()).await;
    spawn.send.send(Message::Close(None)).await.unwrap();
    // At once, not at the spawn's own deadline: the call fails with the
    // connection, and what the launch showed early is taken back.
    let failed = view(&controller, |v| v.launch.spawn_receipt.is_some()).await;
    assert!(!failed.launch.creating);
    assert!(failed.launch.shown.is_none());
    assert!(
        !failed
            .sessions
            .roster
            .iter()
            .any(|s| s.id == proposed.as_str()),
        "no placeholder row is left"
    );
    assert!(
        failed.sessions.pending_messages.is_empty(),
        "nor its bubble"
    );
    assert!(
        failed
            .launch
            .spawn_receipt
            .as_ref()
            .unwrap()
            .error
            .as_ref()
            .unwrap()
            .contains("unknown")
    );
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([]))
        .await;
    view(&controller, |v| v.shell.connected).await;
    while let Ok(frame) = hub.frames.try_recv() {
        assert_ne!(frame.value["method"], "launch.spawn");
    }
}

#[test]
fn creation_validates_hub_paths_without_checking_the_clients_filesystem() {
    let mut request = launch_request();
    for path in ["/remote/project", "C:\\Work\\project", "\\\\server\\share"] {
        request.cwd = path.into();
        assert!(request.params().is_ok());
    }
    for path in ["", "relative/project", "~/project", "C:relative"] {
        request.cwd = path.into();
        assert!(request.params().is_err());
    }
}

#[tokio::test]
async fn catalogs_are_scoped_and_late_provider_results_do_not_replace_selection() {
    use wks_native::launch::CatalogKey;
    let mut hub = Hub::alone().await;
    let controller = Controller::start(hub.config.clone());
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([]))
        .await;
    view(&controller, |v| v.shell.connected).await;
    // Every connect reads the Claude catalog once for its alias versions;
    // that read fills nothing the view shows.
    hub.frame("call", Some("launch.models"))
        .await
        .result(json!({"aliases":[{"model":"haiku","label":"Haiku 5"}]}))
        .await;
    let seeded = view(&controller, |_| {
        wks_native::launch::model_catalog::model_display_name("haiku") == "Haiku 5"
    })
    .await;
    assert!(seeded.launch.catalog.models.is_empty());
    let claude = CatalogKey {
        provider: "claude".into(),
        cwd: String::new(),
        agent: String::new(),
    };
    let codex = CatalogKey {
        provider: "codex".into(),
        cwd: "/remote/project".into(),
        agent: String::new(),
    };
    controller
        .command(Command::LoadModels {
            key: claude.clone(),
            refresh: false,
        })
        .unwrap();
    let old = hub.frame("call", Some("launch.models")).await;
    controller
        .command(Command::LoadModels {
            key: codex.clone(),
            refresh: false,
        })
        .unwrap();
    let current = hub.models(Some("codex")).await;
    assert_eq!(
        current.value["params"],
        json!({"provider":"codex","cwd":"/remote/project","useHomeDirectory":false})
    );
    current
        .result(json!([{"id":"exact-codex","label":"Codex model"}]))
        .await;
    let loaded = view(&controller, |v| {
        !v.launch.catalog.loading && !v.launch.catalog.models.is_empty()
    })
    .await;
    assert_eq!(loaded.launch.catalog.key, codex);
    old.result(json!({"aliases":[{"model":"opus","contextWindow":1000000}]}))
        .await;
    controller
        .command(Command::LoadModels {
            key: codex.clone(),
            refresh: true,
        })
        .unwrap();
    let refresh = hub.models(Some("codex")).await;
    refresh.result(json!([])).await;
    let failed = view(&controller, |v| v.launch.catalog.error.is_some()).await;
    assert_eq!(failed.launch.catalog.key, codex);
    assert_eq!(failed.launch.catalog.models[0].id, "exact-codex");
    assert!(!failed.launch.catalog.loading);
    controller
        .command(Command::LoadModels {
            key: claude,
            refresh: false,
        })
        .unwrap();
    hub.frame("call", Some("launch.models"))
        .await
        .result(json!({"aliases":[{"model":"sonnet","contextWindow":200000}]}))
        .await;
    let recovered = view(&controller, |v| {
        !v.launch.catalog.loading && v.launch.catalog.key.provider == "claude"
    })
    .await;
    assert_eq!(recovered.launch.catalog.models[0].id, "sonnet");
    assert!(recovered.launch.catalog.error.is_none());
}

#[tokio::test]
async fn the_connect_seed_renames_a_claude_catalog_already_on_screen() {
    use wks_native::launch::CatalogKey;
    let mut hub = Hub::alone().await;
    let controller = Controller::start(hub.config.clone());
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([]))
        .await;
    view(&controller, |v| v.shell.connected).await;
    // The connect-time read is slow; the New Agent menu's own read, which
    // carries no versions, lands first. Fable: the alias table is
    // process-wide here, and no other test in this binary names Fable.
    let seed = hub.frame("call", Some("launch.models")).await;
    controller
        .command(Command::LoadModels {
            key: CatalogKey {
                provider: "claude".into(),
                cwd: String::new(),
                agent: String::new(),
            },
            refresh: false,
        })
        .unwrap();
    hub.frame("call", Some("launch.models"))
        .await
        .result(json!({"aliases":[{"model":"fable"},{"model":"fable[1m]"}]}))
        .await;
    let loaded = view(&controller, |v| !v.launch.catalog.models.is_empty()).await;
    assert_eq!(loaded.launch.catalog.models[0].label, "Fable");
    seed.result(json!({"aliases":[{"model":"fable","label":"Fable 9.1"}]}))
        .await;
    let renamed = view(&controller, |v| {
        v.launch
            .catalog
            .models
            .first()
            .is_some_and(|m| m.label == "Fable 9.1")
    })
    .await;
    assert_eq!(renamed.launch.catalog.models[0].windows, vec![1000000]);
}

#[tokio::test]
async fn model_discovery_allows_hub_home_before_project_and_rejects_relative_codex_directory() {
    use wks_native::launch::CatalogKey;
    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([]))
        .await;
    view(&controller, |v| v.shell.connected).await;
    controller
        .command(Command::LoadModels {
            key: CatalogKey {
                provider: "codex".into(),
                cwd: String::new(),
                agent: String::new(),
            },
            refresh: false,
        })
        .unwrap();
    let initial = hub.models(Some("codex")).await;
    assert_eq!(initial.value["params"]["cwd"], "");
    assert_eq!(initial.value["params"]["useHomeDirectory"], true);
    initial
        .result(json!([{"id":"initial-model", "label":"Initial model"}]))
        .await;
    let catalog = view(&controller, |v| {
        !v.launch.catalog.loading && !v.launch.catalog.models.is_empty()
    })
    .await;
    assert_eq!(catalog.launch.catalog.models[0].id, "initial-model");
    controller
        .command(Command::LoadModels {
            key: CatalogKey {
                provider: "codex".into(),
                cwd: "relative".into(),
                agent: String::new(),
            },
            refresh: false,
        })
        .unwrap();
    let rejected = view(&controller, |v| v.launch.catalog.error.is_some()).await;
    assert!(
        rejected
            .launch
            .catalog
            .error
            .as_deref()
            .unwrap()
            .contains("absolute")
    );
    controller
        .command(Command::Create(launch_request()))
        .unwrap();
    let next = hub.frame("call", None).await;
    assert_eq!(
        next.value["method"], "launch.spawn",
        "invalid catalog cwd must not reach the hub"
    );
}

#[tokio::test]
async fn secondary_reads_are_superseded_and_never_cross_sessions() {
    use wks_native::requests::ContextRequest;
    use wks_native::requests::WorkspaceRequest;
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([session("a"), session("b")]))
        .await;
    hub.frame("call", Some("sessions.conversation"))
        .await
        .result(snapshot(1, "a"))
        .await;
    view(&controller, |v| {
        v.selected_id() == Some("a") && !v.conversation.loading
    })
    .await;
    controller
        .command(Command::Request(ContextRequest::Workspace(
            WorkspaceRequest::Diff {
                cwd: "/test".into(),
                path: "old.rs".into(),
                old_path: None,
                staged: false,
                untracked: false,
            },
        )))
        .unwrap();
    let old = hub.frame("call", Some("git.diff")).await;
    controller
        .command(Command::Request(ContextRequest::Workspace(
            WorkspaceRequest::Diff {
                cwd: "/test".into(),
                path: "new.rs".into(),
                old_path: None,
                staged: true,
                untracked: false,
            },
        )))
        .unwrap();
    let new = hub.frame("call", Some("git.diff")).await;
    assert_eq!(new.value["params"]["staged"], true);
    new.result(json!({"diff":"+new"})).await;
    old.result(json!({"diff":"+old"})).await;
    view(&controller, |v| {
        v.workspace
            .diff
            .ready()
            .is_some_and(|diff| diff.text == "+new")
    })
    .await;
    controller.command(Command::Select("b".into())).unwrap();
    let selected = view(&controller, |v| v.selected_id() == Some("b")).await;
    assert!(selected.workspace.diff.request.is_none());
}

#[tokio::test]
async fn provider_child_history_uses_parent_route_and_fences_old_child_reads() {
    use wks_native::requests::ConversationRequest;

    use wks_native::requests::ContextRequest;
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    hub.frame("call", Some("sessions.snapshots")).await
        .result(json!([{"sessionId":"a","mode":"input","transport":"stream","cwd":"/test",
            "subagents":[{"id":"old-child"},{"id":"native-child"},{"id":"unavailable"},{"id":"pending-child"}]}, session("b")])).await;
    hub.frame("call", Some("sessions.conversation"))
        .await
        .result(snapshot(1, "parent"))
        .await;
    view(&controller, |v| {
        v.selected_id() == Some("a") && !v.conversation.loading
    })
    .await;
    let request = |agent: &str| {
        Command::Request(ContextRequest::Conversation(
            ConversationRequest::SubagentHistory {
                session: "a".into(),
                agent: agent.into(),
            },
        ))
    };
    controller.command(request("old-child")).unwrap();
    let old = hub
        .frame("call", Some("sessions.subagentConversation"))
        .await;
    controller.command(request("native-child")).unwrap();
    let child = hub
        .frame("call", Some("sessions.subagentConversation"))
        .await;
    assert_eq!(
        child.value["params"],
        json!({"sessionId":"a","agentId":"native-child"})
    );
    child
        .result(
            json!({"session_id":"a","agent_id":"native-child","seq":4,"items":[
                {"kind":"user_message","text":"inspect"},
                {"kind":"tool_use","id":"t1","name":"exec_command","input":{"cmd":"pwd"}},
                {"kind":"tool_result","tool_use_id":"t1","content":"/test"},
                {"kind":"assistant_text","text":"child done"}
            ]}),
        )
        .await;
    old.result(snapshot(1, "stale child")).await;
    let loaded = view(&controller, |v| {
        v.conversation.subagent_history.status().is_some_and(|state| {
            !state.loading
                && state.error.is_none()
                && matches!(state.request, ConversationRequest::SubagentHistory { agent, .. } if agent == "native-child")
        })
    })
    .await;
    assert_eq!(loaded.selected_id(), Some("a"));
    assert_eq!(loaded.conversation.transcript.rows[0].text, "parent");
    let rows = &loaded.conversation.subagent_history.ready().unwrap().rows;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[1].row.tool.as_ref().unwrap().output, "/test");
    assert_eq!(rows[2].row.text, "child done");

    controller.command(request("unavailable")).unwrap();
    hub.frame("call", Some("sessions.subagentConversation"))
        .await
        .result(Value::Null)
        .await;
    view(&controller, |v| {
        v.conversation.subagent_history.error.as_deref()
            == Some("Child transcript is not available yet")
    })
    .await;
    controller.command(request("pending-child")).unwrap();
    let pending = hub
        .frame("call", Some("sessions.subagentConversation"))
        .await;
    controller.command(Command::Select("b".into())).unwrap();
    let selected = view(&controller, |v| v.selected_id() == Some("b")).await;
    assert!(selected.status("subagent-history").is_none());
    pending.result(snapshot(1, "stale after switch")).await;
    hub.frame("call", Some("sessions.conversation"))
        .await
        .result(snapshot(1, "other parent"))
        .await;
    let switched = view(&controller, |v| {
        v.selected_id() == Some("b") && !v.conversation.loading
    })
    .await;
    assert!(switched.status("subagent-history").is_none());
    assert_eq!(
        switched.conversation.transcript.rows[0].text,
        "other parent"
    );
}

#[tokio::test]
async fn recent_session_can_be_read_without_launching_and_resume_is_explicit() {
    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([]))
        .await;
    view(&controller, |v| v.shell.connected).await;
    controller
        .command(Command::OpenRecent(Box::new(
            wks_native::sessions::session::Session {
                id: "ended".into(),
                cwd: "/project".into(),
                mode: Some("stopped".into()),
                provider: "codex".into(),
                ..Default::default()
            },
        )))
        .unwrap();
    let history = hub.frame("call", Some("sessions.conversation")).await;
    assert_eq!(history.value["params"]["sessionId"], "ended");
    history.result(snapshot(1, "old work")).await;
    view(&controller, |v| {
        v.selected_id() == Some("ended") && !v.conversation.loading
    })
    .await;
    controller
        .command(Command::Act {
            session: "ended".into(),
            action: Action::Send("new work".into()),
        })
        .unwrap();
    // The hub, not this client, says the session has ended.
    let send = hub.frame("call", Some("sessions.sendMessage")).await;
    assert_eq!(send.value["params"]["sessionId"], "ended");
    send.send
        .send(Message::Text(
            json!({"op":"error","id":send.value["id"],"error":ENDED_REFUSAL,"code":"ended"})
                .to_string(),
        ))
        .await
        .unwrap();
    let rejected = view(&controller, |v| v.sessions.receipt.is_some()).await;
    let receipt = rejected.sessions.receipt.as_ref().unwrap();
    assert!(receipt.error.is_some());
    assert_eq!(receipt.refusal.as_deref(), Some("ended"));
    let mut resume = launch_request();
    resume.resume_session_id = Some("ended".into());
    controller.command(Command::Create(resume)).unwrap();
    let spawn = hub.frame("call", Some("launch.spawn")).await;
    assert_eq!(spawn.value["params"]["resumeSessionId"], "ended");
    assert_eq!(spawn.value["params"]["permissionMode"], "ask");
}

fn paused(id: &str) -> Value {
    json!({"sessionId":id,"mode":"stopped","transport":"stream","cwd":"/work/project","provider":"codex"})
}

async fn open_paused(hub: &mut Hub, controller: &Controller) {
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([paused("a")]))
        .await;
    hub.frame("call", Some("sessions.conversation"))
        .await
        .result(json!({"seq":2,"first_seq":1,"items":[
            {"kind":"user_message","text":"first task"},
            {"kind":"assistant_text","text":"Done."}
        ]}))
        .await;
    view(controller, |v| {
        v.selected_id() == Some("a") && v.conversation.transcript.rows.len() == 2
    })
    .await;
}

/// Resuming the open conversation shows it under way before the hub
/// answers: the row reads Starting and the message waits under the
/// transcript as the user's own. The receipt confirms the bubble, and the
/// transcript's echo retires it.
#[tokio::test]
async fn a_resume_shows_its_message_and_a_starting_row_before_the_hub_answers() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    open_paused(&mut hub, &controller).await;
    let mut resume = launch_request();
    resume.resume_session_id = Some("a".into());
    resume.message = "  carry on  ".into();
    controller.command(Command::Create(resume)).unwrap();
    let spawn = hub.frame("call", Some("launch.spawn")).await;
    assert_eq!(spawn.value["params"]["message"], "carry on");
    // Nothing has answered the launch yet.
    let shown = view(&controller, |v| !v.sessions.pending_messages.is_empty()).await;
    assert!(shown.launch.creating && shown.launch.spawn_receipt.is_none());
    let bubble = &shown.sessions.pending_messages[0];
    assert_eq!((bubble.text.as_str(), bubble.accepted), ("carry on", false));
    assert_eq!(bubble.session, "a");
    let row = shown.sessions.roster.iter().find(|s| s.id == "a").unwrap();
    assert!(row.starting() && !row.stopped(), "the row reads Starting");
    assert_eq!(shown.conversation.transcript.rows.len(), 2, "history stays");

    spawn
        .result(json!({"sessionId":"a","messageQueued":true}))
        .await;
    let confirmed = view(&controller, |v| v.launch.spawn_receipt.is_some()).await;
    assert!(
        confirmed
            .launch
            .spawn_receipt
            .as_ref()
            .unwrap()
            .error
            .is_none()
    );
    assert_eq!(confirmed.sessions.pending_messages.len(), 1);
    assert!(confirmed.sessions.pending_messages[0].accepted);
    assert!(
        !confirmed.conversation.loading,
        "no loader over the history"
    );

    // The hub records the message its own way; the echo still retires it.
    hub.frame("call", Some("sessions.conversation"))
        .await
        .result(json!({"seq":3,"first_seq":1,"items":[
            {"kind":"user_message","text":"first task"},
            {"kind":"assistant_text","text":"Done."},
            {"kind":"user_message","text":"carry on\n\n(resumed)"}
        ]}))
        .await;
    let echoed = view(&controller, |v| v.conversation.transcript.rows.len() == 3).await;
    assert!(echoed.sessions.pending_messages.is_empty());
}

/// A refused resume takes back what it showed: the bubble goes and the row
/// is paused again, unless a newer snapshot already said otherwise.
#[tokio::test]
async fn a_refused_resume_takes_back_its_bubble_and_starting_row() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    open_paused(&mut hub, &controller).await;
    let mut resume = launch_request();
    resume.resume_session_id = Some("a".into());
    controller.command(Command::Create(resume.clone())).unwrap();
    let spawn = hub.frame("call", Some("launch.spawn")).await;
    view(&controller, |v| !v.sessions.pending_messages.is_empty()).await;
    spawn
        .send
        .send(Message::Text(
            json!({"op":"error","id":spawn.value["id"],"error":"codex is not installed"})
                .to_string(),
        ))
        .await
        .unwrap();
    let refused = view(&controller, |v| v.launch.spawn_receipt.is_some()).await;
    assert!(
        refused
            .launch
            .spawn_receipt
            .as_ref()
            .unwrap()
            .error
            .as_ref()
            .unwrap()
            .contains("not installed")
    );
    assert!(refused.sessions.pending_messages.is_empty());
    let row = refused
        .sessions
        .roster
        .iter()
        .find(|s| s.id == "a")
        .unwrap();
    assert!(row.stopped() && !row.starting(), "paused again");

    // A snapshot that arrives while the launch is out is newer than what
    // was shown: a refusal then leaves the row as the hub last said.
    controller.command(Command::Create(resume)).unwrap();
    let spawn = hub.frame("call", Some("launch.spawn")).await;
    view(&controller, |v| !v.sessions.pending_messages.is_empty()).await;
    spawn
        .event(
            "sessions.snapshot",
            json!({"sessionId":"a","mode":"input","label":"Woke elsewhere"}),
        )
        .await;
    view(&controller, |v| {
        v.sessions
            .roster
            .iter()
            .any(|s| s.label == "Woke elsewhere")
    })
    .await;
    spawn
        .send
        .send(Message::Text(
            json!({"op":"error","id":spawn.value["id"],"error":"already running"}).to_string(),
        ))
        .await
        .unwrap();
    let refused = view(&controller, |v| {
        v.launch
            .spawn_receipt
            .as_ref()
            .is_some_and(|r| r.error.as_deref().is_some_and(|e| e.contains("already")))
    })
    .await;
    assert!(refused.sessions.pending_messages.is_empty());
    let row = refused
        .sessions
        .roster
        .iter()
        .find(|s| s.id == "a")
        .unwrap();
    assert!(!row.stopped(), "the newer snapshot stands");
    assert_eq!(row.label, "Woke elsewhere");
}

/// A hub that lists the resume as starting and then refuses it has not
/// started anything: the row is paused again, and the roster is read anew
/// rather than left to the next slow reconciliation.
#[tokio::test]
async fn resume_refused_after_the_hub_listed_it_starting_is_paused_again() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    open_paused(&mut hub, &controller).await;
    let mut resume = launch_request();
    resume.resume_session_id = Some("a".into());
    controller.command(Command::Create(resume)).unwrap();
    let spawn = hub.frame("call", Some("launch.spawn")).await;
    view(&controller, |v| !v.sessions.pending_messages.is_empty()).await;
    spawn
        .event(
            "sessions.snapshot",
            json!({"sessionId":"a","mode":"unknown","starting":true,"label":"Listed"}),
        )
        .await;
    view(&controller, |v| {
        v.sessions.roster.iter().any(|s| s.label == "Listed")
    })
    .await;
    spawn
        .send
        .send(Message::Text(
            json!({"op":"error","id":spawn.value["id"],"error":"codex is not installed"})
                .to_string(),
        ))
        .await
        .unwrap();
    let refused = view(&controller, |v| v.launch.spawn_receipt.is_some()).await;
    let row = refused
        .sessions
        .roster
        .iter()
        .find(|s| s.id == "a")
        .unwrap();
    assert!(row.stopped() && !row.starting(), "paused again");
    assert!(refused.sessions.pending_messages.is_empty());
    hub.frame("call", Some("sessions.snapshots")).await;
}

/// The id a fresh launch proposes for its session: a version 4 UUID in the
/// lowercase hyphenated form a hub accepts.
fn proposed_id(params: &Value) -> String {
    let id = params["sessionId"].as_str().expect("a proposed sessionId");
    let parts: Vec<&str> = id.split('-').collect();
    assert_eq!(
        parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
        [8, 4, 4, 4, 12],
        "{id}"
    );
    assert!(
        id.chars()
            .all(|c| c == '-' || c.is_ascii_digit() || ('a'..='f').contains(&c)),
        "{id}"
    );
    assert!(parts[2].starts_with('4'), "version 4: {id}");
    assert!(
        matches!(parts[3].as_bytes()[0], b'8' | b'9' | b'a' | b'b'),
        "{id}"
    );
    id.to_owned()
}

/// A new session opens before the hub answers, under the id this client
/// proposes: a Starting row, selected, with the first message as the
/// user's own bubble and no loader. Nothing is read for it until the
/// receipt; then the bubble waits for the transcript's echo. An undelivered
/// message comes back as a draft instead.
#[tokio::test]
async fn a_new_session_opens_on_its_first_message_before_the_hub_answers() {
    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([]))
        .await;
    view(&controller, |v| v.shell.connected).await;
    controller
        .command(Command::Create(launch_request()))
        .unwrap();
    let spawn = hub.frame("call", Some("launch.spawn")).await;
    let proposed = proposed_id(&spawn.value["params"]);
    let before = view(&controller, |v| v.launch.shown.is_some()).await;
    assert!(before.launch.creating && before.launch.spawn_receipt.is_none());
    assert_eq!(before.launch.shown.as_ref().unwrap(), proposed.as_str());
    assert_eq!(before.selected_id(), Some(proposed.as_str()));
    assert!(!before.conversation.loading, "nothing to load yet");
    let row = before
        .sessions
        .roster
        .iter()
        .find(|s| s.id == proposed.as_str())
        .expect("a row for it");
    assert!(row.starting() && !row.stopped());
    assert_eq!(
        (row.label.as_str(), row.cwd.as_str()),
        ("My session", "/work/project")
    );
    let bubble = &before.sessions.pending_messages[0];
    assert_eq!(bubble.text, "Please inspect the project");
    assert!(!bubble.accepted && bubble.session == proposed.as_str());
    // A request about it is not sent: the hub may not know the session yet.
    controller
        .command(Command::Request(
            wks_native::requests::ContextRequest::Sessions(
                wks_native::requests::SessionsRequest::Checkpoints {
                    session: proposed.clone(),
                },
            ),
        ))
        .unwrap();

    spawn
        .result(json!({"sessionId":proposed,"messageQueued":true}))
        .await;
    let opened = view(&controller, |v| v.launch.spawn_receipt.is_some()).await;
    assert_eq!(opened.selected_id(), Some(proposed.as_str()));
    assert!(opened.launch.shown.is_none());
    assert!(!opened.conversation.loading, "nothing to load yet");
    assert!(opened.sessions.pending_messages[0].accepted);
    // Only now is anything asked about the session; the first such call is
    // its conversation, not the request made while it was only shown.
    let read = loop {
        let frame = hub.frame("call", None).await;
        let asked = frame.value["params"].to_string().contains(&proposed);
        if asked {
            break frame;
        }
    };
    assert_eq!(read.value["method"], "sessions.conversation");
    read.result(json!({"seq":1,"first_seq":1,"items":[
        {"kind":"user_message","text":"Please inspect the project"}
    ]}))
    .await;
    let echoed = view(&controller, |v| !v.conversation.transcript.rows.is_empty()).await;
    assert!(echoed.sessions.pending_messages.is_empty());

    // Not confirmed as delivered: a draft to review, never a bubble.
    controller
        .command(Command::Create(launch_request()))
        .unwrap();
    hub.frame("call", Some("launch.spawn"))
        .await
        .result(json!({"sessionId":"second"}))
        .await;
    let unsent = view(&controller, |v| v.selected_id() == Some("second")).await;
    assert!(unsent.sessions.pending_messages.is_empty());
    assert!(
        unsent
            .launch
            .spawn_receipt
            .as_ref()
            .unwrap()
            .unsent_message
            .is_some()
    );
}

/// The hub's own snapshot can say a launched session is working before the
/// launch's receipt arrives. The receipt then adds only what it knows (the
/// worktree the agent runs in): the row does not read Starting again.
#[tokio::test]
async fn a_receipt_does_not_take_a_launched_row_back_to_starting() {
    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    fleet.result(json!([])).await;
    view(&controller, |v| v.shell.connected).await;
    controller
        .command(Command::Create(launch_request()))
        .unwrap();
    let spawn = hub.frame("call", Some("launch.spawn")).await;
    let proposed = proposed_id(&spawn.value["params"]);
    view(&controller, |v| v.launch.shown.is_some()).await;
    fleet
        .event(
            "sessions.snapshot",
            json!({"sessionId":proposed,"mode":"working","transport":"stream",
                "cwd":"/work/project","label":"My session"}),
        )
        .await;
    let working = |v: &View| {
        v.sessions
            .roster
            .iter()
            .any(|s| s.id == proposed.as_str() && s.working())
    };
    view(&controller, working).await;
    spawn
        .result(json!({"sessionId":proposed,"messageQueued":true,
            "worktree":{"projectCwd":"/work/project","executionCwd":"/trees/project/fix",
                "requested":true,"allocated":true,"fallback":false,"branch":"wks/fix"}}))
        .await;
    let confirmed = view(&controller, |v| v.launch.spawn_receipt.is_some()).await;
    let row = confirmed
        .sessions
        .roster
        .iter()
        .find(|s| s.id == proposed.as_str())
        .expect("its row");
    assert!(row.working() && !row.starting(), "still what the hub said");
    assert_eq!(row.cwd.as_str(), "/trees/project/fix", "where it runs");
}

/// A refused launch takes back what it showed: the row and the bubble go,
/// and the conversation that was open before is open again.
#[tokio::test]
async fn a_refused_launch_takes_back_its_row_and_reopens_what_was_open() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    open_paused(&mut hub, &controller).await;
    controller
        .command(Command::Create(launch_request()))
        .unwrap();
    let spawn = hub.frame("call", Some("launch.spawn")).await;
    let proposed = proposed_id(&spawn.value["params"]);
    view(&controller, |v| v.selected_id() == Some(proposed.as_str())).await;
    spawn
        .send
        .send(Message::Text(
            json!({"op":"error","id":spawn.value["id"],"error":"codex is not installed"})
                .to_string(),
        ))
        .await
        .unwrap();
    let refused = view(&controller, |v| v.launch.spawn_receipt.is_some()).await;
    let receipt = refused.launch.spawn_receipt.as_ref().unwrap();
    assert!(receipt.error.as_ref().unwrap().contains("not installed"));
    assert!(refused.launch.shown.is_none() && !refused.launch.creating);
    assert_eq!(refused.selected_id(), Some("a"), "back where it was");
    assert!(
        !refused
            .sessions
            .roster
            .iter()
            .any(|s| s.id == proposed.as_str())
    );
    assert!(refused.sessions.pending_messages.is_empty());
}

/// A hub that refuses the proposed id has not refused the launch: an id
/// already in use is proposed again under another, and a hub that takes no
/// proposal gets the launch with none, opening on its receipt as before.
#[tokio::test]
async fn a_refused_session_id_is_proposed_again_or_left_to_the_hub() {
    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([]))
        .await;
    view(&controller, |v| v.shell.connected).await;
    controller
        .command(Command::Create(launch_request()))
        .unwrap();
    let refuse = |frame: &Frame, error: &str| {
        let send = frame.send.clone();
        let reply = json!({"op":"error","id":frame.value["id"],"error":error}).to_string();
        async move { send.send(Message::Text(reply)).await.unwrap() }
    };
    let first = hub.frame("call", Some("launch.spawn")).await;
    let one = proposed_id(&first.value["params"]);
    refuse(&first, "sessionId is already in use; propose a new one").await;
    let second = hub.frame("call", Some("launch.spawn")).await;
    let two = proposed_id(&second.value["params"]);
    assert_ne!(one, two);
    let shown = view(&controller, |v| v.selected_id() == Some(two.as_str())).await;
    assert!(shown.launch.creating && shown.launch.spawn_receipt.is_none());
    assert!(!shown.sessions.roster.iter().any(|s| s.id == one.as_str()));
    assert_eq!(shown.sessions.pending_messages.len(), 1);

    refuse(
        &second,
        "sessionId cannot be proposed for a leased remote launch",
    )
    .await;
    let third = hub.frame("call", Some("launch.spawn")).await;
    assert!(third.value["params"].get("sessionId").is_none());
    assert_eq!(
        third.value["params"]["message"],
        "Please inspect the project"
    );
    let waiting = view(&controller, |v| v.launch.shown.is_none()).await;
    assert!(waiting.launch.creating && waiting.launch.spawn_receipt.is_none());
    assert!(waiting.sessions.roster.is_empty() && waiting.sessions.pending_messages.is_empty());
    third
        .result(json!({"sessionId":"real","messageQueued":true}))
        .await;
    let created = view(&controller, |v| v.launch.spawn_receipt.is_some()).await;
    assert_eq!(created.selected_id(), Some("real"));
    assert!(created.sessions.pending_messages[0].accepted);
}

/// Transcript reads ask the engine for the end of each long result and for
/// the list of what it cut: a cut result's row is labelled as clipped even
/// though what arrived fits the row. Inputs are asked for whole.
#[tokio::test]
async fn transcript_reads_ask_for_result_tails_and_label_what_the_engine_cut() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([session("a")]))
        .await;
    let read = hub.frame("call", Some("sessions.conversation")).await;
    assert_eq!(
        read.value["params"],
        json!({"sessionId":"a","limit":200,"resultChars":65536,"clip":"end"})
    );
    read.result(json!({"seq":4,"first_seq":1,"items":[
        {"kind":"tool_use","id":"t1","name":"Bash","input":{"command":"make"}},
        {"kind":"tool_result","tool_use_id":"t1","content":"...ok"},
        {"kind":"tool_use","id":"t2","name":"Bash","input":{"command":"ls"}},
        {"kind":"tool_result","tool_use_id":"t2","content":"a b"}
    ],"clipped":[{"index":1,"result_chars":900000}]}))
        .await;
    let shown = view(&controller, |v| v.conversation.transcript.rows.len() == 2).await;
    let rows = &shown.conversation.transcript.rows;
    assert_eq!(rows[0].tool.as_ref().unwrap().output, "...ok");
    assert!(rows[0].truncated, "the engine cut it: labelled");
    assert!(!rows[1].truncated, "whole");
}

/// A hub or engine that does not know `clip` answers without the list of
/// what was cut, and may have kept the START of a long result unmarked:
/// such a reply is not shown. It is read again whole, and so is everything
/// else on that connection. A reply with nothing long enough to have been
/// cut is used as it is.
#[tokio::test]
async fn a_hub_that_ignores_clip_is_read_whole() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([session("a"), session("b")]))
        .await;
    let first = hub.frame("call", Some("sessions.conversation")).await;
    assert_eq!(first.value["params"]["clip"], "end");
    let start_only = "s".repeat(65536);
    first
        .result(json!({"seq":2,"first_seq":1,"items":[
            {"kind":"tool_use","id":"t1","name":"Bash","input":{"command":"make"}},
            {"kind":"tool_result","tool_use_id":"t1","content":start_only}
        ]}))
        .await;
    let again = hub.frame("call", Some("sessions.conversation")).await;
    assert_eq!(
        again.value["params"],
        json!({"sessionId":"a","limit":200}),
        "asked whole"
    );
    let whole = format!("{}THE END", "s".repeat(70000));
    again
        .result(json!({"seq":2,"first_seq":1,"items":[
            {"kind":"tool_use","id":"t1","name":"Bash","input":{"command":"make"}},
            {"kind":"tool_result","tool_use_id":"t1","content":whole}
        ]}))
        .await;
    let shown = view(&controller, |v| !v.conversation.transcript.rows.is_empty()).await;
    let row = &shown.conversation.transcript.rows[0];
    assert!(row.tool.as_ref().unwrap().output.ends_with("THE END"));
    assert!(row.truncated, "cut here, to its newest output");

    // The rest of the connection asks for results whole.
    controller.command(Command::Select("b".into())).unwrap();
    let other = loop {
        let frame = hub.frame("call", Some("sessions.conversation")).await;
        if frame.value["params"]["sessionId"] == "b" {
            break frame;
        }
    };
    assert_eq!(other.value["params"], json!({"sessionId":"b","limit":200}));
}

/// A reply with no items and no list of what was cut says nothing about
/// whether the engine knows `clip` (one that does once answered a session
/// with no log that way): the connection keeps asking for result tails.
#[tokio::test]
async fn an_empty_reply_without_the_cut_list_keeps_clipping_on() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([session("a"), session("b")]))
        .await;
    let first = hub.frame("call", Some("sessions.conversation")).await;
    assert_eq!(first.value["params"]["clip"], "end");
    first
        .result(json!({"seq":0,"first_seq":0,"items":[]}))
        .await;
    view(&controller, |v| {
        v.selected_id() == Some("a") && !v.conversation.loading
    })
    .await;
    controller.command(Command::Select("b".into())).unwrap();
    let other = loop {
        let frame = hub.frame("call", Some("sessions.conversation")).await;
        if frame.value["params"]["sessionId"] == "b" {
            break frame;
        }
    };
    assert_eq!(
        other.value["params"],
        json!({"sessionId":"b","limit":200,"resultChars":65536,"clip":"end"})
    );
}

#[tokio::test]
async fn end_model_and_question_controls_use_structured_contracts() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let mut row = session("a");
    row["pendingQuestions"] = json!([{"question":"Which?","options":[{"label":"One"}]}]);
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([row]))
        .await;
    hub.frame("call", Some("sessions.conversation"))
        .await
        .result(snapshot(1, "a"))
        .await;
    view(&controller, |v| {
        v.selected_id() == Some("a") && !v.conversation.loading
    })
    .await;
    controller
        .command(Command::Act {
            session: "a".into(),
            action: Action::Answers(vec!["One".into()], None),
        })
        .unwrap();
    let answer = hub.frame("call", Some("sessions.answer")).await;
    assert_eq!(answer.value["params"]["answers"], json!(["One"]));
    assert_eq!(answer.value["params"]["answerKinds"], json!(["text"]));
    answer.result(json!({"ok":true})).await;
    view(&controller, |v| {
        v.sessions.receipt.is_some() && !v.shell.busy
    })
    .await;
    controller
        .command(Command::Act {
            session: "a".into(),
            action: Action::SetModel {
                model: "opus".into(),
                context_window: Some(1_000_000),
                effort: None,
            },
        })
        .unwrap();
    let model = hub.frame("call", Some("sessions.setModel")).await;
    assert_eq!(model.value["params"]["contextWindow"], 1_000_000);
    assert!(
        model.value["params"].get("effort").is_none(),
        "effort never rides on the model call"
    );
    model
        .result(json!({"ok":true,"disposition":"queued"}))
        .await;
    view(&controller, |v| {
        v.shell.notice.contains("queued") && !v.shell.busy
    })
    .await;
    // Model and effort together: the model call first, then sessions.setEffort,
    // which the hub routes per provider (Claude's /effort, Codex's thread).
    controller
        .command(Command::Act {
            session: "a".into(),
            action: Action::SetModel {
                model: "gpt-5.5".into(),
                context_window: None,
                effort: Some("high".into()),
            },
        })
        .unwrap();
    hub.frame("call", Some("sessions.setModel"))
        .await
        .result(json!({"ok":true,"model":"gpt-5.5"}))
        .await;
    let effort = hub.frame("call", Some("sessions.setEffort")).await;
    assert_eq!(effort.value["params"]["effort"], "high");
    assert_eq!(effort.value["params"]["sessionId"], "a");
    effort
        .result(json!({"ok":false,"error":"this session can't take input right now (ended)"}))
        .await;
    view(&controller, |v| {
        v.shell.notice.contains("model change was accepted")
            && v.shell.notice.contains("ended")
            && !v.shell.busy
    })
    .await;
    controller
        .command(Command::Act {
            session: "a".into(),
            action: Action::SetEffort("low".into()),
        })
        .unwrap();
    let effort = hub.frame("call", Some("sessions.setEffort")).await;
    assert_eq!(effort.value["params"]["effort"], "low");
    effort.result(json!({"ok":true,"effort":"low"})).await;
    view(&controller, |v| {
        v.sessions
            .receipt
            .as_ref()
            .is_some_and(|r| matches!(r.action, Action::SetEffort(_)) && r.error.is_none())
            && !v.shell.busy
    })
    .await;
    controller
        .command(Command::Act {
            session: "a".into(),
            action: Action::Terminate,
        })
        .unwrap();
    let end = hub.frame("call", Some("sessions.signal")).await;
    assert_eq!(end.value["params"]["signal"], "SIGTERM");
}

#[tokio::test]
async fn attachment_upload_is_bound_to_original_session_and_checks_limits() {
    use wks_native::sessions::attachments::AttachmentSource;

    use wks_native::requests::SessionsRequest;

    use wks_native::requests::ContextRequest;
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([session("a"), session("b")]))
        .await;
    hub.frame("call", Some("sessions.conversation"))
        .await
        .result(snapshot(1, "a"))
        .await;
    view(&controller, |v| {
        v.selected_id() == Some("a") && !v.conversation.loading
    })
    .await;
    controller
        .command(Command::Request(ContextRequest::Sessions(
            SessionsRequest::Upload {
                session: "a".into(),
                source: AttachmentSource::Image {
                    name: "screen.png".into(),
                    bytes: Arc::new(vec![1, 2, 3]),
                },
            },
        )))
        .unwrap();
    let upload = hub.frame("call", Some("files.upload")).await;
    assert_eq!(upload.value["params"]["dataBase64"], "AQID");
    controller.command(Command::Select("b".into())).unwrap();
    view(&controller, |v| v.selected_id() == Some("b")).await;
    upload
        .result(json!({"path":"/remote/uploads/abc.png"}))
        .await;
    let result = view(&controller, |v| {
        v.sessions.upload.status().is_some_and(|s| !s.loading)
    })
    .await;
    assert!(
        matches!(&result.sessions.upload.request, Some(SessionsRequest::Upload { session, .. }) if session == "a")
    );
    assert_eq!(
        result.sessions.upload.ready().unwrap().path,
        "/remote/uploads/abc.png"
    );
}

#[tokio::test]
async fn queued_bubbles_wait_for_a_new_authoritative_user_turn() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    let mut s = session("a");
    s["mode"] = json!("responding");
    fleet.result(json!([s])).await;
    let read = hub.frame("call", Some("sessions.conversation")).await;
    let old = json!({"seq":2,"first_seq":1,"items":[{"kind":"user_message","text":"again"},{"kind":"assistant_text","text":"Working"}]});
    read.result(old.clone()).await;
    view(&controller, |v| v.conversation.transcript.seq == Some(2)).await;
    controller
        .command(Command::Act {
            session: "a".into(),
            action: Action::Send("again".into()),
        })
        .unwrap();
    let send = hub.frame("call", Some("sessions.sendMessage")).await;
    let pending = view(&controller, |v| !v.sessions.pending_messages.is_empty()).await;
    assert!(
        pending.sessions.pending_messages[0].steered,
        "sent mid-turn: steered into it"
    );
    assert!(
        !pending.sessions.pending_messages[0].queued,
        "only the daemon's reply says a send waits for the turn end"
    );
    assert!(!pending.sessions.pending_messages[0].accepted);
    send.result(json!({"ok":true,"queued":true})).await;
    let reread = hub.frame("call", Some("sessions.conversation")).await;
    reread.result(old).await;
    let accepted = view(&controller, |v| {
        v.sessions
            .pending_messages
            .first()
            .is_some_and(|p| p.accepted)
            && !v.conversation.loading
    })
    .await;
    assert!(
        accepted.shell.notice.is_empty(),
        "queued sends already have inline feedback"
    );
    assert_eq!(
        accepted.sessions.pending_messages.len(),
        1,
        "an identical historical send is not acknowledgement"
    );
    controller
        .command(Command::Act {
            session: "a".into(),
            action: Action::Send("again".into()),
        })
        .unwrap();
    let second = hub.frame("call", Some("sessions.sendMessage")).await;
    second.result(json!({"ok":true,"queued":true})).await;
    hub.frame("call",Some("sessions.conversation")).await.result(json!({"seq":2,"first_seq":1,"items":[{"kind":"user_message","text":"again"},{"kind":"assistant_text","text":"Working"}]})).await;
    view(&controller, |v| {
        v.sessions.pending_messages.len() == 2 && v.sessions.pending_messages[1].accepted
    })
    .await;
    reread
        .event(
            "sessions.conversation.a",
            json!({"seq":3,"items":[{"kind":"user_message","text":"again"}]}),
        )
        .await;
    view(&controller, |v| {
        v.conversation.transcript.seq == Some(3) && v.sessions.pending_messages.len() == 1
    })
    .await;
    reread
        .event(
            "sessions.snapshot",
            json!({"sessionId":"a","label":"after first echo"}),
        )
        .await;
    let next = view(&controller, |v| {
        v.sessions
            .roster
            .iter()
            .any(|s| s.label == "after first echo")
    })
    .await;
    assert_eq!(
        next.sessions.pending_messages.len(),
        1,
        "the first echo cannot acknowledge a second identical send on the next frame"
    );
    reread
        .event(
            "sessions.conversation.a",
            json!({"seq":4,"items":[{"kind":"user_message","text":"again"}]}),
        )
        .await;
    view(&controller, |v| {
        v.conversation.transcript.seq == Some(4) && v.sessions.pending_messages.is_empty()
    })
    .await;
}

#[tokio::test]
async fn a_message_to_the_lookout_shows_once_without_the_hubs_digest() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    fleet.result(json!([session("a")])).await;
    let read = hub.frame("call", Some("sessions.conversation")).await;
    read.result(json!({"seq":1,"first_seq":1,"items":[]})).await;
    view(&controller, |v| v.conversation.transcript.seq == Some(1)).await;
    controller
        .command(Command::Act {
            session: "a".into(),
            action: Action::Send("whats your name".into()),
        })
        .unwrap();
    let send = hub.frame("call", Some("sessions.sendMessage")).await;
    view(&controller, |v| !v.sessions.pending_messages.is_empty()).await;
    send.result(json!({"ok":true})).await;
    // The conversation echoes what the agent received: digest first.
    let delivered = format!(
        "{}\n```lookout-digest\n- Update the CLI [d2ac] in demo: finished\n```\n\nwhats your name",
        workspacer_kernel::hub_blocks::DIGEST_HEADING
    );
    let items = json!([
        {"kind":"user_message","text":delivered},
        {"kind":"assistant_text","text":"I'm Juno, your assistant."}
    ]);
    hub.frame("call", Some("sessions.conversation"))
        .await
        .result(json!({"seq":3,"first_seq":1,"items":items}))
        .await;
    let settled = view(&controller, |v| {
        v.conversation.transcript.seq == Some(3) && v.sessions.pending_messages.is_empty()
    })
    .await;
    let rows: Vec<_> = settled
        .conversation
        .transcript
        .rows
        .iter()
        .map(|r| (r.role.as_str(), r.text.as_str()))
        .collect();
    assert_eq!(
        rows,
        [
            ("You", "whats your name"),
            ("Assistant", "I'm Juno, your assistant.")
        ]
    );
}

#[tokio::test]
async fn a_send_holds_only_its_own_session_until_answered() {
    // A send may wait as long as a launch (the assistant starting a fresh
    // conversation): it never holds the whole app, only a second send of
    // its own session's draft.
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([session("a")]))
        .await;
    hub.frame("call", Some("sessions.conversation"))
        .await
        .result(snapshot(1, "a"))
        .await;
    view(&controller, |v| {
        v.selected_id() == Some("a") && !v.conversation.loading
    })
    .await;
    controller
        .command(Command::Act {
            session: "a".into(),
            action: Action::Send("first".into()),
        })
        .unwrap();
    let send = hub.frame("call", Some("sessions.sendMessage")).await;
    let waiting = view(&controller, |v| v.sessions.sending_to(&"a".into())).await;
    assert!(!waiting.shell.busy, "a send does not hold the app");
    // The same draft again while the first is unanswered: never sent.
    controller
        .command(Command::Act {
            session: "a".into(),
            action: Action::Send("first".into()),
        })
        .unwrap();
    // Any other control still goes through meanwhile.
    controller
        .command(Command::Act {
            session: "a".into(),
            action: Action::Stop,
        })
        .unwrap();
    let stop = loop {
        let frame = hub.frame("call", None).await;
        assert_ne!(
            frame.value["method"], "sessions.sendMessage",
            "a second send while the first waits"
        );
        if frame.value["method"] == "sessions.signal" {
            break frame;
        }
    };
    stop.result(json!({"ok":true})).await;
    view(&controller, |v| {
        v.sessions
            .receipt
            .as_ref()
            .is_some_and(|r| matches!(r.action, Action::Stop))
            && !v.shell.busy
            && v.sessions.sending_to(&"a".into())
    })
    .await;
    send.result(json!({"ok":true})).await;
    view(&controller, |v| {
        !v.sessions.sending_to(&"a".into())
            && v.sessions
                .receipt
                .as_ref()
                .is_some_and(|r| matches!(r.action, Action::Send(_)))
    })
    .await;
    // Answered: the next send goes.
    controller
        .command(Command::Act {
            session: "a".into(),
            action: Action::Send("second".into()),
        })
        .unwrap();
    let second = hub.frame("call", Some("sessions.sendMessage")).await;
    assert_eq!(second.value["params"]["text"], "second");
}

#[tokio::test]
async fn receipts_that_settle_out_of_order_are_all_kept() {
    // A send no longer holds the controller: a Stop sent after it can be
    // answered first. Both receipts stay readable, in the order they
    // settled, and the send's success leaves the Stop's notice alone.
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([session("a")]))
        .await;
    hub.frame("call", Some("sessions.conversation"))
        .await
        .result(snapshot(1, "a"))
        .await;
    view(&controller, |v| {
        v.selected_id() == Some("a") && !v.conversation.loading
    })
    .await;
    controller
        .command(Command::Act {
            session: "a".into(),
            action: Action::Send("first".into()),
        })
        .unwrap();
    let send = hub.frame("call", Some("sessions.sendMessage")).await;
    view(&controller, |v| v.sessions.sending_to(&"a".into())).await;
    controller
        .command(Command::Act {
            session: "a".into(),
            action: Action::Stop,
        })
        .unwrap();
    let stop = hub.frame("call", Some("sessions.signal")).await;
    stop.result(json!({"ok":false,"error":"not running"})).await;
    let stopped = view(&controller, |v| {
        v.sessions
            .receipt
            .as_ref()
            .is_some_and(|r| matches!(r.action, Action::Stop))
            && !v.shell.busy
    })
    .await;
    let notice = stopped.shell.notice.clone();
    assert!(notice.contains("not running"), "{notice}");
    send.result(json!({"ok":true})).await;
    let settled = view(&controller, |v| !v.sessions.sending_to(&"a".into())).await;
    let order: Vec<_> = settled
        .sessions
        .action_receipts()
        .map(|r| (r.number, matches!(r.action, Action::Send(_))))
        .collect();
    let (stop_number, send_number) = (order[0].0, order[1].0);
    assert_eq!(order.len(), 2, "{order:?}");
    assert!(!order[0].1 && order[1].1, "Stop, then the send: {order:?}");
    assert!(
        send_number < stop_number,
        "the send was asked for first: {order:?}"
    );
    assert!(
        settled
            .sessions
            .receipt
            .as_ref()
            .is_some_and(|r| r.number == send_number && r.error.is_none())
    );
    assert_eq!(
        settled.shell.notice, notice,
        "a quiet send keeps the notice"
    );

    // A send the hub stopped waiting for may still arrive: said so, not
    // shown as the hub's raw text.
    controller
        .command(Command::Act {
            session: "a".into(),
            action: Action::Send("second".into()),
        })
        .unwrap();
    let send = hub.frame("call", Some("sessions.sendMessage")).await;
    send.send
        .send(Message::Text(
            json!({"op":"error","id":send.value["id"],
                "error":"call timed out; outcome is unknown, do not automatically retry"})
            .to_string(),
        ))
        .await
        .unwrap();
    let unknown = view(&controller, |v| {
        !v.sessions.sending_to(&"a".into()) && v.sessions.action_receipts().count() == 3
    })
    .await;
    assert_eq!(
        unknown.shell.notice,
        "The message may have been sent; check the conversation before sending again"
    );

    // A retry that goes through clears that send's own warning (a notice
    // another action wrote is kept, as above).
    controller
        .command(Command::Act {
            session: "a".into(),
            action: Action::Send("third".into()),
        })
        .unwrap();
    hub.frame("call", Some("sessions.sendMessage"))
        .await
        .result(json!({"ok":true}))
        .await;
    let retried = view(&controller, |v| {
        !v.sessions.sending_to(&"a".into()) && v.sessions.action_receipts().count() == 4
    })
    .await;
    assert_eq!(
        retried.shell.notice, "",
        "the retry cleared the stale warning"
    );
}

/// Send now, the hub-owned queue's calls (Send again as a queue-then-dismiss
/// pair), queue state from snapshot rows, and refused live switches named in
/// the notice.
#[tokio::test]
async fn delivery_modes_and_queue_changes_use_the_hub_contracts() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let mut row = session("a");
    row["mode"] = json!("responding");
    row["queuedMessages"] = json!([{"id":"q1","text":"later","createdAt":5}]);
    row["queuePaused"] = json!(true);
    row["queueError"] = json!("delivery refused");
    row["queueUncertain"] = json!({"id":"q0","text":"maybe sent","at":4});
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([row]))
        .await;
    let read = hub.frame("call", Some("sessions.conversation")).await;
    read.result(snapshot(1, "Working")).await;
    let v = view(&controller, |v| {
        v.conversation.transcript.seq == Some(1) && !v.conversation.loading
    })
    .await;
    let queue = &v.sessions.roster[0].queue;
    assert_eq!(queue.entries[0].text, "later");
    assert!(queue.paused);
    assert_eq!(queue.uncertain.as_ref().unwrap().id, "q0");
    controller
        .command(Command::Act {
            session: "a".into(),
            action: Action::SendNow("stop and look".into()),
        })
        .unwrap();
    let send = hub.frame("call", Some("sessions.sendMessage")).await;
    assert_eq!(send.value["params"]["delivery"], "now");
    assert_eq!(send.value["params"]["text"], "stop and look");
    let pending = view(&controller, |v| !v.sessions.pending_messages.is_empty()).await;
    assert!(
        pending.sessions.pending_messages[0].now && pending.sessions.pending_messages[0].steered
    );
    send.result(json!({"ok":true})).await;
    view(&controller, |v| {
        v.sessions.receipt.is_some() && !v.shell.busy
    })
    .await;
    let op = |op| Command::Act {
        session: "a".into(),
        action: Action::Queue(op),
    };
    use wks_native::sessions::message_queue::Op;
    controller
        .command(op(Op::Add("after this turn".into())))
        .unwrap();
    let add = hub.frame("call", Some("sessions.queueAdd")).await;
    assert_eq!(
        add.value["params"],
        json!({"sessionId":"a","text":"after this turn"})
    );
    add.result(json!({"id":"q2","queue":[]})).await;
    view(&controller, |v| {
        v.sessions
            .receipt
            .as_ref()
            .is_some_and(|r| matches!(r.action, Action::Queue(Op::Add(_))) && r.error.is_none())
            && !v.shell.busy
    })
    .await;
    controller
        .command(op(Op::Move {
            id: "q2".into(),
            index: 0,
        }))
        .unwrap();
    let moved = hub.frame("call", Some("sessions.queueMove")).await;
    assert_eq!(moved.value["params"]["index"], 0);
    moved
        .result(json!({"ok":false,"error":"queued message not found"}))
        .await;
    view(&controller, |v| {
        v.shell.notice == "Queue change failed: queued message not found" && !v.shell.busy
    })
    .await;
    controller
        .command(op(Op::Resend {
            uncertain: "q0".into(),
            text: "maybe sent".into(),
        }))
        .unwrap();
    let again = hub.frame("call", Some("sessions.queueAdd")).await;
    assert_eq!(again.value["params"]["text"], "maybe sent");
    again.result(json!({"id":"q3","queue":[]})).await;
    let dismiss = hub.frame("call", Some("sessions.queueRemove")).await;
    assert_eq!(
        dismiss.value["params"],
        json!({"sessionId":"a","id":"q0"}),
        "the uncertain record is dismissed only after the add"
    );
    dismiss.result(json!({"queue":[]})).await;
    view(&controller, |v| {
        v.sessions.receipt.as_ref().is_some_and(|r| {
            matches!(r.action, Action::Queue(Op::Resend { .. })) && r.error.is_none()
        }) && !v.shell.busy
    })
    .await;
    controller
        .command(Command::Act {
            session: "a".into(),
            action: Action::SetEffort("high".into()),
        })
        .unwrap();
    let effort = hub.frame("call", Some("sessions.setEffort")).await;
    effort
        .result(json!({"ok":false,"error":"the CLI rejected the effort switch"}))
        .await;
    view(&controller, |v| {
        v.shell.notice == "Effort change refused: the CLI rejected the effort switch"
            && !v.shell.busy
    })
    .await;
    // A stopped session's queue can still be tidied, never added to.
    effort
        .event(
            "sessions.snapshot",
            json!({"sessionId":"a","mode":"stopped"}),
        )
        .await;
    view(&controller, |v| v.sessions.roster[0].stopped()).await;
    controller.command(op(Op::Add("refused".into()))).unwrap();
    view(&controller, |v| {
        v.sessions.receipt.as_ref().is_some_and(|r| {
            matches!(&r.action, Action::Queue(Op::Add(text)) if text == "refused")
                && r.error.is_some()
        })
    })
    .await;
    controller.command(op(Op::Clear)).unwrap();
    let clear = hub.frame("call", Some("sessions.queueClear")).await;
    assert_eq!(clear.value["params"], json!({"sessionId":"a"}));
}

#[tokio::test]
async fn native_card_diffs_use_the_owner_validated_desktop_service() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([session("a")]))
        .await;
    hub.frame("call", Some("sessions.conversation"))
        .await
        .result(snapshot(1, "Ready"))
        .await;
    view(&controller, |v| v.conversation.transcript.seq == Some(1)).await;
    controller
        .command(Command::Request(ContextRequest::Workspace(
            wks_native::requests::WorkspaceRequest::CardDiff {
                session: "a".into(),
                path: "src/lib.rs".into(),
            },
        )))
        .unwrap();
    let request = hub.frame("call", Some("ui.htmlCardDiff")).await;
    assert_eq!(
        request.value["params"],
        json!({"ownerId":"a","target":"src/lib.rs"})
    );
    request
        .result(json!({"ok":false,"error":"Path is outside the owning project"}))
        .await;
    let v = view(&controller, |v| v.workspace.card_diff.error.is_some()).await;
    assert!(
        v.workspace
            .card_diff
            .error
            .as_ref()
            .unwrap()
            .contains("outside")
    );
}

#[tokio::test]
async fn ui_events_are_bounded_display_intents_and_terminal_requests_never_spawn_headlessly() {
    use wks_native::shell::ui_requests::{Intent, MAX_PENDING};
    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    let subscription = loop {
        let frame = hub.frame("subscribe", None).await;
        if frame.value["topics"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "facade.openTerminal")
        {
            break frame;
        }
    };
    for topic in wks_native::shell::ui_requests::TOPICS {
        assert!(
            subscription.value["topics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == topic)
        );
    }
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    fleet.result(json!([])).await;
    let payload = json!({"cwd":"/workspace","command":"echo visible only","label":"Checks","parentSessionId":"manager"});
    fleet.event("facade.openTerminal", payload.clone()).await;
    let pending = view(&controller, |v| v.shell.ui_requests.len() == 1).await;
    assert!(
        matches!(&pending.shell.ui_requests[0].intent,Intent::Terminal{command,..} if command=="echo visible only")
    );
    assert_eq!(pending.shell.ui_requests[0].payload, payload);
    tokio::time::sleep(Duration::from_millis(60)).await;
    while let Ok(frame) = hub.frames.try_recv() {
        assert_ne!(frame.value["method"], "terminals.create");
        assert_ne!(frame.value["method"], "launch.spawn");
        assert_ne!(frame.value["method"], "sessions.terminalInput");
    }
    controller
        .command(Command::ConsumeUiRequest(
            pending.shell.ui_requests[0].number,
        ))
        .unwrap();
    view(&controller, |v| v.shell.ui_requests.is_empty()).await;
    for _ in 0..MAX_PENDING + 2 {
        fleet
            .event("command.open_spawn_dialog", json!({"cwd":"/project"}))
            .await;
    }
    let full = view(&controller, |v| !v.shell.ui_request_warning.is_empty()).await;
    assert_eq!(full.shell.ui_requests.len(), MAX_PENDING);
    assert!(!full.launch.creating);
    assert!(full.launch.spawn_receipt.is_none());
}

#[tokio::test]
async fn foreign_ui_requests_cannot_navigate_the_local_workspace() {
    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    fleet.result(json!([])).await;
    view(&controller, |v| v.shell.connected).await;
    fleet.send.send(Message::Text(json!({"op":"event","event":{"type":"facade.openTerminal","hub":"other","data":{"cwd":"/remote","command":"no"}}}).to_string())).await.unwrap();
    fleet
        .event(
            "command.focus_agent",
            json!({"sessionId":"foreign","hub":"other"}),
        )
        .await;
    fleet
        .event("command.open_pane", json!({"paneType":"settings"}))
        .await;
    let v = view(&controller, |v| !v.shell.ui_requests.is_empty()).await;
    assert_eq!(v.shell.ui_requests.len(), 1);
    assert!(
        matches!(&v.shell.ui_requests[0].intent,wks_native::shell::ui_requests::Intent::OpenPane{pane_type,..} if pane_type=="settings")
    );
}

#[tokio::test]
async fn power_close_before_and_after_hello_requires_explicit_resume_and_never_replays() {
    let _aliases = alias_turn(false).await;
    use tokio_tungstenite::tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};
    for hello in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config =
            Config::new(format!("ws://{}/bus", listener.local_addr().unwrap()), None).unwrap();
        let (client, events) = Client::start(config);
        let (stream, _) = timeout(DEADLINE, listener.accept()).await.unwrap().unwrap();
        let mut socket = accept_async(stream).await.unwrap();
        let pending = if hello {
            socket
                .send(Message::Text(
                    json!({"op":"hello","hubProtocol":HUB_PROTOCOL}).to_string(),
                ))
                .await
                .unwrap();
            connected(&events).await;
            let client = client.clone();
            let pending = tokio::spawn(async move {
                client
                    .call(
                        "sessions.sendMessage",
                        json!({"sessionId":"a","text":"once"}),
                    )
                    .await
            });
            loop {
                if let Some(Ok(Message::Text(text))) = socket.next().await {
                    let frame: Value = serde_json::from_str(&text).unwrap();
                    if frame["op"] == "call" {
                        assert_eq!(frame["method"], "sessions.sendMessage");
                        break;
                    }
                }
            }
            Some(pending)
        } else {
            None
        };
        socket
            .send(Message::Close(Some(CloseFrame {
                code: CloseCode::Library(4001),
                reason: "machine stopping; reconnect only to wake".into(),
            })))
            .await
            .unwrap();
        timeout(DEADLINE, async {
            while !matches!(events.recv().await.unwrap(), Event::PowerPaused) {}
        })
        .await
        .unwrap();
        if let Some(pending) = pending {
            assert!(
                pending
                    .await
                    .unwrap()
                    .unwrap_err()
                    .to_string()
                    .contains("outcome unknown")
            );
        }
        assert!(client.call("fixture.read", json!({})).await.is_err());
        client
            .topics(BTreeSet::from(["sessions.snapshot".into()]))
            .await
            .unwrap();
        assert!(
            timeout(Duration::from_millis(650), listener.accept())
                .await
                .is_err(),
            "paused client redialed without user intent"
        );
        client.resume_power_pause().unwrap();
        assert!(
            client.resume_power_pause().is_err(),
            "duplicate resume queued for a later pause"
        );
        let (stream, _) = timeout(DEADLINE, listener.accept()).await.unwrap().unwrap();
        let mut socket = accept_async(stream).await.unwrap();
        socket
            .send(Message::Text(
                json!({"op":"hello","hubProtocol":HUB_PROTOCOL}).to_string(),
            ))
            .await
            .unwrap();
        connected(&events).await;
        let frame = timeout(DEADLINE, async {
            loop {
                if let Some(Ok(Message::Text(text))) = socket.next().await {
                    break serde_json::from_str::<Value>(&text).unwrap();
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(frame["op"], "subscribe");
        assert_eq!(frame["topics"], json!(["sessions.snapshot"]));
        assert!(
            timeout(Duration::from_millis(80), socket.next())
                .await
                .is_err(),
            "old mutation replayed after resume"
        );
        socket
            .send(Message::Close(Some(CloseFrame {
                code: CloseCode::Library(4001),
                reason: "second stop".into(),
            })))
            .await
            .unwrap();
        timeout(DEADLINE, async {
            while !matches!(events.recv().await.unwrap(), Event::PowerPaused) {}
        })
        .await
        .unwrap();
        assert!(
            timeout(Duration::from_millis(350), listener.accept())
                .await
                .is_err(),
            "a previous resume escaped into the next stop"
        );
        drop(client);
        drop(events);
    }
}

#[tokio::test]
async fn controller_pauses_all_host_reads_until_user_refresh() {
    use tokio_tungstenite::tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};
    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    fleet.result(json!([])).await;
    view(&controller, |v| v.shell.connected).await;
    while hub.frames.try_recv().is_ok() {}
    fleet
        .send
        .send(Message::Close(Some(CloseFrame {
            code: CloseCode::Library(4001),
            reason: "pause".into(),
        })))
        .await
        .unwrap();
    let paused = view(&controller, |v| v.shell.power_paused).await;
    assert!(!paused.shell.connected);
    assert!(paused.shell.can_resume_power_pause);
    assert!(!paused.shell.notice.contains("Reconnecting"));
    controller
        .command(Command::Request(ContextRequest::Sessions(
            wks_native::requests::SessionsRequest::Recent,
        )))
        .unwrap();
    view(&controller, |v| {
        v.sessions
            .recent
            .status()
            .is_some_and(|s| s.error.is_some())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(
        live_frame(&mut hub).is_none(),
        "maintenance or read request woke paused host"
    );
    controller.command(Command::Refresh).unwrap();
    let resumed = hub.frame("call", Some("sessions.snapshots")).await;
    resumed.result(json!([])).await;
    view(&controller, |v| v.shell.connected && !v.shell.power_paused).await;
    while hub.frames.try_recv().is_ok() {}
    resumed
        .send
        .send(Message::Close(Some(CloseFrame {
            code: CloseCode::Library(4001),
            reason: "new stop episode".into(),
        })))
        .await
        .unwrap();
    let later = view(&controller, |v| {
        v.shell.power_paused
            && v.shell.power_pause_generation != paused.shell.power_pause_generation
    })
    .await;
    assert!(later.shell.power_pause_generation > paused.shell.power_pause_generation);
    controller
        .command(Command::ResumePowerPause(
            paused.shell.power_pause_generation,
        ))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert!(
        live_frame(&mut hub).is_none(),
        "a queued old GUI gesture woke a later stop episode"
    );
}

#[tokio::test]
async fn chat_file_links_read_on_the_session_hub_with_visible_errors() {
    use base64::Engine;
    use wks_native::{
        conversation::links::{FileKind, Link, classify},
        requests::ContextRequest,
        requests::WorkspaceRequest,
    };
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([session("a")]))
        .await;
    hub.frame("call", Some("sessions.conversation"))
        .await
        .result(snapshot(1, "See [main](src/main.rs:2)"))
        .await;
    view(&controller, |v| v.conversation.transcript.seq == Some(1)).await;
    let open = |raw: &str| {
        let Link::File(target) = classify("/test", raw) else {
            panic!("{raw} is a file link");
        };
        controller
            .command(Command::Request(ContextRequest::Workspace(
                WorkspaceRequest::FilePreview {
                    session: "a".into(),
                    target,
                },
            )))
            .unwrap();
    };
    let done = |number: u64| {
        move |v: &View| {
            v.workspace
                .file_preview
                .status()
                .is_some_and(|r| !r.loading && r.number > number)
        }
    };

    // Source text: read by the hub (the session's machine), never locally.
    open("src/main.rs:2");
    let read = hub.frame("call", Some("fs.read")).await;
    assert_eq!(read.value["params"], json!({"path":"/test/src/main.rs"}));
    read.result(
        json!({"path":"/test/src/main.rs","contents":"fn main() {\n    start();\n}\n","size":28}),
    )
    .await;
    let v = view(&controller, done(0)).await;
    let state = &v.workspace.file_preview;
    assert!(state.error.is_none());
    assert_eq!(
        state.ready().unwrap().contents.as_deref(),
        Some("fn main() {\n    start();\n}\n")
    );
    let Some(WorkspaceRequest::FilePreview { target, .. }) = &state.request else {
        unreachable!()
    };
    assert_eq!(
        (target.line, target.kind.clone()),
        (Some(2), FileKind::Text)
    );
    let last = state.number;

    // Missing files and hub limits come back as readable, visible errors.
    open("docs/gone.md");
    let read = hub.frame("call", Some("fs.read")).await;
    read.send
        .send(Message::Text(
            json!({"op":"error","id":read.value["id"],"error":"No such file or directory (os error 2)"})
                .to_string(),
        ))
        .await
        .unwrap();
    let v = view(&controller, done(last)).await;
    assert_eq!(
        v.workspace.file_preview.error.as_deref(),
        Some("No file at this path on the session's machine.")
    );
    let last = v.workspace.file_preview.number;

    open("big.log");
    hub.frame("call", Some("fs.read"))
        .await
        .result(json!({"contents":"x\n".repeat(60_000),"size":120_000}))
        .await;
    let v = view(&controller, done(last)).await;
    assert!(
        v.workspace
            .file_preview
            .error
            .as_deref()
            .unwrap()
            .contains("lines")
    );
    let last = v.workspace.file_preview.number;

    // Images use the bounded image read and arrive as a PNG for the viewer.
    open("out/shot.png");
    let read = hub.frame("call", Some("fs.readImage")).await;
    assert_eq!(read.value["params"], json!({"path":"/test/out/shot.png"}));
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(40, 20)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let data = base64::engine::general_purpose::STANDARD.encode(png.into_inner());
    read.result(
        json!({"dataUrl":format!("data:image/png;base64,{data}"),"width":40,"height":20,"size":80}),
    )
    .await;
    let v = view(&controller, done(last)).await;
    let state = &v.workspace.file_preview;
    assert!(state.error.is_none(), "{:?}", state.error);
    let picture = state.ready().unwrap().image.clone().unwrap();
    assert_eq!((picture.width, picture.height), (40, 20));
    assert!(!picture.png.is_empty());
}

/// The hub's `config.save` contract as far as projects need it: a deep merge,
/// except that `projects` is replaced wholesale (hub-rs `merge_patch`).
fn save_config(state: &mut Value, patch: &Value) {
    fn merge(into: &mut Value, patch: &Value) {
        match (into.as_object_mut(), patch.as_object()) {
            (Some(into), Some(patch)) => {
                for (key, value) in patch {
                    merge(into.entry(key.clone()).or_insert(Value::Null), value);
                }
            }
            _ => *into = patch.clone(),
        }
    }
    for (key, value) in patch.as_object().unwrap() {
        if key == "projects" {
            state[key] = value.clone();
        } else {
            merge(&mut state[key], value);
        }
    }
}

/// A pin (window A), a launch's recency touch (window A) and a legacy-only
/// removal (a second controller on the same hub) all accepted before the
/// hub answers anything. Without one serialized read→save→readback round,
/// every `config.get` reads the same map and each wholesale save erases the
/// others while all three report success.
#[tokio::test]
async fn overlapping_project_writes_queue_and_every_change_survives() {
    use wks_native::{
        requests::ContextRequest, requests::WorkspaceRequest, workspace::projects::Patch,
    };
    let mut hub = Hub::shared().await;
    let a = Controller::start(hub.config.clone());
    let b = Controller::start(hub.config.clone());
    for _ in 0..2 {
        hub.frame("call", Some("sessions.snapshots"))
            .await
            .result(json!([]))
            .await;
    }
    view(&a, |v| v.shell.connected).await;
    view(&b, |v| v.shell.connected).await;

    let mut state = json!({
        "projects": {"/keep": {"label": "Retain", "color": "#336699"}},
        "directories": {"favourites": ["/legacy"], "recent": ["/legacy", "/old"]},
        "plugins": {"other": "untouched"}
    });
    a.command(Command::Request(ContextRequest::Workspace(
        WorkspaceRequest::SaveProject {
            path: "/pin".into(),
            change: Patch::Pin(true),
        },
    )))
    .unwrap();
    let first = hub.frame("call", Some("config.get")).await;
    a.command(Command::Request(ContextRequest::Workspace(
        WorkspaceRequest::TouchProject {
            path: "/launch".into(),
            at: 100,
        },
    )))
    .unwrap();
    b.command(Command::Request(ContextRequest::Workspace(
        WorkspaceRequest::SaveProject {
            path: "/legacy".into(),
            change: Patch::Remove,
        },
    )))
    .unwrap();
    // Give the unserialized ordering every chance to send its reads first.
    tokio::time::sleep(Duration::from_millis(200)).await;
    first.result(state.clone()).await;

    let mut log = vec!["get"];
    let mut saves = 0;
    while saves < 3 {
        let frame = timeout(DEADLINE, async {
            loop {
                let frame = hub.frame("call", None).await;
                let method = frame.value["method"].as_str().unwrap_or_default();
                if method.starts_with("config.") {
                    return frame;
                }
            }
        })
        .await
        .expect("project write round");
        match frame.value["method"].as_str().unwrap() {
            "config.get" => {
                log.push("get");
                frame.result(state.clone()).await;
            }
            "config.save" => {
                log.push("save");
                saves += 1;
                save_config(&mut state, &frame.value["params"]);
                frame.result(state.clone()).await;
            }
            other => panic!("unexpected {other}"),
        }
    }
    let done = |keys: &'static [&'static str]| {
        move |v: &View| keys.iter().all(|k| v.status(k).is_some_and(|s| !s.loading))
    };
    let a_view = view(&a, done(&["project-save", "project-touch"])).await;
    let b_view = view(&b, done(&["project-save"])).await;
    for (view, key) in [
        (&a_view, "project-save"),
        (&a_view, "project-touch"),
        (&b_view, "project-save"),
    ] {
        let receipt = view.status(key).unwrap();
        assert!(receipt.error.is_none(), "{key}: {:?}", receipt.error);
    }
    assert!(matches!(
        a_view.workspace.project_touch.request,
        Some(WorkspaceRequest::TouchProject { .. })
    ));
    assert_eq!(state["projects"]["/pin"]["favourite"], true);
    assert_eq!(state["projects"]["/launch"]["lastOpened"], 100);
    assert_eq!(state["projects"]["/keep"]["label"], "Retain");
    assert_eq!(state["directories"]["favourites"], json!([]));
    assert_eq!(state["directories"]["recent"], json!(["/old"]));
    assert_eq!(state["plugins"]["other"], "untouched");
    assert_eq!(
        log,
        ["get", "save", "get", "save", "get", "save"],
        "each round reads only after the previous save answered"
    );
}

/// A save the hub skipped answers with the unchanged config. For a project
/// known only from the legacy arrays that config still lists it, so the
/// removal is reported as refused, not as "Removed".
#[tokio::test]
async fn skipped_legacy_only_removal_is_reported_as_refused() {
    use wks_native::{
        requests::ContextRequest, requests::WorkspaceRequest, workspace::projects::Patch,
    };
    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([]))
        .await;
    view(&controller, |v| v.shell.connected).await;
    let unchanged =
        json!({"projects": {}, "directories": {"favourites": ["/legacy"], "recent": ["/legacy"]}});
    controller
        .command(Command::Request(ContextRequest::Workspace(
            WorkspaceRequest::SaveProject {
                path: "/legacy".into(),
                change: Patch::Remove,
            },
        )))
        .unwrap();
    hub.frame("call", Some("config.get"))
        .await
        .result(unchanged.clone())
        .await;
    let save = hub.frame("call", Some("config.save")).await;
    assert_eq!(save.value["params"]["directories"]["favourites"], json!([]));
    save.result(unchanged).await;
    let done = view(&controller, |v| {
        v.status("project-save").is_some_and(|s| !s.loading)
    })
    .await;
    let error = done
        .workspace
        .project_save
        .error
        .clone()
        .unwrap_or_default();
    assert!(error.contains("did not save"), "{error}");
}

/// The newer-number refresh must not read pre-save data while a write is
/// pending. Exercise each visible mutation, including imported-key removal.
#[tokio::test]
async fn registry_refresh_waits_for_pin_unpin_and_remove_transactions() {
    use wks_native::{
        requests::ContextRequest, requests::WorkspaceRequest, workspace::projects::Patch,
    };
    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([]))
        .await;
    view(&controller, |v| v.shell.connected).await;
    let mut state =
        json!({"projects":{"/web/":{"lastOpened":10},"/keep":{"label":"Keep","workflowId":"wf"}}});
    let mut revision = 0;
    for change in [Patch::Pin(true), Patch::Pin(false), Patch::Remove] {
        controller
            .command(Command::Request(ContextRequest::Workspace(
                WorkspaceRequest::SaveProject {
                    path: "/web".into(),
                    change: change.clone(),
                },
            )))
            .unwrap();
        hub.frame("call", Some("config.get"))
            .await
            .result(state.clone())
            .await;
        let save = hub.frame("call", Some("config.save")).await;
        controller
            .command(Command::Request(ContextRequest::Workspace(
                WorkspaceRequest::Projects,
            )))
            .unwrap();
        view(&controller, |v| {
            v.status("projects").is_some_and(|s| s.loading)
        })
        .await;
        // Old code sends this read immediately, returning the pre-save map.
        assert!(
            timeout(
                Duration::from_millis(150),
                hub.frame("call", Some("config.get"))
            )
            .await
            .is_err(),
            "a newer request read stale config during an acknowledged write transaction"
        );
        save_config(&mut state, &save.value["params"]);
        save.result(state.clone()).await;
        hub.frame("call", Some("config.get"))
            .await
            .result(state.clone())
            .await;
        let done = view(&controller, |v| {
            ["projects", "project-save"]
                .iter()
                .all(|k| v.status(k).is_some_and(|s| !s.loading))
        })
        .await;
        let written = &done.workspace.project_save;
        let refreshed = &done.workspace.projects;
        assert!(written.error.is_none() && refreshed.error.is_none());
        assert!(refreshed.number > written.number);
        let write_revision = written.ready().unwrap().revision;
        let read_revision = refreshed.ready().unwrap().revision;
        assert!(revision < write_revision && write_revision < read_revision);
        revision = read_revision;
        assert_eq!(
            done.workspace.registry().unwrap().projects,
            wks_native::wire::dto::workspace::registry(&json!({"projects": state["projects"]}))
                .projects
        );
        assert_eq!(state["projects"]["/keep"]["workflowId"], "wf");
        wks_native::workspace::projects::verify(&state, "/web", &change).unwrap();
    }
}

#[tokio::test]
async fn rapid_touches_keep_every_receipt_and_maximum_recency_across_writes() {
    use wks_native::{
        requests::ContextRequest, requests::WorkspaceRequest, workspace::projects::Patch,
    };
    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([]))
        .await;
    view(&controller, |v| v.shell.connected).await;
    let mut state =
        json!({"projects":{"/a/":{"label":"A","lastOpened":50},"/gone/":{"lastOpened":1}}});
    controller
        .command(Command::Request(ContextRequest::Workspace(
            WorkspaceRequest::TouchProject {
                path: "/a".into(),
                at: 200,
            },
        )))
        .unwrap();
    let first = hub.frame("call", Some("config.get")).await;
    for (path, at) in [("/b", 300), ("/a", 100), ("/b", 400), ("/refused", 500)] {
        controller
            .command(Command::Request(ContextRequest::Workspace(
                WorkspaceRequest::TouchProject {
                    path: path.into(),
                    at,
                },
            )))
            .unwrap();
    }
    controller
        .command(Command::Request(ContextRequest::Workspace(
            WorkspaceRequest::SaveProject {
                path: "/b".into(),
                change: Patch::Pin(true),
            },
        )))
        .unwrap();
    controller
        .command(Command::Request(ContextRequest::Workspace(
            WorkspaceRequest::Projects,
        )))
        .unwrap();
    // Wait until the later request has been accepted, before the first reply.
    view(&controller, |v| {
        v.status("projects").is_some_and(|s| s.loading)
    })
    .await;
    first.result(state.clone()).await;
    let mut saves = 0;
    let mut reads = 1;
    while saves < 6 || reads < 7 {
        let frame = hub.frame("call", None).await;
        match frame.value["method"].as_str().unwrap_or_default() {
            "config.get" => {
                reads += 1;
                frame.result(state.clone()).await;
            }
            "config.save" => {
                saves += 1;
                // One refusal must stay attached to /refused, not the next touch.
                if frame.value["params"]["projects"].get("/refused").is_none() {
                    save_config(&mut state, &frame.value["params"]);
                }
                frame.result(state.clone()).await;
            }
            _ => {}
        }
    }
    let done = view(&controller, |v| {
        v.workspace.touch_receipts.len() == 5 && v.status("projects").is_some_and(|s| !s.loading)
    })
    .await;
    let receipts: Vec<_> = done
        .workspace
        .touch_receipts
        .iter()
        .map(|r| (r.path.as_str(), r.at, r.error.is_some()))
        .collect();
    assert_eq!(
        receipts,
        [
            ("/a", 200, false),
            ("/b", 300, false),
            ("/a", 100, false),
            ("/b", 400, false),
            ("/refused", 500, true)
        ]
    );
    assert!(
        done.workspace
            .touch_receipts
            .iter()
            .map(|r| r.number)
            .collect::<Vec<_>>()
            .windows(2)
            .all(|w| w[0] < w[1])
    );
    assert_eq!(state["projects"]["/a/"]["lastOpened"], 200);
    assert_eq!(state["projects"]["/a/"]["label"], "A");
    assert_eq!(state["projects"]["/b"]["lastOpened"], 400);
    assert_eq!(state["projects"]["/b"]["favourite"], true);
    assert_eq!(
        done.workspace.registry().unwrap().projects,
        wks_native::wire::dto::workspace::registry(&json!({"projects": state["projects"]}))
            .projects
    );
    // Removal queued after a touch must remove its alias, without resurrecting
    // it from an older read. Neither operation starts or retries an agent.
    controller
        .command(Command::Request(ContextRequest::Workspace(
            WorkspaceRequest::TouchProject {
                path: "/gone".into(),
                at: 600,
            },
        )))
        .unwrap();
    let first = hub.frame("call", Some("config.get")).await;
    controller
        .command(Command::Request(ContextRequest::Workspace(
            WorkspaceRequest::SaveProject {
                path: "/gone".into(),
                change: Patch::Remove,
            },
        )))
        .unwrap();
    first.result(state.clone()).await;
    for i in 0..2 {
        if i == 1 {
            hub.frame("call", Some("config.get"))
                .await
                .result(state.clone())
                .await;
        }
        let save = hub.frame("call", Some("config.save")).await;
        save_config(&mut state, &save.value["params"]);
        save.result(state.clone()).await;
    }
    let done = view(&controller, |v| {
        v.workspace.touch_receipts.len() == 6
            && v.workspace.project_save.status().is_some_and(|s| {
                !s.loading
                    && matches!(
                        s.request,
                        WorkspaceRequest::SaveProject {
                            change: Patch::Remove,
                            ..
                        }
                    )
            })
    })
    .await;
    assert!(done.workspace.project_save.error.is_none());
    assert!(state["projects"].get("/gone/").is_none());
    assert_eq!(
        done.workspace.registry().unwrap().projects,
        wks_native::wire::dto::workspace::registry(&json!({"projects": state["projects"]}))
            .projects
    );
}

#[tokio::test]
async fn guarded_save_on_an_old_hub_never_falls_back_to_an_unconditional_write() {
    use wks_native::{requests::WorkspaceRequest, wire::backend::Backend};
    let mut hub = Hub::new().await;
    let (backend, events) = Backend::connect(hub.config.clone());
    connected(&events).await;
    let save = tokio::spawn(async move {
        WorkspaceRequest::SaveFile {
            session: "remote-session".into(),
            path: "/remote/project/source.rs".into(),
            contents: "mine".into(),
            base: "base".into(),
            force: false,
        }
        .run(&backend)
        .await
    });
    let frame = hub.frame("call", None).await;
    assert_eq!(frame.value["method"], "fs.compareWrite");
    assert_eq!(frame.value["params"]["path"], "/remote/project/source.rs");
    assert_eq!(frame.value["params"]["expected"], "base");
    frame
        .result(json!({"ok":false,"error":"unknown method fs.compareWrite"}))
        .await;
    assert!(timeout(DEADLINE, save).await.unwrap().unwrap().is_err());
    assert!(hub.frames.try_recv().is_err(), "no plain fs.write fallback");
}

/// A loopback hub is this machine only when it reads back the secret file
/// this process just wrote. A forwarded port to a same-layout box (its
/// config file exists here too) answers with something else, or an error.
#[tokio::test]
async fn a_loopback_hub_is_local_only_when_it_reads_back_this_machines_secret() {
    use wks_native::wire::backend::Backend;
    let mut hub = Hub::new().await;
    let (backend, events) = Backend::connect(hub.config.clone());
    connected(&events).await;
    for (honest, error) in [(true, false), (false, false), (false, true)] {
        let asking = backend.clone();
        let local = tokio::spawn(async move { asking.on_this_machine().await });
        let frame = hub.frame("call", None).await;
        assert_eq!(frame.value["method"], "fs.read", "never config.getPath");
        let path = std::path::PathBuf::from(frame.value["params"]["path"].as_str().unwrap());
        let secret = std::fs::read_to_string(&path).unwrap();
        assert!(secret.len() >= 32, "an unguessable secret");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "only this user can read it");
        }
        let reply = match (honest, error) {
            (true, _) => json!({"path":path,"contents":secret}),
            (false, false) => json!({"path":path,"contents":"a same-layout machine's file"}),
            (false, true) => json!({"ok":false,"error":"ENOENT"}),
        };
        frame.result(reply).await;
        assert_eq!(timeout(DEADLINE, local).await.unwrap().unwrap(), honest);
        assert!(!path.exists(), "the secret is removed after asking");
    }
}

/// Serve the fake hub until `done` says the expected calls arrived, answering
/// each call with `answer`. Returns every frame seen, for "never sent" checks.
async fn serve_until(
    hub: &mut Hub,
    mut answer: impl FnMut(&Value) -> Option<Value>,
    mut done: impl FnMut(&[Value]) -> bool,
) -> (Vec<Value>, mpsc::Sender<Message>) {
    let mut seen = Vec::new();
    let mut sender = None;
    timeout(DEADLINE, async {
        loop {
            let frame = hub.frames.recv().await.unwrap();
            if frame.send.is_closed() {
                continue;
            }
            sender = Some(frame.send.clone());
            if frame.value["op"] == "call"
                && let Some(result) = answer(&frame.value)
            {
                frame.result(result).await;
            }
            seen.push(frame.value);
            if done(&seen) {
                return;
            }
        }
    })
    .await
    .expect("expected hub frames");
    (seen, sender.unwrap())
}

fn called(seen: &[Value], method: &str) -> bool {
    seen.iter()
        .any(|f| f["op"] == "call" && f["method"] == method)
}

#[tokio::test]
async fn shared_archive_is_read_on_connect_followed_live_and_changed_only_by_its_own_call() {
    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    let fleet = || Some(json!([session("a"), session("b")]));
    let (mut seen, sender) = serve_until(
        &mut hub,
        |f| match f["method"].as_str().unwrap_or("") {
            "sessions.snapshots" => fleet(),
            "sessionArchive.get" => Some(json!({"version":3,"archived":{"a":1}})),
            _ => Some(json!({})),
        },
        |seen| {
            called(seen, "sessionArchive.get")
                && seen.iter().any(|f| {
                    f["op"] == "subscribe"
                        && f["topics"]
                            .as_array()
                            .is_some_and(|t| t.iter().any(|t| t == "sessionArchive.changed"))
                })
        },
    )
    .await;
    let read = view(&controller, |v| v.sessions.archive().is_some()).await;
    assert_eq!(read.sessions.archive().unwrap().version, 3);

    // Another client (the web) archives b: the change arrives as an event.
    sender
        .send(event(
            "sessionArchive.changed",
            json!({"version":4,"archived":{"a":1,"b":2}}),
        ))
        .await
        .unwrap();
    view(&controller, |v| {
        v.sessions.archive().is_some_and(|d| d.version == 4)
    })
    .await;
    // A late, older document never undoes a newer one.
    sender
        .send(event(
            "sessionArchive.changed",
            json!({"version":2,"archived":{}}),
        ))
        .await
        .unwrap();
    sender
        .send(event("sessions.snapshot", session("c")))
        .await
        .unwrap();
    let after = view(&controller, |v| {
        v.sessions.roster.iter().any(|s| s.id == "c")
    })
    .await;
    assert_eq!(after.sessions.archive().unwrap().version, 4);

    // Restoring b is exactly one sessionArchive.set — and nothing else.
    controller
        .command(Command::Request(ContextRequest::Sessions(
            wks_native::requests::SessionsRequest::SetArchive {
                session: "b".into(),
                archived: false,
            },
        )))
        .unwrap();
    let (more, _) = serve_until(
        &mut hub,
        |f| match f["method"].as_str().unwrap_or("") {
            "sessionArchive.set" => {
                assert_eq!(f["params"], json!({"sessionId":"b","archived":false}));
                Some(json!({"version":5,"archived":{"a":1}}))
            }
            _ => Some(json!({})),
        },
        |seen| called(seen, "sessionArchive.set"),
    )
    .await;
    seen.extend(more);
    let restored = view(&controller, |v| {
        v.sessions.archive().is_some_and(|d| d.version == 5)
            && !v.sessions.archive_receipts.is_empty()
    })
    .await;
    let receipt = restored.sessions.archive_receipts.back().unwrap();
    assert_eq!((receipt.session.as_str(), receipt.archived), ("b", false));
    assert!(receipt.error.is_none());

    // A reply that does not hold the change is a failure, never a success.
    controller
        .command(Command::Request(ContextRequest::Sessions(
            wks_native::requests::SessionsRequest::SetArchive {
                session: "c".into(),
                archived: true,
            },
        )))
        .unwrap();
    let (more, _) = serve_until(
        &mut hub,
        |f| match f["method"].as_str().unwrap_or("") {
            "sessionArchive.set" => Some(json!({"version":6,"archived":{"a":1}})),
            _ => Some(json!({})),
        },
        |seen| called(seen, "sessionArchive.set"),
    )
    .await;
    seen.extend(more);
    let refused = view(&controller, |v| v.sessions.archive_receipts.len() == 2).await;
    assert!(
        refused.sessions.archive_receipts[1]
            .error
            .as_deref()
            .is_some_and(|e| e.contains("did not save"))
    );

    for method in [
        "sessions.signal",
        "sessions.gate",
        "sessions.close",
        "layoutPresets.delete",
    ] {
        assert!(!called(&seen, method), "archive sent {method}");
    }
}

#[tokio::test]
async fn archive_reconnect_accepts_a_reset_version_without_replaying_old_visibility() {
    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    let (_, sender) = serve_until(
        &mut hub,
        |f| match f["method"].as_str().unwrap_or("") {
            "sessions.snapshots" => Some(json!([session("a")])),
            "sessionArchive.get" => Some(json!({"version":90,"archived":{"a":1}})),
            _ => Some(json!({})),
        },
        |seen| called(seen, "sessionArchive.get"),
    )
    .await;
    view(&controller, |v| {
        v.sessions.archive().is_some_and(|d| d.version == 90)
    })
    .await;
    sender.send(Message::Close(None)).await.unwrap();
    view(&controller, |v| !v.shell.connected).await;
    serve_until(
        &mut hub,
        |f| match f["method"].as_str().unwrap_or("") {
            "sessions.snapshots" => Some(json!([session("a")])),
            "sessionArchive.get" => Some(json!({"version":0,"archived":{}})),
            _ => Some(json!({})),
        },
        |seen| called(seen, "sessionArchive.get"),
    )
    .await;
    let next = view(&controller, |v| {
        v.shell.connected && v.sessions.archive().is_some_and(|d| d.version == 0)
    })
    .await;
    assert_eq!(
        next.sessions.archive().unwrap().archived,
        Default::default()
    );
}

/// "Continue with…": a live Claude source in a worktree folder.
fn handoff_source(extra: Value) -> Value {
    let mut row = json!({"sessionId":"src","mode":"input","transport":"stream",
        "cwd":"/work/repo-wt","provider":"claude","settings":{"permissionMode":"default"}});
    for (key, value) in extra.as_object().unwrap() {
        row[key] = value.clone();
    }
    row
}

fn handoff_request(
    brief: wks_native::launch::handoff::Brief,
) -> wks_native::launch::handoff::Request {
    wks_native::launch::handoff::Request {
        source: "src".into(),
        brief,
        successor: wks_native::controller::NewSession {
            provider: "codex".into(),
            cwd: "/work/repo-wt".into(),
            ..Default::default()
        },
        switch: false,
    }
}

async fn handoff_hub(row: Value) -> (Hub, Controller) {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "src");
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([row]))
        .await;
    view(&controller, |v| {
        v.shell.connected && v.sessions.roster.iter().any(|s| s.id == "src")
    })
    .await;
    (hub, controller)
}

/// No second successor, nothing sent on the user's behalf, source untouched.
fn assert_no_side_effects(hub: &mut Hub) {
    while let Ok(frame) = hub.frames.try_recv() {
        let method = frame.value["method"].as_str().unwrap_or("");
        assert!(
            !matches!(
                method,
                "launch.spawn"
                    | "sessions.sendMessage"
                    | "sessions.signal"
                    | "launch.handoffBrief"
                    | "launch.handoffAgentBrief"
                    | "launch.handoffSummaryBrief"
                    | "sessions.resume"
            ),
            "unexpected {method}"
        );
    }
}

#[tokio::test]
async fn handoff_writes_the_brief_then_stages_one_successor_in_the_same_folder() {
    use wks_native::launch::handoff::{Brief, Stage};
    let (mut hub, controller) = handoff_hub(handoff_source(json!({}))).await;
    controller
        .command(Command::Handoff(handoff_request(Brief::Agent)))
        .unwrap();
    let brief = hub.frame("call", Some("launch.handoffAgentBrief")).await;
    assert_eq!(brief.value["params"], json!({"sessionId":"src"}));
    let writing = view(&controller, |v| v.launch.handoff.is_some()).await;
    assert_eq!(
        writing.launch.handoff.as_ref().unwrap().stage,
        Stage::Brief(Brief::Agent)
    );
    // A repeated click (or another window) while the brief is written is
    // refused with a receipt; the running handoff keeps its progress.
    controller
        .command(Command::Handoff(handoff_request(Brief::Agent)))
        .unwrap();
    let refused = view(&controller, |v| v.launch.handoff_receipt.is_some()).await;
    let receipt = refused.launch.handoff_receipt.as_ref().unwrap();
    assert!(
        receipt
            .error
            .as_ref()
            .unwrap()
            .contains("already in progress")
    );
    assert!(receipt.successor.is_none() && refused.launch.handoff.is_some());

    let path = "/home/u/.workspacer/handoffs/20261005-120000-abcd1234-agent.md";
    brief
        .result(json!({"ok":true,"path":path,"fallback":true,
            "error":"Source agent did not write the brief before the deadline"}))
        .await;
    let spawn = hub.frame("call", Some("launch.spawn")).await;
    assert_eq!(
        spawn.value["params"],
        json!({"provider":"codex","cwd":"/work/repo-wt","transport":"stream",
            "skipPermissions":false,"permissionMode":"ask","autoTitle":true})
    );
    let starting = view(&controller, |v| v.launch.creating).await;
    assert_eq!(
        starting.launch.handoff.as_ref().unwrap().stage,
        Stage::Starting
    );
    spawn.result(json!({"sessionId":"succ"})).await;
    let done = view(&controller, |v| {
        v.launch
            .handoff_receipt
            .as_ref()
            .is_some_and(|r| r.successor.is_some())
    })
    .await;
    assert!(done.launch.handoff.is_none() && !done.launch.creating);
    assert_eq!(done.selected_id(), Some("succ"));
    let launched = done.launch.spawn_receipt.as_ref().unwrap();
    assert_eq!(
        launched.session.as_ref().map(|id| id.as_str()),
        Some("succ")
    );
    assert_eq!(
        launched.unsent_message.as_deref(),
        Some(wks_native::launch::handoff::successor_prompt(path).as_str())
    );
    let receipt = done.launch.handoff_receipt.as_ref().unwrap();
    assert_eq!(receipt.source, "src");
    assert!(receipt.brief.as_ref().unwrap().fallback.is_some());
    assert!(
        done.shell.notice.contains("mechanical summary"),
        "{}",
        done.shell.notice
    );
    // The source stays listed; the successor is a new session beside it.
    assert!(done.sessions.roster.iter().any(|s| s.id == "src"));
    assert!(
        done.sessions
            .roster
            .iter()
            .any(|s| s.id == "succ" && s.provider == "codex")
    );
    assert_no_side_effects(&mut hub);
}

/// A provider switch from the model menu: the hub's digest, then one
/// successor that continues the source and gets the takeover message with
/// its launch, then the source's agent ends. Nothing is left in a composer.
#[tokio::test]
async fn provider_switch_continues_the_source_sends_the_takeover_and_ends_it() {
    let (mut hub, controller) = handoff_hub(handoff_source(json!({"label":"Fix login"}))).await;
    let source = view(&controller, |v| {
        v.sessions.roster.iter().any(|s| s.id == "src")
    })
    .await;
    let source = source
        .sessions
        .roster
        .iter()
        .find(|s| s.id == "src")
        .unwrap()
        .clone();
    let request = wks_native::launch::handoff::switch(
        &source,
        wks_native::controller::NewSession {
            provider: "codex".into(),
            model: "gpt-6-astra".into(),
            ..Default::default()
        },
    );
    controller.command(Command::Handoff(request)).unwrap();
    let brief = hub.frame("call", Some("launch.handoffBrief")).await;
    assert_eq!(brief.value["params"], json!({"sessionId":"src"}));
    let path = "/home/u/.workspacer/handoffs/20261005-120000-abcd1234.md";
    brief.result(json!({"ok":true,"path":path})).await;
    let spawn = hub.frame("call", Some("launch.spawn")).await;
    let params = &spawn.value["params"];
    assert_eq!(params["provider"], "codex");
    assert_eq!(params["cwd"], "/work/repo-wt");
    assert_eq!(params["model"], "gpt-6-astra");
    assert_eq!(params["label"], "Fix login");
    assert_eq!(params["continuesFrom"], "src");
    assert_eq!(
        params["message"],
        wks_native::launch::handoff::successor_prompt(path)
    );
    spawn
        .result(json!({"sessionId":"succ","messageQueued":true,
            "carryOverError":"disk full"}))
        .await;
    let signal = hub.frame("call", Some("sessions.signal")).await;
    assert_eq!(
        signal.value["params"],
        json!({"sessionId":"src","signal":"SIGTERM"})
    );
    signal.result(json!({"ok":true})).await;
    let done = view(&controller, |v| {
        v.launch
            .handoff_receipt
            .as_ref()
            .is_some_and(|r| r.successor.is_some())
    })
    .await;
    assert_eq!(done.selected_id(), Some("succ"));
    assert!(done.launch.handoff_receipt.as_ref().unwrap().switched);
    assert!(
        done.launch
            .spawn_receipt
            .as_ref()
            .unwrap()
            .unsent_message
            .is_none(),
        "the takeover went with the launch"
    );
    assert!(
        done.shell.notice.starts_with("Switched to Codex")
            && done.shell.notice.contains("disk full"),
        "{}",
        done.shell.notice
    );
}

/// A switch while the source is mid-reply: its agent ends, and is seen to be
/// gone, before the successor starts; the brief is written again after it. A
/// launch that then fails says the original was stopped.
#[tokio::test]
async fn a_switch_mid_reply_ends_the_source_before_the_successor_starts() {
    let (mut hub, controller) = handoff_hub(handoff_source(json!({"mode":"responding"}))).await;
    let source = view(&controller, |v| !v.sessions.roster.is_empty()).await;
    let source = source.sessions.roster[0].clone();
    let request = wks_native::launch::handoff::switch(
        &source,
        wks_native::controller::NewSession {
            provider: "codex".into(),
            ..Default::default()
        },
    );
    controller.command(Command::Handoff(request)).unwrap();
    let written = |name: &str| json!({"ok":true,"path":format!("/home/u/{name}.md")});
    hub.frame("call", Some("launch.handoffBrief"))
        .await
        .result(written("before"))
        .await;
    let signal = hub.frame("call", Some("sessions.signal")).await;
    assert_eq!(
        signal.value["params"],
        json!({"sessionId":"src","signal":"SIGTERM"})
    );
    signal.result(json!({"ok":true})).await;
    // Told to stop is not stopped: nothing starts until the hub says so.
    hub.frame("call", Some("sessions.snapshot"))
        .await
        .result(json!({"sessionId":"src","mode":"responding"}))
        .await;
    let gone = hub.frame("call", Some("sessions.snapshot")).await;
    assert_no_side_effects(&mut hub);
    gone.result(json!({"sessionId":"src","mode":"stopped"}))
        .await;
    hub.frame("call", Some("launch.handoffBrief"))
        .await
        .result(written("after"))
        .await;
    let spawn = hub.frame("call", Some("launch.spawn")).await;
    assert_eq!(
        spawn.value["params"]["message"],
        wks_native::launch::handoff::successor_prompt("/home/u/after.md")
    );
    spawn
        .send
        .send(Message::Text(
            json!({"op":"error","id":spawn.value["id"],"error":"codex is not installed"})
                .to_string(),
        ))
        .await
        .unwrap();
    let failed = view(&controller, |v| v.launch.handoff_receipt.is_some()).await;
    assert!(
        failed
            .shell
            .notice
            .contains("The original agent was stopped first"),
        "{}",
        failed.shell.notice
    );
    assert_no_side_effects(&mut hub);
}

/// A source that will not stop keeps the conversation: no successor starts.
#[tokio::test]
async fn a_switch_mid_reply_starts_nothing_when_the_source_cannot_be_stopped() {
    let (mut hub, controller) = handoff_hub(handoff_source(json!({"mode":"responding"}))).await;
    let source = view(&controller, |v| !v.sessions.roster.is_empty()).await;
    let source = source.sessions.roster[0].clone();
    let request = wks_native::launch::handoff::switch(
        &source,
        wks_native::controller::NewSession {
            provider: "codex".into(),
            ..Default::default()
        },
    );
    controller.command(Command::Handoff(request)).unwrap();
    hub.frame("call", Some("launch.handoffBrief"))
        .await
        .result(json!({"ok":true,"path":"/home/u/b.md"}))
        .await;
    let signal = hub.frame("call", Some("sessions.signal")).await;
    signal
        .send
        .send(Message::Text(
            json!({"op":"error","id":signal.value["id"],"error":"refused"}).to_string(),
        ))
        .await
        .unwrap();
    let failed = view(&controller, |v| v.launch.handoff_receipt.is_some()).await;
    assert!(
        failed.shell.notice.contains("could not be stopped"),
        "{}",
        failed.shell.notice
    );
    assert!(failed.launch.handoff.is_none() && !failed.launch.creating);
    assert_no_side_effects(&mut hub);
}

#[tokio::test]
async fn summary_handoff_starts_a_fresh_same_provider_agent_without_resuming_the_source() {
    use wks_native::launch::handoff::{Brief, Stage};
    let (mut hub, controller) = handoff_hub(handoff_source(json!({"mode":"stopped"}))).await;
    let mut request = handoff_request(Brief::Summary);
    request.successor.provider = "claude".into();
    controller.command(Command::Handoff(request)).unwrap();
    let brief = hub.frame("call", Some("launch.handoffSummaryBrief")).await;
    assert_eq!(brief.value["params"], json!({"sessionId":"src"}));
    let writing = view(&controller, |v| v.launch.handoff.is_some()).await;
    assert_eq!(
        writing.launch.handoff.as_ref().unwrap().stage,
        Stage::Brief(Brief::Summary)
    );
    // The model failed: the hub's mechanical brief is used, and said so.
    let path = "/home/u/.workspacer/handoffs/20261007-120000-src.md";
    brief
        .result(json!({"ok":true,"path":path,"fallback":true,
            "error":"The summary model did not answer in time",
            "summary":{"provider":"claude","model":"haiku"}}))
        .await;
    let spawn = hub.frame("call", Some("launch.spawn")).await;
    assert_eq!(spawn.value["params"]["provider"], "claude");
    assert_eq!(spawn.value["params"]["cwd"], "/work/repo-wt");
    assert!(spawn.value["params"].get("resumeSessionId").is_none());
    assert!(spawn.value["params"].get("message").is_none());
    spawn.result(json!({"sessionId":"fresh"})).await;
    let done = view(&controller, |v| {
        v.launch
            .handoff_receipt
            .as_ref()
            .is_some_and(|r| r.successor.is_some())
    })
    .await;
    assert_eq!(done.selected_id(), Some("fresh"));
    assert_eq!(
        done.launch
            .spawn_receipt
            .as_ref()
            .unwrap()
            .unsent_message
            .as_deref(),
        Some(wks_native::launch::handoff::successor_prompt(path).as_str())
    );
    assert!(
        done.shell
            .notice
            .starts_with("Handoff ready with a fallback brief")
            && done
                .shell
                .notice
                .contains("The summary model did not write the brief"),
        "{}",
        done.shell.notice
    );
    // The paused source stays listed as it was.
    let source = done.sessions.roster.iter().find(|s| s.id == "src").unwrap();
    assert!(source.stopped());
    assert_no_side_effects(&mut hub);

    // A stopped agent cannot take the turn an agent-written brief needs.
    let mut agent = handoff_request(Brief::Agent);
    agent.successor.provider = "claude".into();
    controller.command(Command::Handoff(agent)).unwrap();
    let refused = view(&controller, |v| {
        v.launch
            .handoff_receipt
            .as_ref()
            .is_some_and(|r| r.successor.is_none())
    })
    .await;
    assert!(
        refused
            .launch
            .handoff_receipt
            .as_ref()
            .unwrap()
            .error
            .as_ref()
            .unwrap()
            .contains("ended session")
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_no_side_effects(&mut hub);
}

#[tokio::test]
async fn handoff_failure_of_brief_or_launch_is_reported_and_never_a_false_success() {
    use wks_native::launch::handoff::Brief;
    let (mut hub, controller) = handoff_hub(handoff_source(json!({}))).await;
    controller
        .command(Command::Handoff(handoff_request(Brief::Mechanical)))
        .unwrap();
    hub.frame("call", Some("launch.handoffBrief"))
        .await
        .result(json!({"ok":false,"error":"conversation not found"}))
        .await;
    let failed = view(&controller, |v| v.launch.handoff_receipt.is_some()).await;
    let receipt = failed.launch.handoff_receipt.as_ref().unwrap();
    assert!(
        failed.launch.handoff.is_none() && receipt.successor.is_none() && receipt.brief.is_none()
    );
    assert!(
        failed
            .shell
            .notice
            .starts_with("Could not prepare the handoff brief")
    );
    assert_no_side_effects(&mut hub);

    // The brief is written but the launch fails: the brief's path is named,
    // and the New Agent form's launch receipt is not used.
    controller
        .command(Command::Handoff(handoff_request(Brief::Mechanical)))
        .unwrap();
    hub.frame("call", Some("launch.handoffBrief"))
        .await
        .result(json!({"ok":true,"path":"/home/u/.workspacer/handoffs/b.md","markdown":"#"}))
        .await;
    let spawn = hub.frame("call", Some("launch.spawn")).await;
    spawn
        .send
        .send(Message::Text(
            json!({"op":"error","id":spawn.value["id"],"error":"codex is not installed"})
                .to_string(),
        ))
        .await
        .unwrap();
    let failed = view(&controller, |v| {
        v.launch
            .handoff_receipt
            .as_ref()
            .is_some_and(|r| r.brief.is_some())
    })
    .await;
    assert!(failed.launch.handoff.is_none() && !failed.launch.creating);
    assert!(failed.launch.spawn_receipt.is_none());
    assert!(
        failed
            .shell
            .notice
            .contains("/home/u/.workspacer/handoffs/b.md")
    );
    assert!(failed.shell.notice.contains("codex is not installed"));
    assert_eq!(failed.selected_id(), Some("src"));
    assert_no_side_effects(&mut hub);
}

#[tokio::test]
async fn manager_and_mismatched_handoffs_are_refused_before_the_hub() {
    use wks_native::launch::handoff::Brief;
    let (mut hub, controller) = handoff_hub(handoff_source(json!({"isWakeTarget":true}))).await;
    controller
        .command(Command::Handoff(handoff_request(Brief::Agent)))
        .unwrap();
    let refused = view(&controller, |v| v.launch.handoff_receipt.is_some()).await;
    let error = refused
        .launch
        .handoff_receipt
        .as_ref()
        .unwrap()
        .error
        .clone()
        .unwrap();
    assert!(error.contains("manager replacement"), "{error}");
    assert!(refused.launch.handoff.is_none());

    let (mut other, controller) = handoff_hub(handoff_source(json!({}))).await;
    let mut moved = handoff_request(Brief::Agent);
    moved.successor.cwd = "/work/repo".into();
    controller.command(Command::Handoff(moved)).unwrap();
    let refused = view(&controller, |v| v.launch.handoff_receipt.is_some()).await;
    assert!(
        refused
            .launch
            .handoff_receipt
            .as_ref()
            .unwrap()
            .error
            .as_ref()
            .unwrap()
            .contains("same folder")
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_no_side_effects(&mut hub);
    assert_no_side_effects(&mut other);
}

/// A new agent terminal starts the hub's configured default shell: the
/// shared `terminal.shell` is read fresh for each shell and travels in
/// `terminals.create`; unset means none is named (the hub's default), and an
/// unreadable setting fails the start instead of guessing a shell.
#[tokio::test]
async fn agent_terminals_start_the_hubs_configured_default_shell() {
    use wks_native::sessions::terminal::{Command as T, Status};
    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    fleet.result(json!([])).await;
    view(&controller, |v| v.shell.connected).await;
    let open = |agent: &str| {
        controller
            .command(Command::Terminal(T::Open {
                agent: agent.into(),
                cwd: "/work/repo".into(),
                cols: 90,
                rows: 20,
            }))
            .unwrap()
    };

    open("configured");
    hub.frame("call", Some("config.get"))
        .await
        .result(json!({"terminal":{"shell":"C:\\Program Files\\Git\\bin\\bash.exe","shells":[]}}))
        .await;
    let create = hub.frame("call", Some("terminals.create")).await;
    assert_eq!(
        create.value["params"],
        json!({"cwd":"/work/repo","cols":90,"rows":20,"shell":"C:\\Program Files\\Git\\bin\\bash.exe"})
    );

    open("default");
    hub.frame("call", Some("config.get"))
        .await
        .result(json!({"terminal":{"shell":""}}))
        .await;
    let create = hub.frame("call", Some("terminals.create")).await;
    assert_eq!(
        create.value["params"],
        json!({"cwd":"/work/repo","cols":90,"rows":20})
    );

    open("unreadable");
    let read = hub.frame("call", Some("config.get")).await;
    read.send
        .send(Message::Text(
            json!({"op":"error","id":read.value["id"],"error":"config busy"}).to_string(),
        ))
        .await
        .unwrap();
    let failed = view(&controller, |v| {
        v.sessions
            .terminals
            .get("unreadable")
            .is_some_and(|t| t.status == Status::Failed)
    })
    .await;
    assert!(
        failed.sessions.terminals["unreadable"]
            .error
            .as_deref()
            .is_some_and(|e| e.contains("config busy")),
        "{:?}",
        failed.sessions.terminals["unreadable"].error
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    while let Ok(frame) = hub.frames.try_recv() {
        assert_ne!(frame.value["method"], "terminals.create");
    }
}

/// A connected window with one attached terminal, and what opens it again.
async fn attached_terminal(hub: &mut Hub) -> (Controller, wks_native::sessions::terminal::Command) {
    use wks_native::sessions::terminal::Command as T;
    let controller = Controller::start(hub.config.clone());
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    fleet.result(json!([])).await;
    view(&controller, |v| v.shell.connected).await;
    let open = T::Open {
        agent: "a".into(),
        cwd: "/work/repo".into(),
        cols: 90,
        rows: 20,
    };
    controller.command(Command::Terminal(open.clone())).unwrap();
    let config = hub.frame("call", Some("config.get")).await;
    config.result(json!({})).await;
    let create = hub.frame("call", Some("terminals.create")).await;
    create.result(json!({"sessionId":"shell-1"})).await;
    let attach = hub.frame("call", Some("sessions.attachTerminal")).await;
    attach.result(json!({"ok":true})).await;
    view(&controller, |v| v.sessions.terminals.contains_key("a")).await;
    (controller, open)
}

/// The hub runs a connection's calls side by side. A terminal hidden and
/// shown again at once must not send its attach until the detach is answered:
/// served the other way round, the detach undoes it and the terminal stays
/// blank.
#[tokio::test]
async fn a_terminal_shown_again_attaches_only_after_its_detach_is_done() {
    use wks_native::sessions::terminal::Command as T;
    let mut hub = Hub::new().await;
    let (controller, open) = attached_terminal(&mut hub).await;
    controller
        .command(Command::Terminal(T::Hide { agent: "a".into() }))
        .unwrap();
    let detach = hub.frame("call", Some("sessions.detachTerminal")).await;
    controller.command(Command::Terminal(open)).unwrap();
    view(&controller, |v| {
        v.sessions.terminals["a"].status == wks_native::sessions::terminal::Status::Attaching
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    while let Ok(frame) = hub.frames.try_recv() {
        assert_ne!(frame.value["method"], "sessions.attachTerminal");
    }
    detach.result(json!({"ok":true})).await;
    let attach = hub.frame("call", Some("sessions.attachTerminal")).await;
    assert_eq!(attach.value["params"], json!({"sessionId":"shell-1"}));
}

/// The hub refusing a keepalive means it no longer streams the terminal: the
/// window attaches again rather than staying as it was.
#[tokio::test]
async fn a_terminal_the_hub_stopped_streaming_is_attached_again() {
    let mut hub = Hub::new().await;
    let (_controller, _) = attached_terminal(&mut hub).await;
    let keepalive = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let frame = hub.frames.recv().await.unwrap();
            if frame.value["method"] == "sessions.terminalKeepalive" {
                return frame;
            }
        }
    })
    .await
    .unwrap();
    keepalive.result(json!({"ok":false})).await;
    let attach = hub.frame("call", Some("sessions.attachTerminal")).await;
    assert_eq!(attach.value["params"], json!({"sessionId":"shell-1"}));
}

#[tokio::test]
async fn background_task_logs_and_stops_name_ids_never_paths() {
    use wks_native::requests::SessionsRequest;

    use wks_native::requests::ContextRequest;
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let mut row = session("a");
    row["background_tasks"] = json!(1);
    row["background_task_list"] = json!([{"id":"t1","taskType":"local_bash","status":"running",
        "description":"npm run dev","startedAt":1,"hasOutput":true,"pid":77}]);
    hub.frame("call", Some("sessions.snapshots"))
        .await
        .result(json!([row]))
        .await;
    hub.frame("call", Some("sessions.conversation"))
        .await
        .result(snapshot(1, "a"))
        .await;
    let ready = view(&controller, |v| {
        v.selected_id() == Some("a") && !v.conversation.loading
    })
    .await;
    let tasks = &ready
        .sessions
        .roster
        .iter()
        .find(|s| s.id == "a")
        .unwrap()
        .tasks;
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].pid, Some(77));

    // The first read asks for the tail; nothing but ids and integers go out.
    let read = |offset| SessionsRequest::TaskOutput {
        session: "a".into(),
        task: "t1".into(),
        source: wks_native::sessions::background_tasks::Source::Task,
        offset,
    };
    controller
        .command(Command::Request(read(None).into()))
        .unwrap();
    let call = hub.frame("call", Some("sessions.taskOutput")).await;
    assert_eq!(
        call.value["params"],
        json!({"sessionId":"a","taskId":"t1","maxBytes":wks_native::sessions::background_tasks::READ_BYTES})
    );
    call.result(
        json!({"session_id":"a","task_id":"t1","offset":0,"next_offset":6,"size":6,
        "text":"ready\n","running":true,"status":"running","done":false}),
    )
    .await;
    view(&controller, |v| {
        v.sessions
            .task_output
            .ready()
            .is_some_and(|chunk| chunk.text() == "ready\n")
    })
    .await;
    // A follow-up continues from an offset; an answer for another task is
    // refused rather than shown as this task's log.
    controller
        .command(Command::Request(read(Some(6)).into()))
        .unwrap();
    let call = hub.frame("call", Some("sessions.taskOutput")).await;
    assert_eq!(call.value["params"]["offset"], 6);
    assert!(
        call.value["params"].get("source").is_none(),
        "the task file is the default"
    );
    call.result(
        json!({"session_id":"a","task_id":"other","offset":6,"next_offset":9,
        "size":9,"text":"no\n"}),
    )
    .await;
    view(&controller, |v| {
        v.sessions.task_output.error.as_deref() == Some("The log belongs to another task")
    })
    .await;
    // The redirected file is asked for by name of source, never by path.
    controller
        .command(Command::Request(ContextRequest::Sessions(
            SessionsRequest::TaskOutput {
                session: "a".into(),
                task: "t1".into(),
                source: wks_native::sessions::background_tasks::Source::Redirect,
                offset: None,
            },
        )))
        .unwrap();
    let call = hub.frame("call", Some("sessions.taskOutput")).await;
    assert_eq!(
        call.value["params"],
        json!({"sessionId":"a","taskId":"t1","source":"redirect",
            "maxBytes":wks_native::sessions::background_tasks::READ_BYTES})
    );
    call.result(
        json!({"session_id":"a","task_id":"t1","source":"redirect","offset":0,"next_offset":7,
        "size":7,"text":"step 1\n","running":true,"status":"running","done":false}),
    )
    .await;
    view(&controller, |v| {
        v.sessions
            .task_output
            .ready()
            .is_some_and(|chunk| chunk.text() == "step 1\n")
    })
    .await;

    controller
        .command(Command::Request(ContextRequest::Sessions(
            SessionsRequest::TaskStop {
                session: "a".into(),
                task: "t1".into(),
            },
        )))
        .unwrap();
    let call = hub.frame("call", Some("sessions.taskStop")).await;
    assert_eq!(call.value["params"], json!({"sessionId":"a","taskId":"t1"}));
    call.result(json!({"ok":true,"task_id":"t1"})).await;
    view(&controller, |v| {
        v.sessions
            .task_stop
            .status()
            .is_some_and(|s| !s.loading && s.error.is_none())
    })
    .await;
}

/// The hub's roster is the whole list (docs/session-roster.md): a fleet read
/// replaces it, but never takes away the open session or moves selection,
/// whatever that session's state. A launch the hub has not listed yet must
/// not snap the window to the first session.
#[tokio::test]
async fn a_fleet_read_omitting_the_selected_session_never_moves_selection() {
    let mut hub = Hub::new().await;
    let controller = opening(hub.config.clone(), "a");
    let answer = |fleet: Value| {
        move |f: &Value| match f["method"].as_str().unwrap_or("") {
            "sessions.snapshots" => Some(fleet.clone()),
            "sessions.conversation" => Some(snapshot(1, "hello")),
            _ => Some(json!({})),
        }
    };
    let (_, sender) = serve_until(
        &mut hub,
        answer(json!([session("a"), session("b")])),
        |seen| called(seen, "sessions.snapshots") && called(seen, "sessions.conversation"),
    )
    .await;
    view(&controller, |v| {
        v.sessions.roster.len() == 2 && v.selected_id() == Some("a")
    })
    .await;
    for row in [
        // Live, and absent from the next read.
        json!({"sessionId":"b","mode":"input","transport":"stream"}),
        // Resuming: the hub marks it starting, and the read omits it.
        json!({"sessionId":"b","mode":"unknown","starting":true,"transport":"stream"}),
    ] {
        let starting = row["mode"] == "unknown";
        controller.command(Command::Select("b".into())).unwrap();
        sender.send(event("sessions.snapshot", row)).await.unwrap();
        view(&controller, |v| {
            v.selected_id() == Some("b")
                && v.sessions
                    .roster
                    .iter()
                    .any(|s| s.id == "b" && s.starting() == starting)
        })
        .await;
        controller.command(Command::Refresh).unwrap();
        // `c` is new in this read, so its arrival proves the read landed.
        serve_until(
            &mut hub,
            answer(json!([session("a"), session("c")])),
            |seen| called(seen, "sessions.snapshots"),
        )
        .await;
        let after = view(&controller, |v| {
            v.sessions.roster.iter().any(|s| s.id == "c")
        })
        .await;
        assert_eq!(after.selected_id(), Some("b"), "selection moved");
        let held = after.sessions.roster.iter().find(|s| s.id == "b");
        assert!(held.is_some(), "the open session left the list");
        assert_eq!(held.unwrap().starting(), starting);
        // Reset for the next round: `b` back in the roster, `c` gone.
        controller.command(Command::Refresh).unwrap();
        serve_until(
            &mut hub,
            answer(json!([session("a"), session("b")])),
            |seen| called(seen, "sessions.snapshots"),
        )
        .await;
        view(&controller, |v| {
            !v.sessions.roster.iter().any(|s| s.id == "c")
        })
        .await;
    }
}

/// Paused comes from the hub's shared open set: read on every connect,
/// followed live, version-fenced, re-adopted after a reconnect even at a
/// lower version, and never replaced by a reply that is not the document.
#[tokio::test]
async fn shared_open_set_is_read_on_connect_followed_live_and_resynced() {
    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    let stopped = |id: &str| {
        json!({"sessionId":id,"mode":"stopped","status":"ended","transport":"stream",
            "provider":"claude","cwd":"/test"})
    };
    let fleet = json!([stopped("a"), stopped("b")]);
    let (_, sender) = serve_until(
        &mut hub,
        |f| match f["method"].as_str().unwrap_or("") {
            "sessions.snapshots" => Some(fleet.clone()),
            "sessionOpen.get" => Some(json!({"version":4,"open":{"a":1,"b":1},"ended":{"b":2}})),
            _ => Some(json!({})),
        },
        |seen| {
            called(seen, "sessionOpen.get")
                && seen.iter().any(|f| {
                    f["op"] == "subscribe"
                        && f["topics"]
                            .as_array()
                            .is_some_and(|t| t.iter().any(|t| t == "sessionOpen.changed"))
                })
        },
    )
    .await;
    let open = |v: &View| v.sessions.open_set().map(|d| json!(d.version));
    let v = view(&controller, |v| open(v) == Some(json!(4))).await;
    assert!(v.sessions.is_paused("a"));
    assert!(!v.sessions.is_paused("b"), "ended on purpose");

    // An older document is ignored; a newer one (no `ended` map) replaces it.
    sender
        .send(event(
            "sessionOpen.changed",
            json!({"version":3,"open":{},"ended":{}}),
        ))
        .await
        .unwrap();
    sender
        .send(event(
            "sessionOpen.changed",
            json!({"version":5,"open":{"a":1}}),
        ))
        .await
        .unwrap();
    let v = view(&controller, |v| open(v) == Some(json!(5))).await;
    assert!(v.sessions.is_paused("a"));

    // After a reconnect, an error-shaped reply is not an empty open set, and
    // the next real document is adopted even though its version restarted.
    sender.send(Message::Close(None)).await.unwrap();
    view(&controller, |v| !v.shell.connected).await;
    let (_, sender) = serve_until(
        &mut hub,
        |f| match f["method"].as_str().unwrap_or("") {
            "sessions.snapshots" => Some(fleet.clone()),
            "sessionOpen.get" => Some(json!({"ok":false,"error":"unknown method"})),
            _ => Some(json!({})),
        },
        |seen| called(seen, "sessionOpen.get"),
    )
    .await;
    let v = view(&controller, |v| {
        v.shell.connected
            && v.status("session-open")
                .is_some_and(|s| !s.loading && s.error.is_some())
    })
    .await;
    assert_eq!(open(&v), Some(json!(5)), "an error never empties the set");
    sender
        .send(event(
            "sessionOpen.changed",
            json!({"version":1,"open":{"b":1},"ended":{}}),
        ))
        .await
        .unwrap();
    let v = view(&controller, |v| open(v) == Some(json!(1))).await;
    assert!(v.sessions.is_paused("b"));
}

/// The cleanup prompt's three hub calls carry the documented parameters; a
/// snooze adopts the open document it answers, an undo the archive document,
/// and a cleanup reply that does not name what it hid is an error.
#[tokio::test]
async fn cleanup_prompt_calls_carry_their_parameters_and_adopt_replies() {
    use wks_native::requests::SessionsRequest;

    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    serve_until(
        &mut hub,
        |f| match f["method"].as_str().unwrap_or("") {
            "sessions.snapshots" => Some(json!([session("a")])),
            "sessionOpen.get" => Some(json!({"version":1,"open":{},"ended":{}})),
            "sessionArchive.get" => Some(json!({"version":1,"archived":{}})),
            _ => Some(json!({})),
        },
        |seen| called(seen, "sessionOpen.get") && called(seen, "sessionArchive.get"),
    )
    .await;
    view(&controller, |v| {
        v.sessions.open_set().is_some() && v.sessions.archive().is_some()
    })
    .await;

    let request = |r: SessionsRequest| controller.command(Command::Request(r.into())).unwrap();
    request(SessionsRequest::CleanupSessions {
        older_than_ms: Some(86_400_000),
    });
    let call = hub.frame("call", Some("sessionOpen.cleanup")).await;
    assert_eq!(call.value["params"], json!({"olderThanMs":86_400_000}));
    call.result(json!({"hidden":["x","y"]})).await;
    let v = view(&controller, |v| {
        v.sessions.cleanup.status().is_some_and(|s| !s.loading)
    })
    .await;
    assert_eq!(v.sessions.cleanup.ready().unwrap().0, ["x", "y"]);

    request(SessionsRequest::CleanupSessions {
        older_than_ms: None,
    });
    let call = hub.frame("call", Some("sessionOpen.cleanup")).await;
    assert_eq!(call.value["params"], json!({}));
    call.result(json!({"ok":true})).await;
    view(&controller, |v| {
        v.sessions
            .cleanup
            .status()
            .is_some_and(|s| !s.loading && s.error.is_some())
    })
    .await;

    request(SessionsRequest::UndoCleanup {
        sessions: vec!["x".into(), "y".into()],
    });
    let call = hub.frame("call", Some("sessionArchive.setMany")).await;
    assert_eq!(
        call.value["params"],
        json!({"sessionIds":["x","y"],"archived":false})
    );
    call.result(json!({"version":7,"archived":{}})).await;
    view(&controller, |v| {
        v.sessions.archive().is_some_and(|d| d.version == 7)
    })
    .await;

    request(SessionsRequest::SnoozeCleanup);
    let call = hub.frame("call", Some("sessionOpen.snoozeCleanup")).await;
    assert_eq!(call.value["params"], json!({}));
    call.result(json!({"version":9,"open":{},"ended":{},
        "cleanup":{"ended":30,"threshold":20,"suggested":false,"snoozedAt":30}}))
        .await;
    let v = view(&controller, |v| {
        v.sessions.open_set().is_some_and(|d| d.version == 9)
    })
    .await;
    assert!(v.sessions.open_set().is_some());
    assert_eq!(v.sessions.cleanup_suggested(), None);
}

/// History (docs/session-roster.md §5): the first page prefers
/// `sessions.history` and falls back to `sessions.recent`; an older page joins
/// the list it continues; a delete drops the row everywhere it is shown.
#[tokio::test]
async fn history_pages_fall_back_append_and_forget() {
    use wks_native::requests::SessionsRequest;

    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    serve_until(
        &mut hub,
        |f| match f["method"].as_str().unwrap_or("") {
            "sessions.snapshots" => Some(json!([session("a")])),
            _ => Some(json!({"version":1,"open":{},"ended":{},"archived":{}})),
        },
        |seen| called(seen, "sessions.snapshots"),
    )
    .await;
    view(&controller, |v| {
        v.shell.connected && !v.sessions.roster.is_empty()
    })
    .await;
    let request = |r: SessionsRequest| controller.command(Command::Request(r.into())).unwrap();

    // An older hub: sessions.history is refused, sessions.recent answers.
    request(SessionsRequest::Recent);
    let call = hub.frame("call", Some("sessions.history")).await;
    assert_eq!(call.value["params"], json!({"limit":200}));
    call.send
        .send(Message::Text(
            json!({"op":"error","id":call.value["id"],"error":"unknown method"}).to_string(),
        ))
        .await
        .unwrap();
    let call = hub.frame("call", Some("sessions.recent")).await;
    call.result(json!([{"sessionId":"r1","mode":"stopped"}]))
        .await;
    let v = view(&controller, |v| {
        v.sessions.recent.status().is_some_and(|s| !s.loading)
    })
    .await;
    let list = v.sessions.recent.ready().unwrap();
    assert!(!list.paged);
    assert_eq!(list.rows[0].session.id, "r1");

    // A hub with history: the page carries its cursor.
    request(SessionsRequest::Recent);
    let call = hub.frame("call", Some("sessions.history")).await;
    call.result(json!({"sessions":[{"sessionId":"h1"},{"sessionId":"h2"}],"next":"800:h2"}))
        .await;
    let v = view(&controller, |v| {
        v.sessions.recent.ready().is_some_and(|list| list.paged)
    })
    .await;
    assert_eq!(
        v.sessions.recent.ready().unwrap().next.as_deref(),
        Some("800:h2")
    );

    request(SessionsRequest::HistoryPage {
        query: String::new(),
        cursor: Some("800:h2".into()),
        linked: false,
    });
    let call = hub.frame("call", Some("sessions.history")).await;
    assert_eq!(call.value["params"], json!({"limit":200,"cursor":"800:h2"}));
    // A repeated row (written while paging) is not listed twice.
    call.result(json!({"sessions":[{"sessionId":"h2"},{"sessionId":"h3"}]}))
        .await;
    let v = view(&controller, |v| {
        v.sessions
            .recent
            .ready()
            .is_some_and(|list| list.rows.len() == 3)
    })
    .await;
    assert!(
        v.sessions.recent.ready().unwrap().next.is_none(),
        "last page"
    );

    // A server search keeps its own slot and says which query it answers.
    request(SessionsRequest::HistoryPage {
        query: " deploy ".into(),
        cursor: None,
        linked: false,
    });
    let call = hub.frame("call", Some("sessions.history")).await;
    assert_eq!(call.value["params"], json!({"limit":200,"query":"deploy"}));
    call.result(json!({"sessions":[{"sessionId":"h3"}]})).await;
    let v = view(&controller, |v| {
        v.sessions
            .recent_search
            .status()
            .is_some_and(|s| !s.loading)
    })
    .await;
    assert_eq!(v.sessions.recent_search.ready().unwrap().query, "deploy");

    request(SessionsRequest::ForgetSession {
        session: "h3".into(),
    });
    let call = hub.frame("call", Some("sessions.forget")).await;
    assert_eq!(call.value["params"], json!({"sessionId":"h3"}));
    call.result(json!({"ok":true,"session_id":"h3"})).await;
    let v = view(&controller, |v| {
        v.status("session-forget").is_some_and(|s| !s.loading)
    })
    .await;
    let ids = |list: &wks_native::sessions::history::HistoryList| -> Vec<String> {
        list.rows
            .iter()
            .map(|r| r.session.id.as_str().to_owned())
            .collect()
    };
    assert_eq!(ids(v.sessions.recent.ready().unwrap()), ["h1", "h2"]);
    assert!(ids(v.sessions.recent_search.ready().unwrap()).is_empty());
}

/// With linked machines there are two answers: this one's at once, then the
/// whole one, in which theirs are keyed to them and deleted there.
#[tokio::test]
async fn history_and_search_ask_the_linked_machines_after_this_one() {
    use wks_native::requests::SessionsRequest;

    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    let request = |r: SessionsRequest| controller.command(Command::Request(r.into())).unwrap();
    view(&controller, |v| v.shell.connected).await;
    let unasked = json!([{"hub":"studio","state":"unasked"}]);
    let asked = json!([{"hub":"studio","state":"ok"},{"hub":"barn","state":"off"}]);

    request(SessionsRequest::Recent);
    let call = hub.frame("call", Some("sessions.history")).await;
    call.result(json!({"sessions":[{"sessionId":"h1"}],"machines":unasked}))
        .await;
    let call = hub.frame("call", Some("sessions.history")).await;
    assert_eq!(call.value["params"], json!({"limit":200,"linked":true}));
    let v = view(&controller, |v| v.sessions.recent.value.is_some()).await;
    let list = v.sessions.recent.value.as_ref().unwrap();
    assert_eq!(list.rows.len(), 1, "shown while the others are asked");
    call.result(
        json!({"sessions":[{"sessionId":"h1"},{"sessionId":"t1","cwd":"/w","hub":"studio"}],
        "next":"both","machines":asked}),
    )
    .await;
    let v = view(&controller, |v| {
        v.sessions.recent.ready().is_some_and(|list| list.linked)
    })
    .await;
    let list = v.sessions.recent.ready().unwrap();
    assert_eq!(list.rows[1].session.id, "hub:studio/t1");
    assert_eq!(
        list.missing.as_deref(),
        Some("Not listed: barn (not connected).")
    );
    request(SessionsRequest::ForgetSession {
        session: "hub:studio/t1".into(),
    });
    let call = hub.frame("call", Some("hub:studio/sessions.forget")).await;
    assert_eq!(call.value["params"], json!({"sessionId":"t1"}));
    call.result(json!({"ok":true,"session_id":"t1"})).await;
    view(&controller, |v| {
        v.sessions
            .recent
            .ready()
            .is_some_and(|list| list.rows.len() == 1)
    })
    .await;

    request(SessionsRequest::Search {
        query: "zebra".into(),
        linked: false,
    });
    let call = hub.frame("call", Some("sessions.search")).await;
    call.result(json!({"query":"zebra","results":[],"machines":unasked}))
        .await;
    let call = hub.frame("call", Some("sessions.search")).await;
    assert_eq!(
        call.value["params"],
        json!({"query":"zebra","limit":30,"linked":true})
    );
    call.result(json!({"query":"zebra","results":[
        {"session_id":"t1","hub":"studio","snippet":"a zebra","item":3}],"machines":asked}))
        .await;
    let v = view(&controller, |v| {
        v.sessions
            .search
            .ready()
            .is_some_and(|found| !found.hits.is_empty())
    })
    .await;
    let found = v.sessions.search.ready().unwrap();
    assert_eq!(found.hits[0].session_id, "hub:studio/t1");
}

/// Conversations from a terminal: older pages join the search they were asked
/// for, and the copy one is continued in is opened as soon as it is made.
#[tokio::test]
async fn outside_conversations_page_and_open_when_continued() {
    use wks_native::requests::{LaunchRequest, SessionsRequest};

    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    serve_until(
        &mut hub,
        |f| match f["method"].as_str().unwrap_or("") {
            "sessions.snapshots" => Some(json!([session("a")])),
            _ => Some(json!({"version":1,"open":{},"ended":{},"archived":{}})),
        },
        |seen| called(seen, "sessions.snapshots"),
    )
    .await;
    view(&controller, |v| {
        v.shell.connected && !v.sessions.roster.is_empty()
    })
    .await;
    let page = |cursor: Option<&str>| {
        let request = SessionsRequest::Outside {
            query: " webhook ".into(),
            cursor: cursor.map(str::to_owned),
        };
        controller
            .command(Command::Request(request.into()))
            .unwrap()
    };
    let row = |id: &str| json!({"provider":"codex","id":id,"cwd":"/w","title":"T","updatedAt":5,"folderExists":true});
    page(None);
    let call = hub.frame("call", Some("sessions.outside")).await;
    assert_eq!(call.value["params"], json!({"limit":50,"query":"webhook"}));
    call.result(json!({"conversations":[row("x1")],"next":"5:codex:x1","truncated":false}))
        .await;
    view(&controller, |v| v.sessions.outside.ready().is_some()).await;
    page(Some("5:codex:x1"));
    let call = hub.frame("call", Some("sessions.outside")).await;
    assert_eq!(call.value["params"]["cursor"], "5:codex:x1");
    call.result(json!({"conversations":[row("x1"),row("x2")],"truncated":false}))
        .await;
    let v = view(&controller, |v| {
        v.sessions
            .outside
            .ready()
            .is_some_and(|list| list.rows.len() == 2)
    })
    .await;
    assert_eq!(v.sessions.outside.ready().unwrap().next, None);

    controller
        .command(Command::Request(
            LaunchRequest::ContinueOutside {
                provider: "codex".into(),
                id: "x2".into(),
                cwd: "/w".into(),
                title: "T".into(),
                permission_mode: "ask",
                skip_permissions: false,
            }
            .into(),
        ))
        .unwrap();
    let call = hub.frame("call", Some("launch.continueOutside")).await;
    assert_eq!(
        call.value["params"],
        json!({"provider":"codex","id":"x2","permissionMode":"ask","skipPermissions":false})
    );
    call.result(json!({"sessionId":"copy"})).await;
    let v = view(&controller, |v| {
        v.sessions.selected.as_ref().is_some_and(|id| *id == "copy")
    })
    .await;
    let made = v.sessions.roster.iter().find(|s| s.id == "copy").unwrap();
    assert_eq!((made.cwd.as_str(), made.label.as_str()), ("/w", "T"));
    assert!(v.launch.continue_outside.ready().is_some());
}

/// Projects as groups of folders (docs/features/projects.md): the list
/// subscribes `projectGroups.changed`, a change re-reads it, a save sends the
/// editor's params and answers with the refreshed list plus the saved id, and
/// a delete carries the revision.
#[tokio::test]
async fn project_groups_list_watch_save_and_remove() {
    use wks_native::requests::WorkspaceRequest;

    let mut hub = Hub::new().await;
    let controller = Controller::start(hub.config.clone());
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    fleet.result(json!([])).await;
    view(&controller, |v| v.shell.connected).await;
    let request = |r: WorkspaceRequest| controller.command(Command::Request(r.into())).unwrap();
    async fn next(hub: &mut Hub) -> Frame {
        timeout(DEADLINE, hub.frames.recv()).await.unwrap().unwrap()
    }
    let listed = |revision: u64, names: &[&str]| {
        json!({"revision": revision, "groups": names.iter().enumerate().map(|(i, n)| {
            json!({"id": format!("p_{i}"), "name": n, "folders": [format!("/w/{n}")]})
        }).collect::<Vec<_>>()})
    };

    request(WorkspaceRequest::ProjectGroups);
    let (mut list, mut watched) = (None, false);
    while list.is_none() || !watched {
        let frame = next(&mut hub).await;
        if frame.value["op"] == "call" && frame.value["method"] == "projectGroups.list" {
            list = Some(frame);
        } else if frame.value["op"] == "subscribe" {
            watched |= frame.value["topics"]
                .as_array()
                .unwrap()
                .contains(&json!("projectGroups.changed"));
        }
    }
    let list = list.unwrap();
    list.result(listed(1, &["acme"])).await;
    view(&controller, |v| {
        v.workspace.groups.status().is_some_and(|s| !s.loading)
    })
    .await;

    // Another client changed them: the list is read again.
    list.event("projectGroups.changed", json!({"revision": 2}))
        .await;
    let again = hub.frame("call", Some("projectGroups.list")).await;
    again.result(listed(2, &["acme", "mono"])).await;
    let v = view(&controller, |v| {
        v.workspace.groups.ready().is_some_and(|g| g.revision == 2)
    })
    .await;
    assert_eq!(v.workspace.groups.ready().unwrap().groups[1].name, "mono");

    let params = json!({"name":"web","folders":["/w/web"],"revision":2});
    request(WorkspaceRequest::SaveProjectGroup {
        params: params.clone(),
    });
    let save = hub.frame("call", Some("projectGroups.save")).await;
    assert_eq!(save.value["params"], params);
    save.result(json!({"id":"p_9","name":"web","folders":["/w/web"],"revision":3}))
        .await;
    let relist = hub.frame("call", Some("projectGroups.list")).await;
    relist.result(listed(3, &["acme", "mono", "web"])).await;
    let v = view(&controller, |v| {
        v.workspace.group_save.status().is_some_and(|s| !s.loading)
    })
    .await;
    let saved = v.workspace.group_save.ready().unwrap();
    assert_eq!(saved.saved.as_deref(), Some("p_9"));
    assert_eq!(saved.revision, 3);

    request(WorkspaceRequest::RemoveProjectGroup {
        id: "p_9".into(),
        revision: 3,
    });
    let remove = hub.frame("call", Some("projectGroups.remove")).await;
    assert_eq!(remove.value["params"], json!({"id":"p_9","revision":3}));
    remove.result(json!({"removed":true,"revision":4})).await;
    let relist = hub.frame("call", Some("projectGroups.list")).await;
    relist.result(listed(4, &["acme", "mono"])).await;
    view(&controller, |v| {
        v.workspace
            .group_remove
            .status()
            .is_some_and(|s| !s.loading)
    })
    .await;
}

/// A hub of another hub protocol (absent: a build from before the number)
/// is named as such once, and no call reaches it: each is refused with the
/// same reason instead of the hub's per-method "unknown method".
#[tokio::test]
async fn a_hub_of_another_protocol_is_named_and_gets_no_calls() {
    let _aliases = alias_turn(false).await;
    for (hello, words) in [
        (
            json!({"op":"hello","scope":"operator"}),
            "older Workspacer (hub protocol 1, this app speaks",
        ),
        (
            json!({"op":"hello","scope":"operator","hubProtocol":HUB_PROTOCOL + 1}),
            "newer Workspacer",
        ),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config =
            Config::new(format!("ws://{}/bus", listener.local_addr().unwrap()), None).unwrap();
        let (seen, mut frames) = mpsc::channel::<Value>(16);
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_async(stream).await.unwrap();
            socket.send(Message::Text(hello.to_string())).await.unwrap();
            while let Some(Ok(message)) = socket.next().await {
                if let Message::Text(text) = message {
                    let _ = seen.send(serde_json::from_str(&text).unwrap()).await;
                }
            }
        });
        let (client, events) = Client::start(config);
        let reason = timeout(DEADLINE, async {
            loop {
                match events.recv().await.unwrap() {
                    Event::Disconnected(reason) => return reason,
                    Event::Connected => panic!("a mismatched hub must not read as connected"),
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
        assert!(reason.contains(words), "{reason}");
        let error = client
            .call("sessions.snapshots", Value::Null)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(words), "{error}");
        // Nothing was sent: no subscribe, no call.
        assert!(
            timeout(Duration::from_millis(200), frames.recv())
                .await
                .is_err()
        );
        server.abort();
    }
}

/// A browser pane's calls and the events it lives on.
mod browser {
    use super::*;
    use wks_native::browser::{self, Command as B, Go, OWN, input};

    /// The next call for `method`, whatever else is asked meanwhile.
    async fn call(hub: &mut Hub, method: &str) -> Frame {
        hub.frame("call", Some(method)).await
    }

    async fn refused(frame: &Frame, error: &str) {
        frame
            .send
            .send(Message::Text(
                json!({"op":"error","id":frame.value["id"],"error":error}).to_string(),
            ))
            .await
            .unwrap();
    }

    fn state(session: &str, more: Value) -> Value {
        let mut state = json!({"sessionId": session, "open": true, "canGoBack": false,
            "canGoForward": false, "driver": "", "asks": [],
            "viewport": {"width": 1280, "height": 800, "scale": 1},
            "tabs": [{"id": "t1", "url": "http://localhost:3000/", "title": "Shop",
                "active": true, "loading": false}]});
        for (key, value) in more.as_object().unwrap() {
            state[key] = value.clone();
        }
        state
    }

    async fn start(hub: &mut Hub) -> Controller {
        let controller = Controller::start(hub.config.clone());
        subscribed(hub, "subscribe", "browser.changed").await;
        let fleet = hub.frame("call", Some("sessions.snapshots")).await;
        fleet.result(json!([])).await;
        view(&controller, |v| v.shell.connected).await;
        controller
    }

    fn send(controller: &Controller, command: B) {
        controller.command(Command::Browser(command)).unwrap();
    }

    fn watch(session: &str, size: Option<(u32, u32)>) -> B {
        B::Watch {
            session: session.into(),
            size,
            scale: 2.,
        }
    }

    /// Wait until `topic` is subscribed to, or no longer is.
    async fn subscribed(hub: &mut Hub, op: &str, topic: &str) {
        loop {
            let frame = hub.frame(op, None).await;
            let topics = frame.value["topics"].as_array().unwrap();
            if topics.iter().any(|t| t == topic) {
                return;
            }
        }
    }

    #[tokio::test]
    async fn a_shown_browser_is_watched_and_its_frames_stay_out_of_the_view() {
        let mut hub = Hub::new().await;
        let controller = start(&mut hub).await;
        send(&controller, watch("a", Some((800, 600))));
        subscribed(&mut hub, "subscribe", "browser.frame.a").await;
        let asked = call(&mut hub, "browser.watch").await;
        assert_eq!(
            asked.value["params"],
            json!({"sessionId": "a", "width": 800, "height": 600, "scale": 2.0})
        );
        asked.result(state("a", json!({"driver": "agent"}))).await;
        let shown = view(&controller, |v| v.browser.browser("a").is_some()).await;
        assert_eq!(
            shown.browser.browser("a").unwrap().driver,
            browser::Driver::Agent
        );

        // A hundred frames: the newest waits for the pane, and the window
        // hears of none of them.
        let feed = shown.browser.feed.clone();
        let mut views = controller.views.clone();
        views.borrow_and_update();
        for seq in 1..=100 {
            asked
                .event(
                    "browser.frame.a",
                    json!({"seq": seq, "tab": "t1", "width": 800, "height": 600, "data": "x"}),
                )
                .await;
        }
        let newest = timeout(DEADLINE, async {
            loop {
                let frame = feed.next_frame("a").await;
                if frame.seq == 100 {
                    return frame;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!((newest.width, newest.height), (800., 600.));
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(
            !views.has_changed().unwrap(),
            "a frame republished the view"
        );

        // Hidden: no frames, no lease.
        send(
            &controller,
            B::Hide {
                session: "a".into(),
            },
        );
        assert_eq!(
            call(&mut hub, "browser.unwatch").await.value["params"],
            json!({"sessionId": "a"})
        );
    }

    #[tokio::test]
    async fn a_reconnected_hub_is_told_the_size_again() {
        let mut hub = Hub::new().await;
        let controller = start(&mut hub).await;
        send(&controller, watch(OWN, Some((700, 500))));
        let asked = call(&mut hub, "browser.watch").await;
        asked.result(state(OWN, json!({}))).await;
        view(&controller, |v| v.browser.browser(OWN).is_some()).await;
        asked.send.send(Message::Close(None)).await.unwrap();
        subscribed(&mut hub, "subscribe", "browser.frame._you").await;
        let again = call(&mut hub, "browser.watch").await;
        assert_eq!(again.value["params"]["width"], 700);
        assert_eq!(again.value["params"]["sessionId"], OWN);
    }

    #[tokio::test]
    async fn input_goes_one_batch_at_a_time_in_order() {
        let mut hub = Hub::new().await;
        let controller = start(&mut hub).await;
        let feed = controller.views.borrow().browser.feed.clone();
        let mouse = |kind, x: f32| input::Input::Mouse {
            kind,
            x,
            y: 1.,
            button: Some(input::Button::Left),
            clicks: 1,
            modifiers: 0,
        };
        assert!(browser::send_input(
            &controller,
            &feed,
            "a",
            mouse(input::MouseKind::Down, 1.)
        ));
        let first = call(&mut hub, "browser.input").await;
        assert_eq!(first.value["params"]["events"].as_array().unwrap().len(), 1);
        // While the hub is busy with it: moves join, the release does not.
        for x in 2..60 {
            browser::send_input(
                &controller,
                &feed,
                "a",
                mouse(input::MouseKind::Move, x as f32),
            );
        }
        browser::send_input(&controller, &feed, "a", mouse(input::MouseKind::Up, 60.));
        tokio::time::sleep(Duration::from_millis(80)).await;
        while let Ok(frame) = hub.frames.try_recv() {
            assert_ne!(frame.value["method"], "browser.input", "sent over a batch");
        }
        first.result(json!({"ok": true})).await;
        let second = call(&mut hub, "browser.input").await;
        let events = second.value["params"]["events"].as_array().unwrap().clone();
        assert_eq!(events.len(), 2, "{events:?}");
        assert_eq!(
            (&events[0]["kind"], &events[0]["x"]),
            (&json!("move"), &json!(59.0))
        );
        assert_eq!(events[1]["kind"], "up");
        // One that is lost says so, and the next that arrives clears it.
        refused(&second, "the page is gone").await;
        view(&controller, |v| {
            v.browser
                .refused
                .get("a")
                .is_some_and(|e| e.contains("the page is gone"))
        })
        .await;
        browser::send_input(&controller, &feed, "a", mouse(input::MouseKind::Down, 5.));
        call(&mut hub, "browser.input")
            .await
            .result(json!({"ok": true}))
            .await;
        view(&controller, |v| !v.browser.refused.contains_key("a")).await;
    }

    #[tokio::test]
    async fn a_site_question_goes_at_once_and_comes_back_if_it_stands() {
        let mut hub = Hub::new().await;
        let controller = start(&mut hub).await;
        let asking = state(
            "a",
            json!({"asks": [{"id": "q1", "site": "https://example.com",
                "url": "https://example.com/x", "at": 5}]}),
        );
        send(&controller, watch("a", None));
        let asked = call(&mut hub, "browser.watch").await;
        assert!(asked.value["params"].get("width").is_none());
        asked.result(asking.clone()).await;
        view(&controller, |v| v.browser.asks("a") == 1).await;
        send(
            &controller,
            B::DecideSite {
                session: "a".into(),
                id: "q1".into(),
                allow: true,
                remember: true,
            },
        );
        view(&controller, |v| v.browser.asks("a") == 0).await;
        let answer = call(&mut hub, "browser.decideSite").await;
        assert_eq!(
            answer.value["params"],
            json!({"sessionId": "a", "id": "q1", "allow": true, "remember": true})
        );
        refused(&answer, "ask again").await;
        call(&mut hub, "browser.list")
            .await
            .result(json!({"available": true, "browsers": [asking], "sites": []}))
            .await;
        let back = view(&controller, |v| v.browser.asks("a") == 1).await;
        assert!(back.browser.refused["a"].contains("ask again"));
    }

    #[tokio::test]
    async fn no_chromium_is_said_with_its_reason() {
        let mut hub = Hub::new().await;
        let controller = start(&mut hub).await;
        send(&controller, watch(OWN, None));
        call(&mut hub, "browser.list")
            .await
            .result(
                json!({"available": false, "reason": "No Chromium was found.",
                "browsers": [], "sites": []}),
            )
            .await;
        let none = view(&controller, |v| v.browser.available == Some(false)).await;
        assert_eq!(none.browser.reason, "No Chromium was found.");
        send(
            &controller,
            B::Navigate {
                session: OWN.into(),
                go: Go::Url("http://localhost:3000/".into()),
            },
        );
        let go = call(&mut hub, "browser.navigate").await;
        assert_eq!(
            go.value["params"],
            json!({"sessionId": OWN, "url": "http://localhost:3000/"})
        );
        refused(&go, "No Chromium was found.").await;
        view(&controller, |v| v.browser.refused.contains_key(OWN)).await;
    }

    #[tokio::test]
    async fn recordings_are_read_paged_and_deleted() {
        let mut hub = Hub::new().await;
        let controller = start(&mut hub).await;
        send(&controller, B::Recordings);
        let row = json!({"id": "r1", "sessionId": "a", "title": "Checkout", "url": "", "startedAt": 10,
            "endedAt": 2010, "frames": 20, "steps": 1, "bytes": 900, "width": 1280, "height": 800});
        call(&mut hub, "browser.recordings")
            .await
            .result(json!({"recordings": [row], "bytes": 900, "keepDays": 7, "on": true}))
            .await;
        let listed = view(&controller, |v| v.browser.recordings.is_some()).await;
        assert_eq!(listed.browser.recordings.as_ref().unwrap().list.len(), 1);
        let (reply, answer) = async_channel::bounded(1);
        send(
            &controller,
            B::Recording {
                id: "r1".into(),
                from: 4,
                reply,
            },
        );
        let read = call(&mut hub, "browser.recording").await;
        assert_eq!(read.value["params"]["from"], 4);
        read.result(json!({"recording": row, "steps": [], "next": 5,
            "frames": [{"at": 400, "width": 1280, "height": 800, "data": "x"}]}))
            .await;
        let page = timeout(DEADLINE, answer.recv())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!((page.from, page.frames.len(), page.next), (4, 1, Some(5)));
        send(
            &controller,
            B::DeleteRecordings {
                ids: Some(vec!["r1".into()]),
            },
        );
        view(&controller, |v| v.browser.deleting).await;
        let delete = call(&mut hub, "browser.deleteRecordings").await;
        assert_eq!(delete.value["params"], json!({"ids": ["r1"]}));
        delete.result(json!({"deleted": 1, "bytes": 900})).await;
        call(&mut hub, "browser.recordings")
            .await
            .result(json!({"recordings": [], "bytes": 0, "keepDays": 7, "on": true}))
            .await;
        view(&controller, |v| {
            !v.browser.deleting
                && v.browser
                    .recordings
                    .as_ref()
                    .is_some_and(|all| all.list.is_empty())
        })
        .await;
    }
}

/// A second chat's connection: it opens on its own session and stays there,
/// and leaves the app's requests and the process's model names to the first.
#[tokio::test]
async fn a_chat_beside_the_window_has_a_connection_of_its_own() {
    let mut hub = Hub::shared().await;
    let first = opening(hub.config.clone(), "a");
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    fleet
        .result(json!([session("a"), session("b"), session("c")]))
        .await;
    let read = hub.frame("call", Some("sessions.conversation")).await;
    read.result(snapshot(1, "First")).await;
    view(&first, |v| v.conversation.transcript.rows.len() == 1).await;
    while hub.frames.try_recv().is_ok() {}

    let second = first.beside("b".into()).unwrap();
    assert_eq!(second.views.borrow().selected_id(), Some("b"));
    let mut read = None;
    let mut roster = None;
    let mut calls = BTreeSet::new();
    let mut topics = BTreeSet::new();
    timeout(DEADLINE, async {
        while read.is_none() || roster.is_none() || topics.is_empty() {
            let frame = hub.frames.recv().await.unwrap();
            if frame.value["op"] == "subscribe" {
                topics.extend(
                    frame.value["topics"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|t| t.as_str().unwrap().to_owned()),
                );
            }
            match frame.value["method"].as_str() {
                // (The first chat polls its own.)
                Some("sessions.conversation") if frame.value["params"]["sessionId"] == "a" => {}
                Some("sessions.conversation") => read = Some(frame),
                Some("sessions.snapshots") => roster = Some(frame),
                Some(other) => _ = calls.insert(other.to_owned()),
                None => {}
            }
        }
    })
    .await
    .expect("the second chat reads its session");
    let read = read.unwrap();
    assert_eq!(read.value["params"]["sessionId"], "b");
    assert!(topics.contains("sessions.conversation.b"), "{topics:?}");
    for topic in wks_native::shell::ui_requests::TOPICS {
        assert!(!topics.contains(*topic), "{topic} is the window's");
    }
    read.result(snapshot(1, "Second")).await;
    // Its session is not among those listed: it stays on it.
    let roster = roster.unwrap();
    roster.result(json!([session("a"), session("c")])).await;
    let shown = view(&second, |v| {
        !v.sessions.loading && v.conversation.transcript.rows.len() == 1
    })
    .await;
    assert_eq!(shown.selected_id(), Some("b"));
    assert_eq!(first.views.borrow().selected_id(), Some("a"));
    while let Ok(frame) = hub.frames.try_recv() {
        if let Some(method) = frame.value["method"].as_str() {
            calls.insert(method.to_owned());
        }
    }
    for method in [
        "usage.report",
        "launch.providers",
        "launch.models",
        "jobs.list",
    ] {
        assert!(!calls.contains(method), "{method} is the window's");
    }

    // Its own events reach it; dropped, its connection closes.
    roster
        .event(
            "sessions.snapshot",
            json!({"sessionId":"d","label":"New","mode":"idle"}),
        )
        .await;
    view(&second, |v| v.sessions.roster.iter().any(|s| s.id == "d")).await;
    drop(second);
    timeout(DEADLINE, roster.send.closed())
        .await
        .expect("its socket closes");
    assert!(first.views.borrow().shell.connected);
}

/// The window's connection ends: so do the ones beside it, whose views say so.
#[tokio::test]
async fn chats_end_with_the_windows_connection() {
    let mut hub = Hub::shared().await;
    let first = Controller::start(hub.config.clone());
    let fleet = hub.frame("call", Some("sessions.snapshots")).await;
    fleet.result(json!([session("a")])).await;
    view(&first, |v| !v.sessions.loading).await;
    let mut second = first.beside("a".into()).unwrap();
    view(&second, |v| v.shell.connected).await;
    drop(first);
    timeout(DEADLINE, async {
        while second.views.changed().await.is_ok() {}
    })
    .await
    .expect("the chat's connection ends");
    assert!(!second.views.borrow().shell.connected);
}

/// Away from a hub that sleeps when idle, every chat hangs up: one left
/// connected would keep it awake. And the window's reconnect after a power
/// pause is every chat's.
#[tokio::test]
async fn chats_leave_and_come_back_with_the_window() {
    use tokio_tungstenite::tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};
    let _aliases = alias_turn(false).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = Config::new(format!("ws://{}/bus", listener.local_addr().unwrap()), None).unwrap();
    let (send, mut frames) = mpsc::channel(1024);
    let hub = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let hello = json!({"op":"hello","hubProtocol":HUB_PROTOCOL,"sleepsWhenIdle":true});
            tokio::spawn(serve_saying(stream, send.clone(), hello));
        }
    });
    let first = Controller::start(config);
    let second = first.beside("b".into()).unwrap();
    let both = async |connected: bool| {
        view(&first, |v| v.shell.connected == connected).await;
        view(&second, |v| v.shell.connected == connected).await;
    };
    both(true).await;
    first.command(Command::Away(true)).unwrap();
    both(false).await;
    first.command(Command::Away(false)).unwrap();
    both(true).await;

    let mut sockets: Vec<mpsc::Sender<Message>> = vec![];
    timeout(DEADLINE, async {
        while sockets.len() < 2 {
            let frame = frames.recv().await.unwrap();
            sockets.retain(|socket| !socket.is_closed());
            if !frame.send.is_closed() && !sockets.iter().any(|s| s.same_channel(&frame.send)) {
                sockets.push(frame.send);
            }
        }
    })
    .await
    .expect("both connect again");
    for socket in sockets {
        let close = Message::Close(Some(CloseFrame {
            code: CloseCode::Library(4001),
            reason: "pause".into(),
        }));
        socket.send(close).await.unwrap();
    }
    view(&first, |v| v.shell.power_paused).await;
    view(&second, |v| v.shell.power_paused).await;
    first.command(Command::Refresh).unwrap();
    both(true).await;
    hub.abort();
}
