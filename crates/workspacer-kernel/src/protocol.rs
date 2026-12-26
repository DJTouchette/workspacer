//! The hub protocol: which bus names cross between a hub and what talks to it.

/// The hub protocol this release speaks. A hub states it as `hubProtocol` in
/// the `hello` it sends every connection (builds before the number existed
/// send none, which reads as 1). It changes whenever a bus name that crosses
/// between builds changes; the hub's `protocol::HUB_PROTOCOL` is this value.
///
/// - 1: the bus as the Electron app left it (`agents.*`/`claude.*` session
///   controls, `agent.*` session events, `host.resources`, `notify.post`).
/// - 2: the renames of domain model section 5a (`sessions.*`, `launch.*`,
///   `hosts.*`, `notifications.posted`, ...).
pub const HUB_PROTOCOL: u32 = 2;

/// How long, in seconds, an agent's CLI waits for one call of Workspacer's
/// own tools. Left to themselves the CLIs give up after a minute (Claude) or
/// a few, while a launch or a page the user has to allow takes longer: the
/// agent was told it failed and it happened anyway. The Hub answers every call
/// within its own budget, which a Hub test holds below this.
pub const AGENT_TOOL_SECONDS: u64 = 900;

/// Why an app (native, the TUI) of this release cannot work with a hub whose
/// hello stated `theirs` (`None` or 0 when it stated none, read as 1), or
/// `None` when they speak the same protocol. The text is what the user sees
/// in place of the per-method "unknown method" errors a mismatch would give.
pub fn app_protocol_mismatch(theirs: Option<u64>) -> Option<String> {
    let theirs = theirs.unwrap_or(1).max(1);
    let ours = u64::from(HUB_PROTOCOL);
    if theirs == ours {
        return None;
    }
    Some(if theirs < ours {
        format!(
            "This hub runs an older Workspacer (hub protocol {theirs}, this app speaks {ours}); update both to the same release"
        )
    } else {
        format!(
            "This hub runs a newer Workspacer (hub protocol {theirs}, this app speaks {ours}); update this app to the same release"
        )
    })
}

/// A refusal a hub states with a stable, machine-readable code beside its
/// words: the `code` of an `error` frame. A client acts on the code, never
/// on the wording (which is for people, and may change); a frame without
/// one (an older hub) leaves the client to its old reading of the words.
/// Its `Display` is the words alone, so the text a caller shows is the
/// same as before the code existed. Codes: [`refusal`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// What was refused, as one of the [`refusal`] codes.
    pub code: String,
    /// The refusal's words, as an `error` frame's `error`.
    pub message: String,
    /// The session that refused, as the `sessionId` of an `error` frame:
    /// where a message was routed, which may not be the session it was
    /// written to. `None` from a hub older than the field.
    pub session: Option<String>,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Refusal {}

impl Refusal {
    /// The refusal `error` carries, wherever in its chain of causes.
    pub fn of<'a>(error: &'a (dyn std::error::Error + 'static)) -> Option<&'a Self> {
        let mut next = Some(error);
        while let Some(error) = next {
            if let Some(refusal) = error.downcast_ref::<Self>() {
                return Some(refusal);
            }
            next = error.source();
        }
        None
    }
}

/// The codes a [`Refusal`] carries.
pub mod refusal {
    /// A message refused because its session has ended (stopped, its row
    /// still held): a plain session may be resumed with it.
    pub const ENDED: &str = "ended";
    /// A message refused because its session is no longer held at all (the
    /// engine let a long-stopped session go): as resumable as an ended one.
    pub const GONE: &str = "gone";
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_missing_protocol_is_one_and_only_a_different_one_is_refused() {
        assert_eq!(app_protocol_mismatch(Some(u64::from(HUB_PROTOCOL))), None);
        let older = app_protocol_mismatch(None).unwrap();
        assert!(older.contains("older Workspacer (hub protocol 1, this app speaks 2)"));
        assert_eq!(app_protocol_mismatch(Some(0)), Some(older));
        assert!(app_protocol_mismatch(Some(3)).unwrap().contains("newer"));
    }

    #[derive(Debug)]
    struct Wrapped(Refusal);
    impl std::fmt::Display for Wrapped {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "wrapped: {}", self.0)
        }
    }
    impl std::error::Error for Wrapped {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.0)
        }
    }

    #[test]
    fn a_refusal_reads_as_its_words_and_is_found_anywhere_in_a_chain() {
        let refusal = Refusal {
            code: refusal::ENDED.into(),
            message: "session has ended".into(),
            session: None,
        };
        assert_eq!(refusal.to_string(), "session has ended");
        assert_eq!(Refusal::of(&refusal), Some(&refusal));
        let wrapped = Wrapped(refusal.clone());
        assert_eq!(Refusal::of(&wrapped), Some(&refusal));
        let other = std::fmt::Error;
        assert_eq!(Refusal::of(&other), None);
    }
}
