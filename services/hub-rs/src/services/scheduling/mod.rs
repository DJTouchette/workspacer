//! Scheduling: when and where queued work runs.
//!
//! Owns **Jobs** and their **Runs**, the **Work queue** with its placement and
//! host-resource admission gate (`host_resources`).
//!
//! Decision: project links (`work_queue::project_links`) stay inside the work
//! queue for now; they share its state file and lock. §3 of the domain model
//! moves them to Workspace when the work queue is split.
//!
//! Bus namespaces: `jobs.*`, `queue.*` (target `workQueue.*`).
pub mod host_resources;
pub mod jobs;
pub mod work_queue;
