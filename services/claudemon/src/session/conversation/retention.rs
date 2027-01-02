//! How long chats are kept: what the user agreed to, what is due, and what
//! came of it. [`crate::daemon::retention`] does it, a little at a time.
//!
//! What keeps a chat from going by mistake:
//!
//! - **The settings are only a wish.** They are in a file that anybody can edit
//!   or lose. What the user agreed to in the app, having been told how many
//!   chats go, is kept beside the chats ([`Settings::agreed`]), and the longer
//!   of the two counts ([`in_force`]). A file that cannot be read pauses all.
//! - **The clock can jump.** What was due when the user agreed goes at once
//!   ([`Passed`]). What became due since waits until the clock has run evenly
//!   for a while ([`Keeper::tick`]), and when that is a lot at once, or every
//!   chat there is, until the user says so ([`plan`]).
//! - **Nobody uses it.** Looked at when the plan is made, and again right
//!   before a chat goes, by whoever deletes it ([`Keeper::may_go`]).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, RwLock};
use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};
use dashmap::DashMap;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};

use super::saving::Saver;
use super::ConversationStore;
use crate::store::chats::aging::{Age, Looker};
use crate::store::chats::backup::{Coming, Copied, Saved};
use crate::store::chats::{is_damage, owner};
use crate::store::Db;

#[cfg(test)]
mod tests;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// A longer period than this is as good as forever, and overflows nothing.
pub const MOST_DAYS: u32 = 36_500;
/// An earlier time than this (2001) is none.
const KNOWN_FROM: i64 = 1_000_000_000_000;
/// This far ahead of the clock a time is not yet one from the future.
const AHEAD: i64 = 5 * 60 * 1000;
/// How long the clock has to run evenly before something goes that the user was
/// not asked about.
const STEADY: Duration = Duration::from_secs(15 * 60);
/// The clock jumped when it went this much more or less than time did. A
/// computer that slept looks the same.
const JUMP_MS: i64 = 2 * 60 * 1000;
/// Tool output is cut for the first time this long after the first start of a
/// version that does it: time to choose otherwise.
const FIRST_TRIM_AFTER: i64 = 7 * DAY_MS;
/// So many chats, or a fifth of all, may become due between two looks.
const SUDDEN: usize = 3;
/// Who opened, resumed, forked or handed over a chat may still be at it.
const IN_USE_FOR: Duration = Duration::from_secs(10 * 60);

/// How long chats and the output of tools in them are kept, in days since the
/// chat was last used. `None` is forever.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    pub keep_days: Option<u32>,
    pub tool_output_days: Option<u32>,
    /// A chat is written to a backup in this folder before it expires.
    pub backup_to: Option<PathBuf>,
}

/// Until the user chooses: chats stay, tool output goes after 90 days.
impl Default for Policy {
    fn default() -> Self {
        Self {
            keep_days: None,
            tool_output_days: Some(90),
            backup_to: None,
        }
    }
}

impl Policy {
    pub fn check(&self) -> Result<()> {
        for days in [self.keep_days, self.tool_output_days]
            .into_iter()
            .flatten()
        {
            ensure!(
                (1..=MOST_DAYS).contains(&days),
                "a period is between 1 and {MOST_DAYS} days"
            );
        }
        if let Some(folder) = &self.backup_to {
            ensure!(
                folder.is_absolute(),
                "the folder for backups needs its whole path"
            );
        }
        Ok(())
    }
}

/// Who runs this engine: the hub, which has the settings, knows which sessions
/// somebody still wants, and deletes one as it does from History.
pub trait Host: Send + Sync + 'static {
    /// The settings as they are now. An error (a file that cannot be read)
    /// pauses everything.
    fn wish(&self) -> Result<Policy, String>;
    /// The sessions that are not to expire now, whatever their age: open,
    /// waiting, with something unsent, taking part in something. An error
    /// means that nothing may.
    fn wanted(&self) -> BoxFuture<'_, anyhow::Result<HashSet<String>>>;
    /// Delete `session` from History for good, as the user does there, unless
    /// it became wanted meanwhile (`false`). It comes back to this engine's
    /// `POST /sessions/:id/forget`.
    fn delete<'a>(&'a self, session: &'a str) -> BoxFuture<'a, anyhow::Result<bool>>;
}

/// The longer of two periods.
fn longer(a: Option<u32>, b: Option<u32>) -> Option<u32> {
    Some(a?.max(b?))
}

