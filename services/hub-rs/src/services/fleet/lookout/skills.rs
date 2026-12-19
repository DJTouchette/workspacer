//! The user's skills and the assistant's own jobs, as the Lookout reaches
//! them.
//!
//! Skills (`lookout.skills`, `lookout.skillWrite`, `lookout.skillRemove`)
//! live in the hub's store ([`user_skills`]): every new session gets them.
//! The current Lookout session writes them without approval (named by the
//! `callerSessionId` the MCP facade stamps), and the user's own clients
//! (a connection that asserts no session: the app, a paired device) list
//! and delete them. Any other session is refused, because the facade
//! stamps every session's own id, and so is a Peer or a plugin. A write or
//! delete from a client needs operator authority; the list is a view read.
//!
//! Jobs (`lookout.jobWrite`, `lookout.jobRemove`) answer the Lookout only:
//! an on-demand job is armed at once, a schedule is a proposal the user
//! approves (see `jobs::Service::assistant_write`), and the Lookout removes
//! only the jobs it wrote.
use super::{Lookout, now_ms};
use crate::protocol::Event;
use crate::{
    Caller,
    services::{
        launch::user_skills::{self, MAX_SKILLS, Provenance},
        scheduling::jobs,
    },
};
use anyhow::{Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};

/// `lookout.skills` parameters.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct Skills {
    pub caller_session_id: Option<String>,
}

/// `lookout.skillWrite` parameters: a skill, and the user's request it was
/// written from.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct SkillWrite {
    pub name: Option<String>,
    pub description: Option<String>,
    pub body: Option<String>,
    pub request: Option<String>,
    pub caller_session_id: Option<String>,
}

/// `lookout.skillRemove` parameters.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct SkillRemove {
    pub name: Option<String>,
    pub caller_session_id: Option<String>,
}

/// `lookout.jobRemove` parameters.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct JobRemove {
    pub id: Option<String>,
    pub caller_session_id: Option<String>,
}

/// Who is writing the user's skills.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Writer {
    /// The current Lookout session.
    Assistant,
    /// One of the user's own clients.
    User,
}

impl Writer {
    fn label(self) -> &'static str {
        match self {
            Self::Assistant => "assistant",
            Self::User => "user",
        }
    }
}

impl Lookout {
    /// Let the Lookout write and remove its own jobs.
    pub(crate) fn attach_jobs(&self, jobs: Arc<jobs::Service>) {
        let _ = self.job_service.set(jobs);
    }

    /// Who may reach the user's skills: the current Lookout session (a
    /// call that names a session must name it), or a client of the user's
    /// that names none. Never a Peer or a plugin; a client's write needs
    /// operator authority.
    fn skill_caller(
        &self,
        caller: &Caller,
        claimed: Option<&str>,
        method: &str,
        write: bool,
    ) -> Result<Writer> {
        if caller.federated {
            bail!("{method}: a Peer hub cannot reach this hub's skills");
        }
        if !caller.plugin_id.is_empty() {
            bail!("{method}: a plugin cannot reach the user's skills");
        }
        if claimed.is_some() {
            // The facade stamps every session's own id: only the Lookout's
            // passes.
            self.require_lookout(caller, claimed, method)?;
            return Ok(Writer::Assistant);
        }
        if write && !caller.trusted {
            bail!("{method} needs an operator connection");
        }
        Ok(Writer::User)
    }

    fn skills_home(&self, method: &str) -> Result<PathBuf> {
        self.home
            .get()
            .cloned()
            .ok_or_else(|| anyhow!("{method}: this hub keeps no skills (it has no home folder)"))
    }

    /// `lookout.skills`: the user's skills, with who wrote each and what
    /// was skipped as malformed.
    pub fn skills(&self, caller: &Caller, params: &Skills) -> Result<Value> {
        let method = "lookout.skills";
        self.skill_caller(caller, params.caller_session_id.as_deref(), method, false)?;
        let listing = user_skills::list(&self.skills_home(method)?);
        let skills: Vec<Value> = listing
            .skills
            .iter()
            .map(|listed| {
                let mut row = json!({
                    "name": listed.skill.name,
                    "description": listed.skill.description,
                    "body": listed.skill.body,
                });
                if let Some(by) = &listed.provenance {
                    row["by"] = json!(by.by);
                    row["at"] = json!(by.at);
                    if !by.request.is_empty() {
                        row["request"] = json!(by.request);
                    }
                }
                row
            })
            .collect();
        let skipped: Vec<Value> = listing
            .skipped
            .iter()
            .map(|(name, reason)| json!({"name": name, "reason": reason}))
            .collect();
        Ok(json!({"skills": skills, "skipped": skipped, "max": MAX_SKILLS}))
    }

    /// `lookout.skillWrite`: create or replace one of the user's skills. No
    /// approval; new sessions get it from their next launch.
    pub fn skill_write(&self, caller: &Caller, params: SkillWrite) -> Result<Value> {
        let method = "lookout.skillWrite";
        let writer =
            self.skill_caller(caller, params.caller_session_id.as_deref(), method, true)?;
        let home = self.skills_home(method)?;
        let skill = user_skills::clean(
            params.name.as_deref().unwrap_or(""),
            params.description.as_deref().unwrap_or(""),
            params.body.as_deref().unwrap_or(""),
        )
        .map_err(|error| anyhow!("{method}: {error}"))?;
        let provenance = Provenance {
            by: writer.label().into(),
            at: now_ms(),
            request: params.request.unwrap_or_default(),
        };
        let created = user_skills::write(&home, &skill, &provenance)
            .map_err(|error| anyhow!("{method}: {error}"))?;
        self.skills_changed(
            writer,
            &skill.name,
            if created { "Saved" } else { "Updated" },
        );
        Ok(json!({
            "name": skill.name,
            "description": skill.description,
            "created": created,
            "by": writer.label(),
        }))
    }

