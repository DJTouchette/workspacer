//! Changing tickets: what the tracker offers (`tickets.transitions`,
//! `tickets.projects`, `tickets.issueTypes`, `tickets.createFields`), the
//! three changes the user can make (`tickets.comment`, `tickets.transition`,
//! `tickets.create`) and what came of one. The hub sends a change once and
//! takes them from the server's owner only.
use super::tickets::Category;
use crate::conversation::presentation::head;
use crate::kernel::methods;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

fn text(value: &Value, key: &str, limit: usize) -> String {
    head(value[key].as_str().unwrap_or("").trim(), limit)
}

fn rows<'a>(value: &'a Value, key: &str, limit: usize) -> impl Iterator<Item = &'a Value> {
    value[key].as_array().into_iter().flatten().take(limit)
}

/// How a field is answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldKind {
    /// One line.
    Text,
    /// Markdown.
    LongText,
    /// One of the field's options.
    Select,
    /// `me` or `unassigned`.
    User,
    /// A list of words.
    Labels,
    /// There is no control for it here; the tracker's own form has one.
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub id: String,
    pub name: String,
    pub kind: FieldKind,
    /// The tracker refuses the change without it.
    pub required: bool,
    pub options: Vec<Choice>,
}

fn choices(value: &Value, key: &str) -> Vec<Choice> {
    rows(value, key, 500)
        .map(|option| Choice {
            id: text(option, "id", 100),
            name: text(option, "name", 200),
        })
        .filter(|option| !option.id.is_empty())
        .collect()
}

fn fields(value: &Value) -> Vec<Field> {
    rows(value, "fields", 500)
        .map(|field| Field {
            id: text(field, "id", 100),
            name: text(field, "name", 200),
            kind: match field["kind"].as_str() {
                Some("text") => FieldKind::Text,
                Some("longText") => FieldKind::LongText,
                Some("select") => FieldKind::Select,
                Some("user") => FieldKind::User,
                Some("labels") => FieldKind::Labels,
                _ => FieldKind::Unsupported,
            },
            required: field["required"] == true,
            options: choices(field, "options"),
        })
        .collect()
}

/// The names of the required fields that have no control here.
pub fn unsupported(fields: &[Field]) -> Vec<String> {
    fields
        .iter()
        .filter(|f| f.required && f.kind == FieldKind::Unsupported)
        .map(|f| f.name.clone())
        .collect()
}

/// One move the ticket's workflow offers now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Move {
    pub id: String,
    /// The transition's name ("Start progress").
    pub name: String,
    /// The status it leads to.
    pub status: String,
    pub category: Category,
    pub fields: Vec<Field>,
}

impl Move {
    /// The move needs answers before it can be made.
    pub fn asks(&self) -> bool {
        self.fields.iter().any(|f| f.required)
    }
}

/// `tickets.transitions`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Moves(pub Vec<Move>);

impl Moves {
    pub fn parse(value: &Value) -> Option<Self> {
        value["transitions"].as_array()?;
        Some(Self(
            rows(value, "transitions", 100)
                .map(|m| Move {
                    id: text(m, "id", 100),
                    name: text(m, "name", 200),
                    status: text(m, "status", 200),
                    category: Category::parse(&m["statusCategory"]),
                    fields: fields(m),
                })
                .filter(|m| !m.id.is_empty())
                .collect(),
        ))
    }

    /// The move that starts work: into an in-progress status, asking for
    /// nothing. "In Progress" itself wins over others ("In Review").
    pub fn starts_work(&self) -> Option<&Move> {
        let starts = || {
            self.0
                .iter()
                .filter(|m| m.category == Category::InProgress && !m.asks())
        };
        starts()
            .find(|m| m.status.eq_ignore_ascii_case("in progress"))
            .or_else(|| starts().next())
    }

    /// The move that finishes it. "Done" itself wins over others
    /// ("Won't do"), and one that asks for nothing over one that does.
    pub fn finishes(&self) -> Option<&Move> {
        let ends = || self.0.iter().filter(|m| m.category == Category::Done);
        ends()
            .find(|m| m.status.eq_ignore_ascii_case("done"))
            .or_else(|| ends().find(|m| !m.asks()))
            .or_else(|| ends().next())
    }
}

/// `tickets.projects`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Projects {
    /// Ids are the projects' keys.
    pub projects: Vec<Choice>,
    /// The tracker has more; a search finds them.
    pub truncated: bool,
}

