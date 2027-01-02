//! The Sessions context's requests: history, the hub's shared
//! archive/open/seen sets and triage document, attachments, background tasks and the session
//! settings the hub keeps (titles, the terminal shell).
use anyhow::{Result, bail, ensure};
use base64::Engine;
use serde_json::{Value, json};
use workspacer_kernel::linked::Reach;

use crate::kernel::methods;
use crate::requests::{FollowUp, Policy, Reply, Settled};
use crate::sessions::attachments::{
    AttachmentSource, normalize_clipboard, prepare, read_file, thumbnail,
};
use crate::sessions::checkpoints::{
    CheckpointList, RestorePlan, RestoreTarget, TurnDiff, valid_restore_id, valid_session_id,
    valid_tree_id,
};
use crate::sessions::history::HistoryList;
use crate::sessions::history::{HISTORY_PAGE, history_page};
use crate::sessions::outside::{OUTSIDE_PAGE, OutsideList, outside_page};
use crate::sessions::state::{ArchiveReceipt, SessionsState, TriageReceipt};
use crate::sessions::titles::{TitleChange, title_settings};
use crate::wire::backend::Backend;

#[derive(Clone, Debug)]
pub enum Request {
    /// Session history, first page. Prefers `sessions.history` (every
    /// session the hub has ever seen, paged) and answers
    /// `{history: true, sessions, next}`; a hub without it answers the bare
    /// `sessions.recent` array instead.
    Recent,
    /// The same with what the linked machines have, which follows by itself
    /// when there are any.
    RecentLinked,
    /// One more page of `sessions.history`: `cursor` set loads older rows for
    /// the list already shown (its own `recent-more` slot); `None` is a
    /// server-side search for `query` (the `recent-search` slot), kept apart
    /// from the unfiltered list so clearing a search costs no reload.
    HistoryPage {
        query: String,
        cursor: Option<String>,
        /// Ask the linked machines too, once this one has answered.
        linked: bool,
    },
    /// Conversations started in a terminal outside Workspacer
    /// (`sessions.outside`) that match `query`: the newest, or with a
    /// `cursor` the next older ones for the list already shown (its own
    /// `outside-more` slot).
    Outside {
        query: String,
        cursor: Option<String>,
    },
    /// The ports the sessions' and terminals' programs listen on
    /// (`sessions.servers`).
    Servers,
    /// How far the hub is with saving the chats of earlier sessions
    /// (`sessions.chatImport`), or with `again` having it look through
    /// history again (`sessions.importChats`).
    ChatImport {
        again: bool,
    },
    /// Text said in any session (`sessions.search`), for the `Ctrl+K`
    /// palette's Messages. A newer query supersedes one in flight. `linked` as
    /// in [`Self::HistoryPage`].
    Search {
        query: String,
        linked: bool,
    },
    /// Delete one stopped session from history for good
    /// (`sessions.forget`): its row, events and transcript copy. The only
    /// way anything leaves history. Never superseded while in flight.
    ForgetSession {
        session: String,
    },
    /// The hub's shared archived-session document (`sessionArchive.get`):
    /// which sessions every client of this hub hides from its normal list.
    Archive,
    /// The hub's shared open-session document (`sessionOpen.get`): which
    /// sessions are open across every client; a stopped one reads as Paused.
    OpenSessions,
    /// The hub's shared finished-turn document (`sessionSeen.get`): which
    /// sessions ended a turn no client has opened since.
    Unseen,
    /// The user looked at `session`: clear its finished-turn mark on the hub
    /// (`sessionSeen.mark`), for every client.
    MarkSeen {
        session: String,
    },
    /// Up to when any client has looked at this session's chat
    /// (`sessionRead.get`), read before this one marks its own.
    Read {
        session: String,
    },
    /// This session's chat is on screen and seen up to `at` ms
    /// (`sessionRead.mark`).
    MarkRead {
        session: String,
        at: i64,
    },
    /// What every client shares about its sidebar (`sidebar.settings`):
    /// the first tidy's answer and the cleared children.
    Sidebar,
    /// Answer the first tidy for every client (`sidebar.set`).
    SetSidebar {
        first_tidy_decided: bool,
    },
    /// Hide finished children from every client's list, or bring them back
    /// (`sidebar.clear`). Each keeps its own job.
    ClearChildren {
        keys: Vec<String>,
        cleared: bool,
    },
    /// The hub's shared triage document (`sessionTriage.get`): which
    /// lineages are pinned, set aside for Later, or Done.
    Triage,
    /// One change to the triage document, keyed by lineage root. Answers the
    /// whole document. Each keeps its own job, so marking two lineages
    /// quickly keeps both.
    ChangeTriage {
        change: TriageChange,
    },
    /// Mark many lineages Done at once (`sessionTriage.doneMany`): the
    /// sidebar's first tidy. The hub resolves each id to its root and
    /// skips pinned roots and lineages waiting on the user; it answers the
    /// document with the roots it `applied` and those it `skipped`, which an
    /// undo restores. Never superseded.
    DoneMany {
        sessions: Vec<String>,
    },
    /// Bring many lineages back from Later and Done at once
    /// (`sessionTriage.restoreMany`): the first tidy's Undo. Never
    /// superseded.
    RestoreMany {
        sessions: Vec<String>,
    },
    /// The Lookout's status (`lookout.status`): its Session and what its dot
    /// says. A hub without the Lookout refuses it, and the row stays hidden.
    Lookout,
    /// Open the Lookout (`lookout.open`): resumes the recorded one or spawns
    /// one; answers the Session to open. `fresh`: end the recorded
    /// conversation and start a new one (the hub keeps the user's notes and
    /// a recap). Never superseded.
    OpenLookout {
        provider: Option<String>,
        model: Option<String>,
        fresh: bool,
    },
    /// End the Lookout (`lookout.close`). Never superseded.
    CloseLookout,
    /// Hide (archive) the sidebar's ended sessions on the hub
    /// (`sessionOpen.cleanup`): every one, or those that ended at least
    /// `older_than_ms` ago. Never touches Paused or live sessions. Answers
    /// `{hidden: [ids]}`, which an undo restores.
    CleanupSessions {
        older_than_ms: Option<u64>,
    },
    /// "Not now" for the hub's cleanup prompt (`sessionOpen.snoozeCleanup`):
    /// it returns after ten more sessions end. Answers the open document.
    SnoozeCleanup,
    /// Undo a cleanup: restore exactly the ids it hid, in one archive change
    /// (`sessionArchive.setMany` with `archived: false`).
    UndoCleanup {
        sessions: Vec<String>,
    },
    /// Archive or restore one session on the hub. View state only: the stop
    /// that archiving a live session also needs is [`Request::EndSession`].
    /// Its own key, and never superseded, so archiving two sessions quickly
    /// keeps both.
    SetArchive {
        session: String,
        archived: bool,
    },
    /// End a live session's agent process (`sessions.signal` SIGTERM), as
    /// "End session" does. Archiving sends it first, so an archived session
    /// holds no running agent and resuming it starts a fresh one. Never
    /// superseded: ending two sessions quickly ends both.
    EndSession {
        session: String,
        /// Also end the builds and servers the agent leaves running.
        processes: bool,
    },
    /// Claude stream: restore files to how they were at a user message
    /// (`sessions.rewindFiles`). `preview` is the dry run that says what would
    /// change; only a confirmed preview is followed by the real call.
    RewindFiles {
        session: String,
        message: String,
        preview: bool,
    },
    /// The session's recorded turn checkpoints (`sessions.checkpoints`):
    /// which turns changed files, with their counts. Read on selecting the
    /// session, when its turn ends, and once more shortly after.
    Checkpoints {
        session: String,
    },
    /// What one recorded turn changed (`sessions.turnDiff`): its files and
    /// patch.
    TurnDiff {
        session: String,
        turn: u64,
    },
    /// The files changed in the part of a chat between two places
    /// (`sessions.changedFiles`): a turn from before the engine told of them
    /// in the chat itself.
    ChangedFiles {
        session: String,
        since: u64,
        before: Option<u64>,
    },
    /// Put the session's files back to before a recorded turn, or undo such
    /// a restore (`sessions.restoreCheckpoint`). `preview` only reports what
    /// would change; applying names the preview's `previewTree` in
    /// `confirms`, and the engine refuses it if the files changed since.
    /// Never superseded, a preview included: the answer it shows is the one
    /// the confirm acts on.
    RestoreCheckpoint {
        session: String,
        target: crate::sessions::checkpoints::RestoreTarget,
        preview: bool,
        confirms: Option<String>,
    },
    /// One read of a background task's log (`sessions.taskOutput`): from
    /// `offset` when following, else the tail. The daemon resolves the file
    /// from the task id; no path is ever sent.
    TaskOutput {
        session: String,
        task: String,
        /// The task file, or the file its command redirects into.
        source: crate::sessions::background_tasks::Source,
        offset: Option<u64>,
    },
    /// Stop one background task through the CLI's own `stop_task` request
    /// (`sessions.taskStop`). Never superseded while in flight.
    TaskStop {
        session: String,
        task: String,
    },
    Upload {
        session: String,
        source: AttachmentSource,
    },
    Previews {
        paths: Vec<String>,
    },
    /// The hub's shared `agents.autoTitle` (automatic session names): read
    /// (`None`) or change one field and verify it on readback. The owning hub
    /// writes the titles, so this is hub configuration, not a device setting.
    Titles {
        set: Option<TitleChange>,
    },
    /// The hub's default shell for new terminals (shared `terminal.shell`)
    /// and the shells its host can start: read (`None`) or set and verified
    /// on readback. It is argv[0] of the hub host's next terminal, so only
    /// the hub's owner may write it (`config.save` keeps it only from the
    /// owner's own connection).
    TerminalShell {
        set: Option<String>,
    },
}

