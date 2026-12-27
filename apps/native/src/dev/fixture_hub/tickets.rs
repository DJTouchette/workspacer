//! `native-harness serve --catalog`: a small issue tracker for the Tickets
//! page, which the user can change, and what agents propose to change in it. Replies mirror the Rust hub's
//! `services/workspace/tickets`; nothing here reaches a real tracker.
use crate::kernel::methods;
use serde_json::{Value, json};

const SITE: &str = "https://jira.example.test";

pub struct Tickets {
    tickets: Vec<Value>,
    next: u32,
    proposals: Vec<Value>,
    devices: Value,
}

/// One an agent is waiting on. `session` is an id the fixture serves.
fn proposal(id: &str, session: [&str; 3], reason: &str, write: Value, shown: Value) -> Value {
    json!({"id": id, "revision": format!("{id}-1"), "reason": reason, "write": write,
        "session": {"id": session[0], "name": session[1], "project": session[2]},
        "shown": shown, "state": "pending", "created": 1_796_000_000_000i64,
        "updated": 1_796_000_000_000i64})
}

/// Newest first.
fn proposals() -> Vec<Value> {
    let mine = ["demo-0000", "Native client experiment", "native"];
    let page = |key: &str| format!("{SITE}/browse/{key}");
    let mut decided = proposal(
        "p1",
        mine,
        "The certificate runs out on Friday.",
        json!({"op": "comment", "key": "OPS-3", "body": "Rotating it tonight."}),
        json!({"title": "Rotate the staging certificate", "url": page("OPS-3")}),
    );
    decided["state"] = json!("rejected");
    decided["decidedBy"] = json!({"by": "device", "name": "iPhone (paired 3 Dec 2026)"});
    decided["rejection"] = json!("I rotated it this morning.");
    let mut rows = vec![
        proposal(
            "p4",
            ["gone", "Upgrade notes", "docs"],
            "Found while writing the upgrade notes; it is not covered by another ticket.",
            json!({"op": "create", "project": "PROJ", "issueType": "1",
                "title": "Settings lose the theme after an upgrade",
                "description": "Steps:\n\n1. Pick a custom theme\n2. Upgrade\n\nThe default theme is back.",
                "fields": {"severity": "2"}}),
            json!({"url": page("PROJ"), "issueType": "Bug",
                "fields": [{"name": "Severity", "value": "Minor"}]}),
        ),
        proposal(
            "p3",
            mine,
            "The fix is merged and the tests pass on Safari 17 and 18.",
            json!({"op": "transition", "key": "PROJ-7", "transitionId": "41",
                "fields": {"resolution": "1"}}),
            json!({"title": "Login fails on Safari", "url": page("PROJ-7"), "from": "To Do",
                "to": "Done", "fields": [{"name": "Resolution", "value": "Fixed"}]}),
        ),
        proposal(
            "p2",
            mine,
            "Sam asked for a note once the cause is known.",
            json!({"op": "comment", "key": "PROJ-7",
                "body": "Found it: Safari drops the session cookie because it is set without `Secure`.\n\nThe fix is in **#482** and ships with the next release."}),
            json!({"title": "Login fails on Safari", "url": page("PROJ-7")}),
        ),
        decided,
    ];
    rows[1]["edited"] = json!(true);
    rows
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
            proposals: proposals(),
            devices: json!([
                {"id": "phone", "scope": "operator", "label": "Remote Control: operator device",
                    "created": "2026-12-03T10:00:00Z", "expires": "2027-03-03T10:00:00Z",
                    "deviceName": "iPhone (paired 3 Dec 2026)", "mayApproveTickets": true,
                    "approvesTickets": false, "mayDecideSites": true, "decidesSites": false},
                {"id": "tablet", "scope": "triage", "label": "Remote Control: triage device",
                    "created": "2026-12-05T10:00:00Z", "expires": "2027-03-05T10:00:00Z",
                    "deviceName": "iPad (paired 5 Dec 2026)", "mayApproveTickets": false,
                    "approvesTickets": false},
            ]),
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

    /// The user's decision, as the hub takes it: about the revision shown.
    fn decide(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        let at = self
            .proposals
            .iter()
            .position(|p| p["id"] == params["id"])
            .ok_or("no such proposal")?;
        let mut row = self.proposals[at].clone();
        if params
            .get("revision")
            .is_some_and(|r| *r != row["revision"])
        {
            return Err("this proposal changed since it was shown; read it again".into());
        }
        row["updated"] = json!(row["updated"].as_i64().unwrap_or_default() + 1);
        match method {
            methods::TICKETS_EDIT_PROPOSAL => {
                row["write"] = params["write"].clone();
                row["revision"] = json!(format!("{}+", row["revision"].as_str().unwrap_or("")));
                row["edited"] = json!(true);
                row["state"] = json!("pending");
                let fields = &row["write"]["fields"];
                let word = |id: &str, of: [&str; 2]| match fields[id].as_str() {
                    Some("1") => json!(of[0]),
                    _ => json!(of[1]),
                };
                row["shown"]["fields"] = if fields.get("severity").is_some() {
                    json!([{"name": "Severity", "value": word("severity", ["Major", "Minor"])}])
                } else if fields.get("resolution").is_some() {
                    json!([{"name": "Resolution", "value": word("resolution", ["Fixed", "Won't fix"])}])
                } else {
                    json!([])
                };
            }
            methods::TICKETS_REJECT_PROPOSAL => {
                row["decidedBy"] = json!({"by": "computer"});
                row["state"] = json!("rejected");
                row["rejection"] = params["reason"].clone();
            }
            methods::TICKETS_RESOLVE_PROPOSAL => {
                let done = params["done"] == true;
                row["decidedBy"] = json!({"by": "computer"});
                row["state"] = json!(if done { "applied" } else { "dismissed" });
            }
            _ => {
                let method = match row["write"]["op"].as_str() {
                    Some("comment") => methods::TICKETS_COMMENT,
                    Some("transition") => methods::TICKETS_TRANSITION,
                    _ => methods::TICKETS_CREATE,
                };
                let write = row["write"].clone();
                row["outcome"] = self.call(method, &write).ok_or("not a change")??;
                row["state"] = json!("applied");
                row["decidedBy"] = json!({"by": "computer"});
            }
        }
        self.proposals[at] = row.clone();
        Ok(row)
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
            methods::TICKETS_PROPOSALS => Ok(json!({"proposals": self.proposals})),
            methods::TICKETS_PROPOSAL_STATUS => {
                let mut sessions = serde_json::Map::new();
                let waits = self.proposals.iter().filter(|p| {
                    matches!(
                        p["state"].as_str(),
                        Some("pending" | "failed" | "uncertain")
                    )
                });
                let waiting = waits
                    .filter_map(|p| p["session"]["id"].as_str())
                    .inspect(|id| {
                        let n = sessions.get(*id).and_then(Value::as_u64).unwrap_or(0);
                        sessions.insert((*id).to_owned(), json!(n + 1));
                    })
                    .count();
                Ok(json!({"waiting": waiting, "sessions": sessions, "mayDecide": true}))
            }
            // Two paired phones, for Settings → Remote.
            methods::REMOTE_TAILSCALE_INFO => Ok(json!({"available": true, "canServe": true,
                "serveActive": true, "magicName": "workstation.example.ts.net"})),
            methods::REMOTE_PAIRING_INFO => {
                Ok(json!({"scope": "operator", "canManageTokens": true}))
            }
            methods::REMOTE_TOKENS_LIST => Ok(self.devices.clone()),
            methods::REMOTE_SET_TICKET_APPROVALS => {
                for device in self.devices.as_array_mut().expect("a list") {
                    if device["id"] == params["id"] {
                        device["approvesTickets"] = params["enabled"].clone();
                    }
                }
                Ok(json!({"ok": true}))
            }
            methods::REMOTE_SET_SITE_APPROVALS => {
                for device in self.devices.as_array_mut().expect("a list") {
                    if device["id"] == params["id"] {
                        device["decidesSites"] = params["enabled"].clone();
                    }
                }
                Ok(json!({"ok": true}))
            }
            methods::TICKETS_EDIT_PROPOSAL
            | methods::TICKETS_APPROVE_PROPOSAL
            | methods::TICKETS_REJECT_PROPOSAL
            | methods::TICKETS_RESOLVE_PROPOSAL => self.decide(method, params),
            _ => return None,
        })
    }
}
