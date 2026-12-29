//! A Codex session's access level while it runs: one cell the driver, the
//! store and the HTTP switch share, and its record on disk.
//!
//! The level is what the next `turn/start` states (see
//! `providers::codex::rpc::TurnPolicy`), so a switch lands on the next turn.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::Arc;

use workspacer_kernel::CodexAccess;

/// The live level of one session.
#[derive(Debug)]
pub struct LiveCodexAccess {
    level: AtomicU8,
    /// Latched once the session has been at any level but `ask`. Until then
    /// Workspacer states no sandbox or approval policy and Codex's own
    /// configuration decides; afterwards it states every turn's, in both
    /// directions.
    stated: AtomicBool,
    /// The level Codex's thread was last told, which is what a turn it starts
    /// by itself runs at.
    told: AtomicU8,
    /// Changes sent to the thread and not answered yet.
    telling: AtomicU32,
    /// The level the last of them states.
    sent: AtomicU8,
    switched: tokio::sync::Notify,
}

impl LiveCodexAccess {
    pub fn new(level: CodexAccess) -> Arc<Self> {
        Arc::new(Self {
            level: AtomicU8::new(level as u8),
            stated: AtomicBool::new(level != CodexAccess::Ask),
            told: AtomicU8::new(level as u8),
            telling: AtomicU32::new(0),
            sent: AtomicU8::new(level as u8),
            switched: tokio::sync::Notify::new(),
        })
    }

    pub fn get(&self) -> CodexAccess {
        read(&self.level)
    }

    pub fn set(&self, level: CodexAccess) {
        if level != CodexAccess::Ask {
            self.state_it();
        }
        self.level.store(level as u8, Ordering::Relaxed);
        self.switched.notify_one();
    }

    /// Resolves once per switch made since the last call (one listener).
    pub async fn changed(&self) {
        self.switched.notified().await
    }

    /// State the policy on every turn from here on, `ask` included.
    pub fn state_it(&self) {
        self.stated.store(true, Ordering::Relaxed);
    }

    pub fn stated(&self) -> bool {
        self.stated.load(Ordering::Relaxed)
    }

    /// The thread comes from before this process and last ran at `level`
    /// (`None`: not known, so taken as the most). Its next turn states the
    /// session's.
    pub fn thread_had(&self, level: Option<CodexAccess>) {
        self.state_it();
        self.told(level.unwrap_or(CodexAccess::Full));
    }

    /// The current level was sent to the thread.
    pub fn telling(&self) {
        self.sent.store(self.get() as u8, Ordering::Relaxed);
        self.telling.fetch_add(1, Ordering::Relaxed);
    }

    /// The thread answered it: `Some(level)` when it took that level.
    pub fn answered(&self, took: Option<CodexAccess>) {
        self.telling.fetch_sub(1, Ordering::Relaxed);
        if let Some(level) = took {
            self.told(level);
        }
    }

    /// The thread took `level`.
    pub fn told(&self, level: CodexAccess) {
        self.told.store(level as u8, Ordering::Relaxed);
    }

    /// Whether a turn Codex starts by itself now would have more access than
    /// the session's level: the switch rides on the next `turn/start`.
    pub fn thread_has_more(&self) -> bool {
        // Codex takes requests in order, so one on its way counts already.
        let on_its_way = self.telling.load(Ordering::Relaxed) > 0;
        let has = if on_its_way { &self.sent } else { &self.told };
        read(has) > self.get()
    }
}

fn read(cell: &AtomicU8) -> CodexAccess {
    let level = cell.load(Ordering::Relaxed);
    CodexAccess::ALL
        .into_iter()
        .find(|known| *known as u8 == level)
        .unwrap_or(CodexAccess::ReadOnly)
}

/// A live Codex session's level, and whether this process can change it.
#[derive(Clone)]
pub struct CodexAccessHandle {
    pub live: Arc<LiveCodexAccess>,
    /// `Some(level)` for a session whose thread belongs to Codex's own
    /// terminal, started at that level: only `ask` and `yolo` can be switched
    /// there, and only when it started at `ask`.
    pub terminal: Option<CodexAccess>,
}

impl CodexAccessHandle {
    /// Whether the running session can move to `level`.
    pub fn can_switch(&self, level: CodexAccess) -> bool {
        match self.terminal {
            None => true,
            Some(started) => {
                level == self.live.get() || (started == CodexAccess::Ask && !level.is_sandboxed())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use CodexAccess::{Ask, Full, ReadOnly, Workspace};

    #[test]
    fn a_session_that_never_left_ask_states_nothing() {
        let live = LiveCodexAccess::new(Ask);
        live.set(Ask);
        assert!(!live.stated());
        live.set(Workspace);
        live.set(Ask);
        assert!(live.stated());
        assert_eq!(live.get(), Ask);
    }

    #[test]
    fn a_thread_keeps_its_access_until_it_took_the_lower_one() {
        let live = LiveCodexAccess::new(Full);
        assert!(!live.thread_has_more());
        live.set(ReadOnly);
        assert!(live.thread_has_more());
        live.telling();
        assert!(
            !live.thread_has_more(),
            "on its way, ahead of anything else"
        );
        live.answered(None);
        assert!(live.thread_has_more(), "refused");
        live.told(ReadOnly);
        assert!(!live.thread_has_more());
        // Switched while a turn that states the old level is on its way.
        live.set(Full);
        live.telling();
        live.set(ReadOnly);
        assert!(live.thread_has_more());
        live.answered(Some(Full));
        assert!(live.thread_has_more());
        live.told(ReadOnly);
        live.set(Workspace);
        assert!(!live.thread_has_more(), "less is safe");
    }

    #[test]
    fn a_terminal_session_switches_only_between_ask_and_full() {
        let at = |started| CodexAccessHandle {
            live: LiveCodexAccess::new(started),
            terminal: Some(started),
        };
        assert!(at(Ask).can_switch(Full));
        assert!(!at(Ask).can_switch(ReadOnly));
        assert!(!at(Full).can_switch(Ask));
        assert!(!at(Workspace).can_switch(Full));
        assert!(at(Workspace).can_switch(Workspace));
    }
}
