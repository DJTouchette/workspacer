//! The shared kernel of Workspacer's domain model.
//!
//! A deliberately small crate that the Session Engine (claudemon), the Hub
//! (hub-rs), the native app and the TUI all depend on, so the core terms of
//! the ubiquitous language have exactly one type each:
//!
//! - **ids** ([`SessionId`], [`AgentId`], [`PendingRequestId`], [`JobId`],
//!   [`HostName`], [`ProfileId`]) and the **path** [`ProjectPath`] (the
//!   directory a Project is known by, a Session's `cwd`):
//!   `#[serde(transparent)]` newtypes over `String`, so adopting them never
//!   changes the wire;
//! - **enums** ([`Provider`], [`Transport`], [`SessionMode`],
//!   [`SessionStatus`]): serialized as the exact lowercase strings the engine
//!   and Hub already use, with a fallback variant so a value from a newer peer
//!   still parses and round-trips unchanged. [`SessionMode`] is the engine's
//!   fine state; [`SessionStatus`] is the Hub's coarse lifecycle stamp
//!   (`active`/`ended`, ...) derived from it;
//! - **Codex access** ([`CodexAccess`]): the access levels of a Codex session,
//!   and which one a mode, a stored value or a resume means;
//! - **bus vocabulary** ([`methods`], [`events`]): one const per method and
//!   event topic, generated from `services/hub-rs/assets/hub-vocabulary.json`,
//!   so a method string is written once;
//! - **protocol** ([`HUB_PROTOCOL`]): the hub protocol a release speaks, and
//!   the words an app shows when its hub speaks another
//!   ([`app_protocol_mismatch`]);
//! - **hub blocks** ([`hub_blocks`]): the blocks the Hub puts before the
//!   user's words in a message to the Lookout, which every client hides;
//! - **agent messages** ([`agent_message`]): the line that names who wrote a
//!   message one agent sends another, which every client shows as its sender;
//! - **user requests** ([`user_request`]): which user messages are the user's
//!   own words, and not the Hub's, a provider's or another agent's;
//! - **attachments** ([`attachment`]): which files a message can carry, and
//!   the names the Hub stores them under;
//! - **sidebar** ([`sidebar`], [`model_name`]): the rules of the session list
//!   (sections, order, status words, menu) that native runs itself and the Hub
//!   runs for the phone;
//! - **search text** ([`search_text`]): what a typed search looks for in a text,
//!   the same in the engine, the Hub and the app that marks the words;
//! - **web references** ([`remote`], [`web_refs`]): which pull request or ticket
//!   an address names, and the ids a chat keeps them under;
//! - **turn ends** ([`turn`]): how a session's last turn ended, and what a
//!   provider's failure text says about it;
//! - **usage** ([`usage`]): which usage window stops an account, until when.
//!
//! The glossary that names these concepts lives in
//! `.rivet/context/paradigms/ubiquitous-language.md`; the plan behind the
//! crate is `docs/architecture/domain-model.md` (§2 and §4).
//!
//! Rules for this crate: no I/O, no async runtime, `serde` and tables
//! of the standards (`unicode-normalization`, `url`) as the only dependencies, edition 2021 so every consumer can take it. Anything that wants
//! to live here needs a reason in review.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[macro_use]
mod wire_enum;
#[macro_use]
mod string_newtype;

pub mod agent_message;
pub mod attachment;
pub mod chat_item;
mod codex_access;
pub mod hub_blocks;
mod ids;
pub mod linked;
pub mod model_name;
mod project;
mod protocol;
mod provider;
pub mod reactions;
pub mod remote;
pub mod search_text;
mod session;
pub mod sidebar;
mod transport;
pub mod turn;
pub mod usage;
pub mod user_request;
#[rustfmt::skip]
pub mod vocabulary;
pub mod web_refs;

pub use codex_access::CodexAccess;
pub use ids::{AgentId, HostName, JobId, PendingRequestId, ProfileId, SessionId};
pub use project::ProjectPath;
pub use protocol::{app_protocol_mismatch, refusal, Refusal, AGENT_TOOL_SECONDS, HUB_PROTOCOL};
pub use provider::Provider;
pub use session::{SessionMode, SessionStatus, MODEL_NEXT_START, TAKEOVER_LEAD};
pub use transport::Transport;
pub use vocabulary::{events, methods};
