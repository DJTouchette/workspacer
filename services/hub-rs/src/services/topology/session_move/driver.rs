//! Drives a move: the hub its user is at asks the source and the target, one
//! of which it is itself, for one step after another.
//!
//! What was reached is on disk before the next step begins. A move that ends
//! early stops: the user continues or cancels it, and after a restart nothing
//! goes on by itself.
use super::{
    super::remote_dispatch::{Directory, Journal, Provider, now},
    MAX_BYTES, MoveError, NotSent,
    host::{BRIEF_MAX, Brief, Launch, Notes},
    journal::{expired, lock},
    parts::{
        Answer, Begun, Discarded, Landed, Parts, Seen, Who, plain, plain_launch, stays_behind,
    },
};
use crate::{
    Handle,
    federation::Routes,
    protocol::Event,
    services::{
        platform::paths,
        scheduling::work_queue::project_links::{resolve, same_path},
    },
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::watch;
use workspacer_kernel::{events, methods};

const OPEN_MAX: usize = 4;
/// Finished moves the list keeps.
const LISTED: usize = 50;
/// How often a call is made while the link gives no answer.
const TRIES: u32 = 6;
/// How long one step may go on on the other side.
const STEP: Duration = Duration::from_secs(60 * 60);
/// How long the check may take.
const CHECK: Duration = Duration::from_secs(80);
/// For whether the two copies belong together, which is only asked to say it
/// early: without an answer the move goes on and `moves.pack` decides.
const TOGETHER: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum State {
    /// Reading the source and writing the notes for the new agent.
    Checking,
    Packed,
    Sending,
    /// The new folder is there and holds the same.
    Unpacked,
    /// The new session runs.
    Started,
    Done,
    Stopped,
    Cancelled,
}

impl State {
    fn over(self) -> bool {
        matches!(self, Self::Done | Self::Cancelled)
    }
}

/// A move as the journal has it and as clients see it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Move {
    pub move_id: String,
    pub session_id: String,
    pub title: String,
    /// The links to the two hubs; empty for this one.
    pub from: String,
    pub to: String,
    /// The folders of the project on both sides.
    pub source_folder: String,
    pub project: String,
    pub launch: Launch,
    pub brief: Brief,
    pub state: State,
    /// How far it got; `state` says less once it stopped.
    pub reached: State,
    /// Why it stopped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// Whether the target was told of it, and asked to start the session.
    pub told_target: bool,
    pub asked_to_start: bool,
    pub cancelling: bool,
    pub sent_bytes: u64,
    pub total_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_session_id: Option<String>,
    /// On the target: the new agent's notes, if it may not have got them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes_file: Option<String>,
    /// The source went on during the move, so it is not marked.
    pub source_changed: bool,
    /// What its user should know, in sentences.
    pub notes: Vec<String>,
    pub at: i64,
    pub updated_at: i64,
    /// A session of it was deleted from History meanwhile: this goes when the
    /// move is over.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deleted: bool,
}

/// Why a step did not come to its end.
enum Fail {
    /// The other side, or this one, decided so.
    Refused(String),
    /// Nobody answered: what was asked may have been done.
    Lost(String),
    /// The other hub does not know the call, or does not allow it.
    Shut(String),
    Cancelled,
}

impl From<anyhow::Error> for Fail {
    fn from(error: anyhow::Error) -> Self {
        Self::Refused(format!("{error:#}"))
    }
}

