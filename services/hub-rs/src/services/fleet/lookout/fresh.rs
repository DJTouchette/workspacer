//! The Lookout's own folder and its fresh conversations.
//!
//! **Folder.** The Lookout starts in a folder of its own,
//! `<home>/.workspacer/lookout` (created when missing), so no project's
//! setup (its CLAUDE.md or AGENTS.md, skills, hooks, MCP servers) reaches
//! it. `agents.lookout.cwd` overrides it; an override that is missing or
//! not a folder falls back to the default, never to the home folder or a
//! project. A Provider's resume is tied to the folder the conversation
//! started in, so when the folder changes, the next open starts afresh.
//!
//! **Fresh conversation (a reset).** The recorded conversation ends and a
//! new one starts with the same doctrine; its first message from the user
//! carries the memory blocks ([`super::memory`]), "Fleet now" and "Since
//! you last looked". A reset happens when the user asks (`lookout.open`
//! with `fresh: true`), when the folder changed, and lazily, never on a
//! timer, when the user opens or writes to the Lookout and their own last
//! exchange with it is older than `agents.lookout.freshAfterIdleHours`
//! (Peer tells and the hub's digests do not count). Before the old
//! conversation ends, the summary model writes its last recap and proposes
//! a few notes (with summaries on). A message the user sends to the old
//! conversation, or one whose send makes the reset, goes to the new one.
use super::{Lookout, Record, guards::HOUR_MS, now_ms};
use crate::services::sessions::fleet_hooks::LookoutRoute;
use crate::{
    Handle,
    client::Client,
    services::{launch::agent_spawn::SpawnCoordinator, shell::config},
};
use anyhow::{Context, Result, anyhow};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use workspacer_kernel::methods;

/// Why a conversation starts afresh.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fresh {
    /// The user asked (`lookout.open` with `fresh: true`).
    Asked,
    /// The user's last exchange is older than the idle setting.
    Idle,
    /// The Lookout's folder changed since the conversation started.
    Folder,
}

impl Fresh {
    pub fn word(self) -> &'static str {
        match self {
            Self::Asked => "asked",
            Self::Idle => "idle",
            Self::Folder => "folder",
        }
    }
}

/// The default folder under `home`.
pub fn default_folder(home: &Path) -> PathBuf {
    home.join(".workspacer").join("lookout")
}

/// `configured` with a leading `~` as `home`.
fn expand(configured: &str, home: &Path) -> PathBuf {
    if configured == "~" {
        return home.to_path_buf();
    }
    match configured
        .strip_prefix("~/")
        .or_else(|| configured.strip_prefix("~\\"))
    {
        Some(rest) => home.join(rest),
        None => PathBuf::from(configured),
    }
}

/// The Lookout's folder: `configured` (`agents.lookout.cwd`) when it is an
/// existing folder other than `home` itself, else the default under `home`,
/// created when missing.
pub fn resolve_folder(configured: Option<&str>, home: &Path) -> Result<PathBuf> {
    if let Some(configured) = configured.map(str::trim).filter(|c| !c.is_empty()) {
        let path = expand(configured, home);
        if path.is_dir() && !path.components().eq(home.components()) {
            return Ok(path);
        }
        tracing::debug!(
            configured,
            "lookout: agents.lookout.cwd is not a folder; using the default"
        );
    }
    let folder = default_folder(home);
    std::fs::create_dir_all(&folder).with_context(|| {
        format!(
            "could not create the assistant's folder {}",
            folder.display()
        )
    })?;
    Ok(folder)
}

/// The user's last exchange with the Lookout was `hours` or more ago (0:
/// never). A conversation the user never wrote to is never idle.
pub fn idle_due(last_user_at: Option<i64>, hours: u64, now: i64) -> bool {
    hours > 0 && last_user_at.is_some_and(|at| now - at >= hours as i64 * HOUR_MS)
}

