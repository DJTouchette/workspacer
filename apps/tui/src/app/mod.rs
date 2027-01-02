//! Application state and input handling.
//!
//! The app owns no socket directly — it holds a [`Claudemon`] client and an
//! `AppMsg` sender, and every action that needs the network spawns a task that
//! calls claudemon and posts the outcome back as an [`AppMsg`]. The main loop
//! (in `event_loop.rs`) drives `draw` + `handle_key` + `apply_msg`. This keeps
//! rendering synchronous and the network fully async, fire-and-refresh.

mod input;
pub mod tasks;

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedSender;
use workspacer_kernel::{events, methods, CodexAccess};

use crate::alerts::{alert, plain, Alerts, Presence, Ring};
use crate::claudemon::{Claudemon, PtyChunk};
use crate::composer::Composer;
use crate::config::Config;
use crate::keys::{Chord, Keymap};
use crate::library::LibraryItem;
use crate::profiles::Profile;
use crate::terminal::Term;
use crate::theme::Theme;
use crate::types::{Agent, HostName, ProjectPath, Provider, SessionId, StatusLine, Turn};
use base64::Engine as _;

use tasks::{fetch_projects, fetch_transcript};

mod state;
pub use search::{subagent, Landing, SearchState};
pub use state::*;
use state::{fuzzy_match, ALERT_TTL, TOAST_TTL};

/// Items a transcript read asks for until the user scrolls up for more. A
/// chat opens on its tail, so this bounds what is fetched, folded and wrapped
/// however long the conversation is.
pub(crate) const CONVERSATION_PAGE: usize = 400;

/// The most items a scroll-up read asks for: paging doubles the limit up to
/// here and no further.
pub(crate) const CONVERSATION_LIMIT_MAX: usize = CONVERSATION_PAGE * 64;

/// How long a launch that was not answered in time is still said to be
/// starting: after this its row reads "not confirmed" (it is still adopted
/// should the agent turn up later under its proposed id).
pub(crate) const LAUNCH_SETTLE: Duration = Duration::from_secs(120);

/// A second press of the same key is needed for what this names: the first
/// only says what would be lost (see [`App::armed`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Armed {
    Quit,
    /// Dismiss this failed launch, dropping the text it holds.
    Dismiss(String),
}

/// How many other chats' wrapped transcripts are kept beside the open one.
pub(crate) const TRANSCRIPT_RENDERS_KEPT: usize = 4;

mod agents;
mod cleanup;
mod nodes;
mod providers;
mod roster;
mod runs;
pub mod search;
mod session;
mod terminal;

pub struct App {
    pub(super) claudemon: Claudemon,
    /// Optional hub-bus client. When set, agent-driving calls route through it
    /// (the TUI as a thin bus client); otherwise everything uses claudemon.
    pub(super) bus: Option<crate::bus::BusClient>,
    pub(super) tx: UnboundedSender<AppMsg>,
    /// Sender the PTY stream task pushes chunks into; the main loop drains it
    /// and calls [`App::feed_pty`].
    pub(super) pty_tx: UnboundedSender<PtyChunk>,

    pub profiles: Vec<Profile>,
    pub library: Vec<LibraryItem>,
    /// Resolved color theme; every renderer references it instead of literals.
    /// Transport for Claude sessions we spawn. Never consulted for a session
    /// that already exists — `transport_for` reads that off the wire.
    pub transport: crate::config::Transport,
    /// How the user hears that a session needs them, failed or finished.
    pub alerts: Alerts,
    pub presence: Presence,
    /// The last alert, in the header wherever a toast is not over it, and the
    /// session it waits for the user to answer.
    pub(super) alerted: Option<(String, Instant, Option<SessionId>)>,
    /// What the terminal is still to be asked for. The event loop takes it.
    pub rings: Vec<Ring>,
    pub theme: Theme,
    /// Resolved keybindings; `input.rs` dispatches every key through this.
    pub keymap: Keymap,
    /// Whether the keybinding/help overlay is open.
    pub help: bool,
    pub spawn_form: Option<SpawnForm>,
    pub palette: Option<Palette>,
    /// The model / handoff-provider picker modal, when open.
    pub picker: Option<Picker>,
    /// Fallback provider map for managed sessions this TUI spawned (session_id →
    /// `"codex"`/`"copilot"`/`"opencode"`/`"pi"`). claudemon's `/sessions` list now carries
    /// an authoritative `provider` field ([`Agent::provider`]) that
    /// [`App::provider_for`] prefers; this map only bridges the gap before the
    /// first post-spawn refresh lands (and daemons too old to emit the field).
    pub managed_providers: HashMap<SessionId, Provider>,
    /// Last known permission mode per session, updated from each successful
    /// switch — the cycle advances from here.
    pub perm_modes: HashMap<SessionId, String>,
    /// A pane docked beside the agent tiles: the agent's own changed files.
    /// `None` when the content column is all agent.
    ///
    /// Deliberately its own slot rather than another entry in `tiles`: every tile
    /// is an agent, and the split/focus/close logic is written around that
    /// (`focus_agent` on every move, "no other agent to split"). Threading a kind
    /// through all of it to express "one docked pane" would put those invariants
    /// at risk for no user-visible gain — nobody wants three docks side by side.
    pub side: Option<SidePane>,
    /// What the engine said of changed files, by chat.
    pub changed_files: HashMap<SessionId, FilesAsked>,
    /// The runs overlay: which session's subagents + workflows are on screen.
    /// `None` when closed.
    pub runs_open: Option<String>,
    /// Last-read runs per session. Read off disk on a refresh tick while the
    /// overlay is open (see [`crate::runs`]) — nothing is read for a session
    /// nobody is looking at.
    pub runs: std::collections::HashMap<SessionId, Vec<crate::runs::WorkflowRun>>,
    /// The note going with a refusal, while it is typed.
    pub deny_note: Option<DenyForm>,
    /// The rename overlay, when open.
    pub rename: Option<RenameForm>,
    /// Custom per-cwd display names (persisted); empty when none set.
    pub names: HashMap<ProjectPath, String>,
    /// `config.projects` — the human's overrides for each project's mark, read
    /// off the hub bus. Empty is the normal, fully-supported state (no bus, or
    /// nobody has configured a project): [`crate::projects::resolve_project`]
    /// derives initials and a colour from the path either way.
    pub projects: crate::projects::Projects,
    /// The notes scratchpad overlay, when open.
    pub notes_view: Option<NotesState>,
    /// The hub's remote-node registry — machines that can be off ON PURPOSE.
    /// `None` means this hub has NO registry (the normal state of every
    /// ordinary install), which renders as no surface at all rather than an
    /// empty one. See [`crate::nodes`].
    pub nodes: Option<crate::nodes::NodeRegistry>,
    /// The remote-nodes overlay, when open.
    pub nodes_view: Option<NodesState>,
    /// The sidebar-cleanup chooser (`<leader> C`), when open.
    pub cleanup_chooser: bool,
    /// What the last cleanup hid, and when — for its short-lived Undo.
    pub cleanup_undo: Option<(Vec<String>, Instant)>,
    /// The problem with saving chats that was read (`<leader> k`).
    chats_read: String,
    /// Provider ids whose CLI the HOST has installed, from
    /// `launch.providers`. `None` = no answer yet (or a hub/transport that
    /// can't answer), which means every harness is offered — see
    /// [`crate::providers`]. Re-probed each time a provider picker opens, so a
    /// CLI installed mid-session shows up without a restart.
    pub installed_providers: Option<Vec<Provider>>,
    /// The tier this bus connection authenticated as, off the hub's `hello`
    /// frame (`"operator"` for a host/operator token, the scoped tier
    /// otherwise, absent for a plugin token or before the greeting lands).
    /// Gates the wake — see [`App::can_wake_nodes`].
    pub bus_scope: Option<String>,
    /// Per-cwd scratchpad text (persisted).
    pub notes: HashMap<ProjectPath, String>,

