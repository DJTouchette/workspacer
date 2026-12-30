//! The provider-neutral shape of a ticket, as the bus returns it. Each
//! tracker maps onto these.
use serde::{Deserialize, Serialize};

/// Where a ticket's status sits, whatever the tracker calls it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum StatusCategory {
    #[default]
    Todo,
    InProgress,
    Done,
}

/// One row of a list: enough to pick a ticket or show it in a menu.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Summary {
    /// The tracker's id: `jira`, `gitlab`, `gitea` or `github`.
    pub provider: String,
    /// `PROJ-123`, or `owner/repo#123` where tickets are a repository's
    /// issues.
    pub key: String,
    /// The ticket's page on the tracker's site.
    pub url: String,
    pub title: String,
    pub status: String,
    pub status_category: StatusCategory,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub issue_type: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub priority: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub assignee: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub updated: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Comment {
    pub id: String,
    pub author: String,
    /// Markdown.
    pub body: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub created: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Attachment {
    /// The tracker's id: what `tickets.attachment` takes.
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mime_type: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub author: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub created: String,
    /// Opens the file in a browser signed in to the tracker.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// The hub can fetch the bytes (`tickets.attachment`): false when it
    /// reaches the tracker through a CLI that only lists attachments.
    pub downloadable: bool,
}

/// A ticket with everything the details page shows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Ticket {
    #[serde(flatten)]
    pub summary: Summary,
    /// Markdown (converted from Jira's document format, or the raw wiki
    /// text a Jira Server sends).
    pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reporter: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub created: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<Summary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subtasks: Vec<Summary>,
    pub comments: Vec<Comment>,
    /// The tracker had more comments than it sent.
    pub comments_truncated: bool,
    /// The comments could not be read, which is not the same as none.
    #[serde(skip)]
    pub comments_unread: bool,
    pub attachments: Vec<Attachment>,
}

/// A list of tickets, as `tickets.mine` and `tickets.search` answer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct List {
    pub tickets: Vec<Summary>,
    /// The tracker had more matches than were asked for.
    pub truncated: bool,
    /// Which trackers or repositories could not be asked, and why. The
    /// tickets are the others'.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}
