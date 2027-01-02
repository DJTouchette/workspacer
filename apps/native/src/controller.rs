//! A single background reducer owns network state. The UI receives coalesced,
//! immutable views; it never parses JSON or waits for I/O during rendering.
use crate::kernel::{Provider, SessionId, SessionMode, Transport, events, methods};
use anyhow::{Result, anyhow};
use futures_util::{
    StreamExt,
    future::{AbortHandle, Abortable, BoxFuture},
    stream::FuturesUnordered,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
    time::Duration,
};
use tokio::time::Instant;

use crate::conversation::conversation_controller::Held;
use crate::conversation::state::ReadBack;
use crate::launch::launch_controller::HandoffSpawn;
pub use crate::launch::new_session::NewSession;
pub use crate::launch::state::SpawnReceipt;
pub use crate::sessions::controls::Action;
pub use crate::sessions::state::{ActionReceipt, ArchiveReceipt, ChildTarget, PendingMessage};
use crate::sessions::terminal_controller::{Shell, ShellStep};
pub use crate::shell::view::View;
pub use crate::wire::bus::{hello_methods, method_matches};
pub use crate::workspace::state::ProjectTouchReceipt;

use crate::requests::{
    ContextRequest, ConversationRequest, FleetRequest, FollowUp, Policy, SessionsRequest, Settled,
    ShellRequest, TopologyRequest, WorkspaceRequest,
};
use crate::{
    conversation::transcript::Delta,
    launch::{Catalog, CatalogKey},
    sessions::session::Session,
    wire::backend::Backend,
    wire::bus::{Config, Event},
    wire::dto::session::SessionPatch,
};

pub(crate) const MAX_SESSIONS: usize = 10_000;

/// A request that would run on this machine (a file saved, its uploads, its
/// archive, a fork launched here) for a linked machine's
/// session. Calls that name the session, or read a folder or file keyed to
/// its machine, reach that machine through
/// [`crate::topology::federation::route`]; these name a path or run a local
/// method, so they are refused here instead. A read whose path is not on its
/// session's machine is refused too.
pub(crate) fn remote_runs_here(request: &ContextRequest) -> bool {
    use crate::requests::LaunchRequest;
    let elsewhere =
        |session: &str, path: &str| !crate::topology::federation::same_machine(session, path);
    let session = match request {
        ContextRequest::Workspace(WorkspaceRequest::FilePreview { session, target }) => {
            return elsewhere(session, &target.path);
        }
        ContextRequest::Workspace(
            WorkspaceRequest::SaveFile { session, .. }
            | WorkspaceRequest::CardDiff { session, .. }
            | WorkspaceRequest::PrLink { session, .. },
        )
        | ContextRequest::Sessions(
            SessionsRequest::Upload { session, .. } | SessionsRequest::SetArchive { session, .. },
        )
        | ContextRequest::Launch(LaunchRequest::Fork { session, .. }) => session,
        _ => return false,
    };
    crate::topology::federation::host_of(session).is_some()
}
/// The session a request would change, when it is one of that session's
/// controls (not a read): refused for a linked machine's Lookout, which its
/// hub only lets this app read ([`crate::sessions::session::Session::read_only_here`]).
pub(crate) fn session_write(request: &ContextRequest) -> Option<&str> {
    match request {
        ContextRequest::Sessions(
            SessionsRequest::ForgetSession { session }
            | SessionsRequest::EndSession { session, .. }
            | SessionsRequest::RewindFiles { session, .. }
            | SessionsRequest::RestoreCheckpoint { session, .. }
            | SessionsRequest::TaskStop { session, .. },
        ) => Some(session),
        _ => None,
    }
}
/// How often a changed view is published to the UI (20 a second): each
/// publish clones the view and re-renders the window.
pub(crate) const FRAME_INTERVAL: Duration = Duration::from_millis(50);
/// Conversation items per page: opening a session reads only the newest page,
/// and each "earlier messages" step widens the window by one more.
pub const CONVERSATION_PAGE: usize = 200;

/// The notice when a send's images reached the agent only as file paths.
pub const IMAGES_AS_MARKERS: &str =
    "Images were sent as file paths; the agent reads them from disk.";

/// Sessions just made, kept until a roster read lists them.
pub(crate) const MAX_CREATED_ROWS: usize = 16;

/// Said when something is asked of a launch shown ahead of its receipt.
pub(crate) const STILL_STARTING: &str =
    "This session is still starting; nothing was sent. Try again once it is up.";

/// What a read about a launch shown ahead of its receipt settles as, until
/// the receipt makes the session real and the read is made.
pub(crate) const STILL_STARTING_READ: &str =
    "This session is still starting; this shows once it is up.";

/// Commands waiting at most.
const COMMANDS: usize = 32;

pub mod beside;

pub enum Command {
    /// Consume a rendered UI intent; this does not acknowledge a remote tool.
    ConsumeUiRequest(u64),
    /// Bound to the pause the user actually saw, never a future stop episode.
    ResumePowerPause(u64),
    /// The user has been away (`true`) or is back (`false`). Away from a hub
    /// that sleeps when idle, the connection is closed so the host can
    /// sleep; back, it reconnects (the host wakes on that request).
    Away(bool),
    Select(SessionId),
    OpenRecent(Box<Session>),
    Request(ContextRequest),
    Act {
        session: SessionId,
        action: Action,
    },
    Refresh,
    /// Keep linked machines' rows in this file, and list what it has of
    /// those that are away (see [`crate::sessions::linked_rows`]).
    KeepLinked(std::path::PathBuf),
    /// Widen the selected conversation's window by one page of older items.
    LoadOlder,
    /// Widen it until it holds the item at `place`, however far back (see
    /// [`crate::conversation::state::ReadBack`]).
    LoadBack {
        session: SessionId,
        place: u64,
        /// Items from it to the end of the conversation.
        from_end: usize,
    },
    /// Re-read account usage now rather than at the next minute.
    RefreshUsage,
    /// Show a provider-native subagent's conversation as the chat (read-only),
    /// or return to its parent with `None`.
    ViewChild(Option<ChildTarget>),
    Create(NewSession),
    /// Keep this paused session's CLI started ahead of its next message, or
    /// none; see [`crate::launch::prewarm`].
    Prewarm(Option<NewSession>),
    /// Continue a session with the other provider; see [`crate::launch::handoff`].
    Handoff(crate::launch::handoff::Request),
    LoadModels {
        key: CatalogKey,
        refresh: bool,
    },
    /// Load these catalogs in the background, without changing the one New
    /// Agent shows, so the model menu can list every harness's models. A
    /// catalog already loaded or loading is not asked for again.
    PrefetchModels(Vec<CatalogKey>),
    /// An agent's interactive shell; see [`crate::sessions::terminal`].
    Terminal(crate::sessions::terminal::Command),
    /// The built-in browser; see [`crate::browser`].
    Browser(crate::browser::Command),
    /// The Hosts view opened (`true`) or closed: while open, `hosts.*` and
    /// `queue.*` events are watched and folded into `TopologyState::hosts_live`, and
    /// a reconnect re-reads the snapshot. The view reads it itself.
    WatchHosts(bool),
    /// Open another connection to this hub; see [`Controller::beside`].
    OpenBeside(Box<beside::Opening>),
}

#[derive(Clone)]
pub struct Controller {
    commands: tokio::sync::mpsc::Sender<Command>,
    pub views: tokio::sync::watch::Receiver<Arc<View>>,
}

impl Controller {
    pub(crate) fn channels() -> (
        Self,
        tokio::sync::mpsc::Receiver<Command>,
        tokio::sync::watch::Sender<Arc<View>>,
    ) {
        let (commands, incoming) = tokio::sync::mpsc::channel(COMMANDS);
        let (updates, views) = tokio::sync::watch::channel(Arc::new(View::default()));
        (Self { commands, views }, incoming, updates)
    }

    /// UI fixtures use the same bounded commands and latest-state channel.
    #[cfg(feature = "ui-tests")]
    pub fn test_channels() -> (
        Self,
        tokio::sync::mpsc::Receiver<Command>,
        tokio::sync::watch::Sender<Arc<View>>,
    ) {
        Self::channels()
    }

    /// Attach within an existing runtime (protocol tests and headless harness).
    /// The desktop uses EmbeddedBackend to own its runtime off the UI thread.
    pub fn start(config: Config) -> Self {
        let (controller, incoming, updates) = Self::channels();
        tokio::spawn(async move {
            let (backend, events) = Backend::connect(config);
            Self::run(backend, events, incoming, updates).await;
        });
        controller
    }

    pub(crate) async fn run(
        backend: Backend,
        events: async_channel::Receiver<Event>,
        incoming: tokio::sync::mpsc::Receiver<Command>,
        updates: tokio::sync::watch::Sender<Arc<View>>,
    ) {
        ControllerLoop::new(backend)
            .run(events, incoming, updates)
            .await;
    }

    pub fn command(&self, command: Command) -> Result<()> {
        let command = match command {
            Command::Refresh => {
                let view = self.views.borrow();
                if view.shell.power_paused {
                    Command::ResumePowerPause(view.shell.power_pause_generation)
                } else {
                    Command::Refresh
                }
            }
            other => other,
        };
        self.commands
            .try_send(command)
            .map_err(|_| anyhow!("Client busy or stopped; action was not queued"))
    }
}

