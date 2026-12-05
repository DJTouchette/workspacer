//! The Launch context's requests: provider CLI readiness and binaries,
//! and forks of a session.
use anyhow::{Result, ensure};
use serde_json::{Value, json};

use crate::kernel::{Provider, methods};
use crate::requests::{FollowUp, Policy, Settled};
use crate::wire::backend::Backend;

/// The request key of one provider CLI's Update: one per provider, so updating
/// Codex never supersedes a Claude update still running.
pub fn provider_cli_update_key(provider: &str) -> &'static str {
    match Provider::from(provider) {
        Provider::Claude => "provider-cli-update-claude",
        Provider::Codex => "provider-cli-update-codex",
        Provider::Antigravity => "provider-cli-update-antigravity",
        _ => "provider-cli-update-other",
    }
}

#[derive(Clone, Debug)]
pub enum Request {
    /// Whether a provider CLI is installed and ready on the hub's host
    /// (`launch.providers` and `launch.providerReadiness`).
    Setup { provider: Provider, check: bool },
    /// Each provider CLI's binary for Settings → Providers: the hub's shared
    /// `agents.binaries.<provider>` override, what it resolves to on the hub's
    /// host and, when that host is this machine, the version and how it
    /// updates (see [`crate::launch::provider_cli`]). `set` saves one override
    /// first (`""` returns to auto-detection) through `config.save` on the
    /// owner's own connection (anyone else's save drops the key), validated
    /// before it is sent and verified on readback.
    ProviderClis { set: Option<(String, String)> },
    /// Settings' Update for one provider CLI: runs that install's own updater on
    /// this machine and reads the version again. Only ever sent by a click.
    ProviderCliUpdate { provider: String },
    /// A new session from this one (`launch.fork`), optionally keeping only
    /// the history before a user message. The controller opens it.
    Fork {
        session: String,
        at: Option<String>,
        label: Option<String>,
    },
    /// The hub's global routing mode (`routing.preferences.get`); `set`
    /// saves one of [`crate::launch::ROUTING_MODES`] against the revision
    /// just read (`routing.preferences.save` with `baseRevision`).
    RoutingMode { set: Option<String> },
    /// What New Agent's "Auto (routing)" would launch (`routing.preview`):
    /// the same policy, readiness and ceilings an implementer spawn on
    /// `provider` in `cwd` meets. `key` names the inputs it answered.
    RoutingPreview {
        provider: Provider,
        cwd: String,
        key: String,
    },
}

impl Policy for Request {
    fn key(&self) -> &'static str {
        match self {
            Self::Setup { .. } => "setup",
            Self::ProviderClis { .. } => "provider-clis",
            Self::ProviderCliUpdate { provider } => provider_cli_update_key(provider),
            Self::Fork { .. } => "fork",
            Self::RoutingMode { .. } => "routing-mode",
            Self::RoutingPreview { .. } => "routing-preview",
        }
    }

    fn never_superseded(&self) -> bool {
        matches!(
            self,
            Self::ProviderCliUpdate { .. } | Self::Fork { .. } | Self::RoutingMode { set: Some(_) }
        )
    }

    fn method(&self) -> Option<&'static str> {
        match self {
            Self::Fork { .. } => Some(methods::LAUNCH_FORK),
            _ => None,
        }
    }
}