    pub connected: bool,
    pub should_quit: bool,

    /// Chat rendering mode.
    pub chat_mode: ChatMode,
    /// Live terminal emulators, kept warm per session so re-opening an agent is
    /// instant and correct (no re-attach / blank screen). Created lazily the
    /// first time you open an agent; fed continuously in the background by their
    /// PTY stream tasks; pruned when the session disappears.
    pub terms: HashMap<SessionId, Term>,
    pub(super) term_tasks: HashMap<SessionId, tokio::task::AbortHandle>,
    /// Sessions known to have no PTY (external/observed-only); they render the
    /// transcript instead of a terminal.
    pub no_terminal: HashSet<SessionId>,
    /// Tabs per open agent, keyed by the agent's (Claude) session id.
    pub workspaces: HashMap<SessionId, Workspace>,
    pub term_attached: bool,
    /// Pending `(cols, rows)` per session id, pushed to claudemon after the next
    /// draw whenever a (focused or watch) pane resized that session's emulator.
    pub term_resizes: HashMap<SessionId, (u16, u16)>,

    /// Agents tiled in the content area (their session ids). 0/1 entries render
    /// as a single pane (today's behavior); 2+ tile the content. `tile_focus`
    /// is the interactive pane — it stays in sync with `View::Agent { id }`; the
    /// others render their live terminal read-only. See [`SplitDir`].
    pub tiles: Vec<String>,
    pub tile_focus: usize,
    pub split_dir: SplitDir,

    /// Harpoon-style pinned agents (session ids), in slot order. `<leader>1..9`
    /// teleports to a slot; the sidebar shows each pin's number. Derived each
    /// poll from `pinned` (session ids) filtered to the live sessions.
    pub harpoon: Vec<String>,
    /// The persisted pins, as an ordered list of cwds (stable across restarts;
    /// see [`crate::pins`]). The source of truth `harpoon` is rebuilt from.
    /// Harpoon pins: SESSION ids, shared with the desktop (crate::pins).
    /// May transiently hold legacy cwd values until normalize_pins upgrades
    /// them against a known agent list.
    pub pinned: Vec<String>,
    /// Set when the shared pin key was ABSENT (adopt_shared_pins(None)):
    /// legacy pins get pushed up once agents are known (rebuild_harpoon).
    pub(crate) pins_push_pending: bool,
    /// The agent focused just before the current one — vim's alternate buffer
    /// (`Ctrl-^`).
    pub prev_focus: Option<String>,
    /// Visited-agent history for the jumplist (`Ctrl-o` / `<leader>i`);
    /// `jump_idx` is the current position within it.
    pub jumplist: Vec<String>,
    pub jump_idx: usize,

    /// Session ids seen in a non-stopped mode this run. Used to hide hydrated
    /// "orphan" sessions (stopped history claudemon replays on restart) while
    /// keeping sessions that stopped while we watched them.
    pub seen_live: HashSet<SessionId>,
    /// The local hub's shared open set (`sessionOpen`). A stopped local
    /// session in it is Paused and stays listed. `None` off-bus or until read.
    pub open_sessions: Option<crate::open_sessions::OpenSessions>,
    /// When true, the sidebar shows every session including stopped history.
    pub show_all_sessions: bool,
    /// How many stopped orphans the last [`set_agents`] hid (for the title).
    pub hidden_count: usize,

    /// Full live session set (orphan-filtered), LOCAL + REMOTE merged — the
    /// source of truth for lifecycle and by-id lookups. `agents` is the
    /// `/`-filtered projection of this that the sidebar and selection use.
    pub all_agents: Vec<Agent>,
    /// The last roster claudemon returned, verbatim. Kept apart from
    /// `all_agents` so the fleet can be re-folded when only the remote side
    /// changed (a peer event must not have to wait for the next local poll).
    pub(super) local_agents: Vec<Agent>,
    /// The one reader of that roster, shared by every [`App::roster`] handle.
    pub(super) roster_reads: std::sync::Arc<roster::Shared>,
    /// Remote sessions from peer hubs (federation), merged into `all_agents`
    /// by [`App::fold_fleet`]. Empty forever when the hub has no peers.
    pub remote: crate::federation::RemoteFleet,
    /// Active sidebar filter query (`/`); `None` means no filter. `filter_editing`
    /// is true while the query is being typed.
    pub filter: Option<String>,
    pub filter_editing: bool,
    /// The `:` ex-command line buffer; `Some` while it's open and capturing.
    pub cmdline: Option<String>,
    /// The cross-agent content-search modal; `Some` while it's open.
    pub search: Option<SearchState>,
    /// The match opened last, until its message is on the screen.
    pub landing: Option<Landing>,
    /// The one before that, and where the view stood at its message: for as
    /// long as it stands there.
    pub landed: Option<(Landing, usize)>,
    /// A pending vim count prefix (e.g. `3` before `j`), applied to the next
    /// motion and then cleared. `None` when no count is being typed.
    pub count: Option<usize>,

