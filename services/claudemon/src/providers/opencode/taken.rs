//! What the chat holds of the server's messages.
//!
//! OpenCode keeps every message and its parts under ids of its own, tells
//! them again whenever they change, and hands over the whole list when asked.
//! So nothing is counted here: a part is new when the chat has nothing under
//! its id, and of a text it is what goes beyond what the chat holds. The chat
//! carries those ids (a text's and a tool's are their part's), so the next
//! engine learns from it where this one was.

use std::collections::{HashMap, HashSet, VecDeque};

use serde_json::{json, Value};

use super::translate;
use crate::providers::updates::rfc3339_of_ms;
use crate::providers::{cut_short, AgentUpdate};
use crate::session::conversation::ConversationItem;
use crate::session::state::PlanStep;

#[derive(Debug, Default)]
struct Text {
    /// How much of it the chat holds, in bytes.
    taken: usize,
    /// How much of it was streamed to this driver; `None` when it began
    /// before this driver listened, so that nobody knows where a delta goes.
    heard: Option<usize>,
}

#[derive(Debug, Default)]
pub(super) struct Taken {
    /// Messages of the user's that the chat holds.
    users: HashSet<String>,
    /// Whether a message is the user's.
    from_user: HashMap<String, bool>,
    texts: HashMap<String, Text>,
    /// Tool calls the chat holds, and whether with their result.
    tools: HashMap<String, bool>,
    /// Plans and errors of the chat not met in the server's list yet: they
    /// carry no id.
    plans: VecDeque<Vec<PlanStep>>,
    errors: Vec<String>,
    /// A text that was being written when this driver joined: all of it comes
    /// at its end, and what its message does meanwhile waits for that.
    open: Option<Open>,
    /// The last step reached its limit. Unless another follows, that is how
    /// the turn ends.
    cut: Option<AgentUpdate>,
    /// The turn has ended. What was being said then is told only after that,
    /// with a second end: it is no work, before an answer begins anew.
    over: bool,
    /// Messages whose tokens were counted.
    counted: HashSet<String>,
    /// The sessions its `task` calls run in, and those calls.
    tasks: HashMap<String, String>,
}

#[derive(Debug)]
struct Open {
    message: String,
    part: String,
    waiting: Vec<Value>,
}

/// Something of the server's list the chat lacks, and when it happened.
pub(super) type Missed = (AgentUpdate, Option<String>);

impl Taken {
    pub(super) fn in_chat(items: &[ConversationItem]) -> Self {
        let mut held = Self::default();
        for item in items {
            match item {
                ConversationItem::UserMessage {
                    message_id: Some(id),
                    ..
                } => {
                    held.users.insert(id.clone());
                }
                ConversationItem::AssistantText {
                    text,
                    message_id: Some(id),
                    ..
                } => held.texts.entry(id.clone()).or_default().taken += text.len(),
                ConversationItem::AssistantText { text, .. } => held.errors.push(text.clone()),
                ConversationItem::ToolUse { id, .. } => {
                    held.tools.entry(id.clone()).or_default();
                }
                ConversationItem::ToolResult { tool_use_id, .. } => {
                    held.tools.insert(tool_use_id.clone(), true);
                }
                ConversationItem::Plan { steps, .. } => held.plans.push_back(steps.clone()),
                _ => {}
            }
        }
        held
    }

    /// The chat holds the user's message `id`: it was put there as it was
    /// sent.
    pub(super) fn sent(&mut self, id: &str) {
        self.users.insert(id.to_owned());
    }

    /// The subagent row of the child session `child`: that of the call that
    /// started it, once the call has said so.
    pub(super) fn row_of<'a>(&'a self, child: &'a str) -> &'a str {
        self.tasks.get(child).map_or(child, String::as_str)
    }

    pub(super) fn has_message(&self, id: &str) -> bool {
        self.users.contains(id)
    }

