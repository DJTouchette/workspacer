//! The Workspace slice of the published view: the project registry and
//! recency updates.
use std::{collections::VecDeque, sync::Arc};

use crate::requests::{Done, Slot, WorkspaceRequest};
use crate::workspace::file_mentions::FileMatches;
use crate::workspace::files::{FilePreview, Pictures, SaveOutcome};
use crate::workspace::git::{
    BranchChanges, CardDiff, DefaultUpdated, DiffText, Fetched, GitDone, GitLog, GitStatus,
    TurnChanges, Worktree, WorktreeBases, Worktrees,
};
use crate::workspace::pr_merge::Outcome as Merged;
use crate::workspace::pr_review::{Inbox, Submitted};
use crate::workspace::project_groups::Groups;
use crate::workspace::project_links;
use crate::workspace::project_memory::ProjectMemory;
use crate::workspace::projects::Registry;
use crate::workspace::projects::{DirListing, Icons, Inspection, Listing};
use crate::workspace::pull_request_diff::PrDiff;
use crate::workspace::pull_requests::{
    BranchLookup, Details, Detected, Opened, Proposal, ProviderClis, Threads,
};
use crate::workspace::tickets::{AttachmentContent, SavedAttachment, Ticket, TicketList, Trackers};
use crate::workspace::{ticket_proposals, ticket_writes};