/// Whether `a` is the shorter one.
fn is_shorter(a: Option<u32>, than: Option<u32>) -> bool {
    a.is_some_and(|a| than.is_none_or(|than| a < than))
}

impl Policy {
    /// Whether something goes sooner by this than by `other`.
    pub fn is_shorter(&self, other: &Self) -> bool {
        is_shorter(self.keep_days, other.keep_days)
            || is_shorter(self.tool_output_days, other.tool_output_days)
    }

    /// Whether to agree to this after `agreed` lets chats go, and tool output:
    /// for a shorter period, without the backup they wait for, or as they were
    /// `held` to be asked about.
    pub fn releases(&self, agreed: &Self, held: Held) -> (bool, bool) {
        let no_backup = self.backup_to.is_none() && agreed.backup_to.is_some();
        (
            held.chats > 0 || no_backup || is_shorter(self.keep_days, agreed.keep_days),
            held.tool_outputs > 0 || is_shorter(self.tool_output_days, agreed.tool_output_days),
        )
    }
}

/// What holds when the settings say `wish` and the user agreed to `agreed`:
/// never less than either. A backup that one of them asks for is made.
pub fn in_force(wish: &Policy, agreed: &Policy) -> Policy {
    Policy {
        keep_days: longer(wish.keep_days, agreed.keep_days),
        tool_output_days: longer(wish.tool_output_days, agreed.tool_output_days),
        backup_to: wish.backup_to.clone().or_else(|| agreed.backup_to.clone()),
    }
}

/// Everything last used before these times (Unix ms) may go: the user was told
/// how much that is, or it went little by little. Of a chat that was saved only
/// after `*_at`, such as one imported since, nobody was told.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Passed {
    pub chats: i64,
    pub chats_at: i64,
    pub tool_output: i64,
    pub tool_output_at: i64,
}

/// What is kept beside the chats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub agreed: Policy,
    pub passed: Passed,
    /// Tool output is cut from then on, Unix ms.
    pub trims_from: i64,
    /// When chats were last written to a backup to expire, Unix ms.
    pub backed_up_at: i64,
}

const AGREED: &str = "agreed";
const PASSED: &str = "passed";
const TRIMS_FROM: &str = "trims_from";
const BACKED_UP_AT: &str = "backed_up_at";
const TOLD: &str = "told";

impl Settings {
    /// As they are beside the chats, or how they begin. What cannot be read was
    /// written by another version: an error, and nothing goes.
    fn read(from: &Looker, ages: &[Age], now: i64) -> Result<(Self, bool)> {
        let Some(agreed) = from.setting(AGREED)? else {
            return Ok((Self::first(ages, now), true));
        };
        let other = "what was agreed about keeping chats cannot be read";
        let number = |key| -> Result<i64> {
            let value = from.setting(key)?;
            value.map_or(Ok(0), |value| value.parse().context(other))
        };
        let passed = from.setting(PASSED)?;
        let mut found = Self {
            agreed: serde_json::from_str(&agreed).context(other)?,
            passed: passed
                .map_or(Ok(Passed::default()), |it| serde_json::from_str(&it))
                .context(other)?,
            trims_from: number(TRIMS_FROM)?,
            backed_up_at: number(BACKED_UP_AT)?,
        };
        found.agreed.check()?;
        // Noted while the clock was ahead.
        found.trims_from = found.trims_from.min(now + FIRST_TRIM_AFTER);
        if found.backed_up_at > now {
            found.backed_up_at = 0;
        }
        found.passed = found.passed.at_most(&found.agreed, now);
        Ok((found, false))
    }

    /// The user wants things kept longer than before, and was not asked. `was`:
    /// what held when that was seen.
    pub fn lengthen(&mut self, longer: &Policy, was: &Policy, now: i64) {
        if self.agreed == *was {
            self.agreed = in_force(longer, was);
            self.passed = self.passed.at_most(&self.agreed, now);
        }
    }

    fn agree(&mut self, policy: Policy, held: Held, now: i64) {
        let (was, all) = (self.passed, Passed::all_of(&policy, now));
        let kept = was.at_most(&policy, now);
        let (chats, output) = policy.releases(&self.agreed, held);
        let (of_chats, of_output) = (
            if chats { all } else { kept },
            if output { all } else { kept },
        );
        self.passed = Passed {
            chats: of_chats.chats,
            chats_at: of_chats.chats_at,
            tool_output: of_output.tool_output,
            tool_output_at: of_output.tool_output_at,
        };
        if output {
            // Whoever chose has had the time to.
            self.trims_from = self.trims_from.min(now);
        }
        if policy.backup_to != self.agreed.backup_to || chats {
            self.backed_up_at = 0;
        }
        self.agreed = policy;
    }

