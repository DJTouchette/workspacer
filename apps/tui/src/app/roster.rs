//! Reading the agent list from claudemon, however often it changes.
//!
//! Every daemon event and every bus snapshot says "the list changed", many
//! times a second with busy agents, and each read is the whole list. So the
//! reads are paced: one at a time, about [`READ_GAP`] apart, and always one
//! more after the last change. What the user does is read back at once.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{oneshot, Notify};
use tokio::time::Instant;

use crate::claudemon::Claudemon;
use crate::types::Agent;

use super::AppMsg;

/// The shortest time between the starts of two reads made for changes.
pub(super) const READ_GAP: Duration = Duration::from_millis(500);
/// The longest gap between tries while the reads fail and nothing else asks.
const RETRY_GAP_MAX: Duration = Duration::from_secs(8);
/// A read that has not answered by now is given up and tried again.
const READ_LIMIT: Duration = Duration::from_secs(10);
/// The same, once the user or a reconnect is waiting for a newer one.
const READ_LIMIT_ASKED: Duration = Duration::from_secs(2);

#[derive(Default)]
struct State {
    /// A task is reading, or waiting to.
    running: bool,
    /// Something changed since the last read started, or that read failed.
    wanted: bool,
    /// The next read does not wait for the gap.
    at_once: bool,
    /// Who to tell when the next read has ended.
    waiting: Vec<oneshot::Sender<()>>,
    last_start: Option<Instant>,
    /// How long after `last_start` the next read may start; longer only
    /// while reads keep failing.
    gap: Duration,
}

#[derive(Default)]
pub(crate) struct Shared {
    state: Mutex<State>,
    asked: Notify,
    /// Read stopped history too, which a hub lists apart.
    pub(super) history: std::sync::atomic::AtomicBool,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A handle on the one reader of the agent list; see [`super::App::roster`].
#[derive(Clone)]
pub(crate) struct Roster {
    pub(super) claudemon: Claudemon,
    pub(super) tx: UnboundedSender<AppMsg>,
    pub(super) shared: Arc<Shared>,
}

impl Roster {
    /// The list changed: read it soon, together with whatever else changes
    /// until then.
    pub(super) fn changed(&self) {
        self.ask(|_| {});
    }

    /// Read the list now, whatever was read before.
    pub(super) fn refresh(&self) {
        self.ask(|state| state.at_once = true);
    }

    /// Read the list now and wait for that read to end. Its `AppMsg::Agents`
    /// is queued by then, unless it failed (it is then tried again).
    pub(super) async fn read(&self) {
        let (done, ended) = oneshot::channel();
        self.ask(|state| {
            state.at_once = true;
            state.waiting.push(done);
        });
        // The sender is dropped, never used: either way the read has ended.
        let _ = ended.await;
    }

    fn ask(&self, how: impl FnOnce(&mut State)) {
        let start = {
            let mut state = self.shared.state();
            state.wanted = true;
            state.gap = READ_GAP;
            how(&mut state);
            !std::mem::replace(&mut state.running, true)
        };
        if start {
            tokio::spawn(self.clone().run());
        } else {
            self.shared.asked.notify_one();
        }
    }

    /// Read until nothing has changed since the last read that worked.
    async fn run(self) {
        while self.wait_until_due().await {
            let (started, waiting) = {
                let mut state = self.shared.state();
                state.wanted = false;
                state.at_once = false;
                let now = Instant::now();
                state.last_start = Some(now);
                (now, std::mem::take(&mut state.waiting))
            };
            match self.read_once(started).await {
                Some(list) => {
                    let _ = self.tx.send(AppMsg::Agents(list));
                }
                None => {
                    let mut state = self.shared.state();
                    if !std::mem::replace(&mut state.wanted, true) {
                        state.gap = (state.gap * 2).min(RETRY_GAP_MAX);
                    }
                }
            }
            drop(waiting);
        }
    }

    /// `false` once there is nothing to read (or nobody to tell).
    async fn wait_until_due(&self) -> bool {
        loop {
            let due = {
                let mut state = self.shared.state();
                if !state.wanted || self.tx.is_closed() {
                    state.running = false;
                    state.waiting.clear();
                    return false;
                }
                match state.last_start {
                    Some(last) if !state.at_once => last + state.gap,
                    _ => return true,
                }
            };
            tokio::select! {
                _ = tokio::time::sleep_until(due) => return true,
                _ = self.shared.asked.notified() => {}
            }
        }
    }

