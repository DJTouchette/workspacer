//! The existing hub wire vocabulary. Embedded consumers use these types without
//! serializing them or opening sockets.
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Opt-in broker-to-provider metadata. Ordinary incoming frames never confer
/// this authority; the broker replaces it from its authenticated connection.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderCaller {
    pub version: u32,
    pub connection_id: u64,
    pub scope: String,
    pub authenticated_host: bool,
    pub federated: bool,
    pub plugin_id: String,
    pub token_id: String,
    pub may_assert_session: bool,
    /// The name of the paired device whose right to decide ticket changes the
    /// broker has just verified, for exactly this call. A Node from before it
    /// refuses the call.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ticket_decider: String,
    /// On a Triage caller's message, whether the owner lets it reach sessions
    /// that run with their permission checks off; the Node holding the session
    /// refuses it otherwise (`sessions::full_access`). Always said on such a
    /// call, so a Node from before it refuses the call rather than letting the
    /// message through unchecked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drives_full_access: Option<bool>,
}
fn zero(value: &u32) -> bool {
    *value == 0
}

/// The hub-to-hub protocol this build speaks. A hub states it in the
/// `hello` it sends every connection, a federation link asks for it in its
/// URL (`hubProtocol`), and a Node's relay states it when it registers.
/// Builds before this number existed send none and read as 1.
///
/// - 1: the bus as the Electron app left it (`agents.*`/`claude.*` session
///   controls, `agent.*` session events, `host.resources`, `notify.post`).
/// - 2: the bus renames of domain model section 5a: remote dispatch asks a
///   peer for `launch.spawn`, federation forwards `sessions.*` and
///   `hosts.*`, and placement reads `hub:<peer>/hosts.resources`.
///
/// Bump it whenever a name that crosses between hubs changes; peers of
/// another protocol are refused with [`HubProtocolMismatch`].
/// One value with the apps: `workspacer_kernel::HUB_PROTOCOL`.
pub const HUB_PROTOCOL: u32 = workspacer_kernel::HUB_PROTOCOL;

/// A peer hub or Node speaks another hub protocol. Its text is what the
/// user sees (federation peers, the relay status, the log).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubProtocolMismatch(pub String);

impl std::fmt::Display for HubProtocolMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for HubProtocolMismatch {}

/// `None` when `theirs` (0 for a build that states none) is this build's
/// protocol, else why `who` ("peer laptop", "this Node's hub") is refused.
pub fn hub_protocol_mismatch(who: &str, theirs: u32) -> Option<HubProtocolMismatch> {
    let theirs = theirs.max(1);
    (theirs != HUB_PROTOCOL).then(|| {
        HubProtocolMismatch(if theirs < HUB_PROTOCOL {
            format!(
                "{who} runs an older Workspacer (hub protocol {theirs}, this hub speaks {HUB_PROTOCOL}); update both hubs to the same release"
            )
        } else {
            format!(
                "{who} runs a newer Workspacer (hub protocol {theirs}, this hub speaks {HUB_PROTOCOL}); update this hub to the same release"
            )
        })
    })
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct Event {
    pub id: String,
    #[serde(rename = "type")]
    pub topic: String,
    pub source: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub hub: String,
    #[serde(
        deserialize_with = "event_time",
        serialize_with = "serialize_event_time"
    )]
    pub time: String,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "present")]
    pub data: Option<Value>,
}