    /// `lookout.skillRemove`: delete one of the user's skills.
    pub fn skill_remove(&self, caller: &Caller, params: &SkillRemove) -> Result<Value> {
        let method = "lookout.skillRemove";
        let writer =
            self.skill_caller(caller, params.caller_session_id.as_deref(), method, true)?;
        let home = self.skills_home(method)?;
        let name = params.name.as_deref().unwrap_or("").trim();
        let removed =
            user_skills::remove(&home, name).map_err(|error| anyhow!("{method}: {error}"))?;
        if removed {
            self.skills_changed(writer, name, "Removed");
        }
        Ok(json!({"name": name, "removed": removed}))
    }

    /// The user's skills changed. Every change bumps `skillsVersion` in
    /// the status (`lookout.changed`), so clients re-read the list. One the
    /// assistant made is also said to the user as a notification naming
    /// the skill and where to remove it, since it needs no approval and
    /// every new session loads it, and logged on the hub's stderr. (Not in
    /// the Lookout's event log: that log is the fleet's sessions, and the
    /// Lookout's own session is never in it.)
    fn skills_changed(&self, writer: Writer, name: &str, verb: &str) {
        let mut state = self.state.lock().unwrap();
        state.skills_version += 1;
        self.publish(&mut state);
        drop(state);
        if writer != Writer::Assistant {
            return;
        }
        let assistant = self.name();
        eprintln!(
            "lookout: {assistant} {} the skill {name:?}",
            verb.to_lowercase()
        );
        let Some(hub) = &self.hub else { return };
        let (title, body) = if verb == "Removed" {
            (
                format!("Skill removed: {name}"),
                format!("{assistant} removed this skill. New sessions no longer load it."),
            )
        } else {
            (
                format!("Skill {}: {name}", verb.to_lowercase()),
                format!(
                    "Written by {assistant}. Every new session loads it. To remove it, open Settings → Skills."
                ),
            )
        };
        if let Err(error) = hub.publish(Event::new(
            workspacer_kernel::events::NOTIFICATIONS_POSTED,
            "lookout",
            json!({
                "title": title,
                "body": body,
                "level": "info",
                "key": format!("skill-{name}"),
                "paneType": "settings",
                "paneSection": "skills",
            }),
        )) {
            eprintln!("lookout: could not post the skill notification: {error}");
        }
    }

    fn job_service(&self, method: &str) -> Result<Arc<jobs::Service>> {
        self.job_service
            .get()
            .cloned()
            .ok_or_else(|| anyhow!("{method}: this hub keeps no jobs"))
    }

    /// `lookout.jobWrite`: the Lookout writes a job (a job spec, as
    /// `jobs.propose` takes it, plus `run`). On demand it is armed at once
    /// and, with `run: true`, started; on a schedule it waits for the
    /// user's approval. See `jobs::Service::assistant_write`.
    pub fn job_write(&self, caller: &Caller, mut params: Value) -> Result<Value> {
        let method = "lookout.jobWrite";
        let claimed = params["callerSessionId"].as_str().map(str::to_owned);
        self.require_lookout(caller, claimed.as_deref(), method)?;
        let service = self.job_service(method)?;
        let map = params
            .as_object_mut()
            .ok_or_else(|| anyhow!("{method} takes a job spec"))?;
        map.retain(|key, _| !key.eq_ignore_ascii_case("callerSessionId"));
        // A model may send `run` as the string "true".
        let run = map
            .remove("run")
            .is_some_and(|run| run == true || run.as_str().is_some_and(|s| s.trim() == "true"));
        // And an on-demand trigger as the bare word.
        if map
            .get("trigger")
            .and_then(Value::as_str)
            .is_some_and(|t| t.trim() == "manual")
        {
            map.insert("trigger".into(), json!({"kind": "manual"}));
        }
        let mut result = service
            .assistant_write(params, &self.name())
            .map_err(|error| anyhow!("{method}: {error}"))?;
        if run {
            result["run"] = if result["approval"] == true {
                json!({"started": false, "reason": "a schedule runs only once the user approves it"})
            } else {
                let id = result["job"]["id"].as_str().unwrap_or("").to_owned();
                service
                    .run_as_hub(&id)
                    .unwrap_or_else(|error| json!({"started": false, "reason": error.to_string()}))
            };
        }
        Ok(result)
    }

    /// `lookout.jobRemove`: the Lookout removes a job it wrote.
    pub fn job_remove(&self, caller: &Caller, params: &JobRemove) -> Result<Value> {
        let method = "lookout.jobRemove";
        self.require_lookout(caller, params.caller_session_id.as_deref(), method)?;
        let id = params.id.as_deref().unwrap_or("").trim();
        if id.is_empty() {
            bail!("{method} requires {{id}}");
        }
        self.job_service(method)?
            .assistant_remove(id)
            .map_err(|error| anyhow!("{method}: {error}"))
    }
}
