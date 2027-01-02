//! Changes to tickets that agents ask for and the user decides, in
//! `<config>/ticket-proposals.json`.
//!
//! An agent only ever proposes: nothing reaches the tracker until the server's
//! owner, or a paired device they let do it ([`decider`]), approves the exact
//! revision that was shown. Its session is the one
//! its token names (`admission::sanitize`), never a parameter of its own.
//!
//! - A proposal is checked with the tracker when it is made and when it is edited
//!   ([`Service::describe`], reads only), so an agent hears at once of a bad
//!   key, a missing field or a move the ticket cannot make.
//! - Approving sends it once ([`Service::apply_shown`], under a request id
//!   that is the proposal's own). It is stored as [`State::Applying`] before
//!   anything is sent; one found so at startup is [`State::Uncertain`], for
//!   the user to look into, and is never sent again.
//! - A proposal outlives its session: it stays until the user decides, and
//!   the agent is told when the session can next take a message
//!   ([`Proposals::untold`]).
use super::{
    Service,
    forms::{Answers, Field, FieldAnswer, FieldKind, Move, Presence},
    tracker::{self, TicketProvider, TrackerId, with_tracker},
    write::{self, Decider, Outcome, Write, decider, owner},
};
use crate::{Caller, Registrar, protocol::Event, services::sessions::snapshots::RowLookup};
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};
use tokio::sync::Notify;
use workspacer_kernel::{events, methods};

/// Proposals waiting for the user, in all and from one session.
const MAX_OPEN: usize = 40;
const MAX_OPEN_PER_SESSION: usize = 10;
/// Decided ones kept, and for how long.
const MAX_DECIDED: usize = 50;
const KEEP_DECIDED_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// Bytes of one proposal's change with what is shown of it.
const MAX_SIZE: usize = 100 * 1024;
/// Characters of a reason, the agent's or the user's.
const MAX_REASON: usize = 1_000;
/// Fields and choices an error names, for an agent to pick from.
const LISTED: usize = 20;

/// The session that asked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Proposer {
    pub id: String,
    /// Its title when it asked; empty when it had none.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// Its folder's name.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum State {
    /// Waiting for the user.
    Pending,
    /// Approved; the tracker has not answered yet.
    Applying,
    /// In the tracker.
    Applied,
    /// Approved, and nothing changed: the tracker refused it or could not be asked.
    /// The user can edit it, approve it again or reject it.
    Failed,
    Rejected,
    /// Approved, and nobody knows whether it was made. Never sent again: the
    /// user looks, then says it was done or puts it away.
    Uncertain,
    /// An uncertain one the user put away.
    Dismissed,
    /// Taken back by its agent before the user decided.
    Withdrawn,
}

impl State {
    /// The user still has something to do or to wait for.
    fn open(self) -> bool {
        matches!(
            self,
            State::Pending | State::Applying | State::Failed | State::Uncertain
        )
    }
    /// The user has something to do about it.
    fn waits(self) -> bool {
        self.open() && self != State::Applying
    }
    /// It can be approved, edited or rejected.
    fn undecided(self) -> bool {
        matches!(self, State::Pending | State::Failed)
    }
}

/// One field of the change, in words.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ShownField {
    pub name: String,
    pub value: String,
}

/// What a client shows beside the change itself: the words for its ids.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Shown {
    /// The ticket's title; empty for a new ticket (the change has it).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// The ticket's page; the project's for a new ticket.
    pub url: String,
    /// The status a move starts from, when it was proposed, and leads to.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub from: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub to: String,
    /// A new ticket's type.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub issue_type: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<ShownField>,
    /// The tracker's name; empty for Jira, which was the only one.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tracker: String,
}

impl Shown {
    pub(crate) fn tracker(&self) -> &str {
        match self.tracker.as_str() {
            "" => TrackerId::Jira.label(),
            name => name,
        }
    }
}

/// As it is stored and as the owner's clients see it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Proposal {
    pub id: String,
    /// Names exactly this change with exactly these words.
    pub revision: String,
    pub session: Proposer,
    pub reason: String,
    pub write: Write,
    pub shown: Shown,
    pub state: State,
    /// Epoch ms.
    pub created: i64,
    pub updated: i64,
    /// The user changed it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub edited: bool,
    /// What came of approving it. None on an applied one: the user said so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
    /// The user's words on rejecting it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rejection: String,
    /// Who approved, rejected or settled it last. None before a decision, and
    /// on one from before this was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<Decider>,
    /// The agent heard of the decision.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub told: bool,
}

