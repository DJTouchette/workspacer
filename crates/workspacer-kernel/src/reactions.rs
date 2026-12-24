//! The reactions a chat message can carry. One small fixed set, so every
//! client can draw them and the engine can refuse anything else. The browser
//! keeps the same list (`assets/web/m-next/js/reactions.js`); a hub test
//! compares the two.

/// In the order a picker offers them.
pub const REACTIONS: [&str; 6] = ["👍", "❤️", "😄", "🎉", "🤔", "👎"];

/// The one an agent's `react` tool leaves.
pub const THUMBS_UP: &str = REACTIONS[0];

/// Whether `emoji` is one of [`REACTIONS`].
pub fn is_reaction(emoji: &str) -> bool {
    REACTIONS.contains(&emoji)
}

/// What a screen reader says for one.
pub fn reaction_name(emoji: &str) -> &'static str {
    match emoji {
        "👍" => "Thumbs up",
        "❤️" => "Heart",
        "😄" => "Smile",
        "🎉" => "Party",
        "🤔" => "Thinking",
        "👎" => "Thumbs down",
        _ => "Reaction",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_reaction_has_a_name() {
        for emoji in REACTIONS {
            assert!(is_reaction(emoji));
            assert_ne!(reaction_name(emoji), "Reaction");
        }
        assert!(!is_reaction("👍👍") && !is_reaction("") && !is_reaction("ok"));
    }
}