    /// Whether a text is told once it ends.
    pub(super) fn awaits_an_end(&self) -> bool {
        self.open.is_some()
    }

    /// What `event` brings that the chat lacks.
    pub(super) fn event(&mut self, event: &Value) -> Vec<AgentUpdate> {
        let Some(mut open) = self.open.take() else {
            return self.take(event);
        };
        let props = &event["properties"];
        match event["type"].as_str() {
            // Its end, or its beginning after all.
            Some("message.part.updated") if props["part"]["id"] == open.part.as_str() => {
                let mut updates = self.take(event);
                for event in &open.waiting {
                    updates.extend(self.take(event));
                }
                return updates;
            }
            Some("session.idle" | "session.error") => {
                let waiting = open.waiting.iter().chain([event]);
                return waiting.flat_map(|event| self.take(event)).collect();
            }
            Some("message.part.delta") if props["partID"] == open.part.as_str() => {}
            Some("message.part.delta" | "message.part.updated")
                if [&props["part"], props]
                    .iter()
                    .any(|at| at["messageID"] == open.message.as_str()) =>
            {
                open.waiting.push(event.clone());
            }
            _ => {
                let updates = self.take(event);
                self.open = Some(open);
                return updates;
            }
        }
        self.open = Some(open);
        vec![AgentUpdate::Busy]
    }

    fn take(&mut self, event: &Value) -> Vec<AgentUpdate> {
        let props = &event["properties"];
        let mut updates = match event["type"].as_str() {
            Some("message.updated") => {
                self.note_role(&props["info"]);
                // The server adds to it after the turn: nothing is at work.
                if props["info"]["role"] == "user" {
                    return Vec::new();
                }
                let info = &props["info"];
                self.over &= info["error"].is_object() || !info["time"]["completed"].is_null();
                translate(event)
            }
            Some("message.part.delta") => return self.delta(props),
            Some("message.part.updated") => {
                let part = &props["part"];
                match part["type"].as_str() {
                    Some("step-start") => self.cut = None,
                    Some("step-finish") => {
                        let reason = part["reason"].as_str().unwrap_or_default();
                        self.cut = cut_short("OpenCode", reason);
                    }
                    _ => {}
                }
                self.part(event)
            }
            Some("session.idle") => {
                self.over = true;
                let cut = self.cut.take();
                return cut.into_iter().chain(translate(event)).collect();
            }
            Some("session.error") => {
                self.cut = None;
                return translate(event);
            }
            _ => return translate(event),
        };
        self.count_once(props, &mut updates);
        if self.over {
            updates.retain(|update| !matches!(update, AgentUpdate::Busy));
        }
        updates
    }

    fn note_role(&mut self, info: &Value) {
        if let (Some(id), Some(role)) = (info["id"].as_str(), info["role"].as_str()) {
            self.from_user.insert(id.to_owned(), role == "user");
        }
    }

    /// A message's tokens come with its last step and again with every update
    /// of the message.
    fn count_once(&mut self, props: &Value, updates: &mut Vec<AgentUpdate>) {
        let id = props
            .pointer("/part/messageID")
            .or_else(|| props.pointer("/info/id"))
            .and_then(Value::as_str);
        let Some(id) = id else { return };
        updates.retain(|update| {
            let AgentUpdate::Usage {
                input_tokens,
                output_tokens,
                ..
            } = update
            else {
                return true;
            };
            let used = input_tokens.unwrap_or(0) + output_tokens.unwrap_or(0) > 0;
            // The first update of a message only names its model.
            !self.counted.contains(id) && (!used || self.counted.insert(id.to_owned()))
        });
    }

