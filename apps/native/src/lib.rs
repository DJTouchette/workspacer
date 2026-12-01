//! UI-independent protocol, bounded transcript state, and hub connection,
//! grouped by bounded context (see `docs/architecture/domain-model.md`).
pub mod backend;
pub mod bus;
pub mod controller;
pub mod conversation;
pub mod dev;
pub mod embedded;
pub mod features;
pub mod fleet;
pub mod launch;
pub mod model;
pub mod sessions;
pub mod shell;
pub mod topology;
pub mod usage;
pub mod workspace;
