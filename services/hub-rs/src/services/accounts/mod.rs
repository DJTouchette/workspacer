//! Accounts: who a session runs as.
//!
//! Owns **Profiles** (a named provider configuration: binary, environment,
//! flags) and **Accounts** (the provider login a profile uses), including the
//! TUI-facing account names.
//!
//! Bus namespace: `profiles.*`.
pub mod profile_accounts;
pub mod profiles;

use crate::{
    Registrar,
    services::{Services, namespaces::Context},
};

/// Registers Accounts: the profiles store of a configured hub.
pub(crate) fn install(registrar: &mut Registrar, services: &Services) {
    registrar.enter(Context::Accounts);
    if let Some(directory) = services.configured_dir() {
        profiles::install(
            registrar,
            directory,
            crate::services::sessions::terminals::home(&services.host),
        );
    }
    registrar.leave();
}
