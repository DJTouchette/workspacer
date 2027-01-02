//! The main loop: keys, everything that arrives from the daemon and the hub,
//! and when the screen is drawn.
//!
//! A draw costs far more than applying one event, and with busy agents events
//! arrive in the hundreds a second. So everything queued is applied together,
//! and the screen is drawn at most once per [`FRAME`], except for what the user
//! does and the terminal echo that answers it, which are drawn at once.

use std::io;
use std::time::Duration;

use anyhow::Result;
use crossterm::event::{Event, KeyEventKind};
use futures_util::{Stream, StreamExt};
use ratatui::backend::Backend;
use ratatui::Terminal;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::Instant;
use workspacer_kernel::events::PTY_BYTES_PREFIX;

use crate::alerts::Ring;
use crate::app::{App, AppMsg};
use crate::bus::BusEvent;
use crate::claudemon::{ConvDelta, DaemonEvent, PtyChunk, StatusLineMsg};
use crate::ui;

/// The shortest time between two draws nobody is waiting for: 30 a second.
const FRAME: Duration = Duration::from_millis(33);

/// How long queued events may be applied before the keyboard and the screen
/// get their turn again.
const FRAME_WORK: Duration = Duration::from_millis(16);

/// How long after a key terminal output counts as its echo.
const ECHO: Duration = Duration::from_millis(250);

/// Everything the loop is fed besides the keyboard.
pub struct Queues {
    pub daemon: UnboundedReceiver<DaemonEvent>,
    pub msgs: UnboundedReceiver<AppMsg>,
    pub pty: UnboundedReceiver<PtyChunk>,
    pub status: UnboundedReceiver<StatusLineMsg>,
    /// Conversation deltas: the steady-state feed for open chats, so a streamed
    /// reply arrives item by item instead of provoking a full refetch per nudge.
    pub conv: UnboundedReceiver<ConvDelta>,
    /// Live agent view over the bus (snapshots + statusline + terminals).
    pub bus: Option<UnboundedReceiver<BusEvent>>,
}

/// One event from any of the [`Queues`].
enum Queued {
    Daemon(DaemonEvent),
    Msg(AppMsg),
    Pty(PtyChunk),
    Status(StatusLineMsg),
    Conv(ConvDelta),
    Bus(BusEvent),
}

impl Queues {
    /// Wait for the next event; `None` once the daemon's feed is gone.
    async fn next(&mut self) -> Option<Queued> {
        tokio::select! {
            ev = self.daemon.recv() => ev.map(Queued::Daemon),
            Some(msg) = self.msgs.recv() => Some(Queued::Msg(msg)),
            Some(chunk) = self.pty.recv() => Some(Queued::Pty(chunk)),
            Some(line) = self.status.recv() => Some(Queued::Status(line)),
            Some(delta) = self.conv.recv() => Some(Queued::Conv(delta)),
            Some(ev) = async {
                match self.bus.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => Some(Queued::Bus(ev)),
        }
    }

    /// The oldest event waiting in each queue: one apiece, so that a flood in
    /// one does not hold up the others.
    fn waiting(&mut self) -> impl Iterator<Item = Queued> {
        [
            self.daemon.try_recv().ok().map(Queued::Daemon),
            self.msgs.try_recv().ok().map(Queued::Msg),
            self.pty.try_recv().ok().map(Queued::Pty),
            self.status.try_recv().ok().map(Queued::Status),
            self.conv.try_recv().ok().map(Queued::Conv),
            self.bus
                .as_mut()
                .and_then(|rx| rx.try_recv().ok())
                .map(Queued::Bus),
        ]
        .into_iter()
        .flatten()
    }

    /// Apply everything that is waiting, for at most [`FRAME_WORK`]: a program
    /// printing quickly must not keep the loop from the keyboard.
    fn drain(&mut self, app: &mut App, frames: &mut Frames) {
        let started = std::time::Instant::now();
        while started.elapsed() < FRAME_WORK {
            let mut none = true;
            for event in self.waiting() {
                none = false;
                event.apply(app, frames);
            }
            if none {
                break;
            }
        }
    }
}

impl Queued {
    fn apply(self, app: &mut App, frames: &mut Frames) {
        match &self {
            Queued::Pty(_) => frames.output(),
            Queued::Bus(ev) if ev.topic.starts_with(PTY_BYTES_PREFIX) => frames.output(),
            _ => frames.changed(),
        }
        match self {
            Queued::Daemon(DaemonEvent::Connected) => app.on_connected(),
            Queued::Daemon(DaemonEvent::Disconnected) => app.on_disconnected(),
            Queued::Daemon(DaemonEvent::Changed) => app.on_changed(),
            Queued::Msg(msg) => app.apply_msg(msg),
            Queued::Pty(chunk) => app.feed_pty(chunk),
            Queued::Status(line) => app.apply_status_line(line.session_id, line.status_line),
            Queued::Conv(delta) => app.apply_msg(AppMsg::ConvDelta(Box::new(delta))),
            Queued::Bus(ev) => app.apply_bus_event(ev),
        }
    }
}

/// Whether the screen is out of date, and when it may be drawn.
#[derive(Default)]
struct Frames {
    drawn: Option<Instant>,
    stale: bool,
    at_once: bool,
    typed: Option<Instant>,
}

impl Frames {
    /// Something on screen may have changed.
    fn changed(&mut self) {
        self.stale = true;
    }