fn revision(write: &Write, shown: &Shown) -> String {
    let bytes = serde_json::to_vec(&(write, shown)).unwrap_or_default();
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn cut(text: &str, chars: usize) -> String {
    match text.char_indices().nth(chars) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// The user's or an agent's short words, bounded.
fn words(text: &str, what: &str) -> Result<String> {
    let text = text.trim().to_owned();
    if text.chars().count() > MAX_REASON {
        bail!("{what} is longer than {MAX_REASON} characters");
    }
    Ok(text)
}

impl Proposal {
    /// "move PROJ-7 to Done": the tracker's words and the agent's, on one line.
    pub(crate) fn summary(&self) -> String {
        let text = match &self.write {
            Write::Comment { key, .. } => format!("comment on {key}"),
            Write::Transition { key, .. } => format!("move {key} to {}", self.shown.to),
            Write::Create { project, title, .. } => format!(
                "create {} in {project}: {title}",
                write::one(match self.shown.issue_type.as_str() {
                    "" => "ticket",
                    kind => kind,
                })
            ),
        };
        crate::services::sessions::link_updates::one_line(&text)
    }

    /// What the change is on: a ticket's key, or a new ticket's project.
    pub(crate) fn subject(&self) -> &str {
        self.write.subject()
    }

    /// What its own session sees.
    fn for_agent(&self) -> Value {
        let mut row = json!({
            "id": self.id,
            "state": self.state,
            "change": self.summary(),
            "url": self.shown.url,
            "created": self.created,
        });
        if self.edited {
            row["editedByUser"] = json!(true);
        }
        if !self.rejection.is_empty() {
            row["userReason"] = json!(self.rejection);
        }
        match &self.outcome {
            Some(Outcome::Done { key, url, .. }) => {
                row["ticket"] = json!(key);
                row["url"] = json!(url);
            }
            Some(outcome) => {
                if let Some(message) = message(outcome) {
                    row["problem"] = json!(message);
                }
            }
            None => {}
        }
        row
    }
}

fn message(outcome: &Outcome) -> Option<&str> {
    match outcome {
        Outcome::Done { .. } => None,
        Outcome::Rejected { message }
        | Outcome::NeedsJira { message, .. }
        | Outcome::RateLimited { message, .. }
        | Outcome::Uncertain { message, .. } => Some(message),
    }
}

/// Why a change cannot be proposed, for the agent.
fn refusal(name: &str, outcome: Outcome) -> anyhow::Error {
    match outcome {
        Outcome::NeedsJira { fields, .. } => anyhow!(
            "{name} requires {} for this, which Workspacer cannot fill in, so it cannot be proposed. Tell the user what you would change.",
            fields.join(", ")
        ),
        other => match message(&other) {
            Some(message) => anyhow!("{message}"),
            None => anyhow!("{name} would not take this change"),
        },
    }
}

/// What `fields` take, so an agent can fill them in.
fn takes(fields: &[Field]) -> String {
    let mut fields: Vec<&Field> = fields
        .iter()
        .filter(|f| f.kind != FieldKind::Unsupported)
        .collect();
    fields.sort_by_key(|f| !f.required);
    if fields.is_empty() {
        return "It takes no fields.".into();
    }
    let left_out = fields.len().saturating_sub(LISTED);
    let mut listed: Vec<String> = fields
        .iter()
        .take(LISTED)
        .map(|field| {
            let kind = match field.kind {
                FieldKind::Select => {
                    let more = field.options.len().saturating_sub(LISTED);
                    let mut options: Vec<&str> = field
                        .options
                        .iter()
                        .take(LISTED)
                        .map(|o| o.name.as_str())
                        .collect();
                    let rest = format!("{more} more");
                    if more > 0 {
                        options.push(&rest);
                    }
                    format!("one of {}", options.join(" | "))
                }
                FieldKind::User => "me or unassigned".into(),
                FieldKind::Labels => "a list of words".into(),
                FieldKind::LongText => "Markdown".into(),
                _ => "one line of text".into(),
            };
            let required = if field.required { "required, " } else { "" };
            format!("{} ({required}{kind})", field.name)
        })
        .collect();
    if left_out > 0 {
        listed.push(format!("and {left_out} more"));
    }
    format!("Its fields: {}.", listed.join("; "))
}

/// Answers by field and choice name (or id) as answers by id.
fn by_name(tracker: &str, fields: &[Field], given: Answers) -> Result<Answers> {
    let same = |a: &str, b: &str| a.trim().to_lowercase() == b.trim().to_lowercase();
    let mut answers = Answers::new();
    for (name, answer) in given {
        let field = match fields.iter().find(|f| f.id == name) {
            Some(field) => field,
            None => {
                let named: Vec<&Field> = fields.iter().filter(|f| same(&f.name, &name)).collect();
                match named.as_slice() {
                    [field] => *field,
                    [] => bail!("{tracker} does not take the field `{name}` here"),
                    several => bail!(
                        "several fields are called `{name}`; use one of the ids {}",
                        several
                            .iter()
                            .map(|f| f.id.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                }
            }
        };
        let answer = match (field.kind, answer) {
            (FieldKind::Select, FieldAnswer::Text(text)) => FieldAnswer::Text(
                field
                    .options
                    .iter()
                    .find(|o| o.id == text.trim())
                    .or_else(|| field.options.iter().find(|o| same(&o.name, &text)))
                    .map(|o| o.id.clone())
                    .ok_or_else(|| {
                        anyhow!("{}: `{text}` is not one of {tracker}'s choices", field.name)
                    })?,
            ),
            (_, answer) => answer,
        };
        if answers.insert(field.id.clone(), answer).is_some() {
            bail!("the field {} is given twice", field.name);
        }
    }
    Ok(answers)
}

/// The answers in words, in the order the tracker lists the fields.
fn in_words(fields: &[Field], answers: &Answers) -> Vec<ShownField> {
    fields
        .iter()
        .filter_map(|field| {
            let value = match answers.get(&field.id)? {
                FieldAnswer::Text(text) => {
                    let text = text.trim();
                    match field.kind {
                        FieldKind::Select => field
                            .options
                            .iter()
                            .find(|o| o.id == text)
                            .map_or(text, |o| &o.name)
                            .to_owned(),
                        FieldKind::User if text == "me" => "You".into(),
                        FieldKind::User if text == "unassigned" => "Unassigned".into(),
                        FieldKind::Labels => text.split_whitespace().collect::<Vec<_>>().join(", "),
                        _ => text.to_owned(),
                    }
                }
                FieldAnswer::List(list) => list
                    .iter()
                    .map(|l| l.trim())
                    .filter(|l| !l.is_empty())
                    .collect::<Vec<_>>()
                    .join(", "),
            };
            (!value.is_empty()).then(|| ShownField {
                name: field.name.clone(),
                value,
            })
        })
        .collect()
}

/// The move to `status`, by the status it leads to, else by its own name.
fn move_to<'a>(moves: &'a [Move], key: &str, now: &str, status: &str) -> Result<&'a Move> {
    let same = |a: &str| a.trim().to_lowercase() == status.trim().to_lowercase();
    let leads: Vec<&Move> = moves.iter().filter(|m| same(&m.status)).collect();
    let named: Vec<&Move> = moves.iter().filter(|m| same(&m.name)).collect();
    match (leads.as_slice(), named.as_slice()) {
        ([one], _) | ([], [one]) => Ok(one),
        ([], []) if same(now) => bail!("{key} is already in {now}"),
        ([], _) => {
            let mut offered: Vec<&str> = moves.iter().map(|m| m.status.as_str()).collect();
            offered.dedup();
            bail!(
                "{key} is in {now} and cannot move to `{}` from there; it can move to {}",
                status.trim(),
                if offered.is_empty() {
                    "nothing the user may choose".into()
                } else {
                    offered.join(", ")
                }
            )
        }
        (several, _) => {
            // One of the moves there may be the one named.
            if let Some(both) = several.iter().find(|m| same(&m.name)) {
                return Ok(both);
            }
            bail!(
                "several moves lead {key} to `{}`; name one: {}",
                status.trim(),
                several
                    .iter()
                    .map(|m| m.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    }
}

/// What an agent asks for, in names rather than the tracker's ids.
#[derive(Clone, Debug, PartialEq)]
enum Wish {
    Comment {
        key: String,
        body: String,
    },
    Move {
        key: String,
        status: String,
        fields: Answers,
    },
    Create {
        project: String,
        issue_type: String,
        title: String,
        description: String,
        parent: Option<String>,
        fields: Answers,
    },
}

impl Wish {
    fn subject(&self) -> Result<String> {
        match self {
            Wish::Comment { key, .. } | Wish::Move { key, .. } => tracker::key(key),
            Wish::Create { project, .. } => tracker::project(project),
        }
    }
}

/// The ticket's title and status, which also proves that it is there.
async fn seen(tracker: &impl TicketProvider, key: &str) -> Result<super::model::Summary> {
    tracker.find(key).await?.ok_or_else(|| {
        anyhow!(
            "{} has no ticket {key}, or the user cannot see it",
            tracker.id().label()
        )
    })
}

/// The change `wish` names, with its ids from the tracker. `subject` is its
/// key or project as the tracker spells it.
async fn resolve(tracker: &impl TicketProvider, subject: String, wish: Wish) -> Result<Write> {
    let name = tracker.id().label();
    Ok(match wish {
        Wish::Comment { body, .. } => Write::Comment { key: subject, body },
        Wish::Move { status, fields, .. } => {
            let ticket = seen(tracker, &subject).await?;
            let moves = tracker.moves(&ticket.key).await?;
            let chosen = move_to(&moves, &ticket.key, &ticket.status, &status)?;
            Write::Transition {
                fields: by_name(name, &chosen.fields, fields)
                    .map_err(|error| anyhow!("{error}. {}", takes(&chosen.fields)))?,
                key: ticket.key,
                transition_id: chosen.id.clone(),
            }
        }
        Wish::Create {
            issue_type,
            title,
            description,
            parent,
            fields,
            ..
        } => {
            let form = tracker.create_form(&subject, issue_type.trim()).await?;
            Write::Create {
                fields: by_name(name, &form.fields, fields)
                    .map_err(|error| anyhow!("{error}. {}", takes(&form.fields)))?,
                project: subject,
                issue_type: form.issue_type.id,
                title,
                description,
                parent,
            }
        }
    })
}

/// `write` checked against the tracker as it is now, sending nothing, with
/// the words to show it in.
async fn describe(tracker: &impl TicketProvider, mut write: Write) -> Result<(Write, Shown)> {
    let name = tracker.id().label();
    let mut shown = Shown::default();
    if tracker.id() != TrackerId::Jira {
        shown.tracker = name.into();
    }
    let hint = match &mut write {
        Write::Comment { key, .. } => {
            let ticket = seen(tracker, key).await?;
            (shown.title, shown.url) = (ticket.title, tracker.page(key));
            String::new()
        }
        Write::Transition {
            key,
            transition_id,
            fields,
        } => {
            let ticket = seen(tracker, key).await?;
            (shown.title, shown.url) = (ticket.title, tracker.page(key));
            let moves = tracker.moves(key).await?;
            let chosen = moves
                .iter()
                .find(|m| m.id == *transition_id)
                .ok_or_else(|| anyhow!("{key} can no longer make that move"))?;
            (shown.from, shown.to) = (ticket.status, chosen.status.clone());
            shown.fields = in_words(&chosen.fields, fields);
            takes(&chosen.fields)
        }
        Write::Create {
            project,
            issue_type,
            parent,
            fields,
            ..
        } => {
            let form = tracker.create_form(project, issue_type).await?;
            shown.url = form.url;
            // The type's id: a renamed or added type cannot change what
            // was approved.
            *issue_type = form.issue_type.id;
            shown.issue_type = form.issue_type.name;
            if let (Some(parent), false) = (&*parent, form.parent == Presence::Absent) {
                seen(tracker, parent).await?;
            }
            shown.fields = in_words(&form.fields, fields);
            takes(&form.fields)
        }
    };
    // Last: every check a submit makes, on what a submit would send.
    tracker.prepare(&write).await.map_err(|outcome| {
        let missing = matches!(outcome, Outcome::Rejected { .. }) && !hint.is_empty();
        let error = refusal(name, outcome);
        if missing {
            anyhow!("{error} {hint}")
        } else {
            error
        }
    })?;
    let size = serde_json::to_vec(&(&write, &shown))?.len();
    if size > MAX_SIZE {
        bail!("the change is too long to propose");
    }
    Ok((write, shown))
}

impl Service {
    async fn resolve(&self, wish: Wish) -> Result<Write> {
        let (on, subject) = self.route(&wish.subject()?)?;
        let tracker = self.tracker(on).await?;
        with_tracker!(&tracker, |t| {
            t.writable()?;
            resolve(t, subject, wish).await
        })
    }

    async fn describe(&self, write: Write) -> Result<(Write, Shown)> {
        let (on, write) = self.checked(write)?;
        let tracker = self.tracker(on).await?;
        with_tracker!(&tracker, |t| {
            t.writable()?;
            describe(t, write).await
        })
    }
}

type Announce = Box<dyn Fn(Event) + Send + Sync>;

pub(crate) struct Proposals {
    tickets: Arc<Service>,
    /// Session rows, for who asks.
    rows: RowLookup,
    announce: Announce,
    path: Option<PathBuf>,
    list: Mutex<Vec<Proposal>>,
    /// Rung when an agent has something to hear.
    pub(crate) decided: Notify,
}

/// Decided ones past their time or number go, oldest first; ones the agent
/// has yet to hear about go last.
fn prune(list: &mut Vec<Proposal>, now: i64) {
    list.retain(|p| p.state.open() || now - p.updated < KEEP_DECIDED_MS);
    let mut decided: Vec<(bool, i64, String)> = list
        .iter()
        .filter(|p| !p.state.open())
        .map(|p| (untold(p), p.updated, p.id.clone()))
        .collect();
    decided.sort();
    let extra = decided.len().saturating_sub(MAX_DECIDED);
    let gone: Vec<&String> = decided[..extra].iter().map(|(_, _, id)| id).collect();
    list.retain(|p| !gone.contains(&&p.id));
}

/// Decided by the user, and its agent has not heard.
fn untold(proposal: &Proposal) -> bool {
    !proposal.told
        && matches!(
            proposal.state,
            State::Applied | State::Rejected | State::Dismissed
        )
}

impl Proposals {
    pub(crate) fn open(
        tickets: Arc<Service>,
        rows: RowLookup,
        announce: Announce,
        path: Option<PathBuf>,
    ) -> Arc<Self> {
        let mut list: Vec<Proposal> = match path.as_ref().map(std::fs::read) {
            Some(Ok(bytes)) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                // Kept aside: the next write would lose what waits in it.
                eprintln!("the ticket proposals were unreadable and start empty: {error}");
                if let Some(path) = &path {
                    let _ = std::fs::rename(path, path.with_extension("json.unreadable"));
                }
                Vec::new()
            }),
            _ => Vec::new(),
        };
        let mut stopped = false;
        for proposal in list.iter_mut().filter(|p| p.state == State::Applying) {
            stopped = true;
            proposal.state = State::Uncertain;
            proposal.updated = now();
            proposal.outcome = Some(Outcome::Uncertain {
                message: format!(
                    "Workspacer stopped before {0} answered, so this may have been done. Check {0}.",
                    proposal.shown.tracker()
                ),
                url: proposal.shown.url.clone(),
            });
        }
        let proposals = Self {
            tickets,
            rows,
            announce,
            path,
            list: Mutex::new(list),
            decided: Notify::new(),
        };
        if stopped {
            proposals.settle(|_| {});
        }
        Arc::new(proposals)
    }

    /// Over a file, with no tracker, no sessions and nobody listening.
    #[cfg(test)]
    pub(crate) fn for_tests(path: PathBuf) -> Arc<Self> {
        use super::jira;
        let nowhere = jira::Transport::Rest {
            site: "http://127.0.0.1:9".into(),
            api: jira::Api::Cloud,
            auth: String::new(),
        };
        let tickets = Service::for_tests(jira::Settings::default(), nowhere);
        Self::open(
            Arc::new(tickets),
            Arc::new(|_| None),
            Box::new(|_| {}),
            Some(path),
        )
    }

    /// `tickets.propose` as `session` makes it.
    #[cfg(test)]
    pub(crate) async fn propose_call(&self, session: &str, call: Value) -> Result<Value> {
        let call: ProposeCall = serde_json::from_value(call)?;
        let reason = call.reason.clone();
        self.propose(session, &reason, call.wish()?).await
    }

    fn list(&self) -> MutexGuard<'_, Vec<Proposal>> {
        self.list.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn save(&self, list: &[Proposal]) -> Result<()> {
        match &self.path {
            Some(path) => crate::services::shell::config::atomic_bytes(
                path,
                &serde_json::to_vec_pretty(list)?,
            ),
            None => Ok(()),
        }
    }

    /// Make `change` and keep it only once it is stored.
    fn change<T>(&self, change: impl FnOnce(&mut Vec<Proposal>) -> Result<T>) -> Result<T> {
        let mut list = self.list();
        let mut next = list.clone();
        let made = change(&mut next)?;
        prune(&mut next, now());
        self.save(&next)
            .map_err(|error| anyhow!("the proposal could not be saved: {error}"))?;
        *list = next;
        Ok(made)
    }

    /// Record what has already happened: it stands for this run even when it
    /// cannot be stored.
    fn settle(&self, change: impl FnOnce(&mut Vec<Proposal>)) {
        let mut list = self.list();
        change(&mut list);
        prune(&mut list, now());
        if let Err(error) = self.save(&list) {
            eprintln!("could not save the ticket proposals: {error}");
        }
    }

    /// The sessions whose proposals are not settled: they are told what the
    /// user decides.
    pub(crate) fn proposers(&self) -> std::collections::BTreeSet<String> {
        let list = self.list();
        let open = list.iter().filter(|proposal| proposal.state.open());
        open.map(|proposal| proposal.session.id.clone()).collect()
    }

    /// Session `id` was deleted from History: drop what was decided for it.
    /// What still waits for the user stays, without the session's name.
    /// Whether there was anything to drop.
    pub(crate) fn forget(&self, id: &str) -> Result<bool> {
        let about = |p: &Proposal| {
            let named = !p.session.name.is_empty() || !p.session.project.is_empty();
            p.session.id == id && (named || !p.state.open())
        };
        if !self.list().iter().any(about) {
            return Ok(false);
        }
        self.change(|list| {
            list.retain(|p| p.session.id != id || p.state.open());
            for proposal in list.iter_mut().filter(|p| p.session.id == id) {
                proposal.session.name.clear();
                proposal.session.project.clear();
            }
            Ok(())
        })?;
        self.changed();
        Ok(true)
    }

    /// Tells clients to read the list again. Says only how many are waiting:
    /// every session may hear it, and what others propose is not theirs.
    fn changed(&self) {
        let open = self.list().iter().filter(|p| p.state.open()).count();
        (self.announce)(Event::new(
            events::TICKETS_PROPOSALS_CHANGED,
            "tickets",
            json!({"open": open}),
        ));
    }

    fn proposer(&self, session: &str) -> Proposer {
        let row = (self.rows)(session).unwrap_or(Value::Null);
        let name = [
            &row["label"],
            &row["thread_name"],
            &row["autoTitle"]["title"],
        ]
        .into_iter()
        .filter_map(Value::as_str)
        .map(crate::services::sessions::link_updates::one_line)
        .find(|name| !name.is_empty())
        .unwrap_or_default();
        let project = row["cwd"]
            .as_str()
            .and_then(|cwd| cwd.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next())
            .unwrap_or_default();
        Proposer {
            id: session.to_owned(),
            name: cut(&name, 200),
            project: cut(project, 200),
        }
    }

    /// `tickets.propose`: check what `session` asks for and put it before the
    /// user.
    async fn propose(&self, session: &str, reason: &str, wish: Wish) -> Result<Value> {
        let reason = words(reason, "reason")?;
        if reason.is_empty() {
            bail!("reason is required: say in a sentence why the ticket should change");
        }
        // Before the tracker is asked anything, and again when it is stored.
        room(&self.list(), session)?;
        let write = self.tickets.resolve(wish).await?;
        let (write, shown) = self.tickets.describe(write).await?;
        let (proposal, new) = self.change(|list| {
            // The same call again (an agent that lost the answer).
            if let Some(same) = list
                .iter()
                .find(|p| p.session.id == session && p.state.open() && p.write == write)
            {
                return Ok((same.clone(), false));
            }
            room(list, session)?;
            let at = now();
            let proposal = Proposal {
                id: uuid::Uuid::new_v4().simple().to_string()[..24].into(),
                revision: revision(&write, &shown),
                session: self.proposer(session),
                reason,
                write,
                shown,
                state: State::Pending,
                created: at,
                updated: at,
                edited: false,
                outcome: None,
                rejection: String::new(),
                decided_by: None,
                told: false,
            };
            list.push(proposal.clone());
            Ok((proposal, true))
        })?;
        if new {
            self.changed();
            let who = match proposal.session.name.as_str() {
                "" => "An agent",
                name => name,
            };
            (self.announce)(Event::new(
                events::NOTIFICATIONS_POSTED,
                "tickets",
                json!({
                    "title": format!("Ticket change proposed: {}", proposal.subject()),
                    "body": format!(
                        "{} wants to {}. Nothing changes in {} until you approve it.",
                        cut(who, 80),
                        cut(&proposal.summary(), 160),
                        proposal.shown.tracker()
                    ),
                    "level": "info",
                    "key": format!("ticket-proposal-{}", proposal.id),
                    "sessionId": session,
                }),
            ));
        }
        let mut answer = proposal.for_agent();
        answer["note"] = if new {
            json!(format!(
                "Proposed. Nothing has changed in {}: the user decides, and you will get a message when they have. Do not make this change another way.",
                proposal.shown.tracker()
            ))
        } else {
            json!("You already proposed exactly this; it is still open, and nothing was added.")
        };
        Ok(answer)
    }

    /// `tickets.ownProposals`: what `session` proposed, newest first.
    pub(super) fn own(&self, session: &str) -> Value {
        let list = self.list();
        let rows: Vec<Value> = list
            .iter()
            .rev()
            .filter(|p| p.session.id == session)
            .take(LISTED)
            .map(Proposal::for_agent)
            .collect();
        json!({"proposals": rows})
    }

    /// `tickets.withdrawProposal`: `session` takes back its own.
    pub(super) fn withdraw(&self, session: &str, id: &str) -> Result<Value> {
        let answer = self.change(|list| {
            // Another session's is as unknown as one that never was.
            let proposal = list
                .iter_mut()
                .find(|p| p.id == id && p.session.id == session)
                .ok_or_else(|| anyhow!("you have no proposal {id:?}"))?;
            if !proposal.state.undecided() {
                bail!("it can no longer be withdrawn: the user already decided");
            }
            proposal.state = State::Withdrawn;
            proposal.updated = now();
            Ok(proposal.for_agent())
        })?;
        self.changed();
        Ok(answer)
    }

    /// `tickets.proposals`: all of them, newest first.
    pub(crate) fn all(&self) -> Value {
        let list = self.list();
        let rows: Vec<&Proposal> = list.iter().rev().collect();
        json!({"proposals": rows})
    }

    /// `tickets.proposalStatus`: whether something waits, from which sessions,
    /// and whether this caller may decide it. Names no ticket: any client may
    /// ask, so that one without the right can say where the decision is made.
    fn status(&self, may_decide: bool) -> Value {
        let mut sessions = BTreeMap::<String, usize>::new();
        for proposal in self.list().iter().filter(|p| p.state.waits()) {
            *sessions.entry(proposal.session.id.clone()).or_default() += 1;
        }
        json!({
            "waiting": sessions.values().sum::<usize>(),
            "sessions": sessions,
            "mayDecide": may_decide,
        })
    }

    /// `tickets.editProposal`: the user's version of the change, checked with
    /// the tracker like the agent's.
    pub(super) async fn edit(&self, id: &str, revision: &str, write: Write) -> Result<Value> {
        let was = undecided(&self.list(), id, revision)?.clone();
        let (write, shown) = self.tickets.describe(write).await?;
        let same_target = match (&was.write, &write) {
            (Write::Comment { key: a, .. }, Write::Comment { key: b, .. })
            | (Write::Transition { key: a, .. }, Write::Transition { key: b, .. }) => a == b,
            (Write::Create { .. }, Write::Create { .. }) => true,
            _ => false,
        };
        if !same_target {
            bail!("an edit cannot turn a proposal into a change to something else");
        }
        let edited = self.change(|list| {
            // Decided or edited elsewhere while the tracker was asked?
            undecided(list, id, revision)?;
            let proposal = found(list, id)?;
            if proposal.write != write {
                proposal.edited = true;
            }
            proposal.revision = self::revision(&write, &shown);
            proposal.write = write;
            proposal.shown = shown;
            proposal.state = State::Pending;
            proposal.outcome = None;
            proposal.decided_by = None;
            proposal.updated = now();
            Ok(proposal.clone())
        })?;
        self.changed();
        Ok(json!(edited))
    }

    /// `tickets.approveProposal`: send what `revision` names, once. Answers
    /// with the proposal as it then is.
    ///
    /// `by` must already be known to be allowed to ([`decider`]).
    pub(crate) async fn approve(
        self: &Arc<Self>,
        id: &str,
        revision: &str,
        by: Decider,
    ) -> Result<Value> {
        let started = self.change(|list| {
            // A second press, or another window's: nothing more is sent.
            if let Some(same) = list.iter().find(|p| {
                p.id == id
                    && p.revision == revision
                    && matches!(p.state, State::Applying | State::Applied)
            }) {
                return Ok((same.clone(), false));
            }
            undecided(list, id, revision)?;
            let proposal = found(list, id)?;
            proposal.state = State::Applying;
            proposal.outcome = None;
            proposal.decided_by = Some(by);
            proposal.updated = now();
            Ok((proposal.clone(), true))
        })?;
        let (proposal, true) = started else {
            return Ok(json!(started.0));
        };
        self.changed();
        let service = self.clone();
        // Ends whether or not anyone still waits for the answer.
        tokio::spawn(async move {
            let running = Running {
                proposals: &service,
                id: &proposal.id,
                shown: &proposal.shown,
                outcome: None,
            };
            service.send(running, &proposal).await
        })
        .await
        .map_err(|_| anyhow!("the hub failed while changing the ticket; look at it there"))?;
        let list = self.list();
        list.iter()
            .find(|p| p.id == id)
            .map(|p| json!(p))
            .ok_or_else(|| anyhow!("no proposal {id:?}"))
    }

    async fn send(&self, mut running: Running<'_>, proposal: &Proposal) {
        let to = (!proposal.shown.to.is_empty()).then(|| proposal.shown.to.clone());
        let request = format!("proposal-{}", proposal.id);
        let outcome = self
            .tickets
            .apply_shown(&request, proposal.write.clone(), to)
            .await;
        running.outcome = outcome.ok();
    }

    /// `tickets.rejectProposal`.
    pub(crate) fn reject(&self, id: &str, reason: &str, by: Decider) -> Result<Value> {
        let reason = words(reason, "the reason")?;
        self.decide(id, by, |proposal| {
            if !proposal.state.undecided() {
                bail!("it can no longer be rejected; look at it again");
            }
            proposal.state = State::Rejected;
            proposal.rejection = reason;
            Ok(())
        })
    }

    /// `tickets.resolveProposal`: the user looked in the tracker.
    pub(crate) fn resolve(&self, id: &str, done: bool, by: Decider) -> Result<Value> {
        self.decide(id, by, |proposal| {
            if proposal.state != State::Uncertain {
                bail!("only a change nobody knows the outcome of can be settled this way");
            }
            if done {
                proposal.state = State::Applied;
                proposal.outcome = None;
            } else {
                proposal.state = State::Dismissed;
            }
            Ok(())
        })
    }

    fn decide(
        &self,
        id: &str,
        by: Decider,
        decision: impl FnOnce(&mut Proposal) -> Result<()>,
    ) -> Result<Value> {
        let decided = self.change(|list| {
            let proposal = found(list, id)?;
            decision(proposal)?;
            proposal.decided_by = Some(by);
            proposal.updated = now();
            Ok(json!(proposal))
        })?;
        self.changed();
        self.decided.notify_one();
        Ok(decided)
    }

    /// Decisions `live` sessions have not heard of, oldest first.
    pub(crate) fn untold(&self, live: &[String]) -> Vec<Proposal> {
        let mut rows: Vec<Proposal> = self
            .list()
            .iter()
            .filter(|p| untold(p) && live.contains(&p.session.id))
            .cloned()
            .collect();
        rows.sort_by_key(|p| p.updated);
        rows
    }

    /// The agent heard of these.
    pub(crate) fn mark_told(&self, ids: &[String]) {
        self.settle(|list| {
            for proposal in list.iter_mut().filter(|p| ids.contains(&p.id)) {
                proposal.told = true;
            }
        });
        self.changed();
    }
}

fn found<'a>(list: &'a mut [Proposal], id: &str) -> Result<&'a mut Proposal> {
    list.iter_mut()
        .find(|p| p.id == id)
        .ok_or_else(|| anyhow!("no proposal {id:?}"))
}

/// The proposal, if it still waits for a decision and is what was shown.
fn undecided<'a>(list: &'a [Proposal], id: &str, revision: &str) -> Result<&'a Proposal> {
    let proposal = list
        .iter()
        .find(|p| p.id == id)
        .ok_or_else(|| anyhow!("no proposal {id:?}"))?;
    match proposal.state {
        State::Pending | State::Failed => {}
        State::Applying => bail!("it is being sent to {}", proposal.shown.tracker()),
        State::Uncertain => bail!(
            "it may already be in {}; look there first",
            proposal.shown.tracker()
        ),
        State::Withdrawn => bail!("the agent took this proposal back"),
        _ => bail!("this proposal was already decided"),
    }
    if proposal.revision != revision {
        bail!("this proposal changed since it was shown; read it again");
    }
    Ok(proposal)
}

