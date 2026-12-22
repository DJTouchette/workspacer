//! What Jira asks for when a ticket is moved or created: the reads behind
//! the forms, and the rules by which a field's answer becomes Jira's JSON.
//! A field this cannot represent is named, never guessed at.
use super::{
    jira::{self, Api, Jira, Transport, category, named, text},
    markdown,
    model::StatusCategory,
};
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Projects read before a search is needed.
const MAX_PROJECTS: usize = 200;
/// Pages of one list read (issue types, a type's fields).
const MAX_PAGES: usize = 10;
/// Choices of a select a form can show.
const MAX_OPTIONS: usize = 500;

/// How a field is answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum FieldKind {
    /// One line of text.
    Text,
    /// Markdown.
    LongText,
    /// The id of one of `options`.
    Select,
    /// `me` or `unassigned`.
    User,
    /// A list of words.
    Labels,
    /// Workspacer has no control for it; Jira's own form does.
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Choice {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Field {
    pub id: String,
    pub name: String,
    pub kind: FieldKind,
    /// Jira refuses the change without it (and has no default for it).
    pub required: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<Choice>,
}

/// One move the ticket's workflow offers the user now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Move {
    pub id: String,
    /// The transition's name ("Start progress").
    pub name: String,
    /// The status it leads to.
    pub status: String,
    pub status_category: StatusCategory,
    /// Everything its screen asks for; the form shows the required ones.
    pub fields: Vec<Field>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Project {
    pub key: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct IssueType {
    pub id: String,
    pub name: String,
    /// A sub-task needs a parent.
    pub subtask: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Presence {
    /// Not on this type's create screen: Jira refuses a value for it.
    Absent,
    Optional,
    Required,
}

/// What creating one type of ticket in one project takes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CreateForm {
    pub project: String,
    pub issue_type: IssueType,
    pub description: Presence,
    pub parent: Presence,
    /// The other fields of the create screen.
    pub fields: Vec<Field>,
    /// The project in Jira, for what this form cannot fill in.
    pub url: String,
}

/// A field's answer: text (a select's option id, `me` for a user) or labels.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum FieldAnswer {
    Text(String),
    List(Vec<String>),
}

pub(crate) type Answers = BTreeMap<String, FieldAnswer>;

fn id_text(value: &Value) -> String {
    match value {
        Value::Number(n) => n.to_string(),
        other => other.as_str().unwrap_or_default().to_owned(),
    }
}

/// A field as `createmeta` and a transition's `fields` describe it.
fn field(id: &str, value: &Value) -> Field {
    let schema = &value["schema"];
    let kind = schema["type"].as_str().unwrap_or_default();
    let system = schema["system"].as_str().unwrap_or_default();
    let custom = schema["custom"].as_str().unwrap_or_default();
    let options: Vec<Choice> = value["allowedValues"]
        .as_array()
        .into_iter()
        .flatten()
        .take(MAX_OPTIONS)
        .map(|option| Choice {
            id: id_text(&option["id"]),
            name: [text(option, "name"), text(option, "value")]
                .into_iter()
                .find(|n| !n.is_empty())
                .unwrap_or_default(),
        })
        .filter(|option| !option.id.is_empty() && !option.name.is_empty())
        .collect();
    let kind = match kind {
        "string" if custom.ends_with(":textarea") || system == "environment" => FieldKind::LongText,
        "string" => FieldKind::Text,
        "option" | "priority" | "resolution" if !options.is_empty() => FieldKind::Select,
        "user" => FieldKind::User,
        "array" if system == "labels" || custom.ends_with(":labels") => FieldKind::Labels,
        _ => FieldKind::Unsupported,
    };
    Field {
        id: id.to_owned(),
        name: match text(value, "name") {
            name if name.is_empty() => id.to_owned(),
            name => name,
        },
        kind,
        required: value["required"] == true && value["hasDefaultValue"] != true,
        options: if kind == FieldKind::Select {
            options
        } else {
            Vec::new()
        },
    }
}

/// Who `me` is, as a user field names people.
pub(crate) fn me(api: Api, myself: &Value) -> Option<Value> {
    let name = match api {
        Api::Cloud => ("id", text(myself, "accountId")),
        Api::Server => ("name", text(myself, "name")),
    };
    (!name.1.is_empty()).then(|| json!({name.0: name.1}))
}

/// Long text as this Jira stores it.
pub(crate) fn document(api: Api, markdown: &str) -> Value {
    let adf = markdown::to_adf(markdown);
    match api {
        Api::Cloud => adf,
        Api::Server => json!(markdown::to_wiki(&adf)),
    }
}

/// Some fields are required and have no control here.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Unfilled {
    /// Jira's own form is needed for these.
    Unsupported(Vec<String>),
    /// An answer is missing or not one Jira offers.
    Invalid(String),
}

