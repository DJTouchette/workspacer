//! What became of a message a stopped session was resumed with, or a new
//! one was started with. The real
//! controller and window run together here, against a hub that answers as the
//! real one does: a message the agent has is never put back as unread, and
//! one it never read always comes back to its own session.
use super::kept_sessions::*;
use super::*;
use crate::ui::sessions::kept::{RESUME_STOPPED, RESUME_UNSURE};
use crate::ui::sessions::sent::SentDraft;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::Message;
use wks_native::sessions::resumes::{Fate, Settled};

/// How the hub (and the provider behind it) stands. Sessions of the linked
/// machine "box" are keyed as this client names them (`hub:box/a`).
#[derive(Default)]
struct World {
    rows: BTreeMap<String, Value>,
    /// What each conversation reads as.
    talks: BTreeMap<String, Vec<Value>>,
    /// The ids each provider's own transcript holds. A session not here
    /// keeps none: its hub neither takes nor answers about ids.
    transcripts: BTreeMap<String, BTreeSet<String>>,
    /// Manager messages go to the session that took its place.
    successors: BTreeMap<String, String>,
    linked: bool,
    /// Calls ("sessions.conversation a") answered as of when they came, but
    /// only once let go.
    held: BTreeSet<String>,
    /// The same for every launch, kept as "launch".
    hold_launch: bool,
    waiting: Vec<(String, Option<Client>, Message)>,
    client: Option<Client>,
    /// Refuse connections.
    down: bool,
    /// The new session started last.
    started: Option<String>,
    /// The ids that came with the messages, oldest first.
    ids: Vec<String>,
    calls: Vec<String>,
}

type Client = tokio::sync::mpsc::UnboundedSender<Message>;

const BOX: &str = "hub:box/";

impl World {
    fn row(&mut self, id: &str, mode: &str, extra: Value) {
        let bare = id.strip_prefix(BOX).unwrap_or(id);
        let mut row = json!({"sessionId":bare,"label":id.to_uppercase(),"mode":mode,
            "transport":"stream","provider":"claude","cwd":"/work/project","compacting":false});
        for (key, value) in extra.as_object().unwrap() {
            row[key.as_str()] = value.clone();
        }
        self.rows.insert(id.into(), row);
    }

    /// The bus event a change of `id`'s row is sent as.
    fn say(&self, id: &str) {
        let mut event = json!({"type":"sessions.snapshot","data":self.rows[id]});
        if id.starts_with(BOX) {
            event["hub"] = json!("box");
        }
        self.publish(event);
    }

    /// The conversation of `id` is pushed from here on: the app no longer
    /// reads it every second.
    fn feeds(&self, id: &str) {
        let seq = self.talks.get(id).map_or(0, Vec::len);
        self.publish(json!({"type":format!("sessions.conversation.{id}"),
            "data":{"session_id":id,"ready":true,"seq":seq}}));
    }

    fn publish(&self, event: Value) {
        if let Some(client) = &self.client {
            let frame = json!({"op":"event","event":event});
            let _ = client.send(Message::Text(frame.to_string()));
        }
    }

    fn roster(&self, linked: bool) -> Value {
        let rows = self.rows.iter();
        rows.filter(|(id, _)| id.starts_with(BOX) == linked)
            .map(|(_, row)| row.clone())
            .collect()
    }

    /// `id` is resumed with the message of `params`: the engine echoes it.
    fn resume(&mut self, id: &str, params: &Value, text: &str) -> Value {
        let mut echo = json!({"kind":"user_message","text":text});
        let mut reply = json!({"ok":true,"sessionId":id.strip_prefix(BOX).unwrap_or(id),
            "resumed":true,"messageQueued":true});
        if self.transcripts.contains_key(id) {
            let uuid = params["messageUuid"].as_str().expect("the message's id");
            self.ids.push(uuid.into());
            echo["uuid"] = json!(uuid);
            reply["messageUuid"] = json!(uuid);
        }
        self.talks.entry(id.into()).or_default().push(echo);
        reply
    }

    fn answer(&mut self, call: &str, id: &str, params: &Value) -> Result<Value, String> {
        let text = |key: &str| params[key].as_str().unwrap_or_default().to_owned();
        Ok(match call {
            "sessions.snapshots" => self.roster(!id.is_empty()),
            "sessionOpen.get" => {
                // Its own: a linked machine keeps its set to itself.
                let own = self.rows.keys().filter(|id| !id.starts_with(BOX));
                let open: serde_json::Map<_, _> = own.map(|id| (id.clone(), json!(1))).collect();
                json!({"version":1,"open":open,"ended":{}})
            }
            "federation.peers" if self.linked => json!([{"name":"box","connected":true}]),
            "federation.peers" => json!([]),
            "sessions.conversation" => {
                if !self.rows.contains_key(id) {
                    return Err("session not found".into());
                }
                let items = self.talks.get(id).cloned().unwrap_or_default();
                let mut reply = json!({"seq":items.len(),"first_seq":1,"items":items});
                if let Some(uuid) = params["messageUuid"].as_str()
                    && let Some(held) = self.transcripts.get(id)
                {
                    let held = held.contains(uuid);
                    if held || self.rows[id]["mode"] == "stopped" {
                        reply["message_recorded"] = json!(held);
                    }
                }
                reply
            }
            "launch.spawn" if params["resumeSessionId"].is_null() => {
                let id = text("sessionId");
                self.row(&id, "input", json!({}));
                self.transcripts.insert(id.clone(), BTreeSet::new());
                self.started = Some(id.clone());
                self.resume(&id, params, &text("message"))
            }
            "launch.spawn" => self.resume(&text("resumeSessionId"), params, &text("message")),
            "sessions.sendMessage" => {
                let to = self.successors.get(id).cloned();
                let mut reply = self.resume(to.as_deref().unwrap_or(id), params, &text("text"));
                if to.is_some() {
                    reply["redirected"] = json!(true);
                }
                reply
            }
            _ => return Err("not in this test".into()),
        })
    }

