//! Session views: the sidebar, the pending-request cards, the message
//! queue, terminals, background tasks, history, turn checkpoints and
//! session housekeeping.
use super::*;

pub(super) mod archive;
pub(super) mod async_questions;
pub(super) mod attachments;
pub(super) mod background_tasks;
pub(super) mod changes_card;
pub(super) mod chat_import;
pub(super) mod children;
pub(super) mod cleanup;
pub(super) mod default_shell;
pub(super) mod file_mentions;
pub(super) mod first_tidy;
pub(super) mod history;
pub(super) mod kept;
pub(super) mod kept_drafts;
pub(super) mod list_hold;
pub(super) mod lookout;
pub(super) mod menu_keys;
pub(super) mod message_queue;
pub(super) mod outside;
pub(super) mod project_commands;
pub(super) mod questions;
pub(super) mod references;
pub(super) mod row_focus;
pub(super) mod sent;
pub(super) mod servers;
pub(super) mod session_mentions;
pub(super) mod session_menu;
pub(super) mod session_refs;
pub(super) mod session_tools;
pub(super) mod shared_sidebar;
pub(super) mod shells;
pub(super) mod sidebar;
pub(super) mod slash;
pub(super) mod split_rows;
pub(super) mod suggestions;
pub(super) mod terminal;
pub(super) mod titles;
pub(super) mod triage;
pub(super) mod turn_changes;
pub(super) mod unsent;
