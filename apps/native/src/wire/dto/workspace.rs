//! Workspace payloads: the project registry snapshot, parsed into
//! [`crate::workspace::projects::Registry`].
use serde::Deserialize;
use serde_json::Value;

use super::decode::{lenient, object};

use crate::requests::Reply;
use crate::workspace::files::{FilePreview, Picture, Pictures, SaveOutcome};
use crate::workspace::git::{
    AgainstDefault, BaseChoice, BranchBase, BranchChanges, BranchFile, CardDiff, Commit, Conflict,
    DefaultUpdated, DiffText, Fetched, GitDone, GitLog, GitStatus, Numstat, StartsFrom, StatusFile,
    TurnChanges, Worktree, WorktreeBases, Worktrees,
};
use crate::workspace::project_commands;
use crate::workspace::project_groups::{self, Groups};
use crate::workspace::project_links;
use crate::workspace::projects::{DirEntry, DirListing, Icons, Inspection, Listing};
use crate::workspace::projects::{
    GitSettings, IDENTITY_ONLY, Registry, RegistryEntry, parse_color, setup_commands,
};
use crate::workspace::pull_request_diff::PrDiff;
use crate::workspace::pull_requests::{
    BranchLookup, Details as PrDetails, Detected, Link as PrLink, Opened, Proposal, ProviderCli,
    ProviderClis, Threads,
};

/// `memory.list` (or a deletion's refreshed list); no answer without a
/// `projects` array.
impl Reply for crate::workspace::project_memory::ProjectMemory {
    fn parse(reply: &Value) -> Option<Self> {
        Self::deserialize(reply).ok()
    }
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .collect()
}

