//! Moving a session between this computer and a linked machine (the hub's
//! `sessions.move*`, see `.rivet/context/modules/session-move.md`): what is
//! asked, what the hub answers, and which session a finished move leads to.
//!
//! Every name, path and sentence here may come from another machine. It is
//! cut to a length, stripped of what would not show, and only ever drawn as
//! text; a folder of the other machine is never opened here.
use serde_json::{Value, json};

use super::federation::{self, bare, host_of, peer_name, qualify};
use super::state::TopologyState;
use crate::kernel::{Provider, SessionId, methods};
use crate::requests::Reply;
use crate::sessions::session::Session;

/// The longest name or path kept, and the longest sentence.
const NAME_MAX: usize = 400;
const SENTENCE_MAX: usize = 2_500;
/// The most names, projects, notes and moves read from one answer.
const NAMES_MAX: usize = 100;
const PROJECTS_MAX: usize = 500;
const NOTES_MAX: usize = 20;
const MOVES_MAX: usize = 200;

/// `text` as one line that shows everything it holds, `max` characters of it.
fn plain(text: &str, max: usize) -> String {
    let mut shown = text
        .chars()
        .filter(|c| !crate::workspace::tickets::invisible(*c))
        .map(|c| if c.is_control() { ' ' } else { c });
    let mut out: String = shown.by_ref().take(max).collect();
    if shown.next().is_some() {
        out.push('…');
    }
    out.trim().to_owned()
}

fn text(row: &Value, key: &str, max: usize) -> String {
    plain(row[key].as_str().unwrap_or_default(), max)
}

fn lines(row: &Value, key: &str) -> Vec<String> {
    let rows = row[key].as_array().into_iter().flatten();
    rows.filter_map(Value::as_str)
        .map(|line| plain(line, SENTENCE_MAX))
        .filter(|line| !line.is_empty())
        .take(NOTES_MAX)
        .collect()
}

/// How a machine is named in a sentence; `None` is this computer.
pub fn named(machine: Option<&str>) -> &str {
    machine.unwrap_or("this computer")
}

/// Which session goes where. A move always has this computer at one end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    /// The session, keyed as everywhere in this client.
    pub session: SessionId,
    /// The linked machine it goes to; `None` for a session of a linked
    /// machine, which goes on here.
    pub to: Option<String>,
    /// The project there, when the user picked it.
    pub project: Option<String>,
    pub full_access: bool,
    pub brief: Brief,
}

impl Ask {
    pub fn new(session: SessionId, to: Option<String>) -> Self {
        Self {
            session,
            to,
            project: None,
            full_access: false,
            brief: Brief::default(),
        }
    }

    /// What a check is made of. Neither the project nor the access changes
    /// what goes, and the start checks both.
    pub fn checked_as(&self) -> Self {
        Self {
            project: None,
            full_access: false,
            ..self.clone()
        }
    }

    /// The hub method's parameters. The hub knows the session by its own
    /// machine's id, and by `from` which machine that is.
    pub fn params(&self) -> Value {
        let mut params = json!({
            "sessionId": bare(self.session.as_str()),
            "brief": self.brief.wire(),
        });
        if let Some(from) = host_of(self.session.as_str()) {
            params["from"] = json!(from);
        }
        if let Some(to) = &self.to {
            params["to"] = json!(to);
        }
        if let Some(project) = &self.project {
            params["project"] = json!(project);
        }
        if self.full_access {
            params["fullAccess"] = json!(true);
        }
        params
    }
}

/// What the new agent is told of the work so far, and who writes it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Brief {
    /// The session's own agent, in one more turn.
    #[default]
    Agent,
    /// A small model, from the conversation.
    Summary,
    /// The hub, from its record of the conversation.
    Digest,
}

impl Brief {
    pub const ALL: [Self; 3] = [Self::Agent, Self::Summary, Self::Digest];

    pub fn wire(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Summary => "summary",
            Self::Digest => "digest",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Agent => "Agent's notes",
            Self::Summary => "Summary",
            Self::Digest => "Digest",
        }
    }

    /// `None` for the agent's notes: the hub's check says what those take.
    pub fn detail(self) -> Option<&'static str> {
        match self {
            Self::Agent => None,
            Self::Summary => {
                Some("A small model sums up the conversation. This session's agent is not asked.")
            }
            Self::Digest => Some("The last messages and changes, listed without a model."),
        }
    }
}