    fn part(&mut self, event: &Value) -> Vec<AgentUpdate> {
        let part = &event["properties"]["part"];
        match part["type"].as_str() {
            Some("text") => {
                let (Some(id), Some(text)) = (part["id"].as_str(), part["text"].as_str()) else {
                    return translate(event);
                };
                let message = part["messageID"].as_str().unwrap_or_default();
                if self.from_user.get(message) == Some(&true) {
                    // Its own additions (a file's content) are not the user's.
                    if part["synthetic"] == true || text.is_empty() {
                        return Vec::new();
                    }
                    if !self.users.insert(message.to_owned()) {
                        return Vec::new();
                    }
                    return vec![AgentUpdate::UserMessage {
                        id: message.to_owned(),
                        text: text.to_owned(),
                    }];
                }
                let known = self.texts.entry(id.to_owned()).or_default();
                known.heard = Some(text.len());
                let new = text.get(known.taken..).unwrap_or_default().to_owned();
                known.taken = known.taken.max(text.len());
                said(id, new)
            }
            Some("tool") => self.tool(event, part),
            _ => translate(event),
        }
    }

    fn delta(&mut self, props: &Value) -> Vec<AgentUpdate> {
        let (Some(id), Some("text"), Some(delta)) = (
            props["partID"].as_str(),
            props["field"].as_str(),
            props["delta"].as_str(),
        ) else {
            return Vec::new();
        };
        // Also a part that is not one of text: only those are noted.
        let Some(known) = self.texts.get_mut(id) else {
            return Vec::new();
        };
        let Some(at) = known.heard else {
            return Vec::new();
        };
        let end = at + delta.len();
        known.heard = Some(end);
        let held = known.taken.saturating_sub(at);
        let new = delta.get(held..).unwrap_or_default().to_owned();
        known.taken = known.taken.max(end);
        said(id, new)
    }

    fn tool(&mut self, event: &Value, part: &Value) -> Vec<AgentUpdate> {
        let state = &part["state"];
        let mut updates = translate(event);
        // Its input is still being written.
        if state["status"] == "pending" {
            updates.retain(|u| !matches!(u, AgentUpdate::ToolUse { .. } | AgentUpdate::Plan(_)));
            return updates;
        }
        let Some(call) = part["id"].as_str() else {
            return updates;
        };
        if let Some(child) = state["metadata"]["sessionId"].as_str() {
            let row = updates.iter().find_map(|update| match update {
                AgentUpdate::Subagent(row) => Some(row.id.clone()),
                _ => None,
            });
            self.tasks.extend(row.map(|row| (child.to_owned(), row)));
        }
        let is_plan = updates.iter().any(|u| matches!(u, AgentUpdate::Plan(_)));
        let known = self.tools.contains_key(call);
        let done = self.tools.entry(call.to_owned()).or_default();
        if known {
            updates.retain(|u| !matches!(u, AgentUpdate::ToolUse { .. } | AgentUpdate::Plan(_)));
        }
        let result = match state["status"].as_str() {
            Some("completed") => state["output"].as_str(),
            Some("error") => state["error"].as_str(),
            _ => None,
        };
        if let Some(content) = result.filter(|_| !std::mem::replace(done, true) && !is_plan) {
            updates.push(AgentUpdate::ToolResult {
                tool_use_id: call.to_owned(),
                content: content.to_owned(),
                is_error: state["status"] == "error",
            });
        }
        updates
    }

