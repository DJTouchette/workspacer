//! The Sessions slice of the published view: the live roster, the
//! selection, sends in flight, receipts, the hub's shared open/unseen/archive
//! sets, its triage document and each session's shell.
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
};

use crate::controller::Action;
use crate::kernel::{AgentId, SessionId};
use crate::requests::{Done, SessionsRequest, Slot};
use serde_json::Value;

use crate::sessions::{
    attachments::Thumbnails,
    background_tasks::TaskChunk,
    checkpoints::{CheckpointList, RestorePlan, TurnDiff},
    history::HistoryList,
    lookout::{LookoutOpened, LookoutStatus},
    outside::OutsideList,
    session::Session,
    session_controls::Rewind,
    sets::{ArchiveSet, OpenSet, SidebarSet, TriageSet, UnseenSet},
    terminal,
    terminal::ShellSettings,
    titles::TitleSettings,
};

#[derive(Clone, Debug, Default)]
pub struct SessionsState {
    pub roster: Arc<Vec<Session>>,
    pub selected: Option<SessionId>,
    /// Linked machines whose rows are those this device kept: none of them
    /// has listed its sessions since the start.
    pub kept_hosts: std::collections::BTreeSet<String>,
    /// The roster is being (re-)read.
    pub loading: bool,
    pub pending_messages: Vec<PendingMessage>,
    /// Sends the hub has not answered yet: (action number, session). A
    /// send never holds the whole app (`shell.busy`): it can wait as long
    /// as a launch (the assistant starting a fresh conversation), so only
    /// its own session's composer waits for it, keeping its draft from
    /// being sent twice. Unlike `pending_messages`, an entry stays until
    /// the answer, even once the transcript shows the message.
    pub sending: Vec<(u64, SessionId)>,
    /// The latest action receipt. Sends no longer hold the controller, so
    /// receipts settle out of action order and several can settle between
    /// two reads of the view: consumers read `action_receipts`, never this
    /// alone.
    pub receipt: Option<ActionReceipt>,
    /// The last `MAX_ACTION_RECEIPTS` receipts, in the order they settled
    /// (`receipt` is the newest). Use `action_receipts`. Shared, as the
    /// view is cloned on every publish and a send carries its text.
    pub receipts: VecDeque<Arc<ActionReceipt>>,
    /// The messages of the last [`MAX_RESUMES`](super::resumes::MAX_RESUMES)
    /// resumes whose fate became known, oldest first.
    pub resumes_settled: VecDeque<super::resumes::Settled>,
    /// When set, the conversation shows this subagent, not the selected
    /// session; the parent stays `selected`.
    pub child: Option<ChildTarget>,
    /// The hub's shared archive (newest version seen), or `None` while
    /// unknown or when this hub predates shared archives.
    archive: Option<Arc<ArchiveSet>>,
    /// Last 128 completed archive/restore requests.
    pub archive_receipts: VecDeque<ArchiveReceipt>,
    /// The last 64 ends that settled, in the order they did: several can be
    /// in flight, and `end` holds one.
    pub end_receipts: VecDeque<EndReceipt>,
    /// The hub's shared open-session set (`sessionOpen.get`, newest version
    /// seen). `None` until a read succeeds, and for hubs that predate it
    /// (then nothing reads as Paused).
    open: Option<Arc<OpenSet>>,
    /// The hub's shared finished-turn marks (`sessionSeen.get`, newest
    /// version seen). `None` until a read succeeds, and for hubs that predate
    /// them (then no session reads as finished-unseen).
    unseen: Option<Arc<UnseenSet>>,
    /// Up to when a client had looked at each session's chat (ms), as this
    /// connection has heard: read for a chat as it opens, then followed.
    /// `None`: the hub has no mark for it.
    read: Arc<BTreeMap<SessionId, Option<i64>>>,
    /// The hub's shared pins and Later/Done marks (`sessionTriage.get`,
    /// newest version seen). `None` until a read succeeds, and for hubs that
    /// predate it (then nothing is pinned, Later or Done).
    triage: Option<Arc<TriageSet>>,
    /// The sidebar's shared choices (`sidebar.settings`, newest version
    /// seen). `None` until a read succeeds, and for hubs that predate them
    /// (then this device keeps its own).
    sidebar: Option<Arc<SidebarSet>>,
    /// The Lookout's status (`lookout.status`, then each `lookout.changed`).
    /// `None` until a read succeeds, for a hub without the Lookout, and
    /// while disconnected: then the Triage view shows no Lookout row.
    lookout: Option<Arc<LookoutStatus>>,
    /// How many `lookout.changed` events were adopted, ever (monotonic).
    lookout_events: u64,
    /// [`Self::lookout_events`] when the newest `lookout.status` read was
    /// sent: its answer is older than any event adopted since.
    lookout_read_at: u64,
    /// Each agent's shell, by agent session id. Shell sessions themselves
    /// never appear in `roster`.
    pub terminals: BTreeMap<SessionId, terminal::Terminal>,
    /// Shells that ended or were replaced. Ids are never used again.
    pub ended_shells: Arc<std::collections::BTreeSet<String>>,
    /// Shell output waiting for the window (shared, not snapshotted).
    pub terminal_feed: Arc<terminal::Feed>,
    /// The latest "hide ended sessions": which sessions the hub hid.
    pub cleanup: Slot<HiddenSessions, SessionsRequest>,
    /// The latest attachment upload; its request names the session.
    pub upload: Slot<Uploaded, SessionsRequest>,
    /// Session history, first page (and the older pages folded into it).
    pub recent: Slot<HistoryList, SessionsRequest>,
    /// The latest older page asked for; it joins [`Self::recent`].
    pub recent_more: Slot<HistoryList, SessionsRequest>,
    /// The hub's own search of history for one query.
    pub recent_search: Slot<HistoryList, SessionsRequest>,
    /// Conversations started in a terminal, for one query, and the latest
    /// older page asked for (it joins the list).
    pub outside: Slot<OutsideList, SessionsRequest>,
    pub outside_more: Slot<OutsideList, SessionsRequest>,
    /// The ports programs of the sessions and terminals listen on.
    pub servers: Slot<crate::sessions::servers::Servers, SessionsRequest>,
    /// How far the hub is with saving the chats of earlier sessions.
    pub chat_import: Slot<crate::sessions::chat_import::ChatImport, SessionsRequest>,
    /// Text said in sessions, for one query (`sessions.search`).
    pub search: Slot<crate::sessions::search::SearchResults, SessionsRequest>,
    /// Automatic session names (`agents.autoTitle`); a write's request
    /// names the change.
    pub titles: Slot<TitleSettings, SessionsRequest>,
    /// The hub's default shell for new terminals and the shells it has.
    pub terminal_shell: Slot<ShellSettings, SessionsRequest>,
    /// A read of a background task's log; its request names the task.
    pub task_output: Slot<TaskChunk, SessionsRequest>,
    /// A stop of one background task.
    pub task_stop: Slot<Done, SessionsRequest>,
    /// A rewind of files to a message, or its preview.
    pub rewind: Slot<Rewind, SessionsRequest>,
    /// The selected session's recorded turn checkpoints.
    pub checkpoints: Slot<CheckpointList, SessionsRequest>,
    /// One recorded turn's files and patch; its request names the turn.
    pub turn_diff: Slot<TurnDiff, SessionsRequest>,
    pub changed_files: Slot<crate::conversation::changed::ChangedFiles, SessionsRequest>,
    /// A restore to before a turn (or its Undo), previewed or applied.
    pub restore_checkpoint: Slot<RestorePlan, SessionsRequest>,
    /// The composer's attachment thumbnails.
    pub previews: Slot<Thumbnails, SessionsRequest>,
    // The shared archive/open/seen sets: status only, since `apply` folds
    // each reply (the set document) into the typed sets above, which views
    // read through `is_archived`, `is_paused` and `unseen`.
    /// `sessionArchive.get`.
    pub archive_read: Slot<Done, SessionsRequest>,
    /// One `sessionArchive.set` (each also leaves an [`ArchiveReceipt`]).
    pub archive_set: Slot<Done, SessionsRequest>,
    /// `sessionOpen.get`.
    pub open_read: Slot<Done, SessionsRequest>,
    /// `sessionSeen.get`.
    pub unseen_read: Slot<Done, SessionsRequest>,
    /// `sessionSeen.mark`.
    pub mark_seen: Slot<Done, SessionsRequest>,
    /// `sessionRead.get` (the mark itself is [`Self::read_up_to`]).
    pub read_mark: Slot<Done, SessionsRequest>,
    /// `sessionRead.mark`.
    pub mark_read: Slot<Done, SessionsRequest>,
    /// `sidebar.settings`.
    pub sidebar_read: Slot<Done, SessionsRequest>,
    /// `sidebar.set`.
    pub sidebar_set: Slot<Done, SessionsRequest>,
    /// `sidebar.clear`.
    pub sidebar_clear: Slot<Done, SessionsRequest>,
    /// `sessionTriage.get`.
    pub triage_read: Slot<Done, SessionsRequest>,
    /// One `sessionTriage` change (pin, unpin, reorder, later, done, restore).
    pub triage_change: Slot<Done, SessionsRequest>,
    /// Last 64 settled triage changes, failures included: several can be in
    /// flight at once, and each answer (its error above all) must reach the
    /// window, not only the newest one's.
    pub triage_receipts: VecDeque<TriageReceipt>,
    /// `sessionTriage.doneMany`: the first tidy, with what it moved.
    pub tidy: Slot<Tidied, SessionsRequest>,
    /// `sessionTriage.restoreMany` undoing the first tidy.
    pub tidy_undo: Slot<Done, SessionsRequest>,
    /// `lookout.status` (the status itself is [`Self::lookout`]).
    pub lookout_read: Slot<Done, SessionsRequest>,
    /// `lookout.open`: the Session to open once it settles.
    pub lookout_open: Slot<LookoutOpened, SessionsRequest>,
    /// `lookout.close`.
    pub lookout_close: Slot<Done, SessionsRequest>,
    /// `sessionOpen.snoozeCleanup`.
    pub snooze: Slot<Done, SessionsRequest>,
    /// `sessionArchive.setMany` undoing a cleanup.
    pub undo_cleanup: Slot<Done, SessionsRequest>,
    /// Status only: `sessions.signal` answers an acknowledgement; the
    /// session's end arrives as its next snapshot.
    pub end: Slot<Done, SessionsRequest>,
    /// Status only: `sessions.forget` answers an acknowledgement; `apply`
    /// drops the session from the history lists and the roster.
    pub forget: Slot<Done, SessionsRequest>,
    /// Which shared sets were adopted since this connection came up: until
    /// then the next document is adopted whatever its version, since a
    /// restarted hub may count versions from zero again.
    synced: Synced,
}

