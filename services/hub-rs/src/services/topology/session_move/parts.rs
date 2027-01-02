//! The two parts a hub can play in a move: the source, whose folder is only
//! read, and the target, where a new worktree and a new session are made.
//!
//! The hub that drives a move calls these here, or on a linked hub as
//! `moves.*`. Every call may be repeated: it first looks up in the journal
//! what was done before and answers that, so a lost answer costs nothing. A
//! slow one goes on by itself and is asked for again until it is done.
use super::{
    super::remote_dispatch::{Capabilities, Directory, now},
    DATA_FILE, Look, MAX_BYTES, Manifest, MoveError, Names, NotSent, Released, builds_on, discard,
    fingerprint, have,
    host::{Activity, BRIEF_MAX, Brief, Host, Launch, Session, Started, Told},
    journal::{
        Arrived, Elsewhere, Marks, Packed, Source, Store, Target, expired, keep_newest, lock,
    },
    look, pack, traces, unpack,
};
use crate::{
    federation::Routes,
    services::{
        platform::{atomic_bytes, blocking, paths},
        scheduling::work_queue::project_links::same_path,
        workspace::worktrees::main_checkout,
    },
};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use futures_util::FutureExt;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{Read, Seek, SeekFrom, Write},
    panic::AssertUnwindSafe,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{sync::watch, task::JoinSet};
use workspacer_kernel::methods;
use workspacer_kernel::user_request::{MOVED_END, MOVED_LEAD, MOVED_NOTES};

/// The most content one `moves.read` or `moves.write` carries.
pub(super) const CHUNK: usize = 1024 * 1024;
/// The largest manifest: one message must hold it with room to spare.
const MANIFEST_MAX: usize = 16 * 1024 * 1024;
/// Open moves one credential may have here in one part, and everyone.
const OPEN_EACH: usize = 4;
const OPEN_ALL: usize = 8;
/// What the unfinished uploads may take together.
const UPLOADS_MAX: u64 = 3 * MAX_BYTES;
/// How long a call waits for a step before it answers that it goes on.
const PATIENCE: Duration = Duration::from_secs(10);
/// How long an answer nobody fetched is kept.
const ANSWER_KEPT: Duration = Duration::from_secs(60);
const STEPS_MAX: usize = 32;
/// How long the source may still work after it wrote its brief.
const SETTLE: Duration = Duration::from_secs(120);
/// A source another machine opened and left counts as abandoned after this.
const ABANDONED_MS: i64 = 60 * 60 * 1000;
/// How often reading says that the move goes on.
const TOUCH_MS: i64 = 10 * 60 * 1000;

const MANIFEST: &str = "manifest.json";
const BRIEF: &str = "brief.md";
/// On the target: what the new agent is told first.
const NOTES: &str = "notes.md";

/// Who calls: this hub's user, or a linked hub.
#[derive(Clone, Debug)]
pub(super) struct Who {
    /// Its credential's fingerprint; empty for the user here.
    pub owner: String,
    /// The link to its hub, if this hub has one.
    pub hub: Option<String>,
}

impl Who {
    pub fn here() -> Self {
        Self {
            owner: String::new(),
            hub: None,
        }
    }
}

/// What a part method answers. A refusal is an answer: the caller knows then
/// that the other side decided, and did not just stop talking.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Answer {
    Done(Value),
    /// It goes on; ask again.
    Working,
    Refused(String),
}

type Step = watch::Receiver<Option<(Instant, Answer)>>;