    /// What of the server's list of `messages` the chat lacks, in order. What
    /// comes before the first of them the chat knows is older than what was
    /// looked at of it, and not missing. `busy`: the server is at work on the
    /// last one.
    pub(super) fn missed(&mut self, messages: &[Value], busy: bool) -> Vec<Missed> {
        let empty = self.users.is_empty() && self.texts.is_empty() && self.tools.is_empty();
        let mut before = !empty && messages.iter().any(|m| self.knows(m));
        let mut missed = Vec::new();
        // One before it that has no end never gets one: its server died.
        let at_work = messages
            .iter()
            .rposition(|message| message["info"]["role"] == "assistant")
            .filter(|_| busy);
        for (nth, message) in messages.iter().enumerate() {
            let info = &message["info"];
            self.note_role(info);
            let parts = message["parts"].as_array().map_or(&[][..], Vec::as_slice);
            for part in parts {
                before &= !self.knows_part(info, part);
                let event = json!({
                    "type": "message.part.updated",
                    "properties": { "part": part, "role": info["role"] },
                });
                if let Some(open) = &mut self.open {
                    open.waiting.push(event);
                    continue;
                }
                let mut updates = self.take(&event);
                self.leave_out_known_plan(&mut updates);
                let at = ["/time/start", "/state/time/start"]
                    .iter()
                    .find_map(|p| part.pointer(p))
                    .or_else(|| info.pointer("/time/created"));
                let done = part.pointer("/state/time/end");
                for update in updates {
                    let result = matches!(update, AgentUpdate::ToolResult { .. });
                    let at = if result { done.or(at) } else { at };
                    if !before || !is_chat(&update) {
                        missed.push((update, at.and_then(Value::as_i64).and_then(rfc3339_of_ms)));
                    }
                }
                // Heard of here, but not from its beginning.
                if let Some((id, text)) = part["id"]
                    .as_str()
                    .and_then(|id| Some((id, self.texts.get_mut(id)?)))
                {
                    text.heard = None;
                    if at_work == Some(nth) && !is_written(part) {
                        self.open = Some(Open {
                            message: part["messageID"].as_str().unwrap_or_default().to_owned(),
                            part: id.to_owned(),
                            waiting: Vec::new(),
                        });
                    }
                }
            }
            let mut updates = self.take(&json!({
                "type": "message.updated",
                "properties": { "info": info },
            }));
            updates.retain(|u| matches!(u, AgentUpdate::Usage { .. }));
            if info["error"].is_object() {
                updates.extend(super::failure(&info["error"]).filter(|failure| {
                    let AgentUpdate::Error(why) = failure else {
                        return false;
                    };
                    let held = self.errors.iter().position(|text| text.contains(why));
                    held.map(|ix| self.errors.remove(ix)).is_none() && !before
                }));
            }
            missed.extend(updates.into_iter().map(|update| (update, None)));
        }
        // From here on nothing is told again.
        self.plans.clear();
        self.errors.clear();
        if at_work.is_none() {
            self.over = true;
            self.cut = None;
        }
        missed
    }

    fn knows(&self, message: &Value) -> bool {
        let parts = message["parts"].as_array().map_or(&[][..], Vec::as_slice);
        parts
            .iter()
            .any(|part| self.knows_part(&message["info"], part))
    }

    fn knows_part(&self, info: &Value, part: &Value) -> bool {
        info["id"]
            .as_str()
            .is_some_and(|id| self.users.contains(id))
            || part["id"]
                .as_str()
                .is_some_and(|id| self.texts.contains_key(id) || self.tools.contains_key(id))
    }

    fn leave_out_known_plan(&mut self, updates: &mut Vec<AgentUpdate>) {
        updates.retain(|update| {
            let AgentUpdate::Plan(plan) = update else {
                return true;
            };
            let held = self.plans.iter().position(|steps| *steps == plan.steps);
            held.map(|ix| self.plans.drain(..=ix)).is_none()
        });
    }
}

/// The server keeps a text empty until it is complete.
fn is_written(text: &Value) -> bool {
    text["text"].as_str().is_some_and(|text| !text.is_empty()) || !text["time"]["end"].is_null()
}

/// Whether `update` shows in the chat, rather than only on the session's row.
fn is_chat(update: &AgentUpdate) -> bool {
    !matches!(update, AgentUpdate::Usage { .. } | AgentUpdate::Subagent(_))
}

fn said(part: &str, text: String) -> Vec<AgentUpdate> {
    let mut updates = vec![AgentUpdate::Busy];
    if !text.is_empty() {
        updates.push(AgentUpdate::Message(part.to_owned()));
        updates.push(AgentUpdate::AssistantText(text));
    }
    updates
}

#[cfg(test)]
mod tests;