/// A change to the hub's triage document. Every session id is a lineage
/// root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TriageChange {
    /// Pin, last in the pinned order.
    Pin {
        session: String,
    },
    Unpin {
        session: String,
    },
    /// The full new pinned order. Sent with the version it was computed
    /// from (`ifVersion`): a pin order another client changed meanwhile is
    /// refused rather than overwritten, and the document is read again.
    Reorder {
        sessions: Vec<String>,
        if_version: Option<i64>,
    },
    /// Set aside until `until` (ms, in the future), or until brought back by
    /// hand (`None`).
    Later {
        session: String,
        until: Option<i64>,
    },
    /// Hide without ending it.
    Done {
        session: String,
    },
    /// Bring back from Later or Done.
    Restore {
        session: String,
    },
}

impl TriageChange {
    /// The bus method that makes this change.
    pub fn method(&self) -> &'static str {
        match self {
            Self::Pin { .. } => methods::SESSION_TRIAGE_PIN,
            Self::Unpin { .. } => methods::SESSION_TRIAGE_UNPIN,
            Self::Reorder { .. } => methods::SESSION_TRIAGE_REORDER,
            Self::Later { .. } => methods::SESSION_TRIAGE_LATER,
            Self::Done { .. } => methods::SESSION_TRIAGE_DONE,
            Self::Restore { .. } => methods::SESSION_TRIAGE_RESTORE,
        }
    }

    /// The call's params, as the hub reads them (camelCase).
    pub fn params(&self) -> Value {
        match self {
            Self::Pin { session }
            | Self::Unpin { session }
            | Self::Done { session }
            | Self::Restore { session } => json!({"sessionId": session}),
            Self::Later { session, until } => json!({"sessionId": session, "until": until}),
            Self::Reorder {
                sessions,
                if_version,
            } => {
                let mut params = json!({"sessionIds": sessions});
                if let Some(version) = if_version {
                    params["ifVersion"] = json!(version);
                }
                params
            }
        }
    }
}

/// Whether a failed triage change lost a compare-and-swap: the document
/// changed under it, so it is read again.
pub fn triage_conflict(error: &str) -> bool {
    error.contains("sessionTriage: version conflict")
}

impl TriageChange {
    /// The sessions this change names.
    fn sessions(&self) -> Vec<&str> {
        match self {
            Self::Pin { session }
            | Self::Unpin { session }
            | Self::Later { session, .. }
            | Self::Done { session }
            | Self::Restore { session } => vec![session.as_str()],
            Self::Reorder { sessions, .. } => sessions.iter().map(String::as_str).collect(),
        }
    }
}

