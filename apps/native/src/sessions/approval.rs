//! A pending **Approval** (glossary: a Pending request for a tool-permission
//! decision) as the session holds it, decoded from the hub's
//! `pendingApproval` document in `wire::dto::session`.

/// One "Always allow …" choice an Approval offers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AlwaysOption {
    pub id: String,
    /// The hub's exact words (`Always allow Bash(npm test:*) this session`).
    pub label: String,
    pub kind: String,
}

/// At most this many options are shown on one Approval.
pub const MAX_ALWAYS_OPTIONS: usize = 6;

/// A pending Approval: what its card shows and the id a decision echoes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Approval {
    /// `ExitPlanMode`'s plan: the Approval is the plan to approve.
    pub plan: Option<String>,
    /// The tool asking ("Tool" when unnamed).
    pub label: String,
    /// The first line of its command or file path.
    pub summary: String,
    /// The tool's input (or the raw request), pretty JSON.
    pub details: String,
    /// The session-scoped "Always allow" options it offers, in the hub's
    /// order (at most [`MAX_ALWAYS_OPTIONS`]).
    pub always: Vec<AlwaysOption>,
    /// What it would run, whichever session asks: two approvals that share
    /// this ask the same. Empty for a plan, and when the document does not
    /// say.
    pub same: String,
    /// The hub's `requestId` for it, when the document names one.
    pub request_id: Option<String>,
    /// Changes whenever the hub's document does, so a new Approval for the
    /// same tool still reads as new.
    pub revision: u64,
}
