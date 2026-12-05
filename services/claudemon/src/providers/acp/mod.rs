//! The shared Agent Client Protocol (ACP) client: JSON-RPC 2.0 over an
//! agent's stdio. [`protocol`] is the pure logic (version negotiation,
//! capabilities, update translation, permissions, model and mode catalogs),
//! [`driver`] the live loop behind a [`driver::Preset`], and [`sidecar`]
//! remembers which ACP session backs a Workspacer session.
//!
//! Two presets use it: Antigravity (`super::antigravity`, `agy acp`) and any
//! ACP agent the user configures under `acp.agents` (`super::acp_agent`).

pub mod driver;
pub mod protocol;
pub mod sidecar;

pub use driver::{Preset, Run};
pub use sidecar::Sidecar;