impl Request {
    /// This request with `session` left out: the rest of a write that names
    /// several sessions, `None` for one that is about that session alone
    /// (or would name no session at all without it).
    pub(crate) fn without_session(self, session: &str) -> Option<Self> {
        let rest = |sessions: Vec<String>| -> Option<Vec<String>> {
            let rest: Vec<String> = sessions.into_iter().filter(|id| id != session).collect();
            (!rest.is_empty()).then_some(rest)
        };
        match self {
            Self::DoneMany { sessions } => {
                rest(sessions).map(|sessions| Self::DoneMany { sessions })
            }
            Self::RestoreMany { sessions } => {
                rest(sessions).map(|sessions| Self::RestoreMany { sessions })
            }
            Self::UndoCleanup { sessions } => {
                rest(sessions).map(|sessions| Self::UndoCleanup { sessions })
            }
            Self::ChangeTriage {
                change:
                    TriageChange::Reorder {
                        sessions,
                        if_version,
                    },
            } => rest(sessions).map(|sessions| Self::ChangeTriage {
                change: TriageChange::Reorder {
                    sessions,
                    if_version,
                },
            }),
            _ => None,
        }
    }
}

impl Policy for Request {
    fn sessions(&self) -> Vec<&str> {
        match self {
            Self::ForgetSession { session }
            | Self::MarkSeen { session }
            | Self::Read { session }
            | Self::MarkRead { session, .. }
            | Self::SetArchive { session, .. }
            | Self::EndSession { session, .. }
            | Self::RewindFiles { session, .. }
            | Self::Checkpoints { session }
            | Self::TurnDiff { session, .. }
            | Self::ChangedFiles { session, .. }
            | Self::RestoreCheckpoint { session, .. }
            | Self::TaskOutput { session, .. }
            | Self::TaskStop { session, .. }
            | Self::Upload { session, .. } => vec![session.as_str()],
            Self::DoneMany { sessions }
            | Self::RestoreMany { sessions }
            | Self::UndoCleanup { sessions } => sessions.iter().map(String::as_str).collect(),
            Self::ChangeTriage { change } => change.sessions(),
            Self::Recent
            | Self::RecentLinked
            | Self::HistoryPage { .. }
            | Self::Outside { .. }
            | Self::Search { .. }
            | Self::Servers
            | Self::ChatImport { .. }
            | Self::Archive
            | Self::OpenSessions
            | Self::Unseen
            | Self::Sidebar
            | Self::SetSidebar { .. }
            | Self::ClearChildren { .. }
            | Self::Triage
            | Self::Lookout
            | Self::OpenLookout { .. }
            | Self::CloseLookout
            | Self::CleanupSessions { .. }
            | Self::SnoozeCleanup
            | Self::Previews { .. }
            | Self::Titles { .. }
            | Self::TerminalShell { .. } => Vec::new(),
        }
    }