    /// The user did something, and is watching for it.
    fn input(&mut self) {
        self.stale = true;
        self.at_once = true;
        self.typed = Some(Instant::now());
    }

    /// A terminal printed: the echo of a key just typed, or more output.
    fn output(&mut self) {
        self.stale = true;
        self.at_once |= self.typed.is_some_and(|typed| typed.elapsed() < ECHO);
    }

    /// When to draw next; `None` while the screen is up to date.
    fn due(&self) -> Option<Instant> {
        let at = match self.drawn {
            Some(drawn) if !self.at_once => drawn + FRAME,
            _ => Instant::now(),
        };
        self.stale.then_some(at)
    }

    fn draw<B: Backend>(&mut self, terminal: &mut Terminal<B>, app: &mut App) -> io::Result<()> {
        if self.due().is_some_and(|due| due <= Instant::now()) {
            terminal.draw(|f| ui::render(f, app))?;
            *self = Frames {
                drawn: Some(Instant::now()),
                typed: self.typed,
                ..Frames::default()
            };
        }
        // The renderer learns the pane size; push any pending PTY resize now.
        app.flush_term_resize();
        Ok(())
    }
}

/// Run `app` until the user quits, the keyboard closes or the daemon's feed ends.
pub async fn run<B: Backend>(
    terminal: &mut Terminal<B>,
    app: &mut App,
    mut keys: impl Stream<Item = io::Result<Event>> + Unpin,
    mut queues: Queues,
    mut ring: impl FnMut(Ring),
) -> Result<()> {
    // A steady tick so toasts expire and the "working…" indicator stays live
    // even when no events arrive.
    let mut tick = tokio::time::interval(Duration::from_millis(1000));
    let mut frames = Frames::default();
    frames.changed();

    loop {
        frames.draw(terminal, app)?;
        app.rings.drain(..).for_each(&mut ring);
        if app.should_quit {
            break;
        }
        let due = frames.due();
        tokio::select! {
            // In this order: a key never waits behind a flood of events.
            biased;
            ev = keys.next() => {
                match ev {
                    Some(Ok(Event::Key(key))) if key.kind == KeyEventKind::Press => {
                        app.presence.typed();
                        app.handle_key(key);
                    }
                    Some(Ok(Event::Paste(text))) => {
                        app.presence.typed();
                        app.handle_paste(&text);
                    }
                    Some(Ok(Event::FocusGained)) => app.presence.focus(true),
                    Some(Ok(Event::FocusLost)) => app.presence.focus(false),
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => break,
                }
                frames.input();
                // Before anything that is queued.
                frames.draw(terminal, app)?;
                if app.should_quit {
                    break;
                }
            },
            _ = tokio::time::sleep_until(due.unwrap_or_else(Instant::now)), if due.is_some() => {}
            // The steady tick also re-reads the runs overlay's artifacts, so a
            // live workflow's progress advances without the renderer touching disk.
            _ = tick.tick() => {
                app.refresh_runs();
                app.ask_changed_files(false);
                frames.changed();
            }
            event = queues.next() => match event {
                Some(event) => event.apply(app, &mut frames),
                None => break,
            },
        }
        queues.drain(app, &mut frames);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent};
    use ratatui::backend::{ClearType, TestBackend, WindowSize};
    use ratatui::buffer::Cell;
    use ratatui::layout::{Position, Size};
    use std::cell::RefCell;
    use std::rc::Rc;
    use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

    /// A screen that keeps what each draw left on it, and when.
    #[derive(Clone)]
    struct Screen {
        inner: Rc<RefCell<TestBackend>>,
        draws: Rc<RefCell<Vec<(Instant, String)>>>,
    }

    impl Backend for Screen {
        fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
        where
            I: Iterator<Item = (u16, u16, &'a Cell)>,
        {
            self.inner.borrow_mut().draw(content)
        }
        fn hide_cursor(&mut self) -> io::Result<()> {
            Ok(())
        }
        fn show_cursor(&mut self) -> io::Result<()> {
            Ok(())
        }
        fn get_cursor_position(&mut self) -> io::Result<Position> {
            self.inner.borrow_mut().get_cursor_position()
        }
        fn set_cursor_position<P: Into<Position>>(&mut self, at: P) -> io::Result<()> {
            self.inner.borrow_mut().set_cursor_position(at)
        }
        fn clear(&mut self) -> io::Result<()> {
            self.inner.borrow_mut().clear()
        }
        fn clear_region(&mut self, region: ClearType) -> io::Result<()> {
            self.inner.borrow_mut().clear_region(region)
        }
        fn size(&self) -> io::Result<Size> {
            self.inner.borrow().size()
        }
        fn window_size(&mut self) -> io::Result<WindowSize> {
            self.inner.borrow_mut().window_size()
        }
        /// The last thing ratatui does in a draw.
        fn flush(&mut self) -> io::Result<()> {
            let text = self.inner.borrow().to_string();
            self.draws.borrow_mut().push((Instant::now(), text));
            Ok(())
        }
    }

    /// The loop, running beside the test on its paused clock: nothing takes
    /// any time but what the test waits for.
    struct Running {
        keys: UnboundedSender<io::Result<Event>>,
        daemon: UnboundedSender<DaemonEvent>,
        msgs: UnboundedSender<AppMsg>,
        pty: UnboundedSender<PtyChunk>,
        _rest: Box<dyn std::any::Any>,
        draws: Rc<RefCell<Vec<(Instant, String)>>>,
        rings: Rc<RefCell<Vec<Ring>>>,
        ended: tokio::task::JoinHandle<Result<()>>,
    }

    impl Running {
        fn start() -> Self {
            let (msg_tx, msgs) = unbounded_channel();
            let (pty_tx, pty) = unbounded_channel();
            let (daemon_tx, daemon) = unbounded_channel();
            let (status_tx, status) = unbounded_channel();
            let (conv_tx, conv) = unbounded_channel();
            let (keys, keys_rx) = unbounded_channel();
            let mut app = App::new(
                crate::claudemon::Claudemon::new("http://127.0.0.1:59999".into()),
                Vec::new(),
                Vec::new(),
                crate::config::Config::default(),
                msg_tx.clone(),
                pty_tx.clone(),
            );
            let screen = Screen {
                inner: Rc::new(RefCell::new(TestBackend::new(100, 30))),
                draws: Rc::default(),
            };
            let draws = screen.draws.clone();
            let rings: Rc<RefCell<Vec<Ring>>> = Rc::default();
            let heard = rings.clone();
            let queues = Queues {
                daemon,
                msgs,
                pty,
                status,
                conv,
                bus: None,
            };
            let ended = tokio::task::spawn_local(async move {
                let mut terminal = Terminal::new(screen)?;
                let keys = futures_util::stream::unfold(keys_rx, |mut rx| async move {
                    rx.recv().await.map(|ev| (ev, rx))
                });
                run(&mut terminal, &mut app, Box::pin(keys), queues, |rung| {
                    heard.borrow_mut().push(rung)
                })
                .await
            });
            Running {
                keys,
                daemon: daemon_tx,
                msgs: msg_tx,
                pty: pty_tx,
                _rest: Box::new((status_tx, conv_tx)),
                draws,
                rings,
                ended,
            }
        }

        fn draws(&self) -> usize {
            self.draws.borrow().len()
        }

        fn shown(&self) -> String {
            self.draws.borrow().last().unwrap().1.clone()
        }

        fn toast(&self, text: String) {
            self.msgs.send(AppMsg::Toast(text)).unwrap();
        }

        fn key(&self, code: KeyCode) {
            self.keys
                .send(Ok(Event::Key(KeyEvent::from(code))))
                .unwrap();
        }

        fn print(&self) {
            let chunk = PtyChunk {
                session_id: "s".into(),
                bytes: b"x".to_vec(),
            };
            self.pty.send(chunk).unwrap();
        }
    }

    async fn ms(ms: u64) {
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }

    fn on_a_paused_clock(test: impl std::future::Future<Output = ()>) {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| crate::testenv::isolate_config_home("event-loop"));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        tokio::task::LocalSet::new().block_on(&rt, async {
            tokio::time::pause();
            test.await;
        });
    }

    #[test]
    fn a_stream_of_events_is_drawn_thirty_times_a_second_and_its_last_one_is_shown() {
        on_a_paused_clock(async {
            let app = Running::start();
            ms(500).await;
            let (before, started) = (app.draws(), Instant::now());
            for n in 0..500 {
                app.toast(format!("note {n}."));
                ms(2).await;
            }
            let rate = (app.draws() - before) as f64 / started.elapsed().as_secs_f64();
            assert!((25.0..=32.0).contains(&rate), "{rate} draws a second");
            // Nothing else happens: the screen still catches up with the end.
            ms(40).await;
            assert!(app.shown().contains("note 499."), "{}", app.shown());
            let settled = app.draws();
            ms(400).await;
            assert!(app.draws() <= settled + 1, "only the tick draws now");
        });
    }

    #[test]
    fn a_session_that_asks_rings_unless_the_user_is_there() {
        on_a_paused_clock(async {
            let app = Running::start();
            let list = |modes: [&str; 2]| {
                let row =
                    |id, mode| serde_json::json!({"session_id": id, "cwd": "/w/api", "mode": mode});
                let rows = serde_json::json!([row("a", modes[0]), row("b", modes[1])]);
                let list = serde_json::from_value(rows).unwrap();
                app.msgs.send(AppMsg::Agents(list)).unwrap();
            };
            let rang = || {
                let rings = app.rings.borrow_mut().drain(..).collect::<Vec<_>>();
                rings.into_iter().map(|r| r.notify).collect::<Vec<_>>()
            };
            app.keys.send(Ok(Event::FocusLost)).unwrap();
            // What it was like already is not news.
            list(["approval", "responding"]);
            ms(100).await;
            assert_eq!(rang(), []);
            // Two at once, before anything is drawn: neither is lost.
            list(["responding", "approval"]);
            list(["input", "approval"]);
            ms(100).await;
            assert_eq!(
                rang(),
                [
                    Some("Approval needed: /w/api".into()),
                    Some("Work completed: /w/api".into())
                ]
            );
            assert!(app.shown().contains("Work completed: /w/api"));

            // The user is back, but not at that session: no desktop notice.
            app.keys.send(Ok(Event::FocusGained)).unwrap();
            list(["responding", "approval"]);
            list(["approval", "approval"]);
            ms(100).await;
            assert_eq!(rang(), [None]);
        });
    }

    #[test]
    fn everything_waiting_is_applied_before_one_draw() {
        on_a_paused_clock(async {
            let app = Running::start();
            ms(500).await;
            let before = app.draws();
            for n in 0..50 {
                app.toast(format!("note {n}."));
                app.print();
                app.daemon.send(DaemonEvent::Disconnected).unwrap();
            }
            ms(40).await;
            // Two if applying them was cut off by the time limit.
            assert!(app.draws() <= before + 2, "{} draws", app.draws() - before);
            assert!(app.shown().contains("note 49."), "{}", app.shown());
        });
    }

    #[test]
    fn a_key_or_a_resize_is_drawn_at_once_and_so_is_its_echo() {
        on_a_paused_clock(async {
            let app = Running::start();
            ms(500).await;
            app.toast("drawn just now".into());
            ms(1).await;
            let before = app.draws();
            app.print();
            ms(1).await;
            assert_eq!(app.draws(), before, "output nobody typed for waits");
            app.key(KeyCode::Char('?'));
            ms(1).await;
            assert_eq!(app.draws(), before + 1, "the key");
            app.print();
            ms(1).await;
            assert_eq!(app.draws(), before + 2, "its echo");
            app.toast("something else".into());
            ms(1).await;
            assert_eq!(app.draws(), before + 2, "which is not everything");
            app.keys.send(Ok(Event::Resize(90, 30))).unwrap();
            ms(1).await;
            assert_eq!(app.draws(), before + 3, "a resize");
        });
    }

    #[test]
    fn a_paste_is_one_event_drawn_at_once() {
        on_a_paused_clock(async {
            let app = Running::start();
            ms(500).await;
            app.key(KeyCode::Char(':'));
            ms(1).await;
            let before = app.draws();
            let paste = Event::Paste("q\rpasted".into());
            app.keys.send(Ok(paste)).unwrap();
            ms(1).await;
            assert_eq!(app.draws(), before + 1);
            assert!(app.shown().contains(":q pasted"), "{}", app.shown());
            assert!(!app.ended.is_finished());
        });
    }

    #[test]
    fn a_flood_leaves_room_for_the_keyboard() {
        on_a_paused_clock(async {
            let app = Running::start();
            ms(500).await;
            // More output than one turn of the loop may apply, always.
            let pty = app.pty.clone();
            let flood = tokio::task::spawn_local(async move {
                loop {
                    for _ in 0..200_000 {
                        let chunk = PtyChunk {
                            session_id: "s".into(),
                            bytes: Vec::new(),
                        };
                        let _ = pty.send(chunk);
                    }
                    tokio::task::yield_now().await;
                }
            });
            app.key(KeyCode::Char('q'));
            let started = std::time::Instant::now();
            while !app.ended.is_finished() {
                assert!(started.elapsed() < Duration::from_secs(20), "stuck");
                app.key(KeyCode::Char('q'));
                tokio::task::yield_now().await;
            }
            flood.abort();
        });
    }
}