#[derive(Clone, Copy, Debug, Default)]
struct Synced {
    archive: bool,
    open: bool,
    unseen: bool,
    triage: bool,
    sidebar: bool,
}

/// What `sessionTriage.doneMany` did: the roots it marked Done (what an
/// undo restores) and how many it skipped (pinned, or waiting on the user).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tidied {
    pub applied: Vec<String>,
    pub skipped: usize,
}

/// The sessions a cleanup hid (`sessionOpen.cleanup`'s `hidden`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HiddenSessions(pub Vec<String>);

/// A file `files.upload` stored on the hub for an attachment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Uploaded {
    /// The file's name; an attachment needs one.
    pub name: Option<String>,
    /// Where the hub stored it; the path the provider is handed.
    pub path: String,
    pub size: Option<u64>,
}

crate::typed_slots!(SessionsState {
    "session-cleanup" => cleanup,
    "upload" => upload,
    "recent" => recent,
    "recent-more" => recent_more,
    "recent-search" => recent_search,
    "outside" => outside,
    "outside-more" => outside_more,
    "session-search" => search,
    "running-servers" => servers,
    "chat-import" => chat_import,
    "titles" => titles,
    "terminal-shell" => terminal_shell,
    "task-output" => task_output,
    "task-stop" => task_stop,
    "rewind-files" => rewind,
    "checkpoints" => checkpoints,
    "turn-diff" => turn_diff,
    "changed-files" => changed_files,
    "restore-checkpoint" => restore_checkpoint,
    "previews" => previews,
    "archive" => archive_read,
    "archive-set" => archive_set,
    "session-open" => open_read,
    "session-unseen" => unseen_read,
    "sidebar-settings" => sidebar_read,
    "sidebar-set" => sidebar_set,
    "sidebar-clear" => sidebar_clear,
    "session-seen" => mark_seen,
    "session-read" => read_mark,
    "session-read-mark" => mark_read,
    "session-triage" => triage_read,
    "session-triage-set" => triage_change,
    "session-tidy" => tidy,
    "session-tidy-undo" => tidy_undo,
    "lookout" => lookout_read,
    "lookout-open" => lookout_open,
    "lookout-close" => lookout_close,
    "session-snooze" => snooze,
    "session-undo" => undo_cleanup,
    "session-end" => end,
    "session-forget" => forget,
});

