//! Accounts: who a session runs as.
//!
//! Owns **Profiles** (a named provider configuration: binary, environment,
//! flags) and **Accounts** (the provider login a profile uses), including the
//! TUI-facing account names.
//!
//! Bus namespaces: `profiles.*`. Profiles are read today through
//! `stores`/`desktop` methods (see `services::namespaces`), so this context
//! registers no handlers of its own yet.
pub mod profile_accounts;
pub mod profiles;