pub(super) struct Parts {
    pub host: Arc<dyn Host>,
    pub store: Store,
    marks: Arc<Marks>,
    routes: Routes,
    steps: Mutex<HashMap<String, Step>>,
    /// One move does one thing at a time in each part.
    turns: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    pub tasks: Mutex<JoinSet<()>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LookAt {
    session_id: String,
    /// What the project there has. With it the answer only says whether the
    /// session's work can be built on that.
    #[serde(default)]
    have: Option<Vec<String>>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WriteBrief {
    move_id: String,
    session_id: String,
    #[serde(default)]
    kind: Brief,
    /// What was packed. With it the move has to be open here still, and
    /// packed as that; only without it does this open one.
    #[serde(default)]
    digest: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PackIt {
    move_id: String,
    session_id: String,
    have: Vec<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadAt {
    move_id: String,
    offset: u64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Release {
    move_id: String,
    #[serde(default)]
    to: Option<String>,
    session_id: String,
    digest: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Only {
    move_id: String,
}
#[derive(Deserialize)]
struct In {
    project: PathBuf,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receive {
    move_id: String,
    project: PathBuf,
    /// The session it continues, on the caller's side.
    session_id: String,
    #[serde(default)]
    from: Option<String>,
    manifest: Value,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WriteAt {
    move_id: String,
    offset: u64,
    data: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Start {
    move_id: String,
    #[serde(default)]
    brief: String,
    /// Without it nothing starts: whether the session did is all that is asked.
    #[serde(default)]
    launch: Option<Launch>,
}

/// What the check says of the source.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Seen {
    pub folder: String,
    /// The project's main folder, and its normalized `origin`.
    pub project: String,
    pub remote: Option<String>,
    pub launch: Launch,
    pub background_tasks: u64,
    #[serde(flatten)]
    pub look: Look,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Landed {
    pub folder: PathBuf,
    /// Whether the session's own folder is not there, and this one stands in.
    #[serde(default)]
    pub subfolder_missing: bool,
    pub branch: String,
    pub digest: String,
    pub executable_bits_lost: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Begun {
    pub session_id: String,
    /// Why the project's setup commands failed; empty when they did not.
    #[serde(default)]
    pub setup_failed: String,
    /// Where its notes are, when it is not certain that it got them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes_file: Option<PathBuf>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct Discarded {
    /// The session that did start: nothing was removed.
    #[serde(flatten)]
    pub begun: Option<Begun>,
    /// The folder that was left because somebody has used it.
    pub kept: Option<PathBuf>,
}

fn parse<T: DeserializeOwned>(params: Value) -> Result<T> {
    serde_json::from_value(params).context("This call is not valid.")
}

fn check_id(id: &str) -> Result<()> {
    let fresh = uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id);
    ensure!(fresh, MoveError::BadMoveId);
    Ok(())
}

/// Text from another machine, for a row or a launch.
pub(super) fn plain(text: &str, max: usize) -> Result<()> {
    ensure!(
        text.len() <= max && !text.chars().any(char::is_control),
        "A name in this call is not valid."
    );
    Ok(())
}

fn ready(session: &Session) -> Result<()> {
    match session.activity {
        Activity::Idle => Ok(()),
        Activity::Working => bail!(
            "The agent is in the middle of a turn. Wait until it is done, or stop it, and try again."
        ),
        Activity::Approval => {
            bail!("The agent waits for a permission. Answer it first, and try again.")
        }
        Activity::Question => bail!("The agent asked a question. Answer it first, and try again."),
    }
}

const GONE: &str = "This move is not known here any more. Cancel it and start again.";

impl Parts {
    pub fn open(
        host: Arc<dyn Host>,
        directory: &Path,
        marks: Arc<Marks>,
        routes: Routes,
    ) -> Result<Arc<Self>> {
        let store = Store::open(directory)?;
        store.sweep();
        marks.load(&store);
        Ok(Arc::new(Self {
            host,
            store,
            marks,
            routes,
            steps: Mutex::default(),
            turns: Mutex::default(),
            tasks: Mutex::default(),
        }))
    }

    /// Call part method `method` for `who`.
    pub async fn answer(self: &Arc<Self>, who: &Who, method: &str, params: Value) -> Answer {
        let named = ["moveId", "sessionId", "project"].map(|key| params[key].as_str());
        let named = named.into_iter().flatten().next().unwrap_or("");
        // The two questions `moves.look` takes have different answers,
        // and the second one another for each project it is asked about.
        let of = match &params["have"] {
            Value::Null => String::new(),
            have => {
                let mut hasher = std::hash::DefaultHasher::new();
                std::hash::Hash::hash(&have.to_string(), &mut hasher);
                format!(" have {:x}", std::hash::Hasher::finish(&hasher))
            }
        };
        let key = format!("{} {method} {named}{of}", who.owner);
        let (parts, who) = (self.clone(), who.clone());
        let slow = async move |work: std::pin::Pin<
            Box<dyn Future<Output = Result<Value>> + Send>,
        >| { self.step(key, work).await };
        match method {
            methods::MOVES_LOOK => {
                slow(Box::pin(async move { parts.look(parse(params)?).await })).await
            }
            methods::MOVES_BRIEF => {
                slow(Box::pin(
                    async move { parts.brief(who, parse(params)?).await },
                ))
                .await
            }
            methods::MOVES_PACK => {
                slow(Box::pin(
                    async move { parts.pack(who, parse(params)?).await },
                ))
                .await
            }
            methods::MOVES_RELEASE => {
                slow(Box::pin(
                    async move { parts.release(who, parse(params)?).await },
                ))
                .await
            }
            methods::MOVES_DROP => {
                slow(Box::pin(
                    async move { parts.drop_it(who, parse(params)?).await },
                ))
                .await
            }
            methods::MOVES_FOLDERS => slow(Box::pin(async move { parts.folders().await })).await,
            methods::MOVES_HAVE => {
                slow(Box::pin(async move { parts.have(parse(params)?).await })).await
            }
            methods::MOVES_UNPACK => {
                slow(Box::pin(
                    async move { parts.unpack(who, parse(params)?).await },
                ))
                .await
            }
            methods::MOVES_START => {
                slow(Box::pin(
                    async move { parts.start(who, parse(params)?).await },
                ))
                .await
            }
            methods::MOVES_DISCARD => {
                slow(Box::pin(
                    async move { parts.discard(who, parse(params)?).await },
                ))
                .await
            }
            // Quick, and different each time.
            _ => {
                let done = async move {
                    match method {
                        methods::MOVES_READ => parts.read(&who, parse(params)?),
                        methods::MOVES_RECEIVE => parts.receive(who, parse(params)?).await,
                        methods::MOVES_WRITE => parts.write(&who, parse(params)?).await,
                        _ => bail!("There is no {method}."),
                    }
                };
                settled(done.await)
            }
        }
    }

    /// Run `work`, unless it runs already, and wait a while for its answer.
    /// It goes on when the caller goes away.
    async fn step(
        self: &Arc<Self>,
        key: String,
        work: impl Future<Output = Result<Value>> + Send + 'static,
    ) -> Answer {
        let mut step = {
            let mut steps = lock(&self.steps);
            steps.retain(|_, step| {
                step.borrow()
                    .as_ref()
                    .is_none_or(|(at, _)| at.elapsed() < ANSWER_KEPT)
            });
            match steps.get(&key) {
                Some(step) => step.clone(),
                None if steps.len() >= STEPS_MAX => {
                    return Answer::Refused("Too many moves are going on here. Try later.".into());
                }
                None => {
                    let (done, step) = watch::channel(None);
                    steps.insert(key.clone(), step.clone());
                    let mut tasks = lock(&self.tasks);
                    while tasks.try_join_next().is_some() {}
                    tasks.spawn(async move {
                        let result = AssertUnwindSafe(work).catch_unwind().await;
                        let result = result.unwrap_or_else(|_| {
                            Err(anyhow::anyhow!("Something went wrong in Workspacer."))
                        });
                        done.send_replace(Some((Instant::now(), settled(result))));
                    });
                    step
                }
            }
        };
        let answer = match tokio::time::timeout(PATIENCE, step.wait_for(Option::is_some)).await {
            Err(_) => return Answer::Working,
            Ok(Ok(answer)) => answer.as_ref().map(|(_, answer)| answer.clone()),
            Ok(Err(_)) => None,
        };
        lock(&self.steps).remove(&key);
        answer.unwrap_or_else(|| Answer::Refused("Workspacer is closing.".into()))
    }

    async fn turn(&self, part: &str, id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let turn = {
            let mut turns = lock(&self.turns);
            turns.retain(|_, turn| Arc::strong_count(turn) > 1);
            turns.entry(format!("{part} {id}")).or_default().clone()
        };
        turn.lock_owned().await
    }

    fn other_hub(&self, who: &Who, told: Option<String>) -> Option<String> {
        if who.owner.is_empty() {
            told
        } else {
            who.hub.clone()
        }
    }

    /// Which link a federated caller's credential belongs to, if one does.
    pub fn link_of(&self, credential: &str) -> Option<String> {
        self.routes.peer_presenting(credential)
    }

    // The source.

    async fn look(&self, params: LookAt) -> Result<Value> {
        let mut session = self.host.session(&params.session_id)?;
        ready(&session)?;
        let label = session.launch.label.chars().take(200);
        session.launch.label = label
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        if let Some(have) = &params.have {
            builds_on(&session.folder, have).await?;
            return Ok(json!({}));
        }
        let look = look(&session.folder).await?;
        let project = main_checkout(&look.root).unwrap_or_else(|| look.root.clone());
        let project = paths::git_argument(&project)?;
        Ok(json!(Seen {
            folder: paths::git_argument(&session.folder)?,
            remote: super::super::remote_dispatch::readiness::origin_remote(&project).await,
            project,
            launch: session.launch,
            background_tasks: session.background_tasks,
            look,
        }))
    }

    fn source_row(&self, who: &Who, id: &str) -> Result<Source> {
        let row = self.store.source.get(id).filter(|r| r.owner == who.owner);
        row.context(GONE)
    }

    /// The row of a move that goes on, for the session it was opened with.
    fn ongoing(&self, who: &Who, id: &str, session: &str) -> Result<Source> {
        self.store.source.change(|rows| {
            let row = rows.get_mut(id).filter(|row| {
                row.owner == who.owner && row.session_id == session && row.released.is_none()
            });
            let row = row.context(GONE)?;
            row.at = now();
            Ok(row.clone())
        })
    }

    /// The row of move `id`, opened if this is its first call. Only the first
    /// step may do this: what was packed for a row that is gone is not known
    /// here any more.
    fn open_source(&self, who: &Who, id: &str, session: &str) -> Result<Source> {
        check_id(id)?;
        plain(session, 200)?;
        if self.store.source.get(id).is_some() {
            return self.ongoing(who, id, session);
        }
        let mut replaced = Vec::new();
        let row = self.store.source.change(|rows| {
            ensure!(!rows.contains_key(id), GONE);
            let open = |row: &&Source| row.released.is_none();
            // One caller has one open move of a session, so an earlier one
            // of its own is over: it could not say so.
            let mut other = false;
            for row in rows
                .values()
                .filter(open)
                .filter(|r| r.session_id == session)
            {
                if row.owner == who.owner || now() - row.at > ABANDONED_MS {
                    replaced.push(row.id.clone());
                } else {
                    other = true;
                }
            }
            ensure!(!other, "This session is already being moved.");
            for id in &replaced {
                rows.remove(id);
            }
            within_limits(rows.values().filter(open).map(|r| &r.owner), &who.owner)?;
            let row = Source {
                id: id.to_owned(),
                owner: who.owner.clone(),
                session_id: session.to_owned(),
                at: now(),
                packed: None,
                released: None,
            };
            rows.insert(id.to_owned(), row.clone());
            Ok(row)
        })?;
        for id in replaced {
            self.store.remove_data("source", &id)?;
        }
        Ok(row)
    }

    async fn brief(&self, who: Who, params: WriteBrief) -> Result<Value> {
        let _turn = self.turn("source", &params.move_id).await;
        let row = match &params.digest {
            None => self.open_source(&who, &params.move_id, &params.session_id)?,
            Some(digest) => {
                let row = self.ongoing(&who, &params.move_id, &params.session_id)?;
                let same = row.packed.as_ref().is_some_and(|p| p.digest == *digest);
                ensure!(same, GONE);
                row
            }
        };
        let file = self.store.make_data("source", &row.id)?.join(BRIEF);
        if let Ok(text) = std::fs::read_to_string(&file) {
            return Ok(json!({"text": text}));
        }
        // Another turn now could change what was packed.
        ensure!(row.packed.is_none(), GONE);
        ready(&self.host.session(&row.session_id)?)?;
        let mut text = self.host.brief(&row.session_id, params.kind).await?;
        if text.len() > BRIEF_MAX {
            text.truncate(text.floor_char_boundary(BRIEF_MAX));
        }
        atomic_bytes(&file, text.as_bytes(), true)?;
        Ok(json!({"text": text}))
    }

    async fn pack(&self, who: Who, params: PackIt) -> Result<Value> {
        let _turn = self.turn("source", &params.move_id).await;
        let row = self.ongoing(&who, &params.move_id, &params.session_id)?;
        let data = self.store.make_data("source", &row.id)?;
        if let Some(packed) = &row.packed {
            ensure!(
                self.unchanged(&row, packed).await,
                "The session went on after its work was packed. Cancel this move and start again."
            );
            let manifest: Value = serde_json::from_slice(&std::fs::read(data.join(MANIFEST))?)?;
            return Ok(json!({"manifest": manifest}));
        }
        let patience = Instant::now() + SETTLE;
        let session = loop {
            let session = self.host.session(&row.session_id)?;
            // It says a last word after its brief.
            if session.activity != Activity::Working || Instant::now() > patience {
                break session;
            }
            if !data.join(BRIEF).exists() {
                break session;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        };
        ready(&session)?;
        let manifest = pack(&session.folder, &params.have, &data).await?;
        let after = self.host.session(&row.session_id)?;
        ready(&after)?;
        ensure!(after.turn == session.turn, MoveError::Changed);
        let bytes = serde_json::to_vec(&manifest)?;
        ensure!(
            bytes.len() <= MANIFEST_MAX,
            "Too many files changed in this folder to move them. Commit some of them first."
        );
        atomic_bytes(&data.join(MANIFEST), &bytes, true)?;
        self.store.source.change(|rows| {
            rows.get_mut(&row.id).context(GONE)?.packed = Some(Packed {
                folder: session.folder,
                digest: manifest.digest.clone(),
                turn: session.turn,
            });
            Ok(())
        })?;
        Ok(json!({"manifest": manifest}))
    }

    /// Whether the session and its folder are as they were when packed.
    async fn unchanged(&self, row: &Source, packed: &Packed) -> bool {
        let same = || {
            self.host.session(&row.session_id).is_ok_and(|session| {
                ready(&session).is_ok()
                    && session.turn == packed.turn
                    && session.folder == packed.folder
            })
        };
        same()
            && fingerprint(&packed.folder)
                .await
                .is_ok_and(|now| now.digest == packed.digest)
            && same()
    }

    fn read(&self, who: &Who, params: ReadAt) -> Result<Value> {
        let row = self.source_row(who, &params.move_id)?;
        ensure!(row.packed.is_some() && row.released.is_none(), GONE);
        if now() - row.at > TOUCH_MS {
            self.store.source.change(|rows| {
                rows.get_mut(&row.id).context(GONE)?.at = now();
                Ok(())
            })?;
        }
        let path = self.store.data("source", &row.id).join(DATA_FILE);
        blocking(|| {
            let mut file = std::fs::File::open(path)?;
            let size = file.metadata()?.len();
            ensure!(params.offset <= size, "This call is not valid.");
            file.seek(SeekFrom::Start(params.offset))?;
            let mut bytes = Vec::with_capacity(CHUNK);
            file.take(CHUNK as u64).read_to_end(&mut bytes)?;
            let next = params.offset + bytes.len() as u64;
            Ok(json!({"data": BASE64.encode(bytes), "next": next, "done": next == size}))
        })
    }

    /// The new session runs: mark this one, unless it went on meanwhile.
    async fn release(&self, who: Who, params: Release) -> Result<Value> {
        let _turn = self.turn("source", &params.move_id).await;
        // An answer, not a refusal: asking again would not change it.
        let known = |row: &Source| {
            let packed = row.packed.as_ref();
            row.released.is_some() || packed.is_some_and(|p| p.digest == params.digest)
        };
        let row = self.source_row(&who, &params.move_id).ok();
        let Some(row) = row.filter(known) else {
            return Ok(json!({"released": false, "changed": false, "unknown": true}));
        };
        let released = match row.released.clone() {
            Some(released) => released,
            None => {
                plain(&params.session_id, 200)?;
                let packed = row.packed.as_ref().context(GONE)?;
                let released = if self.unchanged(&row, packed).await {
                    Released::ContinuedOn(Elsewhere {
                        hub: self.other_hub(&who, params.to),
                        session_id: params.session_id,
                        at: now(),
                    })
                } else {
                    Released::Changed
                };
                let row = self.store.source.change(|rows| {
                    let row = rows.get_mut(&row.id).context(GONE)?;
                    row.released = Some(released.clone());
                    row.packed = None;
                    let row = row.clone();
                    keep_newest(rows, |r| r.released.is_some(), |r| r.at);
                    Ok(row)
                })?;
                self.marks.source(&row);
                released
            }
        };
        self.store.remove_data("source", &row.id)?;
        let changed = matches!(released, Released::Changed);
        Ok(json!({"released": !changed, "changed": changed}))
    }

    /// Forget a move that will not be finished. The folder is not touched.
    async fn drop_it(&self, who: Who, params: Only) -> Result<Value> {
        check_id(&params.move_id)?;
        let _turn = self.turn("source", &params.move_id).await;
        if let Ok(row) = self.source_row(&who, &params.move_id)
            && row.released.is_none()
        {
            self.store.source.change(|rows| {
                rows.remove(&row.id);
                Ok(())
            })?;
            self.store.remove_data("source", &row.id)?;
        }
        Ok(json!({}))
    }

    // The target.

    async fn folders(&self) -> Result<Value> {
        let Capabilities {
            providers, cwds, ..
        } = self.host.capabilities().await?;
        Ok(json!({"providers": providers, "projects": repositories(cwds)}))
    }

    /// `project`, if this hub offers it.
    async fn project(&self, project: &Path) -> Result<PathBuf> {
        let found = repositories(self.host.projects().await?)
            .into_iter()
            .find(|folder| folder.path.as_path() == project);
        let found = found.context("That folder is not one of the projects on that computer.")?;
        Ok(found.path.as_path().to_owned())
    }

    async fn have(&self, params: In) -> Result<Value> {
        let project = self.project(&params.project).await?;
        Ok(json!({"ids": have(&project).await?}))
    }

    fn target_row(&self, who: &Who, id: &str) -> Result<Target> {
        let row = self.store.target.get(id).filter(|r| r.owner == who.owner);
        row.context(GONE)
    }

    /// How much of the data file is here.
    async fn receive(&self, who: Who, params: Receive) -> Result<Value> {
        let id = params.move_id.as_str();
        check_id(id)?;
        plain(&params.session_id, 200)?;
        let _turn = self.turn("target", id).await;
        let bytes = serde_json::to_vec(&params.manifest)?;
        ensure!(bytes.len() <= MANIFEST_MAX, "This call is not valid.");
        let manifest: Manifest = parse(params.manifest)?;
        if let Some(row) = self.store.target.get(id) {
            ensure!(row.owner == who.owner, GONE);
            ensure!(
                row.digest == manifest.digest
                    && row.size == manifest.data.size
                    && row.project == params.project,
                MoveError::DifferentMove
            );
            let offset = match row.arrived {
                Some(_) => row.size,
                None => self.received(&row)?,
            };
            self.store.target.change(|rows| {
                rows.get_mut(id).context(GONE)?.at = now();
                Ok(())
            })?;
            return Ok(json!({"offset": offset}));
        }
        if manifest.data.size > MAX_BYTES {
            bail!(MoveError::TooLarge {
                bytes: manifest.data.size,
                limit: MAX_BYTES,
            });
        }
        let project = self.project(&params.project).await?;
        let data = self.store.make_data("target", id)?;
        atomic_bytes(&data.join(MANIFEST), &bytes, true)?;
        let row = Target {
            id: id.to_owned(),
            owner: who.owner.clone(),
            at: now(),
            project,
            digest: manifest.digest,
            size: manifest.data.size,
            from: Elsewhere {
                hub: self.other_hub(&who, params.from),
                session_id: params.session_id,
                at: now(),
            },
            arrived: None,
            session_id: None,
            started: false,
            untold: false,
        };
        let opened = self.store.target.change(|rows| {
            let open = || rows.values().filter(|row| !row.started);
            within_limits(open().map(|r| &r.owner), &who.owner)?;
            let waiting: u64 = open()
                .filter(|row| row.arrived.is_none())
                .map(|row| row.size)
                .sum();
            ensure!(
                waiting.saturating_add(row.size) <= UPLOADS_MAX,
                "Other moves to that computer are not finished yet. Try again after them."
            );
            rows.insert(id.to_owned(), row);
            Ok(())
        });
        if opened.is_err() {
            self.store.remove_data("target", id)?;
        }
        opened?;
        Ok(json!({"offset": 0}))
    }

    fn received(&self, row: &Target) -> Result<u64> {
        let data = self.store.make_data("target", &row.id)?;
        match std::fs::metadata(data.join(DATA_FILE)) {
            Ok(found) => Ok(found.len()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
            Err(error) => Err(error.into()),
        }
    }

    async fn write(&self, who: &Who, params: WriteAt) -> Result<Value> {
        ensure!(
            params.data.len() <= CHUNK.div_ceil(3) * 4,
            "This call is not valid."
        );
        let bytes = BASE64.decode(params.data)?;
        let _turn = self.turn("target", &params.move_id).await;
        let row = self.target_row(who, &params.move_id)?;
        ensure!(row.arrived.is_none(), "This work has arrived already.");
        let at = self.received(&row)?;
        ensure!(
            params.offset == at && !bytes.is_empty() && at + bytes.len() as u64 <= row.size,
            "This part of the work does not follow what is there."
        );
        blocking(|| {
            let mut options = std::fs::OpenOptions::new();
            options.create(true).append(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            let path = self.store.data("target", &row.id).join(DATA_FILE);
            let mut file = options.open(path)?;
            file.write_all(&bytes)?;
            file.sync_data()
        })?;
        Ok(json!({"offset": at + bytes.len() as u64}))
    }

    fn manifest(&self, id: &str) -> Result<Manifest> {
        let file = self.store.data("target", id).join(MANIFEST);
        Ok(serde_json::from_slice(&std::fs::read(file)?)?)
    }

    async fn unpack(&self, who: Who, params: Only) -> Result<Value> {
        let id = &params.move_id;
        let _turn = self.turn("target", id).await;
        let row = self.target_row(&who, id)?;
        let arrived = match row.arrived {
            Some(arrived) => arrived,
            None => {
                ensure!(
                    self.received(&row)? == row.size,
                    "The work has not arrived completely."
                );
                let manifest = self.manifest(id)?;
                let data = self.store.data("target", id);
                let made =
                    unpack(&row.project, &manifest, &data, id, &self.host.worktrees()?).await;
                if let Err(MoveError::Damaged(_)) = &made {
                    // Sent again from its start when the move goes on.
                    std::fs::remove_file(data.join(DATA_FILE))?;
                }
                let made = made?;
                let arrived = Arrived {
                    folder: made.folder,
                    subfolder_missing: made.subfolder_missing,
                    traces: traces(&made.path).await.ok(),
                    worktree: made.path,
                    branch: made.branch,
                    digest: made.digest,
                    executable_bits_lost: made.executable_bits_lost.len() as u64,
                    setup: None,
                };
                self.change_arrived(id, arrived.clone())?;
                std::fs::remove_file(data.join(DATA_FILE))?;
                arrived
            }
        };
        Ok(json!(Landed {
            folder: arrived.folder,
            subfolder_missing: arrived.subfolder_missing,
            branch: arrived.branch,
            digest: arrived.digest,
            executable_bits_lost: arrived.executable_bits_lost,
        }))
    }

    fn change_arrived(&self, id: &str, arrived: Arrived) -> Result<()> {
        self.store.target.change(|rows| {
            rows.get_mut(id).context(GONE)?.arrived = Some(arrived);
            Ok(())
        })
    }

    async fn start(&self, who: Who, params: Start) -> Result<Value> {
        let id = &params.move_id;
        let _turn = self.turn("target", id).await;
        let row = self.target_row(&who, id)?;
        let Some(launch) = &params.launch else {
            let row = self.look_for_session(&row).await?;
            return Ok(match row.started {
                true => json!(self.begun(&row)?),
                false => Value::Null,
            });
        };
        let mut arrived = row
            .arrived
            .clone()
            .context("The work has not arrived yet.")?;
        if !row.started {
            check_launch(launch, &params.brief)?;
            if arrived.setup.is_none() {
                let setup = self.host.set_up(&row.project, &arrived.worktree).await?;
                arrived.setup = Some(setup.chars().take(2000).collect());
                arrived.traces = traces(&arrived.worktree).await.ok();
                self.change_arrived(id, arrived.clone())?;
            }
            self.launch(&row, &arrived, launch, &params.brief).await?;
        }
        Ok(json!(self.begun(&self.target_row(&who, &row.id)?)?))
    }

    /// The row, marked as started if its session did and nobody heard of it.
    async fn look_for_session(&self, row: &Target) -> Result<Target> {
        if let Some(session) = row.session_id.as_deref().filter(|_| !row.started)
            && let Started::Yes(told) = self.host.started(session).await?
        {
            self.set_started(&row.id, told)?;
        }
        self.store.target.get(&row.id).context(GONE)
    }

    /// What there is to say of the session that started, once its data is
    /// gone. Notes it may not have got stay, for as long as a move may wait.
    fn begun(&self, row: &Target) -> Result<Begun> {
        let data = self.store.data("target", &row.id);
        let notes = Some(data.join(NOTES)).filter(|file| row.keeps_data() && file.is_file());
        if notes.is_none() {
            self.store.remove_data("target", &row.id)?;
        } else if let Err(error) = std::fs::remove_file(data.join(MANIFEST))
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(error.into());
        }
        let setup = row.arrived.as_ref().and_then(|a| a.setup.clone());
        Ok(Begun {
            session_id: row.session_id.clone().context(GONE)?,
            setup_failed: setup.unwrap_or_default(),
            notes_file: notes,
        })
    }

    /// Start the new session, once. Its id is on disk before anything can
    /// start with it, so whether it did is always asked and never guessed.
    async fn launch(
        &self,
        row: &Target,
        arrived: &Arrived,
        launch: &Launch,
        brief: &str,
    ) -> Result<()> {
        let mut session = row.session_id.clone();
        if let Some(id) = &session {
            match self.host.started(id).await? {
                Started::Yes(told) => return self.set_started(&row.id, told),
                Started::No => {}
                Started::Never => session = None,
            }
        }
        let session = match session {
            Some(id) => id,
            None => {
                let id = uuid::Uuid::new_v4().to_string();
                self.set_session(&row.id, Some(id.clone()))?;
                id
            }
        };
        let stays = self.manifest(&row.id)?.not_sent;
        let message = first_message(row, arrived, &stays, brief);
        let notes = self.store.data("target", &row.id).join(NOTES);
        atomic_bytes(&notes, message.as_bytes(), true)?;
        let folder = &arrived.folder;
        let started = self.host.start(&session, folder, launch, message);
        let told = match started.await {
            Ok(told) => told,
            Err(error) => match self.host.started(&session).await? {
                Started::Yes(told) => told,
                Started::No | Started::Never => {
                    self.set_session(&row.id, None)?;
                    bail!("The new session could not be started: {error:#}");
                }
            },
        };
        self.set_started(&row.id, told)
    }

    fn set_session(&self, id: &str, session: Option<String>) -> Result<()> {
        self.store.target.change(|rows| {
            rows.get_mut(id).context(GONE)?.session_id = session;
            Ok(())
        })
    }

    fn set_started(&self, id: &str, told: Told) -> Result<()> {
        let row = self.store.target.change(|rows| {
            let row = rows.get_mut(id).context(GONE)?;
            row.started = true;
            row.untold = told != Told::Yes;
            row.at = now();
            let row = row.clone();
            keep_newest(rows, |row| row.started, |row| row.at);
            Ok(row)
        })?;
        self.marks.target(&row);
        Ok(())
    }

    async fn discard(&self, who: Who, params: Only) -> Result<Value> {
        check_id(&params.move_id)?;
        let _turn = self.turn("target", &params.move_id).await;
        match self.target_row(&who, &params.move_id) {
            Ok(row) => Ok(json!(self.discard_row(&row).await?)),
            Err(_) => Ok(json!(Discarded::default())),
        }
    }

    /// Remove what a move made here, unless its session started or somebody
    /// has used the worktree. The caller has the move's turn.
    async fn discard_row(&self, row: &Target) -> Result<Discarded> {
        let row = &self.look_for_session(row).await?;
        if row.started {
            return Ok(Discarded {
                begun: Some(self.begun(row)?),
                kept: None,
            });
        }
        let mut kept = None;
        // A project that is gone took everything in it along.
        if row.project.is_dir() {
            if let Some(arrived) = &row.arrived
                && arrived.worktree.is_dir()
                && self.host.in_use(&arrived.worktree).await?
            {
                kept = Some(arrived.worktree.clone());
            } else {
                let traces = row.arrived.as_ref().and_then(|a| a.traces.as_deref());
                match discard(&row.project, &row.id, traces).await {
                    Ok(()) => {}
                    Err(MoveError::AlreadyInUse(folder)) => kept = Some(folder.into()),
                    Err(error) => bail!("What arrived could not be removed: {error}"),
                }
            }
        }
        self.store.target.change(|rows| {
            rows.remove(&row.id);
            Ok(())
        })?;
        self.store.remove_data("target", &row.id)?;
        Ok(Discarded { begun: None, kept })
    }

    /// The sessions here that a move has not let go of.
    pub fn unfinished(&self) -> std::collections::BTreeSet<String> {
        let sources = self.store.source.list().into_iter();
        let sources = sources.filter(|row| row.released.is_none());
        let targets = self.store.target.list().into_iter();
        let targets = targets.filter(|row| !row.started || row.untold);
        sources
            .map(|row| row.session_id)
            .chain(targets.filter_map(|row| row.session_id))
            .collect()
    }

    /// Session `id` here was deleted from History: its finished moves keep
    /// the ids, so that a call that is repeated still gets its answer.
    /// Whether anything else was there.
    pub fn forget(&self, id: &str) -> Result<bool> {
        let source =
            |row: &Source| row.session_id == id && row.released.is_some() && row.packed.is_some();
        let sources = self.store.source.list().iter().any(source);
        if sources {
            self.store.source.change(|rows| {
                let rows = rows.values_mut().filter(|row| source(row));
                rows.for_each(|row| row.packed = None);
                Ok(())
            })?;
        }
        let target = |row: &Target| {
            row.started
                && row.session_id.as_deref() == Some(id)
                && !row.project.as_os_str().is_empty()
        };
        let mut targets = self.store.target.list();
        targets.retain(target);
        for row in &targets {
            // What it was told first is kept while it may not have got it.
            self.store.remove_data("target", &row.id)?;
        }
        if !targets.is_empty() {
            self.store.target.change(|rows| {
                for row in rows.values_mut().filter(|row| target(row)) {
                    row.project = PathBuf::new();
                    if let Some(arrived) = &mut row.arrived {
                        (arrived.worktree, arrived.folder) = Default::default();
                        arrived.branch.clear();
                        (arrived.setup, arrived.traces) = (None, None);
                    }
                    row.untold = false;
                }
                Ok(())
            })?;
        }
        Ok(sources || !targets.is_empty())
    }

    // Expiry.

    fn expire_source(&self) {
        let old: Vec<_> = self.store.source.list();
        let old = old
            .into_iter()
            .filter(|row| row.released.is_none() && expired(row.at));
        for row in old {
            let removed = self.store.source.change(|rows| {
                rows.remove(&row.id);
                Ok(())
            });
            let removed = removed.and_then(|()| self.store.remove_data("source", &row.id));
            if let Err(error) = removed {
                tracing::warn!(%error, "an old move's data was not removed");
            }
        }
    }

    async fn expire_targets(&self) {
        for row in self.store.target.list() {
            if row.started && !row.keeps_data() {
                // Notes that were kept after their session started.
                if let Err(error) = self.store.remove_data("target", &row.id) {
                    tracing::warn!(%error, "the notes of an old move were not removed");
                }
            }
            if row.started || !expired(row.at) {
                continue;
            }
            // One that is being worked on has not expired.
            let key = format!("target {}", row.id);
            let turn = lock(&self.turns).entry(key).or_default().clone();
            let Ok(_turn) = turn.try_lock_owned() else {
                continue;
            };
            let Some(row) = self.store.target.get(&row.id) else {
                continue;
            };
            if row.started || !expired(row.at) {
                continue;
            }
            if let Err(error) = self.discard_row(&row).await {
                tracing::warn!(%error, "an old move was not cleaned up");
            }
        }
    }

    /// Remove what was left for longer than a move can wait.
    pub async fn expire(&self) {
        self.expire_source();
        self.expire_targets().await;
    }
}

/// The repositories among `folders`. An agent's own worktree stands for the
/// repository it belongs to, or one project would be offered many times.
fn repositories(folders: Vec<Directory>) -> Vec<Directory> {
    let mut all: Vec<Directory> = Vec::new();
    for mut folder in folders.into_iter().filter(|folder| folder.git) {
        let main = main_checkout(folder.path.as_path());
        if let Some(main) = main.and_then(|main| paths::git_argument(&main).ok())
            && !same_path(&main, folder.path.as_str())
        {
            folder.name = Directory::name_of(&main);
            folder.path = Path::new(&main).into();
        }
        match all.iter_mut().find(|other| other.path == folder.path) {
            Some(other) if other.source == Directory::RECENT => *other = folder,
            Some(_) => {}
            None => all.push(folder),
        }
    }
    all
}

fn settled(result: Result<Value>) -> Answer {
    match result {
        Ok(value) => Answer::Done(value),
        Err(error) => Answer::Refused(format!("{error:#}")),
    }
}

fn within_limits<'a>(open: impl Iterator<Item = &'a String>, owner: &str) -> Result<()> {
    let (mut own, mut all) = (0, 0);
    for of in open {
        all += 1;
        own += usize::from(of == owner);
    }
    ensure!(
        own < OPEN_EACH && all < OPEN_ALL,
        "Too many moves are not finished yet. Continue or cancel one of them first."
    );
    Ok(())
}

fn check_launch(launch: &Launch, brief: &str) -> Result<()> {
    ensure!(brief.len() <= BRIEF_MAX, "This call is not valid.");
    plain_launch(launch)
}

/// A launch another machine described.
pub(super) fn plain_launch(launch: &Launch) -> Result<()> {
    plain(&launch.label, 1000)?;
    for name in [
        &launch.provider,
        &launch.permission_mode,
        &launch.model,
        &launch.model_identity,
        &launch.effort,
    ] {
        plain(name, 200)?;
    }
    launch.check_access()
}

/// What the new agent reads first.
fn first_message(row: &Target, arrived: &Arrived, stays: &NotSent, brief: &str) -> String {
    let place = row.from.hub.as_ref().map_or_else(
        || MOVED_LEAD.to_owned(),
        |hub| format!("{MOVED_LEAD}, {hub}"),
    );
    let mut text = format!(
        "{place}. Its project folder was copied to {}, on the new branch {}, with every uncommitted change. Paths in its notes below may be paths on that computer.",
        paths::plain_path(&arrived.folder.to_string_lossy()),
        arrived.branch,
    );
    let behind = stays_behind(stays);
    if !behind.is_empty() {
        text += &format!(" These did not come along: {}.", behind.join("; "));
    }
    if let Some(why) = arrived.setup.as_deref().filter(|why| !why.is_empty()) {
        text += &format!(" The project's setup commands failed here: {why}.");
    }
    format!("{text}{MOVED_NOTES}{brief}\n\n{MOVED_END}")
}

/// What a move leaves on the source, in words.
pub(super) fn stays_behind(stays: &NotSent) -> Vec<String> {
    let mut behind = Vec::new();
    let mut name = |names: &Names, what: &str| {
        if names.count == 0 {
            return;
        }
        let some: Vec<_> = names.names.iter().take(10).map(String::as_str).collect();
        let more = if names.count as usize > some.len() {
            " and others"
        } else {
            ""
        };
        behind.push(format!("{what} ({}{more})", some.join(", ")));
    };
    name(&stays.ignored.names, "files that git ignores");
    name(
        &stays.submodules_unproven,
        "submodule commits that may be on no remote, so push them or they cannot be fetched there",
    );
    let mut count = |n: u64, what: &str| {
        if n > 0 {
            behind.push(format!("{what} ({n})"));
        }
    };
    count(stays.stashes, "git stashes");
    count(stays.branches.count, "other local branches");
    count(stays.tags.count, "local tags");
    count(
        stays.lfs_contents.count,
        "contents of Git LFS files that are not on disk",
    );
    count(stays.submodules.count, "the contents of submodules");
    count(stays.empty_folders.count, "empty folders");
    if stays.lfs_unchecked {
        let more = "perhaps more contents of Git LFS files, as there was too much to look at";
        behind.push(more.into());
    }
    behind
}
