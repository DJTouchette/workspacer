//! What a driver did not hear of its thread, and takes from the rollout.

use serde_json::Value;

use crate::providers::updates::conversation_item;
use crate::providers::AgentUpdate;
use crate::session::conversation::{call_key, turn_end, CodexFile, Settled, Told};
use crate::session::ConversationStore;

/// Where the chat of a driver's session is with the thread's rollout.
#[derive(Debug, Default)]
pub(super) struct Settling {
    /// The chat may have only a part of the turn that runs, or of one before.
    missed: bool,
    /// What it has from the rollout. The same can still be told live.
    told: Told,
    /// That is from a whole rollout: later ones need only its last turns.
    read_all: bool,
    /// The message or thought that is being written.
    writing: Option<String>,
    /// Codex tells only what a command said last, if it paused.
    tells_ends: bool,
}

/// Whether the Codex that answers `initialize` with `result` is older than
/// 0.160. What it does not tell of a command's output is in the rollout.
fn tells_ends(result: &Value) -> bool {
    let named = result["userAgent"].as_str().unwrap_or_default();
    let version = named.split_once('/').map_or("", |(_, version)| version);
    let mut parts = version.split('.').map(|part| part.parse::<u32>().ok());
    matches!((parts.next().flatten(), parts.next().flatten()), (Some(0), Some(minor)) if minor < 160)
}

impl Settling {
    /// Something of the thread was missed until now.
    pub(super) fn missed(&mut self) {
        self.missed = true;
    }

    /// Codex answered `initialize` with `result`.
    pub(super) fn talks_to(&mut self, result: &Value) {
        self.tells_ends = tells_ends(result);
    }

    /// Whether the chat is to be settled before the end of a turn is taken in
    /// (blocking, a small read).
    pub(super) fn is_due(&self, conv: &ConversationStore, session_id: &str) -> bool {
        self.missed || conv.has_loose_ends(session_id)
    }

    /// What reads the rollout to settle the chat.
    pub(super) fn reader(&self) -> CodexFile {
        match self.read_all {
            true => CodexFile::read_before(),
            false => CodexFile::new(false),
        }
    }

    /// The chat was settled, and has the calls from the rollout that `settled`
    /// tells of.
    pub(super) fn settled(&mut self, settled: &Settled) {
        let told = &settled.told;
        self.told.add(told);
        self.read_all |= !settled.is_put_off && settled.problem.is_none();
        self.writing = told.writing.clone().or(self.writing.take());
    }

    /// `turn` is over. `settled`: what came of settling the chat before this,
    /// if it was due. Whether the chat now has all up to here.
    pub(super) fn turn_over(&mut self, turn: &str, settled: Option<Option<&Settled>>) -> bool {
        self.writing = None;
        let Some(settled) = settled else {
            return true;
        };
        let is_put_off = settled.is_some_and(|settled| settled.is_put_off);
        let is_there = settled.is_some_and(|settled| settled.is_up_to(&turn_end(turn)));
        // Else the next turn's end is to find it in the rollout.
        self.missed = !is_put_off && !is_there;
        is_put_off
    }

    /// Whether the chat has the message `text` of the frame `params` under
    /// another id, as it is from an older Codex: it came from the rollout, or
    /// an engine sent it that is gone.
    pub(super) fn has_message(
        &mut self,
        conv: &ConversationStore,
        session_id: &str,
        params: &Value,
        text: &str,
    ) -> bool {
        let turn = params["turnId"].as_str().unwrap_or_default();
        let has = self.told.is_sent(turn, text) || self.missed && conv.has_sent(session_id, text);
        // It may be another that says the same.
        self.missed |= has;
        has
    }

    /// Take those of `updates`, which the frame `method` says, that the chat
    /// has from the rollout.
    pub(super) fn known(
        &mut self,
        method: &str,
        params: &Value,
        updates: &mut Vec<AgentUpdate>,
    ) -> Vec<AgentUpdate> {
        let turn = params["turnId"].as_str().unwrap_or_default();
        let id = params["item"]["id"].as_str().unwrap_or_default();
        let (mut known, mut left) = (Vec::new(), Vec::new());
        // Nor of one that was refused, whatever its version, more than that.
        self.missed |= method == "item/completed"
            && params["item"]["type"] == "commandExecution"
            && (self.tells_ends || params["item"]["status"] == "declined");
        for update in updates.drain(..) {
            let is_known = match &update {
                AgentUpdate::ToolUse { id, .. } => self.told.begun.contains(&call_key(turn, id)),
                AgentUpdate::ToolResult { tool_use_id, .. } => {
                    self.told.over.contains(&call_key(turn, tool_use_id))
                }
                AgentUpdate::Compacted { .. } => {
                    let id = (method == "item/completed").then_some(id);
                    let is_known = self.told.is_compacted(turn, id);
                    self.told.heard_compacted(turn);
                    is_known
                }
                _ => false,
            };
            // A model that gives two calls one id may mean another.
            self.missed |= is_known;
            let of = if is_known { &mut known } else { &mut left };
            of.push(update);
        }
        *updates = left;
        known
    }

