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
}
