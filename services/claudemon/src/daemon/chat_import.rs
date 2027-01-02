//! Bringing saved chats up to their providers' files, for sessions nobody runs:
//! at once for one somebody opens, forks or resumes ([`bring_up_whole`]), for
//! those used last when somebody searches ([`is_ready_to_search`]), and for all
//! of History in the background after each start ([`spawn`]), newest first, one
//! at a time.
//!
//! What a session's chat is read from is its adapter's to say
//! ([`ProviderAdapter::chat_file`]); how, is in
//! [`crate::session::conversation`]. Outside conversations are in no History,
//! so none is read before Workspacer continues it.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use futures::StreamExt as _;
use serde_json::{json, Value};

use crate::daemon::spawn::ForkedChat;
use crate::providers::adapter::{adapter_for, managed_adapter, session_adapter, ProviderAdapter};
use crate::providers::codex_rollout::{self, Unpacking};
use crate::session::conversation::{
    by_last_words, child_chat, ConversationStore, History, Imported, StillThere, MISSING,
};
use crate::session::state::{transcript_id, Provider, Transport};
use crate::session::{SessionMode, SessionState, SessionStore};
use crate::store::chats::ImportNote;
use crate::store::history::HistoryRow;
use crate::store::Db;

/// How long after a start the background import waits: the first window and
/// the agents to pick up go first.
const START_AFTER: Duration = Duration::from_secs(10);
/// How often it looks again for sessions that went on outside of Workspacer.
const AGAIN_AFTER: Duration = Duration::from_secs(60 * 60);
/// The least it rests between two sessions, and between two pages of History.
const REST: Duration = Duration::from_millis(5);
const PAGE: usize = 200;
/// This many of the sessions used last are brought up for a search...
const SEARCHED_NOW: usize = 300;
/// ...so many at a time, as most only need a look at their file...
const LOOKED_AT_ONCE: usize = 8;
/// ...unless they were that lately: then only those that run, and what was said
/// since in another terminal is missing for so long...
const LOOKED_LATELY: Duration = Duration::from_secs(5);
/// ...and it goes on without them after this long.
const SEARCH_WAIT: Duration = Duration::from_millis(500);
/// How long a reader waits for what a terminal session wrote, one that runs or
/// one that ended: all of a long transcript may be new.
const NEW_ROWS: Duration = Duration::from_secs(2);
const LAST_ROWS: Duration = Duration::from_secs(5);
/// Why a session whose file was read has no chat.
const EMPTY: &str = "its transcript has nothing of a conversation";

/// A session's files, as far as they are still there.
struct Files {
    adapter: &'static dyn ProviderAdapter,
    cwd: Option<String>,
    provider: Provider,
    /// In the order they are read: the one something was said in last is last.
    all: Vec<PathBuf>,
    /// Something was said in it.
    used: bool,
    unpacks: Option<Unpacking>,
    /// Why there is none, if there is one that cannot be unpacked.
    problem: Option<String>,
    /// There is another one, which cannot be read now.
    is_shut: bool,
}

/// What somebody wants a chat brought up for.
#[derive(Clone, Copy, Default)]
struct Want {
    /// They need all of it: what cannot be saved is held in memory.
    hold: bool,
    /// Its session goes on.
    goes_on: bool,
    /// It is to be deleted: every file is looked at, also where nothing seems
    /// new.
    lets_go: bool,
}

/// What came of it.
struct Brought {
    /// Its files were found, or somebody has them open.
    is_found: bool,
    /// The chat has all that its files say, or said before they were gone.
    is_whole: bool,
    /// Those that were read, if all were looked at.
    files: Vec<PathBuf>,
}

/// Bring the chat of `id` up to its provider's file, with those of its
/// subagents, unless somebody runs it. `state`: the session as it is known, if
/// it is. Cheap when nothing is new. An error is for people, and says why what
/// the file has is not all in the chat.
pub(crate) async fn bring_up(
    conv: &ConversationStore,
    db: &Db,
    id: &str,
    state: Option<SessionState>,
) -> Result<(), String> {
    let brought = bring_up_or_hold(conv, db, id, state, Want::default());
    brought.await.map(|_| ())
}

/// [`bring_up`] for somebody who needs all of the chat now, to show it or
/// to go on with it: what cannot be saved at the moment is held in memory.
pub(crate) async fn bring_up_whole(
    conv: &ConversationStore,
    db: &Db,
    id: &str,
    state: Option<SessionState>,
) -> Result<(), String> {
    let want = Want {
        hold: true,
        ..Want::default()
    };
    let brought = bring_up_or_hold(conv, db, id, state, want);
    brought.await.map(|_| ())
}

