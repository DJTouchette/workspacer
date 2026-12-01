//! Usage & Routing: what sessions cost and where the next one should run.
//!
//! Owns **Usage windows** and quota evidence (`limits`), **pricing**, usage
//! **analytics**, the **routing policy** (`routing`, with its compiled
//! `routing.default.yaml` matrix) and **keep-warm** pings that keep
//! subscription windows running.
//!
//! Bus namespaces: `usage.*`, `routing.*`, `pricing.*`, `analytics.*`.
pub mod analytics;
pub(crate) mod keep_warm;
pub mod limits;
pub mod pricing;
pub mod routing;
