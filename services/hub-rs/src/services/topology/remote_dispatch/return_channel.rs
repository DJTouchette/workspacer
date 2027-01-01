//! Host-owned return transport; caller payloads cannot select this channel.
use super::{Kind, Receiver};
use anyhow::Result;
use futures_util::future::BoxFuture;
use serde_json::Value;
pub trait ReturnChannel: Send + Sync {
    /// Another hub dispatched `session` here.
    fn owns(&self, session: &str) -> bool;
    /// That hub has yet to be told how it ended.
    fn awaits(&self, session: &str) -> bool;
    /// That hub hears how each later turn of it ends, too.
    fn follows(&self, _session: &str) -> bool {
        false
    }
    fn report(&self, session: String, kind: Kind, entry: Value) -> BoxFuture<'_, Result<bool>>;
    /// `to` is a conversation of the user's assistant there, which started
    /// `session`.
    fn assisted(&self, _session: &str, _to: &str) -> bool {
        false
    }
    /// `session` says `entry.note` to that assistant.
    fn say(&self, _session: String, _entry: Value) -> BoxFuture<'_, Result<bool>> {
        Box::pin(async { Ok(false) })
    }
    /// The work of `session` goes on as `to`, which reports from now on.
    /// `false`: that hub takes no other session for it.
    fn moved(&self, _session: &str, _to: &str) -> Result<bool> {
        Ok(false)
    }
}
impl ReturnChannel for Receiver {
    fn owns(&self, session: &str) -> bool {
        self.dispatch_for(session).is_some()
    }
    fn awaits(&self, session: &str) -> bool {
        Receiver::awaits(self, session)
    }
    fn report(&self, session: String, kind: Kind, entry: Value) -> BoxFuture<'_, Result<bool>> {
        Box::pin(async move { Receiver::report(self, &session, kind, entry).await })
    }
    fn follows(&self, session: &str) -> bool {
        Receiver::follows(self, session)
    }
    fn assisted(&self, session: &str, to: &str) -> bool {
        Receiver::assisted(self, session, to)
    }
    fn say(&self, session: String, entry: Value) -> BoxFuture<'_, Result<bool>> {
        Box::pin(async move { Receiver::say(self, &session, entry).await })
    }
    fn moved(&self, session: &str, to: &str) -> Result<bool> {
        Receiver::moved(self, session, to)
    }
}
/// For the wakes: the receiver launches through the spawn coordinator, which
/// holds the wakes, so they must not hold it.
impl ReturnChannel for std::sync::Weak<Receiver> {
    fn owns(&self, session: &str) -> bool {
        self.upgrade()
            .is_some_and(|receiver| receiver.owns(session))
    }
    fn awaits(&self, session: &str) -> bool {
        self.upgrade()
            .is_some_and(|receiver| receiver.awaits(session))
    }
    fn report(&self, session: String, kind: Kind, entry: Value) -> BoxFuture<'_, Result<bool>> {
        Box::pin(async move {
            let receiver = self
                .upgrade()
                .ok_or_else(|| anyhow::anyhow!("this hub is closing"))?;
            Receiver::report(&receiver, &session, kind, entry).await
        })
    }
    fn follows(&self, session: &str) -> bool {
        self.upgrade()
            .is_some_and(|receiver| receiver.follows(session))
    }
    fn assisted(&self, session: &str, to: &str) -> bool {
        self.upgrade()
            .is_some_and(|receiver| receiver.assisted(session, to))
    }
    fn say(&self, session: String, entry: Value) -> BoxFuture<'_, Result<bool>> {
        Box::pin(async move {
            match self.upgrade() {
                Some(receiver) => Receiver::say(&receiver, &session, entry).await,
                None => Ok(false),
            }
        })
    }
    fn moved(&self, session: &str, to: &str) -> Result<bool> {
        match self.upgrade() {
            Some(receiver) => receiver.moved(session, to),
            None => Ok(false),
        }
    }
}

#[cfg(test)]
pub(crate) struct TestReturns {
    pub entries: std::sync::Mutex<Vec<(Kind, Value)>>,
    /// Its hub hears of each turn.
    pub follows: std::sync::atomic::AtomicBool,
}
#[cfg(test)]
impl TestReturns {
    pub fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            entries: Default::default(),
            follows: Default::default(),
        })
    }
}
#[cfg(test)]
impl ReturnChannel for TestReturns {
    fn owns(&self, session: &str) -> bool {
        session == "worker"
    }
    fn awaits(&self, session: &str) -> bool {
        let entries = self.entries.lock().unwrap();
        self.owns(session) && !entries.iter().any(|(kind, _)| kind.terminal())
    }
    fn follows(&self, session: &str) -> bool {
        self.owns(session) && self.follows.load(std::sync::atomic::Ordering::SeqCst)
    }
    fn report(&self, session: String, kind: Kind, entry: Value) -> BoxFuture<'_, Result<bool>> {
        Box::pin(async move {
            anyhow::ensure!(
                session == "worker",
                "only a known remote worker has a return channel"
            );
            let mut entries = self.entries.lock().unwrap();
            if !self.follows(&session) && entries.iter().any(|(kind, _)| kind.terminal()) {
                return Ok(false);
            }
            entries.push((kind, entry));
            Ok(true)
        })
    }
}
