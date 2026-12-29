//! The palette's Files: files of the selected session's folder (else of the
//! project the sidebar is filtered to) by name, opened in the file viewer.
use super::*;
use wks_native::{
    conversation::links::{self, FileKind, FileTarget},
    workspace::file_mentions::split,
};

impl Workspace {
    /// The folder whose files the palette finds. None for a linked machine's
    /// session: its files cannot be opened here.
    pub(super) fn omni_files_cwd(&self) -> Option<String> {
        if !self.view.shell.connected || !self.view.may_call(methods::SEARCH_FILES) {
            return None;
        }
        if self.selected_remote() {
            return None;
        }
        match self.selected_session() {
            Some(session) => Some(session.cwd.to_string()),
            None => self.filter_folder(),
        }
        .filter(|cwd| !cwd.is_empty())
    }

    /// Whether to look for a file: there is a folder, and `query` is no
    /// ticket's or pull request's number.
    pub(super) fn omni_files_ready(&self, query: &str) -> bool {
        !query.trim().is_empty()
            && !query.trim_start().starts_with('#')
            && self.omni_files_cwd().is_some()
    }

    pub(super) fn search_omni_files(&mut self, query: &str, cx: &mut Context<Self>) {
        if self.omni_files_ready(query)
            && let Some(cwd) = self.omni_files_cwd()
        {
            self.request(
                WorkspaceRequest::FileSearch {
                    host: None,
                    cwd,
                    query: query.trim().to_owned(),
                    palette: true,
                },
                cx,
            );
        }
    }

    /// The files found for `query`, in the hub's order.
    pub(super) fn omni_files(&self, query: &str) -> Vec<OmniItem> {
        let Some(folder) = self.omni_files_cwd() else {
            return Vec::new();
        };
        let slot = &self.view.workspace.file_search;
        let current = matches!(&slot.request,
            Some(WorkspaceRequest::FileSearch { cwd, query: asked, .. })
                if *cwd == folder && asked == query);
        let Some(found) = slot.ready().filter(|_| current) else {
            return Vec::new();
        };
        found
            .paths
            .iter()
            .take(FILTERED_CAP)
            .filter_map(|path| {
                let (parent, name) = split(path);
                Some(OmniItem {
                    id: format!("file-{path}"),
                    section: OmniSection::Files,
                    title: name.into(),
                    subtitle: parent.into(),
                    badge: String::new(),
                    key_prefix: String::new(),
                    icon: OmniIcon::Name(IconName::File),
                    action: OmniAction::OpenFile(links::join_within(&folder, path)?),
                    rank: 1,
                })
            })
            .collect()
    }

    /// The footer's list of what a query searches.
    pub(super) fn omni_scopes(&self) -> String {
        let mut scopes = vec!["Sessions"];
        if self.omni_files_cwd().is_some() {
            scopes.push("Files");
        }
        if self.omni_tickets_ready() {
            scopes.push("Tickets");
        }
        scopes.extend(["PRs", "Projects", "Commands"]);
        scopes.join(" · ")
    }

    pub(super) fn open_omni_file(
        &mut self,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Off the composer, so the file takes the keyboard when it arrives.
        window.focus(&self.focus);
        let owner = self.view.sessions.selected.clone().unwrap_or_default();
        let kind = if links::image(&path) {
            FileKind::Image
        } else {
            FileKind::Text
        };
        let target = FileTarget {
            path,
            line: None,
            column: None,
            kind,
        };
        if let Err(message) = self.request_preview(owner.as_str(), target, cx) {
            self.extras.notice = message;
        }
    }
}