    /// Agents, in a stable order: existing rows stay put across polls and new
    /// sessions are appended at the end (matches the Electron app).
    pub agents: Vec<Agent>,
    /// Claude's authoritative statusLine per session (context%/cost/model/rate
    /// limits), streamed live; preferred over transcript usage when present.
    pub status_lines: HashMap<SessionId, StatusLine>,
    pub selected: usize,

    pub view: View,
    /// Per-session incremental conversation folds, keyed by session id. Holding
    /// the fold (rather than a flat turns vec) is what lets the delta feed apply
    /// one item without re-deriving the whole transcript: joining a tool result
    /// to its call, deduping replays, and gluing token fragments all need the
    /// state that came before. Populated when a chat is opened; sessions we've
    /// never looked at cost nothing.
    pub folds: std::collections::HashMap<SessionId, crate::types::ConvFold>,
    /// Memoized transcript render: the fully folded + wrapped lines for the
    /// current `turns`/`pending_echo` at a given width. The main loop draws up
    /// to 30 times a second and on every keystroke, so without this every draw
    /// would re-parse the whole conversation's markdown.
    /// Sessions with a full-conversation resync in flight, and when it started.
    ///
    /// A delta that can't be sequenced triggers a resync; without a guard every
    /// further delta arriving during that round trip triggered another, each
    /// response re-folding the whole conversation, and an older response
    /// landing after a newer one would adopt a stale snapshot. The timestamp
    /// self-heals: a failed fetch sends nothing back, so the guard must not
    /// latch forever.
    pub resyncing: std::collections::HashMap<SessionId, Instant>,
    /// Cleared by [`App::invalidate_transcript_cache`] whenever the inputs
    /// change; the renderer refills it when the width differs.
    pub transcript_cache: Option<TranscriptCache>,
    /// Renders of chats shown before the current one, most recent first, so
    /// coming back to one whose fold has not changed re-wraps nothing. Each is
    /// only used again for the same session, width and commit count.
    pub transcript_parked: Vec<TranscriptCache>,
    /// Rows for launches this client asked for and is already showing, until
    /// the daemon lists the session itself (see [`App::show_starting`]).
    pub starting: Vec<Agent>,
    /// Stopped sessions in no list, opened from a search.
    pub past: Vec<Agent>,
    /// Ids in `starting` whose launch has not been answered yet. Nothing is
    /// attached to, read from or sent to a session the daemon may not know:
    /// the terminal and transcript wait for the confirmation, actions on it
    /// are refused with a notice (see [`App::blocked_by_launch`]), and a
    /// message typed meanwhile is held in `launch_held`.
    pub launching: HashSet<String>,
    /// A message typed into a chat whose launch is still being answered, by
    /// the proposed id. Sent to the id the launch is confirmed under, or put
    /// back in the composer if the launch is refused.
    pub launch_held: HashMap<String, String>,
    /// How long a launch may go unanswered before its row reads "may still
    /// start" ([`crate::bus::LAUNCH_DEADLINE`]; shorter in tests).
    pub launch_deadline: Duration,
    /// What was typed into each chat's composer and left there, by agent
    /// id: the composer is per chat, so leaving a chat keeps its text for
    /// when it is shown again rather than carrying it into the next one or
    /// dropping it (see [`App::switch_composer`]). A first message a launch
    /// could not confirm delivering lands here too, when its chat is not
    /// the one shown.
    pub drafts: HashMap<String, String>,
    /// The chat `input` is the composer of; `None` in the list.
    pub composer_for: Option<String>,
    /// Every launch shown before the daemon answered it, by proposed id,
    /// from the moment it is asked for until it is confirmed, adopted
    /// late, or dismissed. A failed one keeps its row, marked, and its text
    /// in its chat's composer; nothing opens over what the user is doing.
    pub launches: HashMap<String, Launch>,
    /// Agents this client stopped again at once (see [`App::disown`]).
    pub(super) disowned: HashSet<SessionId>,
    /// A first message that went with a launch whose answer never came, by
    /// the session the launch turned out to be: it may not have arrived.
    /// Shown in that chat; `p` puts it in the composer.
    pub unconfirmed_first: HashMap<String, String>,
    /// What a second press of the same key would do (see [`Armed`]). Set by
    /// the first press, cleared by any key.
    pub armed: Option<Armed>,
    /// [`App::armed`] as it was before the key being handled.
    pub armed_before: Option<Armed>,
    /// Per-session item limit for transcript reads, once the user has asked
    /// for more than the first page (see [`App::load_older`]).
    pub conv_limits: std::collections::HashMap<SessionId, usize>,
    /// The session whose older history is being read, with the limit that
    /// read asked for. Only a snapshot read with that limit (or more) ends it.
    pub older_loading: Option<(String, usize)>,
    /// The limit of the read each session's fold was last built from
    /// (`usize::MAX` for a whole read). A snapshot read with less is one asked
    /// before a wider read landed, and is not adopted over it.
    pub read_limits: HashMap<SessionId, usize>,
    /// Per session, the limit of the scroll-up read out for it (the only
    /// reads that ask for more than its `conv_limits`). Cleared when its
    /// limits are reset, so a wide read asked before a close or a log
    /// rebuild that lands after it is known for stale and dropped.
    pub wide_reads: HashMap<SessionId, usize>,
    /// Lines the transcript had at the last draw (committed plus live tail).
    pub chat_total: usize,
    /// Set when a wider snapshot landed for the open chat: the distance from
    /// the bottom the view should keep. The renderer applies and clears it.
    pub chat_restore: Option<usize>,
    /// Top-line offset of the transcript viewport. Authoritative after each
    /// render, which clamps it to the content height. `usize` on purpose: a
    /// very long transcript can wrap to more than `u16::MAX` lines.
    pub chat_scroll: usize,
    /// When true, the transcript sticks to the bottom as new content streams
    /// in; the renderer keeps `chat_scroll` pinned to the max. Any manual
    /// scroll clears it.
    pub chat_follow: bool,
    /// True when the composer is capturing keystrokes (vim insert mode).
    pub insert_mode: bool,
    pub input: Composer,
    /// Optimistic local echo of the last sent chat message: rendered as a
    /// pending user turn until a refold's trailing user message matches it
    /// (or the send fails, which restores the composer).
    pub pending_echo: Option<String>,
    /// Progress through the open agent's multi-question / multi-select set;
    /// `None` until the user starts answering (renderers fall back to Q1).
    pub question_flow: Option<QuestionFlow>,

    /// Chords typed so far toward a multi-key binding (e.g. after the leader).
    /// Empty when no sequence is in flight; drives the which-key popup.
    pub pending_keys: Vec<Chord>,

