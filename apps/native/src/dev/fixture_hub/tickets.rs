//! `native-harness serve --catalog`: a small issue tracker for the Tickets
//! page, which the user can change. Replies mirror the Rust hub's
//! `services/workspace/tickets`; nothing here reaches a real tracker.
use crate::kernel::methods;
use serde_json::{Value, json};

const SITE: &str = "https://jira.example.test";

pub struct Tickets {
    tickets: Vec<Value>,
    next: u32,
}

fn ticket(key: &str, kind: &str, title: &str, status: &str, category: &str) -> Value {
    json!({"provider": "jira", "key": key, "url": format!("{SITE}/browse/{key}"),
        "title": title, "status": status, "statusCategory": category, "issueType": kind,
        "priority": "Medium", "assignee": "Dana Example", "reporter": "Sam Example",
        "created": "2026-12-01T09:00:00.000+0000", "updated": "2026-12-08T10:00:00.000+0000",
        "description": "", "labels": [], "subtasks": [], "comments": [],
        "commentsTruncated": false, "attachments": []})
}

fn moves() -> Vec<Value> {
    let mv = |id: &str, name: &str, status: &str, category: &str, fields: Value| json!({"id": id, "name": name, "status": status, "statusCategory": category, "fields": fields});
    vec![
        mv("11", "To Do", "To Do", "todo", json!([])),
        mv(
            "21",
            "Start progress",
            "In Progress",
            "inProgress",
            json!([]),
        ),
        mv("31", "Send to review", "In Review", "inProgress", json!([])),
        mv(
            "41",
            "Resolve",
            "Done",
            "done",
            json!([{"id": "resolution", "name": "Resolution", "kind": "select", "required": true,
                "options": [{"id": "1", "name": "Fixed"}, {"id": "2", "name": "Won't fix"}]}]),
        ),
        mv(
            "51",
            "Ship",
            "Released",
            "done",
            json!([{"id": "fix", "name": "Fix versions", "kind": "unsupported", "required": true}]),
        ),
    ]
}

impl Default for Tickets {
    fn default() -> Self {
        let mut first = ticket("PROJ-7", "Bug", "Login fails on Safari", "To Do", "todo");
        first["description"] = json!(
            "Signing in on Safari shows an empty page.\n\n1. Open the login page\n2. Submit the form\n\nExpected: the **dashboard** opens."
        );
        first["labels"] = json!(["web", "login"]);
        first["comments"] = json!([{"id": "10", "author": "Sam Example",
            "body": "Still broken after the last release.", "created": "2026-12-02T09:00:00.000+0000"}]);
        Self {
            tickets: vec![
                first,
                ticket(
                    "PROJ-12",
                    "Task",
                    "Write the upgrade notes",
                    "In Progress",
                    "inProgress",
                ),
                ticket(
                    "OPS-3",
                    "Task",
                    "Rotate the staging certificate",
                    "To Do",
                    "todo",
                ),
            ],
            next: 40,
        }
    }
}

impl Tickets {
    fn find(&mut self, params: &Value) -> Result<&mut Value, String> {
        self.tickets
            .iter_mut()
            .find(|t| t["key"] == params["key"])
            .ok_or_else(|| "Jira has no such ticket".into())
    }

    pub fn call(&mut self, method: &str, params: &Value) -> Option<Result<Value, String>> {
        Some(match method {
            methods::TICKETS_PROVIDERS => Ok(
                json!([{"id": "jira", "label": "Jira", "site": SITE, "projects": ["PROJ"],
                "problems": [], "available": true, "signedIn": true, "transport": "token",
                "attachments": true, "user": "Dana Example", "canWrite": true}]),
            ),
            methods::TICKETS_MINE | methods::TICKETS_SEARCH => {
                Ok(json!({"tickets": self.tickets, "truncated": false}))
            }
            methods::TICKETS_GET => self.find(params).map(|t| t.clone()),
            methods::TICKETS_TRANSITIONS => {
                self.find(params)
                    .map(|t| t["status"].clone())
                    .map(|status| {
                        let moves: Vec<_> = moves()
                            .into_iter()
                            .filter(|m| m["status"] != status)
                            .collect();
                        json!({"transitions": moves})
                    })
            }
            methods::TICKETS_PROJECTS => Ok(json!({"projects": [
                {"key": "PROJ", "name": "Web app"}, {"key": "OPS", "name": "Operations"}],
                "truncated": false})),
            methods::TICKETS_ISSUE_TYPES => Ok(json!({"issueTypes": [
                {"id": "1", "name": "Bug", "subtask": false},
                {"id": "2", "name": "Task", "subtask": false},
                {"id": "3", "name": "Sub-task", "subtask": true}]})),
            methods::TICKETS_CREATE_FIELDS => {
                let bug = params["issueType"] == "1";
                let mut fields = vec![
                    json!({"id": "assignee", "name": "Assignee", "kind": "user", "required": false}),
                ];
                if bug {
                    fields.push(json!({"id": "severity", "name": "Severity", "kind": "select", "required": true,
                        "options": [{"id": "1", "name": "Major"}, {"id": "2", "name": "Minor"}]}));
                }
                Ok(
                    json!({"project": params["project"], "description": "optional",
                    "parent": if params["issueType"] == "3" { "required" } else { "absent" },
                    "fields": fields, "url": format!("{SITE}/browse/{}", params["project"].as_str().unwrap_or_default())}),
                )
            }
            methods::TICKETS_COMMENT => self.find(params).map(|t| {
                let rows = t["comments"].as_array_mut().expect("a list");
                let id = (rows.len() + 100).to_string();
                rows.push(
                    json!({"id": id, "author": "Dana Example", "body": params["body"],
                    "created": "2026-12-09T09:00:00.000+0000"}),
                );
                json!({"outcome": "done", "key": t["key"], "url": t["url"], "commentId": id})
            }),
            methods::TICKETS_TRANSITION => {
                let mv = moves()
                    .into_iter()
                    .find(|m| m["id"] == params["transitionId"]);
                self.find(params).map(|t| match mv {
                    Some(mv) => {
                        t["status"] = mv["status"].clone();
                        t["statusCategory"] = mv["statusCategory"].clone();
                        json!({"outcome": "done", "key": t["key"], "url": t["url"], "status": mv["status"]})
                    }
                    None => json!({"outcome": "rejected", "message": "Jira can no longer make that move"}),
                })
            }
            methods::TICKETS_CREATE => {
                self.next += 1;
                let key = format!(
                    "{}-{}",
                    params["project"].as_str().unwrap_or("PROJ"),
                    self.next
                );
                let mut made = ticket(
                    &key,
                    "Task",
                    params["title"].as_str().unwrap_or_default(),
                    "To Do",
                    "todo",
                );
                made["description"] = params["description"].clone();
                let answer = json!({"outcome": "done", "key": key, "url": made["url"]});
                self.tickets.insert(0, made);
                Ok(answer)
            }
            _ => return None,
        })
    }
}