/// Action receipts kept for the window to read: more than can settle
/// between two of its reads (one per action in flight, and a send to each
/// session at once).
pub const MAX_ACTION_RECEIPTS: usize = 32;

impl SessionsState {
    /// Messages still waiting on their echo, toward the cap on how many may
    /// wait: an unconfirmed launch message no longer counts.
    pub fn waiting_messages(&self) -> usize {
        self.pending_messages
            .iter()
            .filter(|pending| !pending.unconfirmed)
            .count()
    }

    /// An end of `session` settled, or was refused without being sent.
    pub fn note_end(&mut self, number: u64, session: &str, error: Option<&str>) {
        self.end_receipts.push_back(EndReceipt {
            number,
            session: session.to_owned(),
            error: error.map(str::to_owned),
        });
        if self.end_receipts.len() > 64 {
            self.end_receipts.pop_front();
        }
    }

    /// Record a settled action: the newest receipt, kept among the recent.
    pub fn push_receipt(&mut self, receipt: ActionReceipt) {
        if self.receipts.len() >= MAX_ACTION_RECEIPTS {
            self.receipts.pop_front();
        }
        self.receipts.push_back(Arc::new(receipt.clone()));
        self.receipt = Some(receipt);
    }

    /// Every recent receipt, in settle order: the kept ones, then `receipt`
    /// when it is not among them (a view built without `push_receipt`).
    pub fn action_receipts(&self) -> impl Iterator<Item = &ActionReceipt> {
        let latest = self
            .receipt
            .as_ref()
            .filter(|r| !self.receipts.iter().any(|kept| kept.number == r.number));
        self.receipts.iter().map(|kept| &**kept).chain(latest)
    }