impl Projects {
    pub fn parse(value: &Value) -> Option<Self> {
        value["projects"].as_array()?;
        Some(Self {
            projects: rows(value, "projects", 500)
                .map(|p| Choice {
                    id: text(p, "key", 100),
                    name: text(p, "name", 200),
                })
                .filter(|p| !p.id.is_empty())
                .collect(),
            truncated: value["truncated"] == true,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueType {
    pub id: String,
    pub name: String,
    pub subtask: bool,
}

/// `tickets.issueTypes`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IssueTypes(pub Vec<IssueType>);

impl IssueTypes {
    pub fn parse(value: &Value) -> Option<Self> {
        value["issueTypes"].as_array()?;
        Some(Self(
            rows(value, "issueTypes", 200)
                .map(|t| IssueType {
                    id: text(t, "id", 100),
                    name: text(t, "name", 200),
                    subtask: t["subtask"] == true,
                })
                .filter(|t| !t.id.is_empty())
                .collect(),
        ))
    }
}

/// Whether the create form has a field.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Presence {
    #[default]
    Absent,
    Optional,
    Required,
}

/// `tickets.createFields`: what one type of ticket in one project takes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CreateForm {
    pub description: Presence,
    pub parent: Presence,
    pub fields: Vec<Field>,
    /// The project on the tracker, for what this form cannot fill in.
    pub url: String,
}

impl CreateForm {
    pub fn parse(value: &Value) -> Option<Self> {
        value["fields"].as_array()?;
        let presence = |key: &str| match value[key].as_str() {
            Some("required") => Presence::Required,
            Some("optional") => Presence::Optional,
            _ => Presence::Absent,
        };
        Some(Self {
            description: presence("description"),
            parent: presence("parent"),
            fields: fields(value),
            url: text(value, "url", 2048),
        })
    }
}

/// A field's answer: text (an option's id, `me` for a user) or words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Text(String),
    List(Vec<String>),
}

pub type Answers = BTreeMap<String, Answer>;

/// The answers as the hub takes them.
pub fn answers_json(fields: &Answers) -> Value {
    fields
        .iter()
        .map(|(id, answer)| {
            let answer = match answer {
                Answer::Text(text) => json!(text),
                Answer::List(list) => json!(list),
            };
            (id.clone(), answer)
        })
        .collect::<Map<_, _>>()
        .into()
}

/// Answers as the hub gives them; `None` for one that is neither text nor a
/// list of words.
pub fn answers_parse(value: &Value) -> Option<Answers> {
    let Some(rows) = value.as_object() else {
        return value.is_null().then(Answers::new);
    };
    rows.iter()
        .map(|(id, answer)| {
            let answer = match answer {
                Value::String(text) => Answer::Text(text.clone()),
                Value::Array(list) => Answer::List(
                    list.iter()
                        .map(|w| w.as_str().map(str::to_owned))
                        .collect::<Option<_>>()?,
                ),
                _ => return None,
            };
            Some((id.clone(), answer))
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Comment {
        key: String,
        body: String,
    },
    Move {
        key: String,
        /// The [`Move`]'s id.
        id: String,
        /// The status it leads to, for what is said about it.
        status: String,
        fields: Answers,
    },
    Create {
        project: String,
        issue_type: String,
        title: String,
        description: String,
        parent: Option<String>,
        fields: Answers,
    },
}

/// One change the user asked for. The hub sends a request id once: asked
/// again, it answers with what came of the first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Write {
    pub request_id: String,
    pub change: Change,
    /// Made by a session's launch, not from the Tickets page.
    pub launch: bool,
}

impl Write {
    pub fn method(&self) -> &'static str {
        match self.change {
            Change::Comment { .. } => methods::TICKETS_COMMENT,
            Change::Move { .. } => methods::TICKETS_TRANSITION,
            Change::Create { .. } => methods::TICKETS_CREATE,
        }
    }

    pub fn params(&self) -> Value {
        let mut params = match &self.change {
            Change::Comment { key, body } => json!({"key": key, "body": body}),
            Change::Move {
                key, id, fields, ..
            } => json!({"key": key, "transitionId": id, "fields": answers_json(fields)}),
            Change::Create {
                project,
                issue_type,
                title,
                description,
                parent,
                fields,
            } => {
                let mut params = json!({"project": project, "issueType": issue_type,
                    "title": title, "description": description, "fields": answers_json(fields)});
                if let Some(parent) = parent {
                    params["parent"] = json!(parent);
                }
                params
            }
        };
        params["requestId"] = json!(self.request_id);
        params
    }
}

/// What came of a [`Write`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done {
        key: String,
    },
    /// Nothing changed, and why.
    Refused(String),
    /// Only the tracker's own form can do it.
    NeedsTracker {
        message: String,
        url: String,
    },
    /// The change may have been made.
    Uncertain {
        message: String,
        url: String,
    },
}