    /// All that `policy` has no use for at `now` is gone.
    pub fn went(&mut self, policy: &Policy, now: i64) {
        if self.agreed == *policy {
            self.passed = Passed::all_of(policy, now);
        }
    }

    fn first(ages: &[Age], now: i64) -> Self {
        let agreed = Policy::default();
        // Should the clock be ahead on this very day, nothing says so but that
        // the chats are all old.
        let newest = ages.iter().map(|age| age.last_at);
        let newest = newest.filter(|at| *at <= now + AHEAD).max().unwrap_or(0);
        let passed = Passed {
            tool_output: cutoff(agreed.tool_output_days, now.min(newest + DAY_MS)),
            // The release note told of it, and all earlier chats come in now.
            tool_output_at: now + FIRST_TRIM_AFTER,
            ..Passed::default()
        };
        Self {
            agreed,
            passed,
            trims_from: now + FIRST_TRIM_AFTER,
            backed_up_at: 0,
        }
    }
}

/// Before this time a chat is older than `days`.
fn cutoff(days: Option<u32>, now: i64) -> i64 {
    days.map_or(0, |days| (now - i64::from(days) * DAY_MS).max(0))
}

impl Passed {
    fn at_most(self, policy: &Policy, now: i64) -> Self {
        Self {
            chats: self.chats.min(cutoff(policy.keep_days, now)),
            chats_at: self.chats_at.min(now),
            tool_output: self.tool_output.min(cutoff(policy.tool_output_days, now)),
            tool_output_at: self.tool_output_at.min(now + FIRST_TRIM_AFTER),
        }
    }

    fn all_of(policy: &Policy, now: i64) -> Self {
        Self {
            chats: cutoff(policy.keep_days, now),
            chats_at: now,
            tool_output: cutoff(policy.tool_output_days, now),
            tool_output_at: now,
        }
    }
}

/// A session whose time has come.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Due {
    pub session: String,
    /// When it was last used, and when its chat was first saved, Unix ms.
    pub used_at: i64,
    pub saved_at: i64,
}

/// How many wait for the user, so many of them being due at once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Held {
    pub chats: usize,
    pub tool_outputs: usize,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub expire: Vec<Due>,
    pub trim: Vec<Due>,
    pub held: Held,
}

/// What a plan is made from.
pub struct Facts<'a> {
    pub ages: &'a [Age],
    /// When each session of History was last active, Unix ms.
    pub history: &'a HashMap<String, i64>,
    pub now: i64,
}

/// When a session was last used: by its chats, by History, or by being put back
/// from a backup. `None` when that is not known, or not yet.
fn used_at(age: &Age, history: Option<i64>, now: i64) -> Option<i64> {
    let times = [
        Some(age.first_at),
        Some(age.last_at),
        history,
        age.restored_at,
    ];
    let times = || times.iter().flatten().copied();
    let known = times().all(|at| (KNOWN_FROM..=now + AHEAD).contains(&at));
    times().max().filter(|_| known)
}

/// All that `policy` has no more use for, chats and, of the others, tool
/// output, oldest first.
pub fn due(facts: &Facts<'_>, policy: &Policy) -> (Vec<Due>, Vec<Due>) {
    let (mut expire, mut trim) = (Vec::new(), Vec::new());
    for age in facts.ages {
        let history = facts.history.get(&age.session_id).copied();
        let Some(used_at) = used_at(age, history, facts.now) else {
            continue;
        };
        let due = || Due {
            session: age.session_id.clone(),
            used_at,
            saved_at: age.saved_at,
        };
        if used_at < cutoff(policy.keep_days, facts.now) {
            expire.push(due());
        } else if age.untrimmed && used_at < cutoff(policy.tool_output_days, facts.now) {
            trim.push(due());
        }
    }
    for due in [&mut expire, &mut trim] {
        due.sort_by(|a, b| (a.used_at, &a.session).cmp(&(b.used_at, &b.session)));
    }
    (expire, trim)
}