    /// Whether a send to `id` is still waiting for the hub's answer.
    pub fn sending_to(&self, id: &SessionId) -> bool {
        self.sending.iter().any(|(_, session)| session == id)
    }

    /// The hub's shared archive, once read (and when the hub keeps one).
    pub fn archive(&self) -> Option<&ArchiveSet> {
        self.archive.as_deref()
    }

    /// The hub's shared open-session set, once read.
    pub fn open_set(&self) -> Option<&OpenSet> {
        self.open.as_deref()
    }

    /// The hub's finished-turn marks, once read.
    pub fn unseen_set(&self) -> Option<&UnseenSet> {
        self.unseen.as_deref()
    }

    /// The hub's triage document (pins, Later, Done), once read.
    pub fn triage_set(&self) -> Option<&TriageSet> {
        self.triage.as_deref()
    }

    /// The Lookout's status, once read (and when the hub has a Lookout).
    pub fn lookout(&self) -> Option<&LookoutStatus> {
        self.lookout.as_deref()
    }

    /// Whether the Triage view hides `session` behind the Lookout row: only
    /// the Session the status names while the Lookout is on. Old or closed
    /// Lookout Sessions, and a linked machine's Lookout, list normally.
    /// Until the first status arrives (its read on its way), a local row's
    /// own `lookout` mark stands in, so the row does not flash into the list.
    pub fn hidden_by_lookout(&self, session: &crate::sessions::session::Session) -> bool {
        match self.lookout() {
            Some(status) => status.open_session() == Some(&session.id),
            None => {
                self.lookout_read.is_loading()
                    && session.lookout
                    && crate::topology::federation::host_of(session.id.as_str()).is_none()
            }
        }
    }

    /// Replace the held Lookout status outright (a disconnect, a hub
    /// without the Lookout, tests).
    pub fn set_lookout(&mut self, status: Option<LookoutStatus>) {
        self.lookout = status.map(Arc::new);
    }

    /// Adopt a `lookout.changed` payload (always the whole status); anything
    /// that is not that shape is ignored. A `lookout.status` answer sent
    /// before this event no longer applies (see [`Self::lookout_read_sent`]).
    /// Returns whether the held status changed.
    pub fn adopt_lookout_document(&mut self, document: &Value) -> bool {
        self.lookout_events += 1;
        self.adopt_lookout(document)
    }