/// A project the work can go into.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    /// As the machine it is on knows it, and as the hub takes it back.
    pub path: String,
    pub name: String,
    /// Why the hub suggests it.
    pub why: Option<&'static str>,
}

impl Candidate {
    /// The path to show; `path` itself goes back to the hub untouched.
    pub fn shown_path(&self) -> String {
        plain(&self.path, NAME_MAX)
    }
}

/// Some of the names there are, and how many there are.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Names {
    count: u64,
    names: Vec<String>,
}

impl Names {
    fn parse(row: &Value) -> Self {
        let names: Vec<_> = row["names"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(|name| plain(name, NAME_MAX))
            .take(NAMES_MAX)
            .collect();
        Self {
            count: row["count"].as_u64().unwrap_or(names.len() as u64),
            names,
        }
    }

    /// "a, b and 3 more".
    fn listed(&self) -> String {
        const SHOWN: usize = 6;
        let shown: Vec<_> = self.names.iter().take(SHOWN).map(String::as_str).collect();
        let rest = self.count.saturating_sub(shown.len() as u64);
        match (shown.as_slice(), rest) {
            ([], _) => String::new(),
            (shown, 1..) => format!("{} and {rest} more", shown.join(", ")),
            ([one], 0) => (*one).to_owned(),
            ([before @ .., last], 0) => format!("{} and {last}", before.join(", ")),
        }
    }
}

/// One kind of thing that is not sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Left {
    pub what: String,
    /// The names, when it has any.
    pub names: String,
}

/// "1 stash", "3 stashes".
fn count(n: u64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// What stays behind. Kinds this client does not know are left to the hub's
/// own sentence.
fn left_behind(row: &Value) -> Vec<Left> {
    let number = |key: &str| row[key].as_u64().unwrap_or(0);
    let mut left = Vec::new();
    let mut add = |n: u64, what: String, names: String| {
        if n > 0 {
            left.push(Left { what, names });
        }
    };
    let ignored = Names::parse(&row["ignored"]);
    let bytes = row["ignored"]["bytes"].as_u64().unwrap_or(0);
    let whole = row["ignored"]["bytesComplete"] != false;
    let size = crate::sessions::background_tasks::bytes_label(bytes);
    let size = match (bytes, whole) {
        (0, _) => String::new(),
        (_, true) => format!(" ({size})"),
        (_, false) => format!(" (over {size})"),
    };
    add(
        ignored.count,
        format!("Files that git ignores{size}"),
        ignored.listed(),
    );
    let unproven = Names::parse(&row["submodulesUnproven"]);
    add(
        unproven.count,
        "Submodule commits that may be on no remote. Push them, or the other machine cannot get them"
            .into(),
        unproven.listed(),
    );
    let submodules = Names::parse(&row["submodules"]);
    add(
        submodules.count,
        "What is inside submodules".into(),
        submodules.listed(),
    );
    let branches = Names::parse(&row["branches"]);
    add(
        branches.count,
        count(branches.count, "other branch", "other branches"),
        branches.listed(),
    );
    let tags = Names::parse(&row["tags"]);
    add(
        tags.count,
        count(tags.count, "local tag", "local tags"),
        tags.listed(),
    );
    let stashes = number("stashes");
    add(stashes, count(stashes, "stash", "stashes"), String::new());
    let lfs = number("lfsFiles");
    add(
        lfs,
        format!(
            "Older versions of {}",
            count(lfs, "Git LFS file", "Git LFS files")
        ),
        String::new(),
    );
    let contents = Names::parse(&row["lfsContents"]);
    add(
        contents.count,
        "Contents of Git LFS files that are not on disk".into(),
        contents.listed(),
    );
    add(
        u64::from(row["lfsUnchecked"] == true),
        "Perhaps more contents of Git LFS files: there were too many to look at".into(),
        String::new(),
    );
    let empty = Names::parse(&row["emptyFolders"]);
    add(
        empty.count,
        count(empty.count, "empty folder", "empty folders"),
        empty.listed(),
    );
    let unmarked = number("unmarkedFiles");
    add(
        unmarked,
        format!(
            "The “assume unchanged” mark of {}",
            count(unmarked, "file", "files")
        ),
        String::new(),
    );
    let endings = number("lineEndings");
    add(
        endings,
        format!(
            "Line endings of this kind of computer in {}",
            count(endings, "file", "files")
        ),
        String::new(),
    );
    left
}

/// Whether something of a kind [`left_behind`] does not know stays.
fn unknown_left(row: &Value) -> bool {
    const KNOWN: [&str; 12] = [
        "ignored",
        "submodulesUnproven",
        "submodules",
        "branches",
        "tags",
        "stashes",
        "lfsFiles",
        "lfsContents",
        "lfsUnchecked",
        "emptyFolders",
        "unmarkedFiles",
        "lineEndings",
    ];
    let none =
        |value: &Value| value.is_null() || *value == false || *value == 0 || value["count"] == 0;
    row.as_object().is_some_and(|row| {
        row.iter()
            .any(|(key, value)| !KNOWN.contains(&key.as_str()) && !none(value))
    })
}

/// What a move would do (`sessions.moveCheck`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Checked {
    /// The folder of the project, as the session's machine names it.
    pub source_project: String,
    pub branch: String,
    /// `None`: the user picks one of `candidates`.
    pub project: Option<String>,
    pub candidates: Vec<Candidate>,
    pub changed_files: u64,
    pub changed_bytes: u64,
    /// The session runs without asking, so the new one may too.
    pub full_access_now: bool,
    pub left: Vec<Left>,
    pub notes: Vec<String>,
}