pub(crate) enum Completion {
    /// (epoch, selection, the `beforeSeq` asked for, the page).
    Older(u64, u64, u64, Result<Value>),
    Request(u64, u64, ContextRequest, Result<Value>),
    Models(u64, u64, Result<Vec<crate::launch::ModelChoice>>),
    /// The Claude catalog read at connect: its (alias, label) version guesses.
    ModelSeed(u64, Result<Vec<(String, String)>>),
    /// A background catalog (`Command::PrefetchModels`).
    Prefetched(u64, CatalogKey, Result<Vec<crate::launch::ModelChoice>>),
    Spawn(u64, NewSession, Option<HandoffSpawn>, Result<Value>),
    HandoffBrief(u64, crate::launch::handoff::Request, Result<Value>),
    /// (call number, session, whether it was a discard, the reply).
    Prewarm(u64, SessionId, bool, Result<Value>),
    Fleet(u64, Result<Value>),
    /// (epoch, `peers_news` when asked, the connected hub's links from
    /// `federation.peers`).
    Peers(u64, u64, Result<Value>),
    /// (epoch, peer, its `sessions.snapshots`).
    PeerFleet(u64, String, Result<Value>),
    Usage(u64, Result<Value>),
    Installed(u64, Result<Value>),
    Child(u64, u64, Result<Value>),
    Conversation(u64, u64, Result<Value>),
    /// (epoch, a session opened from History, its `sessions.snapshot`).
    Children(u64, SessionId, Result<Value>),
    Action(u64, SessionId, Action, Result<Value>),
    /// (epoch, resume, its session's conversation after it ended).
    ResumeRead(u64, u64, Result<Value>),
    /// (epoch, agent, shell generation, step)
    Terminal(u64, String, u64, ShellStep),
    Browser(u64, crate::browser::browser_controller::Step),
}

pub(crate) struct ControllerLoop {
    pub(crate) backend: Backend,
    pub(crate) view: View,
    pub(crate) sessions: BTreeMap<SessionId, Session>,
    pub(crate) in_flight: FuturesUnordered<BoxFuture<'static, Completion>>,
    pub(crate) epoch: u64,
    pub(crate) selection: u64,
    pub(crate) fleet_pending: bool,
    /// Roster reads begun on this connection or any before it, and the
    /// number of the one whose reply was last applied.
    pub(crate) fleet_reads: u64,
    pub(crate) fleet_landed: u64,
    /// The reply last applied listed every session (it was not cut at the
    /// most rows held): only such a reply says a session left.
    pub(crate) fleet_whole: bool,
    /// Read the roster again once the read in flight lands: something
    /// changed after that read was asked for.
    pub(crate) fleet_again: bool,
    /// Snapshot events that arrived while a fleet read was in flight, laid
    /// over its reply so it cannot roll them back.
    pub(crate) fleet_overlay: BTreeMap<SessionId, SessionPatch>,
    /// Linked machines whose roster read is in flight.
    pub(crate) peer_seeds: BTreeMap<String, crate::sessions::peer_controller::PeerSeed>,
    /// Their rows kept on this device, where the window asked for that.
    pub(crate) linked_rows: Option<crate::sessions::linked_rows::LinkedRows>,
    /// Linked machines whose roster was read since the start: their rows held
    /// now are all there is, even when that is none.
    pub(crate) linked_heard: std::collections::BTreeSet<String>,
    /// Counts what events said of the links, so a `federation.peers` answer
    /// can tell that it is older than some of it.
    pub(crate) peers_news: u64,
    /// Resumes whose message is not yet known read or not, oldest first.
    pub(crate) resumes: Vec<crate::sessions::resumes::Resume>,
    pub(crate) conversation_pending: bool,
    /// The read in flight is a linked machine's poll from this cursor: only
    /// what changed after it, folded onto the transcript held.
    pub(crate) conversation_since: Option<u64>,
    /// The open linked-machine session was busy at the last tick.
    pub(crate) remote_was_busy: bool,
    /// The next linked-machine read takes the window whole.
    pub(crate) remote_resync: bool,
    /// The (epoch, selection) an older-page read is in flight for.
    pub(crate) older_read: Option<(u64, u64)>,
    /// False once a hub answered a `beforeSeq` read without the echo: it has
    /// no cursor, so older pages come from re-reading a larger window.
    pub(crate) cursor_paging: bool,
    /// Items requested for the selected conversation (newest first).
    pub(crate) conversation_limit: usize,
    pub(crate) buffered: Vec<Delta>,
    pub(crate) buffered_bytes: usize,
    pub(crate) resync_after_read: bool,
    /// The shown session, while it was last seen running (see
    /// [`ControllerLoop::read_on_stop`]).
    pub(crate) shown_live: Option<SessionId>,
    /// Where a `ready` that overtook the read in flight said the hub's log
    /// stood. That read is enough when it names the same; anything else
    /// reads again.
    pub(crate) ready_position: Option<crate::conversation::conversation_controller::LogMark>,
    /// The reactions that `ready` named.
    pub(crate) ready_reactions: Option<crate::conversation::reactions::ReactionList>,
    /// What the read the transcript shown came from named, and for which
    /// selection (see [`crate::conversation::conversation_controller::ReadMark`]).
    /// `None` when that read named nothing (an older engine), or the
    /// transcript shown is no read of this selection's.
    pub(crate) read_mark: Option<crate::conversation::conversation_controller::ReadMark>,
    /// Transcript reads ask the engine for the end of each long result
    /// (`clip`), until one on this connection answers without saying what
    /// it cut: that hub or engine predates `clip`, and is read whole.
    pub(crate) clip_results: bool,
    /// Whether the conversation read, and the older-page read, in flight
    /// asked for clipped results.
    pub(crate) conversation_clipped: bool,
    pub(crate) older_clipped: bool,
    /// The items that read asked for.
    pub(crate) older_limit: usize,
    /// The number of the last read back to a message.
    reads_back: u64,
    /// A reset arrived during the read: its snapshot may be the old
    /// generation, so live deltas wait for the re-read.
    pub(crate) reset_pending: bool,
    pub(crate) push_ready: bool,
    /// Events were lost since the last resync: read again what they carried.
    pub(crate) missed: bool,
    pub(crate) dirty: bool,
    pub(crate) fleet_dirty: bool,
    /// What just changed is what the user is waiting on (a conversation
    /// picked, its first rows, a launch's receipt): publish it now instead
    /// of at the next frame tick.
    pub(crate) urgent: bool,
    /// The first read since the user picked a conversation (or a child's
    /// transcript) has not landed yet. When it does, it is published at
    /// once too: a switch shown from held rows is still waiting on it, and
    /// the frame tick restarted by that switch's publish would hold it back
    /// a whole interval.
    pub(crate) switch_read: bool,
    /// How often coalesced changes are published ([`FRAME_INTERVAL`]).
    pub(crate) frame_interval: Duration,
    pub(crate) action_number: u64,
    /// The session whose failed send wrote `shell.notice`, if one did: a
    /// later send to it that goes through clears that warning, while a
    /// notice another action wrote stays.
    pub(crate) send_notice: Option<SessionId>,
    /// What rows asked of chats that are not open and the hub has not answered
    /// yet: (action number, session). They never hold the open chat.
    pub(crate) beside_out: Vec<(u64, SessionId)>,
    /// Projects have been read: `projectGroups.changed` is subscribed.
    pub(crate) groups_watch: bool,
    /// The moves changed after the read in flight was asked for.
    pub(crate) moves_again: bool,
    /// Since when their reads fail, and how many did: made again after a
    /// growing while.
    pub(crate) moves_failed: Option<(Instant, u32)>,
    /// The Hosts view is open: `hosts.*` and `queue.*` are subscribed.
    pub(crate) hosts_watch: bool,
    pub(crate) catalog_number: u64,
    pub(crate) catalog_abort: Option<AbortHandle>,
    /// The last loaded catalog per provider. The view shows one at a time, and
    /// switching provider (or a Codex project) used to discard it and wait on
    /// a fresh list. The engine's list does not depend on the project, so one
    /// per provider is reused for any. ACP agents share a provider, so the
    /// key is the provider and the agent id (empty for the others).
    pub(crate) catalogs: BTreeMap<(Provider, String), Catalog>,
    /// Background catalog loads in flight, by the same key as `catalogs`.
    pub(crate) prefetching: std::collections::BTreeSet<(Provider, String)>,
    /// [`crate::launch::model_catalog::alias_versions_generation`] the Claude catalogs were
    /// last named at.
    pub(crate) alias_generation: u64,
    pub(crate) request_aborts: BTreeMap<&'static str, AbortHandle>,
    /// The sessions launches and forks just made, each until a fleet read
    /// lists it (oldest first, at most [`MAX_CREATED_ROWS`]): a fork made
    /// while a launch is out, and that launch's receipt, each keep theirs.
    pub(crate) created_rows: Vec<SessionPatch>,
    /// What a composer resume showed ahead of the hub's answer, to take
    /// back if the launch is refused.
    pub(crate) resume_shown: Option<crate::launch::launch_controller::ResumeShown>,
    /// Launches (by number) whose session the hub has since reported at
    /// work: a turn under way, a card, or background work. Until then a
    /// launch's session at its prompt is still starting, not idle (see
    /// [`Self::session_list`]).
    pub(crate) launch_turned: BTreeSet<u64>,
    /// Launch messages the transcript has echoed before their session was
    /// seen at its first turn: the bubble is gone, but the session it
    /// started still reads Starting until that turn (see
    /// [`Self::awaiting_first_turn`]).
    /// The echo is the hub's copy of the message, written as the turn is
    /// handed to the agent; the reading of it at work can reach this loop
    /// after it (events and replies arrive on separate queues).
    pub(crate) echoed_launches: Vec<crate::sessions::state::PendingMessage>,
    /// What each launch's session (by launch number) had spent when first
    /// seen up after the hub took it: usage that has grown since is a turn
    /// run, even when no reading of it at work ever arrived (a lagging
    /// stream, then a roster read after the turn was done).
    pub(crate) launch_baseline: BTreeMap<u64, crate::sessions::session::TurnMark>,
    /// What each launch (by number) had to go on when the hub took it: the
    /// hub's finished-turn mark for its session then, and the wall time.
    /// A turn that ended since moves that mark, and the transcript shows
    /// the agent's reply stamped after it, even when usage says nothing
    /// (see [`crate::sessions::session_controller::LaunchTaken`]).
    pub(crate) launch_taken: BTreeMap<u64, crate::sessions::session_controller::LaunchTaken>,
    /// Sessions the hub reported at work while a launch was shown ahead of
    /// its receipt: the hub may name the launch's session itself, and its
    /// first turn can be reported before the receipt says which it is.
    pub(crate) seen_at_work: BTreeSet<SessionId>,
    /// The sessions the roster last published shows as still starting for
    /// that reason: a change republishes the roster.
    pub(crate) awaiting_shown: BTreeSet<SessionId>,
    /// The new session shown ahead of its launch's receipt, if any.
    pub(crate) launch_shown: Option<crate::launch::launch_controller::LaunchShown>,
    /// Launches shown whose worktree is being set up, by number: still out,
    /// but nothing waits for them (see `launch_progress`).
    pub(crate) background: BTreeMap<u64, crate::launch::launch_controller::LaunchShown>,
    /// The default launch profile the hub last named.
    pub(crate) default_account: Option<String>,
    /// Reads about that session, by slot, settled as still starting: made
    /// once its receipt confirms it.
    /// (`true`: its slot says so; `false`: the slot held a write on its
    /// way, and was left to it.)
    pub(crate) starting_reads: BTreeMap<&'static str, (ContextRequest, Option<u64>)>,
    /// Reads about a launch now confirmed, waiting for the write on its
    /// way in their slot (by its number) to settle.
    pub(crate) after_write: BTreeMap<&'static str, (ContextRequest, u64)>,
    pub(crate) last_fleet: Instant,
    pub(crate) last_conversation: Instant,
    pub(crate) usage_pending: bool,
    pub(crate) last_usage: Instant,
    pub(crate) installed_pending: bool,
    pub(crate) last_installed: Instant,
    pub(crate) child_pending: bool,
    /// The (seq, items) of the subagent transcript last read whole, in this
    /// visit to it: a read of the same one changes nothing and republishes
    /// nothing, and once there is one, polls ask only for what came after.
    pub(crate) child_seen: Option<(u64, usize)>,
    pub(crate) last_child: Instant,
    /// Settled transcripts of sessions shown earlier in this connection
    /// (least recently shown first): picking one again shows it at once.
    pub(crate) held_sessions: VecDeque<(SessionId, Held)>,
    pub(crate) held_children: VecDeque<(ChildTarget, Held)>,
    /// The connection epoch the transcript on screen was read in: one left
    /// over from an earlier connection is never held as this one's.
    pub(crate) transcript_epoch: u64,
    pub(crate) browsers: crate::browser::browser_controller::Browsers,
    pub(crate) shells: BTreeMap<String, Shell>,
    /// Shell ids replaced or ended in this run; their rows stay hidden.
    pub(crate) shell_generation: u64,
    /// When this connection came up, and which first replies since then have
    /// been logged, so the native log shows how long the window waited.
    pub(crate) connected_at: Instant,
    pub(crate) first_replies: BTreeSet<&'static str>,
    pub(crate) prewarm: crate::launch::prewarm::Prewarm,
    /// What the chats beside this one follow.
    pub(crate) window: tokio::sync::watch::Sender<beside::Window>,
    /// Set when this is a chat's connection beside the window's.
    pub(crate) beside: Option<beside::Beside>,
}