    pub(super) toast: Option<(String, Instant)>,
}

impl App {
    pub fn new(
        claudemon: Claudemon,
        profiles: Vec<Profile>,
        library: Vec<LibraryItem>,
        config: Config,
        tx: UnboundedSender<AppMsg>,
        pty_tx: UnboundedSender<PtyChunk>,
    ) -> Self {
        Self {
            claudemon,
            bus: None,
            tx,
            pty_tx,
            profiles,
            library,
            theme: config.theme,
            keymap: config.keymap,
            transport: config.transport,
            alerts: config.alerts,
            presence: Presence::default(),
            alerted: None,
            rings: Vec::new(),
            help: false,
            spawn_form: None,
            palette: None,
            picker: None,
            managed_providers: HashMap::new(),
            perm_modes: HashMap::new(),
            deny_note: None,
            rename: None,
            names: crate::names::load(),
            projects: crate::projects::Projects::new(),
            notes_view: None,
            notes: crate::notes::load(),
            nodes: None,
            nodes_view: None,
            cleanup_chooser: false,
            cleanup_undo: None,
            chats_read: String::new(),
            installed_providers: None,
            bus_scope: None,
            connected: false,
            should_quit: false,
            chat_mode: ChatMode::Terminal,
            terms: HashMap::new(),
            term_tasks: HashMap::new(),
            no_terminal: HashSet::new(),
            workspaces: HashMap::new(),
            term_attached: false,
            term_resizes: HashMap::new(),
            tiles: Vec::new(),
            tile_focus: 0,
            split_dir: SplitDir::Columns,
            harpoon: Vec::new(),
            pinned: crate::pins::load(),
            pins_push_pending: false,
            prev_focus: None,
            jumplist: Vec::new(),
            jump_idx: 0,
            seen_live: HashSet::new(),
            open_sessions: None,
            show_all_sessions: false,
            hidden_count: 0,
            all_agents: Vec::new(),
            local_agents: Vec::new(),
            roster_reads: std::sync::Arc::default(),
            remote: crate::federation::RemoteFleet::default(),
            filter: None,
            filter_editing: false,
            cmdline: None,
            search: None,
            count: None,
            agents: Vec::new(),
            status_lines: HashMap::new(),
            selected: 0,
            view: View::List,
            folds: std::collections::HashMap::new(),
            side: None,
            changed_files: HashMap::new(),
            runs_open: None,
            runs: std::collections::HashMap::new(),
            resyncing: std::collections::HashMap::new(),
            transcript_cache: None,
            transcript_parked: Vec::new(),
            starting: Vec::new(),
            landing: None,
            landed: None,
            past: Vec::new(),
            launching: HashSet::new(),
            launch_held: HashMap::new(),
            launch_deadline: crate::bus::LAUNCH_DEADLINE,
            drafts: HashMap::new(),
            composer_for: None,
            launches: HashMap::new(),
            disowned: HashSet::new(),
            unconfirmed_first: HashMap::new(),
            armed: None,
            armed_before: None,
            conv_limits: std::collections::HashMap::new(),
            older_loading: None,
            read_limits: HashMap::new(),
            wide_reads: HashMap::new(),
            chat_total: 0,
            chat_restore: None,
            chat_scroll: 0,
            chat_follow: false,
            insert_mode: false,
            input: Composer::default(),
            pending_echo: None,
            question_flow: None,
            pending_keys: Vec::new(),
            toast: None,
        }
    }

    /// Attach (or clear) the hub-bus client after construction.
    pub fn set_bus(&mut self, bus: Option<crate::bus::BusClient>) {
        self.claudemon.set_hub(bus.clone());
        self.bus = bus;
    }

    /// A cheap driver bound to the current claudemon + optional bus, for
    /// agent-driving calls (message/approve/answer/signal). Local-path only —
    /// for anything keyed to a session id, prefer [`App::driver_for`], which
    /// routes remote sessions over their federation link.
    pub(super) fn driver(&self) -> crate::bus::Driver {
        crate::bus::Driver {
            claudemon: self.claudemon.clone(),
            bus: self.bus.clone(),
            transport: self.transport,
            hub: None,
            worktree: false,
        }
    }

    /// A driver for the session `sid` lives on: hub-qualified for a remote
    /// session (calls go `hub:<peer>/<method>` over the federation link),
    /// identical to [`App::driver`] for a local one.
    pub(super) fn driver_for(&self, sid: &str) -> crate::bus::Driver {
        let mut drv = self.driver();
        drv.hub = self.hub_of(sid);
        drv
    }

    /// The title of the open tab if it is a shell, which no agent list has.
    pub fn open_shell_tab(&self) -> Option<&str> {
        let tab = self.workspace()?.active_tab()?;
        (tab.kind == TabKind::Shell).then_some(tab.title.as_str())
    }

    /// The peer hub a session lives on, or `None` for local sessions.
    pub(super) fn hub_of(&self, sid: &str) -> Option<HostName> {
        self.all_agents
            .iter()
            .find(|a| a.session_id == sid)
            .and_then(|a| a.hub.clone())
    }

    /// True when `sid` is a remote (peer-hub) session.
    pub fn is_remote_session(&self, sid: &str) -> bool {
        self.hub_of(sid).is_some()
    }

    /// Gate an action on a launch still being answered: the daemon may not
    /// know the id yet, or may confirm it under another. Toasts and returns
    /// true so the caller sends nothing.
    pub(super) fn blocked_by_launch(&mut self, sid: &str) -> bool {
        if !self.is_launch_row(sid) {
            return false;
        }
        let msg = match self.failed_launch(sid).map(|(_, failure)| failure) {
            None => "still starting — try again once the agent is up".to_string(),
            Some(failure) => format!("{} — S relaunches it, X dismisses it", failure.label()),
        };
        self.set_toast(msg);
        true
    }

    /// Retire the optimistic echo of a message to `session_id` whose send
    /// failed: it is only ever drawn in that session's chat.
    fn drop_echo_for(&mut self, session_id: &str) {
        if self.pending_echo.is_some() && self.chat_session_id().as_deref() == Some(session_id) {
            self.pending_echo = None;
            self.invalidate_transcript_cache();
        }
    }

    /// Carry an armed quit across a key that is part of asking again
    /// (the keys of a repeated `:q`).
    pub(super) fn keep_quit_armed(&mut self) {
        if self.armed_before == Some(Armed::Quit) {
            self.armed = Some(Armed::Quit);
        }
    }

