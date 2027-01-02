//! The Claude PTY driver's [`ProviderAdapter`]: Claude Code's own TUI in a
//! pseudo-terminal, its state reconstructed from hooks and screen scraping
//! (`daemon::spawn::handle`, `daemon::hook`, `session::store::pty`). It is
//! not launched through `/sessions/spawn-managed`, so it has no `spawn` of
//! its own: a managed Claude launch is the stream driver.
//!
//! Also home to the Claude-transcript behaviour both Claude drivers share
//! (both write a `~/.claude/projects` JSONL and its `subagents/` directory),
//! which [`super::claude_stream`]'s adapter calls too.

use std::path::{Path, PathBuf};

use super::adapter::{BoxFuture, ManagedLaunch, ProviderAdapter};
use crate::session::claude_subagents;
use crate::session::conversation::{ApiErrorMarking, ClaudeFile, FileReader};
use crate::session::images::ImageUse;
use crate::session::state::{Provider, SessionState};

/// See the module docs.
pub struct ClaudePtyAdapter;

/// The one Claude PTY adapter, returned by [`super::adapter::adapter_for`].
pub static ADAPTER: ClaudePtyAdapter = ClaudePtyAdapter;

impl ProviderAdapter for ClaudePtyAdapter {
    fn provider(&self) -> Provider {
        Provider::Claude
    }

    /// A managed Claude spawn is the stream driver; `managed_adapter` never
    /// returns this one, and a direct call launches what it would have.
    fn spawn(&self, launch: ManagedLaunch<'_>) {
        super::claude_stream::ADAPTER.spawn(launch)
    }

    fn honours_spawn_env(&self) -> bool {
        true
    }

    fn bills_claude_account(&self) -> bool {
        true
    }

    fn pty_model_command(&self) -> bool {
        true
    }

    /// `--model x` / `--model=x`; the last one wins.
    fn pty_argv_model(&self, argv: &[String]) -> Option<String> {
        let mut model = None;
        for (index, arg) in argv.iter().enumerate() {
            if let Some(value) = arg.strip_prefix("--model=") {
                let value = value.trim();
                if !value.is_empty() {
                    model = Some(value.to_string());
                }
            } else if arg == "--model" {
                let value = argv.get(index + 1).map(String::as_str).unwrap_or("");
                let value = value.trim();
                if !value.is_empty() && !value.starts_with('-') {
                    model = Some(value.to_string());
                }
            }
        }
        model
    }

    fn set_pty_argv_model(&self, argv: &mut Vec<String>, model: &str) {
        let mut out = Vec::with_capacity(argv.len() + 2);
        let mut index = 0;
        while index < argv.len() {
            let arg = &argv[index];
            if arg == "--model" {
                // Remove its value only when it really has one. A malformed
                // `--model --verbose` must not eat the unrelated flag.
                if argv
                    .get(index + 1)
                    .is_some_and(|value| !value.starts_with('-'))
                {
                    index += 1;
                }
            } else if !arg.starts_with("--model=") {
                out.push(arg.clone());
            }
            index += 1;
        }
        out.extend(["--model".to_string(), model.to_string()]);
        *argv = out;
    }

    /// Claude takes inline image blocks. A PTY session never gets that far:
    /// it has no managed prompt channel, so the store sends it `[Image:
    /// <path>]` markers before asking the adapter. Answered as Claude anyway,
    /// so a managed Claude row whose stream stamp has not landed yet is not
    /// downgraded.
    fn image_use(&self) -> ImageUse {
        ImageUse::Inline
    }

    fn writes_claude_transcript(&self) -> bool {
        true
    }

    fn source_transcript<'a>(&self, state: &'a SessionState) -> BoxFuture<'a, Option<PathBuf>> {
        Box::pin(source_transcript(state))
    }

    fn chat_file(&self, child: bool) -> Option<Box<dyn FileReader>> {
        Some(Box::new(ClaudeFile::new(child, ApiErrorMarking::Tailer)))
    }

    fn find_transcript<'a>(
        &self,
        state: &'a SessionState,
        everywhere: bool,
    ) -> BoxFuture<'a, Option<PathBuf>> {
        Box::pin(find_transcript(state, everywhere))
    }

    fn child_chat_files<'a>(&self, main: &'a Path) -> BoxFuture<'a, Vec<(String, PathBuf)>> {
        Box::pin(claude_subagents::child_files(main))
    }

    fn is_shut(&self, _state: &SessionState, mains: &[PathBuf], _others: &[String]) -> bool {
        claude_subagents::is_a_child_shut(mains)
    }
}

/// The session's Claude transcript, confined to the allowed projects roots:
/// the hook-captured path, else the one discovered for its id.
pub(super) async fn source_transcript(state: &SessionState) -> Option<PathBuf> {
    let path = match state.transcript_path.clone() {
        Some(path) => path,
        None => crate::session::claude_subagents::discover_parent(state).await?,
    };
    let path = PathBuf::from(path);
    crate::session::transcript::path_is_allowed(&path).then_some(path)
}

/// The transcript under the session's own id.
pub(super) async fn find_transcript(state: &SessionState, everywhere: bool) -> Option<PathBuf> {
    let path = claude_subagents::discover_parent_within(state, everywhere).await?;
    Some(PathBuf::from(path))
}