/// [`bring_up`] for a session whose chat is to be deleted for its age. Whether
/// it has everything: not while a file of it, or of a subagent's, is there but
/// cannot be read, nor when it is known to lack something. What is gone for
/// good holds nothing up.
pub(crate) async fn bring_up_to_let_go(
    conv: &ConversationStore,
    db: &Db,
    id: &str,
    state: Option<SessionState>,
) -> bool {
    let want = Want {
        lets_go: true,
        ..Want::default()
    };
    // Compressed files are looked at too, also those of its subagents.
    let _unpacks = codex_rollout::Unpacking::into(&unpacked_dir(db));
    let brought = bring_up_or_hold(conv, db, id, state.clone(), want).await;
    let Ok(Brought {
        is_whole: true,
        files,
        ..
    }) = brought
    else {
        return false;
    };
    let told = match state {
        Some(state) => state,
        None => {
            let Some(row) = history_row(db, id).await else {
                return true;
            };
            let (db, mut state) = (db.clone(), state_of(&row));
            let id = id.to_owned();
            let subagents = tokio::task::spawn_blocking(move || db.subagents_of(&id));
            let Ok(Ok(subagents)) = subagents.await else {
                return false;
            };
            state.subagents = subagents;
            state
        }
    };
    let adapter = session_adapter(&told);
    let children = adapter.children_of(&told).await;
    let (conv, id) = (conv.clone(), id.to_owned());
    let is_whole = tokio::task::spawn_blocking(move || {
        let others = conv.is_also_from(&id);
        import_children(&conv, adapter, &id, told.cwd.clone(), children, false).is_ok()
            && !adapter.is_shut(&told, &files, &others)
    });
    is_whole.await.unwrap_or(false)
}

/// [`bring_up_whole`] for a session that is being resumed. What of its chat
/// cannot be read now would come behind what is said from here on, so the chat
/// says that it is missing.
pub(crate) async fn bring_up_to_go_on(
    conv: &ConversationStore,
    db: &Db,
    (id, provider): (&str, &str),
    state: Option<SessionState>,
) {
    let want = Want {
        hold: true,
        goes_on: true,
        ..Want::default()
    };
    let missing = match bring_up_or_hold(conv, db, id, state, want).await {
        Ok(brought) if brought.is_found => return,
        // Should its file come back, it may have more than the chat.
        Ok(_) => None,
        Err(why) => {
            tracing::warn!(session = %id, %why, "a session goes on without all of its history");
            Some(format!("{MISSING}{why}"))
        }
    };
    if missing.is_some() || conv.has_saved(id) {
        let (conv, id, provider) = (conv.clone(), id.to_owned(), provider.to_owned());
        let said = tokio::task::spawn_blocking(move || {
            // Nobody runs it yet, and what is said in a chat that is not open
            // is not saved.
            let chat = conv.load_chat(&id);
            conv.open_chat(&id, &provider, None, chat);
            if let Some(missing) = missing {
                crate::providers::say(&conv, &id, missing);
            }
            let adapter = managed_adapter(&Provider::from(provider.as_str()));
            let file = adapter.and_then(|adapter| adapter.chat_file(false));
            if file.is_some_and(|file| file.names_turns()) {
                conv.lacks_some(&id);
            }
            conv.forget(&id);
        });
        let _ = said.await;
    }
}

