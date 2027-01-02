//! Sessions: the live roster and everything a client does to a running
//! session.
//!
//! Owns the **Session** read side (**Snapshots**, the roster), **live
//! controls** (interrupt, permission mode, model), **Pending-request**
//! decisions, the **Message queue**, terminals, live conversation streams,
//! uploads and image previews, discovery of resumable sessions and of
//! **Outside conversations** (`outside`: `sessions.outside`), the
//! external-daemon bridge, what the hub adds to a saved chat (`chat_items`),
//! and the shared **open / seen / archive / kept**
//! sets. `service` is the session service itself (the `sessions.*` calls
//! against the engine).
//!
//! Bus namespaces: `sessions.*` (including a session's pull request link,
//! `sessions.linkPullRequest`, `sessions.unlinkPullRequest` and
//! `sessions.pullRequest`, and its attached tickets and links,
//! `sessions.references`, `sessions.attachReference`,
//! `sessions.detachReference` and `sessions.setReferenceNotify`), `sessionOpen.*`, `sessionSeen.*`, `sessionRead.*`,
//! `sessionTriage.*`, `sessionArchive.*`, `chats.*` (how long chats are kept,
//! and backups of them), `terminals.*`, `files.*` (uploads). The live controls
//! also compose Launch's `launch.handoff*Brief`, which Launch registers.
pub mod agent_ops;
pub(crate) mod chat_import;
pub(crate) mod chat_items;
pub mod discovery;
pub(crate) mod fleet_hooks;
pub(crate) mod forget;
pub(crate) mod full_access;
pub mod image_preview;
pub mod kept_sessions;
pub(crate) mod link_updates;
pub mod live_controls;
pub mod live_streams;
pub mod message_queue;
pub(crate) mod outside;
pub(crate) mod peer_lookout;
pub(crate) mod retention;
pub mod roster;
pub mod row;
pub(crate) mod running_servers;
pub mod service;
pub mod session_archive;
pub mod session_open;
pub mod session_read;
pub mod session_references;
pub mod session_seen;
pub mod session_triage;
pub(crate) mod sidebar;
pub mod snapshots;
pub mod terminals;
pub mod uploads;
pub(crate) mod wanted;
pub(crate) mod whole_chat;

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
    /// Up to when each session's chat has been looked at.
    pub read: Arc<session_read::SessionRead>,
    /// Pinned, Later and Done lineages, and when the hub brought one back.
    pub triage: Arc<session_triage::SessionTriage>,
    /// What clients share about their sidebar beside those sets.
    pub sidebar: Arc<sidebar::Shared>,
    /// Tickets, pull requests and links attached to sessions.
    pub references: Arc<session_references::SessionReferences>,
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
        let read = Arc::new(session_read::SessionRead::open(
            Some(directory.join("session-read.json")),
            Some(handle.clone()),
        ));
        // Triage: shared view state, resurfaced from the same observation.
        let triage = Arc::new(session_triage::SessionTriage::open(
            Some(directory.join("session-triage.json")),
            Some(handle.clone()),
        ));
        open.set_triage(triage.clone());
        let sidebar = Arc::new(sidebar::Shared::open(
            Some(directory.join("sidebar.json")),
            Some(handle.clone()),
        ));
        let references = Arc::new(session_references::SessionReferences::open(
            directory.join("session-references.json"),
        ));
        Self {
            archive,
            open,
            unseen,
            read,
            triage,
            sidebar,
            references,
        }
    }

    /// What these sets hold about a session that is deleted for good, one of
    /// a linked machine (`hub:<name>/<id>`) included.
    pub(crate) fn forgotten_with(&self, forgetters: &forget::Forgetters) {
        forgetters.add_blocking("its tickets and links", &self.references, |store, id| {
            store.forget(id)
        });
        forgetters.add_blocking("its triage", &self.triage, |triage, id| {
            triage.delete(&[id.to_owned()])
        });
        forgetters.add_blocking("its place on the sidebar", &self.open, |open, id| {
            open.forget_history(id)
        });
        forgetters.add_blocking("its place in the archive", &self.archive, |archive, id| {
            archive.forget(id)
        });
        forgetters.add_blocking("its unread mark", &self.unseen, |unseen, id| {
            unseen.forget(id)
        });
        forgetters.add_blocking("its reading position", &self.read, |read, id| {
            read.forget(id)
        });
    }
}

