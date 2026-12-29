//! The New Agent screen's project chooser: the hub's shared registry, this
//! device's older bookmarks and the fleet's directories as one list, plus a
//! summary of the chosen project and a hub-side folder browser.
use super::*;
use gpui_component::input::{MoveDown, MoveUp};
use wks_native::requests::WorkspaceRequest;
use wks_native::sessions::terminal::SavedRun;
use wks_native::workspace::project_commands::{self, ProjectCommand};
use wks_native::workspace::projects::{
    self, GitSettings, Identity, Inspection, KnownProject, Patch, ProjectMark, Source,
};

/// Rows the picker offers, in keyboard order.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::ui) enum PickRow {
    /// The query is an absolute path that is not already a project.
    Typed(String),
    /// The chosen folder, when it is not one of the listed projects, so
    /// reopening the list never hides what is selected.
    Current(String),
    Project(Box<KnownProject>),
}

impl PickRow {
    fn path(&self) -> &str {
        match self {
            Self::Typed(path) | Self::Current(path) => path,
            Self::Project(project) => project.path.as_str(),
        }
    }
}

/// Holds what it was built from, so an `Arc` it names cannot be freed and
/// its address reused by a different list.
struct KnownKey {
    registry: Option<Arc<projects::Registry>>,
    sessions: Arc<Vec<Session>>,
    bookmarks: Vec<String>,
}

impl KnownKey {
    fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.sessions, &other.sessions)
            && match (&self.registry, &other.registry) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
            && self.bookmarks == other.bookmarks
    }
}

#[derive(Default)]
pub(in crate::ui) struct ProjectUi {
    /// The working directory the next launch uses. Empty = not chosen yet.
    pub cwd: String,
    pub picker_open: bool,
    pub cursor: usize,
    /// The newest registry the hub returned, from a read or a verified write.
    pub registry: Option<Arc<projects::Registry>>,
    /// `known_projects` for the registry, session list and bookmarks it was
    /// built from (by pointer): views ask for it per publish and per row.
    known: std::cell::RefCell<Option<(KnownKey, Arc<Vec<KnownProject>>)>>,
    pub registry_revision: u64,
    /// The hub's config changes this registry was read after.
    pub config_changes: u64,
    pub read_receipt: u64,
    pub registry_error: Option<String>,
    pub save_receipt: u64,
    /// Outcome of the user's last pin/forget, shown beside the list.
    pub notice: String,
    /// A path the hub refused to pin, offered as a device-only bookmark.
    pub fallback: Option<String>,
    /// The hub folder browser replaces the list while open.
    pub browsing: bool,
    /// Name/icon editing for one project on the Projects screen.
    pub editor: Option<IdentityEditor>,
    /// Downloaded icons by `iconFile`: `None` = unavailable (keeps the
    /// emoji/initials mark); absent = not read yet.
    pub icons: HashMap<String, Option<Arc<gpui::Image>>>,
    pub icon_receipt: u64,
}

/// The project identity form: the registry's own fields, prefilled from the
/// hub's current entry so saving never drops what another client set.
pub(in crate::ui) struct IdentityEditor {
    pub path: String,
    pub base: Identity,
    pub name: Entity<InputState>,
    pub icon: Entity<InputState>,
    pub favicon: Entity<InputState>,
    /// The project's git settings as the hub has them, and the choice made.
    pub git_base: GitSettings,
    pub git_provider: String,
    pub remote: Entity<InputState>,
    /// The commands a new worktree is set up with, one per line; `None` when
    /// the hub has one of several lines, which such a field would break up.
    pub setup: Option<Entity<InputState>>,
    pub setup_base: Vec<String>,
    /// The commands run with a button; `None` when the hub holds some these
    /// fields cannot show whole ([`project_commands::Saved::odd`]).
    pub commands: Option<Vec<CommandRow>>,
    pub commands_base: Vec<ProjectCommand>,
}

/// One saved command in the form.
pub(in crate::ui) struct CommandRow {
    pub name: Entity<InputState>,
    pub command: Entity<InputState>,
}

impl CommandRow {
    fn new(saved: &ProjectCommand, window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let mut field = |text: &str, placeholder: &'static str| {
            let text = text.to_owned();
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(text)
            })
        };
        Self {
            name: field(&saved.name, "dev"),
            command: field(&saved.command, "npm run dev"),
        }
    }

    fn typed(&self, cx: &App) -> ProjectCommand {
        ProjectCommand::new(
            self.name.read(cx).value().trim(),
            self.command.read(cx).value().trim(),
        )
    }
}

/// Picker rows are this tall; the list shows at most this many before it
/// scrolls, so the rest of the form stays in view.
const ROW_HEIGHT: f32 = 52.;
const VISIBLE_ROWS: usize = 5;

/// `main`, or `main · 3 behind` when its upstream has moved on.
fn on_branch(branch: String, behind: u64) -> String {
    match behind {
        0 => branch,
        n => format!("{branch} · {n} behind"),
    }
}