async fn bring_up_or_hold(
    conv: &ConversationStore,
    db: &Db,
    id: &str,
    state: Option<SessionState>,
    want: Want,
) -> Result<Brought, String> {
    let somebodys = Brought {
        is_found: true,
        is_whole: false,
        files: Vec::new(),
    };
    if want.hold {
        conv.keeper().touch(id);
    }
    if conv.is_deleting(id) {
        return Ok(somebodys);
    }
    // A terminal's chat is read from its transcript a moment after that is
    // written. While the agent is at work there is always more to come.
    let mode = state.as_ref().map(|state| state.mode);
    let wait = match mode {
        Some(SessionMode::Responding) => Duration::ZERO,
        Some(SessionMode::Stopped) => LAST_ROWS,
        _ => NEW_ROWS,
    };
    if conv.is_driven(id) && !wait.is_zero() {
        conv.until_read(id, wait).await;
    }
    if conv.is_driven(id) {
        return Ok(somebodys);
    }
    // Nothing more to look up for the usual one: a file that did not grow.
    let usual = state
        .as_ref()
        .filter(|_| !want.lets_go && conv.has_saved(id));
    let paths = match usual {
        Some(state) => session_adapter(state).transcripts(state).await,
        None => Vec::new(),
    };
    if !paths.is_empty() {
        let (conv, key) = (conv.clone(), id.to_owned());
        let current = codex_rollout::blocking(move || {
            let current = conv.is_up_to_all(&key, &paths);
            if current {
                conv.note_read(&key, &paths);
            }
            current
        });
        if current.await.unwrap_or(false) {
            return Ok(Brought {
                is_found: true,
                is_whole: true,
                files: Vec::new(),
            });
        }
    }
    let row = history_row(db, id).await;
    // A look through every project folder is for the one chance to get it.
    let is_new = !conv.has_saved(id) && conv.import_note(id) != Some(ImportNote::Gone);
    let everywhere = is_new || want.lets_go;
    let into = unpack_into(conv, db, id).or_else(|| want.lets_go.then(|| unpacked_dir(db)));
    let Some(files) = files_of(id, state, row, everywhere, into).await else {
        return Ok(Brought {
            is_found: false,
            is_whole: true,
            files: Vec::new(),
        });
    };
    let (is_shut, all) = (files.is_shut, files.all.clone());
    let is_read = import(conv, db, id, files, (false, want)).await?;
    // Who reads it along may have opened it meanwhile.
    if conv.is_driven(id) && !wait.is_zero() {
        conv.until_read(id, wait).await;
    }
    Ok(Brought {
        is_found: !all.is_empty(),
        is_whole: is_read && !is_shut,
        files: all,
    })
}

/// The session `id` as History has it, for one that no longer runs.
pub(crate) async fn ended(db: &Db, id: &str) -> Option<SessionState> {
    history_row(db, id).await.as_ref().map(state_of)
}

async fn history_row(db: &Db, id: &str) -> Option<HistoryRow> {
    let (db, id) = (db.clone(), id.to_owned());
    tokio::task::spawn_blocking(move || db.history_row(&id).ok().flatten())
        .await
        .ok()
        .flatten()
}

/// Where compressed files of `id` are unpacked, if its chat needs them: one
/// that has it all lost nothing when its own was compressed.
fn unpack_into(conv: &ConversationStore, db: &Db, id: &str) -> Option<PathBuf> {
    let is_whole = conv.has_saved(id) && !conv.is_part(id) && !conv.may_lack(id);
    (!is_whole).then(|| unpacked_dir(db))
}

fn unpacked_dir(db: &Db) -> PathBuf {
    db.transcript_copies_dir().join("unpacked")
}

