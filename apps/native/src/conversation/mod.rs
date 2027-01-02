//! Conversation: the selected Session's bounded timeline and how it is
//! presented (tool previews, diffs, the Plan, links, documents, timing).
pub mod changed;
pub mod chat_lines;
pub mod conversation_controller;
pub mod decision;
pub mod diff;
pub mod document;
pub mod find;
pub mod link_updates;
pub mod links;
pub mod made;
pub mod path_detect;
pub mod plan;
pub mod presentation;
pub mod quotes;
pub mod reactions;
pub mod reading;
pub mod requests;
pub mod state;
pub mod structured_result;
pub mod timing;
pub mod tool_preview;
pub mod transcript;
pub mod turn_work;

pub use workspacer_kernel::agent_message::agent_message;