/// A registry snapshot (`Request::Projects` and the project writes answer
/// one; see [`crate::workspace::projects::registry`]): `{revision, projects:
/// {key: entry}, favourites, recent, configured, worktreeRoot}`. Anything
/// missing reads as empty.
pub fn registry(snapshot: &Value) -> Registry {
    let text = |entry: &Value, field: &str| {
        entry[field]
            .as_str()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    Registry {
        revision: snapshot["revision"].as_u64().unwrap_or(0),
        projects: snapshot["projects"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(key, entry)| {
                (
                    key.clone(),
                    RegistryEntry {
                        label: text(entry, "label"),
                        color: parse_color(&entry["color"]),
                        icon: entry["icon"].as_str().map(Into::into),
                        favicon: text(entry, "favicon"),
                        icon_file: text(entry, "iconFile"),
                        favourite: entry["favourite"].as_bool(),
                        last_opened: entry["lastOpened"].as_f64().map(|ms| ms as i64),
                        git: GitSettings::parse(&entry["git"]),
                        setup: setup_commands(entry),
                        configured: entry
                            .as_object()
                            .is_none_or(|m| m.keys().any(|k| !IDENTITY_ONLY.contains(&k.as_str()))),
                    },
                )
            })
            .collect(),
        favourites: strings(&snapshot["favourites"]),
        recent: strings(&snapshot["recent"]),
        configured: strings(&snapshot["configured"]),
        commands: snapshot["commands"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(dir, entry)| (dir.clone(), project_commands::parse(entry)))
            .filter(|(_, saved)| *saved != Default::default())
            .collect(),
        worktree_root: snapshot["worktreeRoot"].as_str().unwrap_or("").to_owned(),
    }
}

/// `projectGroups.list` (or a save/remove's refreshed list); no answer
/// without a `groups` array.
/// A registry read or write: the snapshot it answered.
impl Reply for Registry {
    fn parse(reply: &Value) -> Option<Self> {
        Some(registry(reply))
    }
}

/// A link change: the hub's links after it; no answer without a `links`
/// array.
impl Reply for project_links::SavedLinks {
    fn parse(reply: &Value) -> Option<Self> {
        project_links::parse_links(reply).map(Self)
    }
}

impl Reply for Groups {
    fn parse(reply: &Value) -> Option<Self> {
        project_groups::parse(reply)
    }
}

/// Project links and their matrix; no answer unless an object.
impl Reply for project_links::Snapshot {
    fn parse(reply: &Value) -> Option<Self> {
        reply
            .is_object()
            .then(|| project_links::Snapshot::parse(reply))
    }
}

/// `pr.get`; no answer without an address.
impl Reply for PrDetails {
    fn parse(reply: &Value) -> Option<Self> {
        PrDetails::parse(reply)
    }
}

/// `pr.diff`; no answer without its files.
impl Reply for PrDiff {
    fn parse(reply: &Value) -> Option<Self> {
        PrDiff::parse(reply)
    }
}

/// `pr.threads` (or an action's refreshed threads); no answer for `null`.
impl Reply for Threads {
    fn parse(reply: &Value) -> Option<Self> {
        (!reply.is_null()).then(|| Threads::parse(reply))
    }
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

/// `git.status`; no answer unless an object.
impl Reply for GitStatus {
    fn parse(reply: &Value) -> Option<Self> {
        reply.as_object()?;
        Some(GitStatus {
            root: text(&reply["root"]).filter(|r| !r.is_empty()),
            branch: text(&reply["branch"]),
            upstream: text(&reply["upstream"]),
            ahead: reply["ahead"].as_u64().unwrap_or(0),
            behind: reply["behind"].as_u64().unwrap_or(0),
            head: text(&reply["head"]).filter(|h| !h.is_empty()),
            base: text(&reply["base"]["name"]).map(|name| AgainstDefault {
                name,
                remote: text(&reply["base"]["remote"]).unwrap_or_default(),
                behind: reply["base"]["behind"].as_u64().unwrap_or(0),
            }),
            files: reply["files"]
                .as_array()
                .into_iter()
                .flatten()
                .take(5000)
                .filter_map(|file| {
                    Some(StatusFile {
                        path: text(&file["path"])?,
                        old_path: text(&file["orig_path"]).filter(|p| !p.is_empty()),
                        staged: text(&file["staged"]).unwrap_or_else(|| " ".into()),
                        unstaged: text(&file["unstaged"]).unwrap_or_else(|| " ".into()),
                        conflict: match file["conflict"].as_str() {
                            Some("markers") => Some(Conflict::Markers),
                            Some("undecided") => Some(Conflict::Undecided),
                            Some("resolved") => Some(Conflict::Resolved),
                            _ => None,
                        },
                    })
                })
                .collect(),
        })
    }
}

/// `git.fetch`; no answer unless an object.
impl Reply for Fetched {
    fn parse(reply: &Value) -> Option<Self> {
        reply.as_object()?;
        Some(Fetched {
            remote: text(&reply["remote"]),
            error: text(&reply["error"]),
        })
    }
}

/// A worktree's start: `{name?, commit, note?}`; none without a commit.
pub fn starts_from(value: &Value) -> Option<StartsFrom> {
    let named = |key: &str| text(&value[key]).filter(|t| !t.is_empty());
    Some(StartsFrom {
        commit: named("commit")?,
        name: named("name"),
        note: named("note"),
    })
}

/// `worktrees.bases`; no answer unless an object.
impl Reply for WorktreeBases {
    fn parse(reply: &Value) -> Option<Self> {
        reply.as_object()?;
        Some(WorktreeBases {
            start: starts_from(&reply["start"]),
            problem: text(&reply["problem"]),
            branch: text(&reply["branch"]),
            branches: reply["branches"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(text)
                .collect(),
        })
    }
}

fn worktree(value: &Value) -> Worktree {
    Worktree {
        path: text(&value["path"]).unwrap_or_default(),
        branch: text(&value["branch"]).filter(|b| !b.is_empty()),
        main: value["main"] == true,
        exists: value["exists"] == true,
        project: value["project"] == true,
        changes: value["changes"].as_u64().unwrap_or(0),
        ahead: value["ahead"].as_u64(),
        unpushed: value["unpushed"].as_u64(),
        merged: value["merged"] == true,
        error: text(&value["error"]),
    }
}

/// `worktrees.check`; no answer without the folder it is about.
impl Reply for Worktree {
    fn parse(reply: &Value) -> Option<Self> {
        Some(worktree(reply)).filter(|w| !w.path.is_empty())
    }
}

/// `worktrees.list`; no answer without its rows.
impl Reply for Worktrees {
    fn parse(reply: &Value) -> Option<Self> {
        let rows = |key: &str| -> Vec<Worktree> {
            let list = reply[key].as_array().into_iter().flatten();
            list.map(worktree).collect()
        };
        reply["worktrees"].as_array()?;
        Some(Worktrees {
            worktrees: rows("worktrees"),
            more: reply["more"].as_u64().unwrap_or(0),
            branches: rows("branches"),
        })
    }
}

/// `git.updateDefault`; no answer without the branch.
impl Reply for DefaultUpdated {
    fn parse(reply: &Value) -> Option<Self> {
        Some(DefaultUpdated {
            branch: text(&reply["branch"])?,
            remote: text(&reply["remote"]).unwrap_or_default(),
            commits: reply["commits"].as_u64().unwrap_or(0),
        })
    }
}

/// `git.branchChanges`; no answer unless an object.
impl Reply for BranchChanges {
    fn parse(reply: &Value) -> Option<Self> {
        reply.as_object()?;
        let named = |value: &Value, key: &str| text(&value[key]).filter(|t| !t.is_empty());
        let list = |key: &str| reply[key].as_array().into_iter().flatten();
        Some(BranchChanges {
            root: text(&reply["root"]).unwrap_or_default(),
            branch: named(reply, "branch"),
            base: named(&reply["base"], "commit").map(|commit| BranchBase {
                name: named(&reply["base"], "name"),
                reference: named(&reply["base"], "ref"),
                commit,
                ahead: reply["base"]["ahead"].as_u64().unwrap_or(0),
            }),
            bases: list("bases")
                .filter_map(|base| {
                    Some(BaseChoice {
                        name: named(base, "name"),
                        reference: named(base, "ref"),
                        commit: named(base, "commit")?,
                        ahead: base["ahead"].as_u64().unwrap_or(0),
                    })
                })
                .collect(),
            files: list("files")
                .take(5000)
                .filter_map(|file| {
                    Some(BranchFile {
                        path: named(file, "path")?,
                        old_path: named(file, "oldPath"),
                        letter: named(file, "status")
                            .and_then(|s| s.chars().next())
                            .unwrap_or('M'),
                        added: file["added"].as_u64(),
                        deleted: file["deleted"].as_u64(),
                        uncommitted: file["uncommitted"] == true,
                        untracked: file["untracked"] == true,
                    })
                })
                .collect(),
            truncated: reply["truncated"] == true,
            problem: named(reply, "problem"),
        })
    }
}

/// `git.diff` / `git.commitDiff` / `git.branchDiff`: `{diff, truncated?}`
/// (missing reads as empty).
impl Reply for DiffText {
    fn parse(reply: &Value) -> Option<Self> {
        Some(DiffText {
            text: text(&reply["diff"]).unwrap_or_default(),
            truncated: reply["truncated"] == true,
        })
    }
}

/// `git.log`: `{commits}`; a commit without a hash is skipped.
impl Reply for GitLog {
    fn parse(reply: &Value) -> Option<Self> {
        Some(GitLog(
            reply["commits"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|c| {
                    Some(Commit {
                        hash: text(&c["hash"])?,
                        subject: text(&c["subject"]).unwrap_or_default(),
                        authored_at: c["authoredAt"].as_i64().unwrap_or(0),
                    })
                })
                .collect(),
        ))
    }
}

/// `{status, staged, unstaged}` (see `WorkspaceRequest::TurnChanges`).
impl Reply for TurnChanges {
    fn parse(reply: &Value) -> Option<Self> {
        let column = |mode: &str| {
            reply[mode]["files"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|entry| {
                    Some(Numstat {
                        path: text(&entry["path"])?,
                        added: entry["added"].as_u64(),
                        deleted: entry["deleted"].as_u64(),
                    })
                })
                .collect()
        };
        Some(TurnChanges {
            staged: column("staged"),
            unstaged: column("unstaged"),
        })
    }
}

/// `ui.htmlCardDiff`: `{before, after}`.
impl Reply for CardDiff {
    fn parse(reply: &Value) -> Option<Self> {
        Some(CardDiff {
            before: text(&reply["before"]).unwrap_or_default(),
            after: text(&reply["after"]).unwrap_or_default(),
        })
    }
}

/// `pr.forBranch`.
impl Reply for BranchLookup {
    fn parse(reply: &Value) -> Option<Self> {
        Some(BranchLookup {
            pull_request: PrLink::parse(&reply["pullRequest"]),
            branch: text(&reply["detected"]["branch"]),
            problem: text(&reply["detected"]["problem"]),
        })
    }
}

/// `pr.draft`: no answer unless an object.
impl Reply for Proposal {
    fn parse(reply: &Value) -> Option<Self> {
        reply.as_object()?;
        Some(Proposal {
            branch: text(&reply["branch"]),
            base: text(&reply["base"]),
            default_branch: text(&reply["defaultBranch"]),
            remote: text(&reply["remote"]),
            ahead: reply["ahead"].as_u64().unwrap_or(0),
            problem: text(&reply["problem"]),
            title: text(&reply["title"]).unwrap_or_default(),
            body: reply["body"].as_str().unwrap_or_default().to_owned(),
            model_error: text(&reply["modelError"]),
        })
    }
}

/// A git write: any answer is done; a push may name its new upstream.
impl Reply for GitDone {
    fn parse(reply: &Value) -> Option<Self> {
        Some(GitDone {
            tracking: text(&reply["tracking"]),
            skipped: reply["skipped"].as_array().map_or(0, Vec::len),
            undo: text(&reply["undo"]),
        })
    }
}

/// `pr.create`: no answer without the pull request's URL.
impl Reply for Opened {
    fn parse(reply: &Value) -> Option<Self> {
        let mut pull_request =
            PrLink::parse(&reply["pullRequest"]).or_else(|| PrLink::parse(reply))?;
        if pull_request.number == 0 {
            pull_request.number = reply["number"].as_u64().unwrap_or_default();
        }
        Some(Opened {
            created: reply["created"] == true,
            pull_request,
            pushed: reply["pushed"] == true,
            push_error: text(&reply["pushError"]),
            link_error: text(&reply["linkError"]),
        })
    }
}

/// `pr.detect`.
impl Reply for Detected {
    fn parse(reply: &Value) -> Option<Self> {
        Some(Detected {
            provider: text(&reply["provider"]),
            repo: text(&reply["repo"]),
            candidates: reply["candidates"].as_array().map_or(0, Vec::len),
            problem: text(&reply["problem"]),
        })
    }
}

/// `pr.providers`; no answer unless an array.
impl Reply for ProviderClis {
    fn parse(reply: &Value) -> Option<Self> {
        Some(ProviderClis(
            reply
                .as_array()?
                .iter()
                .map(|provider| ProviderCli {
                    label: text(&provider["label"]).unwrap_or_default(),
                    cli: text(&provider["cli"]).unwrap_or_default(),
                    available: provider["available"] == true,
                    signed_in: provider["signedIn"] == true,
                })
                .collect(),
        ))
    }
}

/// `WorkspaceRequest::InspectProject`.
impl Reply for Inspection {
    fn parse(reply: &Value) -> Option<Self> {
        crate::workspace::projects::parse_inspection(reply)
    }
}

/// `fs.listDir` for the folder picker.
impl Reply for Listing {
    fn parse(reply: &Value) -> Option<Self> {
        crate::workspace::projects::parse_listing(reply)
    }
}

/// `WorkspaceRequest::ProjectIcons`: `{file: {png} | {error}}`.
impl Reply for Icons {
    fn parse(reply: &Value) -> Option<Self> {
        Some(Icons(
            reply
                .as_object()?
                .iter()
                .map(|(file, icon)| {
                    let png = icon["png"].as_str().and_then(|data| {
                        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, data)
                            .ok()
                    });
                    (file.clone(), png.map(std::sync::Arc::new))
                })
                .collect(),
        ))
    }
}

/// `fs.listEntries` for a file explorer; an entry without a name or path
/// is skipped.
impl Reply for DirListing {
    fn parse(reply: &Value) -> Option<Self> {
        Some(DirListing {
            include_ignored: reply["includeIgnored"] == true,
            entries: reply["entries"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|e| {
                    Some(DirEntry {
                        name: text(&e["name"])?,
                        path: text(&e["path"])?,
                        is_dir: e["isDir"].as_bool().unwrap_or(false),
                        tracked: e["tracked"].as_bool(),
                    })
                })
                .collect(),
        })
    }
}

/// `search.project`: `{results: [{file, path, matches}], truncated}`.
impl Reply for crate::workspace::search::Matches {
    fn parse(reply: &Value) -> Option<Self> {
        Self::read(reply)
    }
}

/// A `{png, width, height}` picture, its PNG decoded.
fn picture(value: &Value) -> Option<Picture> {
    let png = value["png"].as_str()?;
    let png = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, png).ok()?;
    Some(Picture {
        png: std::sync::Arc::new(png),
        width: value["width"].as_u64().unwrap_or(0),
        height: value["height"].as_u64().unwrap_or(0),
    })
}

/// `WorkspaceRequest::FilePreview`: `fs.read`'s `{contents, size}` or the
/// re-encoded image.
impl Reply for FilePreview {
    fn parse(reply: &Value) -> Option<Self> {
        Some(FilePreview {
            contents: text(&reply["contents"]),
            size: reply["size"].as_u64(),
            image: picture(reply),
        })
    }
}

/// `fs.compareWrite`: `{saved, contents}` or `{saved: false, conflict,
/// current | error}`.
impl Reply for SaveOutcome {
    fn parse(reply: &Value) -> Option<Self> {
        Some(if reply["saved"] == true {
            SaveOutcome::Saved(text(&reply["contents"]).unwrap_or_default())
        } else if reply["conflict"] == "changed" {
            SaveOutcome::Changed(text(&reply["current"]).unwrap_or_default())
        } else {
            SaveOutcome::Unreadable(
                text(&reply["error"]).unwrap_or_else(|| "The file could not be read.".into()),
            )
        })
    }
}

/// `WorkspaceRequest::DocumentImages`: `{path: {png, width, height} |
/// {error}}`.
impl Reply for Pictures {
    fn parse(reply: &Value) -> Option<Self> {
        Some(Pictures(
            reply
                .as_object()?
                .iter()
                .map(|(path, value)| (path.clone(), picture(value)))
                .collect(),
        ))
    }
}

/// A file read or write that answers its `contents` (`fs.read`,
/// `fs.compareWrite`), and a guarded write's outcome: `saved` (only an
/// exact boolean counts) and the `conflict` it reports instead.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct FileWrite {
    #[serde(default, deserialize_with = "lenient")]
    pub contents: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub saved: Option<bool>,
    #[serde(default, deserialize_with = "lenient")]
    pub conflict: Option<String>,
}

