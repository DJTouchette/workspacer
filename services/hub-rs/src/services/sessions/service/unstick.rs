//! Two ways to get agents going again: `sessions.endAndResume` for one that
//! answers nothing, and `sessions.approveSame` for several that ask the same.
use super::handlers::session;
use super::{
    Sessions,
    send::{launch_budget, resume_params},
};
use crate::runtime::params::lenient;
use crate::services::accounts::profiles::{Profile, config_root};
use crate::services::launch::spawn_plan::{args_skip_permissions, can_start};
use crate::services::sessions::full_access::{Checks, checks};
use crate::services::sessions::roster;
use anyhow::{Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path, sync::Arc, time::Duration};
use workspacer_kernel::{SessionId, methods};

/// How long an agent that was killed gets to read as stopped.
const GONE: Duration = Duration::from_secs(10);
/// More than anyone reads through; the call names every one.
const MOST: usize = 32;

/// `sessions.endAndResume { sessionId, profileId? }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct EndAndResume {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    /// The Claude account to go on with: a launch profile's id.
    profile_id: Value,
}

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

/// How a change of account went, with an agent running either way.
enum Changed {
    /// It runs there. `cut_short`: a usage limit had ended its last turn.
    There { cut_short: bool },
    /// It could not start there, and is back on its own account.
    Back(anyhow::Error),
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
    ///
    /// With `profileId`, a Claude session starts again signed in to that
    /// account ([`Self::change_account`]). Only ever asked for by a person:
    /// nothing here picks an account.
    pub(super) async fn end_and_resume(self: Arc<Self>, params: EndAndResume) -> Result<Value> {
        let id = session(&params.session_id)?;
        let account = match &params.profile_id {
            Value::Null => None,
            Value::String(profile) if !profile.trim().is_empty() => Some(profile.trim()),
            _ => bail!("profileId must name a launch profile"),
        };
        let routed = self.routed(id);
        if routed.as_deref() != Some(id) || self.fleet.lookout().is_some_and(|l| l.is_former(id)) {
            bail!("another session has taken this one's place");
        }
        // Before the flight, as a queued message's delivery takes them.
        let queue = self.queue.session_lock(id);
        let _queue = match account {
            Some(_) => Some(queue.lock().await),
            None => None,
        };
        // A message meanwhile must not bring it up a second time.
        let flight = self.idle_resumes.flight(id);
        let Ok(mut flight) = flight.try_lock() else {
            bail!("this session is being resumed already");
        };
        let client = crate::client::Client::connect_service(&self.hub).await?;
        let mut refused = None;
        let cut_short = match account {
            Some(account) => match self.change_account(&client, id, account).await? {
                Changed::There { cut_short } => cut_short,
                Changed::Back(error) => {
                    refused = Some(error);
                    false
                }
            },
            None => {
                // One that could not be resumed is not ended either.
                let row = self.request("GET", format!("/sessions/{id}"), None).await?;
                can_start(row["provider"].as_str().unwrap_or("claude"))?;
                let cwd = row["cwd"].as_str().unwrap_or("");
                if !Path::new(cwd).is_dir() {
                    bail!("its folder {cwd} no longer exists, so it could not be resumed");
                }
                let row = self.end_agent(id).await?;
                self.start_again(&client, resume_params(id, &row))
                    .await
                    .map_err(|error| {
                        error.context("The agent was ended, but could not be resumed")
                    })?;
                false
            }
        };
        *flight = Some(std::time::Instant::now());
        drop(flight);
        self.catch_up(id).await;
        if let Some(error) = refused {
            return Err(error);
        }
        let mut reply = json!({"ok": true});
        if account.is_some() {
            reply["continued"] = json!(false);
        }
        if cut_short {
            // It runs there now, whether or not it could be told to go on.
            match self.carry_on_elsewhere(id).await {
                Ok(sent) => reply["continued"] = json!(sent),
                Err(error) => {
                    tracing::warn!(session = %id, %error, "could not go on on the other account");
                    reply["continueError"] = json!(format!("{error:#}"));
                }
            }
        }
        Ok(reply)
    }