    /// Quit, unless that would lose what the user meant to send: failed
    /// launches still listed, unsent drafts, a message held for a launch, or
    /// what is in the composer. Then the first request says what would be
    /// lost, and only a second one in a row quits. (Nothing of it is kept
    /// across a restart, so it is asked rather than persisted.)
    pub(super) fn request_quit(&mut self) {
        let failed = self
            .launches
            .values()
            .filter(|launch| launch.failure.is_some())
            .count();
        let mut drafts = self
            .drafts
            .values()
            .filter(|draft| !draft.trim().is_empty())
            .count()
            + self.launch_held.len();
        if self.composer_for.is_some() && !self.input.trim().is_empty() {
            drafts += 1;
        }
        drafts += self.unconfirmed_first.len();
        if (failed == 0 && drafts == 0) || self.armed_before == Some(Armed::Quit) {
            self.should_quit = true;
            return;
        }
        let mut lost = Vec::new();
        if failed > 0 {
            lost.push(format!(
                "{failed} failed launch{}",
                if failed == 1 { "" } else { "es" }
            ));
        }
        if drafts > 0 {
            lost.push(format!(
                "{drafts} unsent draft{}",
                if drafts == 1 { "" } else { "s" }
            ));
        }
        self.armed = Some(Armed::Quit);
        self.set_toast(format!(
            "{} would be lost — quit again to quit anyway",
            lost.join(" and ")
        ));
    }

    /// True for a row this client shows for a launch: in flight, or failed.
    /// The daemon may not know its id: nothing is read from or sent to it.
    pub fn is_launch_row(&self, sid: &str) -> bool {
        self.launching.contains(sid) || self.launches.contains_key(sid)
    }

    /// The failed launch shown under `sid`, if that row is one.
    pub fn failed_launch(&self, sid: &str) -> Option<(&Launch, &LaunchFailure)> {
        self.launches
            .get(sid)
            .and_then(|launch| launch.failure.as_ref().map(|failure| (launch, failure)))
    }

    /// [`App::blocked_by_launch`] or [`App::blocked_by_offline_hub`].
    pub(super) fn blocked(&mut self, sid: &str) -> bool {
        self.blocked_by_launch(sid) || self.blocked_by_offline_hub(sid)
    }

    /// Gate an action on a session: returns true (and toasts why) when the
    /// session is a linked machine's Lookout (read-only here), or a tombstone
    /// whose hub is offline, so callers bail before dispatching a call that
    /// can only be refused or time out.
    pub(super) fn blocked_by_offline_hub(&mut self, sid: &str) -> bool {
        // A linked machine's Lookout is only read here: its hub refuses
        // every control from another hub.
        if let Some(notice) = self
            .all_agents
            .iter()
            .find(|a| a.session_id == sid)
            .and_then(crate::types::Agent::read_only_notice)
        {
            self.set_toast(notice);
            return true;
        }
        let offline = self
            .all_agents
            .iter()
            .find(|a| a.session_id == sid)
            .is_some_and(|a| a.hub_offline);
        if offline {
            self.set_toast("hub offline — actions disabled until it reconnects");
        }
        offline
    }

    // ── live toast ──────────────────────────────────────────────────────────

    pub fn toast(&self) -> Option<&str> {
        let toast = self.toast.as_ref().map(|(text, at)| (text, at, TOAST_TTL));
        let alert = self
            .alerted
            .as_ref()
            .map(|(text, at, _)| (text, at, ALERT_TTL));
        [toast, alert]
            .into_iter()
            .flatten()
            .find(|(_, at, ttl)| at.elapsed() < *ttl)
            .map(|(text, _, _)| text.as_str())
    }