/// What the sidebar and its marks say is still needed.
fn wanted(sets: &ViewSets, services: &Services) {
    let wanted = &services.wanted;
    if let Some(directory) = &services.host.data_dir {
        wanted.add_file("the sidebar", directory.join("session-open.json"));
        wanted.add_file("the pinned sessions", directory.join("session-triage.json"));
    }
    let open = sets.open.clone();
    wanted.add("the sidebar", move || Ok(open.unended()));
    let triage = sets.triage.clone();
    wanted.add_lineages("the pinned sessions", move || Ok(triage.kept_roots()));
    let triage = sets.triage.clone();
    wanted.add("the waiting sessions", move || Ok(triage.waiting()));
    let triage = sets.triage.clone();
    wanted.add_parents(move || triage.parents());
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
        sets.forgotten_with(&services.forgetters);
        sets.forgotten_with(&services.linked_forgetters);
        forget_republished(sets, services);
        wanted(sets, services);
        install_view_sets(registrar, sets, services);
        sidebar::install(registrar, sets, services);
    }
    if let (Some(_), Some(config)) = (services.configured_dir(), services.config.clone()) {
        uploads::install(registrar);
        // The sidebar cleanup prompt's threshold (`sessions.cleanupThreshold`).
        if let Some(open) = services.session_open() {
            open.set_config(config.clone());
            if let Some(engine) = host.engine.clone() {
                open.set_chats(Arc::new(move || engine.chats_problem().ok().flatten()));
            }
        }
        // Idle shutdown (`sessions.idleShutdownMinutes`): the embedded engine
        // reads it live on each idle sweep. See `idle_shutdown_after`.
        if let Some(engine) = &host.engine {
            let config = config.clone();
            let server_mode = host.server_mode.is_some();
            let source: claudemon::session::store::IdleShutdownSource = Arc::new(move || {
                let document = config.get();
                let configured = idle_shutdown_after(&document);
                if !server_mode {
                    return configured;
                }
                let settings =
                    crate::services::topology::idle_host::Settings::from_environment(&document);
                capped_idle_shutdown(configured, settings.session_idle_shutdown)
            });
            if let Err(error) = engine.set_idle_shutdown_source(source) {
                eprintln!("idle shutdown unavailable: {error:#}");
            }
        }
        // Turn checkpoints (`sessions.checkpoints.*`): read live at every
        // capture, so an edit applies to the next turn. See
        // `checkpoint_settings`.
        if let Some(engine) = &host.engine {
            let config = config.clone();
            let source: claudemon::session::checkpoints::CheckpointSettingsSource =
                Arc::new(move || checkpoint_settings(&config.get()));
            if let Err(error) = engine.set_checkpoint_settings_source(source) {
                eprintln!("turn checkpoint settings unavailable: {error:#}");
            }
        }
        if let Some(engine) = host.engine.clone() {
            chat_import::install(registrar, engine);
        }
        if let Some(home) = host.home_dir.clone() {
            let outside = services.outside.clone();
            discovery::install(registrar, home, host.engine.clone(), outside);
        }
        if let Some(outside) = services.outside.clone() {
            outside::install(registrar, outside);
        }
    }
    if let Some(terminals) = services.terminals.clone() {
        if let Some(engine) = &host.engine {
            running_servers::install(
                registrar,
                engine.clone(),
                terminals.clone(),
                terminals::home(host),
            );
        }
        terminals::install(registrar, terminals);
    }
    if let Some(open) = services.session_open() {
        open.start(
            handle.clone(),
            services.terminals.clone(),
            services.session_snapshots.clone(),
            services.enrichers.clone(),
        );
    }
    services.chat_items.start();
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

/// A linked machine's rows reach the open set, and up to 0.172 the unseen one,
/// under their bare id, which is not this hub's own session. They go when it is
/// deleted there.
fn forget_republished(sets: &ViewSets, services: &Services) {
    let (open, unseen) = (sets.open.clone(), sets.unseen.clone());
    let (rows, lifecycle) = (
        services.session_snapshots.clone(),
        services.lifecycle.clone(),
    );
    services
        .linked_forgetters
        .add("its row on the sidebar", move |gone| {
            let (open, unseen) = (open.clone(), unseen.clone());
            let id = linked_session(&gone.id).map_or("", |(_, id)| id).to_owned();
            // Unless this hub has a session of that name too (a copied
            // configuration folder).
            let own = rows.read().unwrap().contains_key(id.as_str())
                || lifecycle.as_ref().is_some_and(|l| l.contains(&id));
            async move {
                if own || id.is_empty() {
                    return Ok(false);
                }
                tokio::task::spawn_blocking(move || {
                    let open = open.forget_history(&id);
                    Ok(unseen.forget(&id)? | open?)
                })
                .await?
            }
        });
}