    fn key(&self) -> &'static str {
        match self {
            Self::Recent | Self::RecentLinked => "recent",
            Self::HistoryPage {
                cursor: Some(_), ..
            } => "recent-more",
            Self::HistoryPage { cursor: None, .. } => "recent-search",
            Self::Outside { cursor: None, .. } => "outside",
            Self::Outside {
                cursor: Some(_), ..
            } => "outside-more",
            Self::Search { .. } => "session-search",
            Self::Servers => "running-servers",
            Self::ChatImport { .. } => "chat-import",
            Self::ForgetSession { .. } => "session-forget",
            Self::Archive => "archive",
            Self::OpenSessions => "session-open",
            Self::Unseen => "session-unseen",
            Self::MarkSeen { .. } => "session-seen",
            Self::Read { .. } => "session-read",
            Self::MarkRead { .. } => "session-read-mark",
            Self::Sidebar => "sidebar-settings",
            Self::SetSidebar { .. } => "sidebar-set",
            Self::ClearChildren { .. } => "sidebar-clear",
            Self::Triage => "session-triage",
            Self::ChangeTriage { .. } => "session-triage-set",
            Self::DoneMany { .. } => "session-tidy",
            Self::RestoreMany { .. } => "session-tidy-undo",
            Self::Lookout => "lookout",
            Self::OpenLookout { .. } => "lookout-open",
            Self::CloseLookout => "lookout-close",
            Self::CleanupSessions { .. } => "session-cleanup",
            Self::SnoozeCleanup => "session-snooze",
            Self::UndoCleanup { .. } => "session-undo",
            Self::SetArchive { .. } => "archive-set",
            Self::EndSession { .. } => "session-end",
            Self::RewindFiles { .. } => "rewind-files",
            Self::Checkpoints { .. } => "checkpoints",
            Self::TurnDiff { .. } => "turn-diff",
            Self::ChangedFiles { .. } => "changed-files",
            Self::RestoreCheckpoint { .. } => "restore-checkpoint",
            Self::TaskOutput { .. } => "task-output",
            Self::TaskStop { .. } => "task-stop",
            Self::Upload { .. } => "upload",
            Self::Previews { .. } => "previews",
            Self::Titles { .. } => "titles",
            Self::TerminalShell { .. } => "terminal-shell",
        }
    }

    fn never_superseded(&self) -> bool {
        // A rewind PREVIEW changes nothing: a newer one (another message, or
        // a retry) supersedes it. Only a real rewind is never recalled.
        matches!(
            self,
            Self::ForgetSession { .. }
                | Self::OpenLookout { .. }
                | Self::CloseLookout
                | Self::CleanupSessions { .. }
                | Self::DoneMany { .. }
                | Self::RestoreMany { .. }
                | Self::SnoozeCleanup
                | Self::UndoCleanup { .. }
                | Self::TaskStop { .. }
                | Self::Upload { .. }
                | Self::RewindFiles { preview: false, .. }
                | Self::RestoreCheckpoint { .. }
        )
    }

    fn method(&self) -> Option<&'static str> {
        match self {
            // Hubs before shared finished-turn marks do not list these.
            Self::Unseen => Some(methods::SESSION_SEEN_GET),
            Self::MarkSeen { .. } => Some(methods::SESSION_SEEN_MARK),
            // Nor these, before shared reading marks.
            Self::Read { .. } => Some(methods::SESSION_READ_GET),
            Self::MarkRead { .. } => Some(methods::SESSION_READ_MARK),
            Self::Sidebar => Some(methods::SIDEBAR_SETTINGS),
            Self::SetSidebar { .. } => Some(methods::SIDEBAR_SET),
            Self::ClearChildren { .. } => Some(methods::SIDEBAR_CLEAR),
            // Nor these, before shared triage.
            Self::Triage => Some(methods::SESSION_TRIAGE_GET),
            Self::ChangeTriage { change } => Some(change.method()),
            Self::DoneMany { .. } => Some(methods::SESSION_TRIAGE_DONE_MANY),
            Self::RestoreMany { .. } => Some(methods::SESSION_TRIAGE_RESTORE_MANY),
            // Nor these, before the Lookout.
            Self::Lookout => Some(methods::LOOKOUT_STATUS),
            Self::OpenLookout { .. } => Some(methods::LOOKOUT_OPEN),
            Self::CloseLookout => Some(methods::LOOKOUT_CLOSE),
            Self::RewindFiles { .. } => Some(methods::SESSIONS_REWIND_FILES),
            Self::Checkpoints { .. } => Some(methods::SESSIONS_CHECKPOINTS),
            Self::TurnDiff { .. } => Some(methods::SESSIONS_TURN_DIFF),
            Self::ChangedFiles { .. } => Some(methods::SESSIONS_CHANGED_FILES),
            Self::RestoreCheckpoint { .. } => Some(methods::SESSIONS_RESTORE_CHECKPOINT),
            Self::HistoryPage { .. } => Some(methods::SESSIONS_HISTORY),
            Self::Outside { .. } => Some(methods::SESSIONS_OUTSIDE),
            Self::Search { .. } => Some(methods::SESSIONS_SEARCH),
            Self::Servers => Some(methods::SESSIONS_SERVERS),
            Self::ChatImport { again: false } => Some(methods::SESSIONS_CHAT_IMPORT),
            Self::ChatImport { again: true } => Some(methods::SESSIONS_IMPORT_CHATS),
            Self::ForgetSession { .. } => Some(methods::SESSIONS_FORGET),
            Self::EndSession { .. } => Some(methods::SESSIONS_SIGNAL),
            _ => None,
        }
    }

    /// Archive changes, ends and seen marks each keep their own job: opening
    /// or archiving one session never recalls another's.
    fn queued(&self) -> bool {
        matches!(
            self,
            Self::SetArchive { .. }
                | Self::EndSession { .. }
                | Self::MarkSeen { .. }
                | Self::MarkRead { .. }
                | Self::SetSidebar { .. }
                | Self::ClearChildren { .. }
                | Self::ChangeTriage { .. }
        )
    }

    /// Read again while on screen: the list stays until the next arrives.
    fn keeps(&self, before: &Self, _before_failed: bool) -> bool {
        matches!(
            (self, before),
            (Self::Servers, Self::Servers)
                | (Self::ChatImport { .. }, Self::ChatImport { .. })
                | (Self::RecentLinked, _)
        ) || match (self, before) {
            (
                Self::Search {
                    query,
                    linked: true,
                },
                Self::Search { query: held, .. },
            )
            | (
                Self::HistoryPage {
                    query,
                    linked: true,
                    cursor: None,
                },
                Self::HistoryPage { query: held, .. },
            ) => query == held,
            _ => false,
        }
    }

    /// Every archive and triage change, and every end, settles its own
    /// receipt.
    fn settles_out_of_order(&self) -> bool {
        matches!(
            self,
            Self::SetArchive { .. } | Self::EndSession { .. } | Self::ChangeTriage { .. }
        )
    }
}

