use crate::client::Client;
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::time::Duration;
use workspacer_kernel::methods;
pub(super) fn prepare(params: &mut Value, session: &str) -> Result<()> {
    if !session.is_empty() {
        params["parentSessionId"] = session.into();
    }
    params["dispatchOwnerSessionId"] = session.into();
    if params["trackTask"] == false
        && [
            "taskId",
            "workflowStepId",
            "afterDispatchId",
            "retrySourceSessionId",
        ]
        .iter()
        .any(|key| params[key].as_str().is_some_and(|s| !s.is_empty()))
    {
        bail!("trackTask:false must omit task, workflow and retry links");
    }
    if params["hub"].as_str().is_some_and(|peer| !peer.is_empty())
        && params["workflowStepId"]
            .as_str()
            .is_some_and(|step| !step.is_empty())
    {
        bail!("Fleet workflow execution is local only");
    }
    Ok(())
}
fn needs_config(params: &Value) -> bool {
    params["skipPermissions"].is_null()
        || (matches!(
            params["provider"]
                .as_str()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "" | "claude"
        ) && ["model", "modelIdentity"]
            .iter()
            .all(|key| params[*key].as_str().unwrap_or("").is_empty())
            && params["contextWindow"].is_null())
}
/// A local spawn the host may route automatically (`routing.autoSelect`): it
/// declares a role or capability and the caller pinned no model. Its model
/// fields stay empty here, because the host treats only caller-sent model
/// fields as pins; the launch plan fills the same configured defaults when
/// routing does not apply.
///
/// Mirrors what the host never routes (`launch::auto_routing`): a peer hub, a
/// paired or remote execution (`executionTarget`, `remoteCwd`), a resume, a
/// workflow step and a Fleet Manager launch keep the facade defaults. Forks
/// are their own method (`launch.fork`) and never reach this.
fn routable(method: &str, params: &Value) -> bool {
    let named = |key: &str| params[key].as_str().is_some_and(|v| !v.trim().is_empty());
    let set = |key: &str| params.get(key).is_some_and(|v| !v.is_null());
    !method.starts_with("hub:")
        && (named("role") || named("capability"))
        && !named("model")
        && !named("modelIdentity")
        && params.get("contextWindow").is_none()
        && params["exactModel"] != true
        && !set("executionTarget")
        && !set("remoteCwd")
        && !set("targetHub")
        && !named("resumeSessionId")
        && !named("workflowStepId")
        && params["manager"] != true
}
// Resolve the facade defaults BEFORE forwarding so central routing sees the
// effective selection, even when the execution provider lives on another node.
fn resolve_defaults(params: &mut Value, config: &Value, routable: bool) -> Result<()> {
    if routable {
        fill_permission_default(params, config);
        return Ok(());
    }
    use crate::model_selection::{context_for_new_spawn, normalize_model_input};
    let provider = params["provider"]
        .as_str()
        .unwrap_or("claude")
        .trim()
        .to_ascii_lowercase();
    let provider = if provider.is_empty() {
        "claude"
    } else {
        &provider
    };
    let model = params["model"].as_str().unwrap_or("");
    let identity = params["modelIdentity"].as_str().unwrap_or("");
    let explicit_provider_default = params.get("contextWindow").is_some_and(Value::is_null);
    let window = if params["contextWindow"].is_null() {
        None
    } else {
        Some(
            params["contextWindow"]
                .as_u64()
                .filter(|n| *n > 0)
                .ok_or_else(|| anyhow::anyhow!("spawn_agent: invalid-context-window"))?,
        )
    };
    let window = if explicit_provider_default {
        None
    } else {
        context_for_new_spawn(provider, window, false)
    };
    let selection =
        if provider == "claude" && model.is_empty() && identity.is_empty() && window.is_none() {
            let model = config["claude"]["defaultModel"].as_str().unwrap_or("");
            if model.trim().is_empty() {
                None
            } else {
                normalize_model_input(
                    "claude",
                    Some(model),
                    None,
                    config["claude"]["contextWindow"].as_u64(),
                )
                .ok()
                .flatten()
            }
        } else {
            normalize_model_input(
                provider,
                (!model.trim().is_empty()).then_some(model),
                (!identity.trim().is_empty()).then_some(identity),
                window,
            )
            .map_err(|e| anyhow::anyhow!("spawn_agent: invalid model selection ({})", e.code()))?
        };
    if window.is_some() {
        params["contextWindow"] = json!(window);
    }
    if let Some(selection) = selection {
        params["model"] = selection.legacy_model.into();
        params["modelIdentity"] = selection.selection.model.into();
        if let Some(window) = selection.selection.context_window {
            params["contextWindow"] = json!(window);
        } else if explicit_provider_default {
            params["contextWindow"] = Value::Null;
        } else {
            // Bare legacy model overrides still omit an unknown companion;
            // explicit canonical null retains the shared provider-default intent.
            params.as_object_mut().unwrap().remove("contextWindow");
        }
    }
    fill_permission_default(params, config);
    Ok(())
}
fn fill_permission_default(params: &mut Value, config: &Value) {
    if params["skipPermissions"].is_null() {
        params["skipPermissions"] = json!(
            config["claude"]["skipPermissionsDefault"] == true
                || matches!(
                    config["claude"]["defaultPermissionMode"].as_str(),
                    Some("bypassPermissions" | "yolo")
                )
        );
    }
}
pub(super) async fn call(client: &Client, method: &str, mut params: Value) -> Result<Value> {
    let config = if needs_config(&params) {
        client
            .call(methods::CONFIG_GET, json!({}))
            .await
            .unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    let routable = routable(method, &params);
    resolve_defaults(&mut params, &config, routable)?;
    if params["exactModel"] == true && method.starts_with("hub:") {
        let peer = method.split_once('/').unwrap().0;
        let capabilities = client
            .call_with_timeout(
                &format!("{peer}/fleet.dispatchCapabilities"),
                json!({}),
                Duration::from_secs(10),
            )
            .await?;
        if capabilities["exactModel"] != true {
            bail!(
                "Update the peer stack to honor an exact model choice; no substitute was launched"
            );
        }
    }
    let mut receipt = client
        .call_with_timeout(
            method,
            params.clone(),
            crate::protocol::provider_timeout(method, Duration::from_secs(30)),
        )
        .await?;
    if params["trackTask"] == false
        && (receipt["taskId"].as_str().is_some_and(|id| !id.is_empty())
            || receipt["dispatchHistoryUnavailable"] == true)
    {
        bail!(
            "Host did not confirm the requested no-task dispatch; a worker may already exist. Do not repeat the spawn. Receipt: {receipt}"
        );
    }
    let message = params["message"].as_str().unwrap_or("");
    let read = crate::services::launch::receipt::SpawnReceipt::read(&receipt);
    if !message.trim().is_empty() && !read.message_queued() {
        if read.message_unconfirmed() {
            bail!(
                "Spawn was accepted but its first message was not confirmed; do not repeat the spawn or blindly retry delivery. Receipt: {receipt}"
            );
        }
        // An old provider's receipt can be the bare session id.
        let Some(id) = read
            .session_id
            .as_ref()
            .map(|id| id.as_str())
            .or_else(|| receipt.as_str())
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
        else {
            bail!(
                "Spawn may have started but no session identity was returned; do not repeat it. Receipt: {receipt}"
            );
        };
        let send = if let Some((peer, _)) = method
            .split_once('/')
            .filter(|_| method.starts_with("hub:"))
        {
            format!("{peer}/sessions.sendMessage")
        } else {
            "sessions.sendMessage".into()
        };
        if let Err(error) = client
            .call(&send, json!({"sessionId":id,"text":message}))
            .await
        {
            bail!(
                "Spawned session:{id}, but first-message delivery was not confirmed ({error}); do not repeat the spawn. Receipt: {receipt}"
            );
        }
        // Old providers can return the session ID as a JSON string. Preserve
        // that accepted identity while giving callers the delivery receipt.
        if !receipt.is_object() {
            receipt = json!({"sessionId":id});
        }
        receipt["messageQueued"] = true.into();
    }
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn defaults_are_explicit_before_remote_routing_and_provider_specific() {
        let config = json!({"claude":{"defaultModel":"opus[1m]","skipPermissionsDefault":true}});
        let mut params = json!({});
        resolve_defaults(&mut params, &config, false).unwrap();
        assert_eq!(params["model"], "opus[1m]");
        assert_eq!(params["modelIdentity"], "opus");
        assert_eq!(params["contextWindow"], 1_000_000);
        assert_eq!(params["skipPermissions"], true);
        let mut params = json!({"provider":"codex","skipPermissions":false});
        resolve_defaults(&mut params, &config, false).unwrap();
        assert_eq!(params["skipPermissions"], false);
        assert_ne!(params["model"], "opus[1m]");
        assert_eq!(
            params["contextWindow"],
            crate::model_selection::DEFAULT_CODEX_CONTEXT_WINDOW
        );
        for provider in ["antigravity", "opencode", "pi", "copilot"] {
            let mut params = json!({"provider":provider});
            resolve_defaults(&mut params, &config, false).unwrap();
            assert!(params["model"].is_null());
            assert!(params["contextWindow"].is_null());
        }
        assert!(
            resolve_defaults(
                &mut json!({"provider":"antigravity","model":"gemini-4-neon","contextWindow":1_000_000}),
                &config,
                false,
            )
            .is_err()
        );
        let mut params = json!({"provider":"claude","model":"sonnet","skipPermissions":false});
        resolve_defaults(&mut params, &config, false).unwrap();
        assert_eq!(params["model"], "sonnet");
        assert_eq!(params["skipPermissions"], false);
        let mut params = json!({});
        resolve_defaults(&mut params, &Value::Null, false).unwrap();
        assert_eq!(params["skipPermissions"], false);
        assert!(params["model"].is_null());
        assert!(resolve_defaults(&mut json!({"contextWindow":-1}), &config, false).is_err());
    }
    #[test]
    fn role_spawns_leave_model_defaults_to_the_host_so_routing_sees_no_pin() {
        let config = json!({"claude":{"defaultModel":"opus[1m]","contextWindow":1_000_000}});
        let role = json!({"role":"implementer"});
        assert!(routable("launch.spawn", &role));
        let mut params = role.clone();
        resolve_defaults(&mut params, &config, true).unwrap();
        for key in ["model", "modelIdentity", "contextWindow"] {
            assert!(params.get(key).is_none(), "{key} would read as a pin");
        }
        assert_eq!(params["skipPermissions"], false);
        // Caller pins, peer launches and role-less spawns keep facade defaults.
        for (method, params) in [
            (
                "launch.spawn",
                json!({"role":"implementer","model":"sonnet"}),
            ),
            (
                "launch.spawn",
                json!({"capability":"cheap","contextWindow":null}),
            ),
            ("launch.spawn", json!({"role":"scout","exactModel":true})),
            ("hub:peer/launch.spawn", json!({"role":"implementer"})),
            ("launch.spawn", json!({"provider":"codex"})),
            // What the host never routes keeps the origin's defaults too.
            (
                "launch.spawn",
                json!({"role":"implementer","executionTarget":"paired","remoteCwd":"/srv/api"}),
            ),
            (
                "launch.spawn",
                json!({"role":"implementer","remoteCwd":"/srv/api"}),
            ),
            (
                "launch.spawn",
                json!({"role":"implementer","targetHub":"peer"}),
            ),
            (
                "launch.spawn",
                json!({"role":"implementer","resumeSessionId":"earlier"}),
            ),
            (
                "launch.spawn",
                json!({"role":"reviewer","workflowStepId":"review"}),
            ),
            ("launch.spawn", json!({"role":"implementer","manager":true})),
        ] {
            assert!(!routable(method, &params), "{method} {params}");
        }
        // A paired spawn_agent still gets the configured default model.
        let mut paired =
            json!({"role":"implementer","executionTarget":"paired","remoteCwd":"/srv/api"});
        let routed = routable("launch.spawn", &paired);
        assert!(!routed);
        resolve_defaults(&mut paired, &config, routed).unwrap();
        assert!(paired["model"].is_string(), "{paired}");
    }
    #[test]
    fn session_parent_is_authoritative_and_untracked_requests_cannot_smuggle_links() {
        let mut params = json!({"parentSessionId":"other","message":"task"});
        prepare(&mut params, "caller").unwrap();
        assert_eq!(params["parentSessionId"], "caller");
        assert_eq!(params["dispatchOwnerSessionId"], "caller");
        assert!(prepare(&mut json!({"trackTask":false,"taskId":"task"}), "caller").is_err());
        assert!(
            prepare(
                &mut json!({"hub":"worker","workflowStepId":"review"}),
                "caller"
            )
            .is_err()
        );
    }
}