/// `answers` as Jira's `fields`, checked against what the screen takes.
/// `me` is read only when an answer names it.
pub(crate) fn fill(
    api: Api,
    fields: &[Field],
    answers: &Answers,
    me: Option<&Value>,
) -> Result<serde_json::Map<String, Value>, Unfilled> {
    let unsupported: Vec<String> = fields
        .iter()
        .filter(|f| f.required && f.kind == FieldKind::Unsupported)
        .map(|f| f.name.clone())
        .collect();
    if !unsupported.is_empty() {
        return Err(Unfilled::Unsupported(unsupported));
    }
    if let Some(unknown) = answers
        .keys()
        .find(|id| !fields.iter().any(|f| f.id == **id))
    {
        return Err(Unfilled::Invalid(format!(
            "Jira does not take the field {unknown} here"
        )));
    }
    let mut filled = serde_json::Map::new();
    for field in fields {
        let invalid = |why: &str| Err(Unfilled::Invalid(format!("{}: {why}", field.name)));
        let answer = answers.get(&field.id);
        let words = match answer {
            Some(FieldAnswer::Text(text)) => text.trim(),
            _ => "",
        };
        let blank = match answer {
            None => true,
            Some(FieldAnswer::Text(_)) => words.is_empty(),
            Some(FieldAnswer::List(list)) => list.iter().all(|l| l.trim().is_empty()),
        };
        if blank {
            if field.required {
                return invalid("Jira needs a value");
            }
            continue;
        }
        let value = match (field.kind, answer) {
            (FieldKind::Text, Some(FieldAnswer::Text(_))) => {
                if words.contains(['\n', '\r']) {
                    return invalid("one line only");
                }
                json!(words)
            }
            (FieldKind::LongText, Some(FieldAnswer::Text(_))) => document(api, words),
            (FieldKind::Select, Some(FieldAnswer::Text(_))) => {
                if !field.options.iter().any(|o| o.id == words) {
                    return invalid("not one of Jira's choices");
                }
                json!({"id": words})
            }
            (FieldKind::User, Some(FieldAnswer::Text(_))) => match words {
                "me" => match me {
                    Some(me) => me.clone(),
                    None => return invalid("Jira did not say who you are"),
                },
                "unassigned" if !field.required => Value::Null,
                "unassigned" => return invalid("Jira needs a person"),
                _ => return invalid("must be me or unassigned"),
            },
            (FieldKind::Labels, Some(answer)) => {
                let labels: Vec<&str> = match answer {
                    FieldAnswer::Text(text) => text.split_whitespace().collect(),
                    FieldAnswer::List(list) => list
                        .iter()
                        .map(|label| label.trim())
                        .filter(|label| !label.is_empty())
                        .collect(),
                };
                if labels.iter().any(|l| l.contains(char::is_whitespace)) {
                    return invalid("a label has no spaces");
                }
                json!(labels)
            }
            (FieldKind::Unsupported, _) => {
                return invalid("Workspacer cannot fill this in; use Jira");
            }
            _ => return invalid("not a value of its kind"),
        };
        filled.insert(field.id.clone(), value);
    }
    Ok(filled)
}

/// Whether any answer names the user.
pub(crate) fn names_me(answers: &Answers) -> bool {
    answers
        .values()
        .any(|a| matches!(a, FieldAnswer::Text(t) if t.trim() == "me"))
}

