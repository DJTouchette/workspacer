//! The Fleet context's requests: the hub's jobs and their runs, and the
//! user's own skills.
use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::kernel::methods;
use crate::requests::Policy;
use crate::wire::backend::Backend;

/// The owner's writes to a job from the Jobs view. Creating and editing jobs
/// is left to agents; `Save` only ever carries a listed spec with one change
/// (approved, paused or resumed).
#[derive(Clone, Debug, PartialEq)]
pub enum JobAction {
    Save(Value),
    Run(String),
    Remove(String),
}

#[derive(Clone, Debug)]
pub enum Request {
    /// The hub's jobs (`jobs.list`): what the Jobs view shows.
    Jobs,
    /// One job's recent runs (`jobs.history`).
    JobHistory { id: String },
    /// Every job's recent runs, newest first (`jobs.history` with no id).
    /// Older hubs refuse it; the view then points at each job's own runs.
    JobRuns,
    /// One owner write to a job, answered with the refreshed `jobs.list`.
    /// Never superseded: a second click while one is in flight is dropped.
    JobAction(JobAction),
    /// The user's own skills (`lookout.skills`): what Settings lists.
    Skills,
    /// Delete one of the user's skills (`lookout.skillRemove`), answered
    /// with the refreshed list. Never superseded.
    SkillRemove { name: String },
}

impl Policy for Request {
    /// Jobs and skills: none names a session (a job's spec says what it
    /// launches, never an existing session).
    fn sessions(&self) -> Vec<&str> {
        match self {
            Self::Jobs
            | Self::JobHistory { .. }
            | Self::JobRuns
            | Self::JobAction(JobAction::Save(_) | JobAction::Run(_) | JobAction::Remove(_))
            | Self::Skills
            | Self::SkillRemove { .. } => Vec::new(),
        }
    }

    fn key(&self) -> &'static str {
        match self {
            Self::Jobs => "jobs",
            Self::JobHistory { .. } => "job-history",
            Self::JobRuns => "job-runs",
            Self::JobAction(_) => "job-action",
            Self::Skills => "skills",
            Self::SkillRemove { .. } => "skill-remove",
        }
    }

    /// The rows and runs on screen stay while a run's end re-reads them.
    fn keeps(&self, before: &Self, before_failed: bool) -> bool {
        !before_failed
            && match (self, before) {
                (Self::Jobs, Self::Jobs) | (Self::JobRuns, Self::JobRuns) => true,
                (Self::JobHistory { id }, Self::JobHistory { id: was }) => id == was,
                _ => false,
            }
    }

    fn never_superseded(&self) -> bool {
        matches!(self, Self::JobAction(_) | Self::SkillRemove { .. })
    }
}

impl Request {
    /// Make the wire calls that answer this request.
    pub async fn run(&self, backend: &Backend) -> Result<Value> {
        match self {
            Self::Jobs => backend.call(methods::JOBS_LIST, json!({})).await,
            Self::JobHistory { id } => backend.call(methods::JOBS_HISTORY, json!({"id":id})).await,
            Self::JobRuns => backend.call(methods::JOBS_HISTORY, json!({})).await,
            Self::Skills => backend.call(methods::LOOKOUT_SKILLS, json!({})).await,
            Self::SkillRemove { name } => {
                backend
                    .call(methods::LOOKOUT_SKILL_REMOVE, json!({"name":name}))
                    .await?;
                backend.call(methods::LOOKOUT_SKILLS, json!({})).await
            }
            Self::JobAction(action) => {
                match action {
                    JobAction::Save(spec) => {
                        backend.call(methods::JOBS_UPSERT, spec.clone()).await?;
                    }
                    JobAction::Remove(id) => {
                        backend.call(methods::JOBS_REMOVE, json!({"id":id})).await?;
                    }
                    JobAction::Run(id) => {
                        let started = backend.call(methods::JOBS_RUN, json!({"id":id})).await?;
                        let started = crate::wire::dto::fleet::JobStarted::parse(&started);
                        if !started.started {
                            let reason = started.reason.as_deref().unwrap_or("it did not start");
                            bail!("The job did not run: {reason}");
                        }
                    }
                }
                backend.call(methods::JOBS_LIST, json!({})).await
            }
        }
    }
}
