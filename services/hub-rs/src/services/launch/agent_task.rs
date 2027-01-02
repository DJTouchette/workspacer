//! The task an agent gave a session it started, as the launch record knows it
//! again: search does not take it for the user's words. Only a hash is kept,
//! as the record of a fork outlives the deleted session the task was given to.

use serde_json::Value;
use sha2::{Digest, Sha256};
use workspacer_kernel::user_request::beginning;

/// The field of a launch record's metadata.
pub const KEY: &str = "agentTask";

/// `text`, a task or the first message of a chat, by how it begins.
pub fn mark(text: &str) -> String {
    format!("{:x}", Sha256::digest(beginning(text)))
}

/// Development versions kept the words themselves.
pub fn is_mark(value: &Value) -> bool {
    let is_hash = |text: &str| text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit());
    value.as_str().is_some_and(is_hash)
}
