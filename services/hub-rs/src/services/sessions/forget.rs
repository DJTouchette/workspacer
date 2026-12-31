//! What the hub keeps about a session, taken away when the session is deleted
//! from History (`sessions.forget`).
//!
//! Each context registers what it keeps, so nothing here names their stores.
//! Every step runs even when an earlier one failed, and says whether it held
//! anything: a delete that failed halfway is finished by running them again
//! (`live_controls::deletes`). So a step that could not save what it removed
//! must still hold it.
use anyhow::Result;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::{
    future::Future,
    sync::{Arc, Mutex},
};

/// The session that is deleted.
#[derive(Clone)]
pub(crate) struct Gone {
    pub id: String,
    /// There was such a session, here or in the engine. Else only its name
    /// was given, and it must not be remembered as one that was deleted.
    pub known: bool,
}

type Step = Arc<dyn Fn(Gone) -> BoxFuture<'static, Result<bool>> + Send + Sync>;
type Count = Arc<dyn Fn(Value) -> BoxFuture<'static, Result<()>> + Send + Sync>;

#[derive(Default)]
struct Registered {
    count: Option<Count>,
    steps: Vec<(&'static str, Step)>,
}

/// The registered steps, shared by every clone.
#[derive(Clone, Default)]
pub(crate) struct Forgetters(Arc<Mutex<Registered>>);

/// What came of running the steps.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Cleared {
    /// Whether any held something about the session.
    pub held: bool,
    /// What is still there, and why.
    pub left: Vec<String>,
}

impl Forgetters {
    /// `what` names what the step clears, for the message when it fails.
    pub(crate) fn add<F>(
        &self,
        what: &'static str,
        step: impl Fn(Gone) -> F + Send + Sync + 'static,
    ) where
        F: Future<Output = Result<bool>> + Send + 'static,
    {
        let step: Step = Arc::new(move |gone| Box::pin(step(gone)));
        self.0.lock().unwrap().steps.push((what, step));
    }

    /// As [`Self::add`], for a step that blocks (it writes a file).
    pub(crate) fn add_blocking<S: Send + Sync + 'static>(
        &self,
        what: &'static str,
        store: &Arc<S>,
        step: fn(&S, &str) -> Result<bool>,
    ) {
        let store = store.clone();
        self.add(what, move |gone| {
            let store = store.clone();
            async move { tokio::task::spawn_blocking(move || step(&store, &gone.id)).await? }
        });
    }

    /// `count` takes the engine's row of a session about to be deleted, and
    /// records what it used up to its end.
    pub(crate) fn count_with<F>(&self, count: impl Fn(Value) -> F + Send + Sync + 'static)
    where
        F: Future<Output = Result<()>> + Send + 'static,
    {
        self.0.lock().unwrap().count = Some(Arc::new(move |row| Box::pin(count(row))));
    }

    pub(crate) async fn count(&self, row: Value) -> Result<()> {
        let count = self.0.lock().unwrap().count.clone();
        match count {
            Some(count) => count(row).await,
            None => Ok(()),
        }
    }

    /// Run every step for the session.
    pub(crate) async fn run(&self, gone: &Gone) -> Cleared {
        let steps = self.0.lock().unwrap().steps.clone();
        let mut cleared = Cleared::default();
        for (what, step) in steps {
            match step(gone.clone()).await {
                Ok(held) => cleared.held |= held,
                Err(error) => cleared.left.push(format!("{what} ({error:#})")),
            }
        }
        cleared
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::bail;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[tokio::test]
    async fn a_failed_step_stops_no_other_and_can_be_run_again() {
        let steps = Forgetters::default();
        let broken = Arc::new(AtomicBool::new(true));
        let held = Arc::new(AtomicUsize::new(1));
        steps.add_blocking("the first", &broken, |broken, _| {
            if broken.load(Ordering::SeqCst) {
                bail!("disk full")
            }
            Ok(false)
        });
        // Registered on a clone, as every context does.
        let shared = steps.clone();
        shared.add_blocking("the second", &held, |held, id| {
            assert_eq!(id, "s1");
            Ok(held.swap(0, Ordering::SeqCst) == 1)
        });
        let gone = Gone {
            id: "s1".into(),
            known: true,
        };
        let cleared = steps.run(&gone).await;
        assert_eq!(cleared.left, ["the first (disk full)"]);
        assert!(cleared.held && held.load(Ordering::SeqCst) == 0);
        broken.store(false, Ordering::SeqCst);
        assert_eq!(steps.run(&gone).await, Cleared::default());
    }
}