    /// One read; `None` when it failed or took too long.
    async fn read_once(&self, started: Instant) -> Option<Vec<Agent>> {
        let history = &self.shared.history;
        let read = self
            .claudemon
            .list(history.load(std::sync::atomic::Ordering::Relaxed));
        tokio::pin!(read);
        let mut limit = READ_LIMIT;
        loop {
            tokio::select! {
                list = &mut read => return list.ok(),
                _ = tokio::time::sleep_until(started + limit) => return None,
                _ = self.shared.asked.notified() => {
                    if self.shared.state().at_once {
                        limit = READ_LIMIT_ASKED;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

    /// What the fake daemon does with one `GET /sessions`.
    #[derive(Clone, Copy, PartialEq)]
    enum Answer {
        Ok,
        Slow,
        Fail,
        CutShort,
        Hang,
    }

    struct Daemon {
        reads: AtomicUsize,
        open: AtomicUsize,
        most_open: AtomicUsize,
        /// The version of the list it holds, which is what a read returns.
        version: AtomicUsize,
        answer: Mutex<Answer>,
    }

    impl Daemon {
        fn reads(&self) -> usize {
            self.reads.load(Ordering::SeqCst)
        }
        fn answers(&self, answer: Answer) {
            *self.answer.lock().unwrap() = answer;
        }
        fn change(&self) -> usize {
            self.version.fetch_add(1, Ordering::SeqCst) + 1
        }
    }

    async fn daemon() -> (Roster, UnboundedReceiver<AppMsg>, Arc<Daemon>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let daemon = Arc::new(Daemon {
            reads: AtomicUsize::new(0),
            open: AtomicUsize::new(0),
            most_open: AtomicUsize::new(0),
            version: AtomicUsize::new(0),
            answer: Mutex::new(Answer::Ok),
        });
        let served = daemon.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let daemon = served.clone();
                tokio::spawn(async move {
                    let mut request = [0; 1024];
                    let _ = stream.read(&mut request).await;
                    daemon.reads.fetch_add(1, Ordering::SeqCst);
                    let open = daemon.open.fetch_add(1, Ordering::SeqCst) + 1;
                    daemon.most_open.fetch_max(open, Ordering::SeqCst);
                    let version = daemon.version.load(Ordering::SeqCst);
                    let answer = *daemon.answer.lock().unwrap();
                    let list = format!(r#"[{{"session_id":"v{version}","mode":"input"}}]"#);
                    let reply = match answer {
                        Answer::Fail => "HTTP/1.1 500 No\r\n\r\n".to_string(),
                        Answer::CutShort => format!("HTTP/1.1 200 OK\r\n\r\n{}", &list[..9]),
                        _ => format!("HTTP/1.1 200 OK\r\n\r\n{list}"),
                    };
                    match answer {
                        Answer::Slow => tokio::time::sleep(Duration::from_millis(700)).await,
                        // Until the client gives up.
                        Answer::Hang => {
                            let _ = stream.read(&mut request).await;
                        }
                        _ => {}
                    }
                    let _ = stream.write_all(reply.as_bytes()).await;
                    daemon.open.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        let (tx, rx) = unbounded_channel();
        let roster = Roster {
            claudemon: Claudemon::new(base),
            tx,
            shared: Arc::default(),
        };
        (roster, rx, daemon)
    }

    /// The version the next list holds.
    async fn next(rx: &mut UnboundedReceiver<AppMsg>, within: Duration) -> Option<usize> {
        match tokio::time::timeout(within, rx.recv()).await.ok()?? {
            AppMsg::Agents(list) => Some(
                list[0]
                    .session_id
                    .as_str()
                    .trim_start_matches('v')
                    .parse()
                    .unwrap(),
            ),
            _ => panic!("only lists are read here"),
        }
    }

    const SOON: Duration = Duration::from_millis(300);
    const LATER: Duration = Duration::from_secs(4);

    #[tokio::test]
    async fn a_burst_of_changes_is_read_once_now_and_once_after() {
        let (roster, mut rx, daemon) = daemon().await;
        let started = Instant::now();
        roster.changed();
        assert_eq!(next(&mut rx, LATER).await, Some(0));
        let mut last = 0;
        for _ in 0..100 {
            last = daemon.change();
            roster.changed();
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        while next(&mut rx, LATER).await.expect("the last change is read") != last {}
        let allowed = 2 + started.elapsed().as_millis() / READ_GAP.as_millis();
        assert!(daemon.reads() as u128 <= allowed, "{}", daemon.reads());
        assert_eq!(next(&mut rx, Duration::from_millis(800)).await, None);
        // …and the reader starts again after having had nothing to do.
        last = daemon.change();
        roster.changed();
        assert_eq!(next(&mut rx, LATER).await, Some(last));
    }

    #[tokio::test]
    async fn a_change_during_a_slow_read_is_read_after_it_and_never_beside_it() {
        let (roster, mut rx, daemon) = daemon().await;
        daemon.answers(Answer::Slow);
        roster.changed();
        while daemon.reads() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        daemon.change();
        for _ in 0..50 {
            roster.changed();
            roster.refresh();
        }
        assert_eq!(next(&mut rx, LATER).await, Some(0));
        assert_eq!(next(&mut rx, LATER).await, Some(1));
        assert_eq!(daemon.most_open.load(Ordering::SeqCst), 1);
        assert_eq!(daemon.reads(), 2);
    }

    #[tokio::test]
    async fn a_failed_read_is_tried_again_without_another_change() {
        for failure in [Answer::Fail, Answer::CutShort] {
            let (roster, mut rx, daemon) = daemon().await;
            daemon.answers(failure);
            daemon.change();
            roster.changed();
            assert_eq!(next(&mut rx, SOON).await, None);
            assert_eq!(daemon.reads(), 1);
            daemon.answers(Answer::Ok);
            assert_eq!(next(&mut rx, LATER).await, Some(1));
        }
    }

    #[tokio::test]
    async fn what_the_user_does_is_read_at_once_even_past_a_hung_read() {
        let (roster, mut rx, daemon) = daemon().await;
        roster.changed();
        assert_eq!(next(&mut rx, LATER).await, Some(0));
        daemon.change();
        let asked = Instant::now();
        roster.read().await;
        assert!(asked.elapsed() < READ_GAP - Duration::from_millis(100));
        assert!(
            matches!(rx.try_recv(), Ok(AppMsg::Agents(list)) if list[0].session_id.as_str() == "v1"),
            "the list is queued before the caller goes on"
        );

        daemon.answers(Answer::Hang);
        roster.changed();
        while daemon.reads() < 3 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        daemon.answers(Answer::Ok);
        daemon.change();
        roster.refresh();
        assert_eq!(
            next(&mut rx, READ_LIMIT_ASKED + SOON).await,
            Some(2),
            "a hung read does not hold up the one asked for"
        );
    }
}
