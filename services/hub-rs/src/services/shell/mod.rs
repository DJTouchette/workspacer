//! App shell (generic, not a domain): what every client needs around the
//! domain contexts.
//!
//! Owns the shared hub configuration (`config.yaml`), the layout and saved
//! layout presets, view stores, UI assets and HTML cards, provider utilities
//! (titles, prompt helpers) and the installed-capability inventory.
//!
//! Bus namespaces: `config.*`, `layout.*`, `layoutPresets.*`, `ui.*`,
//! `app.*`, `notifications.*`. `app.diagnose`, `ui.htmlCardDiff` and
//! `ui.downloadProjectIcon` are owner-only (`auth::owner_service`).
pub mod capability_inventory;
pub mod chat_keeping;
pub mod config;
pub mod html_card;
pub mod layout;
pub mod provider_utilities;
pub mod stores;
pub mod ui_assets;

use crate::protocol::Event;
use crate::{
    Registrar,
    services::{Services, namespaces::Context},
};
use std::sync::Arc;
use workspacer_kernel::methods;

/// Registers the app shell: the shared layout (with a data directory), and on
/// a configured hub the notification fallback, stores, the shared config file,
/// provider utilities and UI assets; HTML cards on every hub.
///
/// The shared [`config::Config`], the layout and provider utilities are built
/// with the other shared services (`Services::build`).
pub(crate) fn install(registrar: &mut Registrar, services: &Services) {
    registrar.enter(Context::Shell);
    if let Some(layout) = services.layout.clone() {
        let get = layout.clone();
        registrar
            .handler(workspacer_kernel::methods::LAYOUT_GET, move |_, _| {
                let service = get.clone();
                async move { Ok(service.get()) }
            })
            .handler(
                workspacer_kernel::methods::LAYOUT_SET,
                move |caller, params| {
                    let service = layout.clone();
                    async move { service.set(&caller, params) }
                },
            );
    }
    if let (Some(directory), Some(config)) = (services.configured_dir(), services.config.clone()) {
        // Unless a host claimed it first, a notification goes to every attached
        // client as `notifications.posted` (the topic jobs already use). A client
        // decides how to show it; with none attached it is only logged.
        let notifier = services.handle.clone();
        registrar.fallback_handler(
            workspacer_kernel::methods::NOTIFICATIONS_POST,
            move |_, params| {
                let notifier = notifier.clone();
                async move {
                    let event = notification_event(&params)?;
                    let data = event.data.clone().unwrap_or_default();
                    eprintln!(
                        "hub: notification: {} — {}",
                        data["title"].as_str().unwrap_or_default(),
                        data["body"].as_str().unwrap_or_default()
                    );
                    notifier.publish(event)?;
                    Ok(serde_json::json!({"ok":true}))
                }
            },
        );
        stores::install(registrar, directory.clone());
        if let (Some(home), Some(utilities)) = (
            services.host.home_dir.clone(),
            services.provider_utilities.clone(),
        ) {
            provider_utilities::install(registrar, utilities);
            ui_assets::install(registrar, home, directory);
        }
        announce_changes(&config, services.handle.clone());
        install_config(registrar, config);
    }
    html_card::install(registrar, services);
    registrar.leave();
}

/// Publish `config.changed` when a save through this hub changes the shared
/// config, so another client's open window follows it. A write by another
/// process shows on the next read.
fn announce_changes(config: &Arc<config::Config>, hub: crate::runtime::Handle) {
    let shared = Arc::downgrade(config);
    let last = std::sync::Mutex::new(config.get());
    config.on_save(move || {
        let Some(config) = shared.upgrade() else {
            return;
        };
        let now = config.get();
        let mut last = last.lock().unwrap();
        if *last == now {
            return;
        }
        *last = now;
        let event = Event::new(
            workspacer_kernel::events::CONFIG_CHANGED,
            "hub",
            serde_json::json!({}),
        );
        if let Err(error) = hub.publish(event) {
            eprintln!("config: could not queue its change event: {error}");
        }
    });
}

