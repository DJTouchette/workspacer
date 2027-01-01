//! How long chats are kept: what the user agreed to, and what is due.

use std::collections::HashSet;
use std::path::PathBuf;

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};

/// How long chats and the output of tools in them are kept, in days since the
/// chat was last used. `None` is forever.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    pub keep_days: Option<u32>,
    pub tool_output_days: Option<u32>,
    /// A chat is written to a backup in this folder before it expires.
    pub backup_to: Option<PathBuf>,
}

/// Until the user chooses: chats stay, tool output goes after 90 days.
impl Default for Policy {
    fn default() -> Self {
        Self {
            keep_days: None,
            tool_output_days: Some(90),
            backup_to: None,
        }
    }
}

/// Who runs this engine: the hub, which has the settings, knows which sessions
/// somebody still wants, and deletes one as it does from History.
pub trait Host: Send + Sync + 'static {
    /// The settings as they are now. An error (a file that cannot be read)
    /// pauses everything.
    fn wish(&self) -> Result<Policy, String>;
    /// The sessions that are not to expire now, whatever their age: open,
    /// waiting, with something unsent, taking part in something. An error
    /// means that nothing may.
    fn wanted(&self) -> BoxFuture<'_, anyhow::Result<HashSet<String>>>;
    /// Delete `session` from History for good, as the user does there, unless
    /// it became wanted meanwhile (`false`). It comes back to this engine's
    /// `POST /sessions/:id/forget`.
    fn delete<'a>(&'a self, session: &'a str) -> BoxFuture<'a, anyhow::Result<bool>>;
}