impl FileWrite {
    pub fn parse(reply: &Value) -> Self {
        object(reply)
    }
}

/// `ui.downloadProjectIcon`: the stored icon `file`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct StoredIcon {
    #[serde(default, deserialize_with = "lenient")]
    pub file: Option<String>,
}

impl StoredIcon {
    pub fn parse(reply: &Value) -> Self {
        object(reply)
    }
}

/// Whether a reply carries the list a view needs (`commits`, `entries`).
pub fn lists(reply: &Value, field: &str) -> bool {
    reply.get(field).is_some_and(Value::is_array)
}

/// `git.status` as a project inspection summarises it: the branch as sent
/// and how many files changed.
pub fn status_summary(status: &Value) -> (Value, usize) {
    #[derive(Default, Deserialize)]
    struct Status {
        #[serde(default)]
        branch: Value,
        #[serde(default, deserialize_with = "lenient")]
        files: Option<Vec<Value>>,
    }
    let status: Status = object(status);
    (status.branch, status.files.map_or(0, |files| files.len()))
}

/// `projectGroups.save`: the saved group's `id`, as sent.
pub fn saved_group_id(reply: &Value) -> Value {
    #[derive(Default, Deserialize)]
    struct Saved {
        #[serde(default)]
        id: Value,
    }
    object::<Saved>(reply).id
}