/// Why `record`'s conversation must start afresh now, if it must: its
/// folder is not `folder` (a record from before folders were kept counts as
/// another folder), or it is idle past `hours`.
pub fn reset_reason(record: &Record, folder: &str, hours: u64, now: i64) -> Option<Fresh> {
    if record.cwd.as_deref() != Some(folder) {
        Some(Fresh::Folder)
    } else if idle_due(record.last_user_at, hours, now) {
        Some(Fresh::Idle)
    } else {
        None
    }
}

/// Where the Lookout is launched and ended: the spawn coordinator and the
/// bus, or a fake in tests.
pub(crate) trait Launcher: Send + Sync {
    /// This hub has a launch record for `session` (it can resume it).
    fn has_record(&self, session: &str) -> bool;
    /// Launch (or, with `resumeSessionId`, resume) the Lookout.
    fn spawn(&self, params: Value) -> BoxFuture<'_, Result<Value>>;
    /// End `session` (best effort): it is no longer the Lookout.
    fn end<'a>(&'a self, session: &'a str) -> BoxFuture<'a, ()>;
}

pub(crate) struct HubLauncher {
    pub coordinator: Option<Arc<SpawnCoordinator>>,
    pub hub: Option<Handle>,
}

impl Launcher for HubLauncher {
    fn has_record(&self, session: &str) -> bool {
        self.coordinator
            .as_ref()
            .and_then(|c| c.lifecycle.record(session))
            .is_some_and(|record| !record.forgotten())
    }

    fn spawn(&self, params: Value) -> BoxFuture<'_, Result<Value>> {
        Box::pin(async move {
            let coordinator = self
                .coordinator
                .as_ref()
                .ok_or_else(|| anyhow!("this hub cannot launch sessions"))?;
            coordinator.spawn_lookout(params).await
        })
    }

    fn end<'a>(&'a self, session: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let Some(hub) = &self.hub else { return };
            let ended = async {
                let client = Client::connect_service(hub).await?;
                let result = client
                    .call_with_timeout(
                        methods::SESSIONS_CLOSE,
                        json!({"sessionId": session}),
                        Duration::from_secs(10),
                    )
                    .await;
                client.close();
                result
            }
            .await;
            if let Err(error) = ended {
                tracing::debug!(session, "lookout: could not end the old Lookout: {error:#}");
            }
        })
    }
}

impl Lookout {
    /// The home folder the Lookout's default folder is under.
    pub(crate) fn attach_home(&self, home: PathBuf) {
        let _ = self.home.set(home);
    }

    /// The watches a fresh conversation takes over from the last one.
    pub(crate) fn attach_watches(
        &self,
        watches: Arc<crate::services::fleet::thresholds::Thresholds>,
    ) {
        let _ = self.watches.set(watches);
    }

    /// Where the agents it started leave what they have to tell it.
    pub(crate) fn attach_reports(&self, reports: Arc<super::reports::Reports>) {
        let _ = self.reports.set(reports);
    }

    /// Held while something goes into the current conversation: a reset
    /// waits for it, and this for a reset in progress.
    pub(crate) async fn hold_conversation(&self) -> tokio::sync::OwnedRwLockReadGuard<()> {
        self.conversation.clone().read_owned().await
    }

    /// Launch and end the Lookout through `launcher` instead of the spawn
    /// coordinator (tests).
    #[cfg(test)]
    pub(crate) fn set_launcher(&self, launcher: Arc<dyn Launcher>) {
        let _ = self.launcher_override.set(launcher);
    }

    /// Where the Lookout is launched: the test launcher, else `coordinator`
    /// (none: this hub cannot launch, though it may still end one).
    pub(crate) fn launcher_with(
        &self,
        coordinator: Option<Arc<SpawnCoordinator>>,
    ) -> Arc<dyn Launcher> {
        if let Some(launcher) = self.launcher_override.get() {
            return launcher.clone();
        }
        Arc::new(HubLauncher {
            coordinator,
            hub: self.hub.clone(),
        })
    }