/// What goes now. `steady`: the clock ran evenly of late.
pub fn plan(
    facts: &Facts<'_>,
    policy: &Policy,
    settings: &Settings,
    steady: bool,
    wanted: impl Fn(&str) -> bool,
) -> Plan {
    let (mut expire, mut trim) = due(facts, policy);
    for due in [&mut expire, &mut trim] {
        due.retain(|due| !wanted(&due.session));
    }
    if facts.now < settings.trims_from {
        trim.clear();
    }
    let all = facts.ages.iter().filter(|age| !wanted(&age.session_id));
    let all = all.count();
    let go = |due: Vec<Due>, passed: i64, told_at: i64| {
        let count = due.len();
        let (mut go, new): (Vec<_>, Vec<_>) =
            (due.into_iter()).partition(|due| due.used_at < passed && due.saved_at <= told_at);
        let sudden = new.len() > SUDDEN.max(all / 5) || !new.is_empty() && count == all;
        match (steady, sudden) {
            (_, true) => (go, new.len()),
            (true, false) => {
                go.extend(new);
                (go, 0)
            }
            (false, false) => (go, 0),
        }
    };
    let (expire, chats) = go(expire, settings.passed.chats, settings.passed.chats_at);
    let (trim, tool_outputs) = go(
        trim,
        settings.passed.tool_output,
        settings.passed.tool_output_at,
    );
    Plan {
        expire,
        trim,
        held: Held {
            chats,
            tool_outputs,
        },
    }
}

/// What is being done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Work {
    /// `backup`, `import`, `expiry` or `tool_output`.
    pub what: &'static str,
    pub done: usize,
    pub of: usize,
}

/// What came of the last time something went.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Last {
    pub at: i64,
    pub chats: usize,
    pub tool_outputs: usize,
    /// How much shorter the file with the chats is since.
    pub freed_bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LastBackup {
    pub at: i64,
    pub path: String,
    pub chats: usize,
    /// Chats that could not be read, and are not in it.
    pub failed: usize,
    pub bytes: u64,
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LastImport {
    pub at: i64,
    pub path: String,
    pub added: usize,
    /// These were here already, and stayed as they are.
    pub there: usize,
    pub failed: usize,
    pub problem: Option<String>,
}

/// What can be told about it all, kept over a restart but for the first ones.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Told {
    #[serde(skip)]
    pub work: Option<Work>,
    #[serde(skip)]
    pub problem: Option<String>,
    #[serde(skip)]
    pub held: Held,
    pub last: Option<Last>,
    pub last_backup: Option<LastBackup>,
    pub last_import: Option<LastImport>,
}

/// When the clock was last looked at, and since when it runs evenly.
#[derive(Clone, Copy)]
struct Clock {
    looked: Instant,
    wall: i64,
    even_since: Instant,
}

/// What this engine run knows about keeping chats.
#[derive(Default)]
pub struct Keeper {
    host: RwLock<Option<Arc<dyn Host>>>,
    /// Where agents that outlive their engine are recorded, and whether there
    /// is to be a host: until it is there, nothing goes.
    place: OnceLock<(PathBuf, bool)>,
    /// Held to change what is kept in [`Settings`].
    settings: Mutex<()>,
    told: Mutex<Told>,
    clock: Mutex<Option<Clock>>,
    /// Sessions that are about to expire, and when each was last used.
    expiring: DashMap<String, i64>,
    /// Which chats are in a backup to expire, and in which file, until they are
    /// gone.
    pub(crate) copies: Mutex<HashMap<String, (PathBuf, Copied)>>,
    /// Who was opened, resumed, forked or handed over of late.
    touched: DashMap<String, Instant>,
    /// The chats are up to their providers' files, so their times are right.
    brought_up: AtomicBool,
    /// Something is to be looked at now.
    pub(crate) wake: tokio::sync::Notify,
    /// One thing at a time: a look at what is due, a backup, an import.
    pub(crate) turn: tokio::sync::Mutex<()>,
    /// So many wait for it: what can go on later makes way.
    pub(crate) waiting: AtomicUsize,
    /// A backup or an import somebody asked for is not over.
    pub(crate) asked: AtomicBool,
    /// What was accepted and shows no progress yet, as [`Work::what`].
    pub(crate) pending: Mutex<Option<&'static str>>,
}

impl Keeper {
    pub fn set_up(&self, shims: PathBuf, hosted: bool) {
        let _ = self.place.set((shims, hosted));
    }

    pub fn shims(&self) -> &Path {
        self.place.get().map_or(Path::new(""), |(shims, _)| shims)
    }

