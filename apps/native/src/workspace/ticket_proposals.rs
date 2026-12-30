//! Ticket changes agents ask for (`tickets.proposals`) and what the user
//! decides. Nothing is sent to the tracker until the user approves the
//! exact revision shown; the hub takes a decision from the server's owner
//! only, and refuses one about a revision that has changed since.
use super::ticket_writes::{Answers, Outcome, answers_json, answers_parse};
use crate::kernel::methods;
use serde_json::{Value, json};

/// Characters that change how text looks without being seen: a proposal
/// could read as one thing and say another.
fn unseen(c: char) -> bool {
    matches!(c,
        '\u{00}'..='\u{08}' | '\u{0b}'..='\u{1f}' | '\u{7f}'..='\u{9f}' | '\u{ad}'
        | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}')
}

/// Agent text as data: what would not be seen is spelled out.
pub fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.replace("\r\n", "\n").chars() {
        if unseen(c) {
            out.push_str(&format!("[U+{:04X}]", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Pending,
    /// Approved; the tracker has not answered yet.
    Applying,
    Applied,
    /// Approved, and the tracker refused it: nothing changed.
    Failed,
    Rejected,
    /// Approved, and nobody knows whether it was made.
    Uncertain,
    /// An uncertain one the user put away.
    Dismissed,
    /// Taken back by the agent.
    Withdrawn,
}

impl State {
    fn parse(value: &Value) -> Option<Self> {
        Some(match value.as_str()? {
            "pending" => Self::Pending,
            "applying" => Self::Applying,
            "applied" => Self::Applied,
            "failed" => Self::Failed,
            "rejected" => Self::Rejected,
            "uncertain" => Self::Uncertain,
            "dismissed" => Self::Dismissed,
            "withdrawn" => Self::Withdrawn,
            _ => return None,
        })
    }

    /// The user has something to do about it.
    pub fn waits(self) -> bool {
        matches!(self, Self::Pending | Self::Failed | Self::Uncertain)
    }

    /// Waiting, or being sent.
    pub fn open(self) -> bool {
        self.waits() || self == Self::Applying
    }
}

/// The proposed change, as the hub will send it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Comment {
        key: String,
        body: String,
    },
    Move {
        key: String,
        /// The transition's id.
        id: String,
        fields: Answers,
    },
    Create {
        project: String,
        /// The type's id.
        issue_type: String,
        title: String,
        description: String,
        parent: Option<String>,
        fields: Answers,
    },
}

impl Change {
    /// The hub's `Write`.
    fn parse(value: &Value) -> Option<Self> {
        // Never cut: what is shown is what is sent.
        let text = |key: &str| value[key].as_str().map(str::to_owned);
        let fields = || answers_parse(&value["fields"]);
        Some(match value["op"].as_str()? {
            "comment" => Self::Comment {
                key: text("key")?,
                body: text("body")?,
            },
            "transition" => Self::Move {
                key: text("key")?,
                id: text("transitionId")?,
                fields: fields()?,
            },
            "create" => Self::Create {
                project: text("project")?,
                issue_type: text("issueType")?,
                title: text("title")?,
                description: text("description").unwrap_or_default(),
                parent: text("parent"),
                fields: fields()?,
            },
            _ => return None,
        })
    }

    fn value(&self) -> Value {
        match self {
            Self::Comment { key, body } => json!({"op": "comment", "key": key, "body": body}),
            Self::Move { key, id, fields } => {
                json!({"op": "transition", "key": key, "transitionId": id,
                    "fields": answers_json(fields)})
            }
            Self::Create {
                project,
                issue_type,
                title,
                description,
                parent,
                fields,
            } => {
                let mut value = json!({"op": "create", "project": project, "issueType": issue_type,
                    "title": title, "description": description, "fields": answers_json(fields)});
                if let Some(parent) = parent {
                    value["parent"] = json!(parent);
                }
                value
            }
        }
    }

    pub fn fields(&self) -> Option<&Answers> {
        match self {
            Self::Comment { .. } => None,
            Self::Move { fields, .. } | Self::Create { fields, .. } => Some(fields),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proposal {
    pub id: String,
    /// Names exactly this change; a decision carries it.
    pub revision: String,
    pub session: String,
    /// The session's name and folder when it asked; either may be empty.
    pub session_name: String,
    pub project: String,
    pub reason: String,
    pub change: Change,
    /// What the tracker it would change is called.
    pub tracker: &'static str,
    /// The ticket's title; empty for a new ticket.
    pub title: String,
    pub url: String,
    /// The status a move starts from and leads to.
    pub from: String,
    pub to: String,
    /// A new ticket's type.
    pub issue_type: String,
    /// The other fields, in words.
    pub fields: Vec<(String, String)>,
    pub state: State,
    /// Epoch ms.
    pub updated: i64,
    pub edited: bool,
    pub outcome: Option<Outcome>,
    /// The page of the ticket that was changed or made.
    pub done_url: String,
    pub rejection: String,
    /// Who approved, rejected or settled it; `None` before that, and for one
    /// decided before this was kept.
    pub decided_by: Option<DecidedBy>,
}

/// Where a decision was made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecidedBy {
    /// The owner, at the computer.
    Computer,
    /// A paired device, by name.
    Device(String),
}

impl DecidedBy {
    fn parse(value: &Value) -> Option<Self> {
        match value["by"].as_str()? {
            "computer" => Some(Self::Computer),
            "device" => Some(Self::Device(
                value["name"].as_str().unwrap_or_default().to_owned(),
            )),
            _ => None,
        }
    }
    pub fn words(&self) -> String {
        match self {
            Self::Computer => "Decided on this computer".into(),
            Self::Device(name) if name.is_empty() => "Decided from a paired device".into(),
            Self::Device(name) => format!("Decided from {}", plain(name)),
        }
    }
}

impl Proposal {
    pub fn parse(row: &Value) -> Option<Self> {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let shown = &row["shown"];
        Some(Self {
            id: row["id"].as_str()?.to_owned(),
            revision: row["revision"].as_str()?.to_owned(),
            session: text(&row["session"]["id"]),
            session_name: text(&row["session"]["name"]),
            project: text(&row["session"]["project"]),
            reason: text(&row["reason"]),
            change: Change::parse(&row["write"])?,
            tracker: match shown["tracker"].as_str() {
                Some("GitLab") => "GitLab",
                Some("Gitea") => "Gitea",
                Some("GitHub") => "GitHub",
                // A hub that knows no other does not say.
                _ => "Jira",
            },
            title: text(&shown["title"]),
            url: text(&shown["url"]),
            from: text(&shown["from"]),
            to: text(&shown["to"]),
            issue_type: text(&shown["issueType"]),
            fields: shown["fields"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|f| (text(&f["name"]), text(&f["value"])))
                .collect(),
            state: State::parse(&row["state"])?,
            updated: row["updated"].as_i64().unwrap_or_default(),
            edited: row["edited"] == true,
            outcome: Outcome::parse(&row["outcome"]),
            done_url: text(&row["outcome"]["url"]),
            rejection: text(&row["rejection"]),
            decided_by: DecidedBy::parse(&row["decidedBy"]),
        })
    }

    /// What it would do, on one line: "Comment on PROJ-7".
    pub fn headline(&self) -> String {
        match &self.change {
            Change::Comment { key, .. } => format!("Comment on {key}"),
            Change::Move { key, .. } => format!("Move {key} to {}", plain(&self.to)),
            Change::Create { project, .. } if self.issue_type.is_empty() => {
                format!("Create a ticket in {project}")
            }
            Change::Create { project, .. } => {
                let a = match self.issue_type.chars().next() {
                    Some('A' | 'E' | 'I' | 'O' | 'a' | 'e' | 'i' | 'o') => "an",
                    _ => "a",
                };
                format!("Create {a} {} in {project}", plain(&self.issue_type))
            }
        }
    }

    /// Who asks: the session's name, else its folder.
    pub fn asker(&self) -> String {
        let named = [&self.session_name, &self.project]
            .into_iter()
            .find(|name| !name.is_empty());
        plain(named.map_or("An agent", String::as_str))
    }

    /// The ticket's page now: the new one's, once there is one.
    pub fn page(&self) -> &str {
        match self.outcome {
            Some(Outcome::Done { .. }) if !self.done_url.is_empty() => &self.done_url,
            _ => &self.url,
        }
    }
}

/// `tickets.proposals`, newest first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Proposals(pub Vec<Proposal>);

impl Proposals {
    pub fn parse(value: &Value) -> Option<Self> {
        let rows = value["proposals"].as_array()?;
        // One a newer hub made in a way this client cannot show is left out:
        // it could not be approved from here for what it is.
        Some(Self(rows.iter().filter_map(Proposal::parse).collect()))
    }

    /// Those the user has something to do about.
    pub fn waiting(&self) -> usize {
        self.0.iter().filter(|p| p.state.waits()).count()
    }
}

/// What the user decided about one proposal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Change it; it still needs approving.
    Edit {
        revision: String,
        change: Change,
    },
    /// Send exactly this revision.
    Approve {
        revision: String,
    },
    Reject {
        reason: String,
    },
    /// The user looked in the tracker after no answer came.
    Resolve {
        done: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decide {
    pub id: String,
    pub decision: Decision,
}

impl Decide {
    pub fn method(&self) -> &'static str {
        match self.decision {
            Decision::Edit { .. } => methods::TICKETS_EDIT_PROPOSAL,
            Decision::Approve { .. } => methods::TICKETS_APPROVE_PROPOSAL,
            Decision::Reject { .. } => methods::TICKETS_REJECT_PROPOSAL,
            Decision::Resolve { .. } => methods::TICKETS_RESOLVE_PROPOSAL,
        }
    }

    pub fn params(&self) -> Value {
        let id = &self.id;
        match &self.decision {
            Decision::Edit { revision, change } => {
                json!({"id": id, "revision": revision, "write": change.value()})
            }
            Decision::Approve { revision } => json!({"id": id, "revision": revision}),
            Decision::Reject { reason } => json!({"id": id, "reason": reason}),
            Decision::Resolve { done } => json!({"id": id, "done": done}),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(write: Value) -> Value {
        json!({"id": "p1", "revision": "r1", "session": {"id": "s", "name": "Fix", "project": "shop"},
            "reason": "why", "write": write, "shown": {"title": "Login", "url": "https://j.test/browse/PROJ-7",
            "from": "To Do", "to": "Done", "fields": [{"name": "Resolution", "value": "Fixed"}]},
            "state": "pending", "created": 1, "updated": 2})
    }

    #[test]
    fn an_edit_goes_back_as_the_change_came() {
        for write in [
            json!({"op": "comment", "key": "PROJ-7", "body": "  x\n"}),
            json!({"op": "transition", "key": "PROJ-7", "transitionId": "31", "fields": {"resolution": "1"}}),
            json!({"op": "create", "project": "PROJ", "issueType": "1", "title": "T", "description": "D",
                "parent": "PROJ-1", "fields": {"labels": ["a", "b"]}}),
        ] {
            let proposal = Proposal::parse(&row(write.clone())).unwrap();
            let decide = Decide {
                id: proposal.id.clone(),
                decision: Decision::Edit {
                    revision: proposal.revision.clone(),
                    change: proposal.change.clone(),
                },
            };
            assert_eq!(decide.method(), "tickets.editProposal");
            assert_eq!(
                decide.params(),
                json!({"id": "p1", "revision": "r1", "write": write})
            );
        }
        let approve = Decide {
            id: "p1".into(),
            decision: Decision::Approve {
                revision: "r1".into(),
            },
        };
        assert_eq!(approve.method(), "tickets.approveProposal");
        assert_eq!(approve.params(), json!({"id": "p1", "revision": "r1"}));
    }

    #[test]
    fn only_what_this_client_can_show_is_listed() {
        let mut unknown = row(json!({"op": "delete", "key": "PROJ-7"}));
        unknown["id"] = json!("p2");
        let mut odd = row(json!({"op": "comment", "key": "PROJ-7", "body": "x"}));
        odd["state"] = json!("escalated");
        let mut sent = row(json!({"op": "comment", "key": "PROJ-7", "body": "x"}));
        sent["state"] = json!("applying");
        let fine = row(json!({"op": "comment", "key": "PROJ-7", "body": "x"}));
        let list = Proposals::parse(&json!({"proposals": [unknown, odd, sent, fine]})).unwrap();
        assert_eq!(list.0.len(), 2);
        assert_eq!(list.waiting(), 1);
        assert_eq!(list.0[1].headline(), "Comment on PROJ-7");
        assert!(Proposals::parse(&json!({"ok": true})).is_none());
    }

    #[test]
    fn a_new_issue_names_its_tracker_and_repository() {
        let mut asked = row(
            json!({"op": "create", "project": "acme/web", "issueType": "1",
            "title": "T", "description": "D", "fields": {}}),
        );
        asked["shown"] = json!({"tracker": "GitHub", "issueType": "Issue"});
        let proposal = Proposal::parse(&asked).unwrap();
        assert_eq!(proposal.tracker, "GitHub");
        assert_eq!(proposal.headline(), "Create an Issue in acme/web");
    }

    #[test]
    fn text_that_would_not_be_seen_is_spelled_out() {
        assert_eq!(
            plain("a\u{202e}b\u{200b}\tc\r\nd"),
            "a[U+202E]b[U+200B]\tc\nd"
        );
        assert_eq!(plain("Zażółć 👩‍💻"), "Zażółć 👩‍💻");
    }
}
