//! Fleet replies read into the Fleet slice's slots.
use serde_json::Value;

use crate::fleet::jobs;
use crate::fleet::state::{JobList, RunList};
use crate::requests::Reply;

/// `jobs.list` (or a job write's refreshed list); no answer without a
/// `jobs` array.
impl Reply for JobList {
    fn parse(reply: &Value) -> Option<Self> {
        reply["jobs"]
            .is_array()
            .then(|| JobList(jobs::parse_list(reply)))
    }
}

/// `jobs.runs` / `jobs.history`; a reply without `runs` lists none.
impl Reply for RunList {
    fn parse(reply: &Value) -> Option<Self> {
        Some(RunList(jobs::parse_runs(reply)))
    }
}