/// `None` for a session whose chat is not read from a file.
async fn files_of(
    id: &str,
    state: Option<SessionState>,
    row: Option<HistoryRow>,
    everywhere: bool,
    unpack_into: Option<PathBuf>,
) -> Option<Files> {
    let used = state
        .as_ref()
        .is_some_and(|state| state.user_prompts > 0 || state.tool_calls > 0)
        || row.as_ref().is_some_and(HistoryRow::was_used);
    let mut probe = match (state, &row) {
        (Some(state), _) => state,
        (None, Some(row)) => state_of(row),
        (None, None) => return None,
    };
    let adapter = adapter_for(&probe.provider, &probe.transport);
    adapter.chat_file(false)?;
    let unpacks = unpack_into.and_then(|dir| adapter.unpacks(&dir));
    // An earlier engine may have copied another session's.
    let copy = row.as_ref().and_then(|row| {
        let copy = row.copy.as_ref()?;
        let of = transcript_id(&copy.original)?;
        let own = row.earlier_transcripts.iter().chain(&row.transcript_path);
        let mut own = own.filter_map(|path| transcript_id(path)).chain([id]);
        own.any(|own| own == of).then_some(copy)
    });
    let recorded = [
        probe.transcript_path.take(),
        row.as_ref().and_then(|row| row.transcript_path.clone()),
        copy.map(|copy| copy.original.clone()),
    ];
    let mut earlier = std::mem::take(&mut probe.earlier_transcripts);
    earlier.extend(row.iter().flat_map(|row| row.earlier_transcripts.clone()));
    let was_at = recorded.iter().flatten().next().map(PathBuf::from);
    allow_account(probe.config_root.as_deref());
    let known: Vec<String> = recorded.iter().flatten().chain(&earlier).cloned().collect();
    let is_claude = probe.provider.is_claude();
    let looks = tokio::task::spawn_blocking(move || {
        let mut is_shut = false;
        // Newest last, each conversation once.
        let mut moved = crate::session::state::all_but(known, None);
        moved.retain(|path| {
            let path = Path::new(path);
            let is_there = path.is_file();
            is_shut |= crate::session::transcript::cannot_be_read(path)
                || is_claude && is_there && !crate::session::transcript::path_is_allowed(path);
            is_claude && !is_there
        });
        (is_shut, moved)
    });
    let (is_shut, moved) = looks.await.ok()?;
    let mut main = None;
    for path in recorded.into_iter().flatten() {
        probe.transcript_path = Some(path);
        if let Some(path) = adapter.source_transcript(&probe).await {
            if is_file(&path).await {
                main = Some(path);
                break;
            }
        }
    }
    let mut all = Vec::new();
    let known = main.as_ref().or(was_at.as_ref());
    let now = known.and_then(|path| path.to_str());
    for path in crate::session::state::all_but(earlier, now) {
        let path = PathBuf::from(path);
        if crate::session::transcript::path_is_allowed(&path) && is_file(&path).await {
            all.push(path);
        }
    }
    if everywhere {
        // Each by its conversation, as a session may have had several.
        let id = probe.session_id.clone();
        probe.transcript_path = None;
        for path in &moved {
            let Some(conversation) = transcript_id(path) else {
                continue;
            };
            let has_it = |path: &PathBuf| path.file_stem().is_some_and(|it| it == conversation);
            if all.iter().chain(&main).any(has_it) {
                continue;
            }
            probe.session_id = conversation.to_owned();
            all.extend(adapter.find_transcript(&probe, true).await);
        }
        probe.session_id = id;
    }
    if main.is_none() && all.is_empty() {
        // Not recorded, or moved: with its folder, or to another account's.
        probe.transcript_path = None;
        main = adapter.find_transcript(&probe, everywhere).await;
    }
    let mut problem = None;
    if main.is_none() {
        let unpacks = unpacks.as_ref();
        problem = unpacks.and_then(|unpacks| unpacks.problem(id, was_at.as_deref()));
        // That conversation's own file may have been found elsewhere.
        let is_of = |path: &PathBuf, copy: &str| path.file_stem() == Path::new(copy).file_stem();
        let copy = copy.filter(|copy| !all.iter().any(|path| is_of(path, &copy.original)));
        let copy = copy.map(|copy| PathBuf::from(&copy.copy));
        main = match copy {
            Some(copy) if is_file(&copy).await => Some(copy),
            _ => None,
        };
    }
    all.extend(main);
    if all.len() > 1 {
        let sorted = tokio::task::spawn_blocking(move || {
            by_last_words(&mut all);
            all
        });
        all = sorted.await.ok()?;
    }
    Some(Files {
        adapter,
        cwd: probe.cwd,
        provider: probe.provider,
        all,
        used,
        unpacks,
        problem,
        is_shut,
    })
}

/// The transcripts of the account at `config_root` may be read: who registered
/// it as it was launched may have been an earlier engine.
pub(crate) fn allow_account(config_root: Option<&str>) {
    if let Some(root) = config_root.map(str::trim).filter(|root| !root.is_empty()) {
        crate::session::transcript::allow_root(Path::new(root).join("projects"));
    }
}

/// Where the file of `state`'s session that was at `path` is now (blocking).
pub(crate) fn find_again(state: &SessionState, path: &str) -> Option<String> {
    let is_there = || Path::new(path).is_file();
    if !state.provider.is_claude() {
        return is_there().then(|| path.to_owned());
    }
    allow_account(state.config_root.as_deref());
    if crate::session::transcript::path_is_allowed(Path::new(path)) && is_there() {
        return Some(path.to_owned());
    }
    // By the conversation's id under the accounts that are here.
    let mut state = state.clone();
    state.session_id = transcript_id(path)?.to_owned();
    let find = crate::session::claude_subagents::discover_parent(&state);
    tokio::runtime::Handle::current().block_on(find)
}

/// The stopped session that `row` of History is about.
pub(crate) fn state_of(row: &HistoryRow) -> SessionState {
    let cwd = (!row.cwd.is_empty()).then(|| row.cwd.clone());
    let mut state = SessionState::new(row.id.clone(), cwd);
    state.provider = Provider::from(row.provider());
    state.transport = Transport::from(row.transport());
    state.config_root = row.config_root.clone();
    state.earlier_transcripts = row.earlier_transcripts.clone();
    state.transcript_path = row.transcript_path.clone();
    state.mode = SessionMode::Stopped;
    state
}

async fn is_file(path: &Path) -> bool {
    tokio::fs::metadata(path)
        .await
        .is_ok_and(|meta| meta.is_file())
}

