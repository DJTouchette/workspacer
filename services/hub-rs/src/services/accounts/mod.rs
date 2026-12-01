//! Accounts: who a session runs as.
//!
//! Owns **Profiles** (a named provider configuration: binary, environment,
//! flags) and **Accounts** (the provider login a profile uses), including the
//! TUI-facing account names.
//!
//! Bus namespaces: `profiles.*` (target). Today the profile methods are
//! named `claude.profiles.*` and `desktop.claudeProfiles*`; they are listed
//! as exceptions in `services::namespaces` until the bus rename.
pub mod profile_accounts;
pub mod profiles;