    /// Put the results among `updates` before the message that is being
    /// written: so they are in the rollout, and it stays one. What is done with
    /// them but for the chat is for the caller.
    pub(super) fn slip_in(
        &mut self,
        conv: &ConversationStore,
        session_id: &str,
        (method, params): (&str, &Value),
        updates: &mut Vec<AgentUpdate>,
    ) -> Vec<AgentUpdate> {
        match method {
            "item/agentMessage/delta" | "item/reasoning/summaryTextDelta" => {
                self.writing = params["itemId"].as_str().map(str::to_owned);
                if let Some(writing) = &self.writing {
                    conv.push_before(session_id, writing, Vec::new());
                }
            }
            "item/completed" => {
                let of = params["item"]["id"].as_str();
                self.writing.take_if(|writing| Some(writing.as_str()) == of);
            }
            _ => {}
        }
        let Some(writing) = &self.writing else {
            return Vec::new();
        };
        let is_result = |update: &AgentUpdate| matches!(update, AgentUpdate::ToolResult { .. });
        let items: Vec<_> = updates
            .iter()
            .filter(|update| is_result(update))
            .filter_map(conversation_item)
            .collect();
        if items.is_empty() || !conv.push_before(session_id, writing, items) {
            return Vec::new();
        }
        let (results, others) = updates.drain(..).partition(is_result);
        *updates = others;
        results
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::session::conversation::ConversationItem;

    /// A newer Codex says it in both ways.
    #[test]
    fn a_compaction_that_is_told_twice_is_in_the_chat_once() {
        let mut settling = Settling::default();
        let item = json!({ "type": "contextCompaction", "id": "c1" });
        let one = json!({ "turnId": "t", "item": item });
        let left = |settling: &mut Settling, method: &str, params: &Value| {
            let mut updates = vec![AgentUpdate::Compacted {
                trigger: None,
                pre_tokens: None,
                post_tokens: None,
            }];
            settling.known(method, params, &mut updates);
            updates.len()
        };
        assert_eq!(left(&mut settling, "item/completed", &one), 1);
        assert_eq!(
            left(&mut settling, "thread/compacted", &json!({ "turnId": "t" })),
            0
        );
        let another = json!({ "turnId": "t2", "item": { "id": "c2" } });
        assert_eq!(left(&mut settling, "item/completed", &another), 1);
    }

    #[test]
    fn a_command_that_codex_did_not_tell_all_of_is_looked_up_in_the_rollout() {
        let conv = ConversationStore::new();
        let over = json!({ "turnId": "t", "item": { "type": "commandExecution", "id": "c" } });
        for (agent, is_due) in [
            (
                "workspacer/0.149.0 (Ubuntu 24.4.0; x86_64) unknown (workspacer; 0.1)",
                true,
            ),
            ("workspacer/0.159.3-alpha.1 (Mac OS 15; arm64)", true),
            ("workspacer/0.160.0 (Ubuntu 24.4.0; x86_64)", false),
            ("workspacer/1.2.0 (Ubuntu 24.4.0; x86_64)", false),
            ("", false),
        ] {
            let mut settling = Settling::default();
            settling.talks_to(&json!({ "userAgent": agent }));
            settling.known("item/started", &over, &mut Vec::new());
            assert!(!settling.is_due(&conv, "s"));
            settling.known("item/completed", &over, &mut Vec::new());
            assert_eq!(settling.is_due(&conv, "s"), is_due, "{agent}");
            let mut refused = over.clone();
            refused["item"]["status"] = "declined".into();
            settling.known("item/completed", &refused, &mut Vec::new());
            assert!(settling.is_due(&conv, "s"), "{agent}");
        }
    }

    #[test]
    fn a_result_goes_before_the_answer_that_is_being_written() {
        let conv = ConversationStore::new();
        let text = |text: &str| ConversationItem::AssistantText {
            text: text.into(),
            message_id: Some("m1".into()),
            timestamp: None,
            error: None,
        };
        conv.push("s", vec![text("so ")]);
        let mut settling = Settling::default();
        let delta = json!({ "itemId": "m1" });
        let begins = ("item/agentMessage/delta", &delta);
        settling.slip_in(&conv, "s", begins, &mut Vec::new());
        let result = || AgentUpdate::ToolResult {
            tool_use_id: "call".into(),
            content: "done".into(),
            is_error: false,
        };
        let mut updates = vec![result()];
        let over = ("item/completed", &json!({ "item": { "id": "call" } }));
        let taken = settling.slip_in(&conv, "s", over, &mut updates);
        assert_eq!((taken.len(), updates.len()), (1, 0));
        conv.push("s", vec![text("far")]);
        let (_, chat) = conv.snapshot("s").unwrap();
        assert!(matches!(chat[0], ConversationItem::ToolResult { .. }));
        let whole = |item: &ConversationItem| matches!(item, ConversationItem::AssistantText { text, .. } if text == "so far");
        assert!(chat.len() == 2 && whole(&chat[1]));

        // One that an earlier engine began is known to go on by its next piece.
        conv.push("s", vec![conversation_item(&result()).unwrap()]);
        let mut settling = Settling::default();
        settling.slip_in(&conv, "s", begins, &mut Vec::new());
        conv.push("s", vec![text(" away")]);
        let (_, chat) = conv.snapshot("s").unwrap();
        let is_far = |item: &ConversationItem| matches!(item, ConversationItem::AssistantText { text, .. } if text == "so far away");
        assert!(chat.len() == 3 && is_far(&chat[2]));

        // Nothing is being written after its end.
        let over = ("item/completed", &json!({ "item": { "id": "m1" } }));
        settling.slip_in(&conv, "s", over, &mut Vec::new());
        let mut updates = vec![result()];
        assert!(settling.slip_in(&conv, "s", over, &mut updates).is_empty());
        assert_eq!(updates.len(), 1);
    }
}
