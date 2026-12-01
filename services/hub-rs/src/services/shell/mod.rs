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
        // client as `notify.post` (the topic jobs already use). A client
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
        install_config(registrar, config);
    }
    html_card::install(registrar, services);
    registrar.leave();
}

/// `config.*` and the owner-only `desktop.saveConfig` over the shared file.
fn install_config(registrar: &mut Registrar, config: Arc<config::Config>) {
    blocking(
        registrar,
        methods::CONFIG_GET,
        &config,
        |c, _, _: NoParams| Ok(c.get()),
    );
    blocking(
        registrar,
        methods::CONFIG_RELOAD,
        &config,
        |c, _, _: NoParams| Ok(c.reload()),
    );
    blocking(
        registrar,
        methods::CONFIG_GET_PATH,
        &config,
        |c, _, _: NoParams| Ok(serde_json::json!(c.path())),
    );
    // The patch is the whole parameter object; `null` saves nothing new.
    let service = config.clone();
    registrar.handler(methods::CONFIG_SAVE, move |_, params| {
        let service = service.clone();
        async move {
            tokio::task::spawn_blocking(move || {
                service.save(
                    if params.is_null() {
                        serde_json::json!({})
                    } else {
                        params
                    },
                    false,
                )
            })
            .await?
        }
    });
    blocking(
        registrar,
        methods::DESKTOP_SAVE_CONFIG,
        &config,
        |c, caller, params: SaveConfig| {
            if !caller.authenticated_host {
                anyhow::bail!(
                    "desktop services require the authenticated server owner's connection"
                );
            }
            let partial = Some(params.partial)
                .filter(serde_json::Value::is_object)
                .ok_or_else(|| anyhow::anyhow!("Configuration patch must be an object"))?;
            c.save(partial, true)
        },
    );
}

/// No parameters (anything sent is ignored).
#[derive(serde::Deserialize)]
struct NoParams {}

/// `desktop.saveConfig { partial }`: the owner's patch.
#[derive(serde::Deserialize, Default)]
#[serde(default)]
struct SaveConfig {
    partial: serde_json::Value,
}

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
            "sessionId":"abc","silent":true,"topic":"sessions.snapshot","hub":"forged"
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
