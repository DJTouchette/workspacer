//! Fleet and scheduling: the hub's Jobs and their Runs, and the user's own
//! skills the assistant keeps.
//!
//! The Work queue still lives in [`crate::topology::hosts`]: its items, host
//! resources and placement targets share one parser there.
pub mod jobs;
pub mod requests;
pub mod skills;
pub mod state;
