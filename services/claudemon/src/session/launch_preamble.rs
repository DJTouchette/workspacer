//! Workspacer's private launch preamble, kept out of every replayed
//! conversation.
//!
//! A launch hands its session role instructions: who it is, its MCP tool
//! scope, its skills and, for a manager, the whole manager doctrine. Claude
//! and Antigravity take them as a system prompt. The providers without a
//! system-prompt channel (see
//! [`crate::providers::adapter::ProviderAdapter::prepends_instructions`])
//! get them prepended to the first prompt each driver life sends, as
//! `"{instructions}\n\n{text}"`. Their drivers echo only `text` live, but the
//! provider's own transcript (a Codex rollout, say) records what was SENT, so
//! a conversation rebuilt from it showed the preamble as the user's message.
//! Claude did the same until its stream driver moved them to the system
//! prompt, so every Claude transcript written before that holds one too.
//!
//! Two ways to take it back off, in this order:
//!
//! 1. **The exact prefix.** The engine records the instructions it hands a
//!    prepending driver, per session, before the driver can send them
//!    ([`crate::store::Db::record_launch_preamble`]). A user message that
//!    starts with one of them plus the `\n\n` separator loses exactly that.
//!    Nothing about the text is guessed, so a manager doctrine full of blank
//!    lines strips as cleanly as a two-line note.
//! 2. **The guarded launch header**, for sessions launched before the engine
//!    recorded anything (every old Claude session). It strips only a message
//!    that starts with the hub's exact first two lines naming THIS session's
//!    id ([`strip_guarded`]), and then only through the launch block's skills
//!    line, which the hub always writes last and which no doctrine line
//!    resembles. A blank-line heuristic cannot work: the doctrine has blank
//!    lines of its own. Re-deriving the text cannot either: it depends on the
//!    hub's skill bundle version, home and config at that launch. What the
//!    guard cannot place (an old manager launch with no skills line, the
//!    contracts a dispatched worker's launch appended) stays visible rather
//!    than risk cutting what the user typed.
//!
//! Applied wherever a conversation reaches a reader: every item pushed into a
//! [`super::ConversationStore`] (live tails and resume or fork seeds), the
//! Claude transcript tailer, the stopped and history replays behind
//! `/conversation` (which the hub's `sessions.conversation`, the titler, the
//! summaries, handoff briefs, native, the TUI, `/remote` and `/m` all read),
//! `/transcript`, and History's first prompt.

use serde_json::Value;

use super::conversation::ConversationItem;

/// Between the instructions and the user's text, in every prepending driver.
pub const SEPARATOR: &str = "\n\n";

/// The hub's launch header (`launch_instructions::launch`): its first line
/// names the session.
const HEADER_START: &str = "You are running inside Workspacer session ";
const HEADER_END: &str = " with access to the local workspacer MCP facade.\nUse the workspacer MCP tools when they are relevant to the task. Your tool scope for this session is operator.";
/// How the hub's skills line starts (its `native` and `pointer` templates).
/// It ends the launch block, after any manager doctrine.
const SKILL_LINES: [&str; 2] = [
    "Workspacer loads these skills into this session: ",
    "Workspacer provides these skills: ",
];

/// What the engine knows about one session's launch preambles.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Preambles {
    /// Exact instructions a prepending driver was handed for this session,
    /// one per distinct launch (a resume can carry a newer skill bundle).
    pub exact: Vec<String>,
    /// Other sessions whose messages this one's transcript copies (a fork's
    /// source, and its sources): their preambles strip here too.
    pub origins: Vec<String>,
}

impl Preambles {
    /// `text` without its launch preamble, or `None` when it has none.
    pub fn strip<'a>(&self, session_id: &str, text: &'a str) -> Option<&'a str> {
        let mut exact: Vec<&String> = self.exact.iter().collect();
        // The longest first: one launch's text may be a prefix of another's.
        exact.sort_by_key(|prefix| std::cmp::Reverse(prefix.len()));
        exact
            .into_iter()
            .find_map(|prefix| strip_exact(prefix, text))
            .or_else(|| {
                std::iter::once(session_id)
                    .chain(self.origins.iter().map(String::as_str))
                    .find_map(|id| strip_guarded(id, text))
            })
    }

    /// Strip every user message in `items` (each driver life prepends to its
    /// own first prompt, so a resumed session has one per life).
    pub fn strip_items(&self, session_id: &str, items: &mut [ConversationItem]) {
        for item in items {
            if let ConversationItem::UserMessage { text, .. } = item {
                if let Some(user) = self.strip(session_id, text) {
                    *text = user.to_owned();
                }
            }
        }
    }

    /// The same for a raw transcript message's `content`: a plain string, or
    /// blocks whose first text block carries the prefix.
    pub fn strip_content(&self, session_id: &str, content: &mut Value) {
        let text = match content {
            Value::String(text) => Some(text),
            Value::Array(blocks) => blocks
                .iter_mut()
                .find(|block| block["type"] == "text")
                .and_then(|block| match block.get_mut("text") {
                    Some(Value::String(text)) => Some(text),
                    _ => None,
                }),
            _ => None,
        };
        if let Some(text) = text {
            if let Some(user) = self.strip(session_id, text) {
                *text = user.to_owned();
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.exact.is_empty() && self.origins.is_empty()
    }
}

/// `text` after exactly `prefix` and the separator.
pub fn strip_exact<'a>(prefix: &str, text: &'a str) -> Option<&'a str> {
    if prefix.is_empty() {
        return None;
    }
    text.strip_prefix(prefix)?.strip_prefix(SEPARATOR)
}