/// The link and the session id that `hub:<name>/<id>` names.
pub(crate) fn linked_session(key: &str) -> Option<(&str, &str)> {
    key.strip_prefix("hub:")?.split_once('/')
}

/// What [`linked_session`] reads: session `id` on the linked machine `host`, as
/// every client lists it.
pub(crate) fn linked_key(host: &str, id: &str) -> String {
    format!("hub:{host}/{id}")
}

/// `sessionTriage.*`: pin, Later, Done and restore, each returning the whole
/// document. Writes run off the async runtime (they persist).
fn install_triage(registrar: &mut Registrar, triage: Arc<session_triage::SessionTriage>) {
    use session_triage::{Later, Many, Reorder, SessionTriage, Target};
    fn blocking<P: Send + 'static>(
        triage: &Arc<SessionTriage>,
        params: P,
        call: fn(&SessionTriage, P) -> anyhow::Result<serde_json::Value>,
    ) -> impl std::future::Future<Output = anyhow::Result<serde_json::Value>> + use<P> {
        let triage = triage.clone();
        async move { tokio::task::spawn_blocking(move || call(&triage, params)).await? }
    }
    let get = triage.clone();
    let (pin, unpin, reorder) = (triage.clone(), triage.clone(), triage.clone());
    let (later, done, restore) = (triage.clone(), triage.clone(), triage.clone());
    let (done_many, restore_many) = (triage.clone(), triage);
    registrar
        .handler(methods::SESSION_TRIAGE_GET, move |_, _| {
            let service = get.clone();
            async move { Ok(service.get()) }
        })
        .typed(methods::SESSION_TRIAGE_PIN, move |_, p: Target| {
            blocking(&pin, p, SessionTriage::pin)
        })
        .typed(methods::SESSION_TRIAGE_UNPIN, move |_, p: Target| {
            blocking(&unpin, p, SessionTriage::unpin)
        })
        .typed(methods::SESSION_TRIAGE_REORDER, move |_, p: Reorder| {
            blocking(&reorder, p, SessionTriage::reorder)
        })
        .typed(methods::SESSION_TRIAGE_LATER, move |_, p: Later| {
            blocking(&later, p, SessionTriage::later)
        })
        .typed(methods::SESSION_TRIAGE_DONE, move |_, p: Target| {
            blocking(&done, p, SessionTriage::done)
        })
        .typed(methods::SESSION_TRIAGE_RESTORE, move |_, p: Target| {
            blocking(&restore, p, SessionTriage::restore)
        })
        // Bulk Done and its Undo, as ONE triage change each (the first tidy).
        .typed(methods::SESSION_TRIAGE_DONE_MANY, move |_, p: Many| {
            blocking(&done_many, p, SessionTriage::done_many)
        })
        .typed(methods::SESSION_TRIAGE_RESTORE_MANY, move |_, p: Many| {
            blocking(&restore_many, p, SessionTriage::restore_many)
        });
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
    let (get_read, mark_read) = (sets.read.clone(), sets.read.clone());
    registrar
        .typed(
            methods::SESSION_READ_GET,
            move |_, params: session_read::Read| {
                let service = get_read.clone();
                async move { service.get(&params) }
            },
        )
        .typed(
            methods::SESSION_READ_MARK,
            move |_, params: session_read::Read| {
                let service = mark_read.clone();
                async move { tokio::task::spawn_blocking(move || service.mark(&params)).await? }
            },
        );
    install_triage(registrar, sets.triage.clone());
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
    // Hiding a session that is not live trims its turn checkpoint refs (see
    // `prune_checkpoints`).
    let engine = services.host.engine.clone();
    let set_engine = engine.clone();
    let many_engine = engine.clone();
    let cleanup_live = live_check.clone();
    let cleanup_engine = engine;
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
                let engine = set_engine.clone();
                async move {
                    let (document, hidden) = tokio::task::spawn_blocking(move || {
                        let before = service.get()["version"].clone();
                        let document = service.set(params.clone())?;
                        let mut hidden = Vec::new();
                        // Only an accepted change moves the sidebar.
                        if document["version"] != before
                            && let Some(id) = params.session_id.as_ref().map(SessionId::as_str)
                        {
                            if params.archived == Some(true) {
                                open.forget(id);
                                if !live(id) {
                                    hidden.push(id.to_string());
                                }
                            } else {
                                open.restore(id, live(id));
                            }
                        }
                        anyhow::Ok((document, hidden))
                    })
                    .await??;
                    prune_checkpoints(engine, hidden);
                    Ok(document)
                }
            },
        )
        // Bulk Hide/Unhide as ONE archive change (a cleanup's Undo).
        .handler(methods::SESSION_ARCHIVE_SET_MANY, move |_, params| {
            let service = many_archive.clone();
            let open = many_open.clone();
            let live = many_live.clone();
            let engine = many_engine.clone();
            async move {
                let (document, hidden) = tokio::task::spawn_blocking(move || {
                    let (document, changed) = service.set_many(params.clone())?;
                    let mut hidden = Vec::new();
                    if params["archived"] == true {
                        open.forget_many(&changed);
                        hidden = changed.into_iter().filter(|id| !live(id)).collect();
                    } else {
                        open.restore_many(&changed, |id| live(id));
                    }
                    anyhow::Ok((document, hidden))
                })
                .await??;
                prune_checkpoints(engine, hidden);
                Ok(document)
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
            let live = cleanup_live.clone();
            let engine = cleanup_engine.clone();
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
                let (result, quiet) = tokio::task::spawn_blocking(move || {
                    let ids = open.cleanup_candidates(older);
                    if dry_run {
                        return anyhow::Ok((serde_json::json!({"wouldHide": ids}), Vec::new()));
                    }
                    let (_, hidden) = archive.set_ids(&ids, true)?;
                    open.forget_many(&hidden);
                    let quiet = hidden.iter().filter(|id| !live(id)).cloned().collect();
                    Ok((serde_json::json!({"hidden": hidden}), quiet))
                })
                .await??;
                prune_checkpoints(engine, quiet);
                Ok(result)
            }
        })
        // Historical shape (`{sessions:[{sessionId,since}]}`, newest first),
        // now served from the hub's open set: open, unended ids.
        .handler(methods::SESSIONS_KEPT, move |_, _| {
            let service = open.clone();
            async move { Ok(service.kept()) }
        });
}