    fn called(&mut self, client: &Client, frame: &Value) {
        let method = frame["method"].as_str().unwrap_or_default();
        let (on, call) = match method.strip_prefix(BOX) {
            Some(call) => (BOX, call),
            None => ("", method),
        };
        let params = &frame["params"];
        let named = params["sessionId"].as_str().unwrap_or_default();
        let id = match named.strip_prefix(BOX) {
            Some(_) => named.to_owned(),
            None => format!("{on}{named}"),
        };
        let key = format!("{call} {id}").trim_end().to_owned();
        self.calls.push(key.clone());
        let reply = match self.answer(call, &id, params) {
            Ok(result) => json!({"op":"result","id":frame["id"],"result":result}),
            Err(error) => json!({"op":"error","id":frame["id"],"error":error}),
        };
        let reply = Message::Text(reply.to_string());
        if self.hold_launch && call == "launch.spawn" {
            self.waiting
                .push(("launch".into(), Some(client.clone()), reply));
        } else if self.held.contains(&key) {
            self.waiting.push((key, Some(client.clone()), reply));
        } else {
            let _ = client.send(reply);
        }
    }
}

async fn serve(listener: tokio::net::TcpListener, world: Arc<Mutex<World>>) {
    while let Ok((stream, _)) = listener.accept().await {
        if world.lock().unwrap().down {
            continue;
        }
        let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await else {
            continue;
        };
        let (client, mut out) = tokio::sync::mpsc::unbounded_channel();
        let hello = json!({"op":"hello","hubProtocol":workspacer_kernel::HUB_PROTOCOL});
        let _ = socket.send(Message::Text(hello.to_string())).await;
        world.lock().unwrap().client = Some(client.clone());
        loop {
            tokio::select! {
                message = socket.next() => match message {
                    Some(Ok(Message::Text(text))) => {
                        let frame: Value = serde_json::from_str(&text).unwrap();
                        if frame["op"] == "call" {
                            world.lock().unwrap().called(&client, &frame);
                        }
                    }
                    Some(Ok(_)) => {}
                    _ => break,
                },
                Some(message) = out.recv() => {
                    let close = matches!(message, Message::Close(_));
                    if socket.send(message).await.is_err() || close {
                        break;
                    }
                }
            }
        }
    }
}

/// The app in front of a hub.
struct App {
    world: Arc<Mutex<World>>,
    workspace: Entity<Workspace>,
    visual: VisualTestContext,
    marks: usize,
    _runtime: tokio::runtime::Runtime,
}