    /// A `lookout.status` read is on its way: remember which events it
    /// already knows of.
    pub fn lookout_read_sent(&mut self) {
        self.lookout_read_at = self.lookout_events;
    }

    /// A `lookout.status` answer: adopted unless a `lookout.changed` was
    /// adopted after the read went out (the event is newer).
    pub(crate) fn adopt_lookout_read(&mut self, reply: &Value) -> bool {
        self.lookout_read_at == self.lookout_events && self.adopt_lookout(reply)
    }

    /// A `lookout.status` read failed. Only a hub that does not offer the
    /// method, with no event adopted since the read went out, has no
    /// Lookout; any other failure keeps the status held (the next connect
    /// or event brings a fresh one).
    pub(crate) fn lookout_read_failed(&mut self, error: Option<&str>) {
        if self.lookout_read_at == self.lookout_events
            && error.is_some_and(crate::topology::hosts::unsupported)
        {
            self.set_lookout(None);
        }
    }

    fn adopt_lookout(&mut self, document: &Value) -> bool {
        let Some(status) = crate::wire::dto::lookout::status(document) else {
            return false;
        };
        if self.lookout() == Some(&status) {
            return false;
        }
        self.lookout = Some(Arc::new(status));
        true
    }

    /// Whether the hub's shared archive hides `session` (false while unknown).
    pub fn is_archived(&self, session: &str) -> bool {
        self.archive().is_some_and(|set| set.contains(session))
    }

    /// Whether the hub's open set says `session` stopped while open without
    /// ending on purpose; see [`OpenSet::paused`]. False while unknown.
    pub fn is_paused(&self, session: &str) -> bool {
        self.open_set().is_some_and(|set| set.paused(session))
    }

    /// When `session` ended a turn no client has opened since.
    pub fn unseen_since(&self, session: &str) -> Option<i64> {
        self.unseen_set()?.since(session)
    }

    /// The hub's cleanup prompt: how many ended sessions sit on the sidebar,
    /// when it suggests tidying them.
    pub fn cleanup_suggested(&self) -> Option<u64> {
        self.open_set()?.cleanup_suggested
    }

    /// Replace the held archive outright (tests, demo views).
    pub fn set_archive(&mut self, set: Option<ArchiveSet>) {
        self.archive = set.map(Arc::new);
    }

    /// Replace the held open-session set outright (tests, demo views).
    pub fn set_open(&mut self, set: Option<OpenSet>) {
        self.open = set.map(Arc::new);
    }

    /// Replace the held finished-turn marks outright (tests, demo views).
    pub fn set_unseen(&mut self, set: Option<UnseenSet>) {
        self.unseen = set.map(Arc::new);
    }

    /// The sidebar's shared choices, when the hub keeps them.
    pub fn sidebar_settings(&self) -> Option<&SidebarSet> {
        self.sidebar.as_deref()
    }

    /// Replace the held sidebar choices outright (another hub, tests).
    pub fn set_sidebar(&mut self, set: Option<SidebarSet>) {
        self.sidebar = set.map(Arc::new);
    }

    /// Replace the held triage document outright (tests, demo views).
    pub fn set_triage(&mut self, set: Option<TriageSet>) {
        self.triage = set.map(Arc::new);
    }

    /// Adopt `set` unless an equal or newer version is held (a reply can
    /// land after the change event it caused); `force` adopts it whatever
    /// its version (after a reconnect, a restarted hub may count from zero).
    /// Returns whether it was adopted.
    pub fn adopt_archive(&mut self, set: ArchiveSet, force: bool) -> bool {
        adopt(&mut self.archive, set, |s| s.version, force)
    }

    /// [`Self::adopt_archive`] for the open-session set.
    pub fn adopt_open(&mut self, set: OpenSet, force: bool) -> bool {
        adopt(&mut self.open, set, |s| s.version, force)
    }

    /// [`Self::adopt_archive`] for the finished-turn marks.
    pub fn adopt_unseen(&mut self, set: UnseenSet, force: bool) -> bool {
        adopt(&mut self.unseen, set, |s| s.version, force)
    }

    /// [`Self::adopt_archive`] for the triage document.
    pub fn adopt_triage(&mut self, set: TriageSet, force: bool) -> bool {
        adopt(&mut self.triage, set, |s| s.version, force)
    }