async fn import(
    conv: &ConversationStore,
    db: &Db,
    id: &str,
    files: Files,
    (slowly, want): (bool, Want),
) -> Result<bool, String> {
    if files.all.is_empty() {
        if let Some(why) = files.problem {
            note(conv, id, Some(ImportNote::Failed(why.clone()))).await;
            return Err(why);
        }
        if (!conv.has_saved(id) || conv.is_part(id)) && files.used {
            note(conv, id, Some(ImportNote::Gone)).await;
        }
        return Ok(true);
    }
    let mut children = Vec::new();
    for path in &files.all {
        children.extend(files.adapter.child_chat_files(path).await);
    }
    let (owner, db, key) = (conv.clone(), db.clone(), id.to_owned());
    let (adapter, provider, cwd) = (files.adapter, files.provider, files.cwd);
    // What it goes on from can be compressed, though its own file is not.
    let _unpacks = files
        .unpacks
        .or_else(|| adapter.unpacks(&unpacked_dir(&db)));
    let paths = files.all;
    let result = tokio::task::spawn_blocking(move || {
        let mut history = History {
            preambles: db.launch_preambles(&key),
            decisions: db.decisions(&key),
            cwd: cwd.clone(),
            slowly,
            hold: want.hold,
            goes_on: want.goes_on,
            there: StillThere::of(paths.clone()),
            more: true,
        };
        let reader = || adapter.chat_file(false).expect("asked above");
        let (mut done, mut all_done) = (Imported::Not, true);
        for (ix, path) in paths.iter().enumerate() {
            history.more = ix + 1 < paths.len();
            done = owner.import_chat(&key, provider.as_str(), path, reader, &history)?;
            all_done &= done == Imported::Whole;
        }
        owner.note_read(&key, &paths);
        let children = import_children(&owner, adapter, &key, cwd, children, slowly);
        anyhow::Ok((done, children, all_done))
    });
    let result = match result.await {
        Ok(result) => result.map_err(|err| format!("{err:#}")),
        Err(err) => Err(err.to_string()),
    };
    match result {
        Ok((Imported::Not, ..)) => Ok(false),
        Ok((Imported::Whole, children, all_done)) => {
            let is_empty = !conv.has_saved(id) && !conv.has_conversation(id);
            let empty = is_empty.then_some(ImportNote::Empty);
            // Its own chat is saved all the same.
            let noted = children.err().map(ImportNote::ChildFailed);
            let is_whole = all_done && noted.is_none();
            note(conv, id, noted.or(empty)).await;
            Ok(is_whole)
        }
        Err(why) => {
            tracing::warn!(session = %id, %why, "a chat could not be read from its transcript");
            note(conv, id, Some(ImportNote::Failed(why.clone()))).await;
            Err(why)
        }
    }
}

/// Bring the chats of the subagents of `id` up to their files (blocking), or
/// say why one of them is not.
fn import_children(
    conv: &ConversationStore,
    adapter: &dyn ProviderAdapter,
    id: &str,
    cwd: Option<String>,
    children: Vec<(String, PathBuf)>,
    slowly: bool,
) -> Result<(), String> {
    let history = History {
        cwd,
        slowly,
        ..History::default()
    };
    if adapter.chat_file(true).is_none() {
        return Ok(());
    }
    let mut result = Ok(());
    let reader = || adapter.chat_file(true).expect("asked above");
    for (agent, path) in children {
        let (key, provider) = (child_chat(id, &agent), adapter.provider());
        // One that cannot be read holds up no other, nor its parent.
        if let Err(err) = conv.import_chat(&key, provider.as_str(), &path, reader, &history) {
            tracing::warn!(session = %id, %agent, ?err, "a subagent's chat could not be saved");
            result = Err(format!("the chat of its subagent {agent}: {err:#}"));
        }
    }
    result
}

async fn note(conv: &ConversationStore, id: &str, note: Option<ImportNote>) {
    if conv.import_note(id) == note {
        return;
    }
    let (conv, id) = (conv.clone(), id.to_owned());
    let _ = tokio::task::spawn_blocking(move || conv.note_import(&id, note)).await;
}