impl Reply for Checked {
    fn parse(reply: &Value) -> Option<Self> {
        reply["sessionId"].as_str()?;
        let left = left_behind(&reply["staysBehind"]);
        let mut notes = lines(reply, "notes");
        // Shown as a list, and as the switch. What a newer hub leaves behind
        // is only in its sentence.
        let listed = !left.is_empty() && !unknown_left(&reply["staysBehind"]);
        notes.retain(|note| {
            !(listed && note.starts_with("These do not come along")
                || note.starts_with("This session runs without asking"))
        });
        let candidates = reply["candidates"].as_array().into_iter().flatten();
        let candidates = candidates
            .filter_map(|row| {
                let path = row["path"].as_str().filter(|path| !path.is_empty())?;
                Some(Candidate {
                    path: path.to_owned(),
                    name: text(row, "name", NAME_MAX),
                    why: match row["why"].as_str() {
                        Some("remote") => Some("Same repository"),
                        Some("name") => Some("Same name"),
                        _ => None,
                    },
                })
            })
            .take(PROJECTS_MAX)
            .collect();
        Some(Self {
            source_project: text(reply, "sourceProject", NAME_MAX),
            branch: text(reply, "sourceBranch", NAME_MAX),
            project: Some(text(reply, "project", NAME_MAX)).filter(|path| !path.is_empty()),
            candidates,
            changed_files: reply["changedFiles"].as_u64().unwrap_or(0),
            changed_bytes: reply["changedBytes"].as_u64().unwrap_or(0),
            full_access_now: reply["fullAccessNow"] == true,
            left,
            notes,
        })
    }
}

/// A move the hub took on (`sessions.move`, `moveResume`, `moveCancel`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Begun {
    pub id: String,
}

impl Reply for Begun {
    fn parse(reply: &Value) -> Option<Self> {
        let id = reply["moveId"].as_str()?.to_owned();
        Some(Self { id })
    }
}

/// What the user does with a move that stopped or is under way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Resume,
    Cancel,
}

impl Act {
    pub fn method(self) -> &'static str {
        match self {
            Self::Resume => methods::SESSIONS_MOVE_RESUME,
            Self::Cancel => methods::SESSIONS_MOVE_CANCEL,
        }
    }
}

/// How far a move is, in the hub's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    /// One a newer hub added.
    Other,
    Checking,
    Sending,
    Unpacked,
    Started,
    Done,
    Stopped,
    Cancelled,
}

impl State {
    /// One this client does not know is taken for a move that goes on.
    fn parse(value: &Value) -> Self {
        match value.as_str().unwrap_or_default() {
            "checking" => Self::Checking,
            "packed" | "sending" => Self::Sending,
            "unpacked" => Self::Unpacked,
            "started" => Self::Started,
            "done" => Self::Done,
            "stopped" => Self::Stopped,
            "cancelled" => Self::Cancelled,
            _ => Self::Other,
        }
    }
}