fn room(list: &[Proposal], session: &str) -> Result<()> {
    let open = |own: bool| {
        list.iter()
            .filter(|p| p.state.open() && (!own || p.session.id == session))
            .count()
    };
    if open(true) >= MAX_OPEN_PER_SESSION {
        bail!(
            "you already have {MAX_OPEN_PER_SESSION} proposals waiting for the user; withdraw one or wait for their decision"
        );
    }
    if open(false) >= MAX_OPEN {
        bail!("{MAX_OPEN} ticket proposals are already waiting for the user; try again later");
    }
    Ok(())
}

/// Ends an approval however the work does.
struct Running<'a> {
    proposals: &'a Proposals,
    id: &'a str,
    shown: &'a Shown,
    outcome: Option<Outcome>,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        // No outcome: the work failed, perhaps after sending.
        let outcome = self.outcome.take().unwrap_or_else(|| Outcome::Uncertain {
            message: format!(
                "The hub failed while changing {0}, so this may have been done. Check {0}.",
                self.shown.tracker()
            ),
            url: self.shown.url.clone(),
        });
        self.proposals.settle(|list| {
            if let Ok(proposal) = found(list, self.id) {
                proposal.state = match outcome {
                    Outcome::Done { .. } => State::Applied,
                    Outcome::Uncertain { .. } => State::Uncertain,
                    _ => State::Failed,
                };
                proposal.outcome = Some(outcome);
                proposal.updated = now();
            }
        });
        self.proposals.changed();
        self.proposals.decided.notify_one();
    }
}