#[derive(Clone, Debug, Default)]
pub struct WorkspaceState {
    /// Latest successful snapshot survives replacement/loading of request slots.
    registry: Option<Arc<Registry>>,
    /// `projectGroups.list`.
    pub groups: Slot<Groups, WorkspaceRequest>,
    /// A project save, answered with the refreshed list.
    pub group_save: Slot<Groups, WorkspaceRequest>,
    /// A project removal, answered with the refreshed list.
    pub group_remove: Slot<Groups, WorkspaceRequest>,
    /// Project links and the matrix the Hosts page draws; kept on screen
    /// while a re-read runs.
    pub links: Slot<project_links::Snapshot, WorkspaceRequest>,
    /// A pull request's review threads; its request names the URL.
    pub pr_threads: Slot<Threads, WorkspaceRequest>,
    /// A pull request's reviews, CI and description; its request names it.
    pub pr_details: Slot<Details, WorkspaceRequest>,
    /// A pull request's changed files; its request names it.
    pub pr_diff: Slot<PrDiff, WorkspaceRequest>,
    /// The pull requests to review and the user's own.
    pub pr_inbox: Slot<Inbox, WorkspaceRequest>,
    /// The user's review of one; its request names it.
    pub pr_submit_review: Slot<Submitted, WorkspaceRequest>,
    /// A merge, or the end of a draft; its request names it.
    pub pr_merge: Slot<Merged, WorkspaceRequest>,
    /// A reply, comment or resolution, answered with the refreshed threads.
    pub pr_action: Slot<Threads, WorkspaceRequest>,
    /// `git.status` for Review; its request names the folder.
    pub changes: Slot<GitStatus, WorkspaceRequest>,
    /// `git.fetch` for Review; its request names the folder.
    pub git_fetch: Slot<Fetched, WorkspaceRequest>,
    /// Where a new worktree would start; its request names the folder and
    /// the base asked for.
    pub worktree_bases: Slot<WorktreeBases, WorkspaceRequest>,
    /// A project's worktrees, on the Projects page; its request names it.
    pub worktrees: Slot<Worktrees, WorkspaceRequest>,
    /// The open session's folder; its request names it.
    pub worktree_check: Slot<Worktree, WorkspaceRequest>,
    /// The folder of the session History is about to delete.
    pub worktree_delete_check: Slot<Worktree, WorkspaceRequest>,
    pub worktree_restore: Slot<Done, WorkspaceRequest>,
    pub git_update_default: Slot<DefaultUpdated, WorkspaceRequest>,
    /// `git.branchChanges` for Review; its request names the folder and the
    /// base asked for.
    pub branch_changes: Slot<BranchChanges, WorkspaceRequest>,
    /// A working-tree or branch file's diff, or one commit's patch; its
    /// request says which. The same one read again stays on screen.
    pub diff: Slot<DiffText, WorkspaceRequest>,
    /// Recent commits for Review.
    pub git_log: Slot<GitLog, WorkspaceRequest>,
    /// A stage, unstage, commit, push, pull or discard.
    pub git_action: Slot<GitDone, WorkspaceRequest>,
    /// A finished turn's exact line counts.
    pub turn_changes: Slot<TurnChanges, WorkspaceRequest>,
    /// An HTML card's before/after text.
    pub card_diff: Slot<CardDiff, WorkspaceRequest>,
    /// Whether a folder exists on the hub and what git says; its request
    /// names the folder, and a re-check of it keeps the answer up.
    pub inspect: Slot<Inspection, WorkspaceRequest>,
    /// One level of the hub's filesystem, for choosing a remote folder.
    pub browse: Slot<Listing, WorkspaceRequest>,
    /// Downloaded project icons; its request names the files.
    pub icons: Slot<Icons, WorkspaceRequest>,
    /// One directory of a file explorer; its request names it.
    pub file_tree: Slot<DirListing, WorkspaceRequest>,
    /// A text search of a project's files; its request names the folder and
    /// what was looked for.
    pub project_search: Slot<crate::workspace::search::Matches, WorkspaceRequest>,
    /// The open pull request for a folder's branch.
    pub pr_branch: Slot<BranchLookup, WorkspaceRequest>,
    /// The open pull request for the reviewed folder's branch, as Review
    /// asks it (apart from the Pull request page's `pr_branch`).
    pub review_pr_branch: Slot<BranchLookup, WorkspaceRequest>,
    /// A proposed title and description for the reviewed branch.
    pub pr_draft: Slot<Proposal, WorkspaceRequest>,
    /// The same, written by the hub's model because the user asked.
    pub pr_write: Slot<Proposal, WorkspaceRequest>,
    /// A pull request opened (or found open) from Review.
    pub pr_create: Slot<Opened, WorkspaceRequest>,
    /// The pull request provider a folder resolves to.
    pub pr_detect: Slot<Detected, WorkspaceRequest>,
    /// Whether `gh` and `az` are installed and signed in on the hub.
    pub pr_providers: Slot<ProviderClis, WorkspaceRequest>,
    /// How the hub reaches the issue tracker.
    pub ticket_providers: Slot<Trackers, WorkspaceRequest>,
    /// The last test of the user's GitLab and Gitea servers.
    pub git_servers: Slot<Trackers, WorkspaceRequest>,
    /// The notes agents share, about the user and each project.
    pub project_memory: Slot<ProjectMemory, WorkspaceRequest>,
    /// A note's deletion, answered with the refreshed list.
    pub note_forget: Slot<ProjectMemory, WorkspaceRequest>,
    /// The `#` menu's pull requests; its request names the folder and query.
    pub pr_search: Slot<crate::workspace::references::PrMatches, WorkspaceRequest>,
    /// The `@` menu's files, and the palette's; the request names the folder
    /// and query.
    pub file_mentions: Slot<FileMatches, WorkspaceRequest>,
    pub file_search: Slot<FileMatches, WorkspaceRequest>,
    /// The `#` menu's tickets; its request names the query.
    pub ticket_search: Slot<TicketList, WorkspaceRequest>,
    /// Open tickets assigned to the user.
    pub tickets_mine: Slot<TicketList, WorkspaceRequest>,
    /// One ticket's details; its request names the key.
    pub ticket: Slot<Ticket, WorkspaceRequest>,
    /// The moves a ticket's workflow offers; its request names the key.
    pub ticket_moves: Slot<ticket_writes::Moves, WorkspaceRequest>,
    /// The projects a ticket can be created in, and what the chosen one takes.
    pub ticket_projects: Slot<ticket_writes::Projects, WorkspaceRequest>,
    pub ticket_types: Slot<ticket_writes::IssueTypes, WorkspaceRequest>,
    pub ticket_form: Slot<ticket_writes::CreateForm, WorkspaceRequest>,
    /// The last change made from the Tickets page, and the last one a
    /// session's launch made.
    pub ticket_write: Slot<ticket_writes::Outcome, WorkspaceRequest>,
    pub ticket_launch_write: Slot<ticket_writes::Outcome, WorkspaceRequest>,
    /// What agents propose to change; the last list stays while it is read
    /// again.
    pub ticket_proposals: Slot<ticket_proposals::Proposals, WorkspaceRequest>,
    /// The user's last decision about one, answered with it as it then is.
    pub ticket_decision: Slot<ticket_proposals::Proposal, WorkspaceRequest>,
    /// The fields of the proposal being edited.
    pub ticket_proposal_form: Slot<ticket_writes::CreateForm, WorkspaceRequest>,
    /// An attachment prepared to show; its request names it.
    pub ticket_attachment: Slot<AttachmentContent, WorkspaceRequest>,
    /// An attachment saved to the downloads folder (`{path}`).
    pub ticket_attachment_save: Slot<SavedAttachment, WorkspaceRequest>,
    /// A chat-linked file for the viewer; its request names it.
    pub file_preview: Slot<FilePreview, WorkspaceRequest>,
    /// An editor save; its request names the file.
    pub file_save: Slot<SaveOutcome, WorkspaceRequest>,
    /// A previewed document's pictures.
    pub document_images: Slot<Pictures, WorkspaceRequest>,
    /// A read of the shared project registry (`config.get`), as the
    /// snapshot it answered; [`Self::registry`] keeps the newest of all.
    pub projects: Slot<Registry, WorkspaceRequest>,
    /// A pin, rename, removal or identity change; its request names it.
    pub project_save: Slot<Registry, WorkspaceRequest>,
    /// A launch's recency touch (each one also leaves a
    /// [`ProjectTouchReceipt`]).
    pub project_touch: Slot<Registry, WorkspaceRequest>,
    /// A project link saved or removed, answered with the hub's links.
    pub link_action: Slot<project_links::SavedLinks, WorkspaceRequest>,
    /// Status only: a pull request (un)link lands on the session row's
    /// `pullRequest` through the next snapshot.
    pub pr_link: Slot<Done, WorkspaceRequest>,
    /// Status only: an attached reference lands on the session row's
    /// `references` through the next snapshot.
    pub reference_attach: Slot<Done, WorkspaceRequest>,
    pub reference_detach: Slot<Done, WorkspaceRequest>,
    pub reference_notify: Slot<Done, WorkspaceRequest>,
    /// Last 128 completed touches; pending touches are never evicted or coalesced.
    pub touch_receipts: VecDeque<ProjectTouchReceipt>,
}

