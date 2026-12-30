//! What a session is waiting on the user for: an approval or a question.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One question Claude is asking the user (mirrors the `AskUserQuestion`
/// tool input).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingQuestion {
    pub question: String,
    #[serde(default)]
    pub header: Option<String>,
    /// The wire (AskUserQuestion tool input) spells this `multiSelect`;
    /// clients read the serialized snake_case form.
    #[serde(default, alias = "multiSelect")]
    pub multi_select: bool,
    #[serde(default)]
    pub options: Vec<PendingOption>,
    /// The answer is sensitive (Codex `request_user_input`'s `isSecret`):
    /// clients should mask the typed answer, and nothing may log it. Omitted
    /// from the wire when false, so Claude's questions serialize unchanged.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secret: bool,
    /// Set only by the drivers' MCP-elicitation mapping
    /// (`providers::elicitation`): the MCP server asking. Never read from
    /// input (`skip_deserializing`), so an agent's own AskUserQuestion can
    /// never pass for an MCP server's request; clients trust only this mark.
    #[serde(default, skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub elicitation: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingOption {
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
}

/// Whatever Claude is waiting on right now. Mirrors `mode` so clients
/// don't have to read two fields to know what UI to show.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Pending {
    /// `PermissionRequest` — Claude wants permission to run a tool.
    Approval {
        tool: Option<String>,
        summary: Option<String>,
        raw: Value,
    },
    /// `AskUserQuestion` PreToolUse — assistant is asking the user.
    Question {
        questions: Vec<PendingQuestion>,
        raw: Value,
    },
}

impl Pending {
    /// The card's id (`raw.pending_id`), which every feed stamps on the cards
    /// it parks and clients echo back as `requestId`.
    pub fn pending_id(&self) -> Option<&str> {
        match self {
            Pending::Approval { raw, .. } | Pending::Question { raw, .. } => {
                raw.get("pending_id").and_then(Value::as_str)
            }
        }
    }

    /// Whether `other` is this same request said again. A card without an id
    /// (a hook's, OpenCode's, Pi's) is told by what it asks.
    pub(super) fn is_same_card(&self, other: &Self) -> bool {
        if self.pending_id().is_some() || other.pending_id().is_some() {
            return self.pending_id() == other.pending_id();
        }
        match (self, other) {
            (Self::Approval { raw: a, .. }, Self::Approval { raw: b, .. })
            | (Self::Question { raw: a, .. }, Self::Question { raw: b, .. }) => a == b,
            _ => false,
        }
    }
}

/// Which feed a pending-slot write speaks for.
///
/// The slot holds one card, but a *managed* session can genuinely have two
/// requests outstanding at once, raised by two independent feeds:
///
/// * [`Self::Primary`] — the session's own state machine. For a PTY session
///   that is the hook feed ([`SessionState::apply`]); for a managed session it
///   is the driver task (`providers::{codex,opencode,pi,claude_stream}`), which
///   keeps its own FIFO of parked requests and re-surfaces the next one from
///   its decision arm. Exactly one of these exists per session.
/// * [`Self::Ask`] — the `AskUserQuestion` MCP shim (`daemon::mcp_ask`),
///   registered for codex, opencode and pi because they have no native
///   structured-question tool. It runs in an axum handler, entirely outside
///   the driver, and blocks an agent tool call for up to six hours.
///
/// Naming the feed is what lets the store keep the *older* request instead of
/// destroying it: a park displaces, a resolve releases only what it owns.
/// Before that, `mcp_ask` parked over a driver's approval card and then
/// cleared the slot when its question was answered — while the driver's FIFO
/// still held the approval and only re-surfaces it when a decision arrives for
/// a card the user can no longer see. That is the unresolvable-approval shape,
/// reached across two feeds rather than within one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingOwner {
    /// The session's own feed: the hook state machine (PTY) or the managed
    /// driver task (stream/codex/opencode/pi).
    Primary,
    /// The out-of-band `AskUserQuestion` MCP shim, `daemon::mcp_ask`.
    Ask,
}