impl Event {
    pub fn new(topic: impl Into<String>, source: impl Into<String>, data: Value) -> Self {
        Self {
            topic: topic.into(),
            source: source.into(),
            data: Some(data),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Frame {
    pub op: String,
    /// In a `hello`: the release the hub runs ([`crate::version`]), for
    /// people to read. Empty from a hub that does not say.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub version: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub wants_caller_context: bool,
    #[serde(skip_serializing_if = "zero")]
    pub caller_context_version: u32,
    /// The sender's [`HUB_PROTOCOL`]: on every `hello`, and on a Node
    /// relay's `register`.
    #[serde(skip_serializing_if = "zero")]
    pub hub_protocol: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_caller: Option<ProviderCaller>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub spawn_full_access: bool,
    /// Hello only: this hub runs in server mode and sleeps when nothing is
    /// attached, so a client detaches when idle and reads a failed dial as
    /// the host waking.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sleeps_when_idle: bool,
    /// Hello only: a `sessions.sendMessage` sent again under the same
    /// `messageUuid` is not delivered twice, so a client that heard no answer
    /// may send it again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sends_once: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub topics: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event: Option<Event>,
    /// On an `event` over a hub-to-hub link: what was taken out of its row
    /// (see [`crate::federation::parts`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parts: Option<crate::federation::parts::Parts>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub topic: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub demand: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub method: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "present")]
    pub params: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none", deserialize_with = "present")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
    /// An `error` frame's stable, machine-readable refusal code, when the
    /// failure is a [`workspacer_kernel::Refusal`] (see
    /// [`workspacer_kernel::refusal`]); absent otherwise and from older hubs.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub code: String,
    /// An `error` frame's session: the one that refused, when the failure is
    /// a [`workspacer_kernel::Refusal`] that names it; absent otherwise and
    /// from older hubs.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub session_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub scope: String,
}

impl Frame {
    pub fn decode(bytes: &[u8]) -> anyhow::Result<Self> {
        Ok(serde_json::from_slice(bytes)?)
    }
    pub fn op(op: &str) -> Self {
        Self {
            op: op.into(),
            ..Self::default()
        }
    }
    pub fn error(id: impl Into<String>, error: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            error: error.into(),
            ..Self::op("error")
        }
    }
    /// The `error` frame of a call that failed with `error`: its words, and
    /// the code and session of the [`workspacer_kernel::Refusal`] it
    /// carries, if any.
    pub fn failure(id: impl Into<String>, error: &anyhow::Error) -> Self {
        // A refusal added as context is found on the error itself, not in
        // its chain of causes.
        let refusal = error
            .downcast_ref::<workspacer_kernel::Refusal>()
            .or_else(|| {
                error
                    .chain()
                    .find_map(|cause| cause.downcast_ref::<workspacer_kernel::Refusal>())
            });
        Self {
            code: refusal.map(|r| r.code.clone()).unwrap_or_default(),
            session_id: refusal.and_then(|r| r.session.clone()).unwrap_or_default(),
            ..Self::error(id, error.to_string())
        }
    }
    /// What an `error` frame says as the caller's error: a
    /// [`workspacer_kernel::Refusal`] when it names a code, so the code
    /// survives each hop (a Peer hub's answer forwarded here, then on to
    /// this hub's caller); its words otherwise.
    pub fn failed(&self) -> anyhow::Error {
        if self.code.is_empty() {
            anyhow::anyhow!(self.error.clone())
        } else {
            anyhow::Error::new(workspacer_kernel::Refusal {
                code: self.code.clone(),
                message: self.error.clone(),
                session: Some(self.session_id.clone()).filter(|id| !id.is_empty()),
            })
        }
    }
}

pub fn matches(pattern: &str, topic: &str) -> bool {
    pattern == "*"
        || pattern == topic
        || (pattern.ends_with(".*") && topic.starts_with(&pattern[..pattern.len() - 1]))
}

/// The budget a bus call gets unless [`provider_timeout`] names a longer
/// one for its method (the broker's default `call_timeout`).
pub const CALL_BUDGET: std::time::Duration = std::time::Duration::from_secs(30);

/// What a caller is told when a call's budget ran out: it may have taken
/// effect.
pub const CALL_TIMED_OUT: &str = "call timed out; outcome is unknown, do not automatically retry";

/// Server-owned budgets; a client cannot extend a method's execution window.
/// A hub-qualified method (`hub:<peer>/<method>`) is a call forwarded to a
/// Peer hub: see [`forwarded_timeout`].
pub fn provider_timeout(method: &str, base: std::time::Duration) -> std::time::Duration {
    match method.strip_prefix("hub:") {
        Some(qualified) => budget(
            qualified.split_once('/').map_or(method, |(_, bare)| bare),
            true,
            base,
        ),
        None => budget(method, false, base),
    }
}

/// The budget of `method` when this hub forwards it to a Peer hub (the
/// Peer's own handler runs under the Peer's budget for it).
pub fn forwarded_timeout(method: &str, base: std::time::Duration) -> std::time::Duration {
    budget(method, true, base)
}

fn budget(method: &str, federated: bool, base: std::time::Duration) -> std::time::Duration {
    use std::time::Duration;
    if base < CALL_BUDGET {
        return base;
    }
    let seconds = match method {
        "launch.spawn" => 360,
        // The agent ends, then that launch runs.
        "sessions.endAndResume" => 390,
        // A tested ACP agent has 45 seconds to start; the engine's command
        // has 75 (`command_timeout`).
        "launch.models" => 80,
        // Inventory, preparation and the engine starting a CLI.
        "launch.prewarm" => 90,
        "launch.handoffAgentBrief" => 180,
        "launch.handoffSummaryBrief" => 150,
        "app.diagnose" => 120,
        // Every file of the folder is read, and the logins on the other
        // computer are looked at.
        "sessions.moveCheck" | "sessions.move" => 120,
        // An answer cut short would leave the user unsure whether it was sent.
        // Line comments may go one by one, for up to 80 s of this
        // (`pull_requests/review.rs`).
        "pr.submitReview" => 180,
        // Up to four provider requests of 20 seconds, one after another.
        "pr.merge" | "pr.markReady" => 120,
        // A log is given a minute, after two shorter requests.
        "pr.checkLog" | "pr.rerunCheck" => 120,
        // A commit runs the repository's hooks, which may build and test; cut
        // short, git is stopped and nothing is committed. Each is a little
        // over what git itself is given (`workspace/git.rs`).
        "git.commit" => 600,
        "git.push" | "git.pull" => 300,
        // The remote has 45 seconds to answer.
        "git.fetch" => 60,
        // It may publish the branch first, a push with its hooks, and then
        // asks the provider several times.
        "pr.create" => 420,
        // With `generate`, the model has 60 seconds after the commits are read.
        "pr.draft" => 90,
        // Many pages, or both versions of 100 files, and all of it once more
        // when somebody pushes meanwhile.
        "pr.diff" => 120,
        // Every project's remotes, then the slowest provider (20 seconds).
        "pr.inbox" => 60,
        // Jira is read first (what the change takes), then has 40 s to answer
        // the change itself. Cut short, the change still ends and is recorded,
        // but its caller could not say what became of it.
        "tickets.comment" | "tickets.transition" | "tickets.create" | "tickets.approveProposal" => {
            150
        }
        // An agent's browser waits up to 100 seconds for the user to allow a
        // new site, after up to 30 for the page itself.
        "browser.open" | "browser.act" => 150,
        // Several reads of Jira, one after the other.
        "tickets.propose" | "tickets.editProposal" => 110,
        // Up to a minute behind the summary in progress, then the lineage's
        // conversations and the summary model.
        "lookout.catchUp" => 300,
        // A fork of a working thread reads its whole context and may look at
        // files; the engine ends one after 180 s (210 s for the command).
        "lookout.askFork" => 240,
        // A launch (resuming a stopped thread), or a message whose send
        // resumes an idle-stopped one.
        "lookout.resume" => 420,
        // A launch, like launch.spawn. A fresh conversation's wrap-up (the
        // old one's recap and capture) runs in the background after it.
        "lookout.open" => 420,
        // The user's message to the Lookout may first start its fresh
        // conversation (a launch, as lookout.open) or wait for an open in
        // progress; cut short, the reset still finishes but the message is
        // lost. Only that route may take this long: the handler holds the
        // rest of every send (the delivery) to `CALL_BUDGET`. A Peer's send
        // never reaches the Lookout (it is refused), so a forwarded one
        // keeps the base budget.
        "sessions.sendMessage" if !federated => 420,
        _ => 0,
    };
    base.max(Duration::from_secs(seconds))
}

fn present<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

fn event_time<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let Some(raw) = Option::<String>::deserialize(deserializer)? else {
        return Ok(String::new());
    };
    let parsed = time::OffsetDateTime::parse(&raw, &time::format_description::well_known::Rfc3339)
        .map_err(serde::de::Error::custom)?;
    parsed
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(serde::de::Error::custom)
}
fn serialize_event_time<S: serde::Serializer>(
    value: &str,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(if value.is_empty() {
        "0001-01-01T00:00:00Z"
    } else {
        value
    })
}

pub(crate) fn now() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .expect("UTC time formats as RFC3339")
}

