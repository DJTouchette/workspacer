//! What the hub keeps about a session, taken away when the session is deleted
//! from History (`sessions.forget`).
//!
//! Each context registers what it keeps, so nothing here names their stores.
//! Every step runs even when an earlier one failed, and says whether it held
//! anything: a delete that failed halfway is finished by asking again, though
//! the engine no longer knows the session by then. So a step that could not
//! save what it removed must still hold it.
use anyhow::{Result, bail};
use futures_util::future::BoxFuture;
use std::{
    future::Future,
    sync::{Arc, Mutex},
};

/// Given a session's id: whether there was anything about it.
type Step = Arc<dyn Fn(String) -> BoxFuture<'static, Result<bool>> + Send + Sync>;

/// The registered steps, shared by every clone.
#[derive(Clone, Default)]
pub(crate) struct Forgetters(Arc<Mutex<Vec<(&'static str, Step)>>>);

impl Forgetters {
    /// `what` names what the step clears, for the message when it fails.
    pub(crate) fn add<F>(
        &self,
        what: &'static str,
        step: impl Fn(String) -> F + Send + Sync + 'static,
    ) where
        F: Future<Output = Result<bool>> + Send + 'static,
    {
        let step: Step = Arc::new(move |id| Box::pin(step(id)));
        self.0.lock().unwrap().push((what, step));
    }

    /// As [`Self::add`], for a step that blocks (it writes a file).
    pub(crate) fn add_blocking<S: Send + Sync + 'static>(
        &self,
        what: &'static str,
        store: &Arc<S>,
        step: fn(&S, &str) -> Result<bool>,
    ) {
        let store = store.clone();
        self.add(what, move |id| {
            let store = store.clone();
            async move { tokio::task::spawn_blocking(move || step(&store, &id)).await? }
        });
    }

    /// Run every step for session `id`: whether any held something about it.
    /// Fails after the last one, naming those that failed.
    pub(crate) async fn run(&self, id: &str) -> Result<bool> {
        let steps = self.0.lock().unwrap().clone();
        let mut known = false;
        let mut failed = Vec::new();
        for (what, step) in steps {
            match step(id.to_owned()).await {
                Ok(held) => known |= held,
                Err(error) => failed.push(format!("{what} ({error:#})")),
            }
        }
        if !failed.is_empty() {
            bail!(
                "Some of what Workspacer kept about this session is still there: {}. Delete it again to remove the rest.",
                failed.join("; ")
            );
        }
        Ok(known)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let error = steps.run("s1").await.unwrap_err().to_string();
        assert!(error.contains("the first (disk full)"), "{error}");
        assert!(!error.contains("the second"), "{error}");
        assert_eq!(held.load(Ordering::SeqCst), 0);
        broken.store(false, Ordering::SeqCst);
        held.store(1, Ordering::SeqCst);
        assert!(steps.run("s1").await.unwrap());
        assert!(!steps.run("s1").await.unwrap());
    }
}