/// Begin the chat of the fork `id` with what it continues (blocking).
/// `resume_at`: the record of the source's file its own begins after.
pub(crate) fn start_forked(
    conv: &ConversationStore,
    db: &Db,
    (id, provider): (&str, &Provider),
    history: &ForkedChat,
    resume_at: Option<&str>,
) -> Result<(), String> {
    // A copy that was never written is made again, with its chat as it is.
    if conv.has_saved(id) {
        return Ok(());
    }
    let done = match history {
        ForkedChat::Of { source, before } => {
            conv.copy_chat(source, id, before.as_deref(), resume_at)
        }
        ForkedChat::File(path) => {
            let adapter = adapter_for(provider, &Transport::Stream);
            let reader = || adapter.chat_file(false).expect("only one with a file");
            let history = History {
                preambles: db.launch_preambles(id),
                ..History::default()
            };
            conv.import_chat(id, provider.as_str(), path, reader, &history)
                .map(|_| ())
        }
    };
    done.map_err(|err| format!("{err:#}"))
}

/// Bring the chat of one subagent up to its file. Its parent may run.
pub(crate) async fn bring_up_child(
    conv: &ConversationStore,
    state: &SessionState,
    agent_id: &str,
) -> Result<(), String> {
    let adapter = session_adapter(state);
    let children = adapter.children_of(state).await;
    let Some((_, path)) = children.into_iter().find(|(id, _)| id == agent_id) else {
        return Ok(());
    };
    let (conv, key) = (conv.clone(), child_chat(&state.session_id, agent_id));
    let provider = state.provider.clone();
    tokio::task::spawn_blocking(move || {
        let reader = || adapter.chat_file(true).expect("it has child chats");
        conv.import_chat(&key, provider.as_str(), &path, reader, &History::default())
    })
    .await
    .map_err(|err| err.to_string())?
    .map(|_| ())
    .map_err(|err| format!("{err:#}"))
}

/// Import all of History now, and again from time to time.
pub(crate) fn spawn(store: SessionStore, conv: ConversationStore, db: Db) {
    // An engine that was killed left what it had unpacked.
    let _ = std::fs::remove_dir_all(unpacked_dir(&db));
    tokio::spawn(async move {
        let _ = tokio::time::timeout(START_AFTER, conv.import_asked()).await;
        loop {
            conv.set_importing_all(true);
            pass(&store, &conv, &db).await;
            conv.set_importing_all(false);
            conv.keeper().set_brought_up();
            crate::memory::release_soon();
            let _ = tokio::time::timeout(AGAIN_AFTER, conv.import_asked()).await;
        }
    });
}

async fn pass(store: &SessionStore, conv: &ConversationStore, db: &Db) {
    // Without a file to save them in, there is nothing to do.
    if !conv.saves_chats() {
        return;
    }
    let started = Instant::now();
    let (mut before, mut looked_at) = (None, 0);
    loop {
        let (db_, at) = (db.clone(), before.take());
        let page = tokio::task::spawn_blocking(move || db_.history_rows(at.as_deref(), PAGE));
        let Ok(Ok((rows, next))) = page.await else {
            tracing::warn!("History could not be read for the import of its chats");
            return;
        };
        for row in rows {
            let id = row.id.clone();
            let state = store.get(&id);
            let adapter = adapter_for(
                &Provider::from(row.provider()),
                &Transport::from(row.transport()),
            );
            if conv.is_driven(&id) || adapter.chat_file(false).is_none() {
                // Its subagents' files are nobody else's to read.
                if let Some(state) = state {
                    bring_up_children(conv, &state, true).await;
                }
                continue;
            }
            if conv.is_deleting(&id) {
                continue;
            }
            let note = conv.import_note(&id);
            let everywhere = !conv.has_saved(&id) && note.is_none();
            if let Some(files) = files_of(
                &id,
                state,
                Some(row),
                everywhere,
                unpack_into(conv, db, &id),
            )
            .await
            {
                looked_at += 1;
                let _ = import(conv, db, &id, files, (true, Want::default())).await;
            }
            tokio::time::sleep(REST).await;
        }
        before = next;
        if before.is_none() {
            break;
        }
    }
    tracing::info!(
        looked_at,
        elapsed_ms = started.elapsed().as_millis() as u64,
        "the chats of History are up to their transcripts"
    );
}