    /// A new connection: the next document of each shared set is adopted
    /// whatever its version.
    pub fn resync_sets(&mut self) {
        self.synced = Synced::default();
        // What moved while the connection was down was not heard.
        self.read = Default::default();
    }

    /// Adopt a `sessionArchive` document (a reply or a change event) unless
    /// an equal or newer one is held; anything that is not the document
    /// shape is ignored. Returns whether it was adopted.
    pub fn adopt_archive_document(&mut self, document: &Value) -> bool {
        let Ok(set) = crate::wire::dto::session_sets::archive_set(document) else {
            return false;
        };
        let adopted = self.adopt_archive(set, !self.synced.archive);
        self.synced.archive |= adopted;
        adopted
    }

    /// [`Self::adopt_archive_document`] for a `sessionOpen` document (an
    /// older hub's `{ok:false}` never reads as an empty open set).
    pub fn adopt_open_document(&mut self, document: &Value) -> bool {
        let Ok(set) = crate::wire::dto::session_sets::open_set(document) else {
            return false;
        };
        let adopted = self.adopt_open(set, !self.synced.open);
        self.synced.open |= adopted;
        adopted
    }

    /// [`Self::adopt_archive_document`] for a `sessionSeen` document.
    pub fn adopt_unseen_document(&mut self, document: &Value) -> bool {
        let Ok(set) = crate::wire::dto::session_sets::unseen_set(document) else {
            return false;
        };
        let adopted = self.adopt_unseen(set, !self.synced.unseen);
        self.synced.unseen |= adopted;
        adopted
    }

    /// Up to when a client had looked at `session`'s chat (ms): `None` until
    /// this connection has heard, `Some(None)` when none ever has.
    pub fn read_up_to(&self, session: &str) -> Option<Option<i64>> {
        self.read.get(session).copied()
    }

    /// Adopt one session's `sessionRead` mark (a reply or a change event).
    /// Marks only move forward, so a reply that lands late takes none back.
    pub fn adopt_read(&mut self, mark: &Value) -> bool {
        let Some(session) = mark["sessionId"].as_str().filter(|id| !id.is_empty()) else {
            return false;
        };
        let at = mark["at"].as_i64();
        if self.read.get(session).is_some_and(|held| *held >= at) {
            return false;
        }
        Arc::make_mut(&mut self.read).insert(session.into(), at);
        true
    }

    /// [`Self::adopt_archive_document`] for a `sessionTriage` document.
    pub fn adopt_triage_document(&mut self, document: &Value) -> bool {
        let Ok(set) = crate::wire::dto::session_sets::triage_set(document) else {
            return false;
        };
        let adopted = self.adopt_triage(set, !self.synced.triage);
        self.synced.triage |= adopted;
        adopted
    }

    /// [`Self::adopt_archive_document`] for a `sidebar.settings` document.
    pub fn adopt_sidebar_document(&mut self, document: &Value) -> bool {
        let Ok(set) = crate::wire::dto::session_sets::sidebar_set(document) else {
            return false;
        };
        let force = !self.synced.sidebar;
        let adopted = adopt(&mut self.sidebar, set, |s| s.version, force);
        self.synced.sidebar |= adopted;
        adopted
    }

    /// The loaded history list, when the hub answered with paged
    /// `sessions.history` (which can search and delete).
    pub fn history_paged(&self) -> bool {
        self.recent.value.as_ref().is_some_and(|list| list.paged)
    }
}

fn adopt<T>(held: &mut Option<Arc<T>>, next: T, version: fn(&T) -> i64, force: bool) -> bool {
    if !force
        && held
            .as_deref()
            .is_some_and(|h| version(h) >= version(&next))
    {
        return false;
    }
    *held = Some(Arc::new(next));
    true
}

/// A provider-native subagent of a session (Claude's Task/Agent children).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildTarget {
    pub parent: SessionId,
    pub agent: AgentId,
}

#[derive(Clone, Debug)]
pub struct ActionReceipt {
    pub number: u64,
    pub session: SessionId,
    pub action: Action,
    pub error: Option<String>,
    /// The code of a refusal the hub typed ([`crate::kernel::refusal`]):
    /// what was refused, to act on rather than the wording. `None` for an
    /// untyped error (and from a hub older than the codes) or none at all.
    pub refusal: Option<String>,
    pub delivered: Delivered,
}

