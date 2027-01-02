//! Chats that are older than the user keeps them, tool output that is, backups,
//! and bringing one back. What is due and why is in
//! [`crate::session::conversation::retention`]; here it is done: one thing at a
//! time, in small parts, with a rest after each that is as long as it took.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::extract::{FromRef, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use time::OffsetDateTime;

use crate::session::conversation::retention::{
    due, in_force, now_ms, plan, Came, Due, Facts, Last, LastBackup, LastImport, Policy, Settings,
    Trimmed, Work,
};
use crate::session::conversation::ConversationStore;
use crate::session::{SessionMode, SessionStore};
use crate::store::chats::aging::Age;
use crate::store::chats::backup::{is_its_fault, partial, untyped, Backup, Copied, Saved};
use crate::store::chats::{is_damage, ImportNote};
use crate::store::kept::LastUsed;
use crate::store::Db;

/// How often the clock is looked at, and whether it is time.
const TICK: Duration = Duration::from_secs(60);
const AGAIN_AFTER: Duration = Duration::from_secs(60 * 60);
/// Chats that expire are collected for one backup a day.
const BACKUP_EVERY_MS: i64 = 24 * 60 * 60 * 1000;
/// How much of a chat is worked on at a time.
const PART: usize = 1 << 20;
/// How many pages go back to the disk at a time.
const PAGES: i64 = 256;
const REST: Duration = Duration::from_millis(5);
/// How long messages may take to be on disk before a backup is made.
const FLUSH: Duration = Duration::from_secs(10);
/// How long what the host said of who wants which chat is good for.
const ASK_AGAIN: Duration = Duration::from_secs(30);
/// So many chats in a row that cannot be worked on: it is not them.
const TOO_MANY: usize = 5;
/// A backup that was being written when the engine was killed.
const PARTIAL: &str = "partial";

/// What it takes to do it.
#[derive(Clone)]
pub(crate) struct Retention {
    pub store: SessionStore,
    pub conv: ConversationStore,
    pub db: Db,
}

impl FromRef<super::api::ApiState> for Retention {
    fn from_ref(state: &super::api::ApiState) -> Self {
        Self {
            store: state.store.clone(),
            conv: state.conv.clone(),
            db: state.db.clone(),
        }
    }
}

/// What went wrong with single chats, while the others go on.
#[derive(Default)]
struct Trouble {
    first: Option<anyhow::Error>,
    in_a_row: usize,
}

impl Trouble {
    /// What came of one chat, or `None` when that failed. An error is the end.
    fn note<T>(&mut self, came: Result<T>) -> Result<Option<T>> {
        match came {
            Ok(came) => {
                self.in_a_row = 0;
                Ok(Some(came))
            }
            Err(err) => {
                // Damage may well be in chats next to each other.
                self.in_a_row += usize::from(!is_damage(&err));
                if self.in_a_row >= TOO_MANY {
                    return Err(err);
                }
                tracing::warn!(?err, "a chat is kept although it is due");
                self.first.get_or_insert(err);
                Ok(None)
            }
        }
    }
}

/// What a look at all chats found.
struct Look {
    ages: Vec<Age>,
    used: HashMap<String, LastUsed>,
    settings: Settings,
    now: i64,
}

impl Look {
    fn due(&self, policy: &Policy) -> (Vec<Due>, Vec<Due>) {
        let history = self.history();
        due(&self.facts(&history), policy)
    }

    fn history(&self) -> HashMap<String, i64> {
        let used = self.used.iter();
        used.map(|(id, used)| (id.clone(), used.at)).collect()
    }

    fn facts<'a>(&'a self, history: &'a HashMap<String, i64>) -> Facts<'a> {
        Facts {
            ages: &self.ages,
            history,
            now: self.now,
        }
    }
}

/// When `id` was last active, as its row or, when it is still in memory, its
/// state says.
fn last_used(store: &SessionStore, row: Option<LastUsed>, id: &str) -> Option<LastUsed> {
    let state = store.get(id);
    let state = state.map(|state| LastUsed {
        at: (state.updated_at.unix_timestamp_nanos() / 1_000_000) as i64,
        rests: state.stop_reason.is_some(),
    });
    match (row, state) {
        (Some(row), Some(state)) => Some(LastUsed {
            at: row.at.max(state.at),
            rests: row.rests || state.rests,
        }),
        (row, state) => row.or(state),
    }
}

/// Whether `id` may still be deleted for its age: nobody began to use it since
/// that was decided (blocking).
pub(super) fn may_go(
    store: &SessionStore,
    conv: &ConversationStore,
    db: &Db,
    id: &str,
    used_at: i64,
) -> Result<bool> {
    let row = db.history_row(id).map_err(untyped)?.map(|row| LastUsed {
        at: row.last_event_at.saturating_mul(1000),
        rests: row.stop_reason.is_some(),
    });
    let used = last_used(store, row, id);
    if used.is_some_and(|used| used.rests) || store.first_message(id).is_some() {
        return Ok(false);
    }
    conv.may_go(id, used_at, used.map(|used| used.at))
}

