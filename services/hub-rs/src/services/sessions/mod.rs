//! Sessions: the live roster and everything a client does to a running
//! session.
//!
//! Owns the **Session** read side (**Snapshots**, the roster), **live
//! controls** (interrupt, permission mode, model), **Pending-request**
//! decisions, the **Message queue**, terminals, live conversation streams,
//! uploads and image previews, discovery of resumable sessions, the
//! external-daemon bridge, and the shared **open / seen / archive / kept**
//! sets. `service` is the session service itself (the `sessions.*` calls
//! against the engine).
//!
//! Bus namespaces: `sessions.*` (including a session's pull request link,
//! `sessions.linkPullRequest`, `sessions.unlinkPullRequest` and
//! `sessions.pullRequest`), `sessionOpen.*`, `sessionSeen.*`,
//! `sessionArchive.*`, `terminals.*`, `files.*` (uploads). The live controls
//! also compose Launch's `launch.handoff*Brief`, which Launch registers.
pub mod agent_ops;
pub mod discovery;
pub mod external_claudemon;
pub(crate) mod fleet_hooks;
pub mod image_preview;
pub mod kept_sessions;
pub mod live_controls;
pub mod live_streams;
pub mod message_queue;
pub mod roster;
pub mod row;
pub mod service;
pub mod session_archive;
pub mod session_open;
pub mod session_seen;
pub mod snapshots;
pub mod terminals;
pub mod uploads;

use crate::{
    Handle, Registrar,
    services::{Services, namespaces::Context},
};
use std::{path::Path, sync::Arc, time::Instant};
use workspacer_kernel::{SessionId, methods};

/// The shared open, seen and archive sets of a hub with a data directory.
/// Built with the shared services: the roster and the runtime read the open
/// set.
pub(crate) struct ViewSets {
    pub archive: Arc<session_archive::SessionArchive>,
    pub open: Arc<session_open::SessionOpen>,
    pub unseen: Arc<session_seen::SessionSeen>,
}

impl ViewSets {
    pub(crate) fn open(directory: &Path, handle: &Handle) -> Self {
        let archive = Arc::new(session_archive::SessionArchive::open(
            Some(directory.join("session-archive.json")),
            Some(handle.clone()),
        ));
        // The shared open set (see `session_open`): every client's Paused
        // sessions, and the roster always lists its members. Seeded once from
        // native's legacy per-device `kept_open` settings.
        let open = Arc::new(session_open::SessionOpen::open(
            Some(directory.join("session-open.json")),
            Some(handle.clone()),
            Some(archive.clone()),
            kept_sessions::settings_path(),
        ));
        // Finished turns nobody has opened yet: shared view state, fed by the
        // open set's observation.
        let unseen = Arc::new(session_seen::SessionSeen::open(
            Some(directory.join("session-seen.json")),
            Some(handle.clone()),
        ));
        open.set_unseen(unseen.clone());
        Self {
            archive,
            open,
            unseen,
        }
    }
}

/// Registers Sessions: uploads, the shared open/seen/archive sets (with a data
/// directory), discovery and idle shutdown (on a configured hub), terminals,
/// the session service and live controls.
pub(crate) async fn install(
    registrar: &mut Registrar,
    services: &Services,
) -> anyhow::Result<Option<tokio::task::JoinHandle<anyhow::Result<()>>>> {
    registrar.enter(Context::Sessions);
    let host = &services.host;
    let handle = &services.handle;
    uploads::install_front(registrar, host.uploads_to_worker, handle.clone());
    if let Some(sets) = &services.view_sets {
        install_view_sets(registrar, sets, services);
    }
    if let (Some(_), Some(config)) = (services.configured_dir(), services.config.clone()) {
        uploads::install(registrar);
        // The sidebar cleanup prompt's threshold (`sessions.cleanupThreshold`).
        if let Some(open) = services.session_open() {
            open.set_config(config.clone());
        }
        // Idle shutdown (`sessions.idleShutdownMinutes`): the embedded engine
        // reads it live on each idle sweep. See `idle_shutdown_after`.
        if let Some(engine) = &host.engine {
            let config = config.clone();
            let source: claudemon::session::store::IdleShutdownSource =
                Arc::new(move || idle_shutdown_after(&config.get()));
            if let Err(error) = engine.set_idle_shutdown_source(source) {
                eprintln!("idle shutdown unavailable: {error:#}");
            }
        }
        if let Some(home) = host.home_dir.clone() {
            discovery::install(registrar, home);
        }
    }
    if let Some(terminals) = services.terminals.clone() {
        terminals::install(registrar, terminals);
    }
    if let Some(open) = services.session_open() {
        open.start(
            handle.clone(),
            services.terminals.clone(),
            services.session_snapshots.clone(),
        );
    }
    let started = Instant::now();
    let session_task = service::install(registrar, services).await?;
    tracing::info!(
        stage = "sessions",
        elapsed_ms = started.elapsed().as_millis() as u64,
        "hub startup"
    );
    live_controls::install(registrar, services);
    registrar.leave();
    Ok(session_task)
}