impl Request {
    /// Make the wire calls that answer this request.
    pub async fn run(&self, backend: &Backend) -> Result<Value> {
        match self {
            Self::Recent => {
                match backend
                    .call(methods::SESSIONS_HISTORY, json!({"limit": HISTORY_PAGE}))
                    .await
                    .ok()
                    .and_then(|page| history_page(page, "", None))
                {
                    Some(page) => Ok(page),
                    // An older hub (or one that refuses this connection the
                    // method) still has the in-memory recent list.
                    None => backend.call(methods::SESSIONS_RECENT, json!({})).await,
                }
            }
            Self::RecentLinked => {
                let params = json!({"limit": HISTORY_PAGE, "linked": true});
                let page = backend.call(methods::SESSIONS_HISTORY, params).await?;
                history_page(page, "", None)
                    .ok_or_else(|| anyhow::anyhow!("The hub returned an invalid history page."))
            }
            Self::HistoryPage {
                query,
                cursor,
                linked,
            } => {
                let mut params = json!({"limit": HISTORY_PAGE});
                if *linked {
                    params["linked"] = json!(true);
                }
                if !query.trim().is_empty() {
                    params["query"] = json!(query.trim());
                }
                if let Some(cursor) = cursor {
                    params["cursor"] = json!(cursor);
                }
                let page = backend.call(methods::SESSIONS_HISTORY, params).await?;
                history_page(page, query.trim(), cursor.as_deref())
                    .ok_or_else(|| anyhow::anyhow!("The hub returned an invalid history page."))
            }
            Self::Servers => backend.call(methods::SESSIONS_SERVERS, json!({})).await,
            Self::ChatImport { again } => {
                let method = if *again {
                    methods::SESSIONS_IMPORT_CHATS
                } else {
                    methods::SESSIONS_CHAT_IMPORT
                };
                backend.call(method, json!({})).await
            }
            Self::Outside { query, cursor } => {
                let query = query.trim();
                let mut params = json!({"limit": OUTSIDE_PAGE});
                if !query.is_empty() {
                    params["query"] = json!(query);
                }
                if let Some(cursor) = cursor {
                    params["cursor"] = json!(cursor);
                }
                let page = backend.call(methods::SESSIONS_OUTSIDE, params).await?;
                outside_page(page, query)
                    .ok_or_else(|| anyhow::anyhow!("The hub returned an invalid list."))
            }
            Self::Search { query, linked } => {
                let limit = crate::sessions::search::SEARCH_LIMIT;
                let mut params = json!({"query": query.trim(), "limit": limit});
                if *linked {
                    params["linked"] = json!(true);
                }
                backend.call(methods::SESSIONS_SEARCH, params).await
            }
            Self::ForgetSession { session } => {
                backend
                    .call(methods::SESSIONS_FORGET, json!({"sessionId": session}))
                    .await
            }
            Self::Archive => archive_document(
                backend
                    .call(methods::SESSION_ARCHIVE_GET, json!({}))
                    .await?,
            ),
            Self::OpenSessions => {
                open_document(backend.call(methods::SESSION_OPEN_GET, json!({})).await?)
            }
            Self::Unseen => {
                unseen_document(backend.call(methods::SESSION_SEEN_GET, json!({})).await?)
            }
            Self::MarkSeen { session } => unseen_document(
                backend
                    .call(methods::SESSION_SEEN_MARK, json!({"sessionId": session}))
                    .await?,
            ),
            Self::Read { session } => {
                backend
                    .call(methods::SESSION_READ_GET, json!({"sessionId": session}))
                    .await
            }
            Self::MarkRead { session, at } => {
                backend
                    .call(
                        methods::SESSION_READ_MARK,
                        json!({"sessionId": session, "at": at}),
                    )
                    .await
            }
            Self::Sidebar => {
                sidebar_document(backend.call(methods::SIDEBAR_SETTINGS, json!({})).await?)
            }
            Self::SetSidebar { first_tidy_decided } => {
                let params = json!({"firstTidyDecided": first_tidy_decided});
                sidebar_document(backend.call(methods::SIDEBAR_SET, params).await?)
            }
            Self::ClearChildren { keys, cleared } => sidebar_document(
                backend
                    .call(
                        methods::SIDEBAR_CLEAR,
                        json!({"keys": keys, "cleared": cleared}),
                    )
                    .await?,
            ),
            Self::Triage => {
                triage_document(backend.call(methods::SESSION_TRIAGE_GET, json!({})).await?)
            }
            Self::ChangeTriage { change } => {
                triage_document(backend.call(change.method(), change.params()).await?)
            }
            Self::DoneMany { sessions } | Self::RestoreMany { sessions } => {
                let method = self.method().unwrap_or(methods::SESSION_TRIAGE_DONE_MANY);
                let params = json!({"sessionIds": sessions});
                // No `ifVersion` is sent, so a conflict is not expected; a
                // hub that reports one anyway gets one more try.
                let value = match backend.call(method, params.clone()).await {
                    Err(error) if triage_conflict(&format!("{error:#}")) => {
                        backend.call(method, params).await?
                    }
                    reply => reply?,
                };
                triage_document(value)
            }
            Self::Lookout => {
                let value = backend.call(methods::LOOKOUT_STATUS, json!({})).await?;
                ensure!(
                    crate::wire::dto::lookout::status(&value).is_some(),
                    "The hub returned no status for the assistant."
                );
                Ok(value)
            }
            Self::OpenLookout {
                provider,
                model,
                fresh,
            } => {
                let mut params = json!({});
                if *fresh {
                    params["fresh"] = json!(true);
                }
                if let Some(provider) = provider {
                    params["provider"] = json!(provider);
                }
                if let Some(model) = model {
                    params["model"] = json!(model);
                }
                let value = backend.call(methods::LOOKOUT_OPEN, params).await?;
                crate::wire::dto::decode::Ack::parse(&value)
                    .check("The hub did not start the assistant.")?;
                ensure!(
                    <crate::sessions::lookout::LookoutOpened as Reply>::parse(&value).is_some(),
                    "The hub did not say which session is the assistant."
                );
                Ok(value)
            }
            Self::CloseLookout => {
                let value = backend.call(methods::LOOKOUT_CLOSE, json!({})).await?;
                crate::wire::dto::decode::Ack::parse(&value)
                    .check("The hub did not close the assistant.")?;
                Ok(value)
            }
            Self::CleanupSessions { older_than_ms } => {
                let params = match older_than_ms {
                    Some(ms) => json!({"olderThanMs": ms}),
                    None => json!({}),
                };
                let value = backend.call(methods::SESSION_OPEN_CLEANUP, params).await?;
                ensure!(
                    crate::wire::dto::session_sets::cleanup_hidden(&value).is_some(),
                    "The hub did not say which sessions it hid."
                );
                Ok(value)
            }
            Self::SnoozeCleanup => open_document(
                backend
                    .call(methods::SESSION_OPEN_SNOOZE_CLEANUP, json!({}))
                    .await?,
            ),
            Self::UndoCleanup { sessions } => archive_document(
                backend
                    .call(
                        methods::SESSION_ARCHIVE_SET_MANY,
                        json!({"sessionIds":sessions,"archived":false}),
                    )
                    .await?,
            ),
            Self::SetArchive { session, archived } => {
                let document = archive_document(
                    backend
                        .call(
                            methods::SESSION_ARCHIVE_SET,
                            json!({"sessionId":session,"archived":archived}),
                        )
                        .await?,
                )?;
                ensure!(
                    crate::wire::dto::session_sets::archive_set(&document)?.contains(session)
                        == *archived,
                    "The hub did not save the archive change; try again"
                );
                Ok(document)
            }
            Self::EndSession { session, processes } => {
                let mut params = json!({"sessionId":session,"signal":"SIGTERM"});
                if *processes {
                    params["processes"] = true.into();
                }
                backend.call(methods::SESSIONS_SIGNAL, params).await
            }
            Self::RewindFiles {
                session,
                message,
                preview,
            } => {
                ensure!(
                    crate::sessions::session_controls::usable_uuid(message),
                    "This message cannot be named to Claude."
                );
                backend
                    .call(
                        methods::SESSIONS_REWIND_FILES,
                        json!({"sessionId":session,"userMessageId":message,"preview":preview}),
                    )
                    .await
            }
            Self::Checkpoints { session } => {
                ensure!(
                    valid_session_id(session),
                    "This session cannot have checkpoints."
                );
                let value = backend
                    .call(methods::SESSIONS_CHECKPOINTS, json!({"sessionId": session}))
                    .await?;
                ensure!(
                    CheckpointList::parse(&value).is_some_and(|list| list.session == *session),
                    "The checkpoints belong to another session"
                );
                Ok(value)
            }
            Self::ChangedFiles {
                session,
                since,
                before,
            } => {
                let mut part = json!({"sessionId": session, "sinceSeq": since});
                if let Some(before) = before {
                    part["beforeSeq"] = json!(before);
                }
                backend.call(methods::SESSIONS_CHANGED_FILES, part).await
            }
            Self::TurnDiff { session, turn } => {
                ensure!(
                    valid_session_id(session),
                    "This session cannot have checkpoints."
                );
                let value = backend
                    .call(
                        methods::SESSIONS_TURN_DIFF,
                        json!({"sessionId": session, "turn": turn}),
                    )
                    .await?;
                ensure!(
                    TurnDiff::parse(&value)
                        .is_some_and(|diff| diff.session == *session && diff.turn == *turn),
                    "The diff belongs to another turn"
                );
                Ok(value)
            }
            Self::RestoreCheckpoint {
                session,
                target,
                preview,
                confirms,
            } => {
                ensure!(
                    valid_session_id(session),
                    "This session cannot have checkpoints."
                );
                let mut params = json!({"sessionId": session, "preview": preview});
                match confirms {
                    Some(tree) if !*preview => {
                        ensure!(valid_tree_id(tree), "Preview the restore again.");
                        params["previewTree"] = json!(tree);
                    }
                    None if !*preview => bail!("Preview the restore first."),
                    _ => {}
                }
                match target {
                    RestoreTarget::Turn(turn) => params["turn"] = json!(turn),
                    RestoreTarget::Undo(id) => {
                        ensure!(valid_restore_id(id), "That restore cannot be undone.");
                        params["undo"] = json!(id);
                    }
                }
                let value = backend
                    .call(methods::SESSIONS_RESTORE_CHECKPOINT, params)
                    .await?;
                ensure!(
                    RestorePlan::parse(&value).is_some_and(|plan| plan.applied != *preview),
                    "The hub returned an unexpected restore answer."
                );
                Ok(value)
            }
            Self::TaskOutput {
                session,
                task,
                source,
                offset,
            } => {
                let mut params = json!({"sessionId":session,"taskId":task,
                    "maxBytes":crate::sessions::background_tasks::READ_BYTES});
                if let Some(offset) = offset {
                    params["offset"] = json!(offset);
                }
                if *source == crate::sessions::background_tasks::Source::Redirect {
                    params["source"] = json!("redirect");
                }
                let value = backend.call(methods::SESSIONS_TASK_OUTPUT, params).await?;
                ensure!(
                    crate::wire::dto::session::TaskLogOwner::parse(&value).is(session, task),
                    "The log belongs to another task"
                );
                Ok(value)
            }
            Self::TaskStop { session, task } => {
                backend
                    .call(
                        methods::SESSIONS_TASK_STOP,
                        json!({"sessionId":session,"taskId":task}),
                    )
                    .await
            }
            Self::Upload { source, .. } => {
                let source = source.clone();
                let (name, bytes) = tokio::task::spawn_blocking(move || -> Result<_> {
                    match source {
                        AttachmentSource::Image { name, bytes } => {
                            let (name, bytes) = normalize_clipboard(name, &bytes)?;
                            let bytes = prepare(&name, bytes)?;
                            Ok((name, bytes))
                        }
                        #[cfg(target_os = "windows")]
                        AttachmentSource::WindowsClipboard => {
                            let mut clipboard = arboard::Clipboard::new()?;
                            let data = clipboard.get_image()?;
                            ensure!(
                                data.width <= 8192
                                    && data.height <= 8192
                                    && data.width.saturating_mul(data.height) <= 16_000_000,
                                "Screenshot dimensions exceed the 16 megapixel limit"
                            );
                            let image = image::RgbaImage::from_raw(
                                data.width as u32,
                                data.height as u32,
                                data.bytes.into_owned(),
                            )
                            .ok_or_else(|| anyhow::anyhow!("Invalid clipboard bitmap"))?;
                            crate::sessions::attachments::encode_png(
                                image::DynamicImage::ImageRgba8(image),
                            )
                        }
                        AttachmentSource::File(path) => read_file(&path),
                    }
                })
                .await??;
                let size = bytes.len();
                let response = backend.call(methods::FILES_UPLOAD, json!({"name":name,"dataBase64":base64::engine::general_purpose::STANDARD.encode(bytes)})).await?;
                let path = crate::sessions::state::Uploaded::parse(&response)
                    .map(|uploaded| uploaded.path)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| anyhow::anyhow!("Upload returned no path"))?;
                ensure!(
                    !path.contains(['\n', '\r', ']']),
                    "Upload returned an invalid path"
                );
                Ok(json!({"name":name,"path":path,"size":size}))
            }
            Self::Previews { paths } => {
                let mut previews = serde_json::Map::new();
                for path in paths.iter().take(8) {
                    let preview = backend
                        .call(methods::FS_READ_IMAGE, json!({"path":path}))
                        .await;
                    let preview = match preview {
                        Ok(value) => tokio::task::spawn_blocking(move || thumbnail(value))
                            .await
                            .unwrap_or_else(|e| Err(e.into())),
                        Err(error) => Err(error),
                    };
                    previews.insert(
                        path.clone(),
                        preview.unwrap_or_else(|e| json!({"error":e.to_string()})),
                    );
                }
                Ok(Value::Object(previews))
            }
            Self::Titles { set } => {
                let config = match set {
                    // `agents` deep-merges on save, so only this field changes.
                    Some(change) => {
                        let saved = backend.call(methods::CONFIG_SAVE, change.patch()).await?;
                        ensure!(
                            change.kept(&title_settings(&saved)),
                            "The hub did not save the setting (its config may be busy); try again"
                        );
                        saved
                    }
                    None => backend.call(methods::CONFIG_GET, json!({})).await?,
                };
                Ok(title_settings(&config))
            }
            Self::TerminalShell { set } => {
                let config = match set {
                    Some(shell) => {
                        let saved = backend
                            .call(methods::CONFIG_SAVE, json!({"terminal":{"shell":shell}}))
                            .await?;
                        ensure!(
                            crate::sessions::terminal::configured_shell(&saved) == *shell,
                            "The hub did not save the setting (its config may be busy); try again"
                        );
                        saved
                    }
                    None => backend.call(methods::CONFIG_GET, json!({})).await?,
                };
                let listed = backend.call(methods::TERMINALS_SHELLS, json!({})).await;
                Ok(crate::sessions::terminal::shell_settings(&config, listed))
            }
        }
    }
}