/// `pr.search`.
impl Reply for crate::workspace::references::PrMatches {
    fn parse(reply: &Value) -> Option<Self> {
        Self::parse(reply)
    }
}

/// `search.files`.
impl Reply for crate::workspace::file_mentions::FileMatches {
    fn parse(reply: &Value) -> Option<Self> {
        Self::parse(reply)
    }
}

/// `tickets.providers`.
impl Reply for crate::workspace::tickets::Trackers {
    fn parse(reply: &Value) -> Option<Self> {
        Self::parse(reply)
    }
}

/// `tickets.mine` / `tickets.search`.
impl Reply for crate::workspace::tickets::TicketList {
    fn parse(reply: &Value) -> Option<Self> {
        Self::parse(reply)
    }
}

/// `tickets.get`.
impl Reply for crate::workspace::tickets::Ticket {
    fn parse(reply: &Value) -> Option<Self> {
        Self::parse(reply)
    }
}

/// `tickets.transitions`.
impl Reply for crate::workspace::ticket_writes::Moves {
    fn parse(reply: &Value) -> Option<Self> {
        Self::parse(reply)
    }
}

/// `tickets.projects`.
impl Reply for crate::workspace::ticket_writes::Projects {
    fn parse(reply: &Value) -> Option<Self> {
        Self::parse(reply)
    }
}