/// The guarded fallback for a session with no recorded prefix: `text` after
/// the hub's launch block, when `text` starts with the launch header naming
/// `session_id` exactly. See the module docs for why the block is taken to
/// end at its skills line, and what stays visible.
pub fn strip_guarded<'a>(session_id: &str, text: &'a str) -> Option<&'a str> {
    if session_id.is_empty() {
        return None;
    }
    let rest = text
        .strip_prefix(HEADER_START)?
        .strip_prefix(session_id)?
        .strip_prefix(HEADER_END)?;
    // Header only: no doctrine, no skills line.
    if let Some(user) = rest.strip_prefix(SEPARATOR) {
        return Some(user);
    }
    let mut rest = rest.strip_prefix('\n')?;
    loop {
        let (line, after) = rest.split_once('\n')?;
        if SKILL_LINES.iter().any(|start| line.starts_with(start)) {
            return after.strip_prefix('\n');
        }
        rest = after;
    }
}

/// Whether `text` is (or, clipped, begins as) a launch preamble for
/// `session_id` that [`strip_guarded`] could not take off: what is left is
/// not the user's.
pub fn is_guarded_preamble(session_id: &str, text: &str) -> bool {
    !session_id.is_empty()
        && text
            .strip_prefix(HEADER_START)
            .and_then(|rest| rest.strip_prefix(session_id))
            .is_some_and(|rest| HEADER_END.starts_with(rest) || rest.starts_with(HEADER_END))
}

/// History's first prompt for display: the user's text, or `None` when the
/// recorded prompt is only a launch preamble (it is clipped, so an old one
/// often is).
pub fn visible_prompt(session_id: &str, prompt: &str) -> Option<String> {
    match strip_guarded(session_id, prompt) {
        Some(user) => Some(user.trim().to_owned()).filter(|user| !user.is_empty()),
        None if is_guarded_preamble(session_id, prompt) => None,
        None => Some(prompt.to_owned()),
    }
}

