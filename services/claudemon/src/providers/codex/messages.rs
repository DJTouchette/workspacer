//! The text of our thread's messages, as the chat is to have it.
//!
//! A message streams in pieces, and comes whole at its end. A driver that
//! joined a turn which was running already does not know what it missed, so
//! it takes only whole messages until one begins before its eyes.

use std::collections::HashSet;

use serde_json::Value;

use super::reasoning_text;
use crate::providers::AgentUpdate;
use crate::session::ConversationStore;

/// The id that every review's answer had in a Codex before 0.155.
const REVIEW: &str = "review_rollout_assistant";

#[derive(Debug, Default)]
pub(super) struct Messages {
    /// Those that began while we listened, and are not over.
    begun: HashSet<String>,
    /// A turn began while we listened.
    listening: bool,
}

impl Messages {
    /// Whether this is a piece of a message whose start was missed.
    pub(super) fn is_torn(&mut self, method: &str, params: &Value) -> bool {
        let id = |value: &Value| value.as_str().map(str::to_owned);
        match method {
            "turn/started" => self.listening = true,
            "item/started" => self.begun.extend(id(&params["item"]["id"])),
            "item/agentMessage/delta"
            | "item/reasoning/summaryTextDelta"
            | "item/reasoning/summaryPartAdded" => {
                let id = id(&params["itemId"]);
                return !self.listening && id.is_some_and(|id| !self.begun.contains(&id));
            }
            _ => {}
        }
        false
    }

    /// What the chat still lacks of the message or thought that ended with an
    /// `item/completed` that says `params`.
    pub(super) fn rest(
        &mut self,
        conv: &ConversationStore,
        session_id: &str,
        params: &Value,
    ) -> Vec<AgentUpdate> {
        let item = &params["item"];
        let Some(id) = item["id"].as_str().filter(|id| !id.is_empty()) else {
            return Vec::new();
        };
        self.begun.remove(id);
        let of_turn;
        let id = if id == REVIEW {
            of_turn = format!("{}/review", params["turnId"].as_str().unwrap_or_default());
            &of_turn
        } else {
            id
        };
        let (is_text, whole) = match item["type"].as_str() {
            // One that does not stream is pushed whole by `translate`.
            Some("agentMessage") if item["delivery"].is_null() => {
                (true, item["text"].as_str().unwrap_or_default().to_owned())
            }
            Some("reasoning") => (false, reasoning_text(item)),
            _ => return Vec::new(),
        };
        let (rest, _) = conv.rest_of_message(session_id, id, is_text, 0, &whole);
        if rest.trim().is_empty() {
            return Vec::new();
        }
        if !is_text {
            return vec![AgentUpdate::Reasoning {
                item_id: id.to_owned(),
                text: rest,
            }];
        }
        vec![
            AgentUpdate::Message(id.to_owned()),
            AgentUpdate::AssistantText(rest),
        ]
    }
}
