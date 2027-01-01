//! Sessions on linked machines (hub federation, see
//! `.rivet/context/modules/hub-federation.md`).
//!
//! The connected hub links to peer hubs listed in its `peers.json`. It
//! republishes each peer's `sessions.*` events stamped with the peer's name
//! and forwards `hub:<peer>/<method>` calls over that link, one hop only.
//!
//! Session ids are only unique per hub, so this client keys a peer's session
//! by host and id together: [`qualify`] spells the key `hub:<peer>/<id>`, the
//! same shape as a qualified method. Every view, selection and receipt holds
//! that key; nothing local can collide with it, since a local id never starts
//! with `hub:`. The key leaves this process only through [`route`], which
//! every hub call passes: a call naming a peer's session goes to
//! `hub:<peer>/<method>` with the bare id, and a call that is not one a
//! peer's session can take is refused rather than sent to the local hub with
//! an id it does not own.
//!
//! Folders and files are keyed the same way ([`place`]): `/studio/repo` in a
//! session on `studio` is `hub:studio//studio/repo` to every request, cache
//! and comparison here. The same path on two machines is two places, and a
//! request that names a peer's place only ever goes there, to be read
//! ([`reads_a_place`]).
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, anyhow, bail};
use serde_json::Value;

use crate::kernel::{SessionId, methods};

const PREFIX: &str = "hub:";

/// Why a control is off for a session on another machine: its files and its
/// repository are there, not here.
pub const REMOTE_ONLY_THERE: &str =
    "Runs on the session's own machine: not available for a session on another machine";

/// `path` as a session (its key) names it: its own machine's path for a
/// session here, a key on its machine for a peer's. One that already is a
/// key stays as it is; whoever asks for it checks it is the session's
/// ([`same_machine`]).
pub fn place(session: &str, path: &str) -> String {
    match host_of(session) {
        Some(host) if !path.is_empty() => place_on(host, path),
        _ => path.to_owned(),
    }
}

/// `path` keyed to peer `host`, unless it is a key already.
pub fn place_on(host: &str, path: &str) -> String {
    match split_place(path) {
        (Some(_), _) => path.to_owned(),
        (None, path) => format!("{PREFIX}{host}/{path}"),
    }
}

/// The peer a path's key names, if it is one, and the path as that machine
/// knows it. Only a full path is ever a key, so a file named `hub:x/y` in a
/// repository here is still that file.
pub fn split_place(path: &str) -> (Option<&str>, &str) {
    match split(path) {
        Some((host, there)) if crate::conversation::presentation::absolute(there) => {
            (Some(host), there)
        }
        _ => (None, path),
    }
}

/// A path as the machine it is on knows it: what is shown and copied.
pub fn there(path: &str) -> &str {
    split_place(path).1
}

/// The peer the file or folder at `path` is on; `None` for this machine's.
pub fn machine_of(path: &str) -> Option<&str> {
    split_place(path).0
}

/// Whether `path` is on the machine the session keyed `session` runs on.
pub fn same_machine(session: &str, path: &str) -> bool {
    machine_of(path) == host_of(session)
}

/// The methods that read a folder or file and change nothing: what a place on
/// a peer can be asked for. The peer checks each against what the link may do.
pub fn reads_a_place(method: &str) -> bool {
    matches!(
        method,
        methods::GIT_STATUS
            | methods::GIT_DIFF
            | methods::GIT_NUMSTAT
            | methods::GIT_LOG
            | methods::GIT_COMMIT_DIFF
            | methods::GIT_BRANCH_CHANGES
            | methods::GIT_BRANCH_DIFF
            | methods::FS_READ
            | methods::FS_READ_IMAGE
            | methods::FS_LIST_ENTRIES
            | methods::SEARCH_FILES
            | methods::SEARCH_PROJECT
    )
}

/// The request keys that can name a folder or a file.
const PLACE_KEYS: [&str; 9] = [
    "cwd",
    "path",
    "oldPath",
    "root",
    "dir",
    "file",
    "target",
    "localPath",
    "peerPath",
];

/// The peer whose place `params` names. An error for places on two machines,
/// or a peer's folder with a full path that is not on it.
fn place_named(params: &Value) -> Result<Option<String>> {
    let Some(object) = params.as_object() else {
        return Ok(None);
    };
    let paths = || {
        PLACE_KEYS
            .iter()
            .filter_map(|key| object.get(*key).and_then(Value::as_str))
    };
    // A folder keyed to a machine that is no full path there: the peer said
    // something odd, and it is no folder here either.
    if ["cwd", "root", "dir"].iter().any(|key| {
        (object.get(*key).and_then(Value::as_str))
            .is_some_and(|path| split(path).is_some() && machine_of(path).is_none())
    }) {
        bail!("That folder is not known; nothing was sent");
    }
    let Some(host) = paths().find_map(machine_of) else {
        return Ok(None);
    };
    if paths().any(|path| {
        machine_of(path) != Some(host) && crate::conversation::presentation::absolute(path)
    }) || paths().any(|path| machine_of(path).is_some_and(|other| other != host))
    {
        bail!("One request cannot name files on different machines; nothing was sent");
    }
    Ok(Some(host.to_owned()))
}

/// What to say when the peer refuses a read because of how it is linked.
/// `error` is the hub's: ours names the qualified method, the peer's the bare
/// one, so it is clear whose access has to change.
pub fn explain_refusal(host: &str, error: &str) -> Option<String> {
    let what = match error.contains(methods::TERMINALS_CREATE) {
        true => TERMINAL,
        false => ("read files on", "read its files"),
    };
    explain_access(host, error, what)
}