/// Whether the saved chats have everything that is to be searched, as far as
/// that can be told at once. The chats used last are brought up to their files
/// first; an import of all goes on behind a search.
pub(crate) async fn is_ready_to_search(
    store: &SessionStore,
    conv: &ConversationStore,
    db: &Db,
) -> bool {
    if !conv.saves_chats() {
        return true;
    }
    let (store_, conv_, db_) = (store.clone(), conv.clone(), db.clone());
    // Goes on when nobody waits for it any more.
    let asked = Instant::now();
    let latest = tokio::spawn(async move {
        let looked = conv_.looked_for_search();
        let mut looked = looked.lock().await;
        // While this waited, somebody else's look had everything it needs.
        if looked.began.is_some_and(|at| at > asked) {
            return;
        }
        looked.began = Some(Instant::now());
        if { looked.at_latest }.is_some_and(|at| at.elapsed() < LOOKED_LATELY) {
            // Those that say something now.
            let running = store_.list_where(|state| state.mode != SessionMode::Stopped);
            let running = running.into_iter().map(|state| (state, true)).collect();
            bring_up_all(&conv_, &db_, running).await;
            return;
        }
        bring_up_latest(&store_, &conv_, &db_).await;
        looked.at_latest = Some(Instant::now());
    });
    let is_latest = tokio::time::timeout(SEARCH_WAIT, latest).await.is_ok();
    if !is_latest || (conv.all_imported().is_some() && !conv.importing_all()) {
        return is_latest;
    }
    // Which may have to look for the files of many.
    let status = tokio::time::timeout(SEARCH_WAIT, status(store, conv, db)).await;
    status.is_ok_and(|status| status["waiting"] == 0)
}

/// Bring the chats used last up to their files. The first import of them is
/// left to the one of all.
async fn bring_up_latest(store: &SessionStore, conv: &ConversationStore, db: &Db) {
    let db_ = db.clone();
    let latest = tokio::task::spawn_blocking(move || {
        let (mut latest, mut before) = (Vec::new(), None);
        while latest.len() < SEARCHED_NOW {
            let (rows, next) = db_.history_rows(before.as_deref(), PAGE)?;
            latest.extend(rows);
            before = next;
            if before.is_none() {
                break;
            }
        }
        anyhow::Ok(latest)
    });
    let Ok(Ok(latest)) = latest.await else { return };
    // What was said in a subagent's chat before is there since an import of all.
    let lately = time::OffsetDateTime::now_utc() - 2 * AGAIN_AFTER;
    let latest = latest.iter().take(SEARCHED_NOW).map(|row| {
        let state = store.get(&row.id).unwrap_or_else(|| state_of(row));
        (state, row.last_event_at >= lately.unix_timestamp())
    });
    bring_up_all(conv, db, latest.collect()).await;
}

/// Each with whether its subagents' chats are to be brought up as well.
async fn bring_up_all(conv: &ConversationStore, db: &Db, sessions: Vec<(SessionState, bool)>) {
    let all_read = conv.all_imported().is_some();
    let sessions = futures::stream::iter(sessions);
    let looks = sessions.for_each_concurrent(LOOKED_AT_ONCE, |(state, with_children)| {
        bring_up_one(conv, db, state, with_children, all_read)
    });
    codex_rollout::in_one_look(looks).await;
}

async fn bring_up_one(
    conv: &ConversationStore,
    db: &Db,
    state: SessionState,
    with_children: bool,
    all_read: bool,
) {
    let id = state.session_id.clone();
    if with_children {
        bring_up_children(conv, &state, false).await;
    }
    let adapter = session_adapter(&state);
    // Of one somebody runs, what is said is read along.
    if adapter.chat_file(false).is_none() || conv.is_driven(&id) {
        return;
    }
    let looked_at = match conv.import_note(&id) {
        // That would take as long, and fail, each time.
        Some(ImportNote::Failed(_)) => {
            let path = adapter.source_transcript(&state).await;
            let meta = tokio::fs::metadata(path.unwrap_or_default()).await;
            let stamp = meta.and_then(|meta| Ok((meta.len(), meta.modified()?)));
            if !conv.tries_again(&id, stamp.ok()) {
                return;
            }
            true
        }
        note => all_read || note.is_some(),
    };
    // Nothing was said in some when they were read.
    let has_more = looked_at && !conv.has_saved(&id) && {
        let path = adapter.source_transcript(&state).await;
        matches!(path, Some(path) if is_file(&path).await)
    };
    if has_more || conv.has_saved(&id) {
        let _ = bring_up(conv, db, &id, Some(state)).await;
    }
}

async fn bring_up_children(conv: &ConversationStore, state: &SessionState, slowly: bool) {
    let adapter = session_adapter(state);
    if adapter.chat_file(true).is_none() || conv.is_deleting(&state.session_id) {
        return;
    }
    let children = adapter.children_of(state).await;
    let (conv, id, cwd) = (conv.clone(), state.session_id.clone(), state.cwd.clone());
    let import = move || import_children(&conv, adapter, &id, cwd, children, slowly);
    let _ = tokio::task::spawn_blocking(import).await;
}