impl Workspace {
    pub(in crate::ui) fn pick_folder(
        &mut self,
        bookmark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.extras.local_paths {
            return;
        }
        let pick = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose project folder".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = pick.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.first() {
                            let path = path.to_string_lossy().into_owned();
                            if bookmark {
                                this.project_path
                                    .update(cx, |input, cx| input.set_value(path, window, cx));
                            } else {
                                this.select_project(&path, window, cx);
                            }
                        }
                    }
                    Ok(Ok(None)) => {}
                    _ if !bookmark && this.new_session => {
                        // The hub is on this machine, so its listing is the
                        // same filesystem the system dialog would have shown.
                        this.projects.notice =
                            "The system folder picker is unavailable; browsing folders on the hub instead.".into();
                        let start = this.projects.cwd.clone();
                        this.browse_to(start, cx);
                    }
                    _ => {
                        this.extras.notice =
                            "Could not open the folder picker. You can enter the path instead."
                                .into()
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Arrow keys move through the project list while its search field has
    /// focus, unless the folder browser is showing.
    fn searching_projects(&self, window: &Window, cx: &App) -> bool {
        self.project_query
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
            && !self.projects.browsing
    }

    pub(in crate::ui) fn known_projects(&self) -> Vec<KnownProject> {
        Vec::clone(&self.known_projects_shared())
    }

    /// The project folder behind `path`; a worktree checkout stands for its
    /// repository. `None` when that cannot be told.
    pub(in crate::ui) fn repository_of(&self, path: &str) -> Option<String> {
        projects::repository_of(path, &self.known_projects_shared(), self.worktree_root())
    }

    /// The project folder of the open conversation. None for the
    /// assistant's: it works in a folder of its own that is no project.
    pub(in crate::ui) fn selected_project(&self) -> Option<String> {
        self.project_of_session(self.session_on_screen()?)
    }

    /// The project folder of the session `selected`, as
    /// [`Self::selected_project`] has it for the open one.
    pub(in crate::ui) fn project_of_session(&self, selected: &str) -> Option<String> {
        let sessions = &self.view.sessions;
        if self
            .lookout_session()
            .is_some_and(|s| s.id.as_str() == selected)
        {
            return None;
        }
        let at = { sessions.roster.iter() }.position(|s| s.id.as_str() == selected)?;
        // Nor of a linked machine's: what starts here starts in a folder here.
        sessions.roster[at].folder_here()?;
        projects::session_project(
            &sessions.roster,
            at,
            &self.known_projects_shared(),
            self.worktree_root(),
        )
    }

    fn known_projects_shared(&self) -> Arc<Vec<KnownProject>> {
        let bookmarks = self.settings.bookmarks(&self.project_scope);
        let key = KnownKey {
            registry: self.projects.registry.clone(),
            sessions: self.view.sessions.roster.clone(),
            bookmarks: bookmarks.to_vec(),
        };
        let mut known = self.projects.known.borrow_mut();
        if let Some((held, rows)) = known.as_ref()
            && held.matches(&key)
        {
            return rows.clone();
        }
        let rows = Arc::new(projects::list(
            self.projects.registry.as_deref(),
            &self.view.sessions.roster,
            bookmarks,
        ));
        *known = Some((key, rows.clone()));
        rows
    }

    pub(in crate::ui) fn known_project(&self, path: &str) -> Option<KnownProject> {
        self.known_projects_shared()
            .iter()
            .find(|p| projects::same_dir(p.path.as_str(), path))
            .cloned()
    }

    pub(in crate::ui) fn pick_rows(&self, cx: &App) -> Vec<PickRow> {
        let query = self.project_query.read(cx).value().trim().to_owned();
        let absolute = wks_native::launch::absolute_directory(&query);
        // Worktree checkouts only come up on a search (a pasted path counts).
        let known: Vec<KnownProject> = self
            .known_projects()
            .into_iter()
            .filter(|p| absolute || p.listed(&query))
            .collect();
        let mut rows = Vec::new();
        if wks_native::launch::absolute_directory(&query)
            && !known
                .iter()
                .any(|p| projects::same_dir(p.path.as_str(), &query))
        {
            rows.push(PickRow::Typed(projects::project_key(&query)));
        }
        if query.is_empty()
            && !self.projects.cwd.is_empty()
            && !known
                .iter()
                .any(|p| projects::same_dir(p.path.as_str(), &self.projects.cwd))
        {
            rows.push(PickRow::Current(self.projects.cwd.clone()));
        }
        rows.extend(
            known
                .into_iter()
                .filter(|p| {
                    if absolute {
                        // A pasted path narrows to that folder and its children.
                        projects::project_key(p.path.as_str())
                            .to_lowercase()
                            .starts_with(&projects::project_key(&query).to_lowercase())
                    } else {
                        p.matches(&query)
                    }
                })
                .map(|project| PickRow::Project(Box::new(project))),
        );
        rows
    }

    pub(in crate::ui) fn load_projects(&mut self, cx: &mut Context<Self>) {
        if self.demo || !self.view.shell.connected {
            return;
        }
        if self.view.loading("projects") {
            return;
        }
        self.request(WorkspaceRequest::Projects, cx);
        self.load_project_groups(cx);
    }

    /// Ask the hub about the chosen folder again (fresh form, reconnect).
    pub(in crate::ui) fn refresh_project_inspection(&mut self, cx: &mut Context<Self>) {
        if self.demo
            || !self.view.shell.connected
            || !wks_native::launch::absolute_directory(&self.projects.cwd)
        {
            return;
        }
        let path = self.projects.cwd.clone();
        self.request(WorkspaceRequest::InspectProject { path }, cx);
    }

    /// The hub's latest word on the chosen folder, if it is about that folder.
    pub(in crate::ui) fn inspection(&self) -> Option<Result<Inspection, String>> {
        let slot = &self.view.workspace.inspect;
        let state = slot.status()?;
        let WorkspaceRequest::InspectProject { path } = state.request else {
            return None;
        };
        // A re-check of the same folder carries the previous answer.
        if path != &self.projects.cwd || (state.loading && slot.value.is_none()) {
            return None;
        }
        if let Some(error) = state.error {
            return Some(Err(error.to_owned()));
        }
        slot.value.as_deref().cloned().map(Ok)
    }

    pub(in crate::ui) fn inspecting(&self) -> bool {
        let slot = &self.view.workspace.inspect;
        slot.status().is_some_and(|s| {
            s.loading
                && slot.value.is_none()
                && matches!(s.request, WorkspaceRequest::InspectProject { path } if path == &self.projects.cwd)
        })
    }

    /// Choose the launch directory. Prompt, provider, model and options are
    /// the user's own choices and stay; only cwd-scoped state follows.
    pub(in crate::ui) fn select_project(
        &mut self,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.spawn_pending || self.view.launch.creating {
            return;
        }
        let path = projects::project_key(path);
        let changed = !projects::same_dir(&path, &self.projects.cwd) || path.is_empty();
        self.projects.cwd = path;
        self.projects.picker_open = self.projects.cwd.is_empty();
        self.projects.browsing = false;
        self.spawn_error.clear();
        if self.projects.fallback.is_none() {
            self.projects.notice.clear();
        }
        self.project_query
            .update(cx, |input, cx| input.set_value("", window, cx));
        if changed {
            self.refresh_project_inspection(cx);
            self.load_models(false, cx);
        }
        if self.projects.picker_open {
            self.project_query
                .update(cx, |input, cx| input.focus(window, cx));
        } else {
            self.prompt.update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    /// Seed the launch directory without moving focus (fresh form, resume,
    /// bus prefill). Returns whether it changed (and was sent for checking).
    pub(in crate::ui) fn seed_project(&mut self, path: &str, cx: &mut Context<Self>) -> bool {
        let path = projects::project_key(path);
        let changed = !projects::same_dir(&path, &self.projects.cwd);
        self.projects.cwd = path;
        self.projects.picker_open = self.projects.cwd.is_empty();
        self.projects.browsing = false;
        if changed {
            self.refresh_project_inspection(cx);
        }
        changed
    }

    pub(in crate::ui) fn open_project_picker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.spawn_pending || self.view.launch.creating {
            return;
        }
        self.projects.picker_open = true;
        self.projects.browsing = false;
        self.project_query
            .update(cx, |input, cx| input.set_value("", window, cx));
        let rows = self.pick_rows(cx);
        self.projects.cursor = rows
            .iter()
            .position(|row| projects::same_dir(row.path(), &self.projects.cwd))
            .unwrap_or(0);
        self.load_projects(cx);
        self.project_query
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// Close the list and keep the chosen project. No-op until one is chosen:
    /// there would be nothing to show in its place.
    pub(in crate::ui) fn close_project_picker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.projects.picker_open || self.projects.cwd.is_empty() {
            return false;
        }
        self.projects.picker_open = false;
        self.projects.browsing = false;
        self.project_query
            .update(cx, |input, cx| input.set_value("", window, cx));
        window.focus(&self.focus);
        cx.notify();
        true
    }

    pub(in crate::ui) fn move_project_cursor(&mut self, step: isize, cx: &mut Context<Self>) {
        let len = self.pick_rows(cx).len();
        if len == 0 {
            return;
        }
        self.projects.cursor =
            (self.projects.cursor.min(len - 1) as isize + step).rem_euclid(len as isize) as usize;
        self.project_list_scroll
            .scroll_to_item(self.projects.cursor, gpui::ScrollStrategy::Center);
        cx.notify();
    }

    /// Enter in the search field: the highlighted row, else a typed path.
    pub(in crate::ui) fn confirm_project_cursor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.pick_rows(cx);
        if let Some(row) = rows.get(self.projects.cursor.min(rows.len().saturating_sub(1))) {
            let path = row.path().to_owned();
            self.select_project(&path, window, cx);
        }
    }

    /// Ctrl Enter with the list open launches into a pasted absolute path, the
    /// same as choosing its "Use folder" row first.
    pub(in crate::ui) fn adopt_typed_project(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.projects.picker_open {
            return;
        }
        let query = self.project_query.read(cx).value().trim().to_owned();
        if wks_native::launch::absolute_directory(&query) {
            self.select_project(&query, window, cx);
        }
    }

    pub(in crate::ui) fn set_project_pin(
        &mut self,
        path: String,
        pinned: bool,
        cx: &mut Context<Self>,
    ) {
        if self.demo || !self.view.shell.connected {
            self.projects.notice = "Connect to the hub to change its projects.".into();
            cx.notify();
            return;
        }
        if self.view.loading("project-save") {
            return;
        }
        self.projects.notice.clear();
        self.projects.fallback = None;
        self.request(
            WorkspaceRequest::SaveProject {
                path,
                change: Patch::Pin(pinned),
            },
            cx,
        );
    }

    pub(in crate::ui) fn forget_project(&mut self, project: &KnownProject, cx: &mut Context<Self>) {
        match project.source {
            Source::Device => {
                if let Some(paths) = self.settings.projects.get_mut(&self.project_scope) {
                    paths.retain(|p| !projects::same_dir(p, project.path.as_str()));
                }
                self.save_settings(cx);
            }
            Source::Hub if project.removable() => {
                if self.view.loading("project-save") {
                    return;
                }
                self.projects.notice.clear();
                self.request(
                    WorkspaceRequest::SaveProject {
                        path: project.path.to_string(),
                        change: Patch::Remove,
                    },
                    cx,
                );
            }
            _ => {}
        }
        cx.notify();
    }

    /// The hub refused a pin (read-only token, locked config): keep the path
    /// on this device instead, saying so, rather than pretending it saved.
    pub(in crate::ui) fn keep_project_on_device(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.projects.fallback.take() else {
            return;
        };
        match self.settings.add_project(&self.project_scope, &path) {
            Ok(()) => {
                self.save_settings(cx);
                self.projects.notice = if self.settings_error.is_empty() {
                    "Saved on this device only.".into()
                } else {
                    self.settings_error.clone()
                };
            }
            Err(error) => self.projects.notice = error.to_string(),
        }
        cx.notify();
    }

    /// Browse for a folder: the OS dialog when the hub shares this machine's
    /// filesystem, otherwise the hub's own directory listing.
    pub(in crate::ui) fn browse_projects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.extras.local_paths {
            self.pick_folder(false, window, cx);
            return;
        }
        let start = if wks_native::launch::absolute_directory(&self.projects.cwd) {
            self.projects.cwd.clone()
        } else {
            String::new()
        };
        self.browse_to(start, cx);
    }

    pub(in crate::ui) fn browse_to(&mut self, path: String, cx: &mut Context<Self>) {
        if self.demo || !self.view.shell.connected {
            return;
        }
        self.projects.picker_open = true;
        self.projects.browsing = true;
        self.request(WorkspaceRequest::BrowseFolders { path }, cx);
        cx.notify();
    }

    fn listing(&self) -> (bool, Option<projects::Listing>, Option<String>) {
        let slot = &self.view.workspace.browse;
        match slot.status() {
            None => (false, None, None),
            Some(state) => (
                state.loading,
                slot.value.as_deref().cloned(),
                state.error.map(str::to_owned),
            ),
        }
    }

    /// Fold registry reads and verified writes into the newest registry, and
    /// surface the outcome of the user's own saves.
    pub(in crate::ui) fn sync_projects(&mut self, next: &View) {
        if let Some(state) = next.status("projects")
            && !state.loading
            && state.number > self.projects.read_receipt
        {
            self.projects.read_receipt = state.number;
            self.projects.registry_error = state.error.map(str::to_owned);
        }
        // Request numbers describe start order, not snapshot freshness. Reads
        // and writes carry revisions assigned inside the same per-hub barrier;
        // the controller holds the newest snapshot any of them returned.
        if let Some(registry) = next.workspace.registry()
            && registry.revision > self.projects.registry_revision
        {
            self.projects.registry = Some(registry.clone());
            self.projects.registry_revision = registry.revision;
            self.projects.registry_error = None;
        }
        let icons = &next.workspace.icons;
        if let Some(state) = icons.status()
            && !state.loading
            && state.number > self.projects.icon_receipt
        {
            self.projects.icon_receipt = state.number;
            if let WorkspaceRequest::ProjectIcons { files } = state.request {
                for file in files {
                    let image = icons
                        .value
                        .as_deref()
                        .and_then(|icons| icons.0.get(file))
                        .and_then(Option::as_ref)
                        .map(|png| {
                            Arc::new(gpui::Image::from_bytes(
                                gpui::ImageFormat::Png,
                                png.as_ref().clone(),
                            ))
                        });
                    self.projects.icons.insert(file.clone(), image);
                }
            }
        }
        if let Some(state) = next.workspace.project_save.status()
            && !state.loading
            && state.number > self.projects.save_receipt
        {
            self.projects.save_receipt = state.number;
            if let WorkspaceRequest::SaveProject { path, change } = state.request {
                match (state.error, change) {
                    (Some(error), Patch::Pin(true)) => {
                        self.projects.notice = format!("Couldn't pin on the hub: {error}");
                        self.projects.fallback = Some(path.clone());
                    }
                    (Some(error), _) => {
                        self.projects.notice =
                            format!("Couldn't update the hub's projects: {error}")
                    }
                    (None, Patch::Pin(true)) => self.projects.notice = "Pinned.".into(),
                    (None, Patch::Pin(false)) => self.projects.notice = "Unpinned.".into(),
                    (None, Patch::Remove) => self.projects.notice = "Removed from projects.".into(),
                    (None, Patch::Identity(identity)) => {
                        if self
                            .projects
                            .editor
                            .as_ref()
                            .is_some_and(|e| projects::same_dir(&e.path, path))
                        {
                            self.projects.editor = None;
                        }
                        self.projects.notice = if *identity == Identity::default() {
                            "Name and icon reset."
                        } else {
                            "Name and icon saved."
                        }
                        .into();
                    }
                    (
                        None,
                        Patch::Git(_)
                        | Patch::Setup { .. }
                        | Patch::Commands { .. }
                        | Patch::Settings(_),
                    ) => {
                        if self
                            .projects
                            .editor
                            .as_ref()
                            .is_some_and(|e| projects::same_dir(&e.path, path))
                        {
                            self.projects.editor = None;
                        }
                        self.projects.notice = "Project settings saved.".into();
                    }
                    (None, Patch::Touch(_)) => {}
                }
            }
        }
    }

    /// A square mark in the project's colour: its configured one, else a hue
    /// derived from the path so it is stable everywhere.
    pub(in crate::ui) fn project_mark(
        &self,
        project: Option<&ProjectMark>,
        hue: &str,
        size: f32,
    ) -> Div {
        let p = self.palette();
        let light = !self.appearance.is_dark();
        let (bg, fg): (gpui::Hsla, gpui::Hsla) = match project.and_then(|p| p.color) {
            Some(color) => {
                let solid: gpui::Hsla = rgb(color).into();
                (solid.opacity(0.22), solid)
            }
            None => {
                let h = projects::hue(hue) / 360.;
                let fg = gpui::hsla(h, 0.55, if light { 0.38 } else { 0.68 }, 1.);
                (gpui::hsla(h, 0.5, if light { 0.9 } else { 0.24 }, 1.), fg)
            }
        };
        let mark = project
            .map(ProjectMark::mark)
            .unwrap_or_else(|| projects::initials(projects::basename(hue)));
        // A downloaded icon wins over the emoji/initials once it has loaded,
        // as on desktop; until then (or if it cannot be read) the mark stays.
        let icon = project
            .and_then(|p| p.icon_file.as_ref())
            .and_then(|file| self.projects.icons.get(file).cloned().flatten());
        if let Some(image) = icon {
            return div()
                .size(px(size))
                .flex_shrink_0()
                .rounded(px(p.control_radius.max(6.)))
                .bg(bg)
                .overflow_hidden()
                .flex()
                .items_center()
                .justify_center()
                .debug_selector(|| "project-icon-image".into())
                .child(
                    gpui::img(image)
                        .size(px((size * 0.72).round()))
                        .object_fit(gpui::ObjectFit::Contain),
                );
        }
        div()
            .size(px(size))
            .flex_shrink_0()
            .rounded(px(p.control_radius.max(6.)))
            .bg(bg)
            .text_color(fg)
            .flex()
            .items_center()
            .justify_center()
            .text_size(px((size * 0.38).round()))
            .font_weight(FontWeight::BOLD)
            .child(mark)
    }

    /// Read the downloaded icons the listed projects name and the client has
    /// not read yet (bounded batches; a failure is cached as unavailable).
    pub(in crate::ui) fn ensure_project_icons(&mut self, cx: &mut Context<Self>) {
        if self.demo || !self.view.shell.connected || self.view.loading("project-icons") {
            return;
        }
        let files: Vec<String> = self
            .known_projects_shared()
            .iter()
            .filter_map(|p| p.icon_file.clone())
            .filter(|file| !self.projects.icons.contains_key(file))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .take(16)
            .collect();
        if !files.is_empty() {
            self.request(WorkspaceRequest::ProjectIcons { files }, cx);
        }
    }

    /// The project's display name wherever a session's folder is shown: the
    /// registry's label, else the folder name.
    pub(in crate::ui) fn project_name(&self, cwd: &str) -> String {
        self.projects
            .registry
            .as_deref()
            .and_then(|registry| registry.label(cwd))
            .unwrap_or_else(|| chrome::project_label(cwd).to_owned())
    }

    /// What a session's row and title call its project: for one in a
    /// worktree the hub made, the project that came from, not its folder.
    pub(in crate::ui) fn session_project_name(&self, session: &Session) -> String {
        self.project_name(if session.project_cwd.is_empty() {
            session.cwd.as_str()
        } else {
            &session.project_cwd
        })
    }

    pub(in crate::ui) fn open_identity_editor(
        &mut self,
        path: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let base = self
            .known_project(&path)
            .map(|p| p.identity())
            .unwrap_or_default();
        let input =
            |value: &str, placeholder: &str, window: &mut Window, cx: &mut Context<Self>| {
                let value = value.to_owned();
                let placeholder = placeholder.to_owned();
                cx.new(|cx| {
                    let mut input = InputState::new(window, cx).placeholder(placeholder);
                    input.set_value(value, window, cx);
                    input
                })
            };
        let name = input(&base.label, projects::basename(&path), window, cx);
        let icon = input(&base.icon, "Emoji or two letters", window, cx);
        let favicon = input(
            &base.favicon,
            "https://example.com/favicon.ico (optional)",
            window,
            cx,
        );
        name.update(cx, |input, cx| input.focus(window, cx));
        self.projects.notice.clear();
        self.projects.fallback = None;
        let git_base = self
            .known_project(&path)
            .map(|p| p.git.clone())
            .unwrap_or_default();
        let remote = input(&git_base.remote, "origin", window, cx);
        let setup_base = self
            .known_project(&path)
            .map(|p| p.setup)
            .unwrap_or_default();
        let setup = setup_base.iter().all(|c| !c.contains('\n')).then(|| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .auto_grow(2, 10)
                    .placeholder("npm ci")
                    .default_value(setup_base.join("\n"))
            })
        });
        let project_commands::Saved {
            commands: commands_base,
            odd,
        } = self
            .known_project(&path)
            .map(|p| p.commands)
            .unwrap_or_default();
        let commands = (!odd).then(|| {
            commands_base
                .iter()
                .map(|saved| CommandRow::new(saved, window, cx))
                .collect()
        });
        // What the hub sees in the folder, and whether its CLIs are signed in.
        if self.view.shell.connected && !self.demo {
            self.request(WorkspaceRequest::PrDetect { cwd: path.clone() }, cx);
            self.request(WorkspaceRequest::PrProviders, cx);
        }
        self.projects.editor = Some(IdentityEditor {
            path,
            base,
            name,
            icon,
            favicon,
            git_provider: git_base.provider.clone(),
            git_base,
            remote,
            setup,
            setup_base,
            commands,
            commands_base,
        });
        cx.notify();
    }

    /// Save the form (or reset every identity field). The favicon URL is
    /// fetched by the hub only when it changed; an unchanged URL keeps its
    /// downloaded file. Nothing is sent when nothing changed.
    pub(in crate::ui) fn save_identity(&mut self, reset: bool, cx: &mut Context<Self>) {
        let Some(editor) = &self.projects.editor else {
            return;
        };
        if self.demo || !self.view.shell.connected {
            self.projects.notice = "Connect to the hub to change its projects.".into();
            cx.notify();
            return;
        }
        if self.view.loading("project-save") {
            return;
        }
        let identity = if reset {
            Identity::default()
        } else {
            let favicon = editor.favicon.read(cx).value().trim().to_owned();
            Identity {
                label: editor.name.read(cx).value().to_string(),
                icon: editor.icon.read(cx).value().to_string(),
                icon_file: if favicon == editor.base.favicon {
                    editor.base.icon_file.clone()
                } else {
                    String::new()
                },
                favicon,
            }
        };
        let identity = match identity.normalized() {
            Ok(identity) => identity,
            Err(error) => {
                self.projects.notice = error.to_string();
                cx.notify();
                return;
            }
        };
        // Reset clears the name and icon; the other settings stay as they are.
        let git = if reset {
            editor.git_base.clone()
        } else {
            let git = GitSettings {
                provider: editor.git_provider.clone(),
                remote: editor.remote.read(cx).value().to_string(),
            };
            match git.normalized() {
                Ok(git) => git,
                Err(error) => {
                    self.projects.notice = error.to_string();
                    cx.notify();
                    return;
                }
            }
        };
        let setup = match &editor.setup {
            Some(field) if !reset => projects::parse_setup(&field.read(cx).value()),
            _ => editor.setup_base.clone(),
        };
        let mut changes = Vec::new();
        if identity != editor.base {
            changes.push(Patch::Identity(identity.clone()));
        }
        if git != editor.git_base {
            changes.push(Patch::Git(git));
        }
        if setup != editor.setup_base {
            changes.push(Patch::Setup {
                was: editor.setup_base.clone(),
                commands: setup,
            });
        }
        if !reset && let Some(rows) = &editor.commands {
            let typed: Vec<_> = rows.iter().map(|row| row.typed(cx)).collect();
            match project_commands::normalized(typed.clone()) {
                // Untouched ones never stand in the way of another change.
                _ if typed == editor.commands_base => {}
                Ok(commands) if commands == editor.commands_base => {}
                Ok(commands) => changes.push(Patch::Commands {
                    was: editor.commands_base.clone(),
                    commands,
                }),
                Err(error) => {
                    self.projects.notice = error.to_string();
                    cx.notify();
                    return;
                }
            }
        }
        let change = match changes.len() {
            0 => {
                self.projects.notice = "No changes to save.".into();
                cx.notify();
                return;
            }
            1 => changes.remove(0),
            _ => Patch::Settings(changes),
        };
        let path = editor.path.clone();
        self.projects.notice = if identity.icon_file.is_empty()
            && !identity.favicon.is_empty()
            && identity != editor.base
        {
            "Downloading the icon on the hub…".into()
        } else {
            "Saving…".into()
        };
        self.request(WorkspaceRequest::SaveProject { path, change }, cx);
        cx.notify();
    }

    pub(in crate::ui) fn render_identity_editor(&self, cx: &mut Context<Self>) -> Option<Div> {
        let editor = self.projects.editor.as_ref()?;
        let p = self.palette();
        let saving = self.view.loading("project-save");
        let can_write = self.view.shell.connected && !self.demo && !saving;
        // The preview follows the form as typed.
        let mut preview = self.known_project(&editor.path).unwrap_or(KnownProject {
            path: editor.path.clone().into(),
            label: None,
            color: None,
            icon: None,
            favicon: None,
            icon_file: None,
            favourite: false,
            last_opened: None,
            sessions: 0,
            live_sessions: 0,
            source: Source::Hub,
            worktree: false,
            configured: false,
            git: Default::default(),
            setup: Vec::new(),
            commands: Default::default(),
        });
        let name = editor.name.read(cx).value().trim().to_owned();
        let icon = editor.icon.read(cx).value().trim().to_owned();
        preview.label = (!name.is_empty()).then_some(name);
        preview.icon = (!icon.is_empty()).then_some(icon);
        if editor.favicon.read(cx).value().trim() != editor.base.favicon {
            preview.icon_file = None;
        }
        let field = |label: &'static str, input: &Entity<InputState>, selector: &'static str| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .flex_1()
                .min_w(px(160.))
                .child(section_label(label, p))
                .child(
                    div()
                        .debug_selector(move || selector.into())
                        .child(Input::new(input)),
                )
        };
        Some(
            chrome::card(p)
                .debug_selector(|| "project-identity-editor".into())
                .p_4()
                .flex()
                .flex_col()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(self.project_mark(Some(&preview.as_mark()), &editor.path, 40.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .truncate()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(preview.title().to_owned()),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .font_family(mono_font())
                                        .text_size(px(chrome::scale::CAPTION))
                                        .text_color(rgb(p.muted))
                                        .child(editor.path.clone()),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_3()
                        .child(field("Name", &editor.name, "project-identity-name"))
                        .child(field("Icon", &editor.icon, "project-identity-icon")),
                )
                .child(field("Icon URL", &editor.favicon, "project-identity-favicon"))
                .child(self.render_project_commands(editor, can_write, cx))
                .child(self.render_project_git(editor, can_write, cx))
                .child(self.render_project_setup(editor))
                .child(
                    div()
                        .text_size(px(chrome::scale::CAPTION))
                        .text_color(rgb(p.muted))
                        .child("Shared with Workspacer on this hub (desktop, phone and terminal clients). The hub downloads the icon URL once and keeps a copy; it wins over the emoji when it loads."),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .justify_end()
                        .gap_2()
                        .child(
                            self.danger_button("project-identity-reset", "Reset", can_write)
                                .when(can_write, |d| {
                                    d.on_click(cx.listener(|this, _, _, cx| {
                                        this.save_identity(true, cx)
                                    }))
                                }),
                        )
                        .child(self.button("project-identity-cancel", "Cancel", true).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.projects.editor = None;
                                cx.notify();
                            }),
                        ))
                        .child(
                            self.primary_button("project-identity-save", "Save", can_write)
                                .debug_selector(|| "project-identity-save".into())
                                .when(can_write, |d| {
                                    d.on_click(cx.listener(|this, _, _, cx| {
                                        this.save_identity(false, cx)
                                    }))
                                }),
                        ),
                ),
        )
    }

    fn project_facts(&self, project: Option<&KnownProject>) -> Vec<String> {
        let mut facts = Vec::new();
        if let Some(project) = project {
            if project.live_sessions > 0 {
                facts.push(format!("{} running", project.live_sessions));
            }
            // Paused, archived or ended: the list says which.
            let stopped = project.sessions - project.live_sessions;
            if stopped > 0 {
                facts.push(format!("{stopped} stopped"));
            }
            match project.source {
                Source::Device => facts.push("Saved on this device".into()),
                Source::Sessions if project.sessions == 0 => {}
                _ => {}
            }
        }
        facts
    }

    /// What the hub says about the chosen folder: icon, tone and words.
    fn project_status(&self) -> (IconName, u32, String) {
        let p = self.palette();
        match self.inspection() {
            _ if self.inspecting() => (IconName::LoaderCircle, p.muted, "Checking folder…".into()),
            Some(Ok(Inspection::Repository {
                branch,
                changes,
                behind,
                unborn,
            })) => (
                IconName::CircleCheck,
                p.success,
                match (branch.map(|b| on_branch(b, behind)), changes) {
                    (Some(b), 0) => format!("{b} · clean"),
                    (Some(b), 1) => format!("{b} · 1 uncommitted change"),
                    (Some(b), n) => format!("{b} · {n} uncommitted changes"),
                    (None, _) if unborn => "Git repository · no commits yet".into(),
                    // Detached.
                    (None, 0) => "Git repository · clean".into(),
                    (None, 1) => "Git repository · 1 uncommitted change".into(),
                    (None, n) => format!("Git repository · {n} uncommitted changes"),
                },
            ),
            Some(Ok(Inspection::NotRepository)) => (
                IconName::Folder,
                p.muted,
                "Folder · not a git repository".into(),
            ),
            Some(Ok(Inspection::GitUnknown(error))) => (
                IconName::Info,
                p.muted,
                format!("Folder found · git unavailable ({error})"),
            ),
            Some(Ok(Inspection::Missing(_))) => (
                IconName::TriangleAlert,
                p.warning,
                "Not found on the hub. Choose another folder, or create it first.".into(),
            ),
            Some(Err(error)) => (
                IconName::Info,
                p.muted,
                format!("Couldn't check this folder: {error}"),
            ),
            None => (IconName::Folder, p.muted, "On the connected hub".into()),
        }
    }

    /// The chosen project in the title capsule; it reopens the chooser.
    /// With no project yet it asks for one.
    pub(in crate::ui) fn render_project_summary(
        &self,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = self.palette();
        let cwd = self.projects.cwd.clone();
        let project = self.known_project(&cwd);
        let title = if cwd.is_empty() {
            "Choose a project".to_owned()
        } else {
            project
                .as_ref()
                .map(|p| p.title().to_owned())
                .unwrap_or_else(|| projects::basename(&cwd).to_owned())
        };
        div()
            .id("launch-project-summary")
            .debug_selector(|| "launch-project-summary".into())
            .flex()
            .items_center()
            .min_w_0()
            .child(
                chrome::interactive_control(div().id("launch-project-change"), p, !busy)
                    .debug_selector(|| "launch-project-change".into())
                    .h(px(control::HEIGHT_SM))
                    .pl(px(4.))
                    .pr(px(8.))
                    .min_w_0()
                    .rounded_full()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(!busy, |d| {
                        d.hover(|s| s.bg(chrome::tonal(p, alpha::HOVER)))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.launch_details_open = false;
                                this.open_project_picker(window, cx)
                            }))
                    })
                    .child(if cwd.is_empty() {
                        div()
                            .size(px(20.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(Icon::new(IconName::FolderOpen).size(px(icon_size::LG)))
                    } else {
                        self.project_mark(
                            project.as_ref().map(KnownProject::as_mark).as_ref(),
                            &cwd,
                            20.,
                        )
                    })
                    .child(
                        div()
                            .min_w_0()
                            .max_w(px(260.))
                            .truncate()
                            .text_size(px(chrome::scale::BODY))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        Icon::new(IconName::ChevronDown)
                            .size(px(icon_size::SM))
                            .text_color(rgb(p.muted)),
                    ),
            )
    }

    /// Pin or unpin the chosen project; nothing to pin before one is chosen.
    pub(in crate::ui) fn render_project_pin(
        &self,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let p = self.palette();
        let cwd = self.projects.cwd.clone();
        if cwd.is_empty() {
            return None;
        }
        let pinned = self.known_project(&cwd).is_some_and(|p| p.favourite);
        let saving = self.view.loading("project-save");
        let can_pin = !busy && !saving && self.view.shell.connected && !self.demo;
        Some(
            self.icon_button(
                "launch-project-pin",
                if pinned { "Unpin folder" } else { "Pin folder" },
                IconName::Star,
                can_pin,
            )
            .debug_selector(|| "launch-project-pin".into())
            .when(pinned, |d| d.text_color(rgb(p.accent)))
            .when(can_pin, |d| {
                d.on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.set_project_pin(cwd.clone(), !pinned, cx)
                    }),
                )
            }),
        )
    }

    /// One quiet line under the project's name: what the hub reports
    /// about the folder, how busy it is, and where it is.
    pub(in crate::ui) fn render_project_status(&self) -> Option<Div> {
        let p = self.palette();
        let cwd = self.projects.cwd.clone();
        if cwd.is_empty() {
            return None;
        }
        let (icon, color, status) = self.project_status();
        let facts = self.project_facts(self.known_project(&cwd).as_ref());
        Some(
            div()
                .debug_selector(|| "launch-project-status".into())
                .max_w_full()
                .justify_center()
                .flex()
                .items_start()
                .gap_1()
                .text_size(px(chrome::scale::CAPTION))
                .line_height(gpui::relative(1.4))
                .text_color(rgb(color))
                .child(
                    div()
                        .h(px(11. * 1.4))
                        .flex()
                        .items_center()
                        .flex_shrink_0()
                        .child(Icon::new(icon).size(px(icon_size::XS))),
                )
                // Wraps: a missing-folder warning carries its recovery
                // step, which must not be clipped.
                .child(div().flex_shrink_0().max_w_full().child(status))
                .children(facts.into_iter().map(|fact| {
                    div()
                        .flex_shrink_0()
                        .text_color(rgb(p.muted))
                        .child(format!("· {fact}"))
                }))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(mono_font())
                        .text_color(rgb(p.muted))
                        .child(format!("· {cwd}")),
                ),
        )
    }

    /// Search, recent/pinned projects, a typed path, and browse.
    pub(in crate::ui) fn render_project_picker(&self, busy: bool, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let rows = self.pick_rows(cx);
        let has_rows = !rows.is_empty();
        let query = self.project_query.read(cx).value().trim().to_owned();
        let registry_loading = self.view.loading("projects") && self.projects.registry.is_none();
        let cursor = self.projects.cursor.min(rows.len().saturating_sub(1));
        let can_cancel = !self.projects.cwd.is_empty();
        let browse_label = if self.extras.local_paths {
            "Choose folder…"
        } else {
            "Browse hub…"
        };
        let header = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .debug_selector(|| "launch-project-search".into())
                    .child(
                        Input::new(&self.project_query)
                            .prefix(
                                Icon::new(IconName::Search)
                                    .size(px(icon_size::LG))
                                    .text_color(rgb(p.muted)),
                            )
                            .disabled(busy),
                    ),
            )
            .child(
                self.quiet_button(
                    "launch-project-browse",
                    browse_label,
                    IconName::FolderOpen,
                    !busy && (self.extras.local_paths || self.view.shell.connected),
                )
                .debug_selector(|| "launch-project-browse".into())
                .when(!busy, |d| {
                    d.on_click(cx.listener(|this, _, window, cx| this.browse_projects(window, cx)))
                }),
            )
            .when(can_cancel, |d| {
                d.child(
                    self.quiet_button("launch-project-cancel", "Cancel", IconName::Close, !busy)
                        .debug_selector(|| "launch-project-cancel".into())
                        .when(!busy, |d| {
                            d.on_click(cx.listener(|this, _, window, cx| {
                                this.close_project_picker(window, cx);
                            }))
                        }),
                )
            });
        let body = if self.projects.browsing {
            self.render_folder_browser(busy, cx).into_any_element()
        } else if rows.is_empty() {
            div()
                .debug_selector(|| "launch-project-empty".into())
                .py_5()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .text_center()
                .child(
                    Icon::new(if registry_loading {
                        IconName::LoaderCircle
                    } else {
                        IconName::FolderOpen
                    })
                    .size(px(20.))
                    .text_color(rgb(p.muted)),
                )
                .child(
                    div()
                        .text_size(px(chrome::scale::BODY))
                        .font_weight(FontWeight::MEDIUM)
                        .child(if registry_loading {
                            "Loading projects…".to_owned()
                        } else if query.is_empty() {
                            "No projects yet".to_owned()
                        } else {
                            format!("No projects match “{query}”")
                        }),
                )
                .when(!registry_loading, |d| {
                    d.child(div().text_size(px(chrome::scale::META)).text_color(rgb(p.muted)).child(
                        "Paste an absolute folder path above, or browse for one on the hub.",
                    ))
                })
                .into_any_element()
        } else {
            let list_height = rows.len().min(VISIBLE_ROWS) as f32 * ROW_HEIGHT;
            let current = self.projects.cwd.clone();
            div()
                .h(px(list_height))
                .child(
                    uniform_list(
                        "launch-project-list",
                        rows.len(),
                        cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                            range
                                .map(|ix| {
                                    this.render_pick_row(
                                        ix,
                                        &rows[ix],
                                        ix == cursor,
                                        projects::same_dir(rows[ix].path(), &current),
                                        busy,
                                        cx,
                                    )
                                })
                                .collect::<Vec<_>>()
                        }),
                    )
                    .track_scroll(self.project_list_scroll.clone())
                    .h_full(),
                )
                .into_any_element()
        };
        div()
            .debug_selector(|| "launch-project-picker".into())
            .flex()
            .flex_col()
            .gap_2()
            // Arrow keys move through the list while the search field keeps
            // focus, like a command palette.
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                if this.searching_projects(window, cx) {
                    this.move_project_cursor(-1, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                if this.searching_projects(window, cx) {
                    this.move_project_cursor(1, cx);
                    cx.stop_propagation();
                }
            }))
            .child(header)
            .when_some(self.projects.registry_error.clone(), |d, error| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .text_size(px(chrome::scale::CAPTION))
                        .text_color(rgb(p.warning))
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .size(px(icon_size::SM))
                                .flex_shrink_0(),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(registry_error_notice(&error)),
                        )
                        .child(
                            self.quiet_button(
                                "launch-project-retry",
                                "Retry",
                                IconName::Redo,
                                self.view.shell.connected,
                            )
                            .when(self.view.shell.connected, |d| {
                                d.on_click(cx.listener(|this, _, _, cx| this.load_projects(cx)))
                            }),
                        ),
                )
            })
            .child(body)
            .when(!self.projects.browsing && has_rows, |d| {
                d.child(
                    div()
                        .text_size(px(chrome::scale::CAPTION))
                        .text_color(rgb(p.muted))
                        .child("↑ ↓ to move · Enter to choose · paths belong to the connected hub"),
                )
            })
    }

    fn render_pick_row(
        &self,
        ix: usize,
        row: &PickRow,
        highlighted: bool,
        current: bool,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = self.palette();
        let path = row.path().to_owned();
        let choose = path.clone();
        let saving = self.view.loading("project-save");
        let enabled = !busy;
        let base =
            chrome::interactive_control(div().id(("launch-project-row", ix)), p, enabled)
                .debug_selector(move || format!("launch-project-row-{ix}"))
                .w_full()
                .h(px(ROW_HEIGHT - 4.))
                .mb(px(4.))
                .px_2()
                .rounded(px(p.control_radius))
                .flex()
                .items_center()
                .gap_3()
                .bg(rgb(if highlighted { p.selected } else { p.surface }))
                .when(enabled, |d| {
                    d.hover(|s| s.bg(rgb(p.selected))).on_click(cx.listener(
                        move |this, _, window, cx| this.select_project(&choose, window, cx),
                    ))
                });
        match row {
            PickRow::Typed(path) | PickRow::Current(path) => base
                .child(
                    div()
                        .size(px(32.))
                        .flex_shrink_0()
                        .rounded(px(p.control_radius.max(6.)))
                        .bg(rgb(p.selected))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::new(IconName::FolderOpen)
                                .size(px(icon_size::XL))
                                .text_color(rgb(p.accent)),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(px(chrome::scale::BODY))
                                .font_weight(FontWeight::MEDIUM)
                                .child(if matches!(row, PickRow::Current(_)) {
                                    "Current folder"
                                } else {
                                    "Use this folder"
                                }),
                        )
                        .child(
                            div()
                                .truncate()
                                .font_family(mono_font())
                                .text_size(px(chrome::scale::CAPTION))
                                .text_color(rgb(p.muted))
                                .child(path.clone()),
                        ),
                ),
            PickRow::Project(project) => {
                let pinned = project.favourite;
                let pin_path = project.path.to_string();
                let can_pin = enabled && !saving && self.view.shell.connected && !self.demo;
                let detail = match (project.live_sessions, project.sessions) {
                    (0, 0) => None,
                    (0, n) => Some(format!("{n} stopped")),
                    (live, _) => Some(format!("{live} running")),
                };
                base.child(self.project_mark(Some(&project.as_mark()), project.path.as_str(), 32.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(chrome::scale::BODY))
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(project.title().to_owned()),
                                    )
                                    .when(project.source == Source::Device, |d| {
                                        d.child(
                                            div()
                                                .flex_shrink_0()
                                                .text_size(px(chrome::scale::OVERLINE))
                                                .text_color(rgb(p.muted))
                                                .child("this device"),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .font_family(mono_font())
                                    .text_size(px(chrome::scale::CAPTION))
                                    .text_color(rgb(p.muted))
                                    .child(project.path.to_string()),
                            ),
                    )
                    .when_some(detail, |d, detail| {
                        d.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(chrome::scale::CAPTION))
                                .text_color(rgb(if project.live_sessions > 0 {
                                    p.busy
                                } else {
                                    p.muted
                                }))
                                .child(detail),
                        )
                    })
                    .when(current, |d| {
                        d.child(
                            Icon::new(IconName::Check)
                                .size(px(icon_size::LG))
                                .text_color(rgb(p.accent)),
                        )
                    })
                    .child(
                        self.icon_button(
                            SharedString::from(format!("launch-project-pin-{ix}")),
                            if pinned { "Unpin folder" } else { "Pin folder" },
                            IconName::Star,
                            can_pin,
                        )
                        .debug_selector(move || format!("launch-project-pin-{ix}"))
                        .when(pinned, |d| d.text_color(rgb(p.accent)))
                        .when(!pinned && !highlighted, |d| d.opacity(0.45))
                        .when(can_pin, |d| {
                            d.on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.set_project_pin(pin_path.clone(), !pinned, cx)
                            }))
                        }),
                    )
            }
        }
    }

    /// One level of the hub's filesystem. Choosing never creates anything.
    fn render_folder_browser(&self, busy: bool, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let (loading, listing, error) = self.listing();
        let path = listing.as_ref().map(|l| l.path.clone()).unwrap_or_default();
        let parent = listing
            .as_ref()
            .map(|l| l.parent.clone())
            .unwrap_or_default();
        let home = listing.as_ref().map(|l| l.home.clone()).unwrap_or_default();
        let can_up = !loading && !parent.is_empty() && parent != path;
        let can_use = !busy && !loading && !path.is_empty() && error.is_none();
        let dirs = listing.map(|l| l.dirs).unwrap_or_default();
        let use_path = path.clone();
        div()
            .debug_selector(|| "launch-project-browser".into())
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .rounded(px(p.control_radius))
            .border_1()
            .border_color(rgb(p.border))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        self.icon_button("browse-up", "Parent folder", IconName::ArrowUp, can_up)
                            .when(can_up, |d| {
                                d.on_click(cx.listener(move |this, _, _, cx| {
                                    this.browse_to(parent.clone(), cx)
                                }))
                            }),
                    )
                    .child(
                        self.icon_button(
                            "browse-home",
                            "Home folder",
                            IconName::User,
                            !loading && !home.is_empty(),
                        )
                        .when(!loading && !home.is_empty(), |d| {
                            d.on_click(
                                cx.listener(move |this, _, _, cx| this.browse_to(home.clone(), cx)),
                            )
                        }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(mono_font())
                            .text_size(px(chrome::scale::META))
                            .child(if path.is_empty() {
                                "…".to_owned()
                            } else {
                                path.clone()
                            }),
                    ),
            )
            .child(
                div()
                    .id("launch-browser-dirs")
                    .h(px(4. * 32.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .when(loading, |d| {
                        d.child(
                            div()
                                .p_2()
                                .text_size(px(chrome::scale::META))
                                .text_color(rgb(p.muted))
                                .child("Loading folders…"),
                        )
                    })
                    .when_some(error.clone(), |d, error| {
                        d.child(div().p_2().child(chrome::notice_line(
                            format!("Couldn't open this folder: {error}"),
                            chrome::Tone::Warning,
                            p,
                        )))
                    })
                    .when(!loading && error.is_none() && dirs.is_empty(), |d| {
                        d.child(
                            div()
                                .p_2()
                                .text_size(px(chrome::scale::META))
                                .text_color(rgb(p.muted))
                                .child("No subfolders"),
                        )
                    })
                    .when(!loading, |d| {
                        d.children(dirs.into_iter().enumerate().map(|(ix, name)| {
                            let target = projects::child(&path, &name);
                            chrome::interactive_control(div().id(("browse-dir", ix)), p, true)
                                .debug_selector(move || format!("launch-browse-dir-{ix}"))
                                .h(px(30.))
                                .px_2()
                                .flex_shrink_0()
                                .rounded(px(p.control_radius))
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_size(px(chrome::scale::META))
                                .hover(|s| s.bg(rgb(p.selected)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.browse_to(target.clone(), cx)
                                }))
                                .child(
                                    Icon::new(IconName::Folder)
                                        .size(px(icon_size::MD))
                                        .text_color(rgb(p.muted)),
                                )
                                .child(div().min_w_0().truncate().child(name))
                        }))
                    }),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        self.button("browse-cancel", "Back to projects", true)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.projects.browsing = false;
                                this.project_query
                                    .update(cx, |input, cx| input.focus(window, cx));
                                cx.notify();
                            })),
                    )
                    .child(
                        self.primary_button("browse-use", "Use this folder", can_use)
                            .debug_selector(|| "launch-browse-use".into())
                            .when(can_use, |d| {
                                d.on_click(cx.listener(move |this, _, window, cx| {
                                    this.select_project(&use_path, window, cx)
                                }))
                            }),
                    ),
            )
    }

    /// The result of the user's last pin/forget, when there is one.
    pub(in crate::ui) fn render_project_notice(&self, cx: &mut Context<Self>) -> Option<Div> {
        let p = self.palette();
        (!self.projects.notice.is_empty()).then(|| {
            div()
                .debug_selector(|| "launch-project-notice".into())
                .flex()
                .items_center()
                .gap_2()
                .text_size(px(chrome::scale::CAPTION))
                .text_color(rgb(if self.projects.fallback.is_some() {
                    p.warning
                } else {
                    p.muted
                }))
                .child(self.projects.notice.clone())
                .when(self.projects.fallback.is_some(), |d| {
                    d.child(
                        self.quiet_button(
                            "keep-on-device",
                            "Keep on this device",
                            IconName::Check,
                            true,
                        )
                        .debug_selector(|| "launch-project-keep-device".into())
                        .on_click(cx.listener(|this, _, _, cx| this.keep_project_on_device(cx))),
                    )
                })
        })
    }
}