/// Trims the turn checkpoint refs of sessions that were just hidden and are
/// not live (`POST /sessions/:id/checkpoints/prune`): their most recent
/// `sessions.checkpoints.maxPerSession` turns stay, so Unhide still finds
/// them. In the background, best effort: a session the engine does not know
/// (another host's) answers 404, which is fine. Forgetting a session in the
/// engine drops all of its refs.
fn prune_checkpoints(
    engine: Option<claudemon::daemon::embedded::EmbeddedClient>,
    ids: Vec<String>,
) {
    let Some(engine) = engine else { return };
    if ids.is_empty() {
        return;
    }
    tokio::spawn(async move {
        for id in ids {
            if !claudemon::session::checkpoints::valid_session_ref(&id) {
                continue;
            }
            let request = claudemon::daemon::embedded::Command::Request {
                method: "POST".into(),
                path: format!("/sessions/{id}/checkpoints/prune"),
                payload: Some(serde_json::json!({})),
            };
            if let Err(error) = engine.request(request).await
                && !error
                    .downcast_ref::<claudemon::daemon::embedded::CommandRejected>()
                    .is_some_and(|rejected| rejected.status == 404)
            {
                tracing::debug!(session = %id, "checkpoint prune failed: {error:#}");
            }
        }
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

/// Server mode (a sleep-on-idle cloud host) caps the threshold: config may
/// pick a shorter one, but neither a longer one nor off. Agent processes are
/// the expensive part of an idle host, and a paused session resumes.
pub(crate) fn capped_idle_shutdown(
    configured: Option<std::time::Duration>,
    cap: Option<std::time::Duration>,
) -> Option<std::time::Duration> {
    match (configured, cap) {
        (Some(configured), Some(cap)) => Some(configured.min(cap)),
        (None, cap) => cap,
        (configured, None) => configured,
    }
}

/// `sessions.checkpoints.*` as the engine's turn checkpoint settings. A
/// missing or unreadable key keeps its default; numbers are clamped so a typo
/// cannot make a capture unbounded (`maxPerSession` 1..=500, `maxFiles`
/// 100..=1,000,000, `maxMegabytes` 1..=10,000, `timeoutSeconds` 1..=120).
pub(crate) fn checkpoint_settings(
    config: &serde_json::Value,
) -> claudemon::session::checkpoints::CheckpointSettings {
    let defaults = claudemon::session::checkpoints::CheckpointSettings::default();
    let section = &config["sessions"]["checkpoints"];
    let number = |key: &str, default: u64, min: u64, max: u64| match &section[key] {
        serde_json::Value::Number(n) => n
            .as_u64()
            .or_else(|| {
                n.as_f64()
                    .filter(|v| v.is_finite() && *v >= 0.0)
                    .map(|v| v.round() as u64)
            })
            .map_or(default, |v| v.clamp(min, max)),
        _ => default,
    };
    claudemon::session::checkpoints::CheckpointSettings {
        enabled: section["enabled"].as_bool().unwrap_or(defaults.enabled),
        max_per_session: number("maxPerSession", defaults.max_per_session as u64, 1, 500) as usize,
        max_files: number("maxFiles", defaults.max_files, 100, 1_000_000),
        max_megabytes: number("maxMegabytes", defaults.max_megabytes, 1, 10_000),
        timeout: std::time::Duration::from_secs(number(
            "timeoutSeconds",
            defaults.timeout.as_secs(),
            1,
            120,
        )),
    }
}

#[cfg(test)]
mod checkpoint_settings_tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    #[test]
    fn checkpoint_settings_default_clamp_and_ignore_unreadable_values() {
        let defaults = checkpoint_settings(&json!({}));
        assert!(defaults.enabled);
        assert_eq!(defaults.max_per_session, 50);
        assert_eq!(defaults.max_files, 20_000);
        assert_eq!(defaults.max_megabytes, 100);
        assert_eq!(defaults.timeout, Duration::from_secs(5));
        let shipped = checkpoint_settings(&crate::services::shell::config::defaults());
        assert_eq!(
            (
                shipped.enabled,
                shipped.max_per_session,
                shipped.max_files,
                shipped.max_megabytes,
                shipped.timeout
            ),
            (
                defaults.enabled,
                defaults.max_per_session,
                defaults.max_files,
                defaults.max_megabytes,
                defaults.timeout
            ),
            "config-defaults.json and the engine agree"
        );

        let set = checkpoint_settings(&json!({"sessions": {"checkpoints": {
            "enabled": false, "maxPerSession": 7, "maxFiles": 5000,
            "maxMegabytes": 20, "timeoutSeconds": 9
        }}}));
        assert!(!set.enabled);
        assert_eq!(
            (set.max_per_session, set.max_files, set.max_megabytes),
            (7, 5000, 20)
        );
        assert_eq!(set.timeout, Duration::from_secs(9));

        let clamped = checkpoint_settings(&json!({"sessions": {"checkpoints": {
            "maxPerSession": 0, "maxFiles": 1, "maxMegabytes": 1e12, "timeoutSeconds": 3600
        }}}));
        assert_eq!(
            (
                clamped.max_per_session,
                clamped.max_files,
                clamped.max_megabytes
            ),
            (1, 100, 10_000)
        );
        assert_eq!(clamped.timeout, Duration::from_secs(120));

        let junk = checkpoint_settings(&json!({"sessions": {"checkpoints": {
            "enabled": "no", "maxPerSession": "lots", "maxFiles": -4, "timeoutSeconds": null
        }}}));
        assert!(junk.enabled, "an unreadable switch keeps checkpoints on");
        assert_eq!((junk.max_per_session, junk.max_files), (50, 20_000));
        assert_eq!(junk.timeout, Duration::from_secs(5));
    }
}

#[cfg(test)]
mod idle_shutdown_tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    #[test]
    fn server_mode_caps_idle_shutdown_but_never_lengthens_it() {
        let min = |m: u64| Some(std::time::Duration::from_secs(m * 60));
        assert_eq!(capped_idle_shutdown(min(30), min(5)), min(5));
        assert_eq!(capped_idle_shutdown(min(2), min(5)), min(2));
        assert_eq!(
            capped_idle_shutdown(None, min(5)),
            min(5),
            "off is capped too"
        );
        assert_eq!(capped_idle_shutdown(min(30), None), min(30));
        assert_eq!(capped_idle_shutdown(None, None), None);
    }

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
