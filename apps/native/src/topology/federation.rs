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
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, anyhow, bail};
use serde_json::Value;

use crate::kernel::{SessionId, methods};

const PREFIX: &str = "hub:";

/// Why a control is off for a session on another machine: its files, its
/// terminal and its repository are there, not here.
pub const REMOTE_ONLY_THERE: &str =
    "Runs on the session's own machine: not available for a session on another machine";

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
pub const SESSION_KEYS: [&str; 5] = [
    "sessionId",
    "parentSessionId",
    "resumeSessionId",
    "sessionIds",
    "ownerId",
];

/// Whether a call about a peer's session may go to that peer: its own
/// session controls and reads. Not its terminal (shell output is not
/// forwarded), and not pull-request links (they read a local checkout).
pub fn remote_method(method: &str) -> bool {
    method.starts_with("sessions.")
        && !matches!(
            method,
            methods::SESSIONS_ATTACH_TERMINAL
                | methods::SESSIONS_DETACH_TERMINAL
                | methods::SESSIONS_TERMINAL_INPUT
                | methods::SESSIONS_TERMINAL_RESIZE
                | methods::SESSIONS_TERMINAL_KEEPALIVE
                | methods::SESSIONS_LINK_PULL_REQUEST
                | methods::SESSIONS_UNLINK_PULL_REQUEST
        )
}

/// Whether `method` continues the peer's stopped session that `params` names.
/// Its own hub starts it again; every other launch runs on this machine.
fn resumes_there(method: &str, params: &Value) -> bool {
    method == methods::LAUNCH_SPAWN
        && params["resumeSessionId"]
            .as_str()
            .is_some_and(|id| host_of(id).is_some())
}

/// A call as it goes on the wire.
#[derive(Clone, Debug, PartialEq)]
pub struct Routed {
    pub method: String,
    pub params: Value,
    /// The peer it goes to, when it names a peer's session.
    pub host: Option<String>,
}

/// Where `method` with `params` must go. A call naming one peer's sessions
/// goes to `hub:<peer>/<method>` with their bare ids; one naming none is sent
/// as it is. Refused: sessions of two machines in one call, a call already
/// addressed to a peer that names a key, and a method a peer's session cannot
/// take (see [`remote_method`]; resuming it is the one launch it can).
pub fn route(method: &str, mut params: Value) -> Result<Routed> {
    // Where the reader is in a chat is kept by the hub they are connected to,
    // under the key it goes by here: it never goes to the session's machine.
    if matches!(
        method,
        methods::SESSION_READ_GET | methods::SESSION_READ_MARK
    ) {
        return Ok(Routed {
            method: method.to_owned(),
            params,
            host: None,
        });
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
        return Ok(Routed {
            method: method.to_owned(),
            params,
            host: None,
        });
    };
    if hosts.len() > 1 || local {
        bail!("One request cannot name sessions on different machines; nothing was sent");
    }
    if method.starts_with(PREFIX) {
        bail!("A call to another hub cannot also name a session key; nothing was sent");
    }
    if !remote_method(method) && !resumes_there(method, &params) {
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
                methods::SESSIONS_ATTACH_TERMINAL,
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
    fn replies_name_the_same_keys_the_request_did() {
        let reply = requalify("box", json!({"sessionId":"s","taskId":"t","items":[]}));
        assert_eq!(reply["sessionId"], "hub:box/s");
        assert_eq!(requalify("box", json!([1])), json!([1]));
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
