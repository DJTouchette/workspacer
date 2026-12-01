//! App shell (generic, not a domain): what every client needs around the
//! domain contexts.
//!
//! Owns the shared hub configuration (`config.yaml`), the layout and saved
//! layout presets, view stores, UI assets and HTML cards, provider utilities
//! (titles, prompt helpers) and the installed-capability inventory.
//!
//! Bus namespaces: `config.*`, `layout.*`, `layouts.*`, `ui.*`, `app.*`,
//! `notifications.*` (see `services::namespaces` for today's exceptions).
pub mod capability_inventory;
pub mod config;
pub mod html_card;
pub mod layout;
pub mod provider_utilities;
pub mod stores;
pub mod ui_assets;