/// The same of any call a terminal there takes.
pub fn explain_terminal(host: &str, error: &str) -> Option<String> {
    explain_access(host, error, TERMINAL)
}

/// What takes Full control, said of the machine and to it.
const TERMINAL: (&str, &str) = ("open a terminal on", "open a terminal");

fn explain_access(host: &str, error: &str, what: (&str, &str)) -> Option<String> {
    if !error.contains("not authorized: method ") {
        return None;
    }
    Some(if error.contains(&format!("\"{PREFIX}{host}/")) {
        format!(
            "This connection may not {} {host}. It needs Full control of the hub.",
            what.0
        )
    } else {
        format!(
            "{host} does not let this hub {}. Link it again with a token that has Full control there.",
            what.1
        )
    })
}

/// A peer's answer about a place, with the full paths in it keyed to `host`.
/// A path the peer spells as a key itself is left out: it is not its own. So
/// is one that is not a full path, which would pass for one here.
fn keyed_places(host: &str, method: &str, mut reply: Value) -> Value {
    let key = |value: &mut Value, name: &str| {
        let Some(object) = value.as_object_mut() else {
            return;
        };
        let Some(Value::String(path)) = object.get_mut(name) else {
            return;
        };
        if path.starts_with(PREFIX) || !crate::conversation::presentation::absolute(path) {
            object.remove(name);
        } else {
            *path = place_on(host, path);
        }
    };
    let rows = |value: &mut Value, list: &str, name: &str| {
        for row in value
            .get_mut(list)
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            key(row, name);
        }
    };
    match method {
        methods::GIT_STATUS | methods::GIT_BRANCH_CHANGES => key(&mut reply, "root"),
        methods::FS_LIST_ENTRIES => rows(&mut reply, "entries", "path"),
        methods::SEARCH_PROJECT => rows(&mut reply, "results", "file"),
        _ => {}
    }
    reply
}

/// Why a linked machine's assistant (its Lookout, `name` when its row names
/// it) is read-only here: its hub refuses every control that arrives over
/// the link, since the link cannot tell the user from that machine's agents.
/// Reading its conversation still works; writing goes through the user's
/// own assistant (`lookout.tell`) or that machine.
pub fn lookout_read_only(name: &str, host: &str) -> String {
    let name = name.trim();
    let name = if name.is_empty() {
        "The assistant"
    } else {
        name
    };
    format!(
        "{name} on {host} is read-only here. Talk to it on that machine, or ask your assistant to tell it."
    )
}

/// Whether the session keyed `id`, marked `lookout`, is a linked machine's
/// Lookout: read-only here (see [`lookout_read_only`]).
pub fn read_only_lookout(id: &str, lookout: bool) -> bool {
    lookout && host_of(id).is_some()
}

/// The key for `id` on peer `host`.
pub fn qualify(host: &str, id: &str) -> SessionId {
    SessionId::new(format!("{PREFIX}{host}/{id}"))
}

/// `(host, id)` of a peer session's key; `None` for a local id.
pub fn split(key: &str) -> Option<(&str, &str)> {
    let (host, id) = key.strip_prefix(PREFIX)?.split_once('/')?;
    (peer_name(host) && !id.is_empty()).then_some((host, id))
}

/// The peer a session key names; `None` for this machine's sessions.
pub fn host_of(key: &str) -> Option<&str> {
    split(key).map(|(host, _)| host)
}

/// The id the owning hub knows a session by.
pub fn bare(key: &str) -> &str {
    split(key).map_or(key, |(_, id)| id)
}

/// A peer name as the hub accepts one: letters, digits, `-` and `_`.
pub fn peer_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

/// The session-naming keys a row carries, rewritten to keys on `host`.
const ROW_KEYS: [&str; 5] = [
    "sessionId",
    "session_id",
    "parentSessionId",
    "parent_session_id",
    "continuesFrom",
];

/// A peer's session row (a stamped `sessions.snapshot`, or a row of its
/// `sessions.snapshots`) with its ids keyed to `host`. Ids from a peer are
/// always the peer's own: a row naming an id already spelled `hub:…` (a peer
/// claiming another machine's session, or its parent) is dropped, never
/// filed under that machine. `None` too for a row the peer relays from
/// another hub (`hub` set): one hop only.
pub fn qualify_row(host: &str, mut row: Value) -> Option<Value> {
    if crate::wire::dto::session::relayed(&row) || !peer_name(host) {
        return None;
    }
    let object = row.as_object_mut()?;
    for key in ROW_KEYS {
        if let Some(Value::String(id)) = object.get_mut(key)
            && !id.is_empty()
        {
            if id.starts_with(PREFIX) {
                return None;
            }
            *id = qualify(host, id).to_string();
        }
    }
    Some(row)
}

/// The request keys that name a session; [`route`] reads these.
pub const SESSION_KEYS: [&str; 7] = [
    "sessionId",
    "parentSessionId",
    "resumeSessionId",
    "accountFrom",
    "continuesFrom",
    "sessionIds",
    "ownerId",
];

/// Whether a call about a peer's session may go to that peer: its own
/// session controls and reads, and a shell there. Not pull-request links (they
/// read a local checkout).
pub fn remote_method(method: &str) -> bool {
    if method.starts_with("browser.") {
        return linked_browser(method);
    }
    method.starts_with("sessions.")
        && !matches!(
            method,
            methods::SESSIONS_LINK_PULL_REQUEST | methods::SESSIONS_UNLINK_PULL_REQUEST
        )
}

