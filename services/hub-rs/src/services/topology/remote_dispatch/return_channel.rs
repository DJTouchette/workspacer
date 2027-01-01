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
    fn report(&self, session: String, kind: Kind, entry: Value) -> BoxFuture<'_, Result<bool>>;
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
}

#[cfg(test)]
pub(crate) struct TestReturns {
    pub entries: std::sync::Mutex<Vec<(Kind, Value)>>,
}
#[cfg(test)]
impl TestReturns {
    pub fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            entries: Default::default(),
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
    fn report(&self, session: String, kind: Kind, entry: Value) -> BoxFuture<'_, Result<bool>> {
        Box::pin(async move {
            anyhow::ensure!(
                session == "worker",
                "only a known remote worker has a return channel"
            );
            let mut entries = self.entries.lock().unwrap();
            if entries.iter().any(|(kind, _)| kind.terminal()) {
                return Ok(false);
            }
            entries.push((kind, entry));
            Ok(true)
        })
    }
}
