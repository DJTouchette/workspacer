//! App shell: appearance, client-local settings, updates, diagnostics,
//! single-instance ownership, the data directory, performance sampling and
//! UI requests from outside the window.
pub mod acp_agents;
pub mod appearance;
pub mod boards;
pub mod chat_retention;
pub mod data_dir;
pub mod diagnose;
pub mod hub_settings;
pub mod instance;
pub mod launch_profiles;
pub mod navigation;
pub mod perf;
pub mod requests;
pub mod splits;
pub mod state;
pub mod ui_requests;
pub mod updates;
pub mod view;
