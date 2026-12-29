//! What a Codex session may do without asking: its **access level**.
//!
//! Codex has two settings, a sandbox (what a command can reach) and an approval
//! policy (whether it asks). A level is one pair of them, named by what the
//! agent can do. The wire string is what `permissionMode` carries on a launch,
//! what `sessions.setPermissionMode` takes and what a session row reports.

use std::fmt;

/// A Codex session's access level.
///
/// The order is how far the agent gets on its own say-so or the user's, least
/// first: a resume or a handoff may move down it, never up by accident.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CodexAccess {
    /// `read-only`: runs commands that change nothing, and asks before it
    /// changes a file or goes online. Codex's `read-only` sandbox with
    /// `on-request` approval.
    ReadOnly,
    /// `workspace`: never asks. It changes files in its own folder and is
    /// refused everywhere else, online included. Codex's `workspace-write`
    /// sandbox with approval `never`.
    Workspace,
    /// `ask`: whatever sandbox the user's own Codex configuration gives the
    /// folder, asking to go past it.
    #[default]
    Ask,
    /// `yolo`: no sandbox and no questions.
    Full,
}

impl CodexAccess {
    /// Every level, least access first.
    pub const ALL: [CodexAccess; 4] = [Self::ReadOnly, Self::Workspace, Self::Ask, Self::Full];

    /// The wire string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::Workspace => "workspace",
            Self::Ask => "ask",
            Self::Full => "yolo",
        }
    }

    /// The level a permission mode names, in Codex's words or Claude's (a
    /// launch may carry either). `None` for a mode nobody here knows.
    pub fn known(mode: &str) -> Option<Self> {
        Some(match mode {
            "read-only" => Self::ReadOnly,
            "workspace" => Self::Workspace,
            "yolo" | "bypassPermissions" => Self::Full,
            // Claude's modes between asking and full access have always run
            // Codex at `ask`.
            "" | "ask" | "default" | "manual" | "acceptEdits" | "auto" | "plan" | "dontAsk" => {
                Self::Ask
            }
            _ => return None,
        })
    }

    /// The level a stored or relayed mode means. A mode from a newer release
    /// reads as the least access, never as more than was given.
    pub fn read(mode: &str) -> Self {
        Self::known(mode).unwrap_or(Self::ReadOnly)
    }

    /// The level a launch asks for: its mode, and the older "skip permissions"
    /// flag beside it. The flag means full access, but not over a mode that
    /// names a sandboxed level (or one nobody here knows).
    pub fn requested(mode: Option<&str>, skip_permissions: bool) -> Self {
        let named = Self::read(mode.unwrap_or(""));
        if skip_permissions && !named.is_sandboxed() {
            Self::Full
        } else {
            named
        }
    }

    /// The two levels that state their own sandbox, rather than leaving Codex's
    /// configuration alone (`ask`) or taking the sandbox away (`yolo`).
    pub const fn is_sandboxed(self) -> bool {
        matches!(self, Self::ReadOnly | Self::Workspace)
    }

    /// Whether the agent never waits for anybody.
    pub const fn never_asks(self) -> bool {
        matches!(self, Self::Workspace | Self::Full)
    }

    /// The level a session recorded at `self` comes back at when `requested` is
    /// asked for. A sandboxed session only ever gets less: the caller may be a
    /// client that cannot read its level and sent `ask` in its place. The older
    /// levels come back as asked.
    pub fn resumed(self, requested: Self) -> Self {
        if self.is_sandboxed() {
            self.min(requested)
        } else {
            requested
        }
    }
}

impl fmt::Display for CodexAccess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl serde::Serialize for CodexAccess {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> serde::Deserialize<'de> for CodexAccess {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Self::read(&String::deserialize(d)?))
    }
}

#[cfg(test)]
mod tests {
    use super::CodexAccess::{self, *};

    #[test]
    fn every_level_reads_back_as_itself() {
        for level in CodexAccess::ALL {
            assert_eq!(CodexAccess::known(level.as_str()), Some(level));
        }
    }

    #[test]
    fn a_level_from_a_newer_release_is_the_least_access() {
        assert_eq!(CodexAccess::known("network"), None);
        assert_eq!(CodexAccess::read("network"), ReadOnly);
        assert_eq!(CodexAccess::requested(Some("network"), true), ReadOnly);
    }

    #[test]
    fn todays_launches_mean_what_they_did() {
        assert_eq!(CodexAccess::requested(None, false), Ask);
        assert_eq!(CodexAccess::requested(None, true), Full);
        for claude in ["default", "acceptEdits", "auto", "plan"] {
            assert_eq!(CodexAccess::requested(Some(claude), false), Ask);
            assert_eq!(CodexAccess::requested(Some(claude), true), Full);
        }
        assert_eq!(
            CodexAccess::requested(Some("bypassPermissions"), false),
            Full
        );
    }

    #[test]
    fn a_sandboxed_level_beats_the_skip_flag() {
        assert_eq!(CodexAccess::requested(Some("workspace"), true), Workspace);
        assert_eq!(CodexAccess::requested(Some("read-only"), true), ReadOnly);
    }

    #[test]
    fn a_resume_never_widens_a_sandboxed_session() {
        for asked in CodexAccess::ALL {
            assert_eq!(ReadOnly.resumed(asked), ReadOnly);
            assert!(Workspace.resumed(asked) <= Workspace);
            assert_eq!(Ask.resumed(asked), asked);
            assert_eq!(Full.resumed(asked), asked);
        }
        assert_eq!(Workspace.resumed(ReadOnly), ReadOnly);
    }
}
