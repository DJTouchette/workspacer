//! Turns the ticket changes agents propose into notifications for the paired
//! devices that may decide them. What a lock screen gets is who asks and
//! which ticket: never the comment, a field or the agent's reason.
use super::{Kind, Manager, Notification, watch::clip_to};
use crate::{Handle, client::Client};
use anyhow::Result;
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc};
use workspacer_kernel::{events, methods};

/// Which proposals wait, and which have been seen at all.
#[derive(Default)]
pub(super) struct Proposals {
    pending: BTreeSet<String>,
    seen: BTreeSet<String>,
    /// The list was read once, so what is not in `seen` is new.
    read: bool,
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

/// Who asks and what about, with nothing of what they wrote.
fn words(row: &Value) -> (String, String) {
    let session = &row["session"];
    let who = [text(session, "name"), text(session, "project")]
        .into_iter()
        .map(|name| clip_to(name, 60))
        .find(|name| !name.is_empty())
        .unwrap_or_else(|| "An agent".into());
    let write = &row["write"];
    let key = clip_to(text(write, "key"), 40);
    let project = clip_to(text(write, "project"), 40);
    let (subject, wish) = match text(write, "op") {
        "comment" => (key.clone(), format!("comment on {key}")),
        "transition" => (key.clone(), format!("move {key}")),
        "create" => (
            format!("new ticket in {project}"),
            format!("create a ticket in {project}"),
        ),
        _ => ("a ticket".into(), "change a ticket".into()),
    };
    (
        format!("Ticket change to approve: {subject}"),
        format!("{who} wants to {wish}. Nothing changes until you approve it."),
    )
}

impl Proposals {
    /// Take in `tickets.proposals` and answer what is new and waits. Before a
    /// first read, only what was made after `started` (epoch ms) is new: a
    /// restart must not announce everything again.
    pub(super) fn read(&mut self, answer: &Value, started: i64, now: i64) -> Vec<Notification> {
        let rows = answer["proposals"].as_array().cloned().unwrap_or_default();
        let mut fresh = Vec::new();
        self.pending.clear();
        let mut seen = BTreeSet::new();
        for row in &rows {
            let id = text(row, "id");
            if id.is_empty() {
                continue;
            }
            seen.insert(id.to_owned());
            if text(row, "state") != "pending" {
                continue;
            }
            self.pending.insert(id.to_owned());
            let new = !self.seen.contains(id)
                && (self.read || row["created"].as_i64().unwrap_or_default() >= started);
            if new {
                let (title, body) = words(row);
                fresh.push(Notification {
                    kind: Kind::Ticket,
                    title,
                    body,
                    detail: String::new(),
                    session: clip_to(text(&row["session"], "id"), 200),
                    ran_for: 0,
                    at: now,
                    request: id.to_owned(),
                    generation: 0,
                });
            }
        }
        self.seen = seen;
        self.read = true;
        fresh
    }

    pub(super) fn waits(&self, id: &str) -> bool {
        self.pending.contains(id)
    }
}

impl Manager {
    /// Read the proposals whenever the hub says they changed, and tell the
    /// devices that may decide. Runs until the manager stops.
    pub(super) async fn watch_tickets(self: &Arc<Self>, hub: Handle) {
        if let Err(error) = self.follow_tickets(hub).await {
            eprintln!("push: ticket proposals are no longer announced: {error}");
        }
        std::future::pending::<()>().await;
    }

    async fn follow_tickets(self: &Arc<Self>, hub: Handle) -> Result<()> {
        let started = chrono::Utc::now().timestamp_millis();
        hub.ready().await?;
        let client = Client::connect_service(&hub).await?;
        let mut changes = client.events();
        client
            .topics(BTreeSet::from([events::TICKETS_PROPOSALS_CHANGED.into()]))
            .await?;
        let mut deliveries = tokio::task::JoinSet::new();
        loop {
            // A hub without tickets, or whose worker is away, has none to
            // announce; the next change asks again.
            if let Ok(answer) = client.call(methods::TICKETS_PROPOSALS, json!({})).await {
                let now = chrono::Utc::now().timestamp_millis();
                let fresh = self.tickets.lock().unwrap().read(&answer, started, now);
                for notification in fresh {
                    self.dispatch(&mut deliveries, notification, String::new());
                }
            }
            loop {
                tokio::select! {
                    Some(_) = deliveries.join_next() => {}
                    // Lagging only means more changed than was heard.
                    change = changes.recv() => match change {
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            anyhow::bail!("the hub stopped sending changes")
                        }
                        _ => break,
                    },
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, state: &str, created: i64) -> Value {
        json!({"id": id, "state": state, "created": created,
            "session": {"id": "s1", "name": "Fix\u{202e} login", "project": "shop"},
            "reason": "SECRET reason",
            "write": {"op": "comment", "key": "PROJ-7", "body": "SECRET body"},
            "shown": {"title": "SECRET title"}})
    }

    #[test]
    fn a_new_proposal_is_announced_once_without_its_contents() {
        let mut proposals = Proposals::default();
        // From before this hub started, and one made while it came up.
        let list = json!({"proposals": [row("old", "pending", 5), row("early", "pending", 20)]});
        let fresh = proposals.read(&list, 10, 30);
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].request, "early");
        assert!(proposals.waits("old") && proposals.waits("early"));
        // After a first read a new one counts whatever its clock says.
        let list = json!({"proposals": [row("late", "pending", 1), row("early", "pending", 20),
            row("old", "applied", 5)]});
        let fresh = proposals.read(&list, 10, 40);
        assert_eq!(fresh.len(), 1);
        let shown = &fresh[0];
        assert_eq!(shown.request, "late");
        assert_eq!(shown.title, "Ticket change to approve: PROJ-7");
        assert_eq!(
            shown.body,
            "Fix login wants to comment on PROJ-7. Nothing changes until you approve it."
        );
        assert!(!format!("{shown:?}").contains("SECRET"));
        assert!(!proposals.waits("old"), "decided elsewhere");
        assert!(proposals.read(&list, 10, 50).is_empty());
    }

    #[test]
    fn a_new_ticket_is_named_by_its_project_only() {
        let mut row = row("n", "pending", 0);
        row["write"] = json!({"op": "create", "project": "PROJ", "title": "SECRET"});
        row["session"] = json!({"id": "s"});
        let (title, body) = words(&row);
        assert_eq!(title, "Ticket change to approve: new ticket in PROJ");
        assert!(body.starts_with("An agent wants to create a ticket in PROJ."));
    }
}
