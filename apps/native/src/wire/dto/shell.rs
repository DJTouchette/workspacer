//! App shell replies read into the shell slice's slots: the hub's access
//! settings.
use serde_json::Value;

use crate::features::Reply;
use crate::shell::state::{ChildAccess, ExternalMcp, JobAccess};

/// `agents.childAccess`; a missing flag is off.
impl Reply for ChildAccess {
    fn parse(reply: &Value) -> Option<Self> {
        Some(ChildAccess {
            child_full_access: reply["childFullAccess"] == true,
            fleet_full_access: reply["fleetFullAccess"] == true,
        })
    }
}

/// `agents.jobAccess`; a missing flag is off.
impl Reply for JobAccess {
    fn parse(reply: &Value) -> Option<Self> {
        Some(JobAccess {
            full_access: reply["jobFullAccess"] == true,
        })
    }
}

/// `agents.externalMcp`; a missing flag is off.
impl Reply for ExternalMcp {
    fn parse(reply: &Value) -> Option<Self> {
        Some(ExternalMcp {
            ignore: reply["ignoreExternalMcp"] == true,
        })
    }
}
