//! Two ways to get agents going again: `sessions.endAndResume` for one that
//! answers nothing, and `sessions.approveSame` for several that ask the same.
use super::handlers::{Target, session};
use super::{
    Sessions,
    send::{launch_budget, resume_params},
};
use crate::runtime::params::lenient;
use crate::services::sessions::roster;
use anyhow::{Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc, time::Duration};
use workspacer_kernel::{SessionId, methods};

/// How long an agent that was killed gets to read as stopped.
const GONE: Duration = Duration::from_secs(10);
/// More than anyone reads through; the call names every one.
const MOST: usize = 32;

/// `sessions.approveSame { items: [{sessionId, requestId}] }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct ApproveSame {
    #[serde(deserialize_with = "lenient")]
    items: Option<Vec<Card>>,
}

/// One approval the user was shown.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Card {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    request_id: Option<String>,
}

/// What `row`'s open card asks, and in which project; `None` without one, for
/// a plan, and where nothing says what would run. An agent's own words about
/// a command (`description`) do not make it another.
fn same_as(row: &Value, request: &str) -> Option<(String, Value, String)> {
    let card = &row["pendingApproval"];
    let tool = card["toolName"].as_str().filter(|t| *t != "ExitPlanMode")?;
    let mut input = card["toolInput"].as_object()?.clone();
    input.remove("description");
    let project = ["projectCwd", "cwd"]
        .iter()
        .find_map(|key| row[*key].as_str().filter(|cwd| !cwd.is_empty()))?;
    (card["requestId"] == request && !input.is_empty()).then(|| {
        let project = project.trim_end_matches(['/', '\\']).to_owned();
        (tool.to_owned(), Value::Object(input), project)
    })
}

impl Sessions {
    /// Allow, once each, the open approvals named, which must all ask the
    /// very same of sessions of one project. One that was answered or
    /// replaced meanwhile is left alone and named in `missed`.
    pub(super) async fn approve_same(self: Arc<Self>, params: ApproveSame) -> Result<Value> {
        let cards = params.items.unwrap_or_default();
        if cards.is_empty() || cards.len() > MOST {
            bail!("sessions.approveSame requires 1 to {MOST} items of {{ sessionId, requestId }}");
        }
        let mut named = Vec::new();
        for card in &cards {
            let id = session(&card.session_id)?;
            let request = card
                .request_id
                .as_deref()
                .filter(|request| !request.is_empty())
                .ok_or_else(|| anyhow!("every item needs its card's requestId"))?;
            named.push((id, request));
        }
        let distinct: BTreeSet<_> = named.iter().map(|(id, _)| id).collect();
        if distinct.len() != named.len() {
            bail!("each session is named once");
        }
        let asks: Vec<_> = {
            let rows = self.rows.read().unwrap();
            named
                .iter()
                .map(|(id, request)| {
                    let row = rows.get(*id)?;
                    // The launch's own facts name the project.
                    same_as(&self.enrichers.apply(row.clone()), request)
                })
                .collect()
        };
        let mut open = asks.iter().flatten();
        let first = open
            .next()
            .ok_or_else(|| anyhow!("none of these approvals is open any more"))?;
        if open.any(|other| other != first) {
            bail!("these approvals do not ask the same; answer each on its own");
        }
        let (mut approved, mut missed) = (Vec::new(), Vec::new());
        for ((id, request), ask) in named.into_iter().zip(&asks) {
            // The engine refuses one whose card changed since.
            let answer = match ask {
                Some(_) => {
                    let payload = json!({"decision": "yes", "requestId": request});
                    self.request("POST", format!("/sessions/{id}/approve"), Some(payload))
                        .await
                }
                None => Err(anyhow!("that approval is not open any more")),
            };
            match answer {
                Ok(_) => approved.push(id),
                Err(error) => {
                    missed.push(json!({"sessionId": id, "error": format!("{error:#}")}));
                }
            }
        }
        Ok(json!({"ok": true, "approved": approved, "missed": missed}))
    }

    /// End a session's agent where it stands and start it again on the same
    /// conversation, at its prompt. What was queued stays held.
    pub(super) async fn end_and_resume(self: Arc<Self>, params: Target) -> Result<Value> {
        let id = session(&params.session_id)?;
        let routed = self.routed(id);
        if routed.as_deref() != Some(id) || self.fleet.lookout().is_some_and(|l| l.is_former(id)) {
            bail!("another session has taken this one's place");
        }
        // A message meanwhile must not bring it up a second time.
        let flight = self.idle_resumes.flight(id);
        let Ok(mut flight) = flight.try_lock() else {
            bail!("this session is being resumed already");
        };
        let read = || self.request("GET", format!("/sessions/{id}"), None);
        if !roster::ended(&read().await?) {
            let kill = json!({"signal": "SIGKILL"});
            self.request("POST", format!("/sessions/{id}/signal"), Some(kill))
                .await?;
        }
        let deadline = tokio::time::Instant::now() + GONE;
        let row = loop {
            let row = read().await?;
            if roster::ended(&row) {
                break row;
            }
            if tokio::time::Instant::now() >= deadline {
                bail!("the agent did not end; try End session");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        let client = crate::client::Client::connect_service(&self.hub).await?;
        client
            .call_with_timeout(
                methods::LAUNCH_SPAWN,
                resume_params(id, &row),
                launch_budget(),
            )
            .await
            .map_err(|error| error.context("The agent was ended, but could not be resumed"))?;
        *flight = Some(std::time::Instant::now());
        self.catch_up(id).await;
        Ok(json!({"ok": true}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_same_command_in_the_same_project_is_the_same() {
        let row = |cwd: &str, input: Value| {
            json!({"cwd": cwd, "pendingApproval":
                {"toolName": "Bash", "toolInput": input, "requestId": "r"}})
        };
        let test = same_as(
            &row("/work", json!({"command":"npm test","description":"Run"})),
            "r",
        );
        assert!(test.is_some());
        let said = row("/work/", json!({"command":"npm test","description":"Try"}));
        assert_eq!(same_as(&said, "r"), test, "its own words aside");
        let mut tree = row("/trees/1", json!({"command":"npm test"}));
        tree["projectCwd"] = json!("/work");
        assert_eq!(same_as(&tree, "r"), test);
        for other in [
            row("/other", json!({"command":"npm test"})),
            row("/work", json!({"command":"npm test; rm -rf ."})),
            row(
                "/work",
                json!({"command":"npm test","dangerouslyDisableSandbox":true}),
            ),
        ] {
            assert_ne!(same_as(&other, "r"), test);
        }
        assert_eq!(same_as(&said, "newer"), None);
        let mut plan = said;
        plan["pendingApproval"]["toolName"] = json!("ExitPlanMode");
        assert_eq!(same_as(&plan, "r"), None);
    }
}
