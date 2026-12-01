//! App shell (generic, not a domain): what every client needs around the
//! domain contexts.
//!
//! Owns the shared hub configuration (`config.yaml`), the layout and saved
//! layout presets, view stores, UI assets and HTML cards, provider utilities
//! (titles, prompt helpers) and the installed-capability inventory.
//!
//! Bus namespaces: `config.*`, `layout.*`, `layouts.*` (target
//! `layoutPresets.*`), `ui.*`, `app.*`, `notifications.*`. Today saved
//! layout presets answer as `sessions.list/load/save/delete`, and five
//! `desktop.*` methods are registered here (see `services::namespaces`).
pub mod capability_inventory;
pub mod config;
pub mod html_card;
pub mod layout;
pub mod provider_utilities;
pub mod stores;
pub mod ui_assets;

use crate::{
    Handle, Options,
    services::{configured_dir, namespaces::Context},
};
use std::sync::Arc;

/// Registers the app shell: the shared layout (with a data directory), and on
/// a configured hub the notification fallback, stores, the shared config file,
/// provider utilities and UI assets; HTML cards on every hub.
///
/// The shared [`config::Config`] opens here, before every context that reads
/// it from `Options::shared_config`.
pub(crate) fn install(options: Options, handle: &Handle) -> Options {
    let mut options = options.enter(Context::Shell);
    if let Some(directory) = options.data_dir.clone() {
        let layout = Arc::new(layout::Layout::open(
            Some(directory.join("layout.json")),
            handle.clone(),
        ));
        options.layout = Some(layout.clone());
        let get = layout.clone();
        options = options
            .handler("layout.get", move |_, _| {
                let service = get.clone();
                async move { Ok(service.get()) }
            })
            .handler("layout.set", move |caller, params| {
                let service = layout.clone();
                async move { service.set(&caller, params) }
            });
    }
    if let Some(directory) = configured_dir(&options) {
        // Unless a host claimed it first, a notification goes to every attached
        // client as `notify.post` (the topic jobs already use). A client
        // decides how to show it; with none attached it is only logged.
        let notifier = handle.clone();
        options = options.fallback_handler("notifications.post", move |_, params| {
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
        });
        options = stores::install(options, directory.clone());
        let config = Arc::new(config::Config::open(directory.join("config.yaml")));
        // The work queue's `queue.*` limits live in this same shared file.
        options.shared_config = Some(config.clone());
        if let Some(home) = options.home_dir.clone() {
            options = provider_utilities::install(options, config.clone(), home.clone());
            options = ui_assets::install(options, home, directory);
        }
        options = install_config(options, config);
    }
    options = html_card::install(options);
    options.leave()
}

/// `config.*` and the owner-only `desktop.saveConfig` over the shared file.
fn install_config(mut options: Options, config: Arc<config::Config>) -> Options {
    for method in [
        "config.get",
        "config.reload",
        "config.getPath",
        "config.save",
        "desktop.saveConfig",
    ] {
        let service = config.clone();
        options = options.handler(method, move |caller, params| {
            let service = service.clone();
            async move {
                // File locking and fsync run off the executor. These operations
                // are bounded and do not interrupt the bus's read loop.
                tokio::task::spawn_blocking(move || match method {
                    "config.get" => Ok(service.get()),
                    "config.reload" => Ok(service.reload()),
                    "config.getPath" => Ok(serde_json::json!(service.path())),
                    "desktop.saveConfig" if caller.authenticated_host => {
                        let partial = params
                            .get("partial")
                            .filter(|p| p.is_object())
                            .cloned()
                            .ok_or_else(|| {
                                anyhow::anyhow!("Configuration patch must be an object")
                            })?;
                        service.save(partial, true)
                    }
                    "desktop.saveConfig" => anyhow::bail!(
                        "desktop services require the authenticated server owner's connection"
                    ),
                    _ => service.save(
                        if params.is_null() {
                            serde_json::json!({})
                        } else {
                            params
                        },
                        false,
                    ),
                })
                .await?
            }
        });
    }
    options
}

/// An agent's `notify` call as the `notify.post` event clients show. Only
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
        "notify.post",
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
            "sessionId":"abc","silent":true,"topic":"agent.snapshot","hub":"forged"
        }))
        .unwrap();
        assert_eq!(event.topic, "notify.post");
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