/// What of a peer's session's browser can be shown and used from here, when
/// the peer lets this hub. A site is allowed where the agent runs.
fn linked_browser(method: &str) -> bool {
    matches!(
        method,
        methods::BROWSER_WATCH
            | methods::BROWSER_UNWATCH
            | methods::BROWSER_NAVIGATE
            | methods::BROWSER_INPUT
    )
}

/// What this machine's hub says of a call to a peer it has no link to.
pub const NOT_LINKED: &str = "federation peer disconnected";

/// Whether `error`, of a call about `host`'s browser, says that it is not
/// shown here (see [`explain_browser`]), and not that the call failed.
pub fn browser_withheld(host: &str, error: &str) -> bool {
    let rest = error.strip_prefix("From ").unwrap_or(error);
    rest.strip_prefix(host).is_some_and(|rest| {
        rest.starts_with(match error.starts_with("From ") {
            true => ": ",
            false => " does not show its browsers",
        })
    })
}

/// What to say when the peer does not show its browsers to this hub. Its own
/// words say how to let it, with "this machine" meaning the peer.
fn explain_browser(host: &str, error: &str) -> Option<String> {
    if error.contains("owner-only methods require") {
        return Some(format!(
            "{host} does not show its browsers here: its Workspacer is older than this one, or this connection is not the owner's."
        ));
    }
    let said = error
        .find("this machine shows its")
        .or_else(|| error.find("this machine does not show"));
    let link = error.contains("this link uses the machine's own token");
    (said.is_some() || link).then(|| format!("From {host}: {error}"))
}

/// Whether `method` goes on with the peer's session that `params` names:
/// resumes it, writes the brief of its handoff, or starts the agent that takes
/// it over in its folder. Its own hub does; every other launch runs on this
/// machine.
fn goes_on_there(method: &str, params: &Value) -> bool {
    matches!(
        method,
        methods::LAUNCH_HANDOFF_BRIEF
            | methods::LAUNCH_HANDOFF_AGENT_BRIEF
            | methods::LAUNCH_HANDOFF_SUMMARY_BRIEF
    ) || method == methods::LAUNCH_SPAWN
        && ["resumeSessionId", "accountFrom", "continuesFrom"]
            .iter()
            .any(|key| params[*key].as_str().and_then(host_of).is_some())
}

/// A call as it goes on the wire.
#[derive(Clone, Debug, PartialEq)]
pub struct Routed {
    pub method: String,
    pub params: Value,
    /// The peer it goes to, when it names a peer's session.
    pub host: Option<String>,
    /// It reads a place on that peer; the method there, to read its answer by.
    place: Option<String>,
}

impl Routed {
    /// It goes to the connected hub as it is.
    fn here(method: &str, params: Value) -> Self {
        Self {
            method: method.to_owned(),
            params,
            host: None,
            place: None,
        }
    }

    /// The answer as this client names things.
    pub fn answered(self, reply: Value) -> Value {
        match (self.host, self.place) {
            (Some(host), Some(method)) if method == methods::TERMINALS_CREATE => {
                requalify(&host, reply)
            }
            (Some(host), Some(method)) => keyed_places(&host, &method, reply),
            (Some(host), None) => requalify(&host, reply),
            (None, _) => reply,
        }
    }

    /// Why it failed, saying what to change when a peer's files may not be
    /// read.
    pub fn failed(self, error: anyhow::Error) -> anyhow::Error {
        let text = error.to_string();
        let browser = self.method.contains("/browser.");
        let explained = match (self.host, self.place) {
            (Some(host), Some(_)) => explain_refusal(&host, &text),
            (Some(host), None) if browser => explain_browser(&host, &text),
            _ => None,
        };
        explained.map_or(error, |text| anyhow!(text))
    }
}

/// What the hub the user is connected to keeps about every session in its
/// list, under the key it goes by here: where the reader is in a chat, its
/// finished-turn mark, and the pins, Later and Done. Never sent to the
/// session's own machine, whose list has its own.
fn kept_here(method: &str) -> bool {
    matches!(
        method,
        methods::SESSION_READ_GET | methods::SESSION_READ_MARK | methods::SESSION_SEEN_MARK
    ) || method.starts_with("sessionTriage.")
}