impl ControllerLoop {
    pub(crate) fn new(backend: Backend) -> Self {
        let can_resume_power_pause = backend.can_resume_power_pause();
        Self {
            backend,
            view: View {
                shell: crate::shell::state::ShellState {
                    can_resume_power_pause,
                    ..Default::default()
                },
                ..Default::default()
            },
            sessions: BTreeMap::new(),
            in_flight: FuturesUnordered::new(),
            epoch: 0,
            selection: 0,
            fleet_pending: false,
            fleet_reads: 0,
            fleet_landed: 0,
            fleet_whole: true,
            fleet_again: false,
            fleet_overlay: BTreeMap::new(),
            peer_seeds: BTreeMap::new(),
            linked_rows: None,
            linked_heard: Default::default(),
            peers_news: 0,
            resumes: Vec::new(),
            conversation_pending: false,
            conversation_since: None,
            remote_was_busy: false,
            remote_resync: false,
            older_read: None,
            cursor_paging: true,
            conversation_limit: CONVERSATION_PAGE,
            buffered: Vec::new(),
            buffered_bytes: 0,
            resync_after_read: false,
            shown_live: None,
            ready_position: None,
            ready_reactions: None,
            read_mark: None,
            clip_results: true,
            conversation_clipped: false,
            older_clipped: false,
            older_limit: CONVERSATION_PAGE,
            reads_back: 0,
            reset_pending: false,
            push_ready: false,
            missed: false,
            dirty: false,
            fleet_dirty: false,
            urgent: false,
            switch_read: false,
            frame_interval: FRAME_INTERVAL,
            action_number: 0,
            send_notice: None,
            beside_out: Vec::new(),
            groups_watch: false,
            moves_again: false,
            moves_failed: None,
            hosts_watch: false,
            catalog_number: 0,
            catalog_abort: None,
            catalogs: BTreeMap::new(),
            prefetching: Default::default(),
            alias_generation: crate::launch::model_catalog::alias_versions_generation(),
            request_aborts: BTreeMap::new(),
            created_rows: Vec::new(),
            resume_shown: None,
            launch_turned: BTreeSet::new(),
            echoed_launches: Vec::new(),
            launch_baseline: BTreeMap::new(),
            launch_taken: BTreeMap::new(),
            seen_at_work: BTreeSet::new(),
            awaiting_shown: BTreeSet::new(),
            launch_shown: None,
            background: BTreeMap::new(),
            default_account: None,
            starting_reads: BTreeMap::new(),
            after_write: BTreeMap::new(),
            last_fleet: Instant::now(),
            last_conversation: Instant::now(),
            usage_pending: false,
            last_usage: Instant::now(),
            installed_pending: false,
            last_installed: Instant::now(),
            child_pending: false,
            child_seen: None,
            last_child: Instant::now(),
            held_sessions: VecDeque::new(),
            held_children: VecDeque::new(),
            transcript_epoch: 0,
            browsers: Default::default(),
            shells: BTreeMap::new(),
            shell_generation: 0,
            connected_at: Instant::now(),
            first_replies: BTreeSet::new(),
            prewarm: Default::default(),
            window: Default::default(),
            beside: None,
        }
    }

    /// Logs the first `what` reply after a connect: its round trip and how
    /// long after the connect it landed.
    pub(crate) fn log_first_reply(&mut self, what: &'static str, requested: Instant) {
        if self.first_replies.insert(what) {
            tracing::info!(
                reply = what,
                round_trip_ms = requested.elapsed().as_millis() as u64,
                since_connect_ms = self.connected_at.elapsed().as_millis() as u64,
                "first reply after connect"
            );
        }
    }

