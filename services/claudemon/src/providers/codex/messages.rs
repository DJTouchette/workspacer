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
    /// Those that the chat had by then: it was read from the rollout, which was
    /// further on than what we hear.
    read: HashSet<String>,
    /// A turn began while we listened.
    listening: bool,
}

impl Messages {
    /// Whether this is a piece of a message whose start was missed, or that the
    /// chat has.
    pub(super) fn is_torn(
        &mut self,
        conv: &ConversationStore,
        session_id: &str,
        method: &str,
        params: &Value,
    ) -> bool {
        let id = |value: &Value| value.as_str().map(str::to_owned);
        match method {
            "turn/started" => self.listening = true,
            "item/started" => {
                if let Some(id) = id(&params["item"]["id"]) {
                    let is_text = params["item"]["type"] == "agentMessage";
                    if conv.rest_of_message(session_id, &id, is_text, 0, "").1 {
                        self.read.insert(id);
                    } else {
                        self.begun.insert(id);
                    }
                }
            }
            "item/agentMessage/delta"
            | "item/reasoning/summaryTextDelta"
            | "item/reasoning/summaryPartAdded" => {
                let id = id(&params["itemId"]);
                return id.is_some_and(|id| {
                    self.read.contains(&id) || !self.listening && !self.begun.contains(&id)
                });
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
        self.read.remove(id);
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
        // So that it stays one.
        conv.push_before(session_id, id, Vec::new());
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::session::conversation::ConversationItem;

    fn text(id: &str, text: &str) -> ConversationItem {
        ConversationItem::AssistantText {
            text: text.into(),
            message_id: Some(id.into()),
            timestamp: None,
            error: None,
        }
    }

    /// What `frames` bring a chat that has the message `had`.
    fn hears(had: &str, frames: &[(&str, Value)]) -> String {
        let conv = ConversationStore::new();
        conv.push("s", vec![text("had", had)]);
        let mut messages = Messages::default();
        for (method, params) in frames {
            let torn = messages.is_torn(&conv, "s", method, params);
            let said = |piece: &Value| {
                let id = params["itemId"].as_str().unwrap();
                conv.push("s", vec![text(id, piece.as_str().unwrap())]);
            };
            params.get("delta").filter(|_| !torn).map(said);
            if *method == "item/completed" {
                for update in messages.rest(&conv, "s", params) {
                    if let AgentUpdate::AssistantText(rest) = update {
                        let id = params["item"]["id"].as_str().unwrap();
                        conv.push("s", vec![text(id, &rest)]);
                    }
                }
            }
        }
        let texts = conv.whole_chat("s").unwrap().unwrap().items;
        let texts = texts.iter().map(|item| match item {
            ConversationItem::AssistantText { text, .. } => text.as_str(),
            _ => "?",
        });
        texts.collect::<Vec<_>>().join("|")
    }

    fn message(method: &'static str, id: &str, text: &str) -> (&'static str, Value) {
        let item = json!({ "type": "agentMessage", "id": id, "text": text });
        (method, json!({ "turnId": "t", "item": item }))
    }

    fn piece(id: &str, text: &str) -> (&'static str, Value) {
        let params = json!({ "itemId": id, "delta": text });
        ("item/agentMessage/delta", params)
    }

    #[test]
    fn a_message_whose_start_was_missed_comes_whole_at_its_end() {
        let frames = [
            piece("new", "end"),
            message("item/completed", "new", "start and end"),
        ];
        assert_eq!(hears("had", &frames), "had|start and end");
    }

    #[test]
    fn a_message_that_was_read_in_the_rollout_is_not_added_as_it_streams() {
        let frames = [
            ("turn/started", json!({ "turnId": "t" })),
            message("item/started", "had", ""),
            piece("had", "one "),
            piece("had", "two"),
            message("item/completed", "had", "one two"),
            message("item/started", "new", ""),
            piece("new", "three"),
            message("item/completed", "new", "three"),
        ];
        assert_eq!(hears("one two", &frames), "one two|three");
        assert_eq!(hears("one", &frames), "one two|three");
    }
}
