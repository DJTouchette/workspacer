//! The Fleet slice of the published view: Jobs and their Runs.
use crate::fleet::jobs::{Job, Run};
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
}

crate::typed_slots!(FleetState {
    "jobs" => jobs,
    "job-action" => job_action,
    "job-runs" => runs,
    "job-history" => history,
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

/// A job list answer, proposals first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct JobList(pub Vec<Job>);

/// A runs answer, newest first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunList(pub Vec<Run>);