/// The shared open, seen and archive sets, and the kept list they serve.
fn install_view_sets(registrar: &mut Registrar, sets: &ViewSets, services: &Services) {
    let (archive, open, unseen) = (sets.archive.clone(), sets.open.clone(), sets.unseen.clone());
    let get_unseen = unseen.clone();
    registrar
        .handler(methods::SESSION_SEEN_GET, move |_, _| {
            let service = get_unseen.clone();
            async move { Ok(service.get()) }
        })
        .typed(
            methods::SESSION_SEEN_MARK,
            move |_, params: session_seen::Mark| {
                let service = unseen.clone();
                async move { tokio::task::spawn_blocking(move || service.mark(params)).await? }
            },
        );
    // Archive is shared view state, like the layout: every client of this hub
    // hides the same sessions. It never touches a session's lifecycle.
    // Archiving also lets the session go from the open set.
    let get = archive.clone();
    // Restore puts a session back on the sidebar, marked ended unless it is
    // known to be live: in the embedded projection, or observed live on the
    // bus (another provider's rows). A live one clears the mark on its next
    // snapshot anyway.
    let projection = services.session_snapshots.clone();
    let live_check = {
        let open = open.clone();
        move |id: &str| {
            open.observed_live(id)
                || projection.read().unwrap().get(id).is_some_and(|row| {
                    roster::live(row) || roster::starting(row, &roster::Ctx::default())
                })
        }
    };
    let set_archive = archive.clone();
    let set_open = open.clone();
    let set_live = live_check.clone();
    let many_archive = archive.clone();
    let many_open = open.clone();
    let many_live = live_check.clone();
    registrar
        .handler(methods::SESSION_ARCHIVE_GET, move |_, _| {
            let service = get.clone();
            async move { Ok(service.get()) }
        })
        .typed(
            methods::SESSION_ARCHIVE_SET,
            move |_, params: session_archive::Set| {
                let service = set_archive.clone();
                let open = set_open.clone();
                let live = set_live.clone();
                async move {
                    tokio::task::spawn_blocking(move || {
                        let before = service.get()["version"].clone();
                        let document = service.set(params.clone())?;
                        // Only an accepted change moves the sidebar.
                        if document["version"] != before
                            && let Some(id) = params.session_id.as_ref().map(SessionId::as_str)
                        {
                            if params.archived == Some(true) {
                                open.forget(id);
                            } else {
                                open.restore(id, live(id));
                            }
                        }
                        Ok(document)
                    })
                    .await?
                }
            },
        )
        // Bulk Hide/Unhide as ONE archive change (a cleanup's Undo).
        .handler(methods::SESSION_ARCHIVE_SET_MANY, move |_, params| {
            let service = many_archive.clone();
            let open = many_open.clone();
            let live = many_live.clone();
            async move {
                tokio::task::spawn_blocking(move || {
                    let (document, changed) = service.set_many(params.clone())?;
                    if params["archived"] == true {
                        open.forget_many(&changed);
                    } else {
                        open.restore_many(&changed, |id| live(id));
                    }
                    Ok(document)
                })
                .await?
            }
        });
    let get = open.clone();
    let snooze = open.clone();
    let cleanup_open = open.clone();
    let cleanup_archive = archive.clone();
    registrar
        .handler(methods::SESSION_OPEN_GET, move |_, _| {
            let service = get.clone();
            async move { Ok(service.get()) }
        })
        .handler(methods::SESSION_OPEN_SNOOZE_CLEANUP, move |_, _| {
            let service = snooze.clone();
            async move { tokio::task::spawn_blocking(move || service.snooze_cleanup()).await? }
        })
        // Hide every counted ended session (optionally only those whose end
        // is at least `olderThanMs` old) as ONE archive change; never Paused
        // or live sessions. `dryRun` only reports.
        .handler(methods::SESSION_OPEN_CLEANUP, move |_, params| {
            let open = cleanup_open.clone();
            let archive = cleanup_archive.clone();
            async move {
                let older = match &params["olderThanMs"] {
                    serde_json::Value::Null => None,
                    value => Some(value.as_i64().filter(|ms| *ms >= 0).ok_or_else(|| {
                        anyhow::anyhow!(
                            "sessionOpen.cleanup: olderThanMs must be a non-negative number"
                        )
                    })?),
                };
                let dry_run = match &params["dryRun"] {
                    serde_json::Value::Null => false,
                    value => value.as_bool().ok_or_else(|| {
                        anyhow::anyhow!("sessionOpen.cleanup: dryRun must be a boolean")
                    })?,
                };
                tokio::task::spawn_blocking(move || {
                    let ids = open.cleanup_candidates(older);
                    if dry_run {
                        return Ok(serde_json::json!({"wouldHide": ids}));
                    }
                    let (_, hidden) = archive.set_ids(&ids, true)?;
                    open.forget_many(&hidden);
                    Ok(serde_json::json!({"hidden": hidden}))
                })
                .await?
            }
        })
        // Historical shape (`{sessions:[{sessionId,since}]}`, newest first),
        // now served from the hub's open set: open, unended ids.
        .handler(methods::SESSIONS_KEPT, move |_, _| {
            let service = open.clone();
            async move { Ok(service.kept()) }
        });
}