    pub(crate) async fn run(
        mut self,
        events: async_channel::Receiver<Event>,
        mut commands: tokio::sync::mpsc::Receiver<Command>,
        updates: tokio::sync::watch::Sender<Arc<View>>,
    ) {
        // The window waits on the feed it found in the channel, which it may
        // have read before this loop's first publish (the embedded hub
        // starts after the window opens). Queue output into that same feed,
        // or the window only drains a terminal when something else
        // republishes the view.
        self.view.sessions.terminal_feed = updates.borrow().sessions.terminal_feed.clone();
        self.view.browser.feed = updates.borrow().browser.feed.clone();
        let mut frame = tokio::time::interval(self.frame_interval);
        frame.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut maintenance = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                command = commands.recv() => match command {
                    Some(Command::OpenBeside(opening)) => {
                        self.open_beside(*opening, updates.subscribe())
                    }
                    Some(command) => {
                        let _timer = crate::shell::perf::COMMAND.time();
                        self.handle_command(command).await
                    }
                    None => break,
                },
                event = events.recv() => match event {
                    Ok(event) => {
                        let _timer = crate::shell::perf::EVENT.time();
                        self.event(event).await
                    }
                    Err(_) => {
                        self.last_view("Backend event stream closed", &updates);
                        break;
                    }
                },
                _ = beside::window_changed(&mut self.beside) => {
                    if !self.follow_window() {
                        self.last_view("The window's connection ended", &updates);
                        break;
                    }
                }
                Some(result) = self.in_flight.next(), if !self.in_flight.is_empty() => {
                    let _timer = crate::shell::perf::COMPLETION.time();
                    self.complete(result).await
                }
                _ = frame.tick(), if self.dirty || self.fleet_dirty => {
                    let _timer = crate::shell::perf::PUBLISH.time();
                    self.publish(&updates)
                }
                _ = maintenance.tick() => {
                    let _timer = crate::shell::perf::MAINTAIN.time();
                    self.resync_missed().await;
                    self.retry_terminals_away().await;
                    self.maintain()
                }
            }
            // The frame tick coalesces streaming output; it only delays the
            // one view a user's own action is waiting for. The tick restarts
            // so the next coalesced publish is a full interval away.
            if self.take_urgent() {
                let _timer = crate::shell::perf::PUBLISH.time();
                self.publish(&updates);
                frame.reset();
            }
        }
        // Dropping in-flight calls and the bus closes pending calls and releases subscriptions.
    }

    /// This loop is ending: what it leaves on screen says so.
    fn last_view(&mut self, reason: &str, updates: &tokio::sync::watch::Sender<Arc<View>>) {
        if self.view.shell.connected {
            self.disconnected(reason.into(), false);
        }
        if self.fleet_dirty {
            self.view.sessions.roster = self.session_list();
        }
        updates.send_replace(Arc::new(self.view.clone()));
    }

    pub(crate) async fn handle_command(&mut self, command: Command) {
        match command {
            Command::Select(id) if self.sessions.contains_key(&id) => self.select(Some(id)).await,
            Command::OpenRecent(session) => {
                let id = session.id.clone();
                if !self.sessions.contains_key(&id) {
                    self.sessions.insert(id.clone(), *session);
                    self.read_children(id.clone());
                }
                self.fleet_dirty = true;
                self.select(Some(id)).await;
            }
            Command::ConsumeUiRequest(number) => {
                self.view.shell.ui_requests.retain(|r| r.number != number);
                self.dirty = true;
            }
            Command::Request(request) => {
                // Project changes made elsewhere are watched once projects
                // have been read.
                let groups = !self.groups_watch
                    && matches!(
                        request,
                        ContextRequest::Workspace(WorkspaceRequest::ProjectGroups)
                    )
                    && self.view.may_call(methods::PROJECT_GROUPS_LIST);
                self.request(request);
                self.groups_watch |= groups;
                if groups {
                    self.subscribe().await;
                }
            }
            Command::Act { session, action } => self.act(session, action),
            Command::Create(request) => self.create(request).await,
            Command::Prewarm(request) => self.want_prewarm(request),
            Command::Handoff(request) => self.handoff(request),
            Command::LoadModels { key, refresh } => self.load_models(key, refresh),
            Command::PrefetchModels(keys) => self.prefetch_models(keys),
            Command::ResumePowerPause(generation) => {
                if self.view.shell.power_pause_generation == generation && self.resume_power_pause()
                {
                    self.tell_beside(None);
                }
            }
            Command::Away(away) => {
                let detach = away && self.backend.sleeps_when_idle();
                if detach || !away {
                    self.backend.set_detached(detach);
                }
                self.tell_beside(Some(detach));
            }
            Command::RefreshUsage => self.fetch_usage(true),
            Command::KeepLinked(path) => self.keep_linked(path),
            Command::WatchHosts(watch) => {
                if watch != self.hosts_watch {
                    self.hosts_watch = watch;
                    if !watch {
                        self.view.topology.hosts_live = Default::default();
                        self.dirty = true;
                    }
                    self.subscribe().await;
                }
            }
            Command::Terminal(command) => self.terminal(command).await,
            Command::Browser(command) => self.browser(command).await,
            Command::ViewChild(target) => self.view_child(target).await,
            Command::LoadBack {
                session,
                place,
                from_end,
            } => {
                if self.view.sessions.selected.as_ref() == Some(&session) {
                    self.reads_back += 1;
                    let back = ReadBack::new(self.reads_back, place, from_end);
                    self.view.conversation.read_back = Some(back);
                    self.read_back();
                }
            }
            Command::LoadOlder => {
                if self.view.conversation.transcript.has_older
                    && !self.conversation_pending
                    && !self.older_pending()
                {
                    self.view.conversation.loading_older = true;
                    // Ask for the page before the window held; without a
                    // cursor (an older hub, or a window no longer held whole)
                    // re-read a larger window instead.
                    match self
                        .view
                        .conversation
                        .transcript
                        .page_cursor()
                        .filter(|_| self.cursor_paging)
                    {
                        Some(before) => self.fetch_older(before, CONVERSATION_PAGE),
                        None => {
                            self.conversation_limit += CONVERSATION_PAGE;
                            self.fetch_conversation();
                        }
                    }
                    self.dirty = true;
                }
            }
            Command::Refresh => {
                self.view.conversation.loading = self.view.shell.connected
                    && self
                        .view
                        .sessions
                        .selected
                        .as_ref()
                        .is_some_and(|id| !self.launching(id));
                self.fetch_fleet();
                if self.view.sessions.child.is_some() {
                    // Asked for: the whole transcript, not what is new in it.
                    self.child_seen = None;
                    self.fetch_child();
                } else {
                    self.fetch_conversation();
                }
                self.dirty = true;
            }
            _ => {}
        }
    }

    /// Reconnect after a power pause. False when there is none.
    fn resume_power_pause(&mut self) -> bool {
        if !self.view.shell.power_paused {
            return false;
        }
        match self.backend.resume_power_pause() {
            Ok(()) => {
                self.view.shell.power_paused = false;
                self.view.shell.notice = "Reconnecting at your request…".into();
            }
            Err(error) => self.view.shell.notice = error.to_string(),
        }
        self.dirty = true;
        true
    }

    /// Queue a backend call whose completion the loop handles. It is spawned
    /// so it starts now: the loop polls `in_flight` only between events, and the
    /// connect handler awaits a subscribe and terminal attaches first, which
    /// held the first fleet and usage reads back. Dropping `in_flight` (a
    /// disconnect, the loop ending) still cancels it.
    /// History does not say which agents a session had: its row does.
    fn read_children(&mut self, id: SessionId) {
        if !self.view.shell.connected || !self.view.may_call(methods::SESSIONS_SNAPSHOT) {
            return;
        }
        let params = json!({ "sessionId": &id });
        let (backend, epoch) = (self.backend.clone(), self.epoch);
        self.push_in_flight(Box::pin(async move {
            let row = backend.call(methods::SESSIONS_SNAPSHOT, params).await;
            Completion::Children(epoch, id, row)
        }));
    }

    pub(crate) fn push_in_flight(&mut self, call: BoxFuture<'static, Completion>) {
        struct AbortOnDrop(tokio::task::AbortHandle);
        impl Drop for AbortOnDrop {
            fn drop(&mut self) {
                self.0.abort();
            }
        }
        let handle = tokio::spawn(call);
        let abort = AbortOnDrop(handle.abort_handle());
        self.in_flight.push(Box::pin(async move {
            let _abort = abort;
            match handle.await {
                Ok(completion) => completion,
                Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
                // Cancelled only by dropping this future, which is then gone.
                Err(_) => std::future::pending().await,
            }
        }));
    }

    /// Whether a change the user is waiting on is ready to publish now;
    /// clears the request either way.
    pub(crate) fn take_urgent(&mut self) -> bool {
        std::mem::take(&mut self.urgent) && (self.dirty || self.fleet_dirty)
    }

    /// Sends the latest view, replacing it even when no window is open.
    pub(crate) fn publish(&mut self, updates: &tokio::sync::watch::Sender<Arc<View>>) {
        self.settle_shown_resumes();
        // Bubbles first: an echo that retires a launch's bubble ends its
        // session's starting overlay in this same roster.
        self.reconcile_messages();
        self.rename_aliases();
        self.note_first_turns();
        let awaiting = self.awaiting_sessions();
        if awaiting != self.awaiting_shown {
            self.awaiting_shown = awaiting;
            self.fleet_dirty = true;
        }
        if self.fleet_dirty {
            self.view.sessions.roster = self.session_list();
            self.fleet_dirty = false;
        }
        self.read_on_stop();
        updates.send_replace(Arc::new(self.view.clone()));
        self.dirty = false;
    }

    /// Reads again everything events keep current here, after some were lost
    /// ([`Event::Missed`]). Once a second at most, however many are lost: a
    /// view that cannot keep up must not add reads to what it is behind on.
    /// The last loss is always followed by one, so what is shown ends right.
    /// The connection is the same one: calls on their way still settle.
    pub(crate) async fn resync_missed(&mut self) {
        if !self.view.shell.connected || !std::mem::take(&mut self.missed) {
            return;
        }
        // One on its way may have been answered before the loss.
        self.fetch_fleet_fresh();
        if self.view.sessions.child.is_some() {
            self.fetch_child();
        } else if self.conversation_pending {
            self.ready_position = None;
            self.ready_reactions = None;
            self.resync_after_read = true;
        } else {
            self.remote_resync = true;
            self.fetch_conversation();
        }
        self.read_shared_documents();
        self.reread_jobs();
        self.read_hub_settings();
        if self.view.status("project-groups").is_some() {
            self.request(WorkspaceRequest::ProjectGroups);
        }
        if self.hosts_watch {
            self.request(TopologyRequest::Hosts);
            self.request(WorkspaceRequest::ProjectLinks);
        }
        // Lost output leaves a screen wrong until its shell replays it.
        let attached: Vec<_> = self
            .shells
            .iter()
            .filter(|(_, shell)| shell.wanted && shell.attached)
            .map(|(agent, _)| agent.clone())
            .collect();
        for agent in attached {
            self.attach_shell(&agent).await;
        }
        self.refresh_browsers();
        self.dirty = true;
    }

    /// The documents this client shares with others and hears about by
    /// events, which have no replay.
    fn read_shared_documents(&mut self) {
        // Re-read the shared archive on every connect: changes made by
        // another client while this one was away have no replay.
        self.request(SessionsRequest::Archive);
        // The same for the shared open set, which says what is Paused.
        self.request(SessionsRequest::OpenSessions);
        // And the finished-turn marks another client may have cleared.
        self.request(SessionsRequest::Unseen);
        // And the sidebar's own shared choices. A hub without them leaves
        // this device its own, never another hub's.
        if self.view.may_call(methods::SIDEBAR_SETTINGS) {
            self.request(SessionsRequest::Sidebar);
        } else {
            self.view.sessions.set_sidebar(None);
        }
        // And the pins and Later/Done marks (the Triage view's). A hub
        // without them shows none: never another hub's, held from
        // before this connection.
        if self.view.may_call(methods::SESSION_TRIAGE_GET) {
            self.request(SessionsRequest::Triage);
        } else {
            self.view.sessions.set_triage(None);
        }
        // What agents propose to change in the issue tracker: the
        // hub shows it to its owner only, and an older one to nobody.
        if self.view.may_call(methods::TICKETS_PROPOSALS) {
            self.request(WorkspaceRequest::TicketProposals);
        }
        // A hub without the Lookout refuses the read, and its row stays
        // hidden.
        if self.view.may_call(methods::LOOKOUT_STATUS) {
            self.request(SessionsRequest::Lookout);
        }
        self.read_moves();
    }

    /// The hub's moves of sessions between machines. A move under way says so
    /// every second: a read in flight is let finish, and made again after.
    fn read_moves(&mut self) {
        if !self.view.may_call(methods::SESSIONS_MOVES) {
            self.view.topology.forget_moves();
            return;
        }
        self.moves_again = self.view.topology.moves.is_loading();
        if !self.moves_again {
            self.request(TopologyRequest::Moves);
        }
    }

    /// The hub's jobs or their runs changed: read again what this client has
    /// read before. The runs, and one job's own, only once a page showed them.
    fn reread_jobs(&mut self) {
        // A hub that refused the first read refuses every one.
        let refused = self
            .view
            .status("jobs")
            .is_some_and(|s| !s.loading && s.error.is_some());
        // A chat beside the window's leaves the jobs to the window's.
        if refused || self.beside.is_some() || !self.view.may_call(methods::JOBS_LIST) {
            return;
        }
        self.request(FleetRequest::Jobs);
        let fleet = &self.view.fleet;
        let runs = fleet.runs.request.clone();
        let history = fleet.history.request.clone();
        for request in [runs, history].into_iter().flatten() {
            self.request(request);
        }
    }

    /// Reads the shared settings again, unless a save is on its way: it
    /// answers with the whole config, and its receipt says whether it held.
    fn read_hub_settings(&mut self) {
        let saving = self.view.shell.hub_settings.status().is_some_and(|s| {
            s.loading && matches!(s.request, ShellRequest::HubSettings { set: Some(_) })
        });
        if !saving && self.view.may_call(methods::CONFIG_GET) {
            self.request(ShellRequest::HubSettings { set: None });
        }
    }

    /// Once a second: slow fleet and usage reads, terminal keepalives, and
    /// conversation polling where there is no push feed.
    pub(crate) fn maintain(&mut self) {
        // A launch's Starting overlay ends by time too: republish when it
        // has, without waiting on another snapshot.
        if self.awaiting_sessions() != self.awaiting_shown {
            self.dirty = true;
        }
        if !self.view.shell.connected {
            return;
        }
        self.copy_window_reads();
        self.save_linked();
        if self.last_fleet.elapsed() >= Duration::from_secs(30) {
            self.fetch_fleet();
        }
        // The hub caches its report for 60s; polling at a quarter of that
        // picks up each new report within 15s instead of up to a minute late.
        let own = self.beside.is_none();
        if own && self.last_usage.elapsed() >= Duration::from_secs(15) {
            self.fetch_usage(false);
        }
        // Installs change rarely; this catches one made while the app runs.
        if own && self.last_installed.elapsed() >= Duration::from_secs(10 * 60) {
            self.fetch_installed();
        }
        if let Some((since, tries)) = self.moves_failed
            && !self.view.topology.moves.is_loading()
            && since.elapsed() >= Duration::from_secs(5 << tries.saturating_sub(1).min(4))
        {
            self.read_moves();
        }
        self.keep_terminals_alive();
        self.keep_browsers();
        // Ready suppresses fast polling. A slow reconciliation also repairs
        // a provider restart behind an otherwise healthy hub.
        if let Some(busy) = self.remote_busy()
            && std::mem::replace(&mut self.remote_was_busy, busy)
            && !busy
            && self.remote_pace() != Some(Duration::MAX)
        {
            // A turn just ended: read the window whole once, so what a poll
            // from the cursor cannot see (a log rebuilt past it) heals.
            self.remote_resync = true;
        }
        let pace = if let Some(pace) = self.remote_pace() {
            pace
        } else if self.push_ready {
            Duration::from_secs(30)
        } else {
            Duration::from_secs(1)
        };
        if self.view.sessions.child.is_some() {
            // Subagent transcripts have no push feed: poll while it runs.
            if self.child_running() && self.last_child.elapsed() >= Duration::from_secs(2) {
                self.fetch_child();
            }
        } else if self.remote_resync || self.last_conversation.elapsed() >= pace {
            self.fetch_conversation();
        }
    }

    /// How often to poll a linked machine's open conversation, which has no
    /// push feed here: every read is a hop through the connected hub. Fast
    /// only while that session works or holds a card; `Duration::MAX` (no
    /// poll) while its machine is unreachable. `None` for a local selection.
    pub(crate) fn remote_pace(&self) -> Option<Duration> {
        let id = self.view.sessions.selected.as_ref()?;
        let host = crate::topology::federation::host_of(id.as_str())?;
        Some(if !self.view.topology.peers.reachable(host) {
            Duration::MAX
        } else if self.remote_busy() == Some(true) {
            Duration::from_secs(2)
        } else {
            Duration::from_secs(15)
        })
    }

    /// Whether the open linked-machine session works or holds a card;
    /// `None` for a local selection.
    fn remote_busy(&self) -> Option<bool> {
        let id = self.view.sessions.selected.as_ref()?;
        crate::topology::federation::host_of(id.as_str())?;
        Some(self.sessions.get(id).is_some_and(|session| session.busy()))
    }

    pub(crate) fn request(&mut self, request: impl Into<ContextRequest>) {
        let mut request = request.into();
        // Not offered by this hub, or no hub to ask: nothing is made, and
        // nothing is settled either (a launch's "still starting" included).
        if request.method().is_some_and(|m| !self.view.may_call(m))
            || !self.view.shell.connected && request.method().is_some()
        {
            return;
        }
        // Nothing can be asked about a launch shown ahead of its receipt:
        // the hub may not know the session yet. A write that names other
        // sessions too goes ahead for those. A change the user asked for
        // settles as refused, the way any refused change does. A read
        // settles as "still starting", so the panel that asked says so
        // instead of staying empty, and is made once the receipt confirms
        // the session (`replay_starting_reads`). The mark that the user
        // looked is simply not made.
        let starting: Vec<SessionId> = self
            .launches_shown()
            .map(|shown| shown.session.clone())
            .filter(|id| request.sessions().contains(&id.as_str()))
            .collect();
        for shown in starting {
            let seen = matches!(
                request,
                ContextRequest::Sessions(
                    SessionsRequest::MarkSeen { .. }
                        | SessionsRequest::Read { .. }
                        | SessionsRequest::MarkRead { .. }
                )
            );
            let asked = request.never_superseded() || request.queued();
            match request.clone().without_session(shown.as_str()) {
                Some(rest) => request = rest,
                None => {
                    if !seen {
                        self.settle_starting(request, asked);
                    }
                    return;
                }
            }
        }
        if let ContextRequest::Conversation(ConversationRequest::SubagentHistory { session, agent }) =
            &request
            && (self.view.sessions.selected.as_ref() != Some(session)
                || !self
                    .sessions
                    .get(session)
                    .is_some_and(|parent| parent.provider_agent(agent.as_str()).is_some()))
        {
            return;
        }
        let key = request.key();
        // Files, git and uploads of a linked machine's session are on that
        // machine: never read or write this one's under its paths.
        if remote_runs_here(&request) {
            self.action_number += 1;
            let number = self.action_number;
            if let Some(slot) = self.view.slot_mut(key) {
                slot.finish(
                    number,
                    request,
                    &Value::Null,
                    Some(crate::topology::federation::REMOTE_ONLY_THERE.into()),
                );
            }
            self.dirty = true;
            return;
        }
        if let Some(notice) = session_write(&request)
            .and_then(|id| self.sessions.get(id))
            .and_then(crate::sessions::session::Session::read_only_notice)
        {
            self.action_number += 1;
            let number = self.action_number;
            self.note_refused_end(&request, &notice);
            if let Some(slot) = self.view.slot_mut(key) {
                slot.finish(number, request, &Value::Null, Some(notice));
            }
            self.dirty = true;
            return;
        }
        // Every request settles in a slot on its context's slice.
        let Some(slot) = self.view.slot(key) else {
            debug_assert!(false, "request {key} has no slot");
            return;
        };
        let in_flight = slot
            .status()
            .map(|s| (s.loading, slot.request(), s.error.is_some()));
        // A write already on its way cannot be recalled (see
        // `Policy::never_superseded`).
        if let Some((true, Some(before), _)) = &in_flight
            && before.never_superseded()
        {
            return;
        }
        self.action_number += 1;
        let number = self.action_number;
        let queued = request.queued();
        if !queued && let Some(abort) = self.request_aborts.remove(key) {
            abort.abort();
        }
        let (abort, registration) = AbortHandle::new_pair();
        if !queued {
            self.request_aborts.insert(key, abort);
        }
        let keep = in_flight.is_some_and(|(_, before, failed)| {
            before.is_some_and(|before| request.keeps(&before, failed))
        });
        if let Some(slot) = self.view.slot_mut(key) {
            slot.begin(number, request.clone(), keep);
        }
        // The slot is asked something else: a read waiting behind its write
        // is not made over it.
        self.after_write.remove(key);
        if let ContextRequest::Sessions(SessionsRequest::Lookout) = &request {
            self.view.sessions.lookout_read_sent();
        }
        let backend = self.backend.clone();
        let epoch = self.epoch;
        self.push_in_flight(Box::pin(async move {
            let result = Abortable::new(request.run(&backend), registration)
                .await
                .unwrap_or_else(|_| Err(anyhow!("Request superseded")));
            Completion::Request(epoch, number, request, result)
        }));
        self.dirty = true;
    }

    pub(crate) async fn select(&mut self, id: Option<SessionId>) {
        // Re-selecting the shown conversation (a reconnect, or an event-stream
        // lag reconciliation) re-reads it behind the rows already on screen
        // instead of blanking a reply mid-stream.
        let keep =
            id.is_some() && self.view.sessions.selected == id && self.view.sessions.child.is_none();
        if !keep {
            // Leaving a settled conversation: keep it for a quick way back.
            self.hold_transcript();
        }
        self.selection += 1;
        if !keep {
            // Another transcript: the read below says which log it is.
            self.read_mark = None;
        }
        self.ready_position = None;
        self.ready_reactions = None;
        self.view.sessions.selected = id;
        self.view.sessions.child = None;
        self.child_pending = false;
        self.child_seen = None;
        for key in [
            "history",
            "subagent-history",
            "changes",
            "branch-changes",
            "diff",
            "card-diff",
            "file-preview",
        ] {
            if let Some(slot) = self.view.slot_mut(key) {
                slot.clear();
            }
            if let Some(abort) = self.request_aborts.remove(key) {
                abort.abort();
            }
        }
        // A conversation shown earlier in this connection comes back at once,
        // with the pages the user had loaded; the read below still runs and
        // folds into it with the same identity-stable keys as a reseed.
        let mut held = false;
        if !keep {
            let back = self.take_held(None);
            held = back.is_some();
            if let Some(back) = &back {
                self.transcript_epoch = back.epoch;
            }
            self.conversation_limit = back.as_ref().map_or(CONVERSATION_PAGE, |h| h.limit);
            self.view.conversation.transcript = back.map(|h| h.transcript).unwrap_or_default();
        }
        // A launch shown ahead of its receipt has nothing to read: it shows
        // its first message as a bubble, never a loader, however it is
        // picked again (a switch back, the re-select of a reconnect).
        self.view.conversation.loading = self
            .view
            .sessions
            .selected
            .as_ref()
            .is_some_and(|id| !self.launching(id))
            && !held
            && self.view.conversation.transcript.rows.is_empty();
        self.view.conversation.loading_older = false;
        self.view.conversation.read_back = None;
        self.conversation_pending = false;
        self.remote_was_busy = false;
        // A linked machine's held rows are reconciled by the whole window,
        // not polled from a cursor that may be long out of date.
        self.remote_resync = held;
        self.push_ready = false;
        self.buffered.clear();
        self.subscribe().await;
        self.fetch_conversation();
        self.dirty = true;
        // The user picked this: show the switch (and any rows held) now,
        // and the read it waits on the moment it lands (when one went: none
        // does for no selection, while disconnected, or for a launch ahead
        // of its receipt). Re-reading the conversation shown is no switch,
        // though a switch still waiting goes on waiting, on this read.
        self.urgent = true;
        self.switch_read = (self.switch_read || !keep) && self.conversation_pending;
    }

    /// What a settled request asks of the loop beyond its context's slice.
    pub(crate) async fn follow_up(&mut self, follow_up: FollowUp) {
        match follow_up {
            FollowUp::LinksChanged => {
                if self.hosts_watch {
                    self.request(WorkspaceRequest::ProjectLinks);
                }
            }
            FollowUp::PeersChanged => self.fetch_peers(),
            FollowUp::MovesChanged => self.read_moves(),
            FollowUp::LookoutClosed => {
                // A read of the roster keeps the open chat whatever it says,
                // and this one takes no message any more.
                let open = self.view.sessions.selected.as_ref();
                let gone = open.and_then(|id| self.sessions.get(id)).is_some_and(|s| {
                    let here = crate::topology::federation::host_of(s.id.as_str()).is_none();
                    s.lookout && here && !s.stopped()
                });
                if gone {
                    self.select(None).await;
                }
                self.fetch_fleet_fresh();
            }
            FollowUp::TriageStale => self.request(SessionsRequest::Triage),
            FollowUp::AskLinked(request) => self.request(request),
            FollowUp::Forgotten(id) => {
                if self.sessions.get(id.as_str()).is_some_and(Session::stopped) {
                    self.sessions.remove(id.as_str());
                    self.held_sessions
                        .retain(|(held, _)| held.as_str() != id.as_str());
                    self.fleet_dirty = true;
                }
            }
            FollowUp::Forked {
                source,
                fork: id,
                label,
            } => {
                let source = self.sessions.get(&source).cloned().unwrap_or_default();
                let row = SessionPatch {
                    session_id: Some(id.clone()),
                    cwd: Some(source.cwd.clone()),
                    provider: Some(source.provider.clone()),
                    transport: Some(Transport::Stream),
                    mode: Some(SessionMode::Unknown),
                    model: Some(source.model.clone()),
                    label: Some(label.unwrap_or_default()),
                    parent_session_id: Some(source.parent_session_id.clone()),
                    ..Default::default()
                };
                let notice = format!("Forked from {}", source.title());
                self.open_made(id, row, notice).await;
            }
            FollowUp::Continued {
                session: id,
                provider,
                cwd,
                title,
            } => {
                let row = SessionPatch {
                    session_id: Some(id.clone()),
                    cwd: Some(cwd.into()),
                    provider: Some(provider),
                    transport: Some(Transport::Stream),
                    mode: Some(SessionMode::Unknown),
                    label: Some(title),
                    ..Default::default()
                };
                let notice = "Continuing in a copy; the original is not changed".to_owned();
                self.open_made(id, row, notice).await;
            }
        }
    }

    /// Open a session the hub just made, shown as `row` until it lists it.
    async fn open_made(&mut self, id: SessionId, row: SessionPatch, notice: String) {
        if !self.sessions.contains_key(&id) {
            self.upsert_patch(&row);
            self.fleet_dirty = true;
        }
        // Like a spawn: a fleet read served before the hub lists it must
        // not drop it.
        self.keep_created_row(row);
        self.view.shell.notice = notice;
        self.select(Some(id)).await;
        self.fetch_fleet();
    }

    pub(crate) fn disconnected(&mut self, reason: String, power_paused: bool) {
        self.epoch += 1;
        // Their answers carry the old epoch and are dropped: ask again later.
        self.prefetching.clear();
        // The hub that guessed the alias versions is gone; its guesses go too.
        // (A chat beside the window's leaves that to the window's.)
        if self.beside.is_none() {
            crate::launch::model_catalog::forget_alias_guesses();
        }
        self.view.shell.connected = false;
        self.view.shell.ui_requests.clear();
        // The next connection may be to another hub.
        self.view.topology.overloaded = None;
        const LOST: &str = "Connection lost. Check the result before retrying.";
        for key in View::slot_keys() {
            if let Some(slot) = self.view.slot_mut(key) {
                slot.lose(LOST);
            }
        }
        self.view.launch.catalog.loading = false;
        self.view.launch.catalog.error = Some("Hub disconnected. Reconnect to load models.".into());
        // The writes they waited on were lost with the connection.
        self.after_write.clear();
        self.terminals_disconnected();
        self.browsers_disconnected();
        self.view.conversation.loading = false;
        self.view.sessions.loading = false;
        // No Lookout row while there is no hub to ask.
        self.view.sessions.set_lookout(None);
        self.view.shell.power_paused = power_paused;
        if power_paused {
            self.view.shell.power_pause_generation = self.epoch;
        }
        self.view.shell.notice = if power_paused {
            if self.view.shell.can_resume_power_pause {
                "Server requested a reconnect pause. Reconnect when you want to inspect or wake it."
                    .into()
            } else {
                "Local hub connection is paused. Restart it through its owning host when ready."
                    .into()
            }
        } else if reason == crate::wire::bus::DETACHED
            || reason.starts_with(crate::wire::bus::WAKING)
        {
            reason
        } else if self.view.shell.can_resume_power_pause {
            format!("{reason}. Reconnecting…")
        } else {
            reason
        };
        self.push_ready = false;
    }

    pub(crate) async fn event(&mut self, event: Event) {
        match event {
            Event::Connected => {
                self.epoch += 1;
                // Everything is read anew below.
                self.missed = false;
                self.view.shell.connection = self.epoch;
                let own = self.beside.is_none();
                // Only this hub's own seed (fetched below) names the aliases.
                if own {
                    crate::launch::model_catalog::forget_alias_guesses();
                }
                self.connected_at = Instant::now();
                self.first_replies.clear();
                // Whatever is connected now speaks for itself.
                self.clip_results = true;
                self.view.sessions.resync_sets();
                self.view.shell.connected = true;
                self.view.shell.methods = self.backend.methods().map(Arc::new);
                self.view.shell.power_paused = false;
                self.view.shell.notice.clear();
                self.fleet_pending = false;
                self.fleet_again = false;
                self.conversation_pending = false;
                self.usage_pending = false;
                self.installed_pending = false;
                self.peer_seeds.clear();
                self.resume_reads_lost();
                self.view.topology.peers = Default::default();
                self.view.topology.forget_moves();
                self.moves_failed = None;
                self.fetch_fleet();
                if own {
                    self.fetch_usage(false);
                    self.fetch_installed();
                    self.fetch_model_seed();
                }
                // Settle what this client left warm, or still wants.
                self.drive_prewarm();
                // The Lookout's status: never one held from another hub or
                // from before this connection.
                self.view.sessions.set_lookout(None);
                self.read_shared_documents();
                // What this client follows from the shared config (Simplified chat),
                // from a hub that says it can be read.
                if self.view.shell.methods.is_some() {
                    self.read_hub_settings();
                }
                // The tracker's status names the projects whose ticket keys
                // link in chat, before the Tickets page or `#` menu opens.
                // Once it has answered, a reconnect keeps that answer (the
                // Tickets page reads it again when it opens).
                if self.view.workspace.ticket_providers.ready().is_none() {
                    self.request(WorkspaceRequest::TicketProviders);
                }
                // Where a launch could run: the New Agent host picker shows
                // only when this hub answers (older hubs have no queue).
                if own {
                    self.request(TopologyRequest::QueueTargets {
                        provider: None,
                        cwd: None,
                    });
                }
                if self.hosts_watch {
                    self.request(TopologyRequest::Hosts);
                    self.request(WorkspaceRequest::ProjectLinks);
                }
                let child = self.view.sessions.child.clone();
                self.select(self.view.sessions.selected.clone()).await;
                if child.is_some() {
                    self.view_child(child).await;
                }
                self.reopen_terminals().await;
                self.rewatch_browsers();
                // Last, being the least pressing: agents' proposed jobs wait
                // for the owner too, and the menu counts them.
                if own && self.view.may_call(methods::JOBS_LIST) {
                    self.request(FleetRequest::Jobs);
                }
            }
            Event::Disconnected(reason) => self.disconnected(reason, false),
            Event::PowerPaused => self.disconnected(String::new(), true),
            Event::Missed => {
                self.missed = true;
                return;
            }
            Event::Data {
                topic,
                mut data,
                hub,
            } => {
                // Host and queue events, this hub's and forwarded peers', only
                // feed the Hosts view and the overload warning; they own
                // nothing locally.
                if crate::topology::hosts::Live::handles(&topic) {
                    if self
                        .view
                        .topology
                        .note_overload(&topic, hub.as_deref(), &data)
                    {
                        self.dirty = true;
                    }
                    if self.hosts_watch
                        && self
                            .view
                            .topology
                            .hosts_live
                            .apply(&topic, hub.as_deref(), &data)
                    {
                        self.dirty = true;
                    }
                    return;
                }
                // Saved project links changed on this hub (a forwarded peer's
                // links are about its own projects): re-read the matrix.
                if topic == events::PROJECT_LINKS_CHANGED {
                    if self.hosts_watch && hub.as_deref().is_none_or(str::is_empty) {
                        self.request(WorkspaceRequest::ProjectLinks);
                    }
                    return;
                }
                // Links coming and going on the connected hub itself.
                if topic == events::HUB_PEER_CONNECTED || topic == events::HUB_PEER_DISCONNECTED {
                    if hub.as_deref().is_none_or(str::is_empty) {
                        self.peer_event(&topic, &data);
                        if let Some(host) = data["peer"].as_str() {
                            if topic == events::HUB_PEER_CONNECTED {
                                let resync = data["resync"] == true;
                                self.reattach_terminals_on(host, resync).await;
                                self.rewatch_browsers_on(host, resync);
                            } else {
                                self.terminals_away_on(host);
                                self.browsers_away_on(host);
                            }
                        }
                    }
                    return;
                }
                // A linked machine's session, republished stamped with its
                // name: keyed to that machine, never taken as this one's.
                // Its terminals shown here come the same way. Its other events
                // (conversation feeds included) are not followed; the open
                // conversation is polled instead.
                if let Some(host) = hub.as_deref().filter(|h| !h.is_empty()) {
                    if topic == events::SESSIONS_SNAPSHOT {
                        self.peer_snapshot(host, data);
                    } else if let Some(shell) = topic.strip_prefix(events::PTY_BYTES_PREFIX) {
                        if crate::topology::federation::host_of(shell) == Some(host) {
                            self.terminal_bytes(shell, &data).await;
                        }
                    } else if (topic == events::PTY_EXIT || topic == events::PTY_DESYNC)
                        && let Some(shell) = crate::wire::dto::session::named_session(&data)
                        && crate::topology::federation::host_of(shell.as_str()) == Some(host)
                    {
                        self.terminal_signal(shell.as_str(), topic == events::PTY_EXIT)
                            .await;
                    } else {
                        let named = crate::wire::dto::session::named_session(&data);
                        let shown =
                            topic
                                .strip_prefix(events::BROWSER_FRAME_PREFIX)
                                .or_else(|| {
                                    (named.as_ref().filter(|_| topic == events::BROWSER_CHANGED))
                                        .map(|session| session.as_str())
                                });
                        let theirs = crate::topology::federation::host_of;
                        if shown.is_some_and(|session| theirs(session) == Some(host)) {
                            self.browser_event(&topic, &mut data);
                        }
                    }
                    return;
                }
                if crate::wire::dto::session::relayed(&data) {
                    return;
                }
                if let Some(shell) = topic.strip_prefix(events::PTY_BYTES_PREFIX) {
                    // Output reaches the window through the feed's own wake.
                    self.terminal_bytes(shell, &data).await;
                    return;
                }
                if self.browser_event(&topic, &mut data) {
                    return;
                }
                if topic == events::SESSIONS_SNAPSHOT {
                    // Snapshots repeat what is already held; only a change
                    // republishes (upsert marks the fleet).
                    self.upsert(&data);
                    self.overlay_snapshot(&data);
                    if data.get("mode").is_some()
                        && let Some(id) = crate::wire::dto::session_id(&data)
                    {
                        self.launch_session_described(id);
                        self.resumed_session_described(&id.into());
                    }
                    return;
                }
                if topic == events::PTY_EXIT || topic == events::PTY_DESYNC {
                    if let Some(shell) = crate::wire::dto::session::named_session(&data) {
                        self.terminal_signal(shell.as_str(), topic == events::PTY_EXIT)
                            .await;
                    }
                } else if crate::shell::ui_requests::TOPICS.contains(&topic.as_str()) {
                    self.queue_ui_request(&topic, &data);
                } else if topic == events::SESSION_ARCHIVE_CHANGED {
                    if self.view.sessions.adopt_archive_document(&data) {
                        self.dirty = true;
                    }
                } else if topic == events::PROJECT_GROUPS_CHANGED {
                    if self.view.status("project-groups").is_some() {
                        self.request(WorkspaceRequest::ProjectGroups);
                    }
                } else if topic == events::TICKETS_PROPOSALS_CHANGED {
                    // A hub that refused the first read refuses every one.
                    let refused = self
                        .view
                        .status("ticket-proposals")
                        .is_some_and(|s| !s.loading && s.error.is_some());
                    if !refused && self.view.may_call(methods::TICKETS_PROPOSALS) {
                        self.request(WorkspaceRequest::TicketProposals);
                    }
                } else if topic == events::SESSIONS_MOVES_CHANGED {
                    self.read_moves();
                } else if topic == events::JOBS_CHANGED {
                    self.reread_jobs();
                } else if topic == events::SESSION_OPEN_CHANGED {
                    if self.view.sessions.adopt_open_document(&data) {
                        self.dirty = true;
                    }
                } else if topic == events::SESSION_SEEN_CHANGED {
                    if self.view.sessions.adopt_unseen_document(&data) {
                        self.dirty = true;
                    }
                } else if topic == events::SESSION_READ_CHANGED {
                    if self.view.sessions.adopt_read(&data) {
                        self.dirty = true;
                    }
                } else if topic == events::SIDEBAR_SETTINGS_CHANGED {
                    if self.view.sessions.adopt_sidebar_document(&data) {
                        self.dirty = true;
                    }
                } else if topic == events::SESSION_TRIAGE_CHANGED {
                    if self.view.sessions.adopt_triage_document(&data) {
                        self.dirty = true;
                    }
                } else if topic == events::LAUNCH_PROGRESS {
                    self.launch_progress(&data);
                } else if topic == events::CONFIG_CHANGED {
                    self.read_hub_settings();
                    self.view.shell.config_changes += 1;
                    // Which Chromium runs is in there.
                    if self.view.browser.available == Some(false) {
                        self.list_browsers();
                    }
                } else if topic == events::LOOKOUT_CHANGED {
                    if self.view.sessions.adopt_lookout_document(&data) {
                        self.dirty = true;
                    }
                } else if self.view.sessions.child.is_none()
                    && self.view.sessions.selected.as_ref().is_some_and(|id| {
                        topic == format!("{}{id}", events::SESSIONS_CONVERSATION_PREFIX)
                    })
                {
                    self.conversation_event(data);
                }
            }
        }
        self.dirty = true;
    }

    /// A UI request from the bus, queued for the window, or a warning when
    /// it cannot be.
    pub(crate) fn queue_ui_request(&mut self, topic: &str, data: &Value) {
        match crate::shell::ui_requests::parse(topic, data) {
            Ok(Some((intent, payload)))
                if self.view.shell.ui_requests.len() < crate::shell::ui_requests::MAX_PENDING =>
            {
                self.action_number += 1;
                self.view
                    .shell
                    .ui_requests
                    .push(crate::shell::ui_requests::Request {
                        number: self.action_number,
                        intent,
                        payload,
                    });
            }
            Ok(Some(_)) => {
                self.view.shell.ui_request_warning =
                    "UI request queue is full; the new request was not applied.".into()
            }
            Err(error) => self.view.shell.ui_request_warning = error.to_string(),
            Ok(None) => (),
        }
    }

    pub(crate) async fn complete(&mut self, completion: Completion) {
        match completion {
            Completion::Request(epoch, number, request, result) => {
                let key = request.key();
                if epoch != self.epoch
                    || (!request.settles_out_of_order()
                        && self.view.status(key).is_none_or(|s| s.number != number))
                {
                    return;
                }
                let (value, error) = match result {
                    Ok(v) => (v, None),
                    Err(e) => (Value::Null, Some(e.to_string())),
                };
                let settled = Settled {
                    number,
                    reply: &value,
                    error: error.as_deref(),
                };
                let follow_up = request.apply(&settled, &mut self.view);
                let agents_saved = settled.error.is_none()
                    && matches!(&request, crate::requests::ContextRequest::Shell(
                        ShellRequest::HubSettings { set: Some(change) }) if change.acp.is_some());
                if let Some(slot) = self.view.slot_mut(key) {
                    slot.finish(number, request, &value, error);
                }
                if key == "claude-profiles" {
                    self.default_account_read();
                }
                // The model menu lists the hub's ACP agents.
                if agents_saved {
                    self.view.shell.acp_saves += 1;
                    self.fetch_installed();
                }
                // A read about a launch confirmed meanwhile waited for this.
                if self
                    .after_write
                    .get(key)
                    .is_some_and(|(_, write)| *write == number)
                    && let Some((read, _)) = self.after_write.remove(key)
                {
                    self.request(read);
                }
                if key == "moves" {
                    let failed = self.view.topology.moves_failure().is_some();
                    let tries = self.moves_failed.map_or(0, |(_, tries)| tries);
                    self.moves_failed = failed.then(|| (Instant::now(), tries + 1));
                    if self.moves_again {
                        self.read_moves();
                    }
                }
                if let Some(follow_up) = follow_up {
                    self.follow_up(follow_up).await;
                }
            }
            Completion::Models(epoch, number, result) => {
                if !self.models_loaded(epoch, number, result) {
                    return;
                }
            }
            Completion::ModelSeed(epoch, result) => {
                if !self.model_seed_loaded(epoch, result) {
                    return;
                }
            }
            Completion::Prefetched(epoch, key, result) => {
                if !self.prefetched(epoch, key, result) {
                    return;
                }
            }
            Completion::HandoffBrief(number, request, result) => {
                if !self.handoff_brief_written(number, request, result).await {
                    return;
                }
            }
            Completion::Spawn(number, request, handoff, result) => {
                let spawned = self.spawned(number, request, handoff, result).await;
                // A pre-warm waits for no launch to be on its way.
                self.drive_prewarm();
                if !spawned {
                    return;
                }
            }
            Completion::Prewarm(number, session, cancel, result) => {
                self.prewarmed(number, session, cancel, result);
                return;
            }
            Completion::Child(epoch, selection, result)
                if epoch == self.epoch && selection == self.selection =>
            {
                if !self.child_read(result) {
                    return;
                }
            }
            Completion::Usage(epoch, result) if epoch == self.epoch => {
                if !self.usage_read(result) {
                    return;
                }
            }
            Completion::Installed(epoch, result) if epoch == self.epoch => {
                if !self.installed_read(result) {
                    return;
                }
            }
            Completion::Fleet(epoch, result) if epoch == self.epoch => {
                if !self.fleet_read(result).await {
                    return;
                }
            }
            Completion::Children(epoch, id, Ok(row)) if epoch == self.epoch => {
                // One that was resumed meanwhile tells of its agents itself.
                let past = self.sessions.get_mut(&id).filter(|s| s.stopped());
                let Some(session) = past else {
                    return;
                };
                for key in ["subagents", "workflowAgents"] {
                    if let Some(children) = row.get(key) {
                        session.merge(&json!({ key: children }));
                    }
                }
                self.fleet_dirty = true;
            }
            Completion::Peers(epoch, news, result) if epoch == self.epoch => {
                if !self.peers_read(result) {
                    return;
                }
                if news != self.peers_news {
                    // A link changed while the list was on its way, and the
                    // answer may be from before that: ask again.
                    self.fetch_peers();
                }
            }
            Completion::PeerFleet(epoch, host, result) => {
                if epoch != self.epoch {
                    return;
                }
                if !self.peer_fleet_read(host, result) {
                    return;
                }
            }
            Completion::Older(epoch, selection, before, result)
                if epoch == self.epoch && selection == self.selection =>
            {
                let read = self.older_page_read(before, result);
                self.read_back();
                if !read {
                    return;
                }
            }
            Completion::Conversation(epoch, selection, result)
                if epoch == self.epoch && selection == self.selection =>
            {
                let read = self.conversation_read(result);
                self.read_back();
                if !read {
                    return;
                }
            }
            Completion::Terminal(epoch, agent, generation, step) => {
                // One of these settles per key typed, per resize and per
                // keepalive. They change the view only through
                // `set_terminal`, which marks it; republishing for each
                // would rebuild the whole window on every keystroke.
                let routine = matches!(
                    step,
                    ShellStep::Input(Ok(_)) | ShellStep::Resized | ShellStep::Keepalive(_)
                );
                if epoch == self.epoch {
                    self.terminal_done(agent, generation, step).await;
                }
                if routine {
                    return;
                }
            }
            Completion::Browser(epoch, step) => {
                // It marks the view itself, when it changed.
                if epoch == self.epoch {
                    self.browser_done(step);
                }
                return;
            }
            Completion::ResumeRead(epoch, number, reply) if epoch == self.epoch => {
                if !self.resume_read(number, reply) {
                    return;
                }
            }
            Completion::Action(number, session, action, result) => {
                if !self.action_settled(number, session, action, result) {
                    return;
                }
            }
            _ => return, // result belongs to an older connection or selection
        }
        self.dirty = true;
    }
}