/// One move (`sessions.moves`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Move {
    pub id: String,
    /// The session that is moved, and the one that goes on with it, keyed as
    /// everywhere in this client.
    pub session: SessionId,
    pub new_session: Option<SessionId>,
    pub title: String,
    /// `None` for this computer.
    pub from: Option<String>,
    pub to: Option<String>,
    pub brief: Brief,
    pub state: State,
    pub reached: State,
    pub why: String,
    pub cancelling: bool,
    pub sent: u64,
    pub total: u64,
    /// The new branch, once it is there.
    pub branch: String,
    /// The session went on meanwhile, so it is not marked as continued.
    pub source_changed: bool,
    pub notes: Vec<String>,
    /// Where the target keeps notes the new session may not have got: a path
    /// of that machine, to show and never to open.
    pub notes_file: String,
    pub at: i64,
    pub updated_at: i64,
}

impl Move {
    fn parse(row: &Value) -> Option<Self> {
        let id = |key: &str| {
            let id = row[key].as_str()?;
            (!id.is_empty() && id.len() <= 200).then_some(id)
        };
        let end = |key: &str| match row[key].as_str().unwrap_or_default() {
            "" => Some(None),
            name => peer_name(name).then(|| Some(name.to_owned())),
        };
        let (from, to) = (end("from")?, end("to")?);
        if from.is_some() == to.is_some() {
            return None;
        }
        let reached = State::parse(&row["reached"]);
        let cancelling = row["cancelling"] == true;
        // An older hub leaves a stopped move as stopped while it cancels it.
        let state = match State::parse(&row["state"]) {
            State::Stopped if cancelling => reached,
            state => state,
        };
        let on = |machine: &Option<String>, id: &str| match machine {
            Some(name) => qualify(name, id),
            None => id.into(),
        };
        Some(Self {
            id: id("moveId")?.to_owned(),
            session: on(&from, id("sessionId")?),
            // A key in place of an id would name a third machine's session.
            new_session: id("newSessionId")
                .filter(|id| !id.starts_with("hub:"))
                .map(|id| on(&to, id)),
            title: text(row, "title", NAME_MAX),
            from,
            to,
            brief: Brief::ALL
                .into_iter()
                .find(|brief| row["brief"] == brief.wire())
                .unwrap_or_default(),
            state,
            reached,
            why: text(row, "why", SENTENCE_MAX),
            cancelling,
            sent: row["sentBytes"].as_u64().unwrap_or(0),
            total: row["totalBytes"].as_u64().unwrap_or(0),
            branch: text(row, "branch", NAME_MAX),
            source_changed: row["sourceChanged"] == true,
            notes: lines(row, "notes"),
            notes_file: text(row, "notesFile", NAME_MAX),
            at: row["at"].as_i64().unwrap_or(0),
            updated_at: row["updatedAt"].as_i64().unwrap_or(0),
        })
    }

    pub fn over(&self) -> bool {
        matches!(self.state, State::Done | State::Cancelled)
    }

    pub fn stopped(&self) -> bool {
        self.state == State::Stopped
    }

    /// Once the new session runs, the hub only goes forward.
    pub fn cancellable(&self) -> bool {
        !self.over() && !self.cancelling && self.reached < State::Started
    }

    /// What the user has to do for the new session: hand it the notes it may
    /// not have got.
    pub fn undelivered(&self) -> Option<String> {
        if self.notes_file.is_empty() {
            return None;
        }
        let said = self.notes.iter().find(|n| n.contains(&self.notes_file));
        Some(said.cloned().unwrap_or_else(|| {
            let to = self.place();
            format!(
                "The new session may not have got its notes. They are on {to}, in {}.",
                self.notes_file
            )
        }))
    }

    /// Where it goes, in a sentence.
    pub fn place(&self) -> &str {
        named(self.to.as_deref())
    }