/// `config.*` over the shared file.
fn install_config(registrar: &mut Registrar, config: Arc<config::Config>) {
    // Every config a caller reads (get, reload, the result of a save) hides
    // ACP agents' env values from anyone but the hub owner
    // (`config::redact_host_secrets`); MCP `get_config` and a catalog relay
    // read through `config.get`.
    blocking(
        registrar,
        methods::CONFIG_GET,
        &config,
        |c, caller, _: NoParams| {
            Ok(config::redact_host_secrets(
                c.get(),
                caller.keeps_host_trusted_config(),
            ))
        },
    );
    blocking(
        registrar,
        methods::CONFIG_RELOAD,
        &config,
        |c, caller, _: NoParams| {
            Ok(config::redact_host_secrets(
                c.reload(),
                caller.keeps_host_trusted_config(),
            ))
        },
    );
    blocking(
        registrar,
        methods::CONFIG_GET_PATH,
        &config,
        |c, _, _: NoParams| Ok(serde_json::json!(c.path())),
    );
    // The patch is the whole parameter object; `null` saves nothing new.
    // Host-trusted keys (`config::drop_host_trusted`: Provider CLI paths,
    // terminal shells, queue limits, ...) are kept only from the server
    // owner's own connection, or the owner's call through a full-scope
    // provider relay; every other caller's save drops them, a catalog
    // relay's included (`Caller::keeps_host_trusted_config`).
    let service = config.clone();
    registrar.handler(methods::CONFIG_SAVE, move |caller, params| {
        let service = service.clone();
        async move {
            let owner = caller.keeps_host_trusted_config();
            tokio::task::spawn_blocking(move || {
                service
                    .save(
                        if params.is_null() {
                            serde_json::json!({})
                        } else {
                            params
                        },
                        owner,
                    )
                    .map(|saved| config::redact_host_secrets(saved, owner))
            })
            .await?
        }
    });
}

/// No parameters (anything sent is ignored).
#[derive(serde::Deserialize)]
struct NoParams {}

/// Register one `config.*` method as a typed handler. File locking and
/// fsync run off the executor; these operations are bounded and do not
/// interrupt the bus's read loop.
fn blocking<P, F>(
    registrar: &mut Registrar,
    method: &'static str,
    config: &Arc<config::Config>,
    handler: F,
) where
    P: serde::de::DeserializeOwned + Send + 'static,
    F: Fn(&config::Config, &crate::Caller, P) -> anyhow::Result<serde_json::Value>
        + Send
        + Sync
        + 'static,
{
    let config = config.clone();
    let handler = Arc::new(handler);
    registrar.typed(method, move |caller: crate::Caller, params: P| {
        let config = config.clone();
        let handler = handler.clone();
        async move { tokio::task::spawn_blocking(move || handler(&config, &caller, params)).await? }
    });
}

/// An agent's `notify` call as the `notifications.posted` event clients show. Only
/// the documented fields are carried, each with its documented type.
fn notification_event(params: &serde_json::Value) -> anyhow::Result<crate::protocol::Event> {
    let mut data = serde_json::Map::new();
    for key in [
        "title",
        "body",
        "level",
        "key",
        "sessionId",
        "paneType",
        "paneSection",
        "url",
    ] {
        match params.get(key) {
            None | Some(serde_json::Value::Null) => {}
            Some(serde_json::Value::String(text)) => {
                if !text.is_empty() {
                    data.insert(key.into(), text.as_str().into());
                }
            }
            Some(_) => anyhow::bail!("notification {key} must be text"),
        }
    }
    for key in ["silent", "inAppOnly"] {
        match params.get(key) {
            None | Some(serde_json::Value::Null) => {}
            Some(serde_json::Value::Bool(flag)) => {
                data.insert(key.into(), (*flag).into());
            }
            Some(_) => anyhow::bail!("notification {key} must be true or false"),
        }
    }
    data.entry("title").or_insert_with(|| "workspacer".into());
    data.entry("body").or_insert_with(|| "".into());
    Ok(crate::protocol::Event::new(
        "notifications.posted",
        "notifications",
        serde_json::Value::Object(data),
    ))
}

#[cfg(test)]
mod notification_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_agent_notification_becomes_a_notify_post_event_with_only_documented_fields() {
        let event = notification_event(&json!({
            "title":"Build finished","body":"All green","level":"success",
            "sessionId":"abc","silent":true,"topic":"sessions.snapshot","hub":"forged"
        }))
        .unwrap();
        assert_eq!(event.topic, "notifications.posted");
        assert!(event.hub.is_empty());
        assert_eq!(
            event.data,
            Some(json!({
                "title":"Build finished","body":"All green","level":"success",
                "sessionId":"abc","silent":true
            }))
        );
        assert_eq!(
            notification_event(&json!({})).unwrap().data,
            Some(json!({"title":"workspacer","body":""}))
        );
        assert!(notification_event(&json!({"title":4})).is_err());
        assert!(notification_event(&json!({"silent":"yes"})).is_err());
    }
}
