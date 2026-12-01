//! Topology: the machines a hub knows and how they reach each other.
//!
//! Owns **Hosts** and **Peers**: cloud **nodes**, pairing and **remote
//! access** (`remote_admin`), **remote dispatch** to paired workers, web
//! **push**, **machine power** and **quiescence** (when a machine may sleep),
//! and the host chores of an engine-owning backend. Federation and the
//! provider relay (`crate::federation`, `crate::provider_relay`) belong here
//! too and are wired by this context's install.
//!
//! Bus namespaces: `hosts.*`, `host.*`, `nodes.*`, `federation.*`,
//! `remote.*`, `push.*`, `machine.*`, `brain.*`.
pub(crate) mod host_chores;
pub mod machine_power;
pub mod nodes;
pub(crate) mod push;
pub mod quiescence;
pub mod remote_admin;
pub mod remote_dispatch;