    /// What it is doing, or how it ended.
    pub fn headline(&self) -> String {
        let to = self.place();
        match self.state {
            State::Stopped => format!("The move to {to} stopped"),
            State::Cancelled => format!("The move to {to} was cancelled"),
            State::Done => format!("Continued on {to}"),
            _ if self.cancelling => format!("Cancelling the move to {to}"),
            State::Checking if self.brief == Brief::Agent => {
                "The agent writes notes for the new one".to_owned()
            }
            State::Checking => "Getting the work ready".to_owned(),
            State::Other => format!("Moving to {to}"),
            State::Sending if self.total > 0 && self.sent >= self.total => {
                format!("Unpacking on {to}")
            }
            State::Sending => format!("Sending the work to {to}"),
            State::Unpacked => format!("Starting the new session on {to}"),
            State::Started => "Finishing the move".to_owned(),
        }
    }

    /// "12 MB of 40 MB", while it is sent or once that stopped.
    pub fn progress(&self) -> Option<(f32, String)> {
        let sending = match self.state {
            State::Sending => !self.cancelling,
            State::Stopped => self.reached == State::Sending,
            _ => false,
        };
        if !sending || self.total == 0 {
            return None;
        }
        let sent = self.sent.min(self.total);
        let size = crate::sessions::background_tasks::bytes_label;
        Some((
            sent as f32 / self.total as f32,
            format!("{} of {}", size(sent), size(self.total)),
        ))
    }
}

/// The hub's moves, newest first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Moves(pub Vec<Move>);

impl Reply for Moves {
    fn parse(reply: &Value) -> Option<Self> {
        let rows = reply["moves"].as_array()?;
        let rows = rows.iter().take(MOVES_MAX);
        Some(Self(rows.filter_map(Move::parse).collect()))
    }
}

impl Moves {
    pub fn get(&self, id: &str) -> Option<&Move> {
        self.0.iter().find(|m| m.id == id)
    }

    /// The move of `session` that is not over.
    pub fn open(&self, session: &str) -> Option<&Move> {
        self.of(session).find(|m| !m.over())
    }

    /// The newest move of `session`.
    pub fn latest(&self, session: &str) -> Option<&Move> {
        self.of(session).next()
    }

    fn of<'a, 'b>(&'a self, session: &'b str) -> impl Iterator<Item = &'a Move> + use<'a, 'b> {
        self.0.iter().filter(move |m| m.session == session)
    }
}

/// Where a session went on, or came from (`continuedOn`, `movedFrom`), as the
/// hub that lists the session says it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    /// That hub's own name for the other machine; `None` when it has no link
    /// to it.
    pub hub: Option<String>,
    /// The id the other machine knows the session by.
    pub session: String,
    pub at: i64,
}

impl Mark {
    /// `None` for anything that does not name a session of one machine.
    pub fn parse(value: &Value) -> Option<Self> {
        let session = value["sessionId"].as_str()?;
        if session.is_empty() || session.len() > 200 || session.starts_with("hub:") {
            return None;
        }
        Some(Self {
            hub: value["hub"]
                .as_str()
                .filter(|name| peer_name(name))
                .map(str::to_owned),
            session: session.to_owned(),
            at: value["at"].as_i64().unwrap_or(0),
        })
    }
}

/// The other end of a finished move, as seen from one of its sessions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Elsewhere {
    /// "this computer", a link's name, or "another computer".
    pub place: String,
    /// The session there, when this client can tell which one it is.
    pub session: Option<SessionId>,
}

/// Where `session` went on, from its mark.
pub fn continued_on(session: &Session, roster: &[Session], moves: &Moves) -> Option<Elsewhere> {
    let mark = session.continued_on.as_ref()?;
    let of_moves = moves.0.iter().find_map(|m| {
        let new = m.new_session.as_ref()?;
        (m.session == session.id && bare(new.as_str()) == mark.session).then(|| new.clone())
    });
    Some(elsewhere(session, mark, roster, of_moves, |other| {
        other.moved_from.as_ref()
    }))
}

/// Where `session` came from, from its mark.
pub fn moved_from(session: &Session, roster: &[Session], moves: &Moves) -> Option<Elsewhere> {
    let mark = session.moved_from.as_ref()?;
    let of_moves = moves.0.iter().find_map(|m| {
        (m.new_session.as_ref() == Some(&session.id) && bare(m.session.as_str()) == mark.session)
            .then(|| m.session.clone())
    });
    Some(elsewhere(session, mark, roster, of_moves, |other| {
        other.continued_on.as_ref()
    }))
}