    /// Kill the session's agent, if one runs, and wait until it is gone. Its
    /// row then.
    async fn end_agent(&self, id: &str) -> Result<Value> {
        let read = || self.request("GET", format!("/sessions/{id}"), None);
        if !roster::ended(&read().await?) {
            let kill = json!({"signal": "SIGKILL"});
            self.request("POST", format!("/sessions/{id}/signal"), Some(kill))
                .await?;
        }
        let deadline = tokio::time::Instant::now() + GONE;
        loop {
            let row = read().await?;
            if roster::ended(&row) {
                // Its launch record too, or the next start is refused.
                // An error may be another session's.
                if let Some(lifecycle) = &self.lifecycle
                    && let Err(error) = lifecycle.reconcile().await
                {
                    tracing::warn!(session = %id, %error, "launch records not all reconciled");
                }
                return Ok(row);
            }
            if tokio::time::Instant::now() >= deadline {
                bail!("the agent did not end; try End session");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn start_again(&self, client: &crate::client::Client, launch: Value) -> Result<()> {
        client
            .call_with_timeout(methods::LAUNCH_SPAWN, launch, launch_budget())
            .await
            .map(|_| ())
    }

    /// Move the session to the Claude account of launch profile `account`:
    /// its conversation is copied there while nothing has ended yet, then its
    /// agent ends and starts again there. One that cannot start there goes
    /// back to the account it was on. An error when it did neither: before
    /// anything ended, or with nothing running.
    async fn change_account(
        &self,
        client: &crate::client::Client,
        id: &str,
        account: &str,
    ) -> Result<Changed> {
        let row = {
            let row = self.rows.read().unwrap().get(id).cloned();
            self.enrichers.apply(row.unwrap_or_default())
        };
        if row["provider"].as_str().is_some_and(|p| p != "claude") {
            bail!("only a Claude session can go on on another Claude account");
        }
        let profiles: Vec<Profile> =
            serde_json::from_value(client.call(methods::PROFILES_LIST, json!({})).await?)?;
        let named = |id: &str| profiles.iter().find(|p| p.id == id && p.serves("claude"));
        let Some(target) = named(account) else {
            bail!("that Claude account's launch profile no longer exists");
        };
        // An account is not a way around being asked.
        if args_skip_permissions(&target.extra_args) && checks(&row) != Checks::Off {
            bail!(
                "\"{}\" starts agents without permission checks, and this session asks. Take that out of the account's launch arguments first",
                target.name
            );
        }
        let record = self.lifecycle.as_ref().and_then(|l| l.record(id));
        let launched = record.map_or_else(|| json!({}), |record| record.metadata.clone());
        let settings = &launched["settings"];
        let before = settings["profileId"].as_str().unwrap_or("");
        let items: Vec<String> =
            serde_json::from_value(settings["mcpItemIds"].clone()).unwrap_or_default();
        // The record names the account's own MCP servers with the rest.
        let left = named(before).map_or(&[][..], |profile| &profile.mcp_item_ids);
        let kept: Vec<_> = items.iter().filter(|item| !left.contains(item)).collect();
        let go = async |root: &str, settle: bool| {
            let body = json!({"config_dir": root, "settle": settle});
            self.request("POST", format!("/sessions/{id}/account"), Some(body))
                .await
        };
        let root = config_root(target, &self.home_dir).unwrap_or_default();
        let root = root.to_string_lossy();

        let copied = go(&root, false).await?;
        let (cut_short, reset) = self.leave_account(id).await?;
        // Whatever fails from here on, the reset still comes.
        let keep = async || {
            if cut_short && let Err(error) = self.queue.keep_limit(id, reset).await {
                tracing::warn!(session = %id, %error, "could not keep what waits for a reset");
            }
        };
        let row = match self.end_agent(id).await {
            Ok(row) => row,
            Err(error) => {
                keep().await;
                return Err(error);
            }
        };
        let there = async {
            go(&root, true).await?;
            let mut launch = resume_params(id, &row);
            launch["profileId"] = json!(account);
            launch["mcpItemIds"] = json!(kept);
            self.start_again(client, launch).await
        };
        let Err(error) = there.await else {
            return Ok(Changed::There { cut_short });
        };
        keep().await;
        tracing::warn!(session = %id, %error, "a session could not start on another account");
        let back = async {
            // A session of a profile since removed has nothing to go back to.
            if !before.is_empty() && named(before).is_none() {
                bail!("its own launch profile no longer exists");
            }
            go(copied["from"].as_str().unwrap_or_default(), true).await?;
            if let Some(lifecycle) = &self.lifecycle {
                lifecycle.restore_launch(id, launched.clone()).await?;
            }
            self.start_again(client, resume_params(id, &row)).await
        };
        match back.await {
            Ok(()) => Ok(Changed::Back(error.context(format!(
                "Could not go on on \"{}\"; the session is back on the account it was on",
                target.name
            )))),
            Err(back) => Err(error.context(format!(
                "Could not go on on \"{}\", and the agent could not be started on its own account again ({back:#})",
                target.name
            ))),
        }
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
