//! Sessions: the live roster's read model, live controls, the per-session
//! Message queue, terminals, Pending requests, background tasks and history.
pub mod approval;
pub mod attachments;
pub mod background_tasks;
pub mod checkpoints;
pub mod child_agents;
pub mod codex_extras;
pub mod controls;
pub mod display_state;
pub mod elicitation;
pub mod history;
pub mod inventory;
pub mod message_queue;
pub mod peer_controller;
pub mod provider_status;
pub mod question_card;
pub mod questions;
pub mod requests;
pub mod session;
pub mod session_controller;
pub mod session_controls;
pub mod sets;
pub mod slash_commands;
pub mod state;
pub mod terminal;
pub mod terminal_controller;
pub mod titles;