/// Record what a new driver life may prepend, and what this session's
/// transcript copies from a fork source, then return everything known for
/// it. Called before the driver starts, so nothing it sends is unrecorded.
pub fn prepare_for_spawn(
    db: &crate::store::Db,
    session_id: &str,
    prepends: bool,
    instructions: Option<&str>,
    fork_source: Option<&str>,
) -> Preambles {
    if let Some(instructions) = instructions.filter(|_| prepends) {
        db.record_launch_preamble(session_id, instructions);
    }
    if let Some(source) = fork_source.filter(|source| *source != session_id) {
        db.inherit_launch_preambles(session_id, source);
    }
    db.launch_preambles(session_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOCTRINE: &str =
        "You are the Fleet Manager.\n\nTURN LOOP\n1. Check manager_context.\n\nRULES\n- Delegate.";
    const SKILLS: &str = "Workspacer loads these skills into this session: standup (for a digest). If one is missing from your available skills, read its SKILL.md under \"/h/.workspacer/agent-skills/abc/workspacer-fleet/skills\".";

    fn header(id: &str) -> String {
        format!("{HEADER_START}{id}{HEADER_END}")
    }

    fn manager_launch(id: &str) -> String {
        format!("{}\n{DOCTRINE}\n{SKILLS}", header(id))
    }

    fn user(text: &str) -> ConversationItem {
        ConversationItem::UserMessage {
            text: text.into(),
            uuid: None,
            timestamp: None,
        }
    }

    fn texts(items: &[ConversationItem]) -> Vec<&str> {
        items
            .iter()
            .filter_map(|item| match item {
                ConversationItem::UserMessage { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_recorded_prefix_strips_exactly_even_with_blank_lines() {
        let preamble = format!(
            "{}\n\nOwner instruction.\n\nwks-result contract",
            manager_launch("s1")
        );
        let known = Preambles {
            exact: vec![preamble.clone()],
            origins: vec![],
        };
        let mut items = vec![
            user(&format!("{preamble}\n\nsay hi")),
            ConversationItem::AssistantText {
                text: "hi".into(),
                timestamp: None,
            },
            // A resumed life prepends to its own first prompt again.
            user(&format!("{preamble}\n\nand again\n\nwith a gap")),
            user("plain"),
        ];
        known.strip_items("s1", &mut items);
        assert_eq!(
            texts(&items),
            ["say hi", "and again\n\nwith a gap", "plain"]
        );
    }

    #[test]
    fn the_longest_recorded_prefix_wins() {
        let known = Preambles {
            exact: vec!["A".into(), "A\n\nB".into()],
            origins: vec![],
        };
        assert_eq!(known.strip("s", "A\n\nB\n\nhello"), Some("hello"));
        assert_eq!(known.strip("s", "A\n\nhello"), Some("hello"));
    }

    #[test]
    fn the_guarded_fallback_strips_an_unrecorded_launch() {
        let none = Preambles::default();
        // The reported bug: an ordinary Claude session's first message.
        let ordinary = format!(
            "{}\nWorkspacer loads these skills into this session: spawn-agent (before spawning child agents). If one is missing from your available skills, read its SKILL.md under \"/h/.workspacer/agent-skills/abc/workspacer/skills\".\n\nsay hi",
            header("0b1c-sess")
        );
        assert_eq!(none.strip("0b1c-sess", &ordinary), Some("say hi"));
        // A manager: the doctrine's blank lines do not end the block.
        let manager = format!("{}\n\nsay hi\n\nthere", manager_launch("mgr"));
        assert_eq!(none.strip("mgr", &manager), Some("say hi\n\nthere"));
        // A pointer-style skills line (non-native harness).
        let pointer = format!(
            "{}\nWorkspacer provides these skills: read /x/SKILL.md before spawning child agents.\n\nhello",
            header("p1")
        );
        assert_eq!(none.strip("p1", &pointer), Some("hello"));
        // Header only.
        assert_eq!(
            none.strip("h1", &format!("{}\n\nhello", header("h1"))),
            Some("hello")
        );
    }

    #[test]
    fn a_fork_strips_its_sources_launch_too() {
        let known = Preambles {
            exact: vec![],
            origins: vec!["source".into()],
        };
        let copied = format!("{}\n\nsay hi", manager_launch("source"));
        assert_eq!(known.strip("fork", &copied), Some("say hi"));
        assert_eq!(Preambles::default().strip("fork", &copied), None);
    }

    #[test]
    fn similar_text_from_the_user_is_never_stripped() {
        let none = Preambles::default();
        let known = Preambles {
            exact: vec![manager_launch("s1")],
            origins: vec![],
        };
        for text in [
            // Another session's header.
            format!("{}\n{SKILLS}\n\nhello", header("other")),
            // A session id that merely starts like this one.
            format!("{}\n{SKILLS}\n\nhello", header("s1-x")),
            // The first sentence alone, as a user might quote it.
            format!("You are running inside Workspacer session s1 with access to the local workspacer MCP facade.\n\nhello"),
            // Prose that starts the same way.
            "You are running inside Workspacer session s1, right? Explain the facade.".into(),
            // The header with no skills line and no separator: cannot be placed.
            format!("{}\n{DOCTRINE}\n\nhello", header("s1")),
            // The recorded text without its separator.
            format!("{}hello", manager_launch("s1")),
            format!("{}\nhello", manager_launch("s1")),
            // The recorded text, but not at the start.
            format!("note: {}\n\nhello", manager_launch("s1")),
        ] {
            assert_eq!(none.strip("s1", &text), None, "{text}");
            if !text.starts_with(&manager_launch("s1")) || !text[manager_launch("s1").len()..].starts_with("\n\n") {
                assert_eq!(known.strip("s1", &text), None, "{text}");
            }
        }
        let mut items = vec![user("You are running inside Workspacer session s1 today")];
        known.strip_items("s1", &mut items);
        assert_eq!(
            texts(&items),
            ["You are running inside Workspacer session s1 today"]
        );
    }

    #[test]
    fn transcript_content_strips_in_either_shape() {
        let known = Preambles {
            exact: vec!["PRE".into()],
            origins: vec![],
        };
        let mut plain = Value::String("PRE\n\nhi".into());
        known.strip_content("s", &mut plain);
        assert_eq!(plain, "hi");
        let mut blocks = serde_json::json!([
            {"type": "image", "source": {}},
            {"type": "text", "text": "PRE\n\nhi"}
        ]);
        known.strip_content("s", &mut blocks);
        assert_eq!(blocks[1]["text"], "hi");
    }

    #[test]
    fn history_prompts_hide_a_clipped_preamble() {
        let full = format!("{}\n\nsay hi", manager_launch("s1"));
        assert_eq!(visible_prompt("s1", &full).as_deref(), Some("say hi"));
        let clipped: String = full.chars().take(120).collect();
        assert_eq!(visible_prompt("s1", &clipped), None);
        let tiny: String = full.chars().take(50).collect();
        assert_eq!(visible_prompt("s1", &tiny), None);
        assert_eq!(
            visible_prompt("s1", "fix the login bug").as_deref(),
            Some("fix the login bug")
        );
        assert_eq!(
            visible_prompt("s1", "You are running inside Workspacer session s2 hmm").as_deref(),
            Some("You are running inside Workspacer session s2 hmm")
        );
    }
}