/// Fold a finished Sessions request into the slice: adopt the shared set a
/// reply carries, join an older history page to the list it continues, and
/// keep a receipt for each archive change.
pub fn apply(
    request: &Request,
    settled: &Settled<'_>,
    state: &mut SessionsState,
) -> Option<FollowUp> {
    let reply = settled.reply;
    if let Request::SetArchive { session, archived } = request {
        state.archive_receipts.push_back(ArchiveReceipt {
            number: settled.number,
            session: session.clone(),
            archived: *archived,
            error: settled.error.map(str::to_owned),
        });
        if state.archive_receipts.len() > 128 {
            state.archive_receipts.pop_front();
        }
    }
    if let Request::EndSession { session, .. } = request {
        state.note_end(settled.number, session, settled.error);
    }
    if let Request::ChangeTriage { change } = request {
        state.triage_receipts.push_back(TriageReceipt {
            number: settled.number,
            change: change.clone(),
            error: settled.error.map(str::to_owned),
        });
        if state.triage_receipts.len() > 64 {
            state.triage_receipts.pop_front();
        }
    }
    if !settled.ok() {
        // A hub without the Lookout: no row. A passing failure keeps the
        // status held.
        if let Request::Lookout = request {
            state.lookout_read_failed(settled.error);
        }
        // Another client changed the document first: read it again.
        if let Request::ChangeTriage { .. } = request
            && settled.error.is_some_and(triage_conflict)
        {
            return Some(FollowUp::TriageStale);
        }
        return None;
    }
    match request {
        // An undo answers the archive, a snooze the open document: adopt
        // them now rather than waiting for their change events.
        Request::Archive | Request::SetArchive { .. } | Request::UndoCleanup { .. } => {
            state.adopt_archive_document(reply);
        }
        Request::OpenSessions | Request::SnoozeCleanup => {
            state.adopt_open_document(reply);
        }
        Request::Unseen | Request::MarkSeen { .. } => {
            state.adopt_unseen_document(reply);
        }
        Request::Read { .. } | Request::MarkRead { .. } => {
            state.adopt_read(reply);
        }
        Request::Sidebar | Request::SetSidebar { .. } | Request::ClearChildren { .. } => {
            state.adopt_sidebar_document(reply);
        }
        Request::Triage
        | Request::ChangeTriage { .. }
        | Request::DoneMany { .. }
        | Request::RestoreMany { .. } => {
            state.adopt_triage_document(reply);
        }
        Request::Lookout => {
            state.adopt_lookout_read(reply);
        }
        Request::Recent if Reach::of(reply).unasked() => {
            return Some(FollowUp::AskLinked(Request::RecentLinked));
        }
        Request::HistoryPage {
            query,
            cursor: None,
            linked: false,
        } if Reach::of(reply).unasked() => {
            return Some(FollowUp::AskLinked(Request::HistoryPage {
                query: query.clone(),
                cursor: None,
                linked: true,
            }));
        }
        Request::Search {
            query,
            linked: false,
        } if Reach::of(reply).unasked() => {
            return Some(FollowUp::AskLinked(Request::Search {
                query: query.clone(),
                linked: true,
            }));
        }
        Request::CloseLookout => return Some(FollowUp::LookoutClosed),
        // An older page joins the list it was asked for; one asked for a
        // list since replaced (a refresh) is dropped.
        Request::HistoryPage {
            cursor: Some(cursor),
            ..
        } => {
            if let Some(page) = HistoryList::parse(reply)
                && let Some(list) = state.recent.value.as_mut()
                && list.paged
                && list.next.as_deref() == Some(cursor.as_str())
            {
                std::sync::Arc::make_mut(list).append(&page);
            }
        }
        Request::Outside {
            cursor: Some(cursor),
            query,
        } => {
            if let Some(page) = OutsideList::parse(reply)
                && let Some(list) = state.outside.value.as_mut()
                && list.query == query.trim()
                && list.next.as_deref() == Some(cursor.as_str())
            {
                std::sync::Arc::make_mut(list).append(page);
            }
        }
        // A session deleted from history leaves every history list on
        // screen, and its stopped sidebar row.
        Request::ForgetSession { session } => {
            for slot in [&mut state.recent, &mut state.recent_search] {
                if let Some(list) = slot.value.as_mut()
                    && list.rows.iter().any(|row| row.session.id == *session)
                {
                    std::sync::Arc::make_mut(list).forget(session);
                }
            }
            return Some(FollowUp::Forgotten(session.clone()));
        }
        _ => {}
    }
    None
}