/// Whether messages wait for the agent of `id` to be started again.
fn has_queue(home: &Path, id: &str) -> bool {
    ["acp-sessions", "antigravity-sessions"].iter().any(|dir| {
        let file = home
            .join(".workspacer")
            .join(dir)
            .join(format!("{id}.json"));
        match std::fs::read(file) {
            Ok(text) => serde_json::from_slice::<Value>(&text)
                .map_or(true, |record| !record["queue"].is_null()),
            Err(err) => err.kind() != std::io::ErrorKind::NotFound,
        }
    })
}

/// Rest as long as the work since `began` took, unless the engine stops.
fn rest(conv: &ConversationStore, began: Instant) -> Result<()> {
    std::thread::sleep(began.elapsed().clamp(REST, Duration::from_secs(1)));
    ensure!(!conv.stops(), "Workspacer is closing");
    Ok(())
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work).await?
}

impl Retention {
    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Self) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let me = self.clone();
        let done = blocking(move || work(&me)).await;
        if let Err(err) = &done {
            self.conv.note_chats_damage(err);
        }
        done
    }

    /// What the settings ask for; without a host there are none.
    fn wish(&self, agreed: &Policy) -> Result<Policy> {
        match self.conv.keeper().host() {
            Some(host) => host.wish().map_err(|why| anyhow!(why)),
            None if self.conv.keeper().is_hosted() => bail!("Workspacer is still starting"),
            None => Ok(agreed.clone()),
        }
    }

    async fn look(&self) -> Result<Look> {
        self.run(|me| {
            let looker = me.conv.looker()?;
            let (ages, now) = (looker.ages()?, now_ms());
            let mut used = me.db.last_used().map_err(untyped)?;
            for age in &ages {
                let id = &age.session_id;
                if let Some(last) = last_used(&me.store, used.get(id).copied(), id) {
                    used.insert(id.clone(), last);
                }
            }
            let settings = me.conv.retention_settings(&looker, &ages, now)?;
            Ok(Look {
                ages,
                used,
                settings,
                now,
            })
        })
        .await
    }

    /// The sessions that the host says are not to be touched now.
    async fn wanted(&self) -> Result<HashSet<String>> {
        match self.conv.keeper().host() {
            Some(host) => {
                (host.wanted().await).context("which chats are in use could not be found out")
            }
            None => Ok(HashSet::new()),
        }
    }

    /// Which of the sessions in `due` somebody uses, or may want to.
    async fn in_use(&self, look: &Look, due: [&[Due]; 2]) -> Result<HashSet<String>> {
        let mut wanted = self.wanted().await?;
        let asked: Vec<(String, bool)> = (due.iter().copied().flatten())
            .filter(|due| !wanted.contains(&due.session))
            .map(|due| {
                let used = look.used.get(&due.session);
                (due.session.clone(), used.is_some_and(|used| used.rests))
            })
            .collect();
        let found = self.run(move |me| {
            // An agent that runs on without an engine.
            let shims = crate::agent_shim::recorded_sessions(me.conv.keeper().shims())
                .context("which agents still run could not be found out")?;
            let used = asked
                .into_iter()
                .filter(|(id, rests)| *rests || shims.contains(id) || me.is_in_use(id));
            Ok(used.map(|(id, _)| id).collect::<HashSet<_>>())
        });
        wanted.extend(found.await?);
        Ok(wanted)
    }

    fn is_in_use(&self, id: &str) -> bool {
        let runs = |state: crate::session::SessionState| {
            state.mode != SessionMode::Stopped || state.stop_reason.is_some()
        };
        self.store.get(id).is_some_and(runs)
            || self.store.first_message(id).is_some()
            || self.store.has_pending_decision(id)
            || !self.conv.is_left(id)
            || !self.conv.is_served(id)
            // Then the chat is older than what was said last.
            || matches!(self.conv.import_note(id), Some(ImportNote::Failed(_) | ImportNote::ChildFailed(_)))
            || self.conv.is_part(id)
            || crate::harness_bin::home_dir().is_none_or(|home| has_queue(&home, id))
    }

    /// Whether `policy` still holds: every chat is asked about anew.
    fn holds(&self, policy: &Policy) -> Result<bool> {
        let agreed = self.conv.agreed()?;
        Ok(in_force(&self.wish(&agreed)?, &agreed) == *policy)
    }

    /// Whether what goes on by itself should stop for now.
    fn makes_way(&self) -> bool {
        // A chat that is read in just now looks like one in use.
        self.conv.keeper().waiting.load(Ordering::Relaxed) > 0
            || self.conv.importing_all()
            || self.conv.stops()
    }

    fn working(&self, what: &'static str, done: usize, of: usize) {
        self.conv.keeper().told().work = Some(Work { what, done, of });
    }

    /// Look at everything once, and let go of what is due. Whether all that was
    /// to be done is done.
    async fn pass(&self, steady: bool) -> Result<bool> {
        let look = self.look().await?;
        let wish = self.wish(&look.settings.agreed)?;
        wish.check()?;
        let policy = in_force(&wish, &look.settings.agreed);
        let mut settings = look.settings.clone();
        if policy != settings.agreed {
            // Longer than it was: less goes, and nobody need be asked.
            let (longer, was) = (policy.clone(), settings.agreed);
            let change = move |kept: &mut Settings, now| kept.lengthen(&longer, &was, now);
            settings = self.run(move |me| me.conv.change_retention(change)).await?;
        }
        let (chats, outputs) = look.due(&policy);
        let in_use = self.in_use(&look, [&chats, &outputs]).await?;
        let history = look.history();
        let plan = plan(&look.facts(&history), &policy, &settings, steady, |id| {
            in_use.contains(id)
        });
        self.conv.keeper().told().held = plan.held;

        let before = self.run(|me| me.conv.chats_size()).await?;
        let mut last = Last::default();
        let mut trouble = Trouble::default();
        let went = self
            .let_go(&policy, &settings, &plan, &mut last, &mut trouble)
            .await;
        // Also what was deleted in History since.
        let freed = self.give_back(before).await;
        if last.chats > 0 || last.tool_outputs > 0 {
            last.at = now_ms();
            last.freed_bytes = *freed.as_ref().unwrap_or(&0);
            self.conv.keeper().told().last = Some(last);
            self.keep_told().await;
        }
        let whole = went?;
        freed?;
        // As of when that was found due: the clock may have jumped since.
        let now = look.now;
        let steady = steady && self.conv.keeper().tick(now_ms());
        if whole && steady && plan.held == Default::default() {
            let change = move |kept: &mut Settings, _| kept.went(&policy, now);
            self.run(move |me| me.conv.change_retention(change)).await?;
        }
        if let Some(err) = trouble.first {
            return Err(err.context("some chats could not be worked on, which is tried again"));
        }
        Ok(whole)
    }

    async fn keep_told(&self) {
        let _ = self
            .run(|me| {
                me.conv.keep_told();
                Ok(())
            })
            .await;
    }

    async fn let_go(
        &self,
        policy: &Policy,
        settings: &Settings,
        plan: &crate::session::conversation::retention::Plan,
        last: &mut Last,
        trouble: &mut Trouble,
    ) -> Result<bool> {
        if self.makes_way() || !(self.expire(policy, settings, &plan.expire, last, trouble)).await?
        {
            return Ok(false);
        }
        let of = plan.trim.len();
        let mut wanted: Option<(Instant, HashSet<String>)> = None;
        for (done, due) in plan.trim.iter().enumerate() {
            self.working("tool_output", done, of);
            // Somebody may have pinned it, or begun to write to it.
            if wanted
                .as_ref()
                .is_none_or(|(at, _)| at.elapsed() > ASK_AGAIN)
            {
                wanted = Some((Instant::now(), self.wanted().await?));
            }
            if (wanted.as_ref()).is_some_and(|(_, wanted)| wanted.contains(&due.session)) {
                continue;
            }
            if !self.is_up_to_date(&due.session).await {
                continue;
            }
            let (policy, due) = (policy.clone(), due.clone());
            let trimmed = self.run(move |me| me.trim(&policy, &due));
            match trouble.note(trimmed.await)? {
                Some(Some(any)) => last.tool_outputs += usize::from(any),
                Some(None) => return Ok(false),
                None => {}
            }
        }
        Ok(true)
    }

    /// Take the tool output out of every chat of `session`. Whether there was
    /// any, or `None`: not now (blocking).
    fn trim(&self, policy: &Policy, due: &Due) -> Result<Option<bool>> {
        let session = &due.session;
        let looker = self.conv.looker()?;
        let mut any = false;
        for chat in looker.untrimmed(session)? {
            let mut through = chat.through;
            loop {
                if self.makes_way() || !self.holds(policy)? {
                    return Ok(None);
                }
                if self.is_in_use(session) || !self.may_go(due)? {
                    // Somebody went on with it.
                    return Ok(Some(any));
                }
                let began = Instant::now();
                let trimmed = self.conv.trim_part(&looker, &chat.key, through, PART)?;
                rest(&self.conv, began)?;
                match trimmed {
                    Trimmed::Next(to, cut) => {
                        through = to;
                        any |= cut;
                    }
                    Trimmed::Done(cut) => {
                        any |= cut;
                        break;
                    }
                    Trimmed::Busy => return Ok(Some(any)),
                }
            }
        }
        Ok(Some(any))
    }

    async fn expire(
        &self,
        policy: &Policy,
        settings: &Settings,
        all: &[Due],
        last: &mut Last,
        trouble: &mut Trouble,
    ) -> Result<bool> {
        if all.is_empty() {
            return Ok(true);
        }
        if let Some(folder) = &policy.backup_to {
            let (to, due) = (folder.clone(), all.to_vec());
            // What is in an earlier one and not gone yet need not be in another.
            let missing = self.run(move |me| {
                let mut copies = me.copies();
                copies.retain(|_, (file, _)| file.parent() == Some(&to) && file.is_file());
                let missing = (due.into_iter()).filter(|due| !copies.contains_key(&due.session));
                Ok(missing.map(|due| due.session).collect::<Vec<_>>())
            });
            let missing = missing.await?;
            if !missing.is_empty() && now_ms() - settings.backed_up_at >= BACKUP_EVERY_MS {
                self.working("expiry", 0, all.len());
                let folder = folder.clone();
                let made = self.run(move |me| {
                    let (file, copied) = me.back_up(&folder, "expired-", &missing, "expiry")?;
                    let copied = copied.into_iter();
                    (me.copies()).extend(copied.map(|(id, it)| (id, (file.clone(), it))));
                    Ok(())
                });
                made.await.context(
                    "the chats that are due could not be backed up, so none was deleted",
                )?;
                let change = |kept: &mut Settings, now| kept.backed_up_at = now;
                self.run(move |me| me.conv.change_retention(change)).await?;
            }
        }
        for (done, due) in all.iter().enumerate() {
            self.working("expiry", done, all.len());
            if self.makes_way() {
                return Ok(false);
            }
            let copied = (self.copies().get(&due.session)).map(|(_, copied)| copied.clone());
            if copied.is_none() && policy.backup_to.is_some() {
                continue;
            }
            let began = Instant::now();
            match trouble.note(self.expire_one(policy, due, copied).await)? {
                Some(Some(gone)) => last.chats += usize::from(gone),
                Some(None) => return Ok(false),
                None => {}
            }
            tokio::time::sleep(began.elapsed().clamp(REST, Duration::from_secs(1))).await;
        }
        Ok(true)
    }

    fn may_go(&self, due: &Due) -> Result<bool> {
        may_go(&self.store, &self.conv, &self.db, &due.session, due.used_at)
    }

    /// Whether the chat of `id` has all that its agent said, as far as anybody
    /// can tell, also when somebody went on with it outside of Workspacer.
    async fn is_up_to_date(&self, id: &str) -> bool {
        super::chat_import::bring_up_to_let_go(&self.conv, &self.db, id, self.store.get(id)).await
    }

    fn copies(&self) -> MutexGuard<'_, HashMap<String, (PathBuf, Copied)>> {
        let copies = &self.conv.keeper().copies;
        copies.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Delete one session as from History. Whether it is gone, or `None` when
    /// the settings changed.
    async fn expire_one(
        &self,
        policy: &Policy,
        due: &Due,
        copied: Option<Copied>,
    ) -> Result<Option<bool>> {
        let id = &due.session;
        if !self.is_up_to_date(id).await {
            return Ok(Some(false));
        }
        let (policy, due_) = (policy.clone(), due.clone());
        let goes = self.run(move |me| {
            if !me.holds(&policy)? {
                return Ok(None);
            }
            let id = &due_.session;
            let as_copied = match copied {
                Some(copied) => {
                    let facts = me.db.facts_to_keep(id).map_err(untyped)?;
                    (me.conv).is_as_copied(&me.conv.looker()?, id, facts.as_deref(), &copied)?
                }
                None => true,
            };
            if !as_copied {
                // It goes into the next backup.
                me.copies().remove(id);
            }
            let goes = as_copied && !me.is_in_use(id) && me.may_go(&due_)?;
            Ok(Some(goes))
        });
        match goes.await? {
            Some(true) => {}
            other => return Ok(other),
        }
        // Whoever deletes it looks once more.
        let _expires = self.conv.keeper().expires(id, due.used_at);
        let gone = match self.conv.keeper().host() {
            Some(host) => host.delete(id).await?,
            None => self.forget(id).await?,
        };
        if gone {
            self.copies().remove(id);
            tracing::info!(session = %id, "a chat that was kept long enough is deleted");
        }
        Ok(Some(gone))
    }

    async fn forget(&self, id: &str) -> Result<bool> {
        let (store, conv, db) = (self.store.clone(), self.conv.clone(), self.db.clone());
        let status = super::api::forget(store, conv, db, id.to_owned()).await;
        match status {
            StatusCode::CONFLICT => Ok(false),
            status if status.is_success() => Ok(true),
            status => bail!("a chat could not be deleted ({status})"),
        }
    }

    /// Give what the file with the chats has to spare back to the disk. How much
    /// shorter than `before` it is.
    async fn give_back(&self, before: u64) -> Result<u64> {
        self.run(move |me| {
            loop {
                let began = Instant::now();
                let gone = me.conv.give_back(PAGES)?;
                if gone == 0 || me.makes_way() {
                    break;
                }
                rest(&me.conv, began)?;
            }
            me.conv.empty_chats_log()?;
            Ok(before.saturating_sub(me.conv.chats_size()?))
        })
        .await
    }

    /// Write `sessions` to a backup in `folder` and check it. The file, and what
    /// went in, by session (blocking).
    fn back_up(
        &self,
        folder: &Path,
        kind: &str,
        sessions: &[String],
        what: &'static str,
    ) -> Result<(PathBuf, HashMap<String, Copied>)> {
        let to = folder.join(name_of_backup(kind));
        let mut told = LastBackup {
            at: now_ms(),
            path: to.display().to_string(),
            ..LastBackup::default()
        };
        let made = self.write_backup(folder, &to, sessions, what);
        match &made {
            Ok((copies, failed, bytes)) => {
                (told.chats, told.failed, told.bytes) = (copies.len(), *failed, *bytes);
                if copies.is_empty() && *failed > 0 {
                    told.problem = Some("no chat could be read".into());
                }
            }
            Err(err) => told.problem = Some(format!("{err:#}")),
        }
        told.at = now_ms();
        self.conv.keeper().told().last_backup = Some(told);
        self.conv.keep_told();
        Ok((to, made?.0))
    }

    fn write_backup(
        &self,
        folder: &Path,
        to: &Path,
        sessions: &[String],
        what: &'static str,
    ) -> Result<(HashMap<String, Copied>, usize, u64)> {
        is_folder(folder)?;
        // Of one that could not be removed when it failed.
        self.drop_partial()?;
        let looker = self.conv.looker()?;
        let note = partial(to).display().to_string();
        self.conv.set_retention_setting(PARTIAL, Some(&note))?;
        let made = || -> Result<_> {
            let mut backup = Backup::begin(to)?;
            let (mut copies, mut failed) = (HashMap::new(), 0);
            for (done, session) in sessions.iter().enumerate() {
                self.working(what, done, sessions.len());
                let began = Instant::now();
                let facts = self.db.facts_to_keep(session).map_err(untyped)?;
                match backup.add(&looker, session, facts.as_deref()) {
                    Ok(Some(copied)) => {
                        copies.insert(session.clone(), copied);
                    }
                    Ok(None) => {}
                    // Only what reading it says is that: see `Backup`. It is not
                    // in `copies`, so it is not deleted either.
                    Err(err) if is_damage(&err) => {
                        self.conv.note_chats_damage(&err);
                        failed += 1;
                    }
                    Err(err) => return Err(err),
                }
                rest(&self.conv, began)?;
            }
            if failed > 0 && copies.is_empty() {
                // No file, and not one of them is deleted.
                return Ok((copies, failed, 0));
            }
            let bytes = backup.finish(&mut || {
                ensure!(!self.conv.stops(), "Workspacer is closing");
                Ok(())
            })?;
            Ok((copies, failed, bytes))
        };
        let made = made();
        let partial = Path::new(&note);
        if made.is_ok() || (folder.is_dir() && partial.symlink_metadata().is_err()) {
            self.conv.set_retention_setting(PARTIAL, None)?;
        }
        made
    }

    /// Remove what a kill left of a backup (blocking).
    fn drop_partial(&self) -> Result<()> {
        let Some(path) = self.conv.looker()?.setting(PARTIAL)? else {
            return Ok(());
        };
        let path = PathBuf::from(path);
        if !path.parent().is_some_and(Path::is_dir) {
            // A disk that is not plugged in now.
            return Ok(());
        }
        let is_ours = path.extension().is_some_and(|end| end == "partial");
        if is_ours && crate::store::history::remove_if_there(&path)? {
            tracing::info!("an unfinished backup of chats was removed");
        }
        self.conv.set_retention_setting(PARTIAL, None)
    }

    /// Take out what a cut off import left (blocking).
    fn drop_unfinished(&self) -> Result<()> {
        loop {
            let began = Instant::now();
            if self.conv.drop_unfinished()? {
                return Ok(());
            }
            rest(&self.conv, began)?;
        }
    }

    /// Bring every chat of the backup at `path` in that is not here (blocking).
    fn import(&self, path: &Path) -> Result<LastImport> {
        let mut found = LastImport::default();
        let back = Saved::open(path)?;
        self.drop_unfinished()?;
        let sessions = back.sessions().map_err(untyped)?;
        let mut why = None;
        for (done, session) in sessions.iter().enumerate() {
            self.working("import", done, sessions.len());
            match self.bring_back(&back, session) {
                Ok(Came::There) => found.there += 1,
                Ok(_) => found.added += 1,
                Err(err) if is_its_fault(&err) && !self.conv.stops() => {
                    tracing::warn!(?err, "a chat of a backup could not be brought back");
                    found.failed += 1;
                    why.get_or_insert(format!("{err:#}"));
                }
                Err(err) => {
                    found.problem = Some(format!("{err:#}"));
                    break;
                }
            }
        }
        if found.problem.is_none() {
            found.problem = why;
        }
        // The next start, or the next import, does either as well.
        for (what, done) in [
            ("left over", self.drop_unfinished()),
            ("not listed", self.conv.list_all()),
        ] {
            if let Err(err) = done {
                tracing::warn!(?err, what, "an import of a backup did not end well");
            }
        }
        Ok(found)
    }

    fn bring_back(&self, back: &Saved, session: &str) -> Result<Came> {
        ensure!(
            super::api::valid_session_id(session),
            "it has a chat without a proper name"
        );
        let runs = self.store.get(session);
        if runs.is_some_and(|state| state.mode != SessionMode::Stopped) {
            return Ok(Came::There);
        }
        let is_saved = |provider: Option<&str>| {
            let provider = provider.unwrap_or("claude").into();
            crate::providers::adapter::managed_adapter(&provider).is_some()
        };
        let mut coming = back.bring(session)?;
        let came = loop {
            let began = Instant::now();
            let came =
                (self.conv).bring_back(&self.db, back, session, &mut coming, PART, is_saved)?;
            rest(&self.conv, began)?;
            if came != Came::Partly {
                break came;
            }
        };
        // Also of one that is here: a kill may have come in between.
        let facts = back.facts(session)?;
        let reactions = match facts {
            Some(facts) => (self.db).bring_back_facts(session, &facts, |state, path| {
                let is_there = || Path::new(path).is_file();
                if !state.provider.is_claude() {
                    return is_there().then(|| path.to_owned());
                }
                super::chat_import::allow_account(state.config_root.as_deref());
                if crate::session::transcript::path_is_allowed(Path::new(path)) && is_there() {
                    return Some(path.to_owned());
                }
                // By the conversation's id under the accounts that are here.
                let mut state = state.clone();
                state.session_id = crate::session::state::transcript_id(path)?.to_owned();
                let find = crate::session::claude_subagents::discover_parent(&state);
                tokio::runtime::Handle::current().block_on(find)
            })?,
            None => None,
        };
        if let Some(reactions) = reactions {
            (self.conv).restore_reactions(vec![(session.to_owned(), reactions)]);
        }
        Ok(came)
    }

    /// Begin what somebody asked for, once what goes on by itself made way.
    fn begin(
        &self,
        what: &'static str,
        work: impl FnOnce(&Self) -> Result<()> + Send + 'static,
    ) -> Result<(), (StatusCode, String)> {
        let keeper = self.conv.keeper().clone();
        if let Some(why) = (!self.conv.saves_chats()).then(|| {
            self.conv
                .chats_problem()
                .unwrap_or_else(|| "Chats are not saved here".into())
        }) {
            return Err((StatusCode::SERVICE_UNAVAILABLE, why));
        }
        if keeper.asked.swap(true, Ordering::AcqRel) {
            let why = "A backup is being made or imported already".into();
            return Err((StatusCode::CONFLICT, why));
        }
        *keeper.pending() = Some(what);
        keeper.waiting.fetch_add(1, Ordering::Relaxed);
        let me = self.clone();
        tokio::spawn(async move {
            let turn = keeper.turn.lock().await;
            keeper.waiting.fetch_sub(1, Ordering::Relaxed);
            let done = me.run(work).await;
            if let Err(err) = done {
                tracing::warn!(?err, "a backup was not made or imported");
            }
            keeper.told().work = None;
            *keeper.pending() = None;
            keeper.asked.store(false, Ordering::Release);
            drop(turn);
            keeper.wake.notify_one();
        });
        Ok(())
    }

    /// Everything that is told about it.
    async fn status(&self) -> Value {
        let look = self.look().await;
        let keeper = self.conv.keeper();
        let told = keeper.told().clone();
        let mut problem = told.problem;
        let (mut policy, mut unconfirmed) = (Policy::default(), false);
        let (mut saved, mut trims_from) = (0, None);
        match look {
            Ok(look) => {
                let agreed = look.settings.agreed;
                policy = agreed.clone();
                match self.wish(&agreed) {
                    Ok(wish) => {
                        policy = in_force(&wish, &agreed);
                        unconfirmed = wish != policy;
                    }
                    Err(why) => problem = Some(format!("{why:#}")),
                }
                saved = look.ages.len();
                let from = look.settings.trims_from;
                trims_from = (from > look.now && policy.tool_output_days.is_some()).then_some(from);
            }
            Err(err) => problem = Some(format!("{err:#}")),
        }
        json!({
            "policy": policy,
            "unconfirmed": unconfirmed,
            "held": (told.held != Default::default()).then_some(told.held),
            "problem": problem,
            "trims_from": trims_from,
            "saved": saved,
            "work": keeper.work(),
            "last": told.last,
            "last_backup": told.last_backup,
            "last_import": told.last_import,
        })
    }

    async fn preview(&self, policy: &Policy) -> Result<Value> {
        let look = self.look().await?;
        let held = self.conv.keeper().told().held;
        let (goes, is_cut) = policy.releases(&look.settings.agreed, held);
        // What goes sooner or later anyhow is not what is asked about.
        let (mut chats, mut outputs) = look.due(policy);
        chats.truncate(if goes { usize::MAX } else { 0 });
        outputs.truncate(if is_cut { usize::MAX } else { 0 });
        let in_use = self.in_use(&look, [&chats, &outputs]).await?;
        let of = |due: Vec<Due>| {
            let free = due.into_iter().filter(|due| !in_use.contains(&due.session));
            free.map(|due| due.session).collect::<Vec<_>>()
        };
        let (chats, outputs) = (of(chats).len(), of(outputs));
        let outputs = self.run(move |me| {
            let looker = me.conv.looker()?;
            let mut count = 0;
            for session in outputs {
                count += usize::from(looker.has_output(&session)?);
            }
            Ok(count)
        });
        Ok(json!({
            "chats": chats,
            "tool_outputs": outputs.await?,
            "saved": look.ages.len(),
        }))
    }
}