/// A linked machine names the machines *it* is linked to, by its own names:
/// what it says of a session here is believed only when the hub's list of
/// moves, or the session here by its own mark, says the same.
fn elsewhere(
    session: &Session,
    mark: &Mark,
    roster: &[Session],
    of_moves: Option<SessionId>,
    back: impl Fn(&Session) -> Option<&Mark>,
) -> Elsewhere {
    let key = match host_of(session.id.as_str()) {
        None => mark.hub.as_deref().map(|hub| qualify(hub, &mark.session)),
        Some(peer) => of_moves.or_else(|| {
            let here = roster.iter().find(|s| s.id == mark.session.as_str())?;
            let mark = back(here)?;
            (mark.hub.as_deref() == Some(peer) && mark.session == bare(session.id.as_str()))
                .then(|| here.id.clone())
        }),
    };
    let place = match &key {
        Some(key) => named(host_of(key.as_str())),
        None => "another computer",
    };
    Elsewhere {
        place: place.to_owned(),
        session: key,
    }
}

/// A linked machine a session could go to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Machine {
    pub name: String,
    pub connected: bool,
    /// False once the link is known not to take work from here.
    pub allowed: bool,
}

impl Machine {
    /// Why it cannot be picked now.
    pub fn not_now(&self) -> Option<&'static str> {
        match (self.allowed, self.connected) {
            (false, _) => Some("Does not take work from here"),
            (_, false) => Some("Not connected"),
            _ => None,
        }
    }
}

/// The linked machines, as far as this client can tell what each allows. The
/// hub has the last word, in its own sentence.
pub fn machines(topology: &TopologyState) -> Vec<Machine> {
    let config = topology.peer_config_state();
    let links = topology.peers.links.iter();
    links
        .map(|(name, link)| {
            let row = config.and_then(|c| c.peers.iter().find(|peer| peer.name == *name));
            Machine {
                name: name.clone(),
                connected: link.connected,
                allowed: row.is_none_or(|row| row.dispatch),
            }
        })
        .collect()
}

/// Which way a session can go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offer {
    /// From here to a linked machine.
    There,
    /// From a linked machine to this computer.
    Here,
}