impl Outcome {
    pub fn parse(value: &Value) -> Option<Self> {
        let (message, url) = (text(value, "message", 2000), text(value, "url", 2048));
        Some(match value["outcome"].as_str()? {
            "done" => Self::Done {
                key: text(value, "key", 100),
            },
            "rejected" | "rateLimited" => Self::Refused(message),
            "needsJira" => Self::NeedsTracker { message, url },
            // Anything else may have changed something.
            _ => Self::Uncertain { message, url },
        })
    }

    /// The call itself failed. `true`: the hub may still have taken the
    /// change, and the same request id asks what came of it.
    pub fn failed(error: &str) -> (Self, bool) {
        let lost = error.contains("outcome unknown")
            || error.contains("outcome is unknown")
            || error.contains("timed out")
            || error.contains("connection lost");
        if lost {
            let message = "The hub's answer was lost, so the change may have been made. Trying again without editing it is safe: the hub does not send it twice.";
            let message = message.to_owned();
            (
                Self::Uncertain {
                    message,
                    url: String::new(),
                },
                true,
            )
        } else {
            (Self::Refused(error.to_owned()), false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mv(id: &str, status: &str, category: &str, fields: Value) -> Value {
        json!({"id": id, "name": "Go", "status": status, "statusCategory": category, "fields": fields})
    }

    #[test]
    fn the_move_that_starts_work_asks_for_nothing() {
        let need = json!([{"id": "x", "name": "X", "kind": "text", "required": true}]);
        let parse = |rows: Value| Moves::parse(&json!({"transitions": rows})).unwrap();
        let moves = parse(json!([
            mv("1", "In Review", "inProgress", json!([])),
            mv("2", "In progress", "inProgress", json!([])),
            mv("3", "Done", "done", json!([]))
        ]));
        assert_eq!(moves.starts_work().unwrap().id, "2");
        let moves = parse(json!([
            mv("2", "In Progress", "inProgress", need),
            mv("3", "Done", "done", json!([]))
        ]));
        assert_eq!(moves.starts_work(), None);
        assert!(moves.0[0].asks());
        assert_eq!(Moves::parse(&json!({"ok": true})), None);
    }

    #[test]
    fn a_write_names_its_method_and_what_the_hub_reads() {
        let write = |change| Write {
            request_id: "id".into(),
            change,
            launch: false,
        };
        let create = write(Change::Create {
            project: "PROJ".into(),
            issue_type: "1".into(),
            title: "T".into(),
            description: "D".into(),
            parent: None,
            fields: [
                ("labels".to_owned(), Answer::List(vec!["a".into()])),
                ("x".to_owned(), Answer::Text("1".into())),
            ]
            .into(),
        });
        assert_eq!(create.method(), methods::TICKETS_CREATE);
        assert_eq!(
            create.params(),
            json!({"project": "PROJ", "issueType": "1", "title": "T", "description": "D",
                "fields": {"labels": ["a"], "x": "1"}, "requestId": "id"})
        );
        let go = write(Change::Move {
            key: "PROJ-7".into(),
            id: "21".into(),
            status: "Done".into(),
            fields: Default::default(),
        });
        assert_eq!(go.method(), methods::TICKETS_TRANSITION);
        assert_eq!(
            go.params(),
            json!({"key": "PROJ-7", "transitionId": "21", "fields": {}, "requestId": "id"})
        );
    }

    #[test]
    fn only_a_clear_answer_counts_as_nothing_changed() {
        let parse = |value: Value| Outcome::parse(&value);
        assert_eq!(
            parse(json!({"outcome": "rateLimited", "message": "wait"})),
            Some(Outcome::Refused("wait".into()))
        );
        assert!(matches!(
            parse(json!({"outcome": "someday", "message": "?"})),
            Some(Outcome::Uncertain { .. })
        ));
        assert_eq!(parse(json!({})), None);
        for (error, lost) in [
            ("Hub disconnected; request was not sent", false),
            ("Hub disconnected; request outcome unknown", true),
            (
                "call timed out; outcome is unknown, do not automatically retry",
                true,
            ),
            ("write a comment first", false),
        ] {
            assert_eq!(Outcome::failed(error).1, lost, "{error}");
        }
    }
}