#[cfg(test)]
mod tests {
    use super::Frame;
    use workspacer_kernel::{Refusal, refusal};

    /// A refusal's code rides its `error` frame beside its words, and comes
    /// back out as the same typed refusal on the far side of each hop; a
    /// plain failure carries no code, and its frame reads as before.
    #[test]
    fn a_refusals_code_survives_its_error_frame() {
        let refused = anyhow::Error::new(Refusal {
            code: refusal::ENDED.into(),
            message: "session has ended".into(),
            session: Some("successor".into()),
        })
        .context("message delivery rejected");
        let frame = Frame::failure("7", &refused);
        assert_eq!(frame.code, refusal::ENDED);
        assert_eq!(frame.error, "message delivery rejected");
        let wire = serde_json::to_value(&frame).unwrap();
        assert_eq!(wire["code"], refusal::ENDED);
        assert_eq!(wire["sessionId"], "successor");
        let back = Frame::decode(wire.to_string().as_bytes()).unwrap().failed();
        assert_eq!(back.to_string(), "message delivery rejected");
        assert_eq!(
            Refusal::of(back.as_ref()).map(|r| r.code.as_str()),
            Some(refusal::ENDED)
        );
        assert_eq!(
            Refusal::of(back.as_ref()).and_then(|r| r.session.as_deref()),
            Some("successor")
        );

        // A refusal added as context to another error still gives its code.
        let wrapped = anyhow::anyhow!("daemon returned 409 Conflict").context(Refusal {
            code: refusal::ENDED.into(),
            message: "session has ended".into(),
            session: None,
        });
        let frame = Frame::failure("9", &wrapped);
        assert_eq!(frame.code, refusal::ENDED);
        // One that names no session reads as an older hub's does.
        let wire = serde_json::to_value(&frame).unwrap();
        assert!(wire.get("sessionId").is_none(), "{wire}");
        let back = frame.failed();
        assert_eq!(Refusal::of(back.as_ref()).unwrap().session, None);

        let plain = Frame::failure("8", &anyhow::anyhow!("no provider for x"));
        assert!(plain.code.is_empty());
        let wire = serde_json::to_value(&plain).unwrap();
        assert!(wire.get("code").is_none(), "{wire}");
        assert!(Refusal::of(plain.failed().as_ref()).is_none());
    }
}