fn is_folder(folder: &Path) -> Result<()> {
    ensure!(
        folder.is_absolute(),
        "the folder for backups needs its whole path"
    );
    ensure!(
        folder.is_dir(),
        "the folder {} is not there",
        folder.display()
    );
    Ok(())
}

fn name_of_backup(kind: &str) -> String {
    let now = OffsetDateTime::now_utc();
    // Other computers may write to the same folder, in the same second.
    let own = uuid::Uuid::new_v4().simple().to_string();
    format!(
        "workspacer-chats-{kind}{:04}-{:02}-{:02}-{:02}{:02}{:02}-{}.db",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
        &own[..8]
    )
}

/// Let go of what is due, now and from time to time.
pub(crate) fn spawn(me: Retention) {
    tokio::spawn(async move {
        let keeper = me.conv.keeper().clone();
        let turn = keeper.turn.lock().await;
        let begun = me.run(|me| {
            me.conv.restore_told();
            if !me.conv.saves_chats() {
                return Ok(());
            }
            let (partial, rest) = (me.drop_partial(), me.drop_unfinished());
            partial.and(rest)
        });
        if let Err(err) = begun.await {
            tracing::warn!(?err, "what a killed engine left of a backup stays");
        }
        drop(turn);
        // When, and whether the clock could be trusted.
        let mut looked: Option<(Instant, bool)> = None;
        loop {
            let woken = tokio::time::timeout(TICK, keeper.wake.notified())
                .await
                .is_ok();
            let steady = keeper.tick(now_ms());
            // Until then a chat may look older than it is, and nobody is asked
            // whether it is wanted.
            let ready = keeper.is_brought_up()
                && !me.conv.importing_all()
                && (!keeper.is_hosted() || keeper.host().is_some())
                && me.conv.saves_chats();
            let due = woken
                || looked.is_none_or(|(at, was)| at.elapsed() >= AGAIN_AFTER || steady && !was);
            if !ready || !due {
                continue;
            }
            let _turn = keeper.turn.lock().await;
            let pass = me.pass(steady).await;
            if !keeper.asked.load(Ordering::Acquire) {
                *keeper.pending() = None;
            }
            let mut told = keeper.told();
            told.work = None;
            told.problem = match pass {
                Ok(whole) => {
                    // What made way, or what the settings no longer said, goes
                    // on at the next tick.
                    looked = whole.then(|| (Instant::now(), steady));
                    None
                }
                Err(err) => {
                    tracing::warn!(?err, "chats are kept although they are due");
                    looked = Some((Instant::now(), steady));
                    Some(format!("{err:#}"))
                }
            };
        }
    });
}

