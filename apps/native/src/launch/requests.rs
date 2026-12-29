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
    /// (`launch.providers` and `launch.providerReadiness`). The hub reads its
    /// user's PATH again first, so a CLI installed since it started is found.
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
    /// The newest release of each provider CLI installed on this machine,
    /// beside its version (see [`crate::launch::provider_cli::releases`]).
    /// Nothing when the hub is on another machine: Update can't run there.
    CliReleases,
    /// A new session from this one (`launch.fork`), optionally keeping only
    /// the history before a user message. The controller opens it.
    Fork {
        session: String,
        at: Option<String>,
        label: Option<String>,
    },
    /// Continue a conversation started in a terminal, in a copy
    /// (`launch.continueOutside`), as a new session in the folder it ran in.
    /// The hub finds the conversation itself: `cwd` and `title` are only
    /// what the new row says until the hub describes it.
    ContinueOutside {
        provider: Provider,
        id: String,
        cwd: String,
        title: String,
        permission_mode: &'static str,
        skip_permissions: bool,
    },
}

impl Policy for Request {
    fn sessions(&self) -> Vec<&str> {
        match self {
            Self::Fork { session, .. } => vec![session.as_str()],
            Self::Setup { .. }
            | Self::ProviderClis { .. }
            | Self::ProviderCliUpdate { .. }
            | Self::CliReleases
            | Self::ContinueOutside { .. } => Vec::new(),
        }
    }

    fn key(&self) -> &'static str {
        match self {
            Self::Setup { .. } => "setup",
            Self::ProviderClis { .. } => "provider-clis",
            Self::CliReleases => "cli-releases",
            Self::ProviderCliUpdate { provider } => provider_cli_update_key(provider),
            Self::Fork { .. } => "fork",
            Self::ContinueOutside { .. } => "continue-outside",
        }
    }

    fn never_superseded(&self) -> bool {
        matches!(
            self,
            Self::ProviderCliUpdate { .. } | Self::Fork { .. } | Self::ContinueOutside { .. }
        )
    }

    fn method(&self) -> Option<&'static str> {
        match self {
            Self::Fork { .. } => Some(methods::LAUNCH_FORK),
            Self::ContinueOutside { .. } => Some(methods::LAUNCH_CONTINUE_OUTSIDE),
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
                    .call(methods::LAUNCH_PROVIDERS, json!({"refresh": true}))
                    .await?;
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
            Self::CliReleases => {
                if !backend.on_this_machine().await {
                    return Ok(json!([]));
                }
                let checks = backend.call(methods::LAUNCH_PROVIDERS, json!({})).await?;
                Ok(crate::launch::provider_cli::releases(&checks).await)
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
            Self::ContinueOutside {
                provider,
                id,
                permission_mode,
                skip_permissions,
                ..
            } => {
                let value = backend
                    .call(
                        methods::LAUNCH_CONTINUE_OUTSIDE,
                        json!({"provider": provider, "id": id, "permissionMode": permission_mode,
                               "skipPermissions": skip_permissions}),
                    )
                    .await?;
                ensure!(
                    crate::wire::dto::session::named_session(&value).is_some(),
                    "The hub returned no session id; refresh before trying again"
                );
                Ok(value)
            }
        }
    }
}

/// Fold a finished Launch request: a fork, or a conversation continued in a
/// copy, opens as soon as the hub has made it.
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
        Request::ContinueOutside {
            provider,
            cwd,
            title,
            ..
        } if settled.ok() => Some(FollowUp::Continued {
            session: crate::wire::dto::session::named_session(settled.reply)?,
            provider: provider.clone(),
            cwd: cwd.clone(),
            title: title.clone(),
        }),
        _ => None,
    }
}
