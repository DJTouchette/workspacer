//! Reactions on messages: the agent's on yours, yours on the agent's. They
//! are not part of the log (they come and go on messages of any age), so the
//! engine sends the whole list whenever it changes, and each row shows what
//! its message carries.
use serde::{Deserialize, Serialize};
pub use workspacer_kernel::reactions::{REACTIONS, reaction_name};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reactor {
    User,
    /// Anyone else is the agent's side.
    #[default]
    #[serde(other)]
    Agent,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reaction {
    /// The engine's name for the message (`Item::message_id`).
    #[serde(default)]
    pub message_id: String,
    #[serde(default)]
    pub by: Reactor,
    #[serde(default)]
    pub emoji: String,
}

/// Every reaction in one conversation, oldest first (`reactions` on a read, a
/// `ready` and a delta).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReactionList {
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub items: Vec<Reaction>,
}

impl ReactionList {
    /// Those a read or a `ready` carries: one without the field has none.
    pub fn of(reply: &serde_json::Value) -> Self {
        reply
            .get("reactions")
            .and_then(|list| serde_json::from_value(list.clone()).ok())
            .unwrap_or_default()
    }

    pub fn on(&self, message_id: &str) -> Vec<Reaction> {
        if message_id.is_empty() {
            return Vec::new();
        }
        let on = self.items.iter().filter(|r| r.message_id == message_id);
        on.cloned().collect()
    }
}

/// What Antigravity, Copilot and OpenCode, in that order, put before the name
/// of a hub tool.
pub const SERVERS: [&str; 3] = ["mcp_workspacer_", "workspacer-", "workspacer_"];

/// The hub tool a call named `name` is: `mcp__workspacer__react` from Claude,
/// one of [`SERVERS`] before it from others, and the bare `react` from Codex,
/// which leaves the server out. Another server's tool is none.
pub fn hub_tool(name: &str) -> Option<&str> {
    let Some(rest) = name.strip_prefix("mcp__") else {
        let tool = SERVERS.iter().find_map(|server| name.strip_prefix(server));
        return tool.or(Some(name));
    };
    let (server, tool) = rest.split_once("__")?;
    server.starts_with("workspacer").then_some(tool)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::transcript::{ConversationSnapshot, Delta, Fold, Transcript};
    use serde_json::{Value, json};

    fn list(items: Value) -> ReactionList {
        ReactionList::of(&json!({"reactions": {"version": items.to_string(), "items": items}}))
    }

    fn reacted(transcript: &Transcript) -> Vec<Vec<&str>> {
        let rows = transcript.rows.iter();
        rows.map(|row| row.reactions.iter().map(|r| r.emoji.as_str()).collect())
            .collect()
    }

    #[test]
    fn a_reaction_follows_its_message_and_no_sequence() {
        let up = json!({"message_id":"m1","by":"user","emoji":"👍"});
        let mut transcript = Transcript::default();
        transcript.set_reactions(list(json!([up])));
        transcript.snapshot(ConversationSnapshot {
            seq: 2,
            first_seq: 1,
            items: serde_json::from_value(json!([
                {"kind":"user_message","text":"Is it on?","message_id":"u1"},
                {"kind":"assistant_text","text":"Yes.","message_id":"m1"}
            ]))
            .unwrap(),
        });
        assert_eq!(reacted(&transcript), [vec![], vec!["👍"]]);
        // Changed, with one from the agent: no item, so the cursor stands.
        let changed: Delta = serde_json::from_value(json!({"seq":2,"items":[],"reactions":{
            "version":"b","items":[
                {"message_id":"m1","by":"user","emoji":"🎉"},
                {"message_id":"u1","by":"agent","emoji":"👍"}]}}))
        .unwrap();
        assert_eq!(transcript.delta(changed.clone(), true), Fold::Changed);
        assert_eq!(transcript.delta(changed, true), Fold::Unchanged);
        assert_eq!(transcript.seq, Some(2));
        assert_eq!(transcript.rows[0].reaction(Reactor::Agent), Some("👍"));
        assert_eq!(transcript.rows[1].reaction(Reactor::User), Some("🎉"));
        // Text that comes later moves neither; another message is another row.
        let more: Delta = serde_json::from_value(json!({"seq":4,"items":[
            {"kind":"assistant_text","text":" Still.","message_id":"m1"},
            {"kind":"assistant_text","text":"More.","message_id":"m2"}]}))
        .unwrap();
        assert_eq!(transcript.delta(more, true), Fold::Changed);
        assert_eq!(transcript.rows[1].text, "Yes. Still.");
        assert_eq!(reacted(&transcript), [vec!["👍"], vec!["🎉"], vec![]]);
        // A read without any says there are none.
        transcript.set_reactions(ReactionList::of(&json!({"items":[]})));
        assert_eq!(reacted(&transcript), [vec![] as Vec<&str>, vec![], vec![]]);
    }

    #[test]
    fn a_hub_tool_is_named_with_or_without_its_server() {
        assert_eq!(hub_tool("mcp__workspacer__react"), Some("react"));
        for name in [
            "react",
            "mcp_workspacer_react",
            "workspacer-react",
            "workspacer_react",
        ] {
            assert_eq!(hub_tool(name), Some("react"), "{name}");
        }
        assert_eq!(hub_tool("mcp__other__react"), None);
    }
}