fn refused(err: anyhow::Error) -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, format!("{err:#}")).into_response()
}

fn wrong(err: anyhow::Error) -> Response {
    (StatusCode::BAD_REQUEST, format!("{err:#}")).into_response()
}

/// `GET /chats/retention`: how long chats are kept, and what came of it.
pub(super) async fn get_status(State(me): State<Retention>) -> Response {
    Json(me.status().await).into_response()
}

/// `GET /chats/retention/work`: what goes on now, without a look at the chats.
pub(super) async fn get_work(State(me): State<Retention>) -> Response {
    let work = me.conv.keeper().work();
    Json(json!({ "work": work })).into_response()
}

/// Why nobody can agree to `policy` now: it is shorter than what holds, and how
/// much that deletes is not known before the earlier chats are all imported.
async fn is_too_early(me: &Retention, policy: &Policy) -> Result<bool> {
    if me.conv.keeper().is_brought_up() && !me.conv.importing_all() {
        return Ok(false);
    }
    let agreed = me.run(|me| me.conv.agreed()).await?;
    Ok(policy.is_shorter(&agreed))
}

fn too_early() -> Response {
    let why = "Earlier chats are still being imported. Try again when that is done.";
    (StatusCode::CONFLICT, why).into_response()
}

/// `POST /chats/retention/preview {keep_days, tool_output_days, backup_to}`: how
/// much would go by that now.
pub(super) async fn post_preview(
    State(me): State<Retention>,
    Json(policy): Json<Policy>,
) -> Response {
    if let Err(err) = policy.check() {
        return wrong(err);
    }
    match is_too_early(&me, &policy).await {
        Ok(false) => {}
        Ok(true) => return too_early(),
        Err(err) => return refused(err),
    }
    match me.preview(&policy).await {
        Ok(counts) => Json(counts).into_response(),
        Err(err) => refused(err),
    }
}