    pub fn is_hosted(&self) -> bool {
        self.place.get().is_some_and(|(_, hosted)| *hosted)
    }

    pub fn set_host(&self, host: Arc<dyn Host>) {
        *self.host.write().unwrap_or_else(PoisonError::into_inner) = Some(host);
    }

    pub fn host(&self) -> Option<Arc<dyn Host>> {
        let host = self.host.read().unwrap_or_else(PoisonError::into_inner);
        host.clone()
    }

    fn changes(&self) -> MutexGuard<'_, ()> {
        self.settings.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn told(&self) -> MutexGuard<'_, Told> {
        self.told.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What goes on, or is about to.
    pub fn work(&self) -> Option<Work> {
        let pending = *self.pending();
        let pending = pending.map(|what| Work {
            what,
            done: 0,
            of: 0,
        });
        self.told().work.clone().or(pending)
    }

    pub(crate) fn pending(&self) -> MutexGuard<'_, Option<&'static str>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Somebody begins to use the chat of `session`: to show it, to go on with
    /// it, to fork it or to hand it over.
    pub fn touch(&self, session: &str) {
        self.touched.retain(|_, at| at.elapsed() < IN_USE_FOR);
        self.touched.insert(session.to_owned(), Instant::now());
    }

    pub fn is_in_use(&self, session: &str) -> bool {
        let at = self.touched.get(session);
        at.is_some_and(|at| at.elapsed() < IN_USE_FOR)
    }

    pub fn set_brought_up(&self) {
        self.brought_up.store(true, Ordering::Relaxed);
        self.wake.notify_one();
    }

    pub fn is_brought_up(&self) -> bool {
        self.brought_up.load(Ordering::Relaxed)
    }

    /// Look at the clock, every minute or so. Whether it ran evenly of late.
    pub fn tick(&self, wall: i64) -> bool {
        self.tick_at(Instant::now(), wall)
    }

    fn tick_at(&self, looked: Instant, wall: i64) -> bool {
        let mut clock = self.clock.lock().unwrap_or_else(PoisonError::into_inner);
        let even_since = match *clock {
            Some(was) => {
                let passed = looked.duration_since(was.looked).as_millis() as i64;
                let jumped = (wall - was.wall - passed).abs() > JUMP_MS;
                if jumped {
                    looked
                } else {
                    was.even_since
                }
            }
            None => looked,
        };
        *clock = Some(Clock {
            looked,
            wall,
            even_since,
        });
        looked.duration_since(even_since) >= STEADY
    }

    /// `session`, last used at `used_at`, is about to be deleted for its age.
    pub fn expires(self: &Arc<Self>, session: &str, used_at: i64) -> Expiring {
        self.expiring.insert(session.to_owned(), used_at);
        Expiring(self.clone(), session.to_owned())
    }

    /// When `session` was last used, if it is being deleted for its age.
    pub fn expiring(&self, session: &str) -> Option<i64> {
        self.expiring.get(session).map(|at| *at)
    }
}

pub struct Expiring(Arc<Keeper>, String);

impl Drop for Expiring {
    fn drop(&mut self) {
        self.0.expiring.remove(&self.1);
    }
}

pub(crate) fn now_ms() -> i64 {
    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
}

/// What came of taking tool output out of some of a chat.
#[derive(Debug, PartialEq, Eq)]
pub enum Trimmed {
    /// There is more; go on after this item. Whether something was taken out.
    Next(u64, bool),
    Done(bool),
    /// Somebody uses it, or it changed: another time.
    Busy,
}

/// What came of one chat of a backup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Came {
    /// Some of it was written; there is more.
    Partly,
    In,
    /// There is one of it here.
    There,
}

/// All of this blocks.
impl ConversationStore {
    pub fn keeper(&self) -> &Arc<Keeper> {
        &self.keeper
    }

    fn aging(&self) -> Result<&Arc<Saver>> {
        let no = || {
            anyhow::anyhow!(
                "{}",
                self.chats_problem()
                    .unwrap_or_else(|| "chats are not saved".into())
            )
        };
        self.saver().ok_or_else(no)
    }

    pub fn looker(&self) -> Result<Looker> {
        self.aging()?.db.looker()
    }