/// Whether to offer moving `session`, going by what is known without asking.
pub fn offer(session: &Session, topology: &TopologyState) -> Option<Offer> {
    let moves = topology.moves()?;
    let movable = matches!(
        session.provider,
        Provider::Claude | Provider::Codex | Provider::Antigravity | Provider::Copilot
    );
    if !movable
        || session.lookout
        || session.wake_target
        || moves.open(session.id.as_str()).is_some()
    {
        return None;
    }
    match federation::host_of(session.id.as_str()) {
        Some(host) => (topology.peers.links.get(host))
            .is_some_and(|link| link.connected)
            .then_some(Offer::Here),
        // One that is only asleep is still worth showing.
        None => machines(topology)
            .iter()
            .any(|m| m.allowed)
            .then_some(Offer::There),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(id: &str, row: Value) -> Session {
        let mut session = Session::default();
        session.merge(&row);
        session.id = id.into();
        session
    }

    #[test]
    fn a_session_is_named_by_its_own_machines_id() {
        let mut there = Ask::new("s1".into(), Some("studio".into()));
        assert_eq!(
            there.params(),
            json!({"sessionId": "s1", "brief": "agent", "to": "studio"})
        );
        there.project = Some("/studio/repo".into());
        there.full_access = true;
        there.brief = Brief::Digest;
        assert_eq!(
            there.params(),
            json!({"sessionId": "s1", "to": "studio", "project": "/studio/repo",
                "fullAccess": true, "brief": "digest"})
        );
        assert_eq!(
            there.checked_as().params(),
            json!({"sessionId": "s1", "brief": "digest", "to": "studio"})
        );
        let here = Ask::new("hub:studio/s1".into(), None);
        assert_eq!(
            here.params(),
            json!({"sessionId": "s1", "brief": "agent", "from": "studio"})
        );
        // The call goes to the hub this client is on, whichever way.
        for ask in [there, here] {
            let routed = federation::route(methods::SESSIONS_MOVE_CHECK, ask.params()).unwrap();
            assert_eq!(routed.method, methods::SESSIONS_MOVE_CHECK);
            assert_eq!(routed.host, None);
        }
    }

    #[test]
    fn a_check_lists_what_stays_and_leaves_what_it_does_not_know_to_the_hub() {
        let left = |stays: Value| {
            let answer = json!({"sessionId": "s1", "staysBehind": stays, "notes": [
                "These do not come along: git stashes (2).",
                "Commands the agent left running stay on this computer.",
            ]});
            let checked = Checked::parse(&answer).unwrap();
            let left: Vec<_> = checked
                .left
                .into_iter()
                .map(|left| (left.what, left.names))
                .collect();
            (left, checked.notes.len())
        };
        let names: Vec<_> = (0..9).map(|n| format!("f{n}")).collect();
        let mut stays = json!({
            "ignored": {"count": 12, "names": names, "bytes": 2048, "bytesComplete": false},
            "stashes": 2, "lfsFiles": 1, "unmarkedFiles": 1, "lineEndings": 3,
            "branches": {"count": 1, "names": ["old"]}, "tags": {"count": 1, "names": ["v1"]},
            "lfsContents": {"count": 1, "names": ["big.bin"]}, "lfsUnchecked": true,
            "submodules": {"count": 2, "names": ["a", "b"]},
            "submodulesUnproven": {"count": 1, "names": ["b"]},
            "emptyFolders": {"count": 1, "names": ["tmp"]},
            "somethingNew": {"count": 0, "names": []},
        });
        let (shown, notes) = left(stays.clone());
        assert_eq!(notes, 1, "what is listed is not said twice");
        assert_eq!(shown.len(), 12);
        assert_eq!(shown[0].0, "Files that git ignores (over 2.0 KB)");
        assert_eq!(shown[0].1, "f0, f1, f2, f3, f4, f5 and 6 more");
        assert!(shown[1].0.contains("may be on no remote"), "{shown:?}");
        assert_eq!(shown[1].1, "b");
        assert_eq!(shown[2].1, "a and b");
        let empty = json!({"tags": {"count": 0, "names": []}, "lfsUnchecked": false});
        assert_eq!(left(empty), (Vec::new(), 2));
        // Of a kind this client cannot list: the hub's sentence has it.
        stays["somethingNew"] = json!({"count": 1, "names": ["x"]});
        assert_eq!(left(stays), (shown, 2));
        // Nothing this client can list: the hub's sentence stays.
        assert_eq!(left(json!({"somethingNew": 9})), (Vec::new(), 2));
        assert!(Checked::parse(&json!({"error": "no"})).is_none());
    }

    /// A name from another machine that hides, reverses or floods.
    #[test]
    fn text_from_another_machine_is_plain_and_bounded() {
        let answer = json!({
            "sessionId": "s1", "sourceBranch": "a\u{202E}b\nc\u{1b}[31m",
            "candidates": [{"path": "/x\u{200B}/y", "name": "n".repeat(5_000)}, {"name": "no path"}],
        });
        let checked = Checked::parse(&answer).unwrap();
        assert_eq!(checked.branch, "ab c [31m");
        let [project] = &checked.candidates[..] else {
            panic!("{:?}", checked.candidates)
        };
        assert_eq!(project.name.chars().count(), NAME_MAX + 1);
        assert_eq!(project.shown_path(), "/x/y");
        assert_eq!(project.path, "/x\u{200B}/y", "goes back as it came");
    }

    fn moved(over: Value) -> Move {
        let mut row = json!({
            "moveId": "m1", "sessionId": "s1", "from": "", "to": "studio", "state": "sending",
            "reached": "sending", "sentBytes": 512, "totalBytes": 1024,
        });
        for (key, value) in over.as_object().unwrap() {
            row[key] = value.clone();
        }
        Move::parse(&row).unwrap()
    }

    #[test]
    fn a_move_names_both_sessions_as_this_client_does() {
        let there = moved(json!({"newSessionId": "n1"}));
        assert_eq!(there.session, "s1");
        assert_eq!(there.new_session.unwrap(), "hub:studio/n1");
        let here = moved(json!({"from": "studio", "to": "", "newSessionId": "n1"}));
        assert_eq!(here.session, "hub:studio/s1");
        assert_eq!(here.new_session.unwrap(), "n1");
        let odd = moved(json!({"from": "studio", "to": "", "newSessionId": "hub:far/n1"}));
        assert_eq!(odd.new_session, None, "no third machine");
        for ends in [
            json!({"from": "", "to": ""}),
            json!({"from": "a", "to": "b"}),
            json!({"from": "", "to": "not a name"}),
        ] {
            let mut row = json!({"moveId": "m", "sessionId": "s"});
            row["from"] = ends["from"].clone();
            row["to"] = ends["to"].clone();
            assert!(Move::parse(&row).is_none(), "{ends}");
        }
    }

    #[test]
    fn a_move_says_how_far_it_is_and_what_can_be_done() {
        let sending = moved(json!({}));
        assert_eq!(
            sending.progress(),
            Some((0.5, "512 B of 1.0 KB".to_owned()))
        );
        assert!(sending.cancellable() && !sending.over());
        let late = moved(json!({"state": "stopped", "reached": "started", "why": "no answer"}));
        assert!(late.stopped() && !late.cancellable() && late.progress().is_none());
        assert_eq!(late.headline(), "The move to studio stopped");
        let done = moved(json!({"state": "done", "reached": "done"}));
        assert!(done.over() && !done.cancellable());
        assert_eq!(done.undelivered(), None);
        let file = json!({"state": "done", "notesFile": "/s/notes.md",
            "notes": ["These did not come along: local tags (1).", "Read /s/notes.md there."]});
        let told = moved(file).undelivered();
        assert_eq!(told.as_deref(), Some("Read /s/notes.md there."));
        let cancelling = moved(json!({"cancelling": true}));
        assert!(!cancelling.cancellable() && cancelling.progress().is_none());
        // A state from a newer hub is one that goes on.
        let new = moved(json!({"state": "polishing"}));
        assert!(!new.over() && new.cancellable());
        assert_eq!(new.headline(), "Moving to studio");

        let old = moved(json!({"moveId": "m0", "state": "cancelled"}));
        let moves = Moves(vec![done.clone(), old]);
        assert_eq!(moves.open("s1"), None);
        assert_eq!(moves.latest("s1"), Some(&done));
        assert_eq!(moves.latest("hub:studio/s1"), None);
    }

    #[test]
    fn a_mark_leads_only_to_a_session_this_client_can_vouch_for() {
        let mark =
            |key: &str, hub: Value, id: &str| json!({key: {"hub": hub, "sessionId": id, "at": 1}});
        let none = Moves::default();
        let open = |found: Option<Elsewhere>| {
            let found = found.unwrap();
            (found.place, found.session.map(|id| id.to_string()))
        };
        // This hub's own row: its links are this client's.
        let source = session("s1", mark("continuedOn", json!("studio"), "n1"));
        let roster = [source.clone()];
        let to = (String::from("studio"), Some(String::from("hub:studio/n1")));
        assert_eq!(open(continued_on(&source, &roster, &none)), to);
        let unlinked = session("s1", mark("continuedOn", json!(null), "n1"));
        let nowhere = (String::from("another computer"), None);
        assert_eq!(open(continued_on(&unlinked, &roster, &none)), nowhere);

        // The studio's row, with the studio's own name for this computer.
        let new = session("hub:studio/n1", mark("movedFrom", json!("desk"), "s1"));
        let here = (String::from("this computer"), Some(String::from("s1")));
        assert_eq!(open(moved_from(&new, &roster, &none)), here);
        assert_eq!(open(moved_from(&new, &[], &none)), nowhere);
        // Another session here has that id, and does not say it went there.
        let other = [session("s1", mark("continuedOn", json!("studio"), "n9"))];
        assert_eq!(open(moved_from(&new, &other, &none)), nowhere);
        // The hub's own list of moves is enough.
        let moves = Moves(vec![moved(json!({"state": "done", "newSessionId": "n1"}))]);
        assert_eq!(open(moved_from(&new, &[], &moves)), here);

        assert_eq!(
            Mark::parse(&json!({"hub": "a", "sessionId": "hub:b/s"})),
            None
        );
        assert_eq!(Mark::parse(&json!(null)), None);
        assert!(continued_on(&session("s1", json!({})), &roster, &none).is_none());
    }
}
