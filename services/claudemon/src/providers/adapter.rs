//! The provider port (`docs/architecture/domain-model.md` §6 Engine).
//!
//! Every place the engine used to branch on a provider *name* to decide what a
//! session can do, or how to launch it, asks the session's [`ProviderAdapter`]
//! instead. One implementation per driver lives next to that driver:
//!
//! | adapter | module | provider / transport |
//! |---|---|---|
//! | `ClaudePtyAdapter` | [`super::claude_pty`] | Claude over its own TUI (hooks + PTY) |
//! | `ClaudeStreamAdapter` | [`super::claude_stream`] | Claude over headless stream-json |
//! | `CodexAdapter` | [`super::codex`] | Codex app-server (hybrid TUI or headless) |
//! | `CopilotAdapter` | [`super::copilot`] | Copilot, one `copilot -p` per turn |
//! | `AntigravityAdapter` | [`super::antigravity`] | Antigravity |
//! | `OpenCodeAdapter` | [`super::opencode`] | OpenCode `serve` + SSE |
//! | `PiAdapter` | [`super::pi`] | Pi |
//! | `AcpAgentAdapter` | [`super::acp_agent`] | a configured ACP agent (`acp.agents`) |
//!
//! plus [`UnknownAdapter`] for a provider id this build does not know (a row
//! from a newer engine): every capability off.
//!
//! **Why `&'static dyn ProviderAdapter` and not an enum.** The adapters are
//! stateless (per-session state stays in the store and the drivers), so a
//! static per provider costs nothing. A trait keeps each provider's answers in
//! that provider's module, where the driver they describe lives; an enum with
//! one `match` per method would rebuild, in one file, exactly the per-provider
//! string matching this port replaces. Adding a provider is one `impl` plus
//! one arm in [`adapter_for`] / [`managed_adapter`], and the compiler names
//! every required method.
//!
//! Lookup is by [`Provider`] *and* [`Transport`], because Claude has two
//! drivers with different capabilities. The other providers ignore transport
//! (Codex picks its transport per spawn but is one driver either way).
//!
//! Methods route to the existing free functions (the drivers, model catalogs,
//! rollout and transcript readers); this is a seam, not a rewrite.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use axum::http::StatusCode;

use super::{Facade, ModelInfo};
use crate::daemon::spawn::{ForkPlan, SpawnManagedPayload};
use crate::session::conversation::FileReader;
use crate::session::images::ImageUse;
use crate::session::state::{Provider, SessionState, Transport};
use crate::session::store::PostSwitchContextConfirmation;
use crate::session::{ConversationStore, SessionStore};

/// A boxed, `Send` future: the trait is object-safe, so its async methods
/// return one of these.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Why a fork request was refused: the HTTP status and the reason.
pub type ForkRefusal = (StatusCode, String);

/// Everything a managed spawn hands its driver. Built once by
/// `daemon::spawn::start_native_managed` after the row is registered.
pub struct ManagedLaunch<'a> {
    pub store: &'a SessionStore,
    pub conv: &'a ConversationStore,
    pub session_id: &'a str,
    pub payload: &'a SpawnManagedPayload,
    /// The resolved launcher.
    pub bin: String,
    /// The fork being started, when the payload asked for one.
    pub fork: Option<&'a ForkPlan>,
    pub facade: Facade,
    /// What the session used in its earlier lives, when it is resumed.
    pub used: crate::session::state::Used,
    /// The row generation claimed with the spawn; `Some` exactly for an
    /// adapter whose [`ProviderAdapter::claims_generation_at_spawn`] is true.
    pub generation: Option<u64>,
}

/// One provider driver's answers to the engine. Defaults are the
/// conservative "not supported" answer, so an adapter states only what its
/// driver really does.
pub trait ProviderAdapter: Send + Sync {
    /// The provider this adapter drives.
    fn provider(&self) -> Provider;

    // ---- launch -------------------------------------------------------

