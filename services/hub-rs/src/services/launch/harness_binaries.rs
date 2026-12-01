//! The hub owner's `agents.binaries.<provider>` override, handed to the engine.
//!
//! The hub applies the override itself to every launch it plans (sessions,
//! keep-warm, one-shot completions, `providers.checkAll`; see
//! [`crate::services::launch::models`]). The engine also starts harness processes of its own,
//! outside any launch the hub planned: the model-picker probe behind
//! `providers.listModels` (and the routing sampler that reuses it) and the
//! Claude account-usage probe. Those resolve the launcher inside claudemon,
//! which deliberately never takes a binary from a request. This module gives
//! claudemon the override through the engine owner's in-process client
//! instead, read through this hub's own [`Config`], so the path only ever comes
//! from the owner's config file and both sides apply the same rule
//! (`claudemon::harness_bin`).
use crate::services::shell::config::Config;
use claudemon::daemon::embedded::EmbeddedClient;
use std::sync::Arc;

/// Point the owned engine's self-started probes at this hub's overrides. The
/// config is read on every probe ([`Config::get`] re-reads a changed file), so
/// setting or clearing an override applies without a restart.
pub fn share_with_engine(engine: &EmbeddedClient, config: Arc<Config>) {
    let resolver: claudemon::daemon::ProviderBinaryResolver =
        Arc::new(move |provider: &str| claudemon::harness_bin::configured(&config.get(), provider));
    if let Err(error) = engine.set_provider_binaries(Some(resolver)) {
        tracing::warn!(%error, "engine probes will not see agents.binaries overrides");
    }
}
