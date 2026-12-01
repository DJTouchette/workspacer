//! The anti-corruption layer between the Hub's published language and this
//! app's read models (`docs/architecture/domain-model.md` §3 and §4).
//!
//! The Hub-to-client seam is a published language: the bus vocabulary
//! (`services/hub-rs/assets/hub-vocabulary.json`, compiled into
//! [`crate::kernel::methods`] and [`crate::kernel::events`]) plus the payload
//! shapes each method returns. `wire/` is the one place in native that knows
//! both:
//!
//! - [`bus`] frames requests and events over the hub's WebSocket;
//! - [`backend`] is the call surface every context uses, whether the hub is
//!   remote or embedded in this process;
//! - [`dto`] parses wire rows (`serde_json::Value`) into the contexts' typed
//!   read models.
//!
//! Rules:
//!
//! - A method name is never written as a string literal outside this module:
//!   callers pass a const from [`crate::kernel::methods`]. A method native
//!   calls that the vocabulary does not list is a contract bug to fix in the
//!   vocabulary, not a reason for a local literal.
//! - Read models parse their rows through [`dto`] entry points, so a wire
//!   rename (camelCase vs snake_case aliases, a moved field) is absorbed here
//!   and the contexts keep their own names.
//! - Shared ids and enums cross this layer as kernel types
//!   ([`crate::kernel::SessionId`], [`crate::kernel::Provider`], ...), which
//!   serialize exactly as the strings they replace.
pub mod backend;
pub mod bus;
pub mod dto;
pub mod images;