/// The hub's project registry could not be read; what shows instead.
pub(in crate::ui) fn registry_error_notice(error: &str) -> String {
    format!(
        "Couldn’t read the hub’s projects ({error}). Showing this device’s projects and active folders."
    )
}

pub(in crate::ui) fn section_label(label: &'static str, p: Palette) -> Div {
    div()
        .text_size(px(chrome::scale::CAPTION))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(p.muted))
        .child(label)
}

impl Workspace {
    /// The project's saved commands: a name, the command and a button that
    /// runs it. A row runs once it is saved, since the hub runs what it holds.
    fn render_project_commands(
        &self,
        editor: &IdentityEditor,
        can_write: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let note = |text: &'static str| {
            div()
                .text_size(px(chrome::scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(text)
        };
        let section = div()
            .debug_selector(|| "project-commands".into())
            .flex()
            .flex_col()
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(rgb(p.border))
            .child(section_label("Commands", p));
        let Some(rows) = &editor.commands else {
            return section.child(note(
                "This project has saved commands that do not fit here, such as one of several lines. Edit scripts in config.yaml on the hub's machine to change them.",
            ));
        };
        let can_run = self.can_run_commands();
        let rows = rows.iter().enumerate().map(|(ix, row)| {
            let typed = row.typed(cx);
            let saved = editor.commands_base.contains(&typed);
            let run = SavedRun {
                cwd: editor.path.clone(),
                project: editor.path.clone(),
                name: typed.name,
            };
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .w(px(140.))
                        .flex_shrink_0()
                        .debug_selector(move || format!("project-command-name-{ix}"))
                        .child(Input::new(&row.name)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(mono_font())
                        .debug_selector(move || format!("project-command-text-{ix}"))
                        .child(Input::new(&row.command)),
                )
                .child(
                    self.icon_button(
                        SharedString::from(format!("project-command-run-{ix}")),
                        if saved { "Run" } else { "Save to run this" },
                        Icon::empty().path("lucide/play.svg"),
                        can_run && saved,
                    )
                    .debug_selector(move || format!("project-command-run-{ix}"))
                    .when(can_run && saved, |d| {
                        d.on_click(cx.listener(move |this, _, window, cx| {
                            this.run_project_command(run.clone(), window, cx)
                        }))
                    }),
                )
                .child(
                    self.icon_button(
                        SharedString::from(format!("project-command-remove-{ix}")),
                        "Remove",
                        Icon::empty().path("lucide/trash-2.svg"),
                        can_write,
                    )
                    .debug_selector(move || format!("project-command-remove-{ix}"))
                    .when(can_write, |d| {
                        d.on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(rows) = this
                                .projects
                                .editor
                                .as_mut()
                                .and_then(|editor| editor.commands.as_mut())
                                && ix < rows.len()
                            {
                                rows.remove(ix);
                            }
                            cx.notify();
                        }))
                    }),
                )
        });
        section
            .children(rows)
            .child(
                div().flex().child(
                    self.quiet_button(
                        "project-command-add",
                        "Add command",
                        IconName::Plus,
                        can_write,
                    )
                    .debug_selector(|| "project-command-add".into())
                    .when(can_write, |d| {
                        d.on_click(cx.listener(|this, _, window, cx| {
                            let row = CommandRow::new(&Default::default(), window, cx);
                            row.name.update(cx, |input, cx| input.focus(window, cx));
                            if let Some(rows) = this
                                .projects
                                .editor
                                .as_mut()
                                .and_then(|editor| editor.commands.as_mut())
                            {
                                rows.push(row);
                            }
                            cx.notify();
                        }))
                    }),
                ),
            )
            .child(note(
                "Commands you run often, such as a dev server or the tests. Each runs in this folder on the hub's machine, in a terminal of its own that keeps running when its window closes. Never read from the repository; only the hub's owner can change them.",
            ))
    }

    /// The commands the hub runs in the project's new worktrees.
    fn render_project_setup(&self, editor: &IdentityEditor) -> Div {
        let p = self.palette();
        let note = |text: &'static str| {
            div()
                .text_size(px(chrome::scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(text)
        };
        let section = div()
            .debug_selector(|| "project-setup".into())
            .flex()
            .flex_col()
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(rgb(p.border))
            .child(section_label("New worktrees", p));
        let Some(field) = &editor.setup else {
            return section.child(note(
                "One of this project's setup commands has several lines. Edit worktreeSetup in config.yaml on the hub's machine to change it.",
            ));
        };
        section
            .child(
                div()
                    .debug_selector(|| "project-setup-input".into())
                    .font_family(mono_font())
                    .child(Input::new(field)),
            )
            .child(note(
                "Run on the hub's machine in each new worktree, before the agent starts: one command per line, stopping at the first that fails. $SOURCE is this folder and $WORKTREE the new one; script:name runs one of the commands above. Only the hub's owner can change them.",
            ))
    }

    /// The project's pull request provider: automatic (from the remote) or
    /// chosen, which matters when a repository has remotes on both services.
    fn render_project_git(
        &self,
        editor: &IdentityEditor,
        can_write: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let detect = &self.view.workspace.pr_detect;
        let detected = detect.status().filter(
            |s| matches!(s.request, WorkspaceRequest::PrDetect { cwd } if *cwd == editor.path),
        );
        let detected_line = detected.map(|state| {
            if state.loading {
                "Reading the repository's remotes…".to_owned()
            } else if let Some(error) = state.error {
                error.to_owned()
            } else {
                let value = detect.value.as_deref().cloned().unwrap_or_default();
                let candidates = value.candidates;
                match (value.provider.as_deref(), value.repo.as_deref()) {
                    (Some(provider), Some(repo)) if candidates > 1 => format!(
                        "Uses {} ({repo}). This repository also has a remote on another service; choose one to pin it.",
                        wks_native::workspace::pull_requests::provider_label(provider)
                    ),
                    (Some(provider), Some(repo)) => format!(
                        "Uses {} ({repo}).",
                        wks_native::workspace::pull_requests::provider_label(provider)
                    ),
                    _ => value
                        .problem
                        .clone()
                        .unwrap_or_else(|| "No remote on a pull request provider found.".to_owned()),
                }
            }
        });
        let providers = &self.view.workspace.pr_providers;
        let signed_in = providers
            .status()
            .filter(|s| !s.loading)
            .and(providers.value.as_deref())
            .map(|providers| {
                providers
                    .0
                    .iter()
                    .map(|provider| {
                        let label = &provider.label;
                        let cli = &provider.cli;
                        let state = if !provider.available {
                            "not installed"
                        } else if provider.signed_in {
                            "signed in"
                        } else {
                            "not signed in"
                        };
                        format!("{label} ({cli}): {state}")
                    })
                    .collect::<Vec<_>>()
                    .join(" · ")
            });
        let choices = GitSettings::PROVIDERS.iter().map(|(id, label)| {
            let selected = editor.git_provider == *id;
            let id = (*id).to_owned();
            let selector = format!("project-git-{}", if id.is_empty() { "auto" } else { &id });
            let button = if selected {
                self.primary_button(SharedString::from(selector.clone()), *label, can_write)
            } else {
                self.button(SharedString::from(selector.clone()), *label, can_write)
            };
            button
                .debug_selector(move || selector.clone())
                .when(can_write, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(editor) = this.projects.editor.as_mut() {
                            editor.git_provider = id.clone();
                        }
                        cx.notify();
                    }))
                })
        });
        div()
            .debug_selector(|| "project-git".into())
            .flex()
            .flex_col()
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(rgb(p.border))
            .child(section_label("Pull requests", p))
            .child(div().flex().flex_wrap().gap_2().children(choices))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(chrome::scale::META))
                            .text_color(rgb(p.muted))
                            .child("Remote"),
                    )
                    .child(
                        div()
                            .w(px(180.))
                            .debug_selector(|| "project-git-remote".into())
                            .child(Input::new(&editor.remote)),
                    ),
            )
            .children(detected_line.map(|line| {
                div()
                    .text_size(px(chrome::scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(line)
            }))
            .children(signed_in.map(|line| {
                div()
                    .text_size(px(chrome::scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(line)
            }))
    }
}