/// What a managed-mode write intends to do with a session's single `pending`
/// slot, and which feed it speaks for.
///
/// This is the type form of the invariant that has produced the worst bugs on
/// this project (see `docs/unresolvable-approval-findings.md`): **a session's
/// pending slot may only be written by the feed that raised what is on it;
/// another feed may displace it, but must never destroy it.** Before this
/// existed, `set_managed_mode` took a bare `Option<Pending>` and every caller
/// re-derived the guard by hand —
///
/// ```ignore
/// if cur_mode != SessionMode::Approval && cur_mode != SessionMode::Question {
///     store.set_managed_mode(id, SessionMode::Responding, None);
/// }
/// ```
///
/// — which four sites simply forgot. Each omission produced the same
/// unanswerable shape: mode `Responding` (clients: "streaming") with
/// `pending: null`, while the CLI stayed blocked on an unanswered
/// `can_use_tool` that lives only inside the driver, so nothing outside could
/// repair it. The session wedged silently.
///
/// The first pass at this type said "exactly one feed owns the slot" and fenced
/// only [`Self::Keep`]. That claim was false for codex, opencode and pi, which
/// carry a second writer — the `AskUserQuestion` MCP shim, `daemon::mcp_ask` —
/// whose unattributed `Park`/`Resolve` pair could overwrite a driver's approval
/// card and then clear the slot, reaching the very shape above across two feeds.
/// So [`Park`](Self::Park) and [`Resolve`](Self::Resolve) now name their
/// [`PendingOwner`]: not another condition to remember, but a payload the
/// compiler demands at every call site, old and new.
///
/// Passing an intent instead of a value moves the whole guard into
/// [`SessionStore::set_managed_mode`](crate::session::SessionStore::set_managed_mode),
/// where it cannot be forgotten: a new call site must say which of the three
/// things it is doing and on whose behalf, and the store — not the caller —
/// decides what that is allowed to touch.
#[derive(Debug, Clone)]
pub enum PendingWrite {
    /// Park a request for the user (an approval card, a question picker) on
    /// behalf of `owner`. Always applied: the newest block is what the user is
    /// shown. If the *other* feed's request held the card it is displaced —
    /// kept, and restored the moment this one is released — so the two feeds
    /// can block on the user at the same time without either being lost.
    Park(PendingOwner, Pending),
    /// `owner`'s parked request is over — the user answered it, or a genuine
    /// turn boundary (a `result` frame, session start/stop) means nothing that
    /// feed raised can still be waiting.
    ///
    /// Clears only what `owner` owns. A feed that finds the *other* feed's
    /// request on the card leaves it, and the mode, exactly as it found them
    /// (dropping only its own displaced request, whose block is over). A feed
    /// releasing its own card restores the other's displaced request if there
    /// is one, and otherwise takes the requested mode.
    Resolve(PendingOwner),
    /// `owner`'s card with this `pending_id` is over — and nothing else.
    ///
    /// [`Self::Resolve`] answers for the feed as a whole, which is right for a
    /// driver's turn boundary but wrong for a caller that parked ONE card and
    /// may outlive it: the MCP ask shim and a PTY session's held elicitation
    /// hook. When that caller finishes, the card on the slot may no longer be
    /// its own — a session end cleared the slot (a `Resolve` into an empty
    /// slot would then adopt the requested mode and report a Stopped session
    /// as working), or a later card of the same feed is up (a `Resolve` would
    /// clear that one and strand its caller). So this releases the card only
    /// while it is still the named one, drops it from the displaced slot if it
    /// was pushed there, and otherwise changes nothing at all.
    Release(PendingOwner, String),
    /// Liveness / enrichment only: a busy ping, a message written to stdin, a
    /// background-task count changing. Such a write says nothing about whether
    /// the user is still blocking the agent, so it is suppressed **entirely**
    /// while any request is parked — mode included, because reporting
    /// `Responding` for a session that is actually waiting on a human is the
    /// other half of the same bug. It needs no owner: it may never touch the
    /// slot, whoever sends it.
    Keep,
}