/// The session a call comes from, which `admission::sanitize` wrote there
/// from the caller's token.
fn session<'a>(caller: &Caller, claimed: &'a Option<String>, method: &str) -> Result<&'a str> {
    if caller.federated || !caller.plugin_id.is_empty() {
        bail!("{method}: only an agent's own session can do this");
    }
    claimed
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| anyhow!("{method}: only an agent's own session can do this"))
}

pub(crate) fn install(registrar: &mut Registrar, proposals: Arc<Proposals>) {
    let p = proposals.clone();
    registrar.typed(
        methods::TICKETS_PROPOSE,
        move |caller, call: ProposeCall| {
            let proposals = p.clone();
            async move {
                let session =
                    session(&caller, &call.caller_session_id, methods::TICKETS_PROPOSE)?.to_owned();
                let reason = call.reason.clone();
                proposals.propose(&session, &reason, call.wish()?).await
            }
        },
    );
    let p = proposals.clone();
    registrar.typed(
        methods::TICKETS_OWN_PROPOSALS,
        move |caller, call: OwnCall| {
            let proposals = p.clone();
            async move {
                let method = methods::TICKETS_OWN_PROPOSALS;
                Ok(proposals.own(session(&caller, &call.caller_session_id, method)?))
            }
        },
    );
    let p = proposals.clone();
    registrar.typed(
        methods::TICKETS_WITHDRAW_PROPOSAL,
        move |caller, call: WithdrawCall| {
            let proposals = p.clone();
            async move {
                let method = methods::TICKETS_WITHDRAW_PROPOSAL;
                proposals.withdraw(session(&caller, &call.caller_session_id, method)?, &call.id)
            }
        },
    );
    let p = proposals.clone();
    registrar.typed(methods::TICKETS_PROPOSALS, move |caller, _: NoParams| {
        let proposals = p.clone();
        async move {
            decider(&caller, methods::TICKETS_PROPOSALS)?;
            Ok(proposals.all())
        }
    });
    let p = proposals.clone();
    registrar.typed(
        methods::TICKETS_PROPOSAL_STATUS,
        move |caller, _: NoParams| {
            let proposals = p.clone();
            async move { Ok(proposals.status(decider(&caller, methods::TICKETS_PROPOSALS).is_ok())) }
        },
    );
    let p = proposals.clone();
    registrar.typed(
        methods::TICKETS_EDIT_PROPOSAL,
        move |caller, call: EditCall| {
            let proposals = p.clone();
            async move {
                owner(&caller, methods::TICKETS_EDIT_PROPOSAL)?;
                proposals.edit(&call.id, &call.revision, call.write).await
            }
        },
    );
    let p = proposals.clone();
    registrar.typed(
        methods::TICKETS_APPROVE_PROPOSAL,
        move |caller, call: ApproveCall| {
            let proposals = p.clone();
            async move {
                let by = decider(&caller, methods::TICKETS_APPROVE_PROPOSAL)?;
                proposals.approve(&call.id, &call.revision, by).await
            }
        },
    );
    let p = proposals.clone();
    registrar.typed(
        methods::TICKETS_REJECT_PROPOSAL,
        move |caller, call: RejectCall| {
            let proposals = p.clone();
            async move {
                let by = decider(&caller, methods::TICKETS_REJECT_PROPOSAL)?;
                proposals.reject(&call.id, &call.reason, by)
            }
        },
    );
    registrar.typed(
        methods::TICKETS_RESOLVE_PROPOSAL,
        move |caller, call: ResolveCall| {
            let proposals = proposals.clone();
            async move {
                let by = decider(&caller, methods::TICKETS_RESOLVE_PROPOSAL)?;
                proposals.resolve(&call.id, call.done, by)
            }
        },
    );
}