/// A `sessionArchive` reply, checked to be the document shape (see
/// [`crate::wire::dto::session_sets::archive_set`]); the controller parses it on arrival.
fn archive_document(value: Value) -> Result<Value> {
    crate::wire::dto::session_sets::archive_set(&value)?;
    Ok(value)
}

/// A `sessionOpen` reply, checked like [`archive_document`]. Any other shape
/// (an older hub's `{ok:false}` answer) is refused, so it never reads as an
/// empty open set that would un-pause every session.
fn open_document(value: Value) -> Result<Value> {
    crate::wire::dto::session_sets::open_set(&value)?;
    Ok(value)
}

/// A `sessionSeen` reply, checked like [`archive_document`].
fn unseen_document(value: Value) -> Result<Value> {
    crate::wire::dto::session_sets::unseen_set(&value)?;
    Ok(value)
}

/// A `sidebar.settings` reply, checked like [`archive_document`].
fn sidebar_document(value: Value) -> Result<Value> {
    crate::wire::dto::session_sets::sidebar_set(&value)?;
    Ok(value)
}

/// A `sessionTriage` reply, checked like [`archive_document`].
fn triage_document(value: Value) -> Result<Value> {
    crate::wire::dto::session_sets::triage_set(&value)?;
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triage_changes_name_their_methods_and_camel_case_params() {
        let later = TriageChange::Later {
            session: "root".into(),
            until: None,
        };
        assert_eq!(later.method(), "sessionTriage.later");
        assert_eq!(later.params(), json!({"sessionId":"root","until":null}));
        let reorder = TriageChange::Reorder {
            sessions: vec!["b".into(), "a".into()],
            if_version: Some(7),
        };
        assert_eq!(
            reorder.params(),
            json!({"sessionIds":["b","a"],"ifVersion":7})
        );
        let request = Request::ChangeTriage { change: reorder };
        assert_eq!(request.key(), "session-triage-set");
        assert_eq!(request.method(), Some("sessionTriage.reorder"));
        assert!(request.queued());
        assert_eq!(Request::Triage.method(), Some("sessionTriage.get"));
        assert!(triage_conflict(
            "hub error: sessionTriage: version conflict (have 8)"
        ));
        assert!(request_settles_out_of_order());
    }

    fn request_settles_out_of_order() -> bool {
        Request::ChangeTriage {
            change: TriageChange::Done {
                session: "a".into(),
            },
        }
        .settles_out_of_order()
    }

    #[test]
    fn a_lost_compare_and_swap_reads_the_document_again_and_leaves_a_receipt() {
        let mut state = SessionsState::default();
        let change = TriageChange::Reorder {
            sessions: vec!["a".into()],
            if_version: Some(3),
        };
        let request = Request::ChangeTriage {
            change: change.clone(),
        };
        let conflict = Settled {
            number: 4,
            reply: &Value::Null,
            error: Some("sessionTriage: version conflict (expected 3, current 4)"),
        };
        assert!(matches!(
            apply(&request, &conflict, &mut state),
            Some(FollowUp::TriageStale)
        ));
        let other = Settled {
            number: 5,
            reply: &Value::Null,
            error: Some("sessionTriage.reorder: invalid sessionId"),
        };
        assert!(apply(&request, &other, &mut state).is_none());
        let ok = Settled {
            number: 6,
            reply: &json!({"version": 5, "pinned": {"a": {"order": 0, "at": 1}}}),
            error: None,
        };
        assert!(apply(&request, &ok, &mut state).is_none());
        assert_eq!(state.triage_set().unwrap().version, 5);
        let receipts: Vec<_> = state
            .triage_receipts
            .iter()
            .map(|r| (r.number, r.change == change, r.error.is_some()))
            .collect();
        assert_eq!(
            receipts,
            [(4, true, true), (5, true, true), (6, true, false)]
        );
    }

    #[test]
    fn bulk_triage_names_its_methods_and_adopts_the_document_it_answers() {
        let done = Request::DoneMany {
            sessions: vec!["a".into(), "b".into()],
        };
        assert_eq!(done.key(), "session-tidy");
        assert_eq!(done.method(), Some("sessionTriage.doneMany"));
        assert!(done.never_superseded());
        let restore = Request::RestoreMany {
            sessions: vec!["a".into()],
        };
        assert_eq!(restore.key(), "session-tidy-undo");
        assert_eq!(restore.method(), Some("sessionTriage.restoreMany"));
        assert!(restore.never_superseded());
        let mut state = SessionsState::default();
        let reply = json!({
            "version": 9,
            "done": {"a": {"at": 1}},
            "applied": ["a"],
            "skipped": [{"sessionId": "b", "reason": "pinned"}],
        });
        let ok = Settled {
            number: 1,
            reply: &reply,
            error: None,
        };
        assert!(apply(&done, &ok, &mut state).is_none());
        assert_eq!(state.triage_set().unwrap().version, 9);
        assert!(state.triage_set().unwrap().done.contains_key("a"));
        let tidied = <crate::sessions::state::Tidied as Reply>::parse(&reply).unwrap();
        assert_eq!((tidied.applied, tidied.skipped), (vec!["a".to_string()], 1));
    }

    #[test]
    fn checkpoint_requests_name_their_methods_and_restores_are_never_superseded() {
        let list = Request::Checkpoints {
            session: "s1".into(),
        };
        assert_eq!(list.key(), "checkpoints");
        assert_eq!(list.method(), Some("sessions.checkpoints"));
        assert!(!list.never_superseded());
        let diff = Request::TurnDiff {
            session: "s1".into(),
            turn: 2,
        };
        assert_eq!(diff.method(), Some("sessions.turnDiff"));
        for preview in [true, false] {
            let restore = Request::RestoreCheckpoint {
                session: "s1".into(),
                target: RestoreTarget::Turn(2),
                preview,
                confirms: (!preview).then(|| "a".repeat(40)),
            };
            assert_eq!(restore.key(), "restore-checkpoint");
            assert_eq!(restore.method(), Some("sessions.restoreCheckpoint"));
            assert!(restore.never_superseded(), "preview: {preview}");
        }
    }

    #[test]
    fn ending_a_session_is_the_hubs_signal_and_never_superseded_by_another() {
        let end = Request::EndSession {
            session: "s1".into(),
            processes: false,
        };
        assert_eq!(end.key(), "session-end");
        // Two agents stopped at once: each says how it went, in any order.
        assert!(end.settles_out_of_order());
        let mut state = SessionsState::default();
        for (number, error) in [(2, None), (1, Some("no wrapper attached"))] {
            let settled = Settled {
                number,
                reply: &Value::Null,
                error,
            };
            apply(&end, &settled, &mut state);
        }
        let errors: Vec<_> = state
            .end_receipts
            .iter()
            .map(|r| r.error.as_deref())
            .collect();
        assert_eq!(errors, [None, Some("no wrapper attached")]);
        // Gated on the same bus method as "End session".
        assert_eq!(end.method(), Some("sessions.signal"));
        assert_eq!(
            crate::controller::Action::Terminate.wire("s1"),
            (
                "sessions.signal",
                json!({"sessionId":"s1","signal":"SIGTERM"})
            )
        );
    }
}