/// `tickets.issueTypes`.
impl Reply for crate::workspace::ticket_writes::IssueTypes {
    fn parse(reply: &Value) -> Option<Self> {
        Self::parse(reply)
    }
}

/// `tickets.createFields`.
impl Reply for crate::workspace::ticket_writes::CreateForm {
    fn parse(reply: &Value) -> Option<Self> {
        Self::parse(reply)
    }
}

/// `tickets.comment`, `tickets.transition` and `tickets.create`.
impl Reply for crate::workspace::ticket_writes::Outcome {
    fn parse(reply: &Value) -> Option<Self> {
        Self::parse(reply)
    }
}

/// `tickets.proposals`.
impl Reply for crate::workspace::ticket_proposals::Proposals {
    fn parse(reply: &Value) -> Option<Self> {
        Self::parse(reply)
    }
}

/// `tickets.editProposal`, `tickets.approveProposal`,
/// `tickets.rejectProposal` and `tickets.resolveProposal`.
impl Reply for crate::workspace::ticket_proposals::Proposal {
    fn parse(reply: &Value) -> Option<Self> {
        Self::parse(reply)
    }
}

/// `tickets.attachment`, prepared by `tickets::prepare`.
impl Reply for crate::workspace::tickets::AttachmentContent {
    fn parse(reply: &Value) -> Option<Self> {
        Self::parse(reply)
    }
}

/// A saved attachment's `{path}`.
impl Reply for crate::workspace::tickets::SavedAttachment {
    fn parse(reply: &Value) -> Option<Self> {
        Self::parse(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_rename_and_a_cut_patch_are_read() {
        let status = GitStatus::parse(&json!({"branch": "main", "files": [
            {"path": "new.rs", "orig_path": "old.rs", "staged": "R", "unstaged": " "},
            {"path": "a.rs", "staged": " ", "unstaged": "M"}]}))
        .unwrap();
        assert_eq!(status.files[0].old_path.as_deref(), Some("old.rs"));
        assert_eq!(status.files[1].old_path, None);
        let cut = |reply| DiffText::parse(&reply).unwrap().truncated;
        assert!(cut(json!({"diff": "+a", "truncated": true})));
        assert!(!cut(json!({"diff": "+a"})));
    }
}
