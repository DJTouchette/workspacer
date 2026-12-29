//! Workspace views: Projects, Project groups and links, pull requests,
//! tickets, the file explorer, editor and change review.
use super::*;

pub(super) mod ask_agent;
pub(super) mod diff_pick;
pub(super) mod drafts;
pub(super) mod explorer;
pub(super) mod file_viewer;
pub(super) mod merged;
mod pr_comments;
pub(super) mod pr_diff;
pub(super) mod pr_inbox;
pub(super) mod pr_merge;
pub(super) mod project_groups;
pub(super) mod project_links;
pub(super) mod project_search;
pub(super) mod projects;
pub(super) mod pull_request;
pub(super) mod review;
pub(super) mod ticket_proposals;
pub(super) mod ticket_writes;
pub(super) mod tickets;
pub(super) mod worktrees;