    /// What was agreed to, and noted on the first look.
    pub fn retention_settings(&self, from: &Looker, ages: &[Age], now: i64) -> Result<Settings> {
        let (settings, new) = Settings::read(from, ages, now)?;
        if !new {
            return Ok(settings);
        }
        let _one = self.keeper.changes();
        let (settings, new) = Settings::read(from, ages, now)?;
        if new {
            self.keep_retention_settings(&settings)?;
        }
        Ok(settings)
    }

    /// What the user agreed to last.
    pub fn agreed(&self) -> Result<Policy> {
        Ok(Settings::read(&self.looker()?, &[], now_ms())?.0.agreed)
    }

    /// Change what is kept beside the chats, as it is at that moment.
    pub fn change_retention(&self, change: impl FnOnce(&mut Settings, i64)) -> Result<Settings> {
        let _one = self.keeper.changes();
        let (from, now) = (self.looker()?, now_ms());
        let (mut settings, _) = Settings::read(&from, &[], now)?;
        change(&mut settings, now);
        self.keep_retention_settings(&settings)?;
        Ok(settings)
    }

    fn keep_retention_settings(&self, settings: &Settings) -> Result<()> {
        let mut writer = self.aging()?.db.writer();
        // The policy last: without it, none of the others counts.
        writer.set_setting(PASSED, Some(&serde_json::to_string(&settings.passed)?))?;
        writer.set_setting(TRIMS_FROM, Some(&settings.trims_from.to_string()))?;
        writer.set_setting(BACKED_UP_AT, Some(&settings.backed_up_at.to_string()))?;
        writer.set_setting(AGREED, Some(&serde_json::to_string(&settings.agreed)?))
    }

    pub fn set_retention_setting(&self, key: &str, value: Option<&str>) -> Result<()> {
        self.aging()?.db.writer().set_setting(key, value)
    }

    /// The user agrees to `policy`, and so to all that is due by it now when it
    /// is shorter, as they were told how much that is. `held`: they were asked
    /// about what is held.
    pub fn agree(&self, policy: Policy, held: Held) -> Result<()> {
        policy.check()?;
        self.change_retention(move |settings, now| settings.agree(policy, held, now))?;
        Ok(())
    }

    /// The engine is stopping, and saves nothing more.
    pub fn stops(&self) -> bool {
        self.saver().is_some_and(|saver| saver.is_closed())
    }

    /// Whether `session` was deleted, and is only not out of the file yet.
    pub fn is_gone(&self, session: &str) -> bool {
        self.is_deleting(session) || self.saver().is_some_and(|it| it.db.is_hidden(session))
    }

    /// Keep what can be told over a restart.
    pub fn keep_told(&self) {
        let told = self.keeper.told().clone();
        let kept = || -> Result<()> {
            let json = serde_json::to_string(&told)?;
            self.aging()?.db.writer().set_setting(TOLD, Some(&json))
        };
        if let Err(err) = kept() {
            tracing::warn!(?err, "what came of keeping chats was not noted");
        }
    }

    pub fn restore_told(&self) {
        let kept = || -> Result<Option<Told>> {
            let json = self.looker()?.setting(TOLD)?;
            Ok(json.and_then(|json| serde_json::from_str(&json).ok()))
        };
        if let Ok(Some(kept)) = kept() {
            *self.keeper.told() = kept;
        }
    }

    /// Whether the chat of `session` is one that this version saves, and no
    /// reader was told that it is gone.
    pub fn is_served(&self, session: &str) -> bool {
        self.saver()
            .is_some_and(|saver| saver.db.is_served(session))
    }

    /// Whether nobody is at the chats of `session`: no log of it or of one of
    /// its subagents, no import, and nobody who began to use it of late.
    pub fn is_left(&self, session: &str) -> bool {
        let busy = self.logs.iter().any(|log| owner(log.key()).0 == session)
            || self.imports.iter().any(|one| owner(one.key()).0 == session);
        !busy && !self.keeper.is_in_use(session) && !self.is_deleting(session)
    }

    /// Whether `session`, which is to be deleted for its age, is still as old as
    /// it was when that was decided, and nobody's. `history`: when its row says
    /// that it was last active, Unix ms.
    pub fn may_go(&self, session: &str, used: i64, history: Option<i64>) -> Result<bool> {
        if !self.is_left(session) || !self.is_served(session) {
            return Ok(false);
        }
        let age = self.looker()?.age(session)?;
        let now = now_ms();
        Ok(age.and_then(|age| used_at(&age, history, now)) == Some(used))
    }

