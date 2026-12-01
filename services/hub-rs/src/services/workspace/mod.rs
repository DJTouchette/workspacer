//! Workspace: the code sessions work on.
//!
//! Owns **Projects** and **Project groups**, files and file watches, git,
//! **worktrees** (allocation and artifact cleanup), **pull requests** and their
//! session links, search, and the prompt/skill **library**. Project links
//! still live in `scheduling::work_queue` (see that context's doc).
//!
//! Bus namespaces: `projects.*`, `projectGroups.*`, `projectLinks.*`, `fs.*`,
//! `files.*`, `git.*`, `worktrees.*`, `pr.*`, `library.*`, `search.*`.
pub mod files;
pub mod filewatch;
pub mod git;
pub mod library;
pub(crate) mod library_watch;
pub mod project_groups;
pub mod pull_requests;
pub mod search;
pub mod worktrees;
