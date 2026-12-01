//! Fleet replies read into the Fleet slice's slots.
use serde::Deserialize;
use serde_json::Value;

use super::decode::{exactly_true, lenient, object};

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

/// `jobs.run`: whether the job started, and why not.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct JobStarted {
    #[serde(default, deserialize_with = "exactly_true")]
    pub started: bool,
    #[serde(default, deserialize_with = "lenient")]
    pub reason: Option<String>,
}

impl JobStarted {
    pub fn parse(reply: &Value) -> Self {
        object(reply)
    }
}