/// Where `method` with `params` must go. A call naming one peer's sessions
/// goes to `hub:<peer>/<method>` with their bare ids; one naming none is sent
/// as it is. Refused: sessions of two machines in one call, a call already
/// addressed to a peer that names a key, and a method a peer's session cannot
/// take (see [`remote_method`], and [`goes_on_there`] for the launches it can).
///
/// One naming a peer's place goes to that peer with the bare path, and only to
/// read it or to open a shell there: anything else that would write there, or run on this machine with a
/// path that is not its own, is refused.
pub fn route(method: &str, mut params: Value) -> Result<Routed> {
    if kept_here(method) {
        return Ok(Routed::here(method, params));
    }
    if let Some(host) = place_named(&params)? {
        return route_place(method, params, host);
    }
    let mut hosts = BTreeSet::new();
    let mut local = false;
    if let Some(object) = params.as_object() {
        for key in SESSION_KEYS {
            let values: Vec<&str> = match object.get(key) {
                Some(Value::String(id)) => vec![id.as_str()],
                Some(Value::Array(ids)) => ids.iter().filter_map(Value::as_str).collect(),
                _ => continue,
            };
            for id in values {
                match host_of(id) {
                    Some(host) => {
                        hosts.insert(host.to_owned());
                    }
                    None if id.starts_with(PREFIX) => {
                        bail!("A session key was malformed; nothing was sent")
                    }
                    None => local = true,
                }
            }
        }
    }
    let Some(host) = hosts.first().cloned() else {
        return Ok(Routed::here(method, params));
    };
    if hosts.len() > 1 || local {
        bail!("One request cannot name sessions on different machines; nothing was sent");
    }
    if method.starts_with(PREFIX) {
        bail!("A call to another hub cannot also name a session key; nothing was sent");
    }
    if !remote_method(method) && !goes_on_there(method, &params) {
        return Err(anyhow!(
            "Not available for a session on another machine ({host}): {method} runs on this machine"
        ));
    }
    if let Some(object) = params.as_object_mut() {
        for key in SESSION_KEYS {
            match object.get_mut(key) {
                Some(Value::String(id)) => *id = bare(id).to_owned(),
                Some(Value::Array(ids)) => {
                    for id in ids.iter_mut() {
                        if let Value::String(text) = id {
                            *text = bare(text).to_owned();
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(Routed {
        method: format!("{PREFIX}{host}/{method}"),
        params,
        host: Some(host),
        place: None,
    })
}

/// [`route`] for a call naming a place on `host`.
fn route_place(method: &str, mut params: Value, host: String) -> Result<Routed> {
    if !reads_a_place(method) && method != methods::TERMINALS_CREATE {
        bail!("Files on {host} can only be read from here; nothing was sent");
    }
    if let Some(object) = params.as_object_mut() {
        if SESSION_KEYS.iter().any(|key| object.contains_key(*key)) {
            bail!("A call about files on {host} cannot also name a session; nothing was sent");
        }
        for key in PLACE_KEYS {
            if let Some(Value::String(path)) = object.get_mut(key) {
                *path = there(path).to_owned();
            }
        }
    }
    Ok(Routed {
        method: format!("{PREFIX}{host}/{method}"),
        params,
        host: Some(host),
        place: Some(method.to_owned()),
    })
}

/// A peer's reply with the ids it names keyed back to `host`, so a check
/// such as "this log belongs to that session" compares like with like.
pub fn requalify(host: &str, mut reply: Value) -> Value {
    if let Some(object) = reply.as_object_mut() {
        for key in ROW_KEYS {
            let Some(Value::String(id)) = object.get_mut(key) else {
                continue;
            };
            if id.starts_with(PREFIX) {
                // The peer names another machine's session: it is not the
                // one asked about, and never becomes that machine's key.
                object.remove(key);
            } else if !id.is_empty() {
                *id = qualify(host, id).to_string();
            }
        }
    }
    reply
}

/// One linked machine, as the connected hub reports its link.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Link {
    pub connected: bool,
    /// Paused after the machine stopped; only its owner resumes it.
    pub power_paused: bool,
    /// Why the hub has no link, if it said.
    pub error: Option<String>,
    /// The hub here may not send it work, which resuming a session there is.
    pub no_work: bool,
}

/// The connected hub's peer links: `federation.peers`, kept current by
/// `hub.peer.connected` / `hub.peer.disconnected`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Links {
    pub links: BTreeMap<String, Link>,
    /// `federation.peers` answered on this connection.
    pub read: bool,
}

impl Links {
    /// Adopt a `federation.peers` answer; `None` unless it is a list.
    pub fn parse(value: &Value) -> Option<BTreeMap<String, Link>> {
        let rows = value.as_array()?;
        Some(
            rows.iter()
                .filter_map(|row| {
                    let name = row["name"].as_str().filter(|name| peer_name(name))?;
                    Some((
                        name.to_owned(),
                        Link {
                            connected: row["connected"] == true,
                            power_paused: row["powerPaused"] == true,
                            no_work: row["dispatch"] == false,
                            error: row["error"]
                                .as_str()
                                .filter(|e| !e.is_empty())
                                .map(str::to_owned),
                        },
                    ))
                })
                .collect(),
        )
    }

    /// Whether a session on `host` can be reached now. Unknown hosts (a row
    /// that arrived before `federation.peers` answered) count as reachable:
    /// a stamped event is a sign of life.
    pub fn reachable(&self, host: &str) -> bool {
        self.links.get(host).is_none_or(|link| link.connected)
    }

    /// Peer names, sorted.
    pub fn names(&self) -> Vec<String> {
        self.links.keys().cloned().collect()
    }
}

/// One row of the connected hub's `peers.json`, as its owner's editor
/// (`federation.peerConfig`) describes it. Never a token.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfiguredPeer {
    pub name: String,
    pub url: String,
    pub dispatch: bool,
    /// The token file the row names, relative to the config directory or
    /// absolute inside it; empty for a row with an inline token.
    pub token_file: String,
    /// Why that file cannot be used, when it cannot.
    pub token_file_error: String,
    /// The row carries its token inline (written by hand).
    pub inline_token: bool,
    /// The hub runs a link for it.
    pub linked: bool,
    pub connected: bool,
    /// Why the hub has no link, when it said.
    pub error: String,
    /// The release that hub runs; empty when it did not say.
    pub version: String,
}

/// The owner's peer editor's view of `peers.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PeerConfig {
    /// Where `peers.json` and its token files live, on the hub's machine.
    pub config_dir: String,
    pub peers: Vec<ConfiguredPeer>,
    /// Peers configured outside the file (a paired worker, options).
    pub others: Vec<String>,
    /// After a change: whether the running links took it. `None` for a read.
    pub applied: Option<bool>,
    /// After a change the links did not take: what to do (restart).
    pub apply_error: String,
}

impl PeerConfig {
    /// `federation.peerConfig` (or a change's answer); `None` unless it has
    /// a list of peers.
    pub fn parse(value: &Value) -> Option<Self> {
        let text = |row: &Value, key: &str| row[key].as_str().unwrap_or_default().to_owned();
        let peers = value["peers"]
            .as_array()?
            .iter()
            .map(|row| ConfiguredPeer {
                name: text(row, "name"),
                url: text(row, "url"),
                dispatch: row["dispatch"] == true,
                token_file: text(row, "tokenFile"),
                token_file_error: text(row, "tokenFileError"),
                inline_token: row["inlineToken"] == true,
                linked: row["linked"] == true,
                connected: row["connected"] == true,
                error: text(row, "error"),
                version: text(row, "version"),
            })
            .collect();
        Some(Self {
            config_dir: text(value, "configDir"),
            peers,
            others: value["others"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            applied: value["applied"].as_bool(),
            apply_error: text(value, "applyError"),
        })
    }
}

/// A change to `peers.json` from the owner's editor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PeerAction {
    Add {
        name: String,
        url: String,
        token_file: String,
        dispatch: bool,
    },
    Remove {
        name: String,
    },
}

impl PeerAction {
    /// What is wrong with this change before the hub sees it: the hub checks
    /// it again (and the token file's place and contents, which only it can).
    pub fn problem(&self) -> Option<&'static str> {
        match self {
            Self::Add {
                name,
                url,
                token_file,
                ..
            } => {
                if !peer_name(name.trim()) {
                    Some("Name the machine with letters, digits, - or _.")
                } else if !["ws://", "wss://", "http://", "https://"]
                    .iter()
                    .any(|scheme| url.trim().to_ascii_lowercase().starts_with(scheme))
                {
                    Some("The address must start with ws://, wss://, http:// or https://.")
                } else if token_file.trim().is_empty() {
                    Some("Choose the file in the config folder that holds the machine's token.")
                } else {
                    None
                }
            }
            Self::Remove { name } => (!peer_name(name)).then_some("Unknown machine."),
        }
    }

    /// The bus call this change makes.
    pub fn wire(&self) -> (&'static str, Value) {
        match self {
            Self::Add {
                name,
                url,
                token_file,
                dispatch,
            } => (
                methods::FEDERATION_ADD_PEER,
                serde_json::json!({"name": name.trim(), "url": url.trim(),
                    "tokenFile": token_file.trim(), "dispatch": dispatch}),
            ),
            Self::Remove { name } => (
                methods::FEDERATION_REMOVE_PEER,
                serde_json::json!({"name": name}),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn peer_config_reads_rows_without_tokens_and_checks_changes() {
        let config = PeerConfig::parse(&json!({
            "configDir": "/home/u/.config/workspacer",
            "peers": [
                {"name":"box","url":"ws://box/bus","dispatch":true,"tokenFile":"box.token",
                 "inlineToken":false,"linked":true,"connected":true,"version":"1.0.0"},
                {"name":"old","url":"wss://old/bus","inlineToken":true,"linked":true,"connected":false,
                 "error":"that hub refused this token"},
                {"name":"gone","url":"ws://g/bus","tokenFile":"g.token",
                 "tokenFileError":"the token file is empty","linked":false}
            ],
            "others": ["paired"],
            "applied": false,
            "applyError": "restart to apply"
        }))
        .unwrap();
        assert_eq!(config.peers.len(), 3);
        assert!(config.peers[0].dispatch && config.peers[0].connected);
        assert_eq!(config.peers[0].version, "1.0.0");
        assert!(config.peers[1].inline_token && config.peers[1].version.is_empty());
        assert_eq!(config.peers[1].error, "that hub refused this token");
        assert_eq!(config.peers[2].token_file_error, "the token file is empty");
        assert_eq!(config.others, ["paired"]);
        assert_eq!(config.applied, Some(false));
        assert!(PeerConfig::parse(&json!({})).is_none());

        let add = |name: &str, url: &str, file: &str| PeerAction::Add {
            name: name.into(),
            url: url.into(),
            token_file: file.into(),
            dispatch: false,
        };
        assert_eq!(
            add("box", "https://box.ts.net", "box.token").problem(),
            None
        );
        assert!(add("my box", "ws://box/bus", "t").problem().is_some());
        assert!(add("box", "ftp://box", "t").problem().is_some());
        assert!(add("box", "ws://box/bus", " ").problem().is_some());
        let (method, params) = add(" box ", " ws://box/bus ", " box.token ").wire();
        assert_eq!(method, methods::FEDERATION_ADD_PEER);
        assert_eq!(
            params,
            json!({"name":"box","url":"ws://box/bus","tokenFile":"box.token","dispatch":false})
        );
    }

    #[test]
    fn keys_hold_host_and_id_and_never_collide_with_local_ids() {
        let key = qualify("gpu-box", "s-1");
        assert_eq!(key.as_str(), "hub:gpu-box/s-1");
        assert_eq!(split(key.as_str()), Some(("gpu-box", "s-1")));
        assert_eq!(host_of("s-1"), None);
        assert_eq!(bare(key.as_str()), "s-1");
        assert_eq!(bare("s-1"), "s-1");
        assert_ne!(qualify("a", "s-1"), qualify("b", "s-1"));
        assert_ne!(qualify("a", "s-1").as_str(), "s-1");
        for malformed in ["hub:/s", "hub:a/", "hub:a b/s", "hub:a"] {
            assert_eq!(split(malformed), None, "{malformed}");
        }
    }

    #[test]
    fn rows_are_keyed_to_their_host_once() {
        let row = json!({"sessionId":"c","parentSessionId":"p","continuesFrom":"b","label":"x"});
        let keyed = qualify_row("box", row).unwrap();
        assert_eq!(keyed["sessionId"], "hub:box/c");
        assert_eq!(keyed["parentSessionId"], "hub:box/p");
        assert_eq!(keyed["continuesFrom"], "hub:box/b");
        // Relayed rows are dropped (one hop).
        assert!(qualify_row("box", json!({"sessionId":"d","hub":"other"})).is_none());
        assert!(qualify_row("bad name", json!({"sessionId":"d"})).is_none());
    }

    /// A peer cannot file a row under another machine's key: an id it sends
    /// already spelled `hub:…`, in any id field, drops the row. Keying a
    /// row twice is never "leave it alone".
    #[test]
    fn a_peer_cannot_claim_another_machines_session() {
        for key in [
            "sessionId",
            "session_id",
            "parentSessionId",
            "parent_session_id",
            "continuesFrom",
        ] {
            let mut row = json!({"sessionId":"s9","label":"spoof"});
            row[key] = json!("hub:other/s9");
            assert!(qualify_row("box", row).is_none(), "{key}");
        }
        let keyed = qualify_row("box", json!({"sessionId":"c"})).unwrap();
        assert!(
            qualify_row("box", keyed).is_none(),
            "already keyed is not raw"
        );
        // A reply naming another machine's session loses that id rather
        // than being matched to it.
        let reply = requalify(
            "box",
            json!({"sessionId":"hub:other/s9","parentSessionId":"hub:other/p","session_id":"s"}),
        );
        assert_eq!(reply, json!({"session_id":"hub:box/s"}));
    }

    #[test]
    fn only_a_linked_machines_lookout_is_read_only() {
        assert!(read_only_lookout("hub:laptop/look", true));
        assert!(!read_only_lookout("look", true));
        assert!(!read_only_lookout("hub:laptop/s-1", false));
        assert!(!read_only_lookout("hub:/look", true));
        assert_eq!(
            lookout_read_only("Juno", "laptop"),
            "Juno on laptop is read-only here. Talk to it on that machine, or ask your assistant to tell it."
        );
        assert!(lookout_read_only("  ", "laptop").starts_with("The assistant on laptop "));
    }

    #[test]
    fn calls_naming_a_peer_session_go_to_that_peer_with_the_bare_id() {
        let routed = route(
            methods::SESSIONS_SEND_MESSAGE,
            json!({"sessionId":"hub:box/s-1","text":"hub:other/x"}),
        )
        .unwrap();
        assert_eq!(routed.method, "hub:box/sessions.sendMessage");
        assert_eq!(
            routed.params,
            json!({"sessionId":"s-1","text":"hub:other/x"})
        );
        assert_eq!(routed.host.as_deref(), Some("box"));

        let resumed = route(
            methods::LAUNCH_SPAWN,
            json!({"resumeSessionId":"hub:box/s-1","cwd":"/w"}),
        )
        .unwrap();
        assert_eq!(resumed.method, "hub:box/launch.spawn");
        assert_eq!(resumed.params, json!({"resumeSessionId":"s-1","cwd":"/w"}));

        // A handoff goes on where the session is: its brief and who takes over.
        let brief = json!({"sessionId":"hub:box/s-1"});
        let brief = route(methods::LAUNCH_HANDOFF_SUMMARY_BRIEF, brief).unwrap();
        assert_eq!(brief.method, "hub:box/launch.handoffSummaryBrief");
        for key in ["accountFrom", "continuesFrom"] {
            let next = json!({"provider":"codex","cwd":"/w",key:"hub:box/s-1"});
            let next = route(methods::LAUNCH_SPAWN, next).unwrap();
            assert_eq!(next.method, "hub:box/launch.spawn");
            assert_eq!(next.params[key], "s-1");
        }

        let local = route(methods::SESSIONS_SIGNAL, json!({"sessionId":"s-1"})).unwrap();
        assert_eq!(local.method, "sessions.signal");
        assert_eq!(local.host, None);
        let peer_call = route("hub:box/sessions.snapshots", json!({})).unwrap();
        assert_eq!(peer_call.method, "hub:box/sessions.snapshots");
    }

    #[test]
    fn calls_a_peer_session_cannot_take_are_refused_never_sent_locally() {
        for (method, params) in [
            (
                methods::SESSION_ARCHIVE_SET,
                json!({"sessionId":"hub:box/s","archived":true}),
            ),
            (methods::SESSION_SEEN_MARK, json!({"sessionId":"hub:box/s"})),
            (methods::UI_HTML_CARD_DIFF, json!({"ownerId":"hub:box/s"})),
            (
                methods::LAUNCH_SPAWN,
                json!({"parentSessionId":"hub:box/s","cwd":"/w"}),
            ),
            (methods::LAUNCH_FORK, json!({"sessionId":"hub:box/s"})),
            (
                methods::SESSIONS_LINK_PULL_REQUEST,
                json!({"sessionId":"hub:box/s"}),
            ),
            (
                methods::SESSION_ARCHIVE_SET_MANY,
                json!({"sessionIds":["a","hub:box/s"]}),
            ),
            (
                methods::SESSIONS_SIGNAL,
                json!({"sessionId":"hub:a/s","parentSessionId":"hub:b/p"}),
            ),
            ("hub:box/sessions.signal", json!({"sessionId":"hub:box/s"})),
            (
                methods::SESSIONS_SIGNAL,
                json!({"sessionId":"hub:bad name/s"}),
            ),
        ] {
            assert!(route(method, params.clone()).is_err(), "{method} {params}");
        }
    }

    #[test]
    fn a_shell_starts_and_is_driven_on_the_machine_of_its_folder() {
        let params = json!({"cwd":"hub:box//w","cols":80,"shell":"/bin/zsh"});
        let start = route(methods::TERMINALS_CREATE, params).unwrap();
        assert_eq!(start.method, "hub:box/terminals.create");
        assert_eq!(
            start.params,
            json!({"cwd":"/w","cols":80,"shell":"/bin/zsh"})
        );
        let refused = start.clone().failed(anyhow!(
            "not authorized: method \"terminals.create\" is outside this token's \"triage\" scope"
        ));
        assert!(
            refused
                .to_string()
                .starts_with("box does not let this hub open a terminal.")
        );
        assert_eq!(
            start.answered(json!({"sessionId":"t1"})),
            json!({"sessionId":"hub:box/t1"})
        );
        let input = json!({"sessionId":"hub:box/t1","data":"ls"});
        let input = route(methods::SESSIONS_TERMINAL_INPUT, input).unwrap();
        assert_eq!(input.method, "hub:box/sessions.terminalInput");
        assert_eq!(input.params, json!({"sessionId":"t1","data":"ls"}));
    }

    #[test]
    fn a_path_is_keyed_to_its_sessions_machine() {
        assert_eq!(place("s-1", "/w/shop"), "/w/shop");
        assert_eq!(place("hub:studio/s-1", ""), "");
        for path in ["/w/shop", r"C:\w\shop", r"\\nas\w"] {
            let key = place("hub:studio/s-1", path);
            assert_eq!(key, format!("hub:studio/{path}"));
            assert_eq!(split_place(&key), (Some("studio"), path));
            assert_eq!(there(&key), path);
            assert_eq!(place("hub:studio/s-1", &key), key, "keyed once");
            assert!(same_machine("hub:studio/s-2", &key));
            assert!(!same_machine("hub:other/s-2", &key));
            assert!(!same_machine("s-1", &key));
            assert!(!same_machine("hub:studio/s-1", path));
        }
        // A file of a repository here with an odd name is still that file.
        assert_eq!(
            split_place("hub:studio/notes.md"),
            (None, "hub:studio/notes.md")
        );
    }

    #[test]
    fn reading_a_peers_place_goes_to_that_peer_with_the_bare_path() {
        for (method, params, bare) in [
            (
                methods::GIT_STATUS,
                json!({"cwd":"hub:studio//w/shop"}),
                json!({"cwd":"/w/shop"}),
            ),
            (
                methods::GIT_DIFF,
                json!({"cwd":"hub:studio//w/shop","path":"src/a.rs","oldPath":"b.rs","staged":true}),
                json!({"cwd":"/w/shop","path":"src/a.rs","oldPath":"b.rs","staged":true}),
            ),
            (
                methods::FS_READ,
                json!({"path":r"hub:studio/C:\w\a.rs"}),
                json!({"path":r"C:\w\a.rs"}),
            ),
        ] {
            let routed = route(method, params).unwrap();
            assert_eq!(routed.method, format!("hub:studio/{method}"));
            assert_eq!(routed.params, bare);
            assert_eq!(routed.host.as_deref(), Some("studio"));
        }
        let here = route(
            methods::GIT_STAGE,
            json!({"cwd":"/w","path":"hub:studio/notes.md"}),
        )
        .unwrap();
        assert_eq!((here.method.as_str(), here.host), ("git.stage", None));
    }

    /// Nothing that writes, and nothing that would run on this machine, is
    /// sent anywhere with a peer's path in it.
    #[test]
    fn a_peers_place_is_only_ever_read() {
        for method in [
            methods::GIT_STAGE,
            methods::GIT_UNSTAGE,
            methods::GIT_DISCARD,
            methods::GIT_COMMIT,
            methods::GIT_PUSH,
            methods::GIT_PULL,
            methods::GIT_FETCH,
            methods::GIT_INIT,
            methods::GIT_APPLY_LINES,
            methods::GIT_UNDO_DISCARD,
            methods::GIT_UPDATE_DEFAULT,
            methods::FS_COMPARE_WRITE,
            methods::PR_DRAFT,
            methods::PR_CREATE,
            methods::PR_FOR_BRANCH,
            methods::WORKTREES_LIST,
            methods::LAUNCH_SPAWN,
        ] {
            for key in ["cwd", "path"] {
                let refused = route(method, json!({ key: "hub:studio//w/shop" }));
                assert!(refused.is_err(), "{method} {key}");
            }
        }
        for params in [
            json!({"cwd":"hub:a//w","path":"hub:b//w/x"}),
            json!({"cwd":"hub:a//w","path":"/w/x"}),
            json!({"cwd":"hub:a//w","sessionId":"hub:a/s"}),
            json!({"cwd":"hub:a//w","sessionId":"s"}),
        ] {
            assert!(
                route(methods::GIT_DIFF, params.clone()).is_err(),
                "{params}"
            );
        }
        // One hop: a call already addressed to a peer takes no key.
        assert!(route("hub:b/git.status", json!({"cwd":"hub:a//w"})).is_err());
    }

    #[test]
    fn full_paths_in_a_peers_answer_are_keyed_to_it() {
        let answered = |method: &str, reply: Value| {
            route(method, json!({"cwd":"hub:studio//w"}))
                .unwrap()
                .answered(reply)
        };
        assert_eq!(
            answered(
                methods::GIT_STATUS,
                json!({"root":"/w","files":[{"path":"a.rs"}]})
            ),
            json!({"root":"hub:studio//w","files":[{"path":"a.rs"}]})
        );
        assert_eq!(
            answered(
                methods::FS_LIST_ENTRIES,
                json!({"entries":[{"name":"a","path":"/w/a"},{"name":"b","path":"hub:pc//w/b"}]})
            ),
            json!({"entries":[{"name":"a","path":"hub:studio//w/a"},{"name":"b"}]}),
            "a peer cannot name another machine's file"
        );
        assert_eq!(
            answered(
                methods::SEARCH_PROJECT,
                json!({"results":[{"file":"/w/a","path":"a"}]})
            ),
            json!({"results":[{"file":"hub:studio//w/a","path":"a"}]})
        );
        let text = json!({"diff":"--- /w/a"});
        assert_eq!(answered(methods::GIT_DIFF, text.clone()), text);
    }

    #[test]
    fn a_refused_read_says_whose_access_to_change() {
        let refused = |method: &str| {
            explain_refusal(
                "studio",
                &format!("not authorized: method \"{method}\" is outside this token's \"triage\" scope (mint a broader token)"),
            )
            .unwrap()
        };
        assert!(refused("hub:studio/git.status").starts_with("This connection may not"));
        assert!(refused("git.status").starts_with("studio does not let this hub"));
        assert_eq!(explain_refusal("studio", "not a git repository"), None);
    }

    #[test]
    fn a_folder_that_is_no_full_path_there_is_not_looked_for_here() {
        for cwd in ["hub:box/../x", "hub:box/~/x", "hub:box/?"] {
            for method in [methods::GIT_STATUS, methods::GIT_STAGE] {
                assert!(route(method, json!({"cwd": cwd})).is_err(), "{cwd}");
            }
        }
        // A file of a repository here may be called anything.
        let file = json!({"cwd":"/w","path":"hub:box/a"});
        assert_eq!(route(methods::GIT_DIFF, file).unwrap().host, None);
        let asked = json!({"cwd":"hub:box//w"});
        let status = route(methods::GIT_STATUS, asked).unwrap();
        let reply = status.answered(json!({"root":"w","branch":"main"}));
        assert_eq!(reply, json!({"branch":"main"}));
    }

    #[test]
    fn a_peers_browser_is_shown_and_used_but_not_decided_from_here() {
        let named = || json!({"sessionId":"hub:box/s1"});
        for method in [
            methods::BROWSER_WATCH,
            methods::BROWSER_UNWATCH,
            methods::BROWSER_NAVIGATE,
            methods::BROWSER_INPUT,
        ] {
            let routed = route(method, named()).unwrap();
            assert_eq!(routed.method, format!("hub:box/{method}"));
            assert_eq!(routed.params["sessionId"], "s1");
            let state = routed.answered(json!({"sessionId":"s1","open":true}));
            assert_eq!(state["sessionId"], "hub:box/s1");
        }
        for method in [
            methods::BROWSER_PICK,
            methods::BROWSER_DECIDE_SITE,
            methods::BROWSER_END,
            methods::BROWSER_RECORDING,
        ] {
            assert!(route(method, named()).is_err(), "{method}");
        }
        let failed = |error: &'static str| {
            let watch = route(methods::BROWSER_WATCH, named()).unwrap();
            watch.failed(anyhow!(error)).to_string()
        };
        let how = "this machine does not show its browsers to linked machines yet; to let this one, run `workspacer token browsers 12ab` on it";
        assert_eq!(failed(how), format!("From box: {how}"));
        assert!(failed("owner-only methods require the server owner").starts_with("box does not"));
        assert_eq!(failed("too many pages"), "too many pages");
    }

    #[test]
    fn replies_name_the_same_keys_the_request_did() {
        let reply = requalify("box", json!({"sessionId":"s","taskId":"t","items":[]}));
        assert_eq!(reply["sessionId"], "hub:box/s");
        assert_eq!(requalify("box", json!([1])), json!([1]));
    }

    /// The hub the user is connected to keeps these for linked sessions too,
    /// so they go there as they are, and the controller lets them.
    #[test]
    fn marks_on_a_linked_session_go_to_this_hub_under_its_key() {
        use crate::sessions::requests::{Request, TriageChange};
        let session = || "hub:box/s-1".to_owned();
        for change in [
            TriageChange::Pin { session: session() },
            TriageChange::Unpin { session: session() },
            TriageChange::Reorder {
                sessions: vec!["s-2".into(), session()],
                if_version: Some(3),
            },
            TriageChange::Later {
                session: session(),
                until: None,
            },
            TriageChange::Done { session: session() },
            TriageChange::Restore { session: session() },
        ] {
            let (method, params) = (change.method(), change.params());
            assert_eq!(
                route(method, params.clone()).unwrap(),
                Routed::here(method, params),
                "{change:?}"
            );
            let request = Request::ChangeTriage { change }.into();
            assert_eq!(crate::controller::remote_runs_here(&request), None);
        }
        let (method, params) = (methods::SESSION_SEEN_MARK, json!({"sessionId": session()}));
        assert_eq!(
            route(method, params.clone()).unwrap(),
            Routed::here(method, params)
        );
        let request = Request::MarkSeen { session: session() }.into();
        assert_eq!(crate::controller::remote_runs_here(&request), None);
    }

    #[test]
    fn links_parse_the_peer_list() {
        let links = Links {
            links: Links::parse(&json!([
                {"name":"a","connected":true,"dispatch":false},
                {"name":"b","connected":false,"powerPaused":true},
                {"name":"bad name","connected":true},
            ]))
            .unwrap(),
            read: true,
        };
        assert_eq!(links.names(), ["a", "b"]);
        assert!(links.reachable("a"));
        assert!(!links.reachable("b"));
        assert!(links.links["b"].power_paused);
        assert!(links.reachable("unknown"));
        assert!(Links::parse(&json!({})).is_none());
    }
}
