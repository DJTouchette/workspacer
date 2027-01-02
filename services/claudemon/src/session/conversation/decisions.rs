//! What was decided on a pending request (an approval, a plan, a question),
//! kept as an item of the conversation.
//!
//! No provider's transcript says who allowed a tool, for how long, or with
//! what note, so the engine records it: in the live log as it happens, and in
//! the store (`Db::record_decision`) so a replayed log gets it back. A replay
//! places each decision by the tool call it settled, or by its time when no
//! call names it.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ConversationItem, ConversationStore, RECENT_SCAN};
use crate::session::state::{Pending, PendingQuestion};
use crate::session::store::{ManagedAnswer, ManagedDecision};

/// Longest answer, note or command line a record keeps.
const MAX_TEXT: usize = 4000;
/// The same card settled again within this long is the same decision (two
/// clients answering at once): only the first is kept. Providers reuse
/// request ids across runs, so an id alone says nothing about later ones.
const SAME_DECISION_SECS: i64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Subject {
    Approval,
    Plan,
    Question,
    /// An MCP server's request for input.
    Elicitation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Allowed,
    /// Allowed with one of the card's "Always allow …" options.
    AllowedAlways,
    Denied,
    Answered,
    /// An elicitation turned down.
    Declined,
    /// Refused without asking anybody: Claude's Auto mode, a deny rule. The
    /// record's `note` says why.
    Blocked,
}

/// One question as it was asked, and what was answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecidedQuestion {
    pub question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub multi_select: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// Absent for a question left blank, and for a [`Self::secret`] one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// The answer was sensitive, so it is not kept.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secret: bool,
}

/// A settled pending request. It says what was decided, never by whom: a
/// supervising agent answers through the same routes a person does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub subject: Subject,
    pub outcome: Outcome,
    /// The card's `pending_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// The tool call it settled, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// The words of the "Always allow …" option that was picked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// The note given with a denial.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<DecidedQuestion>,
    /// RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
}

fn clip(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.chars().take(MAX_TEXT).collect())
}

pub(super) fn now() -> Option<String> {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .ok()
}

pub(super) fn at(timestamp: Option<&String>) -> Option<time::OffsetDateTime> {
    time::OffsetDateTime::parse(timestamp?, &time::format_description::well_known::Rfc3339).ok()
}

