//! A provider switch (`launch.spawn {continuesFrom}`): the conversation goes
//! on in a new session, so what belongs to it goes along. The queue, the pull
//! request, the tickets and links, the recorded tasks, the parent and the
//! child agents move to the new session once it has started; a start that
//! failed never gets here, and the earlier session is as it was.
//!
//! Each store writes its own file, so all or nothing means taking back the
//! moves already made when a later one is refused.
use super::Sessions;
use crate::services::sessions::{fleet_hooks::HubSent, row::SessionRow, snapshots};
use anyhow::{Result, bail};
use std::{sync::Arc, time::Duration};

/// How often a parent that takes no message is told again.
const TELL_AGAIN: [Duration; 4] = [
    Duration::from_secs(5),
    Duration::from_secs(20),
    Duration::from_secs(60),
    Duration::from_secs(300),
];

/// What the parent of a switched agent is told.
fn notice(label: &str, provider: &str, from: &str, to: &str) -> String {
    format!(
        "[workspacer] The user switched your agent \"{label}\" to another provider ({provider}). \
         It continues the same work as session:{to}; session:{from} is over and will not report \
         again. Use the new id from now on. You will be told when it finishes. There is nothing \
         to do about this message."
    )
}

impl Sessions {
    /// Move what belongs to the conversation from `from` to `to`, all of it
    /// or nothing.
    pub(super) async fn carry_over(self: &Arc<Self>, from: &str, to: &str) -> Result<()> {
        if from == to || self.is_remote(from) || self.is_remote(to) {
            bail!("a session continues another one of this hub");
        }
        let (parent, children) = {
            let _mutation = self.mutations.lock().await;
            let _lineage = self
                .lineage
                .as_ref()
                .map(|lineage| lineage.manual_admission(&[from, to]))
                .transpose()?;
            let mut made = Vec::new();
            match self.carry_each(from, to, &mut made).await {
                Ok(moved) => moved,
                Err(error) => {
                    for step in made.into_iter().rev() {
                        if let Err(undo) = self.carry(step, to, from).await {
                            tracing::warn!(%undo, ?step, session = %from, "a switched session's part could not be taken back");
                        }
                    }
                    return Err(error);
                }
            }
        };
        // Its end is not news to the parent any more.
        if let Some(wakes) = &self.wakes {
            wakes.report_leaving(from, Some(to)).await;
            let wakes = wakes.clone();
            let (from, row) = (from.to_owned(), self.local_row(to));
            tokio::task::spawn_blocking(move || wakes.continued(&from, &row)).await?;
        }
        for id in children.iter().map(String::as_str).chain([from, to]) {
            self.republish(id, "continued session").await;
        }
        self.queue.kick(to);
        if let Some(parent) = parent {
            self.tell_parent(parent, from, to);
        }
        Ok(())
    }

    /// Make every move, noting each in `made`. The parent and the children
    /// come last: that one write is not followed by another that can fail.
    async fn carry_each(
        &self,
        from: &str,
        to: &str,
        made: &mut Vec<Step>,
    ) -> Result<(Option<String>, Vec<String>)> {
        for step in [
            Step::PullRequest,
            Step::References,
            Step::Queue,
            Step::Tasks,
        ] {
            self.carry(step, from, to).await?;
            made.push(step);
        }
        let Some(lifecycle) = &self.lifecycle else {
            return Ok((None, Vec::new()));
        };
        let (parent, children) = lifecycle.continue_session(from, to).await?;
        if !children.is_empty()
            && let Some(lineage) = &self.lineage
        {
            let row = self.rows.read().unwrap().get(to).cloned();
            let row = self.enrich(
                row.unwrap_or_else(|| snapshots::compat(serde_json::json!({"session_id":to}))),
            );
            if let Err(error) = lineage.note_manual_reparent(from, to, &children, row) {
                tracing::warn!(%error, session = %to, "a switched session's agents were not noted");
            }
        }
        let mut rows = self.rows.write().unwrap();
        for (id, row) in rows.iter_mut() {
            if children.iter().any(|child| child == id.as_str()) {
                row["parentSessionId"] = to.into();
            }
        }
        Ok((parent, children))
    }

    async fn carry(&self, step: Step, from: &str, to: &str) -> Result<()> {
        match step {
            Step::PullRequest => match &self.pull_requests {
                Some(service) => service.links.hand_over(from, to),
                None => Ok(()),
            },
            Step::References => match &self.references {
                Some(store) => store.hand_over(from, to),
                None => Ok(()),
            },
            Step::Queue => {
                // The lower id first, so two of these never wait on each other.
                let (one, two) = if from < to { (from, to) } else { (to, from) };
                let (one, two) = (self.queue.session_lock(one), self.queue.session_lock(two));
                let _one = one.lock().await;
                let _two = two.lock().await;
                self.queue.hand_over(from, to).await
            }
            Step::Tasks => match self.history.clone() {
                Some(history) => {
                    let (from, to) = (from.to_owned(), to.to_owned());
                    tokio::task::spawn_blocking(move || history.continue_as(&from, &to)).await?
                }
                None => Ok(()),
            },
        }
    }

    /// Tell a parent that may still wait for its agent where that goes on.
    fn tell_parent(self: &Arc<Self>, parent: String, from: &str, to: &str) {
        let row = |id: &str| {
            let row = self.rows.read().unwrap().get(id).cloned();
            row.map(|row| self.enrich(row))
        };
        if row(&parent).is_none_or(|row| SessionRow::new(&row).over()) {
            return;
        }
        let new = row(to).unwrap_or_default();
        let text = notice(
            new["label"]
                .as_str()
                .filter(|label| !label.is_empty())
                .unwrap_or("Agent"),
            new["provider"].as_str().unwrap_or("another one"),
            from,
            to,
        );
        let me = Arc::downgrade(self);
        tokio::spawn(async move {
            for wait in TELL_AGAIN.into_iter().map(Some).chain([None]) {
                let Some(service) = me.upgrade() else { return };
                match (service.send_from_hub(&parent, &text).await, wait) {
                    (HubSent::Refused(_), Some(wait)) => {
                        drop(service);
                        tokio::time::sleep(wait).await;
                    }
                    (HubSent::Delivered, _) => return,
                    (HubSent::Refused(error) | HubSent::Uncertain(error), _) => {
                        tracing::warn!(%error, session = %parent, "a parent was not told that its agent continues under a new id");
                        return;
                    }
                }
            }
        });
    }
}

/// One store's part of a move.
#[derive(Clone, Copy, Debug)]
enum Step {
    PullRequest,
    References,
    Queue,
    Tasks,
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_search_does_not_take_the_notice_for_the_users_words() {
        let text = super::notice("A \"worker\"", "codex", "one", "two");
        assert!(workspacer_kernel::user_request::is_generated(&text));
    }
}