impl From<Fail> for anyhow::Error {
    fn from(fail: Fail) -> Self {
        match fail {
            Fail::Refused(why) | Fail::Lost(why) | Fail::Shut(why) => anyhow::Error::msg(why),
            Fail::Cancelled => anyhow::Error::msg("The move was cancelled."),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Ask {
    session_id: String,
    #[serde(default)]
    from: String,
    #[serde(default)]
    to: String,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    brief: Brief,
    #[serde(default)]
    full_access: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Named {
    move_id: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Candidate {
    path: String,
    name: String,
    remote: Option<String>,
    /// `remote` (the same origin) or `name` (only the same name).
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Checked {
    session_id: String,
    title: String,
    from: String,
    to: String,
    source_folder: String,
    source_project: String,
    source_branch: Option<String>,
    /// The project there; `None` when the user has to pick one of
    /// `candidates`.
    project: Option<String>,
    candidates: Vec<Candidate>,
    changed_files: u64,
    changed_bytes: u64,
    provider: String,
    /// How the new session will ask, in the provider's own words.
    permission_mode: String,
    /// Whether this session asks nobody, and whether the new one will.
    full_access_now: bool,
    full_access: bool,
    stays_behind: Value,
    notes: Vec<String>,
    #[serde(skip)]
    launch: Launch,
}

pub(super) struct Driver {
    parts: Arc<Parts>,
    routes: Routes,
    hub: Handle,
    moves: Journal<Move>,
    /// The moves that are going on, with what cancels each and its progress.
    running: Mutex<HashMap<String, Running>>,
}

struct Running {
    cancel: watch::Sender<bool>,
    sent: u64,
    told: Instant,
}

/// The name of a machine in a sentence.
fn named(hub: &str) -> &str {
    if hub.is_empty() { "this computer" } else { hub }
}

/// The longest text an answer may have, and the longest name in a list.
const TEXT_MAX: usize = 4000;
const NAME_MAX: usize = 300;
const LIST_MAX: usize = 1000;

/// Text without what a screen or a terminal would act on.
fn clean(text: &str, max: usize) -> String {
    let acts = |c: char| {
        c.is_control()
            || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    let mut clean: String = text
        .chars()
        .take(max)
        .map(|c| if acts(c) { ' ' } else { c })
        .collect();
    if text.chars().nth(max).is_some() {
        clean.push('…');
    }
    clean
}

/// Every text and list of an answer, before any of it is kept or shown.
fn clean_all(value: &mut Value) {
    match value {
        Value::String(text) => *text = clean(text, TEXT_MAX),
        Value::Array(list) => {
            list.truncate(LIST_MAX);
            for value in list {
                match value {
                    Value::String(name) => *name = clean(name, NAME_MAX),
                    value => clean_all(value),
                }
            }
        }
        Value::Object(fields) => fields.values_mut().for_each(clean_all),
        _ => {}
    }
}

/// `method`'s answer as this hub may use it. What only passes through to the
/// other part is checked there, and has to arrive as it is.
fn received(method: &str, mut answer: Value) -> Value {
    match method {
        methods::MOVES_READ | methods::MOVES_PACK | methods::MOVES_HAVE => {}
        methods::MOVES_BRIEF => {
            let text = answer["text"].as_str().unwrap_or("");
            let mut text = text.replace(|c: char| c.is_control() && c != '\n' && c != '\t', " ");
            text.truncate(text.floor_char_boundary(BRIEF_MAX));
            let mut instead = answer["instead"].take();
            clean_all(&mut instead);
            answer = json!({"text": text, "instead": instead});
        }
        _ => clean_all(&mut answer),
    }
    answer
}

/// What stays behind, spelled as the rest of an answer to a client is.
fn for_clients(stays: &NotSent) -> Value {
    json!({
        "ignored": {
            "count": stays.ignored.names.count,
            "names": stays.ignored.names.names,
            "bytes": stays.ignored.bytes,
            "bytesComplete": stays.ignored.bytes_complete,
        },
        "stashes": stays.stashes,
        "branches": stays.branches,
        "tags": stays.tags,
        "lfsFiles": stays.lfs_files,
        "lfsContents": stays.lfs_contents,
        "lfsUnchecked": stays.lfs_unchecked,
        "submodules": stays.submodules,
        "submodulesUnproven": stays.submodules_unproven,
        "emptyFolders": stays.empty_folders,
        "unmarkedFiles": stays.unmarked_files,
        "lineEndings": stays.line_endings,
    })
}

impl Driver {
    pub fn open(
        parts: Arc<Parts>,
        directory: &Path,
        routes: Routes,
        hub: Handle,
    ) -> Result<Arc<Self>> {
        let moves = Journal::open(directory.join("moves.json"), |row: &Move| {
            Ok(row.move_id.clone())
        })?;
        moves.change(|rows| {
            for row in rows.values_mut().filter(|row| !row.state.over()) {
                row.cancelling = false;
                if row.state != State::Stopped {
                    row.state = State::Stopped;
                    row.why = Some(
                        "Workspacer was closed during this move. Continue it, or cancel it.".into(),
                    );
                }
            }
            Ok(())
        })?;
        Ok(Arc::new(Self {
            parts,
            routes,
            hub,
            moves,
            running: Mutex::default(),
        }))
    }

    /// Ask `place` for one step until it is done.
    async fn ask<T: DeserializeOwned>(
        &self,
        place: &str,
        method: &'static str,
        params: Value,
        cancel: Option<&mut watch::Receiver<bool>>,
        within: Duration,
    ) -> Result<T, Fail> {
        let asked = self.ask_until_done(place, method, params, within);
        let answer = match cancel {
            Some(cancel) => tokio::select! {
                biased;
                _ = cancel.wait_for(|cancelled| *cancelled) => return Err(Fail::Cancelled),
                answer = asked => answer?,
            },
            None => asked.await?,
        };
        serde_json::from_value(received(method, answer)).map_err(|_| {
            Fail::Refused(format!(
                "{} answered something this computer does not understand. Update Workspacer on both.",
                named(place)
            ))
        })
    }

    /// Whether the work of the session can be put on `project`, there.
    async fn belong_together(
        &self,
        ask: &Ask,
        project: &str,
        left: impl Fn() -> Duration,
    ) -> Result<(), Fail> {
        let of = json!({"project": project});
        let have: Have = self
            .ask(&ask.to, methods::MOVES_HAVE, of, None, left())
            .await?;
        let of = json!({"sessionId": ask.session_id, "have": have.ids});
        self.ask::<Value>(&ask.from, methods::MOVES_LOOK, of, None, left())
            .await?;
        Ok(())
    }

    async fn ask_until_done(
        &self,
        place: &str,
        method: &'static str,
        params: Value,
        within: Duration,
    ) -> Result<Value, Fail> {
        let end = Instant::now() + within;
        let mut lost = 0;
        loop {
            let answer = if place.is_empty() {
                let who = Who::here();
                Ok(self.parts.answer(&who, method, params.clone()).await)
            } else {
                let answer = self.routes.forward(place, method, params.clone()).await;
                match answer.map(serde_json::from_value::<Answer>) {
                    Ok(Ok(answer)) => Ok(answer),
                    Ok(Err(_)) => Ok(Answer::Refused(format!(
                        "{place} answered something this computer does not understand. Update Workspacer on both."
                    ))),
                    Err(error) => Err(error.to_string()),
                }
            };
            match answer {
                Ok(Answer::Done(value)) => return Ok(value),
                Ok(Answer::Refused(why)) => {
                    return Err(Fail::Refused(clean(&why, TEXT_MAX)));
                }
                Ok(Answer::Working) if Instant::now() > end => {
                    return Err(Fail::Lost(format!(
                        "{} did not finish in time.",
                        named(place)
                    )));
                }
                // The wait was on the other side; this keeps a hub that does
                // not wait from being asked without a pause.
                Ok(Answer::Working) => tokio::time::sleep(Duration::from_millis(100)).await,
                Err(error) if !self.routes.has_peer(place) => {
                    tracing::debug!(%error, "a move asked a hub that is not linked");
                    return Err(Fail::Shut(format!(
                        "This computer has no link named {place}."
                    )));
                }
                Err(error) if error.contains("no provider for") => {
                    return Err(Fail::Shut(format!(
                        "{place} cannot take part in this move. Its Workspacer may be too old: update it. It also has to be able to run agents."
                    )));
                }
                Err(error) if error.contains("not authorized") => {
                    return Err(Fail::Shut(format!(
                        "The link to {place} does not have Full control there, which a move needs."
                    )));
                }
                Err(error) => {
                    lost += 1;
                    tracing::debug!(%error, method, "a move got no answer");
                    if lost >= TRIES || Instant::now() > end {
                        return Err(Fail::Lost(format!(
                            "{place} does not answer. Is it on, and is it connected?"
                        )));
                    }
                    tokio::time::sleep(Duration::from_millis(250 << lost)).await;
                }
            }
        }
    }

    // What the user asks.

    pub async fn check(&self, ask: &Ask) -> Result<Checked> {
        ensure!(
            ask.from.is_empty() != ask.to.is_empty(),
            "A move goes between this computer and one that is linked to it."
        );
        let peer = if ask.to.is_empty() {
            &ask.from
        } else {
            &ask.to
        };
        ensure!(
            self.routes.has_peer(peer),
            "This computer has no link named {peer}."
        );
        self.may_send(&ask.to)?;
        let end = Instant::now() + CHECK;
        let session = json!({"sessionId": ask.session_id});
        let (seen, there) = tokio::join!(
            self.ask::<Seen>(&ask.from, methods::MOVES_LOOK, session, None, CHECK),
            self.ask::<There>(&ask.to, methods::MOVES_FOLDERS, json!({}), None, CHECK),
        );
        let (seen, there) = (seen?, there?);
        plain(&ask.session_id, 200)?;
        plain_launch(&seen.launch)?;
        let provider = seen.launch.provider.clone();
        let place = named(&ask.to);
        let mut notes = Vec::new();
        if ask.brief == Brief::Agent {
            notes.push(format!(
                "If it is still running, the agent on {} writes the notes for the new session. That adds a turn to its conversation and uses tokens, and the agent could change files while it does.",
                named(&ask.from)
            ));
        }
        match there.providers.iter().find(|p| p.provider == provider) {
            Some(found) if found.found && found.authenticated == Some(false) => {
                bail!("{provider} is not logged in on {place}. Log in there first.")
            }
            Some(found) if found.found => {
                if found.authenticated.is_none() {
                    notes.push(format!(
                        "It is not certain that {provider} is logged in on {place}."
                    ));
                }
            }
            _ => bail!("{provider} is not installed on {place}. Install it there first."),
        }
        let (project, candidates) = self.find_project(ask, &seen, there.projects)?;
        if let Some(project) = &project {
            // Said before the agent spends a turn on its notes. A source with
            // an older hub does not know the question: it looks at the whole
            // folder again, which may take too long, and says it later.
            let left = || end.saturating_duration_since(Instant::now()).min(TOGETHER);
            match self.belong_together(ask, project, left).await {
                Err(Fail::Lost(why)) => tracing::debug!(%why, "a move's projects not compared"),
                answer => answer?,
            }
        }
        ensure!(
            !ask.full_access || seen.launch.full_access,
            "The new session cannot have more access than this one, which asks for permission."
        );
        if seen.launch.full_access && !ask.full_access {
            notes.push(
                "This session runs without asking for permission. The new one will ask.".into(),
            );
        }
        if seen.background_tasks > 0 {
            notes.push(format!(
                "Commands the agent left running stay on {}.",
                named(&ask.from)
            ));
        }
        let behind = stays_behind(&seen.look.stays_behind);
        if !behind.is_empty() {
            notes.push(format!("These do not come along: {}.", behind.join("; ")));
        }
        let launch = Launch {
            full_access: ask.full_access,
            ..seen.launch.clone()
        };
        Ok(Checked {
            session_id: ask.session_id.clone(),
            title: launch.label.clone(),
            from: ask.from.clone(),
            to: ask.to.clone(),
            source_folder: seen.folder,
            source_project: seen.project,
            source_branch: seen.look.branch,
            project,
            candidates,
            changed_files: seen.look.changed_files,
            changed_bytes: seen.look.changed_bytes,
            provider,
            permission_mode: launch.permission_mode.clone(),
            full_access_now: seen.launch.full_access,
            full_access: ask.full_access,
            stays_behind: for_clients(&seen.look.stays_behind),
            notes,
            launch,
        })
    }

    /// Work goes only to a hub its owner lets run work from here.
    fn may_send(&self, to: &str) -> Result<()> {
        ensure!(
            to.is_empty() || self.routes.dispatch_enabled(to),
            "This computer may not run work on {to}. Turn that on in the settings of the link first."
        );
        Ok(())
    }

    fn find_project(
        &self,
        ask: &Ask,
        seen: &Seen,
        projects: Vec<Directory>,
    ) -> Result<(Option<String>, Vec<Candidate>)> {
        if let Some(picked) = &ask.project {
            let found = projects.iter().find(|p| p.path.as_str() == picked.as_str());
            let found = found.with_context(|| {
                format!("{picked} is not one of the projects on {}.", named(&ask.to))
            })?;
            return Ok((Some(found.path.as_str().to_owned()), Vec::new()));
        }
        // A saved link pairs a folder here with one there, whichever way the
        // work goes.
        let link = self.parts.host.project_links().into_iter().find_map(|l| {
            let (here, there) = (l.local_path, l.peer_path);
            if ask.from.is_empty() {
                (l.peer == ask.to && same_path(here.as_str(), &seen.project)).then_some(there)
            } else {
                (l.peer == ask.from && same_path(there.as_str(), &seen.project)).then_some(here)
            }
        });
        let link = link.as_ref().map(|path| path.as_str());
        let remote = seen.remote.as_deref();
        // The same path on two machines may be two projects.
        let choices: Vec<_> = projects
            .iter()
            .filter(|p| {
                !same_path(p.path.as_str(), &seen.project)
                    || p.remote.as_deref() == remote
                    || link == Some(p.path.as_str())
            })
            .cloned()
            .collect();
        let resolved = resolve(&seen.project, remote, link, &choices);
        if let Some(found) = resolved.path {
            return Ok((Some(found.as_str().to_owned()), Vec::new()));
        }
        let mut candidates: Vec<_> = projects
            .into_iter()
            .map(|project| Candidate {
                why: resolved
                    .suggestions
                    .iter()
                    .find(|s| s.path == project.path)
                    .map(|s| s.why),
                name: project.display_name(),
                path: project.path.as_str().to_owned(),
                remote: project.remote,
            })
            .collect();
        candidates.sort_by_key(|candidate| match candidate.why {
            Some("remote") => 0,
            Some(_) => 1,
            None => 2,
        });
        ensure!(
            !candidates.is_empty(),
            "There is no project on {} to put this work in. Clone the project there first.",
            named(&ask.to)
        );
        Ok((None, candidates))
    }

    pub async fn begin(self: &Arc<Self>, ask: Ask) -> Result<Value> {
        self.none_open(&self.moves.list(), &ask)?;
        let checked = self.check(&ask).await?;
        let project = checked.project.clone().with_context(|| {
            format!(
                "It is not clear which project on {} this work belongs to. Pick one.",
                named(&ask.to)
            )
        })?;
        let row = Move {
            move_id: uuid::Uuid::new_v4().to_string(),
            session_id: checked.session_id,
            title: checked.title,
            from: checked.from,
            to: checked.to,
            source_folder: checked.source_folder,
            project,
            launch: checked.launch,
            brief: ask.brief,
            state: State::Checking,
            reached: State::Checking,
            why: None,
            told_target: false,
            asked_to_start: false,
            cancelling: false,
            sent_bytes: 0,
            total_bytes: 0,
            folder: None,
            branch: None,
            digest: None,
            new_session_id: None,
            notes_file: None,
            source_changed: false,
            notes: checked.notes,
            at: now(),
            updated_at: now(),
            deleted: false,
        };
        let id = row.move_id.clone();
        let mut running = lock(&self.running);
        self.moves.change(|rows| {
            let open: Vec<_> = rows.values().cloned().collect();
            self.none_open(&open, &ask)?;
            rows.insert(id.clone(), row);
            let mut over: Vec<_> = rows
                .values()
                .filter(|row| row.state.over())
                .map(|row| (row.updated_at, row.move_id.clone()))
                .collect();
            over.sort_unstable();
            for (_, id) in over.iter().rev().skip(LISTED) {
                rows.remove(id);
            }
            Ok(())
        })?;
        self.run(&mut running, &id, false);
        Ok(json!({"moveId": id}))
    }

    fn none_open(&self, rows: &[Move], ask: &Ask) -> Result<()> {
        let open: Vec<_> = rows.iter().filter(|row| !row.state.over()).collect();
        ensure!(
            !open
                .iter()
                .any(|row| row.session_id == ask.session_id && row.from == ask.from),
            "This session is already being moved. Continue or cancel that move first."
        );
        ensure!(
            open.len() < OPEN_MAX,
            "Too many moves are not finished yet. Continue or cancel one of them first."
        );
        Ok(())
    }

    pub fn list(&self) -> Value {
        let running = lock(&self.running);
        let mut rows = self.moves.list();
        rows.sort_by_key(|row| std::cmp::Reverse(row.at));
        for row in &mut rows {
            if let Some(running) = running.get(&row.move_id) {
                row.sent_bytes = row.sent_bytes.max(running.sent);
            } else if !row.state.over() {
                row.cancelling = false;
                if row.state != State::Stopped {
                    row.state = State::Stopped;
                    row.why = Some(
                        "This move stopped, and the reason could not be saved. Is the disk full? Continue it, or cancel it.".into(),
                    );
                }
            }
        }
        json!({"moves": rows})
    }

    pub fn resume(self: &Arc<Self>, named: &Named) -> Result<Value> {
        // Whether it goes on is what `running` says: that it stopped may not
        // have reached the disk.
        let mut running = lock(&self.running);
        let row = self.get(&named.move_id)?;
        ensure!(row.state != State::Done, "This move is finished.");
        ensure!(
            row.state != State::Cancelled,
            "This move was cancelled. Start a new one."
        );
        ensure!(
            !running.contains_key(&row.move_id),
            if row.cancelling {
                "This move is being cancelled."
            } else {
                "This move is going on already."
            }
        );
        // One that has started a session there only tells the source so.
        if row.reached < State::Started {
            self.may_send(&row.to)?;
        }
        self.reached(&row.move_id, row.reached)?;
        self.run(&mut running, &row.move_id, false);
        Ok(json!({"moveId": row.move_id}))
    }

    pub fn cancel(self: &Arc<Self>, named: &Named) -> Result<Value> {
        let mut running = lock(&self.running);
        let row = self.get(&named.move_id)?;
        ensure!(!row.state.over(), "This move is over already.");
        ensure!(
            row.reached < State::Started,
            "The new session has started, so the move cannot be cancelled any more. Continue it to finish."
        );
        // A move that ends in this moment stays as it ended.
        self.change(&row.move_id, |row| {
            row.cancelling = !row.state.over();
            if row.cancelling && row.state == State::Stopped {
                // It is at work again, though only to undo what was done.
                row.state = row.reached;
                row.why = None;
            }
        })?;
        match running.get(&row.move_id) {
            Some(running) => {
                running.cancel.send_replace(true);
            }
            None => self.run(&mut running, &row.move_id, true),
        }
        Ok(json!({"moveId": row.move_id}))
    }

    fn get(&self, id: &str) -> Result<Move> {
        self.moves.get(id).context("There is no such move.")
    }

    fn change(&self, id: &str, change: impl FnOnce(&mut Move)) -> Result<Move> {
        let row = self.moves.change(|rows| {
            let row = rows.get_mut(id).context("There is no such move.")?;
            change(row);
            row.updated_at = now();
            let row = row.clone();
            if row.deleted && row.state.over() {
                rows.remove(id);
            }
            Ok(row)
        })?;
        self.tell();
        Ok(row)
    }

    /// The sessions of this hub in a move that is not over.
    pub fn unfinished(&self) -> std::collections::BTreeSet<String> {
        let mut ids = std::collections::BTreeSet::new();
        for row in self.moves.list() {
            if row.state.over() {
                continue;
            }
            if row.from.is_empty() {
                ids.insert(row.session_id);
            }
            if row.to.is_empty() {
                ids.extend(row.new_session_id);
            }
        }
        ids
    }

    /// Session `id` on `hub` (empty for this one) was deleted from History:
    /// drop the moves it was part of, which name it. One that is not over
    /// keeps what it needs until it is. Whether there was any.
    pub fn forget(&self, hub: &str, id: &str) -> Result<bool> {
        let part = |row: &Move| {
            row.from == hub && row.session_id == id
                || row.to == hub && row.new_session_id.as_deref() == Some(id)
        };
        if !self
            .moves
            .list()
            .iter()
            .any(|row| part(row) && !row.deleted)
        {
            return Ok(false);
        }
        self.moves.change(|rows| {
            rows.retain(|_, row| !(part(row) && row.state.over()));
            for row in rows.values_mut().filter(|row| part(row)) {
                row.deleted = true;
            }
            Ok(())
        })?;
        self.tell();
        Ok(true)
    }

    /// The event says nothing: it reaches linked hubs, and they need not know.
    fn tell(&self) {
        let event = Event::new(events::SESSIONS_MOVES_CHANGED, "moves", json!({}));
        let _ = self.hub.publish(event);
    }

    // The move itself.

    /// Go on with move `id`, or undo it, in a task of its own.
    fn run(self: &Arc<Self>, running: &mut HashMap<String, Running>, id: &str, undo: bool) {
        let (cancel, mut cancelled) = watch::channel(undo);
        running.insert(
            id.to_owned(),
            Running {
                cancel,
                sent: 0,
                told: Instant::now(),
            },
        );
        let (driver, id) = (self.clone(), id.to_owned());
        lock(&self.parts.tasks).spawn(async move {
            let mut result = if undo {
                driver.undo(&id).await
            } else {
                driver.drive(&id, &mut cancelled).await
            };
            let mut undone = undo;
            loop {
                {
                    let mut running = lock(&driver.running);
                    // Also when it was asked for while the last step failed.
                    let cancel = !undone
                        && result.is_err()
                        && *cancelled.borrow()
                        && driver
                            .get(&id)
                            .is_ok_and(|row| row.reached < State::Started);
                    if !cancel {
                        if let Err(fail) = result {
                            driver.stopped(&id, fail);
                        }
                        running.remove(&id);
                        break;
                    }
                }
                undone = true;
                result = driver.undo(&id).await;
            }
            driver.tell();
        });
        self.tell();
    }

    fn stopped(&self, id: &str, fail: Fail) {
        let why = anyhow::Error::from(fail).to_string();
        let stopped = self.change(id, |row| {
            row.state = State::Stopped;
            row.why = Some(why);
            row.cancelling = false;
        });
        if let Err(error) = stopped {
            tracing::warn!(%error, "a stopped move was not recorded");
        }
    }

    fn reached(&self, id: &str, state: State) -> Result<Move> {
        self.change(id, |row| {
            row.state = state;
            row.reached = row.reached.max(state);
            row.why = None;
        })
    }

    async fn drive(&self, id: &str, cancel: &mut watch::Receiver<bool>) -> Result<(), Fail> {
        let mut row = self.get(id)?;
        row = self.reached(id, row.reached)?;
        if row.reached < State::Unpacked {
            row = self.carry(row, cancel).await?;
        }
        if row.reached < State::Started {
            row = self.start(row, cancel).await?;
        }
        self.finish(&row).await
    }

    /// Everything up to the folder on the target.
    async fn carry(&self, row: Move, cancel: &mut watch::Receiver<bool>) -> Result<Move, Fail> {
        let id = row.move_id.as_str();
        // Before anything is packed: the agent that writes it may change files.
        self.brief(&row, cancel).await?;
        let project = json!({"project": row.project});
        let have: Have = self
            .ask(&row.to, methods::MOVES_HAVE, project, Some(cancel), STEP)
            .await?;
        let params = json!({"moveId": id, "sessionId": row.session_id, "have": have.ids});
        let packed: Packed = self
            .ask(&row.from, methods::MOVES_PACK, params, Some(cancel), STEP)
            .await?;
        let damaged = || {
            let damaged = MoveError::Damaged("its description is not complete".into());
            Fail::Refused(damaged.to_string())
        };
        let (Some(digest), Some(size)) = (
            packed.manifest["digest"].as_str().map(str::to_owned),
            packed.manifest["data"]["size"].as_u64(),
        ) else {
            return Err(damaged());
        };
        plain(&digest, 200)?;
        if size > MAX_BYTES {
            let limit = MAX_BYTES;
            let large = MoveError::TooLarge { bytes: size, limit };
            return Err(Fail::Refused(large.to_string()));
        }
        // The check could not know all of it, as the tags that stay.
        let mut stays = packed.manifest["not_sent"].clone();
        clean_all(&mut stays);
        let stays: NotSent = serde_json::from_value(stays).map_err(|_| damaged())?;
        let behind = stays_behind(&stays);
        self.change(id, |row| {
            let new = |what: &&String| !row.notes.iter().any(|note| note.contains(*what));
            let new: Vec<_> = behind.iter().filter(new).map(String::as_str).collect();
            if !new.is_empty() {
                row.notes
                    .push(format!("These did not come along: {}.", new.join("; ")));
            }
            row.total_bytes = size;
            row.digest = Some(digest.clone());
            row.told_target = true;
        })?;
        self.reached(id, State::Packed)?;
        let receive = json!({
            "moveId": id,
            "project": row.project,
            "sessionId": row.session_id,
            "from": row.from,
            "manifest": packed.manifest,
        });
        self.reached(id, State::Sending)?;
        let mut wrong = 0;
        let mut at = self.offset(&row, &receive, cancel).await?;
        while at < size {
            let params = json!({"moveId": id, "offset": at});
            let chunk: Chunk = self
                .ask(&row.from, methods::MOVES_READ, params, Some(cancel), STEP)
                .await?;
            let params = json!({"moveId": id, "offset": at, "data": chunk.data});
            let written: Result<Offset, Fail> = self
                .ask(&row.to, methods::MOVES_WRITE, params, Some(cancel), STEP)
                .await;
            at = match written {
                Ok(written) if written.offset > at => {
                    wrong = 0;
                    written.offset
                }
                // Written, and the answer lost: ask how much is there.
                Err(Fail::Refused(_)) | Ok(_) if wrong < 3 => {
                    wrong += 1;
                    self.offset(&row, &receive, cancel).await?
                }
                Ok(_) => {
                    return Err(Fail::Refused(format!(
                        "{} did not keep what was sent to it.",
                        named(&row.to)
                    )));
                }
                Err(fail) => return Err(fail),
            };
            self.progress(id, at);
        }
        let landed: Landed = self
            .ask(
                &row.to,
                methods::MOVES_UNPACK,
                json!({"moveId": id}),
                Some(cancel),
                STEP,
            )
            .await?;
        if landed.digest != digest {
            return Err(Fail::Refused(format!(
                "What arrived on {} is not what was sent.",
                named(&row.to)
            )));
        }
        self.change(id, |row| {
            row.sent_bytes = size;
            row.folder = Some(paths::plain_path(&landed.folder.to_string_lossy()));
            row.branch = Some(landed.branch);
            if landed.subfolder_missing {
                row.notes.push("The folder the session works in is empty or ignored by git, so it did not come along. The new session starts in the top folder of the project.".into());
            }
            if landed.executable_bits_lost > 0 {
                row.notes.push(format!(
                    "{} files are no longer marked as programs there, because that computer has no such mark.",
                    landed.executable_bits_lost
                ));
            }
        })?;
        Ok(self.reached(id, State::Unpacked)?)
    }

    async fn brief(&self, row: &Move, cancel: &mut watch::Receiver<bool>) -> Result<String, Fail> {
        let params = json!({
            "moveId": row.move_id,
            "sessionId": row.session_id,
            "kind": row.brief,
            // Once something was packed, the source has to know this move.
            "digest": row.digest,
        });
        let notes: Notes = self
            .ask(&row.from, methods::MOVES_BRIEF, params, Some(cancel), STEP)
            .await?;
        if let Some(why) = notes.instead {
            let note = format!(
                "The summary you chose could not be written, so the new agent got one that Workspacer put together: {why}"
            );
            self.change(&row.move_id, |row| row.notes.push(note))?;
        }
        Ok(notes.text)
    }

    async fn offset(
        &self,
        row: &Move,
        receive: &Value,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<u64, Fail> {
        let receive = receive.clone();
        let there: Offset = self
            .ask(&row.to, methods::MOVES_RECEIVE, receive, Some(cancel), STEP)
            .await?;
        self.progress(&row.move_id, there.offset);
        Ok(there.offset)
    }

    fn progress(&self, id: &str, sent: u64) {
        let mut running = lock(&self.running);
        let Some(running) = running.get_mut(id) else {
            return;
        };
        running.sent = sent;
        if running.told.elapsed() >= Duration::from_secs(1) {
            running.told = Instant::now();
            self.tell();
        }
    }

    async fn start(&self, row: Move, cancel: &mut watch::Receiver<bool>) -> Result<Move, Fail> {
        let id = row.move_id.as_str();
        if row.asked_to_start {
            // It may run already, and then the source has no say in it.
            let params = json!({"moveId": id});
            let begun: Option<Begun> = self
                .ask(&row.to, methods::MOVES_START, params, Some(cancel), STEP)
                .await?;
            if let Some(begun) = begun {
                self.begun(&row, begun)?;
                return Ok(self.reached(id, State::Started)?);
            }
        }
        // Also asks the source whether it still has this move open, and packed
        // as what arrived: else nobody could mark it later.
        let brief = self.brief(&row, cancel).await?;
        if *cancel.borrow() {
            return Err(Fail::Cancelled);
        }
        self.change(id, |row| row.asked_to_start = true)?;
        let params = json!({"moveId": id, "brief": brief, "launch": row.launch});
        // Not cut short by a cancel: it either starts or says that it did not.
        let begun: Begun = self
            .ask(&row.to, methods::MOVES_START, params, None, STEP)
            .await?;
        self.begun(&row, begun)?;
        Ok(self.reached(id, State::Started)?)
    }

    /// The new session runs. Nothing starts another one from here on.
    fn begun(&self, row: &Move, begun: Begun) -> Result<Move> {
        plain(&begun.session_id, 200)?;
        self.change(&row.move_id, |row| {
            row.new_session_id = Some(begun.session_id);
            row.reached = State::Started;
            if !begun.setup_failed.is_empty() {
                row.notes.push(format!(
                    "The project's setup commands failed there: {}",
                    begun.setup_failed
                ));
            }
            if let Some(file) = begun.notes_file {
                let file = paths::plain_path(&file.to_string_lossy());
                row.notes.push(format!(
                    "The new session may not have got its notes. They are on {} for 7 days, in {file}: tell the agent to read that file.",
                    named(&row.to)
                ));
                row.notes_file = Some(file);
            }
        })
    }

    /// Tell the source where it goes on.
    async fn finish(&self, row: &Move) -> Result<(), Fail> {
        let params = json!({
            "moveId": row.move_id,
            "to": row.to,
            "sessionId": row.new_session_id,
            "digest": row.digest,
        });
        let released = self
            .ask::<Release>(&row.from, methods::MOVES_RELEASE, params, None, STEP)
            .await;
        // Asking again would not help; the work goes on over there. A link
        // that has too little access can be put right, and then it is asked.
        let unmarked = match &released {
            Ok(released) if released.unknown => {
                Some("That computer does not know this move any more.")
            }
            Err(Fail::Shut(why)) if !self.routes.has_peer(&row.from) => Some(why.as_str()),
            _ => None,
        };
        if let Some(why) = unmarked {
            let note = format!(
                "The session on {} could not be marked as continued. {why}",
                named(&row.from)
            );
            self.change(&row.move_id, |row| row.notes.push(note))?;
        }
        let changed = match released {
            Ok(released) => released.changed,
            Err(_) if unmarked.is_some() => false,
            Err(fail) => return Err(fail),
        };
        self.change(&row.move_id, |row| {
            if std::mem::take(&mut row.cancelling) {
                let late = "The new session had started already, so the move was not cancelled.";
                row.notes.push(late.into());
            }
            row.source_changed = changed;
            if changed {
                row.notes.push(format!(
                    "The session on {} went on during the move, so it is not marked as continued. The new session does not have what came after.",
                    named(&row.from)
                ));
            }
        })?;
        self.reached(&row.move_id, State::Done)?;
        Ok(())
    }

    /// Remove what the move made, on both sides.
    async fn undo(&self, id: &str) -> Result<(), Fail> {
        let row = self.get(id)?;
        if row.state.over() {
            return Ok(());
        }
        let only = json!({"moveId": id});
        let mut notes = Vec::new();
        if row.told_target {
            let discarded = self
                .ask::<Discarded>(&row.to, methods::MOVES_DISCARD, only.clone(), None, STEP)
                .await;
            match discarded {
                Ok(Discarded {
                    begun: Some(begun), ..
                }) => {
                    self.begun(&row, begun)?;
                    return Err(Fail::Refused(
                        "The new session had started already, so the move cannot be cancelled any more. Continue it to finish.".into(),
                    ));
                }
                Ok(Discarded { kept, .. }) => {
                    if let Some(kept) = kept {
                        notes.push(format!(
                            "The folder {} on {} was left there, because it was used meanwhile.",
                            paths::plain_path(&kept.to_string_lossy()),
                            named(&row.to)
                        ));
                    }
                }
                // A session may run there, and nobody else will say so.
                Err(Fail::Lost(why) | Fail::Shut(why))
                    if row.asked_to_start && self.routes.has_peer(&row.to) =>
                {
                    return Err(Fail::Refused(format!(
                        "It is not known whether the new session started. {why} Cancel again when it answers."
                    )));
                }
                Err(Fail::Lost(_) | Fail::Shut(_)) => {
                    notes.push(format!(
                        "{} did not answer. It removes what was sent to it after 7 days.",
                        row.to
                    ));
                    if row.asked_to_start {
                        notes.push(format!(
                            "It is not known whether the new session started. Look for it on {}.",
                            row.to
                        ));
                    }
                }
                Err(fail) => return Err(fail),
            }
        }
        let dropped = self
            .ask::<Value>(&row.from, methods::MOVES_DROP, only, None, STEP)
            .await;
        if let Err(fail) = dropped {
            let error = anyhow::Error::from(fail);
            tracing::debug!(%error, "the source of a cancelled move did not answer");
            notes.push(format!(
                "{} did not answer. It removes its temporary copy after 7 days.",
                named(&row.from)
            ));
        }
        self.change(id, |row| {
            row.cancelling = false;
            row.notes = notes;
        })?;
        self.reached(id, State::Cancelled)?;
        Ok(())
    }

    /// End the moves nobody continued for so long that the other side has
    /// removed its data.
    pub fn expire(&self) -> Result<()> {
        let old: Vec<_> = self
            .moves
            .list()
            .into_iter()
            .filter(|row| row.state == State::Stopped && expired(row.updated_at))
            .collect();
        for row in old {
            let started = row.reached >= State::Started;
            self.change(&row.move_id, |row| {
                row.state = if started {
                    State::Done
                } else {
                    State::Cancelled
                };
                let mut why = "Nobody continued this move for 7 days.".to_owned();
                if row.asked_to_start && !started {
                    why += " It is not known whether the new session started.";
                }
                row.why = Some(why);
            })?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct There {
    providers: Vec<Provider>,
    projects: Vec<Directory>,
}
#[derive(Deserialize)]
struct Have {
    ids: Vec<String>,
}
#[derive(Deserialize)]
struct Packed {
    manifest: Value,
}
#[derive(Deserialize)]
struct Chunk {
    data: String,
}
#[derive(Deserialize)]
struct Offset {
    offset: u64,
}
#[derive(Deserialize)]
struct Release {
    changed: bool,
    /// The source has no such move, so it can mark nothing.
    #[serde(default)]
    unknown: bool,
}