crate::typed_slots!(WorkspaceState {
    "project-groups" => groups,
    "project-group-save" => group_save,
    "project-group-remove" => group_remove,
    "project-links" => links,
    "pr-threads" => pr_threads,
    "pr-details" => pr_details,
    "pr-diff" => pr_diff,
    "pr-inbox" => pr_inbox,
    "pr-submit-review" => pr_submit_review,
    "pr-merge" => pr_merge,
    "pr-action" => pr_action,
    "changes" => changes,
    "git-fetch" => git_fetch,
    "worktree-bases" => worktree_bases,
    "worktrees" => worktrees,
    "worktree-check" => worktree_check,
    "worktree-delete-check" => worktree_delete_check,
    "worktree-restore" => worktree_restore,
    "git-update-default" => git_update_default,
    "branch-changes" => branch_changes,
    "diff" => diff,
    "git-log" => git_log,
    "git-action" => git_action,
    "turn-changes" => turn_changes,
    "card-diff" => card_diff,
    "project-inspect" => inspect,
    "project-browse" => browse,
    "project-icons" => icons,
    "file-tree" => file_tree,
    "project-search" => project_search,
    "pr-branch" => pr_branch,
    "review-pr-branch" => review_pr_branch,
    "pr-draft" => pr_draft,
    "pr-write" => pr_write,
    "pr-create" => pr_create,
    "pr-detect" => pr_detect,
    "pr-providers" => pr_providers,
    "ticket-providers" => ticket_providers,
    "git-servers" => git_servers,
    "project-memory" => project_memory,
    "project-memory-forget" => note_forget,
    "pr-search" => pr_search,
    "file-mentions" => file_mentions,
    "file-search" => file_search,
    "ticket-search" => ticket_search,
    "tickets-mine" => tickets_mine,
    "ticket" => ticket,
    "ticket-moves" => ticket_moves,
    "ticket-projects" => ticket_projects,
    "ticket-types" => ticket_types,
    "ticket-form" => ticket_form,
    "ticket-write" => ticket_write,
    "ticket-launch-write" => ticket_launch_write,
    "ticket-proposals" => ticket_proposals,
    "ticket-decision" => ticket_decision,
    "ticket-proposal-form" => ticket_proposal_form,
    "ticket-attachment" => ticket_attachment,
    "ticket-attachment-save" => ticket_attachment_save,
    "file-preview" => file_preview,
    "file-save" => file_save,
    "document-images" => document_images,
    "projects" => projects,
    "project-save" => project_save,
    "project-touch" => project_touch,
    "link-action" => link_action,
    "pr-link" => pr_link,
    "reference-attach" => reference_attach,
    "reference-detach" => reference_detach,
    "reference-notify" => reference_notify,
});

impl WorkspaceState {
    /// The newest registry snapshot any read or write returned.
    pub fn registry(&self) -> Option<&Arc<Registry>> {
        self.registry.as_ref()
    }

    /// The newest notes the hub returned, from a read or a deletion.
    pub fn memory(&self) -> Option<&ProjectMemory> {
        [&self.project_memory, &self.note_forget]
            .into_iter()
            .filter_map(|slot| Some((slot.number, slot.ready()?)))
            .max_by_key(|(number, _)| *number)
            .map(|(_, memory)| memory)
    }

    /// The newest project list the hub returned, from a read or from a
    /// write (which answers with the refreshed list).
    pub fn project_groups(&self) -> Option<&Groups> {
        [&self.groups, &self.group_save, &self.group_remove]
            .into_iter()
            .filter_map(|slot| Some((slot.number, slot.ready()?)))
            .max_by_key(|(number, _)| *number)
            .map(|(_, groups)| groups)
    }

    /// Hold `registry` if it is newer (by revision) than the one held;
    /// returns whether it was.
    pub fn adopt_registry(&mut self, registry: Registry) -> bool {
        if registry.revision <= self.registry.as_ref().map_or(0, |r| r.revision) {
            return false;
        }
        self.registry = Some(Arc::new(registry));
        true
    }
}

/// Recent completed recency updates, including failures, attributed to the
/// accepted launch's project and timestamp (not a later request in the slot).
#[derive(Clone, Debug)]
pub struct ProjectTouchReceipt {
    pub number: u64,
    pub path: String,
    pub at: i64,
    pub error: Option<String>,
}
