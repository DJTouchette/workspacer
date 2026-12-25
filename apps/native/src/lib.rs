//! UI-independent protocol, bounded transcript state, and hub connection,
//! grouped by bounded context (see `docs/architecture/domain-model.md`).
pub mod browser;
pub mod controller;
pub mod conversation;
pub mod dev;
pub mod embedded;
pub mod fleet;
pub mod launch;
pub mod requests;
pub mod sessions;
pub mod shell;
pub mod topology;
pub mod usage;
pub mod wire;
pub mod workspace;

/// The shared kernel (`crates/workspacer-kernel`): ids, the `Provider`,
/// `Transport` and `SessionMode` enums, and the bus vocabulary consts.
pub use workspacer_kernel as kernel;
