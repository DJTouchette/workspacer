//! The Fleet slice of the published view: Jobs and their Runs, and the
//! user's own skills.
use crate::fleet::jobs::{Job, Run};
use crate::fleet::skills::Skill;
use crate::requests::{FleetRequest, Slot};

#[derive(Clone, Debug, Default)]
pub struct FleetState {
    /// `jobs.list`.
    pub jobs: Slot<JobList, FleetRequest>,
    /// A job write, answered with the refreshed list.
    pub job_action: Slot<JobList, FleetRequest>,
    /// Every job's runs (`jobs.runs`), newest first.
    pub runs: Slot<RunList, FleetRequest>,
    /// One job's runs (`jobs.history`); its request names the job.
    pub history: Slot<RunList, FleetRequest>,
    /// `lookout.skills`.
    pub skills: Slot<SkillList, FleetRequest>,
    /// A skill deletion, answered with the refreshed list.
    pub skill_remove: Slot<SkillList, FleetRequest>,
}

crate::typed_slots!(FleetState {
    "jobs" => jobs,
    "job-action" => job_action,
    "job-runs" => runs,
    "job-history" => history,
    "skills" => skills,
    "skill-remove" => skill_remove,
});

impl FleetState {
    /// The newest list the hub returned, from a read or from a write (which
    /// answers with the refreshed list).
    pub fn job_rows(&self) -> Option<&[Job]> {
        [&self.jobs, &self.job_action]
            .into_iter()
            .filter_map(|slot| Some((slot.number, slot.ready()?)))
            .max_by_key(|(number, _)| *number)
            .map(|(_, list)| list.0.as_slice())
    }
}

impl FleetState {
    /// The newest skill list the hub returned, from a read or a deletion.
    pub fn skill_rows(&self) -> Option<&[Skill]> {
        [&self.skills, &self.skill_remove]
            .into_iter()
            .filter_map(|slot| Some((slot.number, slot.ready()?)))
            .max_by_key(|(number, _)| *number)
            .map(|(_, list)| list.0.as_slice())
    }
}

/// The user's skills, by name.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SkillList(pub Vec<Skill>);

/// A job list answer, proposals first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct JobList(pub Vec<Job>);

/// A runs answer, newest first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunList(pub Vec<Run>);