    /// Start the managed driver for a registered row. Only reached through
    /// [`managed_adapter`], which never returns an adapter without one.
    fn spawn(&self, launch: ManagedLaunch<'_>);

    /// Provider defaults applied to a managed spawn request before its model
    /// selection is normalized and persisted.
    fn prepare_spawn(&self, _payload: &mut SpawnManagedPayload) {}

    /// Row publication and driver ownership are one transaction (the spawn
    /// runs inside `SessionStore::claim_generation_with`).
    fn claims_generation_at_spawn(&self) -> bool {
        false
    }

    /// The launch honours the spawn request's `env`, so the executable
    /// preflight searches that env's `PATH` before the daemon's own.
    fn honours_spawn_env(&self) -> bool {
        false
    }

    /// The session bills a Claude account (a per-config-root login), so the
    /// spawn records its config root.
    fn bills_claude_account(&self) -> bool {
        false
    }

    /// The driver delivers the launch's role instructions (the spawn's
    /// `instructions`, Workspacer's private launch preamble) by prepending
    /// them, plus a `\n\n` separator, to the first prompt each driver life
    /// sends. The provider's own transcript then records them inside that
    /// user message, so the engine records the exact prefix per session
    /// ([`crate::session::launch_preamble`]) and strips it on replay.
    ///
    /// True only where the driver has no system-prompt channel wired:
    /// Codex (app-server turn input and the fallback TUI paste), Copilot,
    /// OpenCode and Pi all prepend. Claude takes them as
    /// `--append-system-prompt` (both transports; the hub puts them in the
    /// PTY argv itself) and Antigravity as its session's
    /// `systemPrompt.append`, so neither ever puts them in a user message.
    fn prepends_instructions(&self) -> bool {
        false
    }

    /// `GET /providers/:provider/models` is served for this provider.
    fn lists_models(&self) -> bool {
        false
    }

    /// The models the provider's own CLI offers. Only called when
    /// [`Self::lists_models`] is true.
    fn list_models<'a>(
        &self,
        _bin: &'a str,
        _cwd: &'a str,
    ) -> BoxFuture<'a, anyhow::Result<Vec<ModelInfo>>> {
        let provider = self.provider();
        Box::pin(async move { anyhow::bail!("{provider} has no model catalog") })
    }

    /// Resolve a fork of `payload.resume` (the source session): where the
    /// provider cuts its history and what the new session shows. `None` when
    /// the provider cannot fork.
    fn fork_plan<'a>(
        &self,
        _store: &'a SessionStore,
        _conv: &'a ConversationStore,
        _db: &'a crate::store::Db,
        _payload: &'a SpawnManagedPayload,
        _source: &'a str,
        _before: Option<&'a str>,
    ) -> Option<BoxFuture<'a, Result<ForkPlan, ForkRefusal>>> {
        None
    }

    // ---- PTY launch (`/sessions/spawn`) --------------------------------

    /// The model a PTY argv selects, in this provider's own flag spelling.
    /// The fallback when a caller sends only a command line.
    fn pty_argv_model(&self, _argv: &[String]) -> Option<String> {
        None
    }

    /// Rewrite a PTY argv to select `model`. The default leaves an opaque
    /// provider's argv alone: never inject another provider's flag.
    fn set_pty_argv_model(&self, _argv: &mut Vec<String>, _model: &str) {}

    /// Rewrite a PTY argv's spawn-time context-window override.
    fn set_pty_argv_context_window(&self, _argv: &mut Vec<String>, _window: Option<u64>) {}

    /// A PTY running this provider's own TUI also tails its rollout, so the
    /// conversation view is populated from the same live session.
    fn tails_pty_rollout(&self) -> bool {
        false
    }

    // ---- live controls ------------------------------------------------

    /// An interrupt answers with the CLI's receipt naming our queued and
    /// cancelled messages (Claude stream's control protocol).
    fn interrupt_receipts(&self) -> bool {
        false
    }

    /// The driver stamps a sent message's uuid on its frame, so a receipt can
    /// name it.
    fn stamps_message_uuids(&self) -> bool {
        false
    }

    /// The model switch falls back to typing `/model <id>` into the session's
    /// own TUI (Claude PTY's compatibility path).
    fn pty_model_command(&self) -> bool {
        false
    }

    /// How a message's images reach this provider.
    fn image_use(&self) -> ImageUse {
        ImageUse::Markers
    }

    /// After a live model switch, what evidence confirms the successor's
    /// context-window pair. `None`: no cached-pair ingress was demonstrated,
    /// so no display fence.
    fn post_switch_context_confirmation(&self) -> Option<PostSwitchContextConfirmation> {
        None
    }

    /// Idle shutdown may stop this session's provider process when it sits
    /// at its prompt with nothing outstanding (its next message resumes it).
    fn stops_when_idle(&self) -> bool {
        false
    }

    // ---- conversation -------------------------------------------------

    /// The session writes a Claude `~/.claude/projects` JSONL transcript
    /// (`/transcript` reads it).
    fn writes_claude_transcript(&self) -> bool {
        false
    }

    /// The provider's own transcript file for this session, confined to where
    /// the provider writes. `None` for providers without one.
    fn source_transcript<'a>(&self, _state: &'a SessionState) -> BoxFuture<'a, Option<PathBuf>> {
        Box::pin(async { None })
    }

    /// That file, with the others this session went through, the one it is in
    /// last. Any of them may be gone.
    fn transcripts<'a>(&'a self, state: &'a SessionState) -> BoxFuture<'a, Vec<PathBuf>> {
        Box::pin(async move {
            let earlier = state.earlier_transcripts.iter().map(PathBuf::from);
            let allowed = |path: &PathBuf| crate::session::transcript::path_is_allowed(path);
            let mut files: Vec<PathBuf> = earlier.filter(allowed).collect();
            files.extend(self.source_transcript(state).await);
            files
        })
    }

    /// How the provider's file of a conversation is read into its saved chat
    /// ([`FileReader`]); `child`: a subagent's file. With this a session that
    /// nobody runs has its chat brought up to that file, or our copy of it,
    /// before it is read, and all of History is imported
    /// (`daemon::chat_import`). `None` for a provider whose chats are not read
    /// from a file.
    fn chat_file(&self, _child: bool) -> Option<Box<dyn FileReader>> {
        None
    }

    /// The provider's file for a session that has none recorded, or whose
    /// recorded one is gone. `everywhere`: also where a look is expensive.
    fn find_transcript<'a>(
        &self,
        state: &'a SessionState,
        _everywhere: bool,
    ) -> BoxFuture<'a, Option<PathBuf>> {
        self.source_transcript(state)
    }

    /// For as long as what it returns is there, this provider's compressed
    /// files are found as well, unpacked into `dir` (blocking).
    fn unpacks(&self, _dir: &Path) -> Option<super::codex_rollout::Unpacking> {
        None
    }

    /// The files of a session's subagents by their ids, given its own.
    fn child_chat_files<'a>(&self, _main: &'a Path) -> BoxFuture<'a, Vec<(String, PathBuf)>> {
        Box::pin(async { Vec::new() })
    }

    /// Whether something the chat of `state` is read from is there and cannot be
    /// read now, and was left out for that (blocking). `mains`: the files of it
    /// that were found; `others`: the names of what those build on.
    fn is_shut(&self, _state: &SessionState, _mains: &[PathBuf], _others: &[String]) -> bool {
        false
    }

    /// [`Self::child_chat_files`] of a session as its row has it.
    fn children_of<'a>(&'a self, state: &'a SessionState) -> BoxFuture<'a, Vec<(String, PathBuf)>> {
        Box::pin(async move {
            let mut children = Vec::new();
            for main in self.transcripts(state).await {
                children.extend(self.child_chat_files(&main).await);
            }
            children
        })
    }
}