/// Minutes a quiet Claude or Codex session keeps its process when hub config
/// does not set `sessions.idleShutdownMinutes`.
pub(crate) const DEFAULT_IDLE_SHUTDOWN_MINUTES: u64 = 30;

/// `sessions.idleShutdownMinutes` as the engine's idle threshold: absent or
/// unreadable means the default, `0` turns idle shutdown off. An idle-stopped
/// session reads Paused and resumes, same conversation, on its next message.
pub(crate) fn idle_shutdown_after(config: &serde_json::Value) -> Option<std::time::Duration> {
    let minutes = match &config["sessions"]["idleShutdownMinutes"] {
        serde_json::Value::Number(n) => n
            .as_u64()
            .or_else(|| n.as_f64().filter(|m| *m >= 0.0).map(|m| m.round() as u64))
            .unwrap_or(DEFAULT_IDLE_SHUTDOWN_MINUTES),
        _ => DEFAULT_IDLE_SHUTDOWN_MINUTES,
    };
    (minutes > 0).then(|| std::time::Duration::from_secs(minutes.saturating_mul(60)))
}

#[cfg(test)]
mod idle_shutdown_tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    #[test]
    fn idle_shutdown_config_defaults_on_and_zero_turns_it_off() {
        let minutes = |m: u64| Some(Duration::from_secs(m * 60));
        assert_eq!(
            idle_shutdown_after(&json!({})),
            minutes(DEFAULT_IDLE_SHUTDOWN_MINUTES)
        );
        assert_eq!(
            idle_shutdown_after(&json!({"sessions":{"idleShutdownMinutes":5}})),
            minutes(5)
        );
        assert_eq!(
            idle_shutdown_after(&json!({"sessions":{"idleShutdownMinutes":0}})),
            None
        );
        assert_eq!(
            idle_shutdown_after(&json!({"sessions":{"idleShutdownMinutes":"soon"}})),
            minutes(DEFAULT_IDLE_SHUTDOWN_MINUTES),
            "an unreadable value keeps the default rather than leaking processes"
        );
        assert_eq!(
            idle_shutdown_after(&json!({"sessions":{"idleShutdownMinutes":-3}})),
            minutes(DEFAULT_IDLE_SHUTDOWN_MINUTES)
        );
    }
}
