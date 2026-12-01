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
    /// (`providers.checkAll` and `desktop.providerReadiness`).
    Setup { provider: Provider, check: bool },
    /// Each provider CLI's binary for Settings → Providers: the hub's shared
    /// `agents.binaries.<provider>` override, what it resolves to on the hub's
    /// host and, when that host is this machine, the version and how it
    /// updates (see [`crate::launch::provider_cli`]). `set` saves one override
    /// first (`""` returns to auto-detection) through the owner-only
    /// `desktop.saveConfig` (`config.save` drops the key), validated before
    /// it is sent and verified on readback.
    ProviderClis { set: Option<(String, String)> },
    /// Settings' Update for one provider CLI: runs that install's own updater on
    /// this machine and reads the version again. Only ever sent by a click.
    ProviderCliUpdate { provider: String },
    /// A new session from this one (`agents.fork`), optionally keeping only
    /// the history before a user message. The controller opens it.
    Fork {
        session: String,
        at: Option<String>,
        label: Option<String>,
    },
}

impl Policy for Request {
    fn key(&self) -> &'static str {
        match self {
            Self::Setup { .. } => "setup",
            Self::ProviderClis { .. } => "provider-clis",
            Self::ProviderCliUpdate { provider } => provider_cli_update_key(provider),
            Self::Fork { .. } => "fork",
        }
    }

    fn never_superseded(&self) -> bool {
        matches!(self, Self::ProviderCliUpdate { .. } | Self::Fork { .. })
    }

    fn method(&self) -> Option<&'static str> {
        match self {
            Self::Fork { .. } => Some(methods::AGENTS_FORK),
            _ => None,
        }
    }
}

impl Request {
    /// Make the wire calls that answer this request.
    pub async fn run(&self, backend: &Backend) -> Result<Value> {
        match self {
            Self::Setup { provider, check } => {
                let installed = backend
                    .call(methods::PROVIDERS_CHECK_ALL, json!({}))
                    .await?;
                let readiness = backend
                    .call(
                        methods::DESKTOP_PROVIDER_READINESS,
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
                            methods::DESKTOP_SAVE_CONFIG,
                            json!({"partial":{"agents":{"binaries":{provider.as_str(): &value}}}}),
                        )
                        .await?;
                    ensure!(
                        saved["agents"]["binaries"][provider.as_str()]
                            .as_str()
                            .unwrap_or("")
                            .trim()
                            == value,
                        "The hub did not save the setting (its config may be busy); try again"
                    );
                }
                let checks = backend
                    .call(methods::PROVIDERS_CHECK_ALL, json!({}))
                    .await?;
                Ok(bins::report(&checks, local).await)
            }
            Self::ProviderCliUpdate { provider } => {
                ensure!(
                    backend.on_this_machine().await,
                    "Updates run only when the hub is on this machine; run the command on the hub's machine."
                );
                let checks = backend
                    .call(methods::PROVIDERS_CHECK_ALL, json!({}))
                    .await?;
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
                let value = backend.call(methods::AGENTS_FORK, params).await?;
                ensure!(
                    value["sessionId"].as_str().is_some_and(|id| !id.is_empty()),
                    "The fork returned no session id; refresh before trying again"
                );
                Ok(value)
            }
        }
    }
}

/// Fold a finished Launch request: a fork opens as soon as the hub has made
/// it.
pub fn apply(request: &Request, settled: &Settled<'_>) -> Option<FollowUp> {
    match request {
        Request::Fork { session, label, .. } if settled.ok() => {
            let fork = settled.reply["sessionId"].as_str()?;
            Some(FollowUp::Forked {
                source: session.as_str().into(),
                fork: fork.into(),
                label: label.clone(),
            })
        }
        _ => None,
    }
}