/// What the user agrees to. `confirmed`: they saw how much goes by it, what is
/// held included.
#[derive(Deserialize)]
pub(super) struct Agreement {
    #[serde(flatten)]
    policy: Policy,
    #[serde(default)]
    confirmed: bool,
}

/// `POST /chats/retention`: the user agrees to this, having been told what goes.
pub(super) async fn post_agree(
    State(me): State<Retention>,
    Json(Agreement { policy, confirmed }): Json<Agreement>,
) -> Response {
    if let Err(err) = policy.check() {
        return wrong(err);
    }
    match is_too_early(&me, &policy).await {
        Ok(false) => {}
        Ok(true) => return too_early(),
        Err(err) => return refused(err),
    }
    let held = match confirmed {
        true => me.conv.keeper().told().held,
        // Held since the user looked, or not shown to them.
        false => Default::default(),
    };
    let was = me.run(|me| me.conv.agreed()).await.unwrap_or_default();
    *me.conv.keeper().pending() = match policy.releases(&was, held) {
        (true, _) => Some("expiry"),
        (_, true) => Some("tool_output"),
        _ => None,
    };
    if let Err(err) = me.run(move |me| me.conv.agree(policy, held)).await {
        *me.conv.keeper().pending() = None;
        return refused(err);
    }
    {
        let mut told = me.conv.keeper().told();
        (told.held, told.problem) = (Default::default(), None);
    }
    me.conv.keeper().wake.notify_one();
    get_status(State(me)).await
}

