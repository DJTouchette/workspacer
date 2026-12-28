//! Tells an agent what the user decided about the ticket changes it proposed
//! (`workspace::tickets::proposals`), as a link update.
//!
//! The link watch's rules hold here too: only an idle session is told,
//! judged when the message is about to go out, and a decision counts as told
//! only once it was delivered. Unlike the watch, nothing is polled for and
//! nobody waits minutes: a decision goes out as soon as its session is idle.
//! One made while the session is busy or not running waits for it, however
//! long that takes, for as long as the proposal is kept. The two share one
//! `Pace`, so they never both message a session at one idle moment.
use super::Sessions;
use super::pace::Pace;
use super::send::MessageOutcome;
use super::watch::{Host, Timers, contained};
use crate::services::sessions::link_updates::{self, TICKET_PROPOSAL};
use crate::services::workspace::tickets::{
    proposals::{Proposal, Proposals, State},
    write::{Outcome, Write},
};
use std::{sync::Arc, time::Duration};

/// How often a waiting decision's session is looked at.
const TICK: Duration = Duration::from_secs(5);
/// After any message to the session, the link watch's too: time for its row
/// to say it is busy with that one.
pub(super) const GAP: Duration = Duration::from_secs(20);
/// After a send that may or may not have arrived.
const UNSURE_GAP: Duration = Duration::from_secs(5 * 60);
const MESSAGE_LIMIT: usize = 8_000;

fn entry(proposal: &Proposal) -> (String, &'static str) {
    let summary = proposal.summary();
    let event = link_updates::event;
    match proposal.state {
        State::Applied => {
            let what = match &proposal.outcome {
                Some(Outcome::Done { key, .. })
                    if matches!(proposal.write, Write::Create { .. }) =>
                {
                    format!("Approved, and {key} created: {summary}")
                }
                Some(_) => format!("Approved and done: {summary}"),
                None => format!("Done, as the user found in the issue tracker: {summary}"),
            };
            let mut entry = event(
                &if proposal.edited {
                    format!("{what} (the user edited it)")
                } else {
                    what
                },
                "approved",
            );
            if proposal.edited {
                entry.push_str(&link_updates::quote(&sent(proposal)));
            }
            (entry, "applied")
        }
        State::Rejected => {
            let mut entry = event(&format!("Rejected: {summary}"), "rejected");
            if !proposal.rejection.is_empty() {
                entry.push_str(&link_updates::quote(&proposal.rejection));
            }
            (entry, "rejected")
        }
        _ => (
            event(&format!("Closed without an answer: {summary}"), "dismissed"),
            "dismissed",
        ),
    }
}

/// What the user's version says, for the agent that wrote another.
fn sent(proposal: &Proposal) -> String {
    let mut parts = Vec::new();
    match &proposal.write {
        Write::Comment { body, .. } => parts.push(body.clone()),
        Write::Transition { .. } => {}
        Write::Create {
            title, description, ..
        } => parts.extend([title.clone(), description.clone()]),
    }
    let fields = proposal.shown.fields.iter();
    parts.extend(fields.map(|field| format!("{}: {}", field.name, field.value)));
    parts.retain(|part| !part.trim().is_empty());
    parts.join("\n\n")
}

/// The ticket the decision is about, as the header names it, and its page.
fn subject(proposal: &Proposal) -> (String, String) {
    match (&proposal.outcome, &proposal.write) {
        (Some(Outcome::Done { key, url, .. }), _) => (key.clone(), url.clone()),
        (_, Write::Create { project, .. }) => (
            format!("a new ticket in {project}"),
            proposal.shown.url.clone(),
        ),
        _ => (proposal.subject().to_owned(), proposal.shown.url.clone()),
    }
}

/// One message for decisions about one ticket, and how many of them it has
/// room for (at least one).
fn message(proposals: &[Proposal]) -> (String, usize) {
    let (name, url) = subject(&proposals[0]);
    let mut entries = String::new();
    let mut asks: Vec<&str> = Vec::new();
    let mut count = 0;
    for proposal in proposals {
        let (entry, ask) = entry(proposal);
        if count > 0 && entries.len() + entry.len() > MESSAGE_LIMIT {
            break;
        }
        entries.push_str(&entry);
        count += 1;
        if !asks.contains(&ask) {
            asks.push(ask);
        }
    }
    if entries.len() > MESSAGE_LIMIT {
        entries.truncate(entries.floor_char_boundary(MESSAGE_LIMIT));
        entries.push_str("\n  … (more on the ticket; read it with get_ticket)\n");
    }
    let mut out = link_updates::header(TICKET_PROPOSAL, "decision", &name, &url, count);
    out.push_str(&entries);
    out.push_str(&link_updates::tail(TICKET_PROPOSAL, &asks));
    (out, count)
}

/// Sessions that were just told something, and for how long they are left.
#[derive(Default)]
pub(super) struct Told {
    pace: Arc<Pace>,
    unsure: Timers<String>,
}

impl Told {
    pub(super) fn new(pace: Arc<Pace>) -> Self {
        Self {
            pace,
            ..Self::default()
        }
    }
}

pub(super) async fn pass(told: &mut Told, host: &impl Host, proposals: &Proposals) {
    told.unsure.retain(|_, at| at.elapsed() < UNSURE_GAP);
    let mut waiting = proposals.untold(&host.live());
    while let Some(first) = waiting.first().cloned() {
        let session = first.session.id.clone();
        // One message per session and pass, about its longest-waiting one.
        let (own, rest): (Vec<_>, Vec<_>) =
            waiting.into_iter().partition(|p| p.session.id == session);
        waiting = rest;
        if !told.unsure.due(&session, UNSURE_GAP) || !host.idle(&session) {
            continue;
        }
        // Held over the send and counted from before it is made, so one that
        // panics is not repeated at once.
        let Some(_turn) = told.pace.turn(&session, GAP) else {
            continue;
        };
        let about = subject(&first);
        let own: Vec<_> = own.into_iter().filter(|p| subject(p) == about).collect();
        let (text, count) = message(&own);
        match host.tell(&session, &text).await {
            MessageOutcome::Delivered(_) => {
                let ids: Vec<String> = own[..count].iter().map(|p| p.id.clone()).collect();
                proposals.mark_told(&ids);
            }
            MessageOutcome::Rejected(error) => {
                tracing::debug!(session, %error, "ticket decision not delivered");
            }
            MessageOutcome::Uncertain(error) => {
                tracing::warn!(session, %error, "ticket decision may not have arrived");
                told.unsure.mark(session);
            }
        }
    }
}

impl Sessions {
    /// Delivers decisions for as long as the session service runs.
    pub(super) async fn run_ticket_decisions(
        self: Arc<Self>,
        proposals: Arc<Proposals>,
        pace: Arc<Pace>,
    ) {
        let mut told = Told::new(pace);
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = tick.tick() => {}
                () = proposals.decided.notified() => {}
            }
            contained("ticket decisions", pass(&mut told, &*self, &proposals)).await;
        }
    }
}

#[cfg(test)]
#[path = "ticket_decisions_tests.rs"]
mod tests;