/// A provider id this build does not know: every capability off.
pub struct UnknownAdapter;

impl ProviderAdapter for UnknownAdapter {
    fn provider(&self) -> Provider {
        Provider::Unknown(String::new())
    }

    fn spawn(&self, _launch: ManagedLaunch<'_>) {
        unreachable!("managed_adapter never returns the unknown-provider adapter")
    }
}

static UNKNOWN: UnknownAdapter = UnknownAdapter;

/// The adapter driving a session of `provider` over `transport`.
///
/// Claude over anything but the stream transport is the PTY driver (the
/// engine only ever stamps `Pty` or `Stream`).
pub fn adapter_for(provider: &Provider, transport: &Transport) -> &'static dyn ProviderAdapter {
    match provider {
        Provider::Claude if transport.is_stream() => &super::claude_stream::ADAPTER,
        Provider::Claude => &super::claude_pty::ADAPTER,
        other => managed_adapter(other).unwrap_or(&UNKNOWN),
    }
}

/// The adapter driving `state`.
pub fn session_adapter(state: &SessionState) -> &'static dyn ProviderAdapter {
    adapter_for(&state.provider, &state.transport)
}

/// The adapter that launches a managed (`/sessions/spawn-managed`) session
/// of `provider`; `None` for a provider with no managed driver. A managed
/// Claude spawn always runs the stream transport (the PTY path launches
/// through `/sessions/spawn`).
pub fn managed_adapter(provider: &Provider) -> Option<&'static dyn ProviderAdapter> {
    Some(match provider {
        Provider::Claude => &super::claude_stream::ADAPTER,
        Provider::Codex => &super::codex::ADAPTER,
        Provider::Copilot => &super::copilot::ADAPTER,
        Provider::Antigravity => &super::antigravity::ADAPTER,
        Provider::OpenCode => &super::opencode::ADAPTER,
        Provider::Pi => &super::pi::ADAPTER,
        Provider::Acp => &super::acp_agent::ADAPTER,
        Provider::Unknown(_) => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_matches_provider_and_transport() {
        for provider in Provider::ALL {
            let adapter = managed_adapter(provider).expect("every known provider is managed");
            assert_eq!(&adapter.provider(), provider);
            assert_eq!(
                &adapter_for(provider, &Transport::Stream).provider(),
                provider
            );
        }
        assert!(managed_adapter(&Provider::from("gemini")).is_none());
        let unknown = adapter_for(&Provider::from("gemini"), &Transport::Stream);
        assert!(!unknown.lists_models() && !unknown.stops_when_idle());

        // Claude has two drivers; only the stream one confirms by receipt.
        let pty = adapter_for(&Provider::Claude, &Transport::Pty);
        let stream = adapter_for(&Provider::Claude, &Transport::Stream);
        assert!(pty.pty_model_command() && !stream.pty_model_command());
        assert!(stream.interrupt_receipts() && !pty.interrupt_receipts());
        assert!(stream.stops_when_idle() && !pty.stops_when_idle());
        assert!(pty.writes_claude_transcript() && stream.writes_claude_transcript());
        assert!(stream.stamps_message_uuids() && !pty.stamps_message_uuids());
        assert!(std::ptr::addr_eq(
            managed_adapter(&Provider::Claude).unwrap(),
            stream
        ));
    }

    /// The capability table this port replaced, row by row: every flag must
    /// answer exactly what the old provider-name branches decided.
    #[test]
    fn capabilities_match_the_replaced_name_branches() {
        let names = [
            "claude",
            "codex",
            "copilot",
            "antigravity",
            "opencode",
            "pi",
            "acp",
        ];
        let row = |name: &str| adapter_for(&Provider::from(name), &Transport::Stream);
        let which = |flag: &dyn Fn(&dyn ProviderAdapter) -> bool| -> Vec<&str> {
            names.into_iter().filter(|name| flag(row(name))).collect()
        };

        assert_eq!(
            which(&|a| a.lists_models()),
            ["codex", "copilot", "antigravity", "opencode", "pi", "acp"]
        );
        assert_eq!(
            which(&|a| a.honours_spawn_env()),
            ["claude", "codex", "copilot", "antigravity", "acp"]
        );
        assert_eq!(which(&|a| a.stops_when_idle()), ["claude", "codex"]);
        assert_eq!(
            which(&|a| a.chat_file(false).is_some()),
            ["claude", "codex"]
        );
        assert_eq!(
            which(&|a| a.chat_file(true).is_some()),
            ["claude", "codex", "antigravity"]
        );
        assert_eq!(which(&|a| a.claims_generation_at_spawn()), ["codex"]);
        assert_eq!(
            which(&|a| a.prepends_instructions()),
            ["codex", "copilot", "opencode", "pi", "acp"]
        );
        assert!(!adapter_for(&Provider::Claude, &Transport::Pty).prepends_instructions());
        assert_eq!(which(&|a| a.bills_claude_account()), ["claude"]);
        assert_eq!(which(&|a| a.writes_claude_transcript()), ["claude"]);
        assert_eq!(
            which(&|a| a.post_switch_context_confirmation().is_some()),
            ["claude", "codex"]
        );
        let images: Vec<_> = names.into_iter().map(|n| row(n).image_use()).collect();
        assert_eq!(
            images,
            [
                ImageUse::Inline,
                ImageUse::Copy,
                ImageUse::Markers,
                ImageUse::Inline,
                ImageUse::Markers,
                ImageUse::Markers,
                ImageUse::Inline
            ]
        );

        let claude_pty = adapter_for(&Provider::Claude, &Transport::Pty);
        assert_eq!(claude_pty.image_use(), ImageUse::Inline);
        assert!(claude_pty.bills_claude_account());
        assert!(claude_pty.post_switch_context_confirmation().is_none());
        assert!(claude_pty.chat_file(true).is_some());
    }
}