#[derive(Deserialize)]
pub(super) struct BackupInto {
    folder: PathBuf,
}

/// `POST /chats/backup {folder}`: write every saved chat to a new file there.
pub(super) async fn post_backup(
    State(me): State<Retention>,
    Json(BackupInto { folder }): Json<BackupInto>,
) -> Response {
    let asked = folder.clone();
    if let Err(err) = blocking(move || is_folder(&asked)).await {
        return wrong(err);
    }
    let begun = me.begin("backup", move |me| {
        let which = || -> Result<Vec<String>> {
            ensure!(
                me.conv.flush_chats(FLUSH),
                "the chats are not all saved yet"
            );
            let ages = me.conv.looker()?.ages()?.into_iter();
            let sessions = ages.map(|age| age.session_id);
            Ok(sessions.filter(|id| !me.conv.is_gone(id)).collect())
        };
        let sessions = which().inspect_err(|err| {
            me.conv.keeper().told().last_backup = Some(LastBackup {
                at: now_ms(),
                path: folder.display().to_string(),
                problem: Some(format!("{err:#}")),
                ..LastBackup::default()
            });
        })?;
        me.back_up(&folder, "", &sessions, "backup")?;
        Ok(())
    });
    match begun {
        Ok(()) => (StatusCode::ACCEPTED, get_status(State(me)).await).into_response(),
        Err(refused) => refused.into_response(),
    }
}

#[derive(Deserialize)]
pub(super) struct ImportFrom {
    path: PathBuf,
}

/// `POST /chats/backup/import {path}`: bring the chats of a backup in that are
/// not here.
pub(super) async fn post_import(
    State(me): State<Retention>,
    Json(ImportFrom { path }): Json<ImportFrom>,
) -> Response {
    let asked = path.clone();
    let is_file = blocking(move || {
        ensure!(asked.is_absolute(), "the backup needs its whole path");
        ensure!(asked.is_file(), "there is no file {}", asked.display());
        Ok(())
    });
    if let Err(err) = is_file.await {
        return wrong(err);
    }
    let begun = me.begin("import", move |me| {
        let found = me.import(&path);
        let mut told = found.unwrap_or_else(|err| LastImport {
            problem: Some(format!("{err:#}")),
            ..LastImport::default()
        });
        (told.at, told.path) = (now_ms(), path.display().to_string());
        me.conv.keeper().told().last_import = Some(told);
        me.conv.keep_told();
        Ok(())
    });
    match begun {
        Ok(()) => (StatusCode::ACCEPTED, get_status(State(me)).await).into_response(),
        Err(refused) => refused.into_response(),
    }
}

#[cfg(test)]
mod tests;