/// What the hub did to deliver a send, when more than hand it over.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Delivered {
    /// It resumed the stopped session it went to.
    pub resumed: bool,
    /// The session it went to instead of the one written to: a replaced
    /// manager's successor, the Lookout's current conversation. On a refusal,
    /// the one that refused it (`None` too from a hub that does not say).
    pub went_to: Option<SessionId>,
}

#[derive(Clone, Debug)]
pub struct PendingMessage {
    pub number: u64,
    pub session: SessionId,
    pub text: String,
    /// Sent while the agent was busy: read inside the running turn, not
    /// held for its end.
    pub steered: bool,
    /// Sent with `delivery: "now"`.
    pub now: bool,
    /// The daemon itself reported holding it until the turn ends (a
    /// provider that cannot steer).
    pub queued: bool,
    pub accepted: bool,
    /// The uuid the hub stamped on it (`messageUuid`, Claude stream).
    pub uuid: Option<String>,
    pub before: Option<crate::conversation::reading::Anchor>,
    /// Sent with a launch or a resume (`launch.spawn {message}`), not by a
    /// send: `number` is that launch's. The next user row is its echo
    /// whatever the hub made of its text, so it can never outstay it.
    pub launch: bool,
    /// A launch's message: the hub has described its session since it took
    /// the launch (seen it running, or announced that it stopped), so a row
    /// that then reads stopped really did stop.
    pub up: bool,
    /// A launch's message: how many roster reads had begun when the hub
    /// took it. A reading of "stopped" (or of no row at all) counts only
    /// from a read begun after that; one already on its way then, or an
    /// older snapshot, describes the session before this launch.
    pub after_roster: Option<u64>,
    /// A launch's message: the hub has listed its session since it took
    /// the launch. A roster read that then leaves it out says it is gone
    /// (one that never listed it may only predate it).
    pub listed: bool,
    /// A launch's message that resumed a stopped session. The hub's roster
    /// can still say "stopped" for a while after it took the resume, so a
    /// roster read alone never says this launch's session stopped.
    pub resumed: bool,
    /// A launch's message: the number of the first roster read, begun
    /// after the hub took the launch, that left its session out or said it
    /// was stopped (with no stop that already retires it), until a read
    /// says it is there and not stopped.
    pub doubt: Option<u64>,
    /// A launch's message that a later read still doubted: the session is
    /// stopped or gone, and nothing says this reached it. It stays (an echo
    /// still retires it), says so, and no longer counts toward the cap on
    /// messages waiting.
    pub unconfirmed: bool,
    /// A launch's message: when the hub took the launch. Doubt turns into
    /// "not confirmed" only once [`UNCONFIRMED_AFTER`] has passed since.
    pub taken_at: Option<std::time::Instant>,
    /// When the bubble was shown. A launch's message the hub never took
    /// holds its session at Starting only `FIRST_TURN_WITHIN` from here
    /// (see `ControllerLoop::awaiting_first_turn`).
    pub shown_at: std::time::Instant,
}

/// How long after the hub took a launch its session may still read
/// stopped, or not be listed, in the hub's roster. The hub re-reads a row
/// from its engine behind its answer, on one loop that also runs a
/// credential reconcile and a history write every 5 s and a lagged-stream
/// reseed, with engine phases bounded at 30 s: a minute is past any of
/// those. Reads sooner than that (a refresh, a reconnect, the read after a
/// send) never make a message "not confirmed".
pub const UNCONFIRMED_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

/// At most this many "not confirmed" launch messages are kept; the oldest
/// beyond it goes.
pub const MAX_UNCONFIRMED: usize = 8;

/// A settled triage change.
#[derive(Clone, Debug)]
pub struct TriageReceipt {
    pub number: u64,
    pub change: crate::sessions::requests::TriageChange,
    pub error: Option<String>,
}

/// A settled `sessions.signal` that ended a session, or could not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndReceipt {
    pub number: u64,
    pub session: String,
    pub error: Option<String>,
}

/// A completed archive/restore, including failures, so the UI can settle the
/// exact change it optimistically showed (not a later one for the session).
#[derive(Clone, Debug)]
pub struct ArchiveReceipt {
    pub number: u64,
    pub session: String,
    pub archived: bool,
    pub error: Option<String>,
}