impl Jira<'_> {
    /// The token transport's API and site, or why Jira cannot be changed.
    pub(crate) fn token(&self) -> Result<(Api, &str)> {
        match self.transport {
            Transport::Rest { api, site, .. } => Ok((*api, site)),
            Transport::Acli(_) => bail!(jira::NEEDS_TOKEN),
        }
    }

    /// The moves the user may make on `key` now, with their fields.
    pub(crate) async fn moves(&self, key: &str) -> Result<Vec<Move>> {
        let value = self
            .rest(
                &format!("/issue/{key}/transitions"),
                &[("expand", "transitions.fields")],
            )
            .await
            .map_err(|error| jira::missing(error, key))?;
        Ok(value["transitions"]
            .as_array()
            .into_iter()
            .flatten()
            // Cloud also lists moves whose conditions fail, marked so.
            .filter(|t| t["isAvailable"] != false)
            .filter_map(|t| {
                let id = id_text(&t["id"]);
                (!id.is_empty()).then(|| Move {
                    name: text(t, "name"),
                    status: named(&t["to"]),
                    status_category: category(&t["to"]),
                    fields: t["fields"]
                        .as_object()
                        .into_iter()
                        .flatten()
                        .map(|(id, value)| field(id, value))
                        .collect(),
                    id,
                })
            })
            .collect())
    }

    /// Projects the user can create tickets in whose name or key has `query`
    /// in it, the configured ones first. The flag says there are more.
    pub(crate) async fn projects(&self, query: &str) -> Result<(Vec<Project>, bool)> {
        let (api, _) = self.token()?;
        let project = |value: &Value| Project {
            key: text(value, "key"),
            name: text(value, "name"),
        };
        let mut truncated = false;
        let mut projects: Vec<Project> = match api {
            Api::Cloud => {
                let mut rows = Vec::new();
                loop {
                    let start = rows.len().to_string();
                    let mut params = vec![
                        ("action", "create"),
                        ("orderBy", "name"),
                        ("maxResults", "50"),
                        ("startAt", start.as_str()),
                    ];
                    if !query.is_empty() {
                        params.push(("query", query));
                    }
                    let page = self.rest("/project/search", &params).await?;
                    let values = page["values"].as_array().cloned().unwrap_or_default();
                    rows.extend(values.iter().map(project));
                    if values.is_empty() || page["isLast"] != false {
                        break;
                    }
                    if rows.len() >= MAX_PROJECTS {
                        truncated = true;
                        break;
                    }
                }
                rows
            }
            Api::Server => {
                let all = self.rest("/project", &[]).await?;
                let needle = query.to_lowercase();
                all.as_array()
                    .into_iter()
                    .flatten()
                    .filter(|p| p["archived"] != true)
                    .map(project)
                    .filter(|p| {
                        p.key.to_lowercase().contains(&needle)
                            || p.name.to_lowercase().contains(&needle)
                    })
                    .collect()
            }
        };
        projects.retain(|p| jira::project(&p.key).is_ok_and(|key| key == p.key));
        // Stable: Jira's order within each half.
        projects.sort_by_key(|p| !self.settings.projects.contains(&p.key));
        truncated |= projects.len() > MAX_PROJECTS;
        projects.truncate(MAX_PROJECTS);
        Ok((projects, truncated))
    }

    /// Every row of a paged `createmeta` list. Cloud names the array after
    /// its rows; Server calls it `values`.
    async fn create_meta(&self, path: &str, rows_key: &str) -> Result<Vec<Value>> {
        let mut rows: Vec<Value> = Vec::new();
        for _ in 0..MAX_PAGES {
            let start = rows.len().to_string();
            let page = self
                .rest(path, &[("startAt", &start), ("maxResults", "50")])
                .await
                .map_err(|error| {
                    if jira::is_missing(&error) {
                        anyhow!(
                            "Jira has no such project or type, or you cannot create tickets there"
                        )
                    } else {
                        error
                    }
                })?;
            let values = [rows_key, "values"]
                .iter()
                .find_map(|key| page[*key].as_array())
                .ok_or_else(|| anyhow!("Jira did not say what creating a ticket takes"))?;
            rows.extend(values.iter().cloned());
            let last = match (page["isLast"].as_bool(), page["total"].as_u64()) {
                (Some(last), _) => last,
                (None, Some(total)) => rows.len() as u64 >= total,
                (None, None) => true,
            };
            if last || values.is_empty() {
                return Ok(rows);
            }
        }
        bail!("Jira lists more than Workspacer reads here; create this ticket in Jira")
    }

    pub(crate) async fn issue_types(&self, project: &str) -> Result<Vec<IssueType>> {
        let rows = self
            .create_meta(
                &format!("/issue/createmeta/{project}/issuetypes"),
                "issueTypes",
            )
            .await?;
        Ok(rows
            .iter()
            .map(|row| IssueType {
                id: id_text(&row["id"]),
                name: text(row, "name"),
                subtask: row["subtask"] == true,
            })
            .filter(|t| !t.id.is_empty() && t.id.bytes().all(|b| b.is_ascii_digit()))
            .collect())
    }

    /// What creating a ticket takes; `issue_type` is an id or a name.
    pub(crate) async fn create_form(&self, project: &str, issue_type: &str) -> Result<CreateForm> {
        let (_, site) = self.token()?;
        let types = self.issue_types(project).await?;
        let issue_type = types
            .iter()
            .find(|t| t.id == issue_type)
            .or_else(|| {
                types
                    .iter()
                    .find(|t| t.name.to_lowercase() == issue_type.to_lowercase())
            })
            .cloned()
            .ok_or_else(|| {
                anyhow!(
                    "{project} has no ticket type `{issue_type}`; it has {}",
                    types
                        .iter()
                        .map(|t| t.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?;
        let rows = self
            .create_meta(
                &format!("/issue/createmeta/{project}/issuetypes/{}", issue_type.id),
                "fields",
            )
            .await?;
        let mut form = CreateForm {
            url: format!("{site}/browse/{project}"),
            project: project.to_owned(),
            description: Presence::Absent,
            parent: if issue_type.subtask {
                Presence::Required
            } else {
                Presence::Absent
            },
            issue_type,
            fields: Vec::new(),
        };
        for row in &rows {
            let id = match text(row, "fieldId") {
                id if id.is_empty() => text(row, "key"),
                id => id,
            };
            let field = field(&id, row);
            let presence = if field.required {
                Presence::Required
            } else {
                Presence::Optional
            };
            match id.as_str() {
                "" | "project" | "issuetype" | "summary" => {}
                "description" => form.description = presence,
                "parent" if form.parent != Presence::Required => form.parent = presence,
                "parent" => {}
                _ => form.fields.push(field),
            }
        }
        Ok(form)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(id: &str, value: Value) -> Field {
        field(id, &value)
    }

    #[test]
    fn fields_are_read_by_their_schema() {
        let severity = read(
            "customfield_1",
            json!({"name": "Severity", "required": true, "schema": {"type": "option",
                "custom": "com.atlassian.jira.plugin.system.customfieldtypes:select"},
                "allowedValues": [{"id": "1", "value": "Minor"}, {"id": 2, "value": "Major"}]}),
        );
        assert_eq!(severity.kind, FieldKind::Select);
        assert!(severity.required);
        assert_eq!(
            severity.options[1],
            Choice {
                id: "2".into(),
                name: "Major".into()
            }
        );
        for (schema, kind) in [
            (json!({"type": "string"}), FieldKind::Text),
            (
                json!({"type": "string", "custom": "x:textarea"}),
                FieldKind::LongText,
            ),
            (
                json!({"type": "user", "system": "assignee"}),
                FieldKind::User,
            ),
            (
                json!({"type": "array", "items": "string", "system": "labels"}),
                FieldKind::Labels,
            ),
            // No choices given, a cascading select, a date, a team.
            (json!({"type": "option"}), FieldKind::Unsupported),
            (json!({"type": "option-with-child"}), FieldKind::Unsupported),
            (json!({"type": "date"}), FieldKind::Unsupported),
            (json!({"type": "team"}), FieldKind::Unsupported),
            (
                json!({"type": "array", "items": "component"}),
                FieldKind::Unsupported,
            ),
        ] {
            assert_eq!(read("f", json!({"schema": schema})).kind, kind, "{schema}");
        }
        let defaulted = read(
            "priority",
            json!({"required": true, "hasDefaultValue": true, "schema": {"type": "priority"}}),
        );
        assert!(!defaulted.required, "Jira fills it in");
    }

    #[test]
    fn answers_become_jiras_values_or_a_reason() {
        let make = |id: &str, kind, required| Field {
            id: id.into(),
            name: id.to_uppercase(),
            kind,
            required,
            options: vec![Choice {
                id: "1".into(),
                name: "One".into(),
            }],
        };
        let fields = [
            make("team", FieldKind::Text, true),
            make("size", FieldKind::Select, false),
            make("owner", FieldKind::User, false),
            make("labels", FieldKind::Labels, false),
            make("sprint", FieldKind::Unsupported, false),
        ];
        let me = json!({"id": "abc"});
        let answers = |pairs: &[(&str, &str)]| -> Answers {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), FieldAnswer::Text((*v).to_owned())))
                .collect()
        };
        let fill = |pairs: &[(&str, &str)]| fill(Api::Cloud, &fields, &answers(pairs), Some(&me));
        assert_eq!(
            Value::Object(
                fill(&[
                    ("team", " Web "),
                    ("size", "1"),
                    ("owner", "me"),
                    ("labels", "a b")
                ])
                .unwrap()
            ),
            json!({"team": "Web", "size": {"id": "1"}, "owner": {"id": "abc"}, "labels": ["a", "b"]})
        );
        assert_eq!(
            fill(&[("team", "x"), ("owner", "unassigned")]).unwrap()["owner"],
            Value::Null
        );
        for (pairs, why) in [
            (vec![], "TEAM: Jira needs a value"),
            (vec![("team", "a\nb")], "one line"),
            (vec![("team", "x"), ("size", "9")], "not one of"),
            (vec![("team", "x"), ("owner", "bob")], "me or unassigned"),
            (vec![("team", "x"), ("sprint", "9")], "use Jira"),
            (
                vec![("team", "x"), ("nope", "9")],
                "does not take the field nope",
            ),
        ] {
            match fill(&pairs) {
                Err(Unfilled::Invalid(message)) => assert!(message.contains(why), "{message}"),
                other => panic!("{pairs:?}: {other:?}"),
            }
        }
        let needs = [make("epic", FieldKind::Unsupported, true)];
        assert_eq!(
            super::fill(Api::Cloud, &needs, &Answers::new(), None),
            Err(Unfilled::Unsupported(vec!["EPIC".into()]))
        );
    }
}