    /// The Lookout's folder now (see the module docs), created when it is
    /// the default.
    pub(crate) fn folder(&self) -> Result<PathBuf> {
        let configured = self
            .config
            .as_ref()
            .and_then(|config| config::lookout_cwd(&config.get()));
        let home = match self.home.get() {
            Some(home) => home.clone(),
            None => std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .map(PathBuf::from)
                .ok_or_else(|| anyhow!("the hub does not know the home folder"))?,
        };
        resolve_folder(configured.as_deref(), &home)
    }

    /// `agents.lookout.freshAfterIdleHours` (8 without a config).
    pub(crate) fn idle_hours(&self) -> u64 {
        self.config
            .as_ref()
            .map_or(config::DEFAULT_LOOKOUT_FRESH_AFTER_IDLE_HOURS, |config| {
                config::lookout_fresh_after_idle_hours(&config.get())
            })
    }

    /// Why the recorded conversation must start afresh now, if it must.
    pub(crate) fn reset_due(&self, record: &Record) -> Option<Fresh> {
        let folder = self.folder().ok()?;
        reset_reason(
            record,
            &folder.to_string_lossy(),
            self.idle_hours(),
            now_ms(),
        )
    }

    /// The user is about to send a message to `target`. When `target` is
    /// one of the Lookout's conversations (the current one or one a reset
    /// replaced), this waits for any reset in progress, then decides: a
    /// former conversation's message goes to the current one; the current
    /// one's, when it must start afresh (idle past the setting, or its
    /// folder changed), goes to the fresh conversation this starts. The
    /// route holds the conversation until the send is done, so a reset
    /// started meanwhile waits for it and never ends the conversation a
    /// message is going into. Any other session: nothing to do.
    ///
    /// The route runs as a task of its own: a send whose caller gives up
    /// while it starts a fresh conversation never leaves the reset
    /// halfway (a launched session nobody recorded, the old conversation
    /// still marked as retiring). What the task holds is let go once it
    /// is done. When the task itself fails (it panicked, or the runtime is
    /// going away), where the message should go is not known: it might be
    /// the conversation being ended. The send is refused rather than
    /// delivered to the session it named.
    pub(crate) async fn route(&self, target: &str) -> Result<LookoutRoute> {
        let ours = {
            let state = self.state.lock().unwrap();
            state
                .record
                .as_ref()
                .is_some_and(|r| r.session_id == target)
                || state.lookouts.contains(target)
        };
        if !ours {
            return Ok(LookoutRoute::default());
        }
        let Some(me) = self.me.upgrade() else {
            return Ok(self.route_ours(target).await);
        };
        let target = target.to_owned();
        tokio::spawn(async move { me.route_ours(&target).await })
            .await
            .map_err(|error| {
                eprintln!("lookout: routing the user's message failed: {error}");
                anyhow!(
                    "sessions.sendMessage: could not tell which of the assistant's conversations takes this message ({error}); it was not sent, send it again"
                )
            })
    }

    /// [`Lookout::route`] for one of the Lookout's conversations.
    async fn route_ours(&self, target: &str) -> LookoutRoute {
        let opening = self.opening.lock().await;
        let Some(current) = self.recorded() else {
            return LookoutRoute::default();
        };
        let mut session = current.session_id.clone();
        if self.reset_due(&current).is_some() {
            let coordinator = self.launcher.get().and_then(std::sync::Weak::upgrade);
            match self.open_locked(coordinator, super::Open::default()).await {
                Ok(opened) => {
                    if let Some(id) = opened["sessionId"].as_str() {
                        session = id.to_owned();
                    }
                }
                Err(error) => {
                    eprintln!("lookout: could not start a fresh conversation: {error:#}");
                }
            }
        }
        let hold = self.conversation.clone().read_owned().await;
        drop(opening);
        LookoutRoute {
            target: (session != target).then_some(session),
            hold: Some(Box::new(hold)),
        }
    }
}
