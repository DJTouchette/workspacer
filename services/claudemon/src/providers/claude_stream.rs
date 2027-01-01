//! Claude *stream* adapter — drive a headless Claude Code session over the
//! CLI's stream-json transport instead of a PTY.
//!
//! `claude --print --input-format stream-json --output-format stream-json
//! --include-partial-messages --verbose --permission-prompt-tool stdio` speaks
//! newline-delimited JSON on stdin/stdout: user messages go in as
//! `{"type":"user",…}` lines, events come out typed (`system` / `stream_event`
//! / `assistant` / `user` / `result` / `rate_limit_event`), and a bidirectional
//! *control protocol* rides the same pipes — the CLI asks us
//! `can_use_tool` (approvals **and** `AskUserQuestion`) as a
//! `control_request` we must answer, and we send it `interrupt` /
//! `set_permission_mode` / `set_model` requests it answers with a
//! `control_response`. All shapes below were captured live against CLI
//! 2.1.201 (see the spike notes in the repo memory).
//!
//! This is a **second transport for the same provider** (`provider: "claude"`,
//! `transport: "stream"`, the desktop app's shipped default; the PTY path stays
//! available behind `transport: "pty"` and untouched). Claude
//! Code still runs the user's hooks for headless sessions, so
//! `SessionStore::ingest` keeps them enrichment-only for stream sessions —
//! the driver owns the mode state machine here.
//!
//! The pure `translate` (event → [`AgentUpdate`]s) is unit-tested; the live
//! driver needs a real `claude` binary.

mod adapter;
pub mod ask;
mod config;
mod control;
mod driver;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;
mod translate;
#[doc(hidden)]
pub mod warm;

use config::*;
use control::*;
use driver::*;
#[cfg(test)]
use test_support::*;
use translate::*;

pub(crate) use adapter::spawn_config;
pub use adapter::{ClaudeStreamAdapter, ADAPTER};
pub(crate) use config::cli_version;
pub(crate) use config::todo_tools_env;
pub use config::CliProtocol;
pub use config::SpawnConfig;
pub(crate) use config::TODO_TOOLS_ENV;
pub use driver::reattach_session;
pub use driver::spawn_session;
pub(crate) use driver::{managed_settings_path, observe_conversations, prove_task_processes};
pub use translate::translate;
pub use translate::StreamTotals;