impl App {
    /// The app on `world`, with `shown` open and read.
    fn on(cx: &mut TestAppContext, world: World, shown: &str) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let world = Arc::new(Mutex::new(world));
        let _entered = runtime.enter();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("ws://{}/bus", listener.local_addr().unwrap());
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        runtime.spawn(serve(listener, world.clone()));
        let config = wks_native::wire::bus::Config::new(url, None).unwrap();
        let (workspace, visual) = fixture_on(cx, Controller::start(config));
        drop(_entered);
        let mut app = Self {
            world,
            workspace,
            visual,
            marks: 0,
            _runtime: runtime,
        };
        app.until("the roster", |this| this.view.sessions.open_set().is_some());
        // A linked machine's sessions are listed after this one's, and only a
        // listed session can be selected.
        app.until("the session listed", |this| {
            this.view.sessions.roster.iter().any(|s| s.id == shown)
        });
        app.open(shown);
        app.until("the conversation", |this| !this.view.conversation.loading);
        app
    }

    fn world(&self) -> std::sync::MutexGuard<'_, World> {
        self.world.lock().unwrap()
    }

    #[track_caller]
    fn until(&mut self, what: &str, holds: impl Fn(&Workspace) -> bool) {
        let started = Instant::now();
        loop {
            self.visual
                .background_executor
                .advance_clock(Duration::from_millis(50));
            self.visual.run_until_parked();
            if self
                .workspace
                .read_with(&self.visual, |this, _| holds(this))
            {
                return;
            }
            let calls = || self.world.lock().unwrap().calls.clone();
            let late = started.elapsed() > Duration::from_secs(20);
            assert!(
                !late,
                "never: {what}; notice {:?}, asked {:?}",
                self.notice(),
                calls()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Everything the hub has said so far is on screen.
    #[track_caller]
    fn caught_up(&mut self) {
        self.marks += 1;
        let mark = format!("mark {}", self.marks);
        {
            let mut world = self.world();
            world.row("mark", "input", json!({"label":mark}));
            world.say("mark");
        }
        self.until("the hub's last word", |this| {
            let mut rows = this.view.sessions.roster.iter();
            rows.any(|s| s.id == "mark" && s.label == mark)
        });
    }

    #[track_caller]
    fn open(&mut self, session: &str) {
        // A linked machine's rows come after this machine's, and only a
        // listed session can be selected.
        self.until("its row", |this| {
            this.view.sessions.roster.iter().any(|s| s.id == session)
        });
        self.workspace.read_with(&self.visual, |this, _| {
            let select = Command::Select(session.into());
            this.controller.command(select).unwrap();
        });
        self.until("the switch", |this| this.view.is_selected(session));
    }

    /// The roster (and the conversation shown) read again, and landed.
    #[track_caller]
    fn refreshed(&mut self) {
        let world = self.world.clone();
        let reads = move || {
            let world = world.lock().unwrap();
            let calls = world.calls.iter();
            calls.filter(|call| *call == "sessions.snapshots").count()
        };
        self.until("no read on its way", |this| !this.view.sessions.loading);
        let before = reads();
        self.workspace.read_with(&self.visual, |this, _| {
            this.controller.command(Command::Refresh).unwrap();
        });
        self.until("the roster read", |_| reads() > before);
        self.caught_up();
        self.until("the roster", |this| !this.view.sessions.loading);
    }

    /// The hub says `session` is in `mode` now.
    #[track_caller]
    fn becomes(&mut self, session: &str, mode: &str) {
        self.becomes_with(session, mode, json!({}));
    }

    #[track_caller]
    fn becomes_with(&mut self, session: &str, mode: &str, extra: Value) {
        {
            let mut world = self.world();
            world.row(session, mode, extra);
            world.say(session);
        }
        self.caught_up();
    }

    /// "carry on" (or `text`) from the composer of the stopped session
    /// shown, taken by the hub, whose engine then reports `session` up.
    #[track_caller]
    fn resume(&mut self, session: &str, text: &str) {
        let held = self.held();
        send_text(&self.workspace, &mut self.visual, text);
        self.until("the hub took it", |this| {
            this.extras.resumed.len() == held + 1 && !this.composer_held()
        });
        self.becomes(session, "input");
    }

    /// A new session started with "carry on" from the New agent form, as the
    /// hub was asked for it. Its id.
    #[track_caller]
    fn start(&mut self) -> String {
        self.world().started = None;
        self.visual.update(|window, cx| {
            self.workspace.update(cx, |this, cx| {
                this.demo = false;
                this.show_new_session(window, cx);
                this.select_project("/work/api", window, cx);
                this.prompt
                    .update(cx, |input, cx| input.set_value("carry on", window, cx));
                this.create(window, cx);
            });
        });
        let world = self.world.clone();
        self.until("the launch", |_| world.lock().unwrap().started.is_some());
        let started = self.world().started.clone();
        started.unwrap()
    }

    /// The CLI of `session` exited, and the engine forgot what it echoed.
    #[track_caller]
    fn exits(&mut self, session: &str, extra: Value) {
        self.world().talks.remove(session);
        self.becomes_with(session, "stopped", extra);
    }

    fn status(&self, session: &str) -> String {
        self.workspace.read_with(&self.visual, |this, _| {
            let mut rows = this.view.sessions.roster.iter();
            let row = rows.find(|s| s.id == *session).unwrap();
            this.status_of(row, this.palette()).0.to_owned()
        })
    }

    /// The agent read the message numbered `ix` by id and answered it.
    fn answers(&self, session: &str, ix: usize) {
        let mut world = self.world();
        let id = world.ids[ix].clone();
        world.transcripts.get_mut(session).unwrap().insert(id);
        let reply = json!({"kind":"assistant_text","text":"On it."});
        world.talks.get_mut(session).unwrap().push(reply);
    }

    fn hold(&self, call: &str) {
        self.world().held.insert(call.into());
    }

    /// Answer what waits on `call`, and hold it no longer.
    fn let_go(&self, call: &str) {
        let mut world = self.world();
        world.held.remove(call);
        for (key, client, reply) in std::mem::take(&mut world.waiting) {
            if key == call {
                let _ = client.as_ref().unwrap().send(reply);
            } else {
                world.waiting.push((key, client, reply));
            }
        }
    }

    #[track_caller]
    fn until_asked(&mut self, call: &str, times: usize) {
        let world = self.world.clone();
        self.until(call, move |_| {
            let world = world.lock().unwrap();
            world.waiting.iter().filter(|(key, ..)| key == call).count() >= times
        });
    }

    /// The connection goes, and the hub cannot be reached until [`Self::back`].
    #[track_caller]
    fn drops(&mut self) {
        {
            let mut world = self.world();
            world.down = true;
            let client = world.client.take().unwrap();
            let _ = client.send(Message::Close(None));
        }
        self.until("the disconnect", |this| !this.view.shell.connected);
    }

    #[track_caller]
    fn back(&mut self) {
        self.world().down = false;
        self.until("the reconnect", |this| this.view.shell.connected);
    }

    /// Messages whose fate is not known yet.
    fn held(&self) -> usize {
        self.workspace
            .read_with(&self.visual, |this, _| this.extras.resumed.len())
    }

    #[track_caller]
    fn settled(&mut self) {
        self.until("what became of it", |this| this.extras.resumed.is_empty());
    }

    /// What waits in `session`'s composer.
    fn draft(&self, session: &str) -> String {
        self.workspace.read_with(&self.visual, |this, cx| {
            if this.view.is_selected(session) {
                this.composer.read(cx).value().to_string()
            } else {
                this.drafts.get(session).cloned().unwrap_or_default()
            }
        })
    }

    fn notice(&self) -> String {
        notice(&self.workspace, &self.visual)
    }

    /// Nothing is concluded yet: no text back, no word of it.
    #[track_caller]
    fn undecided(&mut self, session: &str) {
        self.caught_up();
        assert_eq!(self.held(), 1);
        assert_eq!((self.draft(session), self.notice()), Default::default());
    }

    /// It was read: nothing came back, and nothing is said.
    #[track_caller]
    fn read(&mut self, session: &str) {
        self.settled();
        assert_eq!((self.draft(session), self.notice()), Default::default());
    }

    /// It came back to `session`, on screen, for the reason `why`.
    #[track_caller]
    fn returned(&mut self, session: &str, why: &str) {
        self.settled();
        assert_eq!(self.draft(session), "carry on");
        assert_eq!(self.notice(), why);
    }
}

/// `ids` stopped, whose provider's transcripts name messages; "b" runs.
fn paused_world(ids: &[&str]) -> World {
    let mut world = World::default();
    for id in ids {
        world.row(id, "stopped", json!({}));
        world.transcripts.insert((*id).into(), BTreeSet::new());
        world.linked |= id.starts_with(BOX);
        let before = [
            json!({"kind":"user_message","text":"carry on"}),
            json!({"kind":"assistant_text","text":"Done."}),
        ];
        world.talks.insert((*id).into(), before.to_vec());
    }
    world.row("b", "input", json!({}));
    world.row("mark", "input", json!({}));
    world
}

const READ_A: &str = "sessions.conversation a";

/// Its reply on screen settles it at once, while it still runs.
#[gpui::test]
fn a_reply_on_screen_settles_a_message_as_read(cx: &mut TestAppContext) {
    let mut app = App::on(cx, paused_world(&["a"]), "a");
    app.resume("a", "carry on");
    app.undecided("a");
    app.answers("a", 0);
    app.refreshed();
    app.read("a");
}

/// A delivery receipt settles it wherever it is: started or completed, not
/// queued, and not cancelled, which says the agent never took it up.
#[gpui::test]
fn only_a_receipt_of_reading_settles_a_message(cx: &mut TestAppContext) {
    for state in ["queued", "cancelled", "started", "completed"] {
        let mut app = App::on(cx, paused_world(&["a"]), "a");
        app.resume("a", "carry on");
        app.open("b");
        let id = app.world().ids[0].clone();
        let receipts = json!({"messageReceipts":[{"uuid":id,"state":state}]});
        app.becomes_with("a", "responding", receipts.clone());
        if matches!(state, "started" | "completed") {
            app.read("a");
            continue;
        }
        app.undecided("a");
        app.open("a");
        app.becomes_with("a", "stopped", receipts);
        app.returned("a", RESUME_STOPPED);
    }
}

/// The session stopped, and its transcript, read after that, does not hold
/// the message, though the engine's own log echoes it: it was not read.
#[gpui::test]
fn a_message_never_read_comes_back(cx: &mut TestAppContext) {
    let mut app = App::on(cx, paused_world(&["a"]), "a");
    app.resume("a", "carry on");
    app.hold(READ_A);
    app.becomes("a", "stopped");
    app.undecided("a");
    app.let_go(READ_A);
    app.returned("a", RESUME_STOPPED);
    app.workspace.read_with(&app.visual, |this, _| {
        assert!(this.view.sessions.pending_messages.is_empty());
    });
}

/// Resumed, left, answered, stopped, and shown again: the rows held from
/// before are no witness. Only the read begun after the stop is, and it is
/// one read, wherever the session is.
#[gpui::test]
fn a_stop_is_not_judged_by_the_rows_held_from_before_it(cx: &mut TestAppContext) {
    for read in [true, false] {
        let mut app = App::on(cx, paused_world(&["a"]), "a");
        app.resume("a", "carry on");
        app.open("b");
        app.hold(READ_A);
        if read {
            app.answers("a", 0);
        }
        app.world().calls.clear();
        app.becomes("a", "stopped");
        app.becomes("a", "stopped");
        let asked = app.world().calls.iter().filter(|c| *c == READ_A).count();
        assert_eq!(asked, 1, "one read per stop");
        app.open("a");
        app.undecided("a");
        app.let_go(READ_A);
        if read {
            app.read("a");
        } else {
            app.returned("a", RESUME_STOPPED);
        }
    }
}

/// Never opened again: the message waits in its own composer, the one on
/// screen keeps what is in it, and the notice names the session.
#[gpui::test]
fn a_message_comes_back_to_its_own_session_only(cx: &mut TestAppContext) {
    let mut app = App::on(cx, paused_world(&["a"]), "a");
    app.resume("a", "carry on");
    app.open("b");
    type_on(&app.workspace, &mut app.visual, "for b");
    app.becomes("a", "stopped");
    app.settled();
    assert_eq!(app.draft("a"), "carry on");
    assert_eq!(app.draft("b"), "for b");
    assert_eq!(app.notice(), format!("A: {RESUME_STOPPED}"));
}

/// The last rows are written after the stop is reported: what is on screen
/// then is not all there is.
#[gpui::test]
fn rows_that_land_after_the_stop_count(cx: &mut TestAppContext) {
    let mut app = App::on(cx, paused_world(&["a"]), "a");
    app.resume("a", "carry on");
    app.hold(READ_A);
    app.becomes("a", "stopped");
    app.undecided("a");
    // The read that waits was answered before the rows landed.
    {
        let mut world = app.world();
        world.waiting.clear();
        world.held.clear();
    }
    app.answers("a", 0);
    app.drops();
    app.back();
    app.read("a");
}

/// It ended while the connection was away. Back, the roster and the
/// conversation land in either order: neither is judged against rows from
/// before.
#[gpui::test]
fn a_stop_while_away_is_judged_once_back(cx: &mut TestAppContext) {
    for roster_first in [true, false] {
        for read in [true, false] {
            let mut app = App::on(cx, paused_world(&["a"]), "a");
            app.resume("a", "carry on");
            app.drops();
            if read {
                app.answers("a", 0);
            }
            app.world().row("a", "stopped", json!({}));
            let late = if roster_first {
                READ_A
            } else {
                "sessions.snapshots"
            };
            app.hold(late);
            app.back();
            app.until_asked(late, 1);
            if !read || roster_first {
                app.undecided("a");
            }
            app.let_go(late);
            if read {
                app.read("a");
            } else {
                app.returned("a", RESUME_STOPPED);
            }
        }
    }
}

/// A second resume of the same session leaves the first message followed:
/// each is settled by its own id, and the reply under the second is not
/// taken for one to the first.
#[gpui::test]
fn two_resumes_in_a_row_are_each_settled(cx: &mut TestAppContext) {
    let mut app = App::on(cx, paused_world(&["a"]), "a");
    app.resume("a", "carry on");
    app.hold(READ_A);
    app.becomes("a", "stopped");
    app.undecided("a");
    app.resume("a", "and the tests");
    assert_eq!(app.held(), 2, "neither is forgotten");
    app.answers("a", 1);
    app.let_go(READ_A);
    app.returned("a", RESUME_STOPPED);
}

/// A message the hub gave to the session that took this one's place is
/// followed there, and comes back there.
#[gpui::test]
fn a_routed_message_is_judged_where_it_went(cx: &mut TestAppContext) {
    for read in [true, false] {
        let mut world = paused_world(&["m", "n"]);
        for id in ["m", "n"] {
            world.row(id, "stopped", json!({"isWakeTarget":true}));
        }
        world.successors.insert("m".into(), "n".into());
        world.talks.remove("n");
        let mut app = App::on(cx, world, "m");
        send_text(&app.workspace, &mut app.visual, "carry on");
        app.until("the way there", |this| this.view.is_selected("n"));
        app.becomes("n", "input");
        assert_eq!(app.held(), 1);
        if read {
            app.answers("n", 0);
        }
        app.becomes("n", "stopped");
        app.settled();
        assert_eq!(app.draft("m"), "", "never the one written to");
        assert_eq!(app.draft("n"), if read { "" } else { "carry on" });
        if !read {
            assert_eq!(app.notice(), RESUME_STOPPED);
        }
    }
}

/// A hub, engine or provider without message ids cannot prove anything
/// absent: the words come back, and nobody is told they were not read.
#[gpui::test]
fn without_ids_nothing_is_called_unread(cx: &mut TestAppContext) {
    for provider in ["claude", "codex"] {
        let mut world = paused_world(&["a"]);
        world.row("a", "stopped", json!({"provider":provider}));
        world.transcripts.clear();
        let mut app = App::on(cx, world, "a");
        app.resume("a", "carry on");
        app.becomes_with("a", "stopped", json!({"provider":provider}));
        app.returned("a", RESUME_UNSURE);
    }
}

/// The same words sent before, under no id or another, leave no proof
/// either way.
#[gpui::test]
fn the_same_words_under_another_id_prove_nothing(cx: &mut TestAppContext) {
    let mut app = App::on(cx, paused_world(&["a"]), "a");
    app.resume("a", "carry on");
    {
        let mut world = app.world();
        let steered = json!({"kind":"user_message","text":"carry on","uuid":"cli-row"});
        world.talks.get_mut("a").unwrap().push(steered);
    }
    app.becomes("a", "stopped");
    app.returned("a", RESUME_UNSURE);
}

/// A session the hub no longer lists is over too: what it left is read, and
/// a read that keeps failing says nothing.
#[gpui::test]
fn a_session_that_left_the_roster_gives_its_message_back(cx: &mut TestAppContext) {
    let mut app = App::on(cx, paused_world(&["a"]), "a");
    app.resume("a", "carry on");
    app.world().rows.remove("a");
    // Its conversation is gone as well; one failed read may only be the
    // connection's.
    app.refreshed();
    app.refreshed();
    app.returned("a", RESUME_UNSURE);
}

/// A linked machine's session: judged by a read of its conversation there,
/// and a roster read begun before it came up never puts it back to stopped.
#[gpui::test]
fn a_linked_machines_message_is_judged_there(cx: &mut TestAppContext) {
    const A: &str = "hub:box/a";
    for read in [true, false] {
        let mut app = App::on(cx, paused_world(&[A]), A);
        let roster = "sessions.snapshots hub:box/";
        app.hold(roster);
        {
            // The link fell behind: its roster is read again.
            let event = json!({"type":"hub.peer.connected","data":{"peer":"box"}});
            let frame = json!({"op":"event","event":event});
            let client = app.world().client.clone().unwrap();
            client.send(Message::Text(frame.to_string())).unwrap();
        }
        app.until_asked(roster, 1);
        app.resume(A, "carry on");
        app.let_go(roster);
        app.undecided(A);
        app.workspace.read_with(&app.visual, |this, _| {
            let mut rows = this.view.sessions.roster.iter();
            let row = rows.find(|s| s.id == A).unwrap();
            assert!(!row.stopped(), "the older roster did not win");
        });
        if read {
            app.answers(A, 0);
        }
        app.becomes(A, "stopped");
        if read {
            app.read(A);
        } else {
            app.returned(A, RESUME_STOPPED);
        }
    }
}

/// The engine names the resume as refused, or the CLI says so under the
/// message: Ended, wherever the user is by then.
#[gpui::test]
fn a_refused_resume_is_told_from_an_unread_message(cx: &mut TestAppContext) {
    for engine_says in [true, false] {
        let mut app = App::on(cx, paused_world(&["a"]), "a");
        app.resume("a", "carry on");
        if !engine_says {
            let refusal = json!({"kind":"assistant_text","text":NO_CONVERSATION_ROW});
            let mut world = app.world();
            world.talks.get_mut("a").unwrap().push(refusal);
        }
        let refused = json!({"resumeRefused":engine_says});
        app.becomes_with("a", "stopped", refused);
        app.returned("a", crate::ui::sessions::kept::NO_CONVERSATION_FOUND);
        app.workspace.read_with(&app.visual, |this, _| {
            assert!(this.extras.no_resume.contains("a"));
        });
    }
}

/// A new session whose CLI never started gives its first message back once,
/// to its own composer, and says why, whether it is still open, the user
/// went elsewhere, or it was over before the launch was even answered.
/// Sent again, it starts as the same session.
#[gpui::test]
fn a_first_message_comes_back_when_the_start_failed(cx: &mut TestAppContext) {
    let failed = || json!({"startFailed":"error: cannot start","neverWritten":true});
    for case in ["open", "left", "at once"] {
        let mut app = App::on(cx, paused_world(&[]), "b");
        let id = if case == "at once" {
            // Its id is not known before the call: every reply waits.
            app.world().hold_launch = true;
            let id = app.start();
            app.exits(&id, failed());
            app.world().hold_launch = false;
            app.let_go("launch");
            app.until("the hub's answer", |this| !this.spawn_pending);
            id
        } else {
            let id = app.start();
            app.until("the hub took it", |this| this.extras.resumed.len() == 1);
            app.becomes(&id, "input");
            app.undecided(&id);
            if case == "left" {
                app.open("b");
            } else {
                app.world().feeds(&id);
                app.refreshed();
                app.until("its echo", |this| {
                    this.view.conversation.transcript.rows.len() == 1
                });
            }
            app.exits(&id, failed());
            id
        };
        app.settled();
        assert_eq!(app.draft(&id), "carry on", "{case}");
        let why = "Claude couldn’t start: error: cannot start";
        assert!(app.notice().contains(why), "{case}: {}", app.notice());
        assert_eq!(app.status(&id), "Couldn’t start", "{case}");
        if case != "left" {
            // Not both in the composer and in the conversation.
            app.until("the echo gone", |this| {
                this.view.conversation.transcript.rows.is_empty()
            });
        }
        app.open("b");
        app.open(&id);
        app.refreshed();
        assert_eq!(app.draft(&id), "carry on", "{case}");
        app.workspace.read_with(&app.visual, |this, _| {
            let hint = this.composer_idle_label(None, true);
            assert_eq!(hint, format!("{why} · sending tries again"));
            let rows = &this.view.conversation.transcript.rows;
            assert!(rows.is_empty(), "nothing was said in it");
            assert!(this.view.sessions.pending_messages.is_empty());
        });
        app.resume(&id, "carry on");
        app.answers(&id, 1);
        app.refreshed();
        app.settled();
        assert_eq!(app.draft(&id), "", "{case}");
        let world = app.world();
        let calls = world.calls.iter();
        let launches = calls.filter(|call| call.starts_with("launch.spawn"));
        assert_eq!(launches.count(), 2, "{case}");
        assert_ne!(world.ids[0], world.ids[1], "{case}");
    }
}

/// An engine that does not say a start failed: only what the CLI wrote
/// tells whether it took the first message. One it did never comes back.
#[gpui::test]
fn a_first_message_the_agent_recorded_does_not_come_back(cx: &mut TestAppContext) {
    for recorded in [true, false] {
        let mut app = App::on(cx, paused_world(&[]), "b");
        let id = app.start();
        app.until("the hub took it", |this| this.extras.resumed.len() == 1);
        app.becomes(&id, "input");
        app.open("b");
        if recorded {
            let mut world = app.world();
            let uuid = world.ids[0].clone();
            world.transcripts.get_mut(&id).unwrap().insert(uuid);
        }
        app.exits(&id, json!({}));
        app.settled();
        let back = if recorded { "" } else { "carry on" };
        assert_eq!(app.draft(&id), back, "recorded: {recorded}");
        assert_eq!(app.notice().contains(RESUME_STOPPED), !recorded);
    }
}

/// `view`, in which the controller settled resume `number` of `session`.
pub(super) fn settled(view: &View, number: u64, session: &str, fate: Fate) -> View {
    let mut view = view.clone();
    let session = session.into();
    view.sessions.resumes_settled.push_back(Settled {
        number,
        session,
        fate,
    });
    view
}

fn composer(workspace: &Entity<Workspace>, visual: &VisualTestContext) -> String {
    workspace.read_with(visual, |this, cx| {
        this.composer.read(cx).value().to_string()
    })
}

fn notice(workspace: &Entity<Workspace>, visual: &VisualTestContext) -> String {
    workspace.read_with(visual, |this, _| this.extras.notice.clone())
}

/// A resume that carried only an attachment, a quote or a reference gives
/// it back like words: when its session stopped, and when the hub took the
/// resume but not its message.
#[gpui::test]
fn what_a_message_without_words_carried_comes_back(cx: &mut TestAppContext) {
    for unsent in [false, true] {
        for part in ["attachment", "quote"] {
            let (workspace, mut visual, _commands, _updates) = fixture(cx);
            let mut view = fleet(vec![session("a", "stopped")], "a");
            read_conversation(&mut view, &[]);
            show(&workspace, &mut visual, view.clone());
            workspace.update(&mut visual, |this, _| {
                if part == "quote" {
                    this.extras.quotes.insert("a".into(), vec!["this".into()]);
                } else {
                    let file = ("plan.pdf".into(), "/remote/plan.pdf".into());
                    this.extras.attachments.insert("a".into(), vec![file]);
                }
            });
            send_text(&workspace, &mut visual, "");
            let mut answered = taken(&view, 1, "a");
            let row = &mut Arc::make_mut(&mut answered.sessions.roster)[0];
            row.mode = Some("input".into());
            if unsent {
                let receipt = answered.launch.spawn_receipt.as_mut().unwrap();
                receipt.unsent_message = Some("[File: /remote/plan.pdf]".into());
            }
            show(&workspace, &mut visual, answered.clone());
            let held = |this: &Workspace| {
                let files = this.extras.attachments.get("a").map_or(0, Vec::len);
                files + this.extras.quotes.get("a").map_or(0, Vec::len)
            };
            if !unsent {
                workspace.read_with(&visual, |this, _| assert_eq!(held(this), 0, "sent"));
                let answered = settled(&answered, 1, "a", Fate::Unread);
                show(&workspace, &mut visual, answered);
                assert_eq!(notice(&workspace, &visual), RESUME_STOPPED);
            }
            workspace.read_with(&visual, |this, _| {
                assert_eq!(held(this), 1, "{part}, unsent {unsent}");
            });
            assert_eq!(composer(&workspace, &visual), "", "{part}: not as markers");
        }
    }
    let mut sent = SentDraft::default();
    let link = wks_native::workspace::references::Choice::pull_request(&Default::default());
    sent.refs.push(link);
    assert!(!sent.is_empty() && SentDraft::default().is_empty());
}

/// A message the hub routed to the session that took this one's place, which
/// has ended: the notice names that one and opens it, ready to be resumed.
/// From a hub that does not say, it reads as before.
#[gpui::test]
fn a_refusal_from_a_successor_leads_to_it(cx: &mut TestAppContext) {
    for says in [true, false] {
        let (workspace, mut visual, mut commands, _updates) = fixture(cx);
        visual.simulate_resize(size(px(1200.), px(800.)));
        let mut view = paused_by_closing("m");
        Arc::make_mut(&mut view.sessions.roster)[3].mode = Some("stopped".into());
        show(&workspace, &mut visual, view.clone());
        send_text(&workspace, &mut visual, "carry on");
        let mut answer = refused(&view, 1, "m", "carry on", ENDED);
        let receipt = answer.sessions.receipt.as_mut().unwrap();
        receipt.refusal = Some(wks_native::kernel::refusal::ENDED.into());
        receipt.delivered.went_to = says.then(|| "n".into());
        show(&workspace, &mut visual, answer);
        let (_, creates) = sent(&mut commands);
        assert!(creates.is_empty(), "never resumed from here");
        assert_eq!(composer(&workspace, &visual), "carry on", "draft kept");
        if !says {
            let expected = crate::ui::sessions::kept::RESUME_FROM_HISTORY;
            assert_eq!(notice(&workspace, &visual), expected);
            assert!(visual.debug_bounds("notice-open-session").is_none());
            continue;
        }
        let said = notice(&workspace, &visual);
        assert!(said.starts_with("N took this one's place"), "{said}");
        click(&mut visual, "notice-open-session");
        let opened = std::iter::from_fn(|| commands.try_effect().ok())
            .any(|c| matches!(c, Command::Select(id) if id == "n"));
        assert!(opened);
        workspace.read_with(&visual, |this, _| {
            assert_eq!(this.extras.resume_open.as_deref(), Some("n"));
            assert_eq!(this.extras.notice, "");
        });
    }
}

/// A plain session whose message went elsewhere is not resumed in its place.
#[gpui::test]
fn a_message_refused_elsewhere_resumes_nothing_here(cx: &mut TestAppContext) {
    let (workspace, mut visual, mut commands, _updates) = fixture(cx);
    let mut view = fleet(vec![session("a", "stopped")], "a");
    view.sessions.set_open(Some(open_set(&["a"], &["a"])));
    read_conversation(&mut view, &["Done."]);
    show(&workspace, &mut visual, view.clone());
    send_text(&workspace, &mut visual, "carry on");
    let mut answer = refused(&view, 1, "a", "carry on", ENDED);
    let receipt = answer.sessions.receipt.as_mut().unwrap();
    receipt.delivered.went_to = Some("gone".into());
    show(&workspace, &mut visual, answer);
    assert!(sent(&mut commands).1.is_empty());
    let said = notice(&workspace, &visual);
    assert!(said.starts_with("The session that took"), "{said}");
    assert_eq!(composer(&workspace, &visual), "carry on");
}

/// Picking a command that only begins like the one on its way replaces that
/// draft: once the hub has it, the picked command stays whole. Picking the
/// same one adds only a space, and leaves nothing to send again.
#[gpui::test]
fn a_command_picked_over_a_waiting_draft_is_not_an_addition(cx: &mut TestAppContext) {
    for (picked, left) in [("/review-all", "/review-all "), ("/review", "")] {
        let (workspace, mut visual, _commands, _updates) = fixture(cx);
        let view = fleet(vec![session("a", "input")], "a");
        show(&workspace, &mut visual, view.clone());
        type_on(&workspace, &mut visual, "/review");
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.send(&SendMessage, window, cx))
        });
        visual.run_until_parked();
        assert_eq!(composer(&workspace, &visual), "/review", "waiting");
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let command = wks_native::sessions::slash_commands::SlashCommand {
                    insert: picked.into(),
                    ..Default::default()
                };
                this.slash_insert(&command, window, cx);
            })
        });
        visual.run_until_parked();
        let mut answer = refused(&view, 1, "a", "/review", "");
        answer.sessions.receipt.as_mut().unwrap().error = None;
        show(&workspace, &mut visual, answer);
        assert_eq!(composer(&workspace, &visual), left, "{picked}");
    }
}

/// The caret left in one session's composer says nothing of what another's
/// saved draft became while it was away.
#[gpui::test]
fn a_switch_reads_no_addition_into_a_waiting_draft(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let on = |shown: &str| fleet(vec![session("a", "input"), session("b", "input")], shown);
    show(&workspace, &mut visual, on("a"));
    type_on(&workspace, &mut visual, "go");
    visual
        .update(|window, cx| workspace.update(cx, |this, cx| this.send(&SendMessage, window, cx)));
    show(&workspace, &mut visual, on("b"));
    type_on(&workspace, &mut visual, "something longer");
    workspace.update(&mut visual, |this, _| {
        this.drafts.insert("a".into(), "google it".into());
    });
    show(&workspace, &mut visual, on("a"));
    let mut answer = refused(&on("a"), 1, "a", "go", "");
    answer.sessions.receipt.as_mut().unwrap().error = None;
    show(&workspace, &mut visual, answer);
    assert_eq!(composer(&workspace, &visual), "google it");
}