/// Agent shells: one hub-owned shell per agent, attached while shown.
impl ControllerLoop {
    /// Selected conversation, UI commands, and every shell being streamed.
    pub(crate) async fn subscribe(&mut self) {
        let mut topics = BTreeSet::from([
            events::SESSIONS_SNAPSHOT.into(),
            events::SESSION_ARCHIVE_CHANGED.into(),
            events::SESSION_OPEN_CHANGED.into(),
            events::SESSION_SEEN_CHANGED.into(),
            events::SESSION_READ_CHANGED.into(),
            events::SESSION_TRIAGE_CHANGED.into(),
            events::SIDEBAR_SETTINGS_CHANGED.into(),
            events::LOOKOUT_CHANGED.into(),
            events::LAUNCH_PROGRESS.into(),
            events::CONFIG_CHANGED.into(),
            events::TICKETS_PROPOSALS_CHANGED.into(),
            events::JOBS_CHANGED.into(),
            events::SESSIONS_MOVES_CHANGED.into(),
            events::HUB_PEER_CONNECTED.into(),
            events::HUB_PEER_DISCONNECTED.into(),
        ]);
        // One answer per app: the window's connection takes the hub's
        // requests, and shows the jobs.
        if self.beside.is_some() {
            topics.remove(events::JOBS_CHANGED);
        } else {
            if self.view.may_call(methods::HOSTS_RESOURCES) {
                topics.insert(events::HOSTS_RESOURCES.into());
            }
            topics.extend(
                crate::shell::ui_requests::TOPICS
                    .iter()
                    .map(|s| s.to_string()),
            );
        }
        if self.groups_watch {
            topics.insert(events::PROJECT_GROUPS_CHANGED.into());
        }
        if self.hosts_watch {
            topics.insert("hosts.*".into());
            topics.insert("queue.*".into());
            topics.insert("projectLinks.*".into());
        }
        // A linked machine's conversation is polled: its key is no topic here.
        // Nor is a launch shown ahead of its receipt: no session yet.
        if let Some(id) = &self.view.sessions.selected
            && crate::topology::federation::host_of(id.as_str()).is_none()
            && !self.launching(id)
        {
            topics.insert(format!("{}{id}", events::SESSIONS_CONVERSATION_PREFIX));
        }
        let mut streaming = false;
        for shell in self.shells.values().filter(|s| s.wanted) {
            if let Some(id) = &shell.id {
                topics.insert(format!("{}{id}", events::PTY_BYTES_PREFIX));
                streaming = true;
            }
        }
        topics.extend(self.browser_topics());
        if streaming {
            topics.insert(events::PTY_EXIT.into());
            topics.insert(events::PTY_DESYNC.into());
        }
        let _ = self.backend.topics(topics).await;
    }
}

#[cfg(test)]
mod linked_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod unopened_tests;