impl Request {
    /// Make the wire calls that answer this request.
    pub async fn run(&self, backend: &Backend) -> Result<Value> {
        match self {
            Self::Setup { provider, check } => {
                let installed = backend.call(methods::LAUNCH_PROVIDERS, json!({})).await?;
                let readiness = backend
                    .call(
                        methods::LAUNCH_PROVIDER_READINESS,
                        json!({"provider":provider,"check":check}),
                    )
                    .await;
                Ok(
                    json!({"installed":installed,"readiness":readiness.as_ref().ok(),"readinessError":readiness.err().map(|e| e.to_string())}),
                )
            }
            Self::ProviderClis { set } => {
                use crate::launch::provider_cli as bins;
                let local = backend.on_this_machine().await;
                if let Some((provider, raw)) = set {
                    ensure!(
                        bins::PROVIDERS.contains(&provider.as_str()),
                        "Unknown provider"
                    );
                    let value = match raw.trim() {
                        "" => String::new(),
                        // Only the hub's host can check its own files.
                        _ if local => bins::validate(raw, bins::home_dir().as_deref())
                            .map_err(|e| anyhow::anyhow!(e))?
                            .to_string_lossy()
                            .into_owned(),
                        typed => typed.to_owned(),
                    };
                    let saved = backend
                        .call(
                            methods::CONFIG_SAVE,
                            json!({"agents":{"binaries":{provider.as_str(): &value}}}),
                        )
                        .await?;
                    ensure!(
                        crate::wire::dto::shell::AgentsConfig::parse(&saved)
                            .binary(provider.as_str())
                            .trim()
                            == value,
                        "The hub did not save the setting (its config may be busy); try again"
                    );
                }
                let checks = backend.call(methods::LAUNCH_PROVIDERS, json!({})).await?;
                Ok(bins::report(&checks, local).await)
            }
            Self::ProviderCliUpdate { provider } => {
                ensure!(
                    backend.on_this_machine().await,
                    "Updates run only when the hub is on this machine; run the command on the hub's machine."
                );
                let checks = backend.call(methods::LAUNCH_PROVIDERS, json!({})).await?;
                crate::launch::provider_cli::update(provider, &checks)
                    .await
                    .map_err(|e| anyhow::anyhow!(e))
            }
            Self::Fork { session, at, label } => {
                let mut params = json!({"sessionId":session});
                if let Some(at) = at {
                    ensure!(
                        crate::sessions::session_controls::usable_uuid(at),
                        "This message cannot be named to the agent."
                    );
                    params["atMessageId"] = json!(at);
                }
                if let Some(label) = label.as_deref().map(str::trim).filter(|l| !l.is_empty()) {
                    params["label"] = json!(label);
                }
                let value = backend.call(methods::LAUNCH_FORK, params).await?;
                ensure!(
                    crate::wire::dto::session::named_session(&value).is_some(),
                    "The fork returned no session id; refresh before trying again"
                );
                Ok(value)
            }
            Self::RoutingMode { set } => {
                let view = backend
                    .call(methods::ROUTING_PREFERENCES_GET, json!({}))
                    .await?;
                let Some(mode) = set else {
                    return Ok(view);
                };
                ensure!(
                    crate::launch::ROUTING_MODES.contains(&mode.as_str()),
                    "Choose auto, normal, conserve or spend down"
                );
                ensure!(
                    view["configurable"] == true,
                    "This connection cannot change the hub's routing policy"
                );
                let saved = backend
                    .call(
                        methods::ROUTING_PREFERENCES_SAVE,
                        json!({"baseRevision":view["revision"],"patch":{"modes":{"global":mode}}}),
                    )
                    .await?;
                routing_mode_saved(&saved)
            }
            Self::RoutingPreview { provider, cwd, .. } => {
                let mut params = json!({"role":crate::launch::AUTO_ROLE,"provider":provider});
                if !cwd.trim().is_empty() {
                    params["cwd"] = json!(cwd.trim());
                }
                backend.call(methods::ROUTING_PREVIEW, params).await
            }
        }
    }
}

/// The routing mode `routing.preferences.save` answered: its new view, or why
/// nothing was saved (a revision conflict asks for a retry).
fn routing_mode_saved(saved: &Value) -> Result<Value> {
    match saved["status"].as_str() {
        Some("applied") => Ok(saved["view"].clone()),
        Some("conflict") => anyhow::bail!("The routing policy changed meanwhile; try again"),
        _ => anyhow::bail!(
            "The hub did not save the routing mode: {}",
            saved["validation"]["issues"][0]["detail"]
                .as_str()
                .unwrap_or("invalid policy")
        ),
    }
}

/// Fold a finished Launch request: a fork opens as soon as the hub has made
/// it.
pub fn apply(request: &Request, settled: &Settled<'_>) -> Option<FollowUp> {
    match request {
        Request::Fork { session, label, .. } if settled.ok() => {
            let fork = crate::wire::dto::session::named_session(settled.reply)?;
            Some(FollowUp::Forked {
                source: session.as_str().into(),
                fork,
                label: label.clone(),
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::routing_mode_saved;
    use serde_json::json;

    #[test]
    fn a_routing_mode_save_conflict_asks_for_a_retry() {
        let view = json!({"revision":"r2","modes":{"global":"conserve"}});
        assert_eq!(
            routing_mode_saved(&json!({"status":"applied","view":view})).unwrap(),
            view
        );
        let conflict =
            routing_mode_saved(&json!({"status":"conflict","current":{"revision":"r3"}}))
                .unwrap_err()
                .to_string();
        assert_eq!(conflict, "The routing policy changed meanwhile; try again");
        let invalid = routing_mode_saved(&json!({"status":"invalid",
            "validation":{"issues":[{"detail":"modes.global is not a mode"}]}}))
        .unwrap_err()
        .to_string();
        assert_eq!(
            invalid,
            "The hub did not save the routing mode: modes.global is not a mode"
        );
    }
}