/// The tool call a card's raw request names, in each provider's spelling
/// (Codex's item id is its tool call's).
fn named_call(raw: &Value) -> Option<String> {
    ["tool_use_id", "itemId"]
        .iter()
        .find_map(|key| raw.get(key).and_then(Value::as_str))
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

impl Decision {
    /// What was said with it, for a search: the questions with their answers,
    /// and the user's note to a refusal.
    pub(super) fn words(&self) -> String {
        let asked = self.questions.iter().flat_map(|asked| {
            let header = asked.header.iter();
            header.chain([&asked.question]).chain(&asked.answer)
        });
        // Nobody wrote why a rule refused.
        let note = (self.note.iter()).filter(|_| self.outcome != Outcome::Blocked);
        let words: Vec<&str> = asked.chain(note).map(String::as_str).collect();
        words.join("\n")
    }

    /// `decision` on the approval `card`; `None` when it is a question.
    pub fn of_approval(card: &Pending, decision: &ManagedDecision) -> Option<Self> {
        let Pending::Approval { tool, summary, raw } = card else {
            return None;
        };
        let rule = decision.always_option.as_deref().and_then(|picked| {
            raw.get("always_options")?
                .as_array()?
                .iter()
                .find(|o| o.get("id").and_then(Value::as_str) == Some(picked))?
                .get("label")?
                .as_str()
                .and_then(clip)
        });
        Some(Self {
            subject: if tool.as_deref() == Some("ExitPlanMode") {
                Subject::Plan
            } else {
                Subject::Approval
            },
            outcome: match (decision.approve, &decision.always_option) {
                (false, _) => Outcome::Denied,
                (true, Some(_)) => Outcome::AllowedAlways,
                (true, None) => Outcome::Allowed,
            },
            request_id: card.pending_id().map(str::to_owned),
            tool_use_id: named_call(raw),
            tool: tool.clone(),
            summary: summary.as_deref().and_then(clip),
            rule,
            note: decision.note.as_deref().and_then(clip),
            questions: Vec::new(),
            timestamp: now(),
        })
    }

    /// `answer` to the question `card`; `None` when it is an approval.
    pub fn of_answer(card: &Pending, answer: &ManagedAnswer) -> Option<Self> {
        let Pending::Question { questions, raw } = card else {
            return None;
        };
        let answers = answers_of(questions, answer);
        // What was typed for an MCP server is between the user and that
        // server: only whether it was sent is kept.
        let server = questions.iter().find_map(|q| q.elicitation.clone());
        let declined =
            server.is_some() && answers.last().and_then(Option::as_deref) == Some("Decline");
        Some(Self {
            subject: if server.is_some() {
                Subject::Elicitation
            } else {
                Subject::Question
            },
            outcome: if declined {
                Outcome::Declined
            } else {
                Outcome::Answered
            },
            request_id: card.pending_id().map(str::to_owned),
            tool_use_id: named_call(raw),
            tool: None,
            summary: server.clone(),
            rule: None,
            note: None,
            questions: if server.is_some() {
                Vec::new()
            } else {
                questions
                    .iter()
                    .zip(answers)
                    .map(|(q, answer)| DecidedQuestion {
                        question: q.question.clone(),
                        header: q.header.clone(),
                        multi_select: q.multi_select,
                        options: q.options.iter().map(|o| o.label.clone()).collect(),
                        answer: answer.filter(|_| !q.secret),
                        secret: q.secret,
                    })
                    .collect()
            },
            timestamp: now(),
        })
    }

    /// The provider refused `call` by itself, for `why`. `summary` and the
    /// call's place in the log are known for the session's own calls only,
    /// not for a subagent's (`own` false).
    pub fn blocked(call: &str, tool: &str, summary: Option<&str>, why: &str, own: bool) -> Self {
        let call = Some(call).filter(|id| !id.is_empty()).map(str::to_owned);
        Self {
            subject: Subject::Approval,
            outcome: Outcome::Blocked,
            tool_use_id: call.clone().filter(|_| own),
            request_id: call,
            tool: clip(tool),
            summary: summary.and_then(clip),
            rule: None,
            note: clip(why),
            questions: Vec::new(),
            timestamp: now(),
        }
    }

    pub(super) fn at(&self) -> Option<time::OffsetDateTime> {
        at(self.timestamp.as_ref())
    }

    pub(super) fn same_as(&self, other: &Self) -> bool {
        self.request_id == other.request_id
            && self.tool_use_id == other.tool_use_id
            && self.subject == other.subject
            // A call is refused once: an agent's journal read again by the
            // next engine says so again, however much later.
            && (self.outcome == Outcome::Blocked
                && other.outcome == Outcome::Blocked
                && self.request_id.is_some()
                || match (at(self.timestamp.as_ref()), at(other.timestamp.as_ref())) {
                (Some(a), Some(b)) => (a - b).whole_seconds().abs() < SAME_DECISION_SECS,
                _ => true,
            })
    }

    /// Whether `item` is the call this settled, for a card that names none.
    fn asked_by(&self, item: &ConversationItem) -> bool {
        let ConversationItem::ToolUse { name, input, .. } = item else {
            return false;
        };
        match self.subject {
            Subject::Question => {
                name.ends_with("AskUserQuestion")
                    && self.questions.first().is_some_and(|asked| {
                        input["questions"][0]["question"].as_str() == Some(asked.question.as_str())
                    })
            }
            Subject::Plan => name == "ExitPlanMode",
            Subject::Approval => {
                self.tool.as_deref() == Some(name)
                    && self.summary.as_deref().is_some_and(|summary| {
                        ["command", "file_path", "path", "url"]
                            .iter()
                            .any(|key| input[key].as_str().map(str::trim) == Some(summary))
                    })
            }
            Subject::Elicitation => false,
        }
    }
}

/// Each question's answer: an option number is the option's label, anything
/// else is the text itself, as the drivers read them.
fn answers_of(questions: &[PendingQuestion], answer: &ManagedAnswer) -> Vec<Option<String>> {
    let label = |q: &PendingQuestion, raw: &str| {
        raw.trim()
            .parse::<usize>()
            .ok()
            .and_then(|n| q.options.get(n.checked_sub(1)?))
            .map(|o| o.label.clone())
            .or_else(|| clip(raw))
    };
    questions
        .iter()
        .enumerate()
        .map(|(ix, q)| match &answer.answers {
            Some(all) => {
                let raw = all.get(ix)?;
                let kinds = answer.answer_kinds.as_ref();
                match kinds.and_then(|k| k.get(ix)).map(String::as_str) {
                    Some("text") => clip(raw),
                    _ => label(q, raw),
                }
            }
            None if ix > 0 => None,
            None => match (answer.option, &answer.text) {
                (Some(option), _) => label(q, &option.to_string()),
                (None, Some(text)) => label(q, text),
                (None, None) => None,
            },
        })
        .collect()
}

pub(super) fn time_of(item: &ConversationItem) -> Option<time::OffsetDateTime> {
    use ConversationItem as I;
    match item {
        I::UserMessage { timestamp, .. }
        | I::AssistantText { timestamp, .. }
        | I::ToolUse { timestamp, .. }
        | I::ToolResult { timestamp, .. }
        | I::Reasoning { timestamp, .. } => at(timestamp.as_ref()),
        _ => None,
    }
}

impl ConversationItem {
    /// It happened at `at`, not when it was read. An item without a time (an
    /// error) stays without.
    pub(super) fn happened_at(&mut self, at: &str) {
        match self {
            Self::UserMessage { timestamp, .. }
            | Self::AssistantText { timestamp, .. }
            | Self::AssistantQuestions { timestamp, .. }
            | Self::AssistantNotice { timestamp, .. }
            | Self::ToolUse { timestamp, .. }
            | Self::ToolResult { timestamp, .. }
            | Self::Reasoning { timestamp, .. }
            | Self::SlashCommand { timestamp, .. }
            | Self::ModelSwitch { timestamp, .. }
            | Self::Compaction { timestamp, .. }
            | Self::CommandOutput { timestamp, .. }
            | Self::Plan {
                updated_at: timestamp,
                ..
            } => {
                if let Some(timestamp) = timestamp {
                    at.clone_into(timestamp);
                }
            }
            Self::Decision(_) => {}
            Self::Board { .. }
            | Self::PullRequest { .. }
            | Self::Ticket { .. }
            | Self::File { .. }
            | Self::Agent { .. } => {
                let timestamp = self.linked_mut().and_then(|it| it.timestamp.as_mut());
                if let Some(timestamp) = timestamp {
                    at.clone_into(timestamp);
                }
            }
        }
    }
}

/// Put `known` decisions back among replayed `items`: after the tool call each
/// settled, else before the first item later than it. One the items do not
/// reach (its call is in a part that was not read) is left out. Where each
/// was put, one after the other.
pub(super) fn place(items: &mut Vec<ConversationItem>, known: &[Decision]) -> Vec<usize> {
    let mut placed = Vec::new();
    for decision in known {
        let held = items
            .iter()
            .any(|i| matches!(i, ConversationItem::Decision(d) if d.same_as(decision)));
        if held {
            continue;
        }
        let by_time = || {
            let when = at(decision.timestamp.as_ref())?;
            items
                .iter()
                .position(|i| time_of(i).is_some_and(|t| t > when))
                .filter(|ix| *ix > 0)
        };
        let spot = match decision.tool_use_id.as_deref() {
            Some(call) => items
                .iter()
                .position(|i| matches!(i, ConversationItem::ToolUse { id, .. } if id == call))
                .map(|ix| ix + 1)
                // A command of a Codex script has an id of its own while it
                // runs; the replayed history only has the script's.
                .or_else(|| call.starts_with("exec-").then(by_time).flatten()),
            None => by_time(),
        };
        if let Some(spot) = spot {
            items.insert(spot, ConversationItem::Decision(decision.clone()));
            placed.push(spot);
        }
    }
    placed
}

impl ConversationStore {
    /// The decisions recorded for `session_id`, for the logs replayed into it.
    /// Set before the driver starts, with its launch preambles.
    pub fn set_decisions(&self, session_id: &str, known: Vec<Decision>) {
        if known.is_empty() {
            self.decisions.remove(session_id);
        } else {
            self.decisions.insert(session_id.to_string(), known);
        }
    }

    /// The decisions set and made since.
    pub(super) fn known_decisions(&self, session_id: &str) -> Vec<Decision> {
        let known = self.decisions.get(session_id);
        known.map(|known| known.clone()).unwrap_or_default()
    }

    /// Record `decision` as it is made: an item of the live log. Returns it as
    /// recorded, for the store, or `None` when this card's was already kept.
    pub fn record_decision(&self, session_id: &str, mut decision: Decision) -> Option<Decision> {
        if decision.tool_use_id.is_none() {
            decision.tool_use_id = self.call_asking(session_id, &decision);
        }
        {
            let mut known = self.decisions.entry(session_id.to_string()).or_default();
            if known.iter().any(|d| d.same_as(&decision)) {
                return None;
            }
            known.push(decision.clone());
        }
        self.push(
            session_id,
            vec![ConversationItem::Decision(decision.clone())],
        );
        Some(decision)
    }

    /// Where [`Self::keep_decision`] stores what it records. Set once, before
    /// any session runs.
    pub fn set_decision_store(&self, keep: impl Fn(&str, &Decision) + Send + Sync + 'static) {
        let _ = self.decision_store.set(Box::new(keep));
    }

    /// [`Self::record_decision`], also kept for a later replay: for one that
    /// comes with the provider's stream, not through a card's route.
    pub(crate) fn keep_decision(&self, session_id: &str, decision: Decision) {
        if self.replays_what_is_saved(session_id) {
            return;
        }
        if let (Some(kept), Some(keep)) = (
            self.record_decision(session_id, decision),
            self.decision_store.get(),
        ) {
            keep(session_id, &kept);
        }
    }

    /// The newest unanswered tool call that raised `decision`'s card.
    fn call_asking(&self, session_id: &str, decision: &Decision) -> Option<String> {
        let log = self.logs.get(session_id)?;
        let mut done = std::collections::HashSet::new();
        for item in log.items.iter().rev().take(RECENT_SCAN) {
            match item {
                ConversationItem::ToolResult { tool_use_id, .. } => {
                    done.insert(tool_use_id.as_str());
                }
                ConversationItem::ToolUse { id, .. }
                    if !done.contains(id.as_str()) && decision.asked_by(item) =>
                {
                    return Some(id.clone());
                }
                _ => {}
            }
        }
        None
    }

    /// When the newest item that says so happened.
    pub fn last_time(&self, session_id: &str) -> Option<time::OffsetDateTime> {
        let log = self.logs.get(session_id)?;
        log.items.iter().rev().find_map(time_of)
    }

    /// Whether the message `item` came after everything the chat holds: it was
    /// lost with the engine that had just taken it.
    pub fn stops_before(&self, session_id: &str, item: &ConversationItem) -> bool {
        self.logs.get(session_id).is_some_and(|log| {
            let last = log.items.iter().rev().find_map(time_of);
            let held = |known: &ConversationItem| known.message_id() == item.message_id();
            time_of(item) >= last && time_of(item).is_some() && !log.items.iter().any(held)
        })
    }

    /// Add the decisions the saved chat just opened lacks: they are recorded at
    /// once, and the chat is written a moment later. What the engine that died
    /// between the two had shown last is at the chat's end, so they go there;
    /// one whose call the chat does not hold comes with it
    /// ([`Self::restore_decisions`]).
    pub(super) fn add_missing_decisions(&self, session_id: &str) {
        let Some(known) = self.decisions.get(session_id).map(|known| known.clone()) else {
            return;
        };
        let missing: Vec<ConversationItem> = {
            let Some(log) = self.logs.get(session_id) else {
                return;
            };
            let last = log.items.iter().rev().find_map(time_of);
            known
                .into_iter()
                .filter(|decision| match &decision.tool_use_id {
                    Some(call) => log.items.iter().any(
                        |item| matches!(item, ConversationItem::ToolUse { id, .. } if id == call),
                    ),
                    None => last.is_some() && decision.at() >= last,
                })
                .filter(|decision| {
                    !log.items.iter().any(
                        |item| matches!(item, ConversationItem::Decision(d) if d.same_as(decision)),
                    )
                })
                .map(ConversationItem::Decision)
                .collect()
        };
        self.push(session_id, missing);
    }

    /// Put recorded decisions back among items entering `session_id`'s log
    /// (`fresh`: the log starts over with them).
    pub(super) fn restore_decisions(
        &self,
        session_id: &str,
        items: &mut Vec<ConversationItem>,
        fresh: bool,
    ) {
        // A streamed chunk settles nothing: only a tool call, or a replay
        // arriving as one batch, can hold a decision's place.
        let calls = items
            .iter()
            .any(|i| matches!(i, ConversationItem::ToolUse { .. }));
        if !calls && (!fresh || items.len() < 2) {
            return;
        }
        let Some(known) = self.decisions.get(session_id).map(|known| known.clone()) else {
            return;
        };
        let held: Vec<Decision> = match self.logs.get(session_id) {
            Some(log) if !fresh => log
                .items
                .iter()
                .filter_map(|i| match i {
                    ConversationItem::Decision(d) => Some(d.clone()),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        let missing: Vec<Decision> = known
            .into_iter()
            .filter(|d| fresh || d.tool_use_id.is_some())
            .filter(|d| !held.iter().any(|h| h.same_as(d)))
            .collect();
        place(items, &missing);
    }
}