    /// Take the tool output out of the next part of the chat `key`, after the
    /// item `through`.
    pub fn trim_part(
        &self,
        from: &Looker,
        key: &str,
        through: u64,
        bytes: usize,
    ) -> Result<Trimmed> {
        let Some(outputs) = from.outputs(key, through, bytes)? else {
            return Ok(Trimmed::Done(false));
        };
        let bodies: Vec<(u64, String)> = (outputs.items.iter())
            .filter_map(|item| Some((item.id, super::trim::trimmed(item)?)))
            .collect();
        let saver = self.aging()?;
        // Who opens the chat waits for this one part, and then sees it.
        let _step = self.all_imports.step();
        if !self.is_left(owner(key).0) {
            return Ok(Trimmed::Busy);
        }
        let trimmed = saver
            .db
            .writer()
            .trim(key, outputs.head, &bodies, outputs.through)?;
        Ok(match (trimmed, outputs.more) {
            (false, _) => Trimmed::Busy,
            (true, true) => Trimmed::Next(outputs.through, !bodies.is_empty()),
            (true, false) => Trimmed::Done(!bodies.is_empty()),
        })
    }

    /// Blank what was taken out also where the store keeps its last writes, and
    /// have the file end where it does now. Once nobody reads for a moment.
    pub fn empty_chats_log(&self) -> Result<()> {
        let saver = self.aging()?;
        for _ in 0..20 {
            if saver.db.writer().empty_log() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        saver.tidy_in(Duration::ZERO);
        Ok(())
    }

    /// Give up to `pages` of the file back to the disk: how many bytes.
    pub fn give_back(&self, pages: i64) -> Result<u64> {
        self.aging()?.db.writer().give_back(pages)
    }

    /// How long the file with the chats is.
    pub fn chats_size(&self) -> Result<u64> {
        self.looker()?.size()
    }

    pub fn is_as_copied(
        &self,
        from: &Looker,
        session: &str,
        facts: Option<&str>,
        copied: &Copied,
    ) -> Result<bool> {
        (self.aging()?.db).is_as_copied(from, session, facts, copied)
    }

    /// Write the next part of `coming`, about `bytes`, or show it once it is
    /// all there. A session that was deleted comes back whole by this, and its
    /// age counts from now.
    pub fn bring_back(
        &self,
        state: &Db,
        from: &Saved,
        session: &str,
        coming: &mut Coming,
        bytes: usize,
        is_saved: impl Fn(Option<&str>) -> bool,
    ) -> Result<Came> {
        let saver = self.aging()?;
        if saver.db.is_hidden(session) {
            // Deleted, and only not out of the file yet.
            ensure!(
                saver.delete(session)?,
                "its deleted chat is not out of the file yet"
            );
        }
        let there = || -> Result<bool> {
            Ok(self.logs.iter().any(|log| owner(log.key()).0 == session)
                || self.imports.contains_key(session)
                || saver.db.writer().has_chat(session)?)
        };
        if there()? {
            return Ok(Came::There);
        }
        let whole = saver.db.writer().bring_part(from, coming, bytes)?;
        if !whole {
            return Ok(Came::Partly);
        }
        let _step = self.all_imports.step();
        if there()? {
            return Ok(Came::There);
        }
        // Else the next start would delete it again.
        state.clear_deleted_sessions(&[session.to_owned()])?;
        let mut writer = saver.db.writer();
        if !writer.bring_in(session)? {
            return Ok(Came::There);
        }
        if !is_saved(coming.provider()) {
            writer.leave_alone(session);
        }
        drop(writer);
        saver.index.written();
        self.deleted.remove(session);
        self.all_imports.deleting.remove(session);
        self.all_imports.forget_note(session);
        Ok(Came::In)
    }

    /// Take out what an import of a backup that was cut off left. Whether that
    /// was all.
    pub fn drop_unfinished(&self) -> Result<bool> {
        self.aging()?.db.writer().drop_unfinished(1 << 20)
    }

    /// Have every saved chat in History.
    pub fn list_all(&self) -> Result<()> {
        let saver = self.aging()?;
        let noted = saver.state.deleted_sessions()?.into_iter().collect();
        saver.restore_history(&noted)
    }

    /// Whatever failed, `err` may say that the file with the chats is damaged.
    pub fn note_chats_damage(&self, err: &anyhow::Error) {
        if let Some(saver) = self.saver().filter(|_| is_damage(err)) {
            saver.note_damage(err);
        }
    }
}