// All read strictly: a misspelled field is an error, never a proposal or a
// decision made without it.

/// `tickets.propose { change, key?, body?, status?, project?, issueType?,
/// title?, description?, parent?, fields?, reason }`. `callerSessionId` is
/// the hub's own stamp.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProposeCall {
    #[serde(default)]
    caller_session_id: Option<String>,
    change: Change,
    reason: String,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    issue_type: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    parent: Option<String>,
    #[serde(default)]
    fields: BTreeMap<String, FieldAnswer>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Change {
    Comment,
    Move,
    Create,
}

impl ProposeCall {
    /// What it asks for. A value the change has no use for is an error: the
    /// agent meant something else.
    fn wish(self) -> Result<Wish> {
        let given = [
            ("key", self.key.is_some()),
            ("body", self.body.is_some()),
            ("status", self.status.is_some()),
            ("project", self.project.is_some()),
            ("issueType", self.issue_type.is_some()),
            ("title", self.title.is_some()),
            ("description", self.description.is_some()),
            ("parent", self.parent.is_some()),
            ("fields", !self.fields.is_empty()),
        ];
        let (what, takes): (_, &[&str]) = match self.change {
            Change::Comment => ("a comment", &["key", "body"]),
            Change::Move => ("a move", &["key", "status", "fields"]),
            Change::Create => (
                "a new ticket",
                &[
                    "project",
                    "issueType",
                    "title",
                    "description",
                    "parent",
                    "fields",
                ],
            ),
        };
        if let Some((name, _)) = given
            .iter()
            .find(|(name, given)| *given && !takes.contains(name))
        {
            bail!("{what} takes no {name}; it takes {}", takes.join(", "));
        }
        let need = |value: Option<String>, name: &str| {
            value
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| anyhow!("{what} needs {name}"))
        };
        Ok(match self.change {
            Change::Comment => Wish::Comment {
                key: need(self.key, "key")?,
                body: need(self.body, "body")?,
            },
            Change::Move => Wish::Move {
                key: need(self.key, "key")?,
                status: need(self.status, "status")?,
                fields: self.fields,
            },
            Change::Create => Wish::Create {
                project: need(self.project, "project")?,
                issue_type: need(self.issue_type, "issueType")?,
                title: need(self.title, "title")?,
                description: self.description.unwrap_or_default(),
                parent: self.parent,
                fields: self.fields,
            },
        })
    }
}

/// `tickets.ownProposals {}`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OwnCall {
    #[serde(default)]
    caller_session_id: Option<String>,
}

/// `tickets.withdrawProposal { id }`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WithdrawCall {
    #[serde(default)]
    caller_session_id: Option<String>,
    id: String,
}

/// No parameters (anything sent is ignored).
#[derive(Deserialize)]
struct NoParams {}

/// `tickets.editProposal { id, revision, write }`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditCall {
    id: String,
    revision: String,
    write: Write,
}

/// `tickets.approveProposal { id, revision }`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApproveCall {
    id: String,
    revision: String,
}

/// `tickets.rejectProposal { id, reason? }`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RejectCall {
    id: String,
    #[serde(default)]
    reason: String,
}

/// `tickets.resolveProposal { id, done }`: whether the user found it there.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResolveCall {
    id: String,
    done: bool,
}
