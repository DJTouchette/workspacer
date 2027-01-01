//! Which user messages of a conversation are the user's own words.

/// Text the Hub, a provider or another agent put into a conversation as a
/// user message: never one of the user's own requests. The engine carries
/// no flag for these (a compaction summary arrives as an ordinary user
/// message), so they are told by how they start. The engine's search index is
/// made of what is none of these: a change here needs a new `FORMAT` there
/// (`store/chats/index.rs`).
const NOT_THE_USER: [&str; 19] = [
    "[fleet]",
    "[workspacer] The user switched your agent",
    "[supervisor]",
    // Link updates (`services/hub-rs/assets/link-update-messages.json`).
    "[pull request] New review comments on ",
    "[pull request] Updates on ",
    "[ticket] Updates on ",
    "[ticket proposal] The user decided on ",
    "[Message from the assistant on",
    "<task-notification",
    "<system-reminder",
    "<local-command",
    "<command-name",
    "<command-message",
    "<bash-",
    // Claude: the summary a compacted conversation continues from, and the
    // marker an interrupted turn leaves.
    "This session is being continued from a previous conversation",
    "[Request interrupted by user",
    // Codex: the context and instructions it sends as user messages.
    "<environment_context",
    "<user_instructions",
    "# AGENTS.md instructions for",
];

/// Whether a `user_message`'s text is the user's own request: not empty, and
/// not a fleet message (`[fleet] session:… says:`, a worker's wake), a
/// supervisor notice, an update from a linked pull request, a Peer
/// assistant's tell, a compaction summary, an
/// interruption marker, or a provider's own context or notice.
pub fn is_user_request(text: &str) -> bool {
    let text = text.trim_start();
    !text.is_empty() && !NOT_THE_USER.iter().any(|marker| text.starts_with(marker))
}
