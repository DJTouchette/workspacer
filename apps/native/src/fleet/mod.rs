//! Fleet and scheduling: the hub's Jobs and their Runs.
//!
//! The Work queue still lives in [`crate::topology::hosts`]: its items, host
//! resources and placement targets share one parser there.
pub mod jobs;
pub mod requests;
pub mod state;
