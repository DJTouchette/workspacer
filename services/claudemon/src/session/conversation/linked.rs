//! What a chat holds beside what was said: links to things an agent made or
//! touched, and what is known of an error.
//!
//! `contracts/schemas/chat-item.schema.json` says what each kind is for, who
//! writes it and who reads it. An item says what happened then: what changes
//! later (whether a pull request is merged, whether a board is still there) is
//! asked when it is shown.

use serde::{Deserialize, Deserializer, Serialize};

use super::ConversationItem;

/// What opens a [`Link`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Opens {
    Url,
    /// A board, by its id: the address of one changes with the port.
    Board,
    /// A path on the session's computer.
    File,
    /// Another session, by its id.
    Session,
    /// A tool call of this chat, by its id. Only an error has one.
    Item,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub open: Opens,
    pub target: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Who {
    Agent,
    User,
    Workspacer,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct By {
    pub who: Who,
    /// The session of the agent, if it is another than this chat's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// The tool call it came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
}

/// How it is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Via {
    /// A tool call said so.
    Tool,
    /// The folder looked different after the turn.
    Folder,
    /// It was in a message.
    Text,
    /// The Hub did it, or was asked to.
    Hub,
}

/// What all the linked kinds have.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Linked {
    /// Of the thing, not of the item. Always a string: apps read every item's
    /// `id` as one.
    pub id: String,
    pub link: Link,
    pub by: By,
    pub via: Via,
    /// RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
}

/// From the weakest to the strongest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullRequestAction {
    Mentioned,
    Attached,
    Created,
}

/// From the weakest to the strongest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketAction {
    Mentioned,
    Attached,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileChange {
    Added,
    Modified,
    Deleted,
    Renamed,
    /// It changed, and nobody said how.
    Unknown,
}

/// What an error is about. Only [`Self::Turn`] may mean that
/// the agent did not do its work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorScope {
    /// The turn failed.
    Turn,
    /// Something beside the turn did.
    Session,
}

/// What is known of the error that an `assistant_text` tells of. Its text says
/// the same for apps that do not know this.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatError {
    pub id: String,
    pub scope: ErrorScope,
    pub message: String,
    pub by: By,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<Link>,
}

/// One that a later version wrote in words this one does not know is left out:
/// the text it is on still tells of it.
pub(super) fn known_error<'de, D: Deserializer<'de>>(
    from: D,
) -> Result<Option<Box<ChatError>>, D::Error> {
    let error = serde_json::Value::deserialize(from)?;
    Ok(serde_json::from_value(error).ok())
}

impl ConversationItem {
    /// An error of this chat's agent, whoever words it: as text for what knows
    /// no other form (`contracts/agent-error-marker-cases.json`), and as data.
    /// `id` is of this one alone. Read from a transcript, it is made from the row,
    /// so that it is the same each time.
    pub(crate) fn agent_error(
        id: String,
        scope: ErrorScope,
        message: &str,
        timestamp: Option<String>,
    ) -> Self {
        Self::AssistantText {
            // Apps from before `error` put the next text behind this one:
            // without the line's end it runs into what this says.
            text: format!("{}: {message}\n", super::reactions::ERROR),
            message_id: None,
            timestamp,
            error: Some(Box::new(ChatError {
                id,
                scope,
                message: message.to_owned(),
                by: By {
                    who: Who::Agent,
                    session: None,
                    tool_use_id: None,
                },
                link: None,
            })),
        }
    }

    /// What a linked item links to; `None` for what was said or done.
    pub fn linked(&self) -> Option<&Linked> {
        match self {
            Self::Board { linked, .. }
            | Self::PullRequest { linked, .. }
            | Self::Ticket { linked, .. }
            | Self::File { linked, .. }
            | Self::Agent { linked, .. } => Some(linked),
            _ => None,
        }
    }

    pub(super) fn linked_mut(&mut self) -> Option<&mut Linked> {
        match self {
            Self::Board { linked, .. }
            | Self::PullRequest { linked, .. }
            | Self::Ticket { linked, .. }
            | Self::File { linked, .. }
            | Self::Agent { linked, .. } => Some(linked),
            _ => None,
        }
    }
}
