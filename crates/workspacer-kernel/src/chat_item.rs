//! What the kinds of chat item mean to whoever reads a chat for what was said.
//!
//! `contracts/schemas/chat-item.schema.json` describes them all. A chat can
//! hold kinds that a later version added, so a reader names what it looks for
//! and passes over the rest: never the other way round.

/// Kinds that a turn consists of. `usage` is from before chats were saved.
const TURN: [&str; 12] = [
    "user_message",
    "assistant_text",
    "tool_use",
    "tool_result",
    "slash_command",
    "command_output",
    "plan",
    "reasoning",
    "model_switch",
    "decision",
    "compaction",
    "usage",
];

/// Whether what the agent says after an item of this `kind` is another reply
/// than what it said before it. Everything else can come between two parts of
/// one.
pub fn ends_reply(kind: &str) -> bool {
    matches!(
        kind,
        "user_message" | "slash_command" | "command_output" | "tool_use" | "tool_result"
    )
}

/// Whether an item of this `kind` is beside the turns: a link to what an agent
/// made or touched, or a kind this version does not know. It can come after
/// the last word of a turn, and says nothing about where that stands.
pub fn is_beside(kind: &str) -> bool {
    !TURN.contains(&kind)
}

/// Finds the pieces of one message that only something [beside](is_beside) the
/// turns keeps apart, as an engine of another version may have put it there.
/// The same id alone does not say so: paragraphs of a message share one too.
#[derive(Debug, Default)]
pub struct Pieces<'a>(Option<&'a str>);

impl<'a> Pieces<'a> {
    /// Whether this item is of one message with the `assistant_text` that was
    /// looked at before it. For every item, one after the other, in either
    /// direction.
    pub fn is_more(&mut self, kind: &str, message_id: Option<&'a str>) -> bool {
        if is_beside(kind) {
            return false;
        }
        let id = message_id.filter(|id| kind == "assistant_text" && !id.is_empty());
        let before = std::mem::replace(&mut self.0, id);
        id.is_some() && id == before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_in_pieces_only_around_what_is_beside() {
        let mut pieces = Pieces::default();
        let mut is_more = |kind, id| pieces.is_more(kind, id);
        assert!(!is_more("assistant_text", Some("m")));
        assert!(!is_more("board", None));
        assert!(is_more("assistant_text", Some("m")));
        assert!(!is_more("assistant_text", Some("n")));
        // Two paragraphs with a thought between them.
        assert!(!is_more("reasoning", None));
        assert!(!is_more("assistant_text", Some("n")));
        assert!(!is_more("assistant_text", None));
        assert!(!is_more("assistant_text", None));
    }

    #[test]
    fn a_kind_nobody_knows_ends_nothing() {
        for kind in ["board", "file", "hologram", ""] {
            assert!(is_beside(kind) && !ends_reply(kind), "{kind}");
        }
        for kind in TURN {
            assert!(!is_beside(kind), "{kind}");
        }
        assert!(ends_reply("tool_result") && !ends_reply("plan"));
    }
}
