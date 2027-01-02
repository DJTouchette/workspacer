//! The Claude stream driver's [`ProviderAdapter`]. Its Claude-transcript
//! answers are shared with the PTY driver ([`super::super::claude_pty`]).

use std::path::{Path, PathBuf};

use super::{spawn_session, SpawnConfig};
use crate::daemon::spawn::{ForkPlan, SpawnManagedPayload};
use crate::providers::adapter::{BoxFuture, ForkRefusal, ManagedLaunch, ProviderAdapter};
use crate::providers::claude_pty;
use crate::session::claude_subagents;
use crate::session::conversation::{ApiErrorMarking, ClaudeFile, FileReader};
use crate::session::images::ImageUse;
use crate::session::state::{Provider, SessionState, Transport};
use crate::session::store::PostSwitchContextConfirmation;
use crate::session::{ConversationStore, SessionStore};

/// Claude over headless stream-json: the control protocol confirms model
/// and mode switches, answers interrupts with a receipt and stamps message
/// uuids.
pub struct ClaudeStreamAdapter;

/// The one Claude stream adapter, returned by
/// [`crate::providers::adapter::managed_adapter`] for Claude.
pub static ADAPTER: ClaudeStreamAdapter = ClaudeStreamAdapter;

/// The CLI launch a managed spawn request asks for. A pre-warm builds it the
/// same way, so the spawn that claims it can tell whether it asked for the
/// same launch (see [`super::warm`]).
pub(crate) fn spawn_config(
    session_id: &str,
    payload: &SpawnManagedPayload,
    bin: String,
    fork: Option<&ForkPlan>,
    facade: crate::providers::Facade,
) -> SpawnConfig {
    SpawnConfig {
        session_id: session_id.to_string(),
        cwd: payload.cwd.clone(),
        bin,
        model: payload.model.clone(),
        effort: payload.effort.clone(),
        permission_mode: payload.permission_mode.clone(),
        resume: (fork.and_then(|plan| plan.thread.clone()))
            .or_else(|| payload.conversation.clone())
            .or_else(|| payload.resume.clone()),
        fork_session: fork.is_some(),
        resume_at: fork.and_then(|plan| plan.resume_at.clone()),
        extra_args: payload.extra_args.clone(),
        env: payload.env.clone(),
        yolo: payload.yolo,
        facade,
        outside: payload.outside.clone(),
    }
}

impl ProviderAdapter for ClaudeStreamAdapter {
    fn provider(&self) -> Provider {
        Provider::Claude
    }

    // Claude over the headless stream-json transport (2nd claude transport;
    // the PTY path on `/sessions/spawn` is untouched). The transport is
    // stamped *before* the driver starts so `ingest`'s hooks guard and the
    // first snapshot already see it.
    fn spawn(&self, launch: ManagedLaunch<'_>) {
        let payload = launch.payload;
        launch
            .store
            .set_transport(launch.session_id, Transport::Stream);
        spawn_session(
            launch.store.clone(),
            launch.conv.clone(),
            spawn_config(
                launch.session_id,
                payload,
                launch.bin,
                launch.fork,
                launch.facade,
            ),
        );
    }

    fn honours_spawn_env(&self) -> bool {
        true
    }

    fn bills_claude_account(&self) -> bool {
        true
    }

    fn fork_plan<'a>(
        &self,
        store: &'a SessionStore,
        conv: &'a ConversationStore,
        db: &'a crate::store::Db,
        payload: &'a SpawnManagedPayload,
        source: &'a str,
        before: Option<&'a str>,
    ) -> Option<BoxFuture<'a, Result<ForkPlan, ForkRefusal>>> {
        Some(Box::pin(crate::daemon::spawn::claude_fork_plan(
            store, conv, db, payload, source, before,
        )))
    }

    fn interrupt_receipts(&self) -> bool {
        true
    }

    fn stamps_message_uuids(&self) -> bool {
        true
    }

    fn image_use(&self) -> ImageUse {
        ImageUse::Inline
    }

    /// Stream-json can deliver a late predecessor `result`, so the fresh
    /// pair must also match the accepted successor selection.
    fn post_switch_context_confirmation(&self) -> Option<PostSwitchContextConfirmation> {
        Some(PostSwitchContextConfirmation::SelectionCompatiblePair)
    }

    fn stops_when_idle(&self) -> bool {
        true
    }

    fn writes_claude_transcript(&self) -> bool {
        true
    }

    fn source_transcript<'a>(&self, state: &'a SessionState) -> BoxFuture<'a, Option<PathBuf>> {
        Box::pin(claude_pty::source_transcript(state))
    }

    fn chat_file(&self, child: bool) -> Option<Box<dyn FileReader>> {
        Some(Box::new(ClaudeFile::new(child, ApiErrorMarking::Tailer)))
    }

    fn find_transcript<'a>(
        &self,
        state: &'a SessionState,
        everywhere: bool,
    ) -> BoxFuture<'a, Option<PathBuf>> {
        Box::pin(claude_pty::find_transcript(state, everywhere))
    }

    fn child_chat_files<'a>(&self, main: &'a Path) -> BoxFuture<'a, Vec<(String, PathBuf)>> {
        Box::pin(claude_subagents::child_files(main))
    }

    fn is_shut(&self, _state: &SessionState, mains: &[PathBuf], _others: &[String]) -> bool {
        claude_subagents::is_a_child_shut(mains)
    }
}