    pub(super) fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now()));
    }

    /// Claim the resync slot for a session. Returns false when one is already
    /// in flight (and hasn't gone stale), so the caller skips the fetch.
    pub(super) fn begin_resync(&mut self, session_id: &str) -> bool {
        /// Long enough to cover a slow round trip, short enough that a failed
        /// fetch doesn't wedge resync for the session.
        const RESYNC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
        let now = Instant::now();
        if let Some(started) = self.resyncing.get(session_id) {
            if now.duration_since(*started) < RESYNC_TIMEOUT {
                return false;
            }
        }
        self.resyncing.insert(SessionId::from(session_id), now);
        true
    }

    pub fn apply_msg(&mut self, msg: AppMsg) {
        match msg {
            AppMsg::Agents(list) => self.set_agents(list),
            AppMsg::Transcript {
                session_id,
                snapshot,
                limit,
            } => {
                // A read asked before a wider one landed would put back the
                // narrower window: what the fold holds is newer and wider.
                // The read is over either way: its slot is free, so the next
                // delta gap reads again rather than waiting out the timeout.
                self.resyncing.remove(&session_id);
                if snapshot["deleted"] == true && self.forget_past(session_id.as_str()) {
                    return;
                }
                // Wider than this session reads now, and no scroll-up read
                // asked for it since its limits were last reset: asked
                // before a close or a log rebuild. Adopting it would raise
                // the limits the reset just put back.
                let wide = limit > self.conv_limit(session_id.as_str());
                if wide
                    && self
                        .wide_reads
                        .get(session_id.as_str())
                        .is_none_or(|asked| limit != *asked)
                {
                    return;
                }
                if wide {
                    self.wide_reads.remove(session_id.as_str());
                }
                if self
                    .read_limits
                    .get(session_id.as_str())
                    .is_some_and(|held| limit < *held)
                {
                    return;
                }
                // The read a scroll-up asked for, and not some narrower read
                // that was already out when it was asked.
                let widened = self
                    .older_loading
                    .take_if(|(sid, asked)| sid.as_str() == session_id.as_str() && limit >= *asked)
                    .is_some();
                // Every later read of this session asks for at least what the
                // fold now holds, or it would be dropped above. Raised for any
                // wider read adopted, not only the one `older_loading` names:
                // that slot is one for all sessions, and a scroll-up in
                // another chat takes it while this one's read is out.
                if limit > self.conv_limit(session_id.as_str()) {
                    self.conv_limits.insert(session_id.clone(), limit);
                }
                self.read_limits.insert(session_id.clone(), limit);
                // A re-opened chat whose fold the delta feed kept current gets
                // back exactly what it holds: keep the fold, and with it the
                // wrapped render memoized for it.
                let current = self
                    .folds
                    .get(session_id.as_str())
                    .is_some_and(|fold| fold.stands_at(&snapshot));
                if current {
                    if let Some(fold) = self.folds.get_mut(session_id.as_str()) {
                        // They come and go without a new item.
                        fold.set_reactions(&snapshot["reactions"]);
                    }
                    if self.chat_session_id().as_deref() == Some(session_id.as_str()) {
                        self.retire_echo();
                        self.seek_landing(session_id.as_str(), &snapshot);
                    }
                    return;
                }
                self.adopt_snapshot(session_id.as_str(), &snapshot);
                let open = self.chat_session_id().as_deref() == Some(session_id.as_str());
                // The wider read a scroll-up asked for: keep the view on the
                // lines it showed rather than jumping to the new top. The
                // distance from the bottom is taken now, from the transcript as
                // last drawn, so lines appended while the read was out count.
                if widened && open && !self.chat_follow {
                    self.chat_restore = Some(self.chat_total.saturating_sub(self.chat_scroll));
                }
                if open {
                    self.retire_echo();
                    self.invalidate_transcript_cache();
                    self.stay_landed(session_id.as_str());
                    self.seek_landing(session_id.as_str(), &snapshot);
                }
            }
            AppMsg::TranscriptFailed {
                session_id,
                limit,
                error,
            } => {
                self.resyncing.remove(&session_id);
                if self.wide_reads.get(session_id.as_str()) == Some(&limit) {
                    self.wide_reads.remove(session_id.as_str());
                }
                let widened = self
                    .older_loading
                    .take_if(|(sid, asked)| sid.as_str() == session_id.as_str() && *asked == limit)
                    .is_some();
                if widened {
                    self.set_toast(format!("Could not read earlier messages: {error}"));
                }
            }
            AppMsg::ChangedFiles { session_id, answer } => {
                if let Some(asked) = self.changed_files.get_mut(&session_id) {
                    asked.waits = false;
                    // What is known stays when it cannot be asked again.
                    asked.answer = answer.map(|answer| *answer).or(asked.answer.take());
                }
            }
            AppMsg::ConvDelta(delta) => self.apply_conv_delta(*delta),
            AppMsg::Runs { session_id, runs } => {
                self.runs.insert(session_id, runs);
            }
            AppMsg::Toast(t) => self.set_toast(t),
            AppMsg::SendFailed {
                session_id,
                text,
                error,
            } => {
                self.drop_echo_for(session_id.as_str());
                // Back to its own session's composer, ahead of anything typed
                // since, to retry.
                let here = self.hand_back(session_id.as_str(), text);
                self.set_toast(if here {
                    format!("Failed: {error}")
                } else {
                    format!("Failed: {error}; the message is back in that chat's composer")
                });
            }
            AppMsg::TerminalUnavailable(sid) => self.mark_no_terminal(sid),
            AppMsg::ShellSpawned {
                agent_id,
                session_id,
            } => self.add_shell_tab(agent_id, session_id),
            AppMsg::Searched { query, reply, last } => self.searched(&query, *reply, last),
            AppMsg::PastSession(row) => self.past_session(*row),
            AppMsg::PermissionMode { session_id, mode } => {
                let codex = self.provider_for(session_id.as_str()) == Provider::Codex;
                for agent in self.all_agents.iter_mut().chain(&mut self.agents) {
                    if agent.session_id == session_id && !agent.is_remote() {
                        agent.note_mode(&mode);
                    }
                }
                let word = match codex {
                    true => crate::types::access_word(CodexAccess::read(&mode)),
                    false => mode.as_str(),
                };
                self.set_toast(format!("Mode: {word}"));
                self.perm_modes.insert(session_id, mode);
            }
            AppMsg::PickerModels { session_id, models } => {
                if let Some(p) = self.picker.as_mut() {
                    if p.session_id == session_id {
                        // Highlight the provider's default model, if it flagged one.
                        let default_idx = models.iter().position(|m| m.default);
                        p.items = models
                            .into_iter()
                            .map(|m| PickerItem {
                                label: match &m.label {
                                    Some(l) if !l.is_empty() && l != &m.id => {
                                        format!("{}  ({})", l, m.id)
                                    }
                                    _ => m.id.clone(),
                                },
                                id: m.id,
                            })
                            .collect();
                        p.pending = false;
                        p.rematch();
                        if let Some(i) = default_idx {
                            if let Some(pos) = p.matched.iter().position(|&mi| mi == i) {
                                p.selected = pos;
                            }
                        }
                    }
                }
            }
            AppMsg::Spawned {
                proposed,
                session_id,
                first_message,
            } => {
                let held = self.launch_confirmed(&proposed, session_id.clone());
                match (first_message, held) {
                    (Some(first), held) => self.send_in_order(session_id, first, held),
                    (None, Some(held)) => self.send_chat(session_id, held),
                    (None, None) => {}
                }
            }
            AppMsg::SpawnFailed {
                proposed,
                error,
                timed_out,
                stopped,
            } => {
                if stopped {
                    self.disown(&proposed);
                }
                self.launch_refused(&proposed, &error, timed_out);
            }
            AppMsg::Notice(text) => {
                self.alerted = Some((crate::alerts::plain(&text), Instant::now(), None));
            }
            AppMsg::FirstMessageUnsent {
                session_id,
                text,
                error,
            } => {
                self.drop_echo_for(session_id.as_str());
                let here = self.hand_back(session_id.as_str(), text);
                self.set_toast(format!(
                    "First message not confirmed delivered ({error}); it is back in {} composer",
                    if here { "this chat's" } else { "that chat's" }
                ));
            }
            AppMsg::ManagedSpawned {
                session_id,
                provider,
            } => {
                self.managed_providers.insert(session_id, provider);
            }
            AppMsg::Projects(projects) => self.projects = projects,
            AppMsg::PinnedCwds(shared) => self.adopt_shared_pins(shared),
            AppMsg::OpenSessions(set) => self.adopt_open_sessions(set, false),
            AppMsg::CleanupDone(hidden) => self.cleanup_done(hidden),
            AppMsg::RemoteSeed { hub, agents } => {
                self.remote.seed(hub.as_str(), agents);
                self.fold_fleet();
            }
            AppMsg::HubDown { hub } => {
                self.remote.set_offline(hub.as_str());
                self.fold_fleet();
            }
            AppMsg::InstalledProviders(found) => {
                self.installed_providers = Some(found);
                // The answer can land while the spawn modal is open and shrink
                // the list under the cursor; clamp so it never points past the
                // end (which would silently read as claude on submit).
                let last = self.offered_providers().len().saturating_sub(1);
                if let Some(form) = self.spawn_form.as_mut() {
                    form.provider_idx = form.provider_idx.min(last);
                }
            }
            AppMsg::Successors { session_id, rows } => {
                self.set_successors(session_id.as_str(), &rows)
            }
            AppMsg::Nodes(nodes) => self.set_nodes(nodes),
            AppMsg::NodeWake { id, node, error } => {
                self.apply_node_wake(id, node.map(|n| *n), error)
            }
        }
    }

    pub fn on_connected(&mut self) {
        self.connected = true;
        self.refresh();
        // A daemon (re)connect is the one cheap, rare moment to re-read config:
        // the bus publishes no config-changed event, so an edit made while the
        // TUI is up is otherwise only picked up on the next launch.
        self.refresh_projects();
        self.maybe_load_transcript();
    }

    pub fn on_disconnected(&mut self) {
        self.connected = false;
    }

    /// A session changed — re-pull the list and, if we're reading a transcript,
    /// refresh it. (Terminal mode updates live over its own PTY stream.)
    pub fn on_changed(&mut self) {
        // Session-list state only. The conversation used to be refetched here on
        // every daemon nudge — that was the polling model the delta feed
        // replaces, and doing both would mean a full refetch per streamed token.
        self.roster().changed();
    }

    pub(super) fn open_agent_id(&self) -> Option<&str> {
        match &self.view {
            View::Agent { id } => Some(id),
            View::List => None,
        }
    }

    pub fn workspace(&self) -> Option<&Workspace> {
        self.workspaces.get(self.open_agent_id()?)
    }

    pub(super) fn workspace_mut(&mut self) -> Option<&mut Workspace> {
        let id = self.open_agent_id()?.to_string();
        self.workspaces.get_mut(id.as_str())
    }

    pub fn active_tab(&self) -> Option<&Tab> {
        self.workspace()?.active_tab()
    }

    /// The session whose terminal is on screen: a Shell tab always, or a Claude
    /// tab in terminal mode.
    pub fn open_session_id(&self) -> Option<String> {
        let tab = self.active_tab()?;
        match tab.kind {
            TabKind::Shell => Some(tab.session_id.clone()),
            TabKind::Claude => {
                (self.chat_mode == ChatMode::Terminal).then(|| tab.session_id.clone())
            }
        }
    }

    /// Re-pull the agent list: the hub's when there is one, else the engine's
    /// (see [`Claudemon`]). The hub also publishes each row that changes.
    ///
    /// This one reads at once: for what the user did, and a (re)connect. A
    /// change somebody else made goes through [`App::on_changed`], whose reads
    /// are paced (see [`roster`]).
    pub fn refresh(&self) {
        self.roster().refresh();
    }

    /// The reader of the local agent list, for a task to keep.
    pub(super) fn roster(&self) -> roster::Roster {
        roster::Roster {
            claudemon: self.claudemon.clone(),
            tx: self.tx.clone(),
            shared: self.roster_reads.clone(),
        }
    }

    /// Re-read `config.projects` over the hub bus.
    ///
    /// Config lives in `config.yaml`, which the TUI has no reader for; the hub's
    /// `config.get` capability hands back the whole document and is the only
    /// route to it from here. Off-bus (`--direct`, or an unreachable hub) this
    /// does nothing at all and every project mark stays derived from its path,
    /// which is deliberately most of the value — see [`crate::projects`].
    pub fn refresh_projects(&self) {
        let Some(bus) = self.bus.clone() else { return };
        let tx = self.tx.clone();
        tokio::spawn(async move { fetch_projects(&bus, &tx).await });
    }

    pub fn has_bus(&self) -> bool {
        self.bus.is_some()
    }

    /// Route a delivered bus event into the agent view.
    pub fn apply_bus_event(&mut self, ev: crate::bus::BusEvent) {
        // Live terminal bytes: pty.bytes.<sessionId>, base64 in the event data.
        // A linked machine's comes as pty.bytes.hub:<peer>/<id>, which is no
        // terminal shown here.
        if let Some(sid) = ev.topic.strip_prefix(events::PTY_BYTES_PREFIX) {
            if let Some(b64) = ev.data.as_str() {
                if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) {
                    self.feed_pty(crate::claudemon::PtyChunk {
                        session_id: sid.to_string(),
                        bytes,
                    });
                }
            }
            return;
        }
        // Hub-stamped events come from a PEER hub via the federation link; they
        // feed the remote store only, and unstamped ones only the local fleet.
        if let (None, Some(sid)) = (
            &ev.hub,
            ev.topic.strip_prefix(events::SESSIONS_CONVERSATION_PREFIX),
        ) {
            self.apply_bus_conversation(sid, ev.data);
            return;
        }
        if let Some(hub) = ev.hub.clone() {
            self.apply_remote_event(hub.as_str(), ev);
            return;
        }
        match ev.topic.as_str() {
            // The bus (re)connected: (re)seed the federated fleet. Quiet no-op
            // against a hub without federation.
            crate::bus::TOPIC_BUS_DISCONNECTED => {
                self.on_disconnected();
                if let Some(error) = ev.data.as_str() {
                    self.set_toast(format!("cannot reach the hub: {error}"));
                }
            }
            crate::bus::TOPIC_BUS_CONNECTED => {
                self.on_connected();
                self.seed_federation();
                // Changes made while we were away have no replay: re-read.
                self.seed_open_sessions();
                // The hub keeps no node state across a restart, so a reconnect
                // is exactly when our copy is most likely wrong. Quiet no-op
                // against a hub with no node registry.
                self.seed_nodes();
            }
            // The greeting names our tier. Nothing else in the TUI needs it;
            // the wake does, because it is host-authority only and offering it
            // to a scoped token would be a control that dies on press.
            crate::bus::TOPIC_BUS_HELLO => {
                // A hub of another release answers this TUI's calls with
                // "unknown method"; the bus refuses them, and this says why.
                if let Some(mismatch) = crate::bus::hello_protocol_mismatch(&ev.data) {
                    self.set_toast(mismatch);
                }
                self.bus_scope = ev
                    .data
                    .get("scope")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(String::from);
            }
            // Seeded from `nodes.list`, patched from here — never polled. The
            // hub publishes only on a real change of state or detail, so every
            // event that arrives is worth acting on.
            events::NODE_STATE_CHANGED => {
                if let Some(node) = ev.data.get("node").and_then(crate::nodes::node_from_row) {
                    self.apply_node_change(node);
                }
            }
            // The whole row; one that cannot be read asks for the list.
            events::SESSIONS_SNAPSHOT => match crate::federation::local_agent(&ev.data) {
                Some(agent) => self.upsert_local(agent),
                None => self.on_changed(),
            },
            events::SESSIONS_STATUSLINE => self.apply_bus_status_line(ev),
            crate::open_sessions::TOPIC_CHANGED => {
                if let Some(set) = crate::open_sessions::OpenSessions::from_document(&ev.data) {
                    self.adopt_open_sessions(set, true);
                    // Hidden or shown again: which sessions the hub lists.
                    self.on_changed();
                }
            }
            events::HUB_PEER_CONNECTED => {
                if let Some(peer) = ev.data.get("peer").and_then(|v| v.as_str()) {
                    self.remote.set_online(peer);
                    self.seed_peer(peer.to_string());
                    self.fold_fleet();
                }
            }
            events::HUB_PEER_DISCONNECTED => {
                if let Some(peer) = ev.data.get("peer").and_then(|v| v.as_str()) {
                    self.remote.set_offline(peer);
                    self.fold_fleet();
                }
            }
            _ => {}
        }
    }

    /// A hub-stamped (federated) event: fold it into the remote store.
    fn apply_remote_event(&mut self, hub: &str, ev: crate::bus::BusEvent) {
        match ev.topic.as_str() {
            events::SESSIONS_SNAPSHOT => {
                let Some(agent) = crate::federation::agent_from_snapshot(hub, &ev.data) else {
                    return; // rows without a sessionId can't be keyed
                };
                let sid = agent.session_id.clone();
                // A stamped event from an unknown (or believed-offline) hub is
                // proof of life — reseed so the roster isn't just this one row.
                if self.remote.upsert(hub, agent) {
                    self.seed_peer(hub.to_string());
                }
                self.fold_fleet();
                // A snapshot-driven remote chat has no delta feed; the snapshot
                // event doubles as its "conversation changed" nudge. At most
                // one refetch in flight per session (see `begin_resync`).
                if self.chat_session_id().as_deref() == Some(sid.as_str())
                    && self.chat_mode == ChatMode::Transcript
                    && self.begin_resync(sid.as_str())
                {
                    self.load_transcript(sid.into_string());
                }
            }
            // Remote statuslines enrich remote rows exactly like local ones do
            // (session ids are UUIDs; cross-hub collision is accepted as
            // negligible, matching the desktop's keying decision).
            events::SESSIONS_STATUSLINE => self.apply_bus_status_line(ev),
            _ => {}
        }
    }

    fn apply_bus_status_line(&mut self, ev: crate::bus::BusEvent) {
        /// A `sessions.statusline` payload: whose status line, and the line.
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct StatusLineEvent {
            session_id: SessionId,
            status_line: StatusLine,
        }
        if let Ok(event) = <StatusLineEvent as serde::Deserialize>::deserialize(&ev.data) {
            self.apply_status_line(event.session_id, event.status_line);
        }
    }

    /// Kick off the full federation seed (peers, then each peer's roster).
    /// Read the hub's shared open set; an older hub without `sessionOpen`
    /// answers with native's kept-open set instead. Quiet on every failure.
    fn seed_open_sessions(&self) {
        let Some(bus) = self.bus.clone() else { return };
        let tx = self.tx.clone();
        tokio::spawn(async move {
            use crate::open_sessions::OpenSessions;
            let set = match bus
                .call(methods::SESSION_OPEN_GET, serde_json::json!({}))
                .await
            {
                Ok(doc) => OpenSessions::from_document(&doc),
                Err(_) => None,
            };
            let set = match set {
                Some(set) => set,
                None => match bus
                    .call(methods::SESSIONS_KEPT, serde_json::json!({}))
                    .await
                {
                    Ok(doc) => OpenSessions::from_kept(&doc),
                    Err(_) => return,
                },
            };
            let _ = tx.send(AppMsg::OpenSessions(set));
        });
    }

    /// Adopt an open set unless the one held is newer, then re-fold so Paused
    /// sessions appear (or go) without waiting for the next poll.
    pub(in crate::app) fn adopt_open_sessions(
        &mut self,
        set: crate::open_sessions::OpenSessions,
        from_event: bool,
    ) {
        if set.supersedes(self.open_sessions.as_ref(), from_event)
            && self.open_sessions.as_ref() != Some(&set)
        {
            if set.chats_problem.is_empty() {
                self.chats_read.clear();
            }
            self.open_sessions = Some(set);
            self.fold_fleet();
        }
    }

    fn seed_federation(&self) {
        let Some(bus) = self.bus.clone() else { return };
        let tx = self.tx.clone();
        tokio::spawn(crate::federation::seed_remote_fleet(bus, tx));
    }

    /// Kick off a reseed of one peer's roster.
    fn seed_peer(&self, hub: String) {
        let Some(bus) = self.bus.clone() else { return };
        let tx = self.tx.clone();
        tokio::spawn(async move { crate::federation::seed_peer(&bus, &hub, &tx).await });
    }

    /// Run a control future, toast the outcome, then refresh the list (and the
    /// open transcript). The universal "do something to an agent" path; pass a
    /// future built from a cloned [`Claudemon`].
    pub(super) fn dispatch<F>(&self, ok_msg: &str, fut: F)
    where
        F: std::future::Future<Output = anyhow::Result<()>> + Send + 'static,
    {
        let cm = self.claudemon.clone();
        let roster = self.roster();
        let tx = self.tx.clone();
        let ok_msg = ok_msg.to_string();
        // Not a launch still being answered: it is read once confirmed.
        let reopen = self
            .chat_session_id()
            .filter(|sid| !self.is_launch_row(sid));
        // A remote chat's transcript refetch rides the federation link, not
        // claudemon (which has never heard of the session).
        let reopen_hub = reopen.as_deref().and_then(|sid| self.hub_of(sid));
        let limit = reopen
            .as_deref()
            .map_or(CONVERSATION_PAGE, |sid| self.conv_limit(sid));
        let bus = self.bus.clone();
        tokio::spawn(async move {
            match fut.await {
                Ok(_) => {
                    let _ = tx.send(AppMsg::Toast(ok_msg));
                    roster.read().await;
                    if let Some(sid) = reopen {
                        match (reopen_hub, bus) {
                            (Some(hub), Some(bus)) => {
                                crate::federation::fetch_remote_conversation(
                                    bus, hub, sid, limit, tx,
                                )
                                .await;
                            }
                            (Some(_), None) => {} // remote without a bus: nothing to refetch
                            (None, _) => fetch_transcript(&cm, &tx, sid, limit).await,
                        }
                    }
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::Toast(format!("Failed: {e}")));
                }
            }
        });
    }
}

#[cfg(test)]
mod tests;
