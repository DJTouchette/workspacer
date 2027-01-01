//! What a driver did not hear of its thread, and takes from the rollout.

use serde_json::Value;

use crate::providers::AgentUpdate;
use crate::session::conversation::{call_key, turn_end, Settled, Told};
use crate::session::ConversationStore;

/// Where the chat of a driver's session is with the thread's rollout.
#[derive(Debug, Default)]
pub(super) struct Settling {
    /// The chat may have only a part of the turn that runs, or of one before.
    missed: bool,
    /// What it has from the rollout. The same can still be told live.
    told: Told,
}

impl Settling {
    /// Something of the thread was missed until now.
    pub(super) fn missed(&mut self) {
        self.missed = true;
    }

    /// Whether the chat is to be settled before the end of a turn is taken in
    /// (blocking, a small read).
    pub(super) fn is_due(&self, conv: &ConversationStore, session_id: &str) -> bool {
        self.missed || conv.has_loose_ends(session_id)
    }

    /// The chat was settled, and has these calls from the rollout.
    pub(super) fn settled(&mut self, told: &Told) {
        self.told.add(told);
    }

    /// `turn` is over. `settled`: what came of settling the chat before this,
    /// if it was due. Whether the chat now has all up to here.
    pub(super) fn turn_over(&mut self, turn: &str, settled: Option<Option<&Settled>>) -> bool {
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
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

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
}