/// Sessions without a transcript that are named.
const NAMED: usize = 5;

/// How the import stands, over the sessions of History that have a file.
pub(crate) async fn status(store: &SessionStore, conv: &ConversationStore, db: &Db) -> Value {
    let owner = conv;
    let (store, conv, db) = (store.clone(), conv.clone(), db.clone());
    let counted = tokio::task::spawn_blocking(move || {
        let (mut saved, mut waiting, mut unknown) = (0, 0, Vec::new());
        let (mut gone, mut failed) = (Vec::new(), Vec::new());
        let mut before = None;
        loop {
            let (rows, next) = db.history_rows(before.as_deref(), PAGE)?;
            for row in rows {
                let adapter = adapter_for(
                    &Provider::from(row.provider()),
                    &Transport::from(row.transport()),
                );
                if adapter.chat_file(false).is_none() {
                    continue;
                }
                let note = conv.import_note(&row.id);
                let is_saved = conv.has_saved(&row.id);
                let was_used = row.was_used();
                // Only a file says so of an old session that nobody counted for.
                let maybe = (!was_used && note.is_none()).then(|| row.clone());
                let title = row.title.or(row.first_prompt);
                let title = title.unwrap_or_else(|| day_of(&row.name, row.created_at));
                match note {
                    // One nothing was said in has no chat to wait for.
                    Some(ImportNote::Empty) if !was_used && !is_saved => {}
                    Some(ImportNote::Failed(why) | ImportNote::ChildFailed(why)) => {
                        failed.push((row.id, title, why));
                    }
                    _ if is_saved => saved += 1,
                    Some(ImportNote::Empty) => failed.push((row.id, title, EMPTY.to_owned())),
                    Some(ImportNote::Gone) => gone.push(title),
                    _ => {
                        let state = store.get(&row.id);
                        if state.is_none_or(|state| state.mode == SessionMode::Stopped) {
                            waiting += u64::from(was_used);
                            unknown.extend(maybe);
                        }
                    }
                }
            }
            before = next;
            if before.is_none() {
                break;
            }
        }
        anyhow::Ok((saved, waiting, unknown, gone, failed))
    });
    let (saved, mut waiting, unknown, gone, failed) = match counted.await {
        Ok(Ok(counted)) => counted,
        Ok(Err(err)) => return json!({ "problem": format!("{err:#}") }),
        Err(err) => return json!({ "problem": err.to_string() }),
    };
    for row in unknown {
        let id = row.id.clone();
        let files = files_of(&id, None, Some(row), false, None).await;
        waiting += u64::from(files.is_some_and(|files| !files.all.is_empty()));
    }
    let failed = failed
        .into_iter()
        .map(|(id, title, why)| json!({ "session_id": id, "title": title, "why": why }));
    json!({
        "running": owner.importing_all(),
        "saved": saved,
        "gone": gone.len(),
        "gone_titles": &gone[..gone.len().min(NAMED)],
        "waiting": waiting,
        "failed": failed.collect::<Vec<_>>(),
        "problem": owner.chats_problem(),
    })
}

/// What a session is called that nothing else tells apart from its project's
/// others.
fn day_of(name: &str, unix: i64) -> String {
    match time::OffsetDateTime::from_unix_timestamp(unix) {
        Ok(at) if unix > 0 => format!("{name} of {}", at.date()),
        _ => name.to_owned(),
    }
}

/// `GET /chats/import`: how far the chats of earlier sessions are saved:
/// `{running, saved, gone, gone_titles, waiting, failed: [{session_id, title,
/// why}], problem}`. `gone` have no transcript left, nor a copy of ours; the
/// newest of them are named.
pub(super) async fn get_status(
    State(store): State<SessionStore>,
    State(conv): State<ConversationStore>,
    State(db): State<Db>,
) -> Response {
    Json(status(&store, &conv, &db).await).into_response()
}

/// `POST /chats/import`: look through History again now, also for what failed
/// or was gone. Answers like the GET.
pub(super) async fn post_start(
    State(store): State<SessionStore>,
    State(conv): State<ConversationStore>,
    State(db): State<Db>,
) -> Response {
    if !conv.saves_chats() {
        let why = conv.chats_problem().unwrap_or_default();
        return (StatusCode::SERVICE_UNAVAILABLE, why).into_response();
    }
    let owner = conv.clone();
    let _ = tokio::task::spawn_blocking(move || owner.clear_import_notes()).await;
    // It begins in a moment.
    conv.set_importing_all(true);
    conv.ask_for_import();
    Json(status(&store, &conv, &db).await).into_response()
}
