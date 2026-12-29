//! Where chat links lead: the system browser for web links, and an editor
//! for files and a viewer for images. Files are read and written on the
//! session's machine by the connected hub (`file-preview` / `file-save`
//! requests), never on this client's disk.
//!
//! The editor is one [`PreviewPane`] per window. In the main window it docks
//! beside the conversation when there is room and covers it as a modal sheet
//! when there is not; "Pop out" moves it into a window of its own. Markdown
//! documents open rendered, with their source one toggle away. A file
//! explorer beside the source lists the session's folder. Unsaved edits are
//! never dropped silently: opening another file, closing, or a new chat link
//! asks first, and a save refuses to overwrite a file that changed on disk.
//! A linked machine's files are read there and never edited from here.
use super::portrait::Dock;
use super::workspace::project_search::{self, ProjectSearch};
use super::*;
use gpui::{AnyElement, KeyDownEvent, Pixels, Subscription, WeakEntity, WindowHandle, deferred};
use gpui_component::Root;
use gpui_component::input::{Input, InputEvent, InputState, Position};
use gpui_component::text::{LinkClickFn, TextViewHandle};
use std::collections::BTreeSet;
use wks_native::{
    conversation::links::{self, DocumentLink, FileKind, FileTarget, Link},
    requests::Slot,
    requests::WorkspaceRequest,
    topology::federation as fed,
    workspace::files::{FilePreview, Pictures as DocumentPictures, SaveOutcome},
};

const KEY: &str = "file-preview";

/// The viewer's file: the `file-preview` slot as a pane holds it.
pub(in crate::ui) type PreviewState = Slot<FilePreview, WorkspaceRequest>;
/// The conversation keeps at least this much width beside a docked viewer.
pub(in crate::ui) const MIN_CHAT_BESIDE: f32 = 400.;
/// Rendered documents keep a comfortable reading measure.
const READING_WIDTH: f32 = 760.;
/// How long the viewer takes to slide in from the right.
const SLIDE: std::time::Duration = std::time::Duration::from_millis(240);
/// The explorer column beside the source.
const EXPLORER_WIDTH: f32 = 240.;

/// Fast start, gentle stop, without ease-out-quint's front-loading (most of
/// its travel lands in the first frame or two, which reads as a pop).
fn ease_out_cubic(t: f32) -> f32 {
    1. - (1. - t).powi(3)
}

/// How a pane is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Presentation {
    /// Modal, over the conversation (narrow windows).
    Sheet,
    /// Beside the conversation, which stays usable.
    Docked,
    /// The root of its own window.
    Window,
}

/// What a Markdown file shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Mode {
    Preview,
    Source,
}

/// Viewer state the workspace owns: the main window's pane and the popped
/// out window, at most one of which is showing.
#[derive(Default)]
pub(in crate::ui) struct FileViewer {
    pane: Option<Entity<PreviewPane>>,
    popout: Option<Popout>,
    /// Bumped each time the main window's pane opens, so it slides in once
    /// rather than on every file it navigates to.
    opened: u64,
}

struct Popout {
    window: WindowHandle<Root>,
    pane: Entity<PreviewPane>,
}

/// One window's viewer: a snapshot of the request it shows plus the widgets
/// built for that window (source editor, rendered document, image).
pub(in crate::ui) struct PreviewPane {
    workspace: WeakEntity<Workspace>,
    pub(in crate::ui) presentation: Presentation,
    /// Laid-out width, for the document's reading margins.
    width: Pixels,
    state: PreviewState,
    /// Request number whose content the widgets below were built from.
    shown: u64,
    mode: Mode,
    /// Markdown small enough to render (larger documents show source).
    renderable: bool,
    contents: SharedString,
    editor: Option<Entity<InputState>>,
    image: Option<(Arc<gpui::Image>, u64, u64)>,
    document: Option<TextViewHandle>,
    /// A refused link or missing heading, shown under the header.
    notice: Option<SharedString>,
    /// Files this pane navigated away from, for Back.
    history: Vec<FileTarget>,
    /// The next request was issued from this pane (a link or Back).
    navigation: Option<Navigation>,
    /// New content arrived; the window should focus it.
    wants_focus: bool,
    focus: FocusHandle,
    /// Keep the discovery identity fixed until the platform watch attaches.
    title_ready: bool,
    /// The file as loaded or last saved; edits are measured against it.
    base: SharedString,
    /// The editor holds text that differs from `base`.
    dirty: bool,
    /// A save from this pane is on its way; the answer is the first newer
    /// `file-save` state for this path.
    saving: Option<SaveTicket>,
    conflict: Option<Conflict>,
    /// What runs once unsaved edits are saved or discarded.
    pending: Option<Pending>,
    /// A newer file (a chat link) that arrived while edits were unsaved.
    deferred: Option<PreviewState>,
    /// A quiet confirmation ("Saved") under the header.
    note: Option<SharedString>,
    explorer: ExplorerState,
    /// Text search in the explorer's folder.
    pub(in crate::ui) search: ProjectSearch,
    /// Where the cursor was put since the file was asked for: the header
    /// names this line, not the one of the request.
    moved: Option<(u32, Option<u32>)>,
    _editor_watch: Option<Subscription>,
    /// The next redraw for a loading spinner on screen.
    loop_ticker: motion::Ticker,
    /// The document as the renderer takes it (front matter and footnotes
    /// rewritten; see `wks_native::conversation::document`), with the text it was made from.
    rendered: (SharedString, SharedString),
    /// A link asked for a heading of another document: its path and slug,
    /// scrolled to once that document has been parsed.
    pending_heading: Option<(String, String)>,
    pictures: Pictures,
}

/// The shown document's own image files, drawn inline once read from the
/// session's machine.
#[derive(Default)]
struct Pictures {
    /// Each picture's source as the document writes it, and the absolute
    /// path it means.
    wanted: Vec<(String, String)>,
    /// Those read so far, by source as written. Replaced whole when it
    /// changes: the renderer redraws for a new set, not a changed one.
    loaded: Option<Arc<HashMap<String, Arc<gpui::Image>>>>,
    /// The request whose answer is already in `loaded`.
    seen: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::ui) enum Navigation {
    Forward,
    Back,
}

#[derive(Clone, Debug)]
struct SaveTicket {
    path: String,
    /// The newest `file-save` request number when this save was asked for.
    after: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Conflict {
    /// The file on disk is no longer what the editor loaded.
    Changed { current: String },
    /// It could not be read back (deleted, moved, unreadable).
    Unreadable { error: String },
}

#[derive(Clone, Debug)]
pub(in crate::ui) enum Pending {
    Open(FileTarget, Navigation),
    Back,
    Close,
    /// Show `deferred`.
    Replace,
    /// Close the window of this one chat.
    CloseChat,
    /// Close the main window (quit), after the user decides.
    CloseWindow,
    FinishUpdate,
}

/// The explorer column of a pane.
#[derive(Clone, Debug, Default)]
pub(in crate::ui) struct ExplorerState {
    pub open: bool,
    pub root: String,
    pub expanded: BTreeSet<String>,
    /// The session whose folder it was last opened on: the pane's own when
    /// empty.
    session: String,
}

/// Everything a pane carries when it moves between windows.
#[derive(Clone)]
pub(in crate::ui) struct Snapshot {
    state: PreviewState,
    mode: Mode,
    history: Vec<FileTarget>,
    /// Editor text and its base, when the editor holds a file.
    edit: Option<(String, SharedString)>,
    explorer: ExplorerState,
    search: project_search::Kept,
}

impl PreviewPane {
    fn new(
        workspace: WeakEntity<Workspace>,
        presentation: Presentation,
        state: &PreviewState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut pane = Self {
            workspace,
            presentation,
            width: px(READING_WIDTH),
            state: state.clone(),
            shown: 0,
            mode: Mode::Source,
            renderable: false,
            contents: SharedString::default(),
            editor: None,
            image: None,
            document: None,
            notice: None,
            history: vec![],
            navigation: None,
            wants_focus: true,
            focus: cx.focus_handle(),
            title_ready: presentation != Presentation::Window,
            base: SharedString::default(),
            dirty: false,
            saving: None,
            conflict: None,
            pending: None,
            deferred: None,
            note: None,
            explorer: ExplorerState::default(),
            search: ProjectSearch::new(window, cx),
            moved: None,
            _editor_watch: None,
            loop_ticker: Default::default(),
            rendered: Default::default(),
            pending_heading: None,
            pictures: Pictures::default(),
        };
        pane.load(state, window, cx);
        pane
    }

    /// The file shown; `None` for an editor opened on a folder only.
    fn target(&self) -> Option<&FileTarget> {
        match &self.state.request {
            Some(WorkspaceRequest::FilePreview { target, .. }) if self.state.number != 0 => {
                Some(target)
            }
            _ => None,
        }
    }

    /// A pane with no file yet: the editor opened on its explorer.
    fn folder_only(&self) -> bool {
        self.state.number == 0
    }

    /// The linked machine the file or folder shown is on: only read here.
    fn elsewhere(&self) -> Option<&str> {
        fed::machine_of(
            self.target()
                .map_or(self.explorer.root.as_str(), |t| t.path.as_str()),
        )
    }

    pub(in crate::ui) fn dirty(&self) -> bool {
        self.dirty && self.editor.is_some()
    }

    pub(in crate::ui) fn snapshot(&self, cx: &App) -> Snapshot {
        Snapshot {
            state: self.state.clone(),
            mode: self.mode,
            history: self.history.clone(),
            edit: self
                .editor
                .as_ref()
                .filter(|_| self.shown == self.state.number)
                .map(|e| (e.read(cx).value().to_string(), self.base.clone())),
            explorer: self.explorer.clone(),
            search: self.search.kept(cx),
        }
    }

    /// Rebuild from another window's pane, keeping unsaved edits.
    fn restore(&mut self, snapshot: Snapshot, window: &mut Window, cx: &mut Context<Self>) {
        self.history = snapshot.history;
        self.explorer = snapshot.explorer;
        self.restore_search(snapshot.search, window, cx);
        if let (Some((text, base)), Some(editor)) = (snapshot.edit, self.editor.clone()) {
            self.base = base;
            self.contents = text.clone().into();
            editor.update(cx, |editor, cx| editor.set_value(text, window, cx));
            self.dirty = editor.read(cx).value() != self.base;
        }
        self.set_mode(snapshot.mode, window, cx);
    }

    fn session(&self) -> &str {
        match &self.state.request {
            Some(WorkspaceRequest::FilePreview { session, .. }) => session,
            _ => "",
        }
    }

    /// A Markdown document whose rendered preview can be shown.
    pub(in crate::ui) fn previewable(&self) -> bool {
        self.renderable && self.editor.is_some()
    }

    pub(in crate::ui) fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
            || self.search.focused(window, cx)
            || self
                .editor
                .as_ref()
                .is_some_and(|e| e.read(cx).focus_handle(cx).contains_focused(window, cx))
    }

    /// Focus what the keyboard should drive: the source editor, or the pane
    /// itself (document scrolling, Esc) while loading or previewing.
    pub(in crate::ui) fn focus_content(&self, window: &mut Window, cx: &App) {
        match (&self.editor, self.mode) {
            (Some(editor), Mode::Source) if self.shown == self.state.number => {
                editor.read(cx).focus_handle(cx).focus(window)
            }
            _ => window.focus(&self.focus),
        }
    }

    /// Adopt a newer state of the request, or a new request. Widgets are
    /// rebuilt only when a request finishes loading.
    fn load(&mut self, state: &PreviewState, window: &mut Window, cx: &mut Context<Self>) {
        // A file the user did not ask for from here (a chat link) waits while
        // edits are unsaved; the pane asks what to do with them first.
        if state.number != self.state.number && self.dirty() && self.navigation.is_none() {
            self.deferred = Some(state.clone());
            if !matches!(
                self.pending,
                Some(
                    Pending::Close
                        | Pending::CloseChat
                        | Pending::CloseWindow
                        | Pending::FinishUpdate
                )
            ) {
                self.pending = Some(Pending::Replace);
            }
            cx.notify();
            return;
        }
        if state.number != self.state.number {
            self.notice = None;
            let previous = self.target().cloned().filter(|_| self.shown != 0);
            match self.navigation.take() {
                Some(Navigation::Forward) => self.history.extend(previous),
                Some(Navigation::Back) => {}
                None => self.history.clear(),
            }
            // The previous file's widgets go now, not when the next one
            // loads: focus must never rest on an editor no longer shown.
            let focused = self.has_focus(window, cx) && !self.search.focused(window, cx);
            self.clear_content();
            if focused {
                window.focus(&self.focus);
            }
        }
        self.state = state.clone();
        cx.notify();
        if state.loading || state.number == self.shown {
            return;
        }
        self.clear_content();
        self.shown = state.number;
        self.wants_focus = true;
        if state.error.is_some() {
            return;
        }
        let Some(target) = self.target().cloned() else {
            return;
        };
        if self.presentation == Presentation::Window && self.title_ready {
            window.set_window_title(&popout_title(target.name()));
        }
        // A heading was wanted in some other file than the one that came.
        if self
            .pending_heading
            .as_ref()
            .is_some_and(|(path, _)| *path != target.path)
        {
            self.pending_heading = None;
        }
        match target.kind {
            FileKind::Text => {
                let contents = state
                    .value
                    .as_deref()
                    .and_then(|p| p.contents.clone())
                    .unwrap_or_default();
                let markdown = target.markdown();
                self.renderable = markdown && contents.len() <= links::MAX_RENDERED_MARKDOWN_BYTES;
                if markdown && !self.renderable {
                    self.notice = Some(
                        format!(
                            "This document is {}; Markdown renders up to {}, so it opens as source.",
                            links::size(contents.len() as u64),
                            links::size(links::MAX_RENDERED_MARKDOWN_BYTES as u64)
                        )
                        .into(),
                    );
                }
                // A line anchor is a request for that line: it opens the
                // source there. Otherwise documents open rendered.
                self.mode = if self.renderable && target.line.is_none() {
                    Mode::Preview
                } else {
                    Mode::Source
                };
                self.contents = contents.clone().into();
                self.base = self.contents.clone();
                if self.renderable {
                    self.pictures.wanted =
                        wks_native::conversation::document::images(&target.path, &contents);
                    if !self.pictures.wanted.is_empty() {
                        let paths = self
                            .pictures
                            .wanted
                            .iter()
                            .map(|(_, p)| p.clone())
                            .collect();
                        let workspace = self.workspace.clone();
                        // Deferred: the workspace is delivering this file.
                        cx.defer(move |cx| {
                            let _ = workspace.update(cx, |ws, cx| {
                                ws.request(WorkspaceRequest::DocumentImages { paths }, cx)
                            });
                        });
                    }
                }
                let language = target.language();
                let editor = cx.new(|cx| {
                    InputState::new(window, cx)
                        .code_editor(language)
                        .line_number(true)
                        .searchable(true)
                        .soft_wrap(false)
                        .default_value(contents)
                });
                self._editor_watch = Some(cx.subscribe(&editor, |this, editor, event, cx| {
                    if matches!(event, InputEvent::Change) {
                        let dirty = editor.read(cx).value() != this.base;
                        if dirty != this.dirty {
                            this.dirty = dirty;
                            this.note = None;
                            this.workspace_notify(cx);
                        }
                        cx.notify();
                    }
                }));
                self.editor = Some(editor);
                self.place_cursor(target.line, target.column, window, cx);
            }
            FileKind::Image => {
                if let Some(picture) = state.value.as_deref().and_then(|p| p.image.as_ref()) {
                    let image = Arc::new(gpui::Image::from_bytes(
                        gpui::ImageFormat::Png,
                        picture.png.as_ref().clone(),
                    ));
                    self.image = Some((image, picture.width, picture.height));
                }
            }
        }
    }

    fn clear_content(&mut self) {
        self.shown = 0;
        self.moved = None;
        self.editor = None;
        self._editor_watch = None;
        self.base = SharedString::default();
        self.dirty = false;
        self.conflict = None;
        self.note = None;
        self.saving = None;
        self.image = None;
        self.document = None;
        self.contents = SharedString::default();
        self.rendered = Default::default();
        self.pictures = Pictures::default();
        self.renderable = false;
        self.mode = Mode::Source;
    }

    /// Pictures the shown document asked for have been read.
    pub(in crate::ui) fn receive_pictures(
        &mut self,
        state: &Slot<DocumentPictures, WorkspaceRequest>,
        cx: &mut Context<Self>,
    ) {
        let Some(WorkspaceRequest::DocumentImages { paths }) = &state.request else {
            return;
        };
        if state.loading
            || state.number <= self.pictures.seen
            || self.pictures.wanted.is_empty()
            || !self
                .pictures
                .wanted
                .iter()
                .map(|(_, path)| path)
                .eq(paths.iter())
        {
            return;
        }
        self.pictures.seen = state.number;
        let loaded: HashMap<String, Arc<gpui::Image>> = self
            .pictures
            .wanted
            .iter()
            .filter_map(|(written, path)| {
                let picture = state.value.as_deref()?.0.get(path.as_str())?.as_ref()?;
                let bytes = picture.png.as_ref().clone();
                Some((
                    written.clone(),
                    Arc::new(gpui::Image::from_bytes(gpui::ImageFormat::Png, bytes)),
                ))
            })
            .collect();
        if !loaded.is_empty() {
            self.pictures.loaded = Some(Arc::new(loaded));
            cx.notify();
        }
    }

    /// Scroll to the heading a link into this document asked for, once the
    /// document has been parsed.
    fn settle_pending_heading(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, _)) = &self.pending_heading else {
            return;
        };
        if self.state.loading || self.state.number != self.shown {
            return;
        }
        if self.target().is_none_or(|t| t.path != *path) {
            // Still showing the document the link was in.
            return;
        }
        if self.mode != Mode::Preview {
            // It opened as source (too large to render): no headings.
            self.pending_heading = None;
            return;
        }
        let Some(document) = self.document.clone().filter(|d| d.parsed(cx)) else {
            return;
        };
        if document.block_count(cx) == 0 {
            // Parsed, but its list is sized by the render that follows this
            // one; a scroll now would be dropped. Look again next frame.
            cx.on_next_frame(window, |_, _, cx| cx.notify());
            return;
        }
        if let Some((_, slug)) = self.pending_heading.take() {
            self.scroll_to_heading(&slug, cx);
        }
    }

    /// The request this pane was waiting for will never arrive here.
    fn interrupt(&mut self, cx: &mut Context<Self>) {
        if self.state.loading {
            self.state.loading = false;
            self.state.error = Some(
                "Loading stopped before the file arrived (the session changed). Open the link again."
                    .into(),
            );
            self.navigation = None;
            cx.notify();
        }
    }

    /// Put the source cursor (and active-line band) on a 1-based line.
    fn place_cursor(
        &self,
        line: Option<u32>,
        column: Option<u32>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(editor) = &self.editor else {
            return;
        };
        let position = Position::new(
            line.unwrap_or(1).saturating_sub(1),
            column.unwrap_or(1).saturating_sub(1),
        );
        move_cursor(editor, position, window, cx);
        if line.is_some() {
            reveal(editor.downgrade(), position, 2, window);
        }
    }

    pub(in crate::ui) fn set_mode(
        &mut self,
        mode: Mode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if mode == self.mode || (mode == Mode::Preview && !self.previewable()) {
            return;
        }
        let focused = self.has_focus(window, cx) && !self.search.focused(window, cx);
        self.mode = mode;
        // The rendered document shows the text being edited.
        if mode == Mode::Preview
            && let Some(editor) = &self.editor
        {
            self.contents = editor.read(cx).value().clone();
        }
        if focused {
            self.focus_content(window, cx);
        }
        cx.notify();
    }

    /// Show the source at a line of this same document.
    fn show_line(
        &mut self,
        line: u32,
        column: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.go_to_line(line, column, window, cx);
        self.focus_content(window, cx);
    }

    fn go_to_line(
        &mut self,
        line: u32,
        column: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_mode(Mode::Source, window, cx);
        self.place_cursor(Some(line), column, window, cx);
        self.moved = Some((line, column));
        cx.notify();
    }

    /// Say something in the window this editor is in.
    pub(in crate::ui) fn explain(&mut self, text: &'static str, cx: &mut Context<Self>) {
        if self.presentation == Presentation::Window {
            self.notice = Some(text.into());
            cx.notify();
        } else {
            self.workspace_call_app(cx, move |ws, cx| {
                ws.extras.notice = text.into();
                cx.notify();
            });
        }
    }

    /// Show a line of a file: by moving there when it is the file already
    /// open (and maybe edited), else by opening it. `also` is another path
    /// to the same file.
    pub(in crate::ui) fn open_place(
        &mut self,
        target: FileTarget,
        also: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let named = |path: &str| {
            let path = links::normalize(path);
            path == links::normalize(&target.path)
                || also.as_deref().is_some_and(|p| path == links::normalize(p))
        };
        let open = self.editor.is_some()
            && self.shown == self.state.number
            && self.target().is_some_and(|t| named(&t.path));
        match target.line.filter(|_| open) {
            Some(line) => self.go_to_line(line, target.column, window, cx),
            None => self.open_guarded(target, Navigation::Forward, window, cx),
        }
    }

    pub(in crate::ui) fn workspace(&self) -> Option<Entity<Workspace>> {
        self.workspace.upgrade()
    }

    pub(in crate::ui) fn explorer_root(&self) -> &str {
        &self.explorer.root
    }

    /// Ctrl+F from the document: search its source.
    fn find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.clone() else {
            return;
        };
        self.set_mode(Mode::Source, window, cx);
        // Opened directly, not by dispatching `Search`: the source editor is
        // not in the rendered dispatch tree until the next frame, and an
        // action dispatched before then never reaches it. Search focuses
        // its own query field.
        editor.update(cx, |editor, cx| editor.open_search(window, cx));
    }

    /// A link clicked inside the rendered document.
    pub(in crate::ui) fn follow_link(
        &mut self,
        raw: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.target().cloned() else {
            return;
        };
        self.notice = None;
        match links::classify_in_document(&target.path, raw) {
            DocumentLink::Heading(slug) => self.scroll_to_heading(&slug, cx),
            DocumentLink::Line(line, column) => self.show_line(line, column, window, cx),
            DocumentLink::Other(Link::Web(url)) => cx.open_url(&url),
            DocumentLink::Other(Link::Anchor) => {}
            DocumentLink::Other(Link::Refused(message)) => self.notice = Some(message.into()),
            DocumentLink::Other(Link::Commit(_) | Link::Reference(_) | Link::Ticket(_)) => {
                self.notice = Some("Commit, issue and ticket links open from the chat.".into())
            }
            DocumentLink::Other(Link::File(next)) => {
                // `other.md#heading`: scroll there once that file is shown.
                self.pending_heading = (next.line.is_none() && next.markdown())
                    .then(|| links::heading_fragment(raw))
                    .flatten()
                    .map(|slug| (next.path.clone(), slug));
                self.open_guarded(next, Navigation::Forward, window, cx);
            }
        }
        cx.notify();
    }

    /// Read another file from the same session through the workspace.
    fn open(&mut self, target: FileTarget, navigation: Navigation, cx: &mut Context<Self>) {
        // The tree may be another session's than the file shown beside it, and
        // that session's machine is where its files are.
        let session = [self.session(), self.explorer.session.as_str()]
            .into_iter()
            .find(|session| fed::same_machine(session, &target.path))
            .unwrap_or(self.session())
            .to_owned();
        let result = self
            .workspace
            .update(cx, |ws, cx| ws.request_preview(&session, target, cx))
            .unwrap_or_else(|_| Err("The workspace closed.".into()));
        match result {
            Ok(()) => self.navigation = Some(navigation),
            Err(message) => self.notice = Some(message.into()),
        }
    }

    fn back(&mut self, cx: &mut Context<Self>) {
        if let Some(target) = self.history.pop() {
            self.open(target, Navigation::Back, cx);
            cx.notify();
        }
    }

    /// Open another file from this pane, asking first about unsaved edits.
    fn open_guarded(
        &mut self,
        target: FileTarget,
        navigation: Navigation,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.target().is_some_and(|t| t.path == target.path) && target.line.is_none() {
            return;
        }
        if self.dirty() {
            self.pending = Some(Pending::Open(target, navigation));
            cx.notify();
            return;
        }
        self.open(target, navigation, cx);
    }

    fn back_guarded(&mut self, cx: &mut Context<Self>) {
        if self.dirty() {
            self.pending = Some(Pending::Back);
            cx.notify();
            return;
        }
        self.back(cx);
    }

    /// Ask about unsaved edits before closing; `false` when it must wait.
    pub(in crate::ui) fn guard_close(&mut self, then: Pending, cx: &mut Context<Self>) -> bool {
        if !self.dirty() {
            return true;
        }
        self.pending = Some(then);
        cx.notify();
        false
    }

    /// Repaint the workspace (its window shows this pane's unsaved state).
    fn workspace_notify(&self, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        cx.defer(move |cx| {
            let _ = workspace.update(cx, |_, cx| cx.notify());
        });
    }

    /// Write the editor's text through the hub. `force` skips the check
    /// that the file still holds what the editor loaded.
    pub(in crate::ui) fn save(&mut self, force: bool, cx: &mut Context<Self>) {
        let (Some(editor), Some(target)) = (self.editor.clone(), self.target().cloned()) else {
            return;
        };
        if self.elsewhere().is_some()
            || self.saving.is_some()
            || (!self.dirty() && !force && self.conflict.is_none())
        {
            return;
        }
        let text = editor.read(cx).value().to_string();
        let session = self.session().to_owned();
        let base = self.base.to_string();
        let result = self
            .workspace
            .update(cx, |ws, cx| {
                ws.save_file(&session, &target.path, text, base, force, cx)
            })
            .unwrap_or_else(|_| Err("The workspace closed.".into()));
        match result {
            Ok(after) => {
                self.saving = Some(SaveTicket {
                    path: target.path.clone(),
                    after,
                });
                self.notice = None;
                self.note = None;
                if force {
                    self.conflict = None;
                }
            }
            Err(message) => self.notice = Some(message.into()),
        }
        cx.notify();
    }

    /// The answer to this pane's save, when `state` is it.
    pub(in crate::ui) fn save_result(
        &mut self,
        state: &Slot<SaveOutcome, WorkspaceRequest>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ticket) = &self.saving else {
            return;
        };
        let Some(WorkspaceRequest::SaveFile { path, .. }) = &state.request else {
            return;
        };
        if state.loading || state.number <= ticket.after || path != &ticket.path {
            return;
        }
        self.saving = None;
        if let Some(error) = &state.error {
            self.notice = Some(format!("Couldn’t save: {error}").into());
            // A save that will not happen does not carry out what waited on it.
            cx.notify();
            return;
        }
        let outcome = state
            .value
            .as_deref()
            .cloned()
            .unwrap_or_else(|| SaveOutcome::Unreadable("The file could not be read.".into()));
        if let SaveOutcome::Saved(saved) = outcome {
            self.base = saved.into();
            self.dirty = self
                .editor
                .as_ref()
                .is_some_and(|e| e.read(cx).value() != self.base);
            self.conflict = None;
            self.note = Some("Saved".into());
            self.workspace_notify(cx);
            if !self.dirty
                && let Some(pending) = self.pending.take()
            {
                self.resolve(pending, window, cx);
            }
        } else if let SaveOutcome::Changed(current) = outcome {
            self.conflict = Some(Conflict::Changed { current });
        } else if let SaveOutcome::Unreadable(error) = outcome {
            self.conflict = Some(Conflict::Unreadable { error });
        }
        cx.notify();
    }

    /// Replace the edits with the file as it is now on disk.
    fn reload_from_conflict(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Conflict::Changed { current }) = self.conflict.take() else {
            return;
        };
        if let Some(editor) = self.editor.clone() {
            self.base = current.clone().into();
            self.contents = self.base.clone();
            editor.update(cx, |editor, cx| editor.set_value(current, window, cx));
            self.dirty = false;
            self.note = Some("Reloaded from disk".into());
            self.workspace_notify(cx);
        }
        cx.notify();
    }

    /// Unsaved-changes prompt: save first, then continue.
    fn pending_save(&mut self, cx: &mut Context<Self>) {
        self.save(false, cx);
    }

    /// Unsaved-changes prompt: drop the edits and continue.
    fn pending_discard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        if let Some(editor) = self.editor.clone() {
            let base = self.base.to_string();
            editor.update(cx, |editor, cx| editor.set_value(base, window, cx));
        }
        self.dirty = false;
        self.conflict = None;
        self.workspace_notify(cx);
        self.resolve(pending, window, cx);
    }

    #[cfg(test)]
    pub(in crate::ui) fn forget_edits_for_tests(&mut self) {
        self.dirty = false;
    }

    /// Unsaved-changes prompt: keep editing; a waiting chat link is dropped,
    /// and an update armed to install on quit is withdrawn.
    fn pending_cancel(&mut self, cx: &mut Context<Self>) {
        match self.pending.take() {
            Some(Pending::FinishUpdate) => {
                self.workspace_call_app(cx, |ws, cx| ws.cancel_update(cx));
            }
            // "Keep them running" was for the close that is now off.
            Some(Pending::CloseWindow) => wks_native::embedded::stop_keeping_agents(),
            _ => {}
        }
        if let Some(state) = self.deferred.take() {
            // Mark it handled so it does not come back on the next update.
            let number = state.number;
            self.workspace_call_app(cx, move |ws, _| {
                ws.chat.dismissed.insert(KEY.into(), number);
            });
        }
        cx.notify();
    }

    fn resolve(&mut self, pending: Pending, window: &mut Window, cx: &mut Context<Self>) {
        match pending {
            Pending::Open(target, navigation) => self.open(target, navigation, cx),
            Pending::Back => self.back(cx),
            Pending::Close => self.close(window, cx),
            Pending::Replace => {
                if let Some(state) = self.deferred.take() {
                    self.load(&state, window, cx);
                }
            }
            Pending::FinishUpdate => {
                self.workspace_call(window, cx, |ws, window, cx| ws.install_update(window, cx))
            }
            Pending::CloseChat => self.workspace_call(window, cx, |ws, window, cx| {
                let me = cx.entity_id();
                ws.tell_window(window, cx, move |this, _, cx| {
                    this.chat_window_answered(me, cx)
                });
            }),
            Pending::CloseWindow => {
                self.workspace_call(window, cx, |ws, window, cx| ws.close_when_saved(window, cx))
            }
        }
        cx.notify();
    }

    /// Run `f` on the workspace after this update (no window needed).
    fn workspace_call_app(
        &self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Workspace, &mut Context<Workspace>) + 'static,
    ) {
        let workspace = self.workspace.clone();
        cx.defer(move |cx| {
            let _ = workspace.update(cx, f);
        });
    }

    /// Show the explorer rooted at `root` (the session's folder by default).
    pub(in crate::ui) fn show_explorer(&mut self, root: Option<String>, cx: &mut Context<Self>) {
        let root = root
            .filter(|r| !r.is_empty())
            .or_else(|| (!self.explorer.root.is_empty()).then(|| self.explorer.root.clone()))
            .unwrap_or_else(|| {
                self.explorer.session = self.session().to_owned();
                self.default_root(cx)
            });
        if root != self.explorer.root {
            self.explorer.expanded.clear();
            // Reveal the open file's folders.
            if let Some(target) = self.target() {
                let mut dir = links::parent(&target.path);
                while links::within(&root, &dir) && dir.len() > root.len() {
                    self.explorer.expanded.insert(dir.clone());
                    let parent = links::parent(&dir);
                    if parent == dir {
                        break;
                    }
                    dir = parent;
                }
            }
        }
        let moved = root != self.explorer.root;
        self.explorer.root = root.clone();
        self.explorer.open = true;
        if moved {
            self.search_moved(cx);
        }
        self.explore_open_folders(cx);
        // What was listed before may have changed since.
        self.workspace_call_app(cx, move |ws, cx| ws.reread_explorer(&root, cx));
        cx.notify();
    }

    /// The owning session's folder, or the open file's.
    fn default_root(&self, cx: &App) -> String {
        let session = self.session();
        self.workspace
            .upgrade()
            .and_then(|ws| {
                ws.read(cx)
                    .view
                    .sessions
                    .roster
                    .iter()
                    .find(|s| s.id == session)
                    .map(|s| s.folder())
            })
            .filter(|cwd| !cwd.is_empty())
            .or_else(|| self.target().map(|t| links::parent(&t.path)))
            .unwrap_or_default()
    }

    pub(in crate::ui) fn lists_files(&self) -> bool {
        self.explorer.open
    }

    /// List the root and every expanded folder (cached ones return at once).
    fn explore_open_folders(&self, cx: &mut Context<Self>) {
        let mut paths = vec![self.explorer.root.clone()];
        paths.extend(self.explorer.expanded.iter().cloned());
        self.workspace_call_app(cx, move |ws, cx| {
            for path in &paths {
                ws.explore(path, cx);
            }
        });
    }

    fn toggle_explorer(&mut self, cx: &mut Context<Self>) {
        if self.explorer.open {
            self.explorer.open = false;
            cx.notify();
        } else {
            self.show_explorer(None, cx);
        }
    }

    fn explorer_row(
        &mut self,
        row: &explorer::TreeRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if row.entry.dir {
            if !self.explorer.expanded.remove(&row.entry.path) {
                self.explorer.expanded.insert(row.entry.path.clone());
                let path = row.entry.path.clone();
                self.workspace_call_app(cx, move |ws, cx| ws.explore(&path, cx));
            }
            cx.notify();
            return;
        }
        if let Link::File(target) = links::tool_file("", &row.entry.path, None) {
            self.open_guarded(target, Navigation::Forward, window, cx);
        }
    }

    fn scroll_to_heading(&mut self, slug: &str, cx: &mut Context<Self>) {
        let Some(document) = self.document.clone() else {
            return;
        };
        if slug.is_empty() {
            document.scroll_to_block(0, cx);
            return;
        }
        let headings = document.headings(cx);
        if slug == wks_native::conversation::document::FOOTNOTES_ANCHOR {
            // The list the preview appends; the last heading of that name.
            if let Some((block, ..)) = headings
                .iter()
                .rev()
                .find(|(_, _, text)| text == wks_native::conversation::document::FOOTNOTES_HEADING)
            {
                document.scroll_to_block(*block, cx);
            }
            return;
        }
        let slugs = links::heading_slugs(headings.iter().map(|(_, _, text)| text.as_str()));
        match slugs.iter().position(|s| s == slug) {
            Some(i) => document.scroll_to_block(headings[i].0, cx),
            None => self.notice = Some(format!("No heading “#{slug}” in this document.").into()),
        }
    }

    /// Arrow, page and Home/End keys scroll the rendered document.
    fn scroll_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let Some(document) = self.document.clone().filter(|_| self.mode == Mode::Preview) else {
            return false;
        };
        let m = &event.keystroke.modifiers;
        if m.control || m.alt || m.platform || m.function {
            return false;
        }
        let page = document.viewport_height(cx).max(px(120.)) * 0.85;
        let line = px(48.);
        match (event.keystroke.key.as_str(), m.shift) {
            ("down", _) => document.scroll_by(line, cx),
            ("up", _) => document.scroll_by(-line, cx),
            ("pagedown", _) | ("space", false) => document.scroll_by(page, cx),
            ("pageup", _) | ("space", true) => document.scroll_by(-page, cx),
            ("home", _) => document.scroll_to_block(0, cx),
            ("end", _) => document.scroll_to_block(usize::MAX, cx),
            _ => return false,
        }
        cx.notify();
        true
    }

    /// Run a workspace action after this pane's update ends (the action
    /// reads or replaces the pane). From a popped-out window it runs in the
    /// main window, where the workspace's focus lives.
    fn workspace_call(
        &self,
        window: &mut Window,
        cx: &mut App,
        f: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        if self.presentation == Presentation::Window {
            let main = workspace.read(cx).main_window;
            cx.defer(move |cx| {
                if let Some(main) = main {
                    let _ = main.update(cx, |_, window, cx| {
                        workspace.update(cx, |ws, cx| f(ws, window, cx))
                    });
                }
            });
        } else {
            window.defer(cx, move |window, cx| {
                workspace.update(cx, |ws, cx| f(ws, window, cx))
            });
        }
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.guard_close(Pending::Close, cx) {
            return;
        }
        if self.presentation == Presentation::Window {
            window.remove_window();
        }
        self.workspace_call(window, cx, |ws, window, cx| {
            ws.close_file_viewer(window, cx)
        });
    }

    fn render_body(
        &mut self,
        p: Palette,
        text_size: f32,
        style: Option<gpui_component::text::TextViewStyle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.folder_only() {
            return div()
                .debug_selector(|| "file-viewer-empty".into())
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .p_6()
                .text_size(px(scale::BODY))
                .text_color(rgb(p.muted))
                .child(Icon::new(IconName::FolderOpen).size(px(icon_size::HERO)))
                .child("Choose a file in the explorer to open it here.")
                .into_any_element();
        }
        let target = self.target().cloned();
        let name = target
            .as_ref()
            .map(|t| t.name().to_owned())
            .unwrap_or_default();
        if let Some(error) = &self.state.error {
            return div()
                .debug_selector(|| "file-viewer-error".into())
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .p_6()
                .child(
                    Icon::new(IconName::TriangleAlert)
                        .size(px(icon_size::HERO))
                        .text_color(rgb(p.warning)),
                )
                .child(
                    div()
                        .max_w(px(480.))
                        .text_size(px(scale::BODY))
                        .text_color(rgb(p.text))
                        .child(error.clone()),
                )
                .into_any_element();
        }
        if self.state.loading || self.state.number != self.shown {
            return div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .gap_2()
                .text_size(px(scale::META))
                .text_color(rgb(p.muted))
                .child(brand_spinner(14., p))
                .child(format!("Loading {name}…"))
                .into_any_element();
        }
        if let Some(style) = style {
            if self.rendered.0 != self.contents {
                let rendered =
                    match wks_native::conversation::document::render_source(&self.contents) {
                        std::borrow::Cow::Borrowed(_) => self.contents.clone(),
                        std::borrow::Cow::Owned(text) => text.into(),
                    };
                self.rendered = (self.contents.clone(), rendered);
            }
            let view = TextView::markdown(
                SharedString::from(format!("file-preview-markdown-{}", self.shown)),
                self.rendered.1.clone(),
                window,
                cx,
            )
            .style(style)
            .selectable(true)
            .scrollable(true);
            let document = view.handle();
            self.document = Some(document.clone());
            if self.mode == Mode::Source {
                // Not drawn; constructing it each frame keeps its state.
                return self.render_source(p, text_size, cx);
            }
            let margin = ((self.width - px(READING_WIDTH)) / 2.).max(px(20.));
            return div()
                .id("file-viewer-markdown")
                .debug_selector(|| "file-viewer-markdown".into())
                .flex_1()
                .min_h_0()
                .bg(rgb(p.chat))
                .text_color(rgb(p.prose))
                .text_size(px(text_size))
                .line_height(gpui::relative(1.65))
                // The side margins scroll the document too.
                .on_scroll_wheel(move |event, window, cx| {
                    let bounds = document.viewport_bounds(cx);
                    if !bounds.contains(&event.position) {
                        let delta = event.delta.pixel_delta(window.line_height());
                        document.scroll_by(-delta.y, cx);
                        window.refresh();
                    }
                })
                .child(view.px(margin).pt_4())
                .into_any_element();
        }
        if self.editor.is_some() {
            return self.render_source(p, text_size, cx);
        }
        if let Some((image, ..)) = &self.image {
            return div()
                .debug_selector(|| "file-viewer-image".into())
                .flex_1()
                .min_h_0()
                .p_4()
                .bg(rgb(p.code_block))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    gpui::img(image.clone())
                        .size_full()
                        .object_fit(gpui::ObjectFit::ScaleDown),
                )
                .into_any_element();
        }
        div()
            .flex_1()
            .p_6()
            .text_color(rgb(p.warning))
            .child("This preview could not be displayed.")
            .into_any_element()
    }

    fn render_source(&self, p: Palette, text_size: f32, cx: &App) -> AnyElement {
        let Some(editor) = &self.editor else {
            return div().into_any_element();
        };
        div()
            .id("file-viewer-text")
            .debug_selector(|| "file-viewer-text".into())
            .flex_1()
            .min_h_0()
            .bg(rgb(p.code_block))
            .text_size(px(text_size - 1.))
            .font_family(gpui_component::Theme::global(cx).mono_font_family.clone())
            .child(
                Input::new(editor)
                    .appearance(false)
                    .disabled(self.elsewhere().is_some())
                    .h_full(),
            )
            .into_any_element()
    }

    /// Preview / Source, a segmented control for Markdown documents.
    fn render_modes(&self, p: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let markdown = self.target().is_some_and(FileTarget::markdown)
            && self.editor.is_some()
            && self.state.error.is_none();
        if !markdown {
            return None;
        }
        let segment = |mode: Mode, label: &'static str, enabled: bool| {
            let active = self.mode == mode;
            div()
                .id(match mode {
                    Mode::Preview => "file-viewer-mode-preview",
                    Mode::Source => "file-viewer-mode-source",
                })
                .debug_selector(move || {
                    match mode {
                        Mode::Preview => "file-viewer-mode-preview",
                        Mode::Source => "file-viewer-mode-source",
                    }
                    .into()
                })
                .px_2()
                .py(px(3.))
                .rounded(px(p.control_radius))
                .text_size(px(scale::META))
                .when(active, |d| {
                    d.bg(rgb(p.surface))
                        .text_color(rgb(p.text))
                        .shadow(chrome::floating_shadow(p))
                })
                .when(!active, |d| {
                    d.text_color(rgb(if enabled { p.muted } else { p.disabled }))
                })
                .when(enabled && !active, |d| {
                    d.cursor_pointer()
                        .hover(|s| s.text_color(rgb(p.text)))
                        .on_click(
                            cx.listener(move |this, _, window, cx| this.set_mode(mode, window, cx)),
                        )
                })
                .child(label)
        };
        let shortcut = if cfg!(target_os = "macos") {
            "⌘⇧V"
        } else {
            "Ctrl+Shift+V"
        };
        Some(
            div()
                .id("file-viewer-modes")
                .flex()
                .items_center()
                .gap(px(2.))
                .p(px(2.))
                .rounded(px(p.control_radius + 2.))
                .bg(rgb(p.selected))
                .flex_shrink_0()
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(format!(
                        "Rendered document or its source ({shortcut})"
                    ))
                    .build(window, cx)
                })
                .child(segment(Mode::Preview, "Preview", self.renderable))
                .child(segment(Mode::Source, "Source", true))
                .into_any_element(),
        )
    }
}

impl Render for PreviewPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.loop_ticker
            .arm(window, cx, |this| &mut this.loop_ticker);
        let Some(workspace) = self.workspace.upgrade() else {
            return div().into_any_element();
        };
        if self.presentation == Presentation::Window {
            self.width = window.viewport_size().width;
        }
        self.settle_pending_heading(window, cx);
        // Built in Source mode too: the document's keyed state (parse,
        // scroll position) then survives a round trip through the source.
        let previewing = self.previewable()
            && !self.state.loading
            && self.state.error.is_none()
            && self.state.number == self.shown;
        let pane = cx.entity().downgrade();
        let elsewhere = self.elsewhere().map(str::to_owned);
        let loaded = self.editor.is_some() && self.shown == self.state.number;
        let editable = loaded && elsewhere.is_none();
        let dirty = self.dirty();
        let saving = self.saving.is_some();
        let window_pane = self.presentation == Presentation::Window;
        let (p, text_size, interface_size, style, tree, show_ignored, buttons) = {
            let ws = workspace.read(cx);
            let style = previewing.then(|| {
                let on_link: Arc<LinkClickFn> = Arc::new(move |url, window, cx| {
                    let _ = pane.update(cx, |pane, cx| pane.follow_link(url, window, cx));
                });
                let mut style = ws.markdown_style(on_link, true, cx);
                style.images = self.pictures.loaded.clone();
                style
            });
            let place = if window_pane {
                ws.icon_button(
                    "file-viewer-dock",
                    "Dock beside the chat",
                    IconName::PanelRight,
                    true,
                )
                .debug_selector(|| "file-viewer-dock".into())
            } else {
                ws.icon_button(
                    "file-viewer-popout",
                    "Open in a separate window",
                    IconName::ExternalLink,
                    true,
                )
                .debug_selector(|| "file-viewer-popout".into())
            };
            let tree = self.explorer.open.then(|| {
                ws.explorer
                    .tree(&self.explorer.root, &self.explorer.expanded, false)
            });
            let shortcut = if cfg!(target_os = "macos") {
                "⌘S"
            } else {
                "Ctrl+S"
            };
            let can_save = editable && !saving && (dirty || self.conflict.is_some());
            let buttons = PaneButtons {
                back: ws
                    .icon_button("file-viewer-back", "Back", IconName::ArrowLeft, true)
                    .debug_selector(|| "file-viewer-back".into()),
                files: ws
                    .icon_button(
                        "file-viewer-files",
                        if self.explorer.open {
                            "Hide files"
                        } else {
                            "Show files"
                        },
                        if self.explorer.open {
                            IconName::FolderOpen
                        } else {
                            IconName::Folder
                        },
                        true,
                    )
                    .debug_selector(|| "file-viewer-files".into()),
                save: editable.then(|| {
                    ws.button_style(
                        "file-viewer-save",
                        if saving {
                            "Saving…".to_owned()
                        } else {
                            format!("Save  {shortcut}")
                        },
                        can_save,
                        dirty && !saving,
                    )
                    .debug_selector(|| "file-viewer-save".into())
                }),
                place,
                copy: ws.icon_button("file-viewer-copy", "Copy path", IconName::Copy, true),
                close: ws
                    .icon_button("file-viewer-close", "Close", IconName::Close, true)
                    .debug_selector(|| "file-viewer-close".into()),
                refresh: ws.icon_button(
                    "file-viewer-files-refresh",
                    "Refresh files",
                    IconName::Redo,
                    true,
                ),
                ignored: ws
                    .button_style(
                        "file-viewer-files-ignored",
                        if ws.explorer.show_ignored {
                            "Hide ignored"
                        } else {
                            "Show ignored"
                        },
                        true,
                        false,
                    )
                    .debug_selector(|| "file-viewer-files-ignored".into()),
                prompt: [
                    ws.button_style("file-viewer-prompt-save", "Save", !saving, true)
                        .debug_selector(|| "file-viewer-prompt-save".into()),
                    ws.danger_button("file-viewer-prompt-discard", "Discard changes", !saving)
                        .debug_selector(|| "file-viewer-prompt-discard".into()),
                    ws.button_style("file-viewer-prompt-cancel", "Keep editing", true, false)
                        .debug_selector(|| "file-viewer-prompt-cancel".into()),
                ],
                conflict: [
                    ws.danger_button("file-viewer-overwrite", "Overwrite", !saving)
                        .debug_selector(|| "file-viewer-overwrite".into()),
                    ws.button_style("file-viewer-reload", "Reload from disk", true, false)
                        .debug_selector(|| "file-viewer-reload".into()),
                    ws.button_style("file-viewer-conflict-dismiss", "Keep editing", true, false)
                        .debug_selector(|| "file-viewer-conflict-dismiss".into()),
                ],
            };
            (
                ws.palette(),
                ws.settings.text_size as f32,
                ws.settings.text_size.clamp(12, 20) as f32,
                style,
                tree,
                ws.explorer.show_ignored,
                buttons,
            )
        };
        let body = self.render_body(p, text_size, style, window, cx);
        let PaneButtons {
            back,
            files,
            save,
            place,
            copy,
            close,
            refresh,
            ignored,
            prompt,
            conflict,
        } = buttons;
        let target = self.target().cloned();
        let mut details: Vec<String> = elsewhere
            .iter()
            .map(|machine| format!("On {machine}"))
            .collect();
        if let Some(target) = &target {
            let asked = target.line.map(|line| (line, target.column));
            if let Some((line, column)) = self.moved.or(asked) {
                details.push(match column {
                    Some(column) => format!("Line {line}, column {column}"),
                    None => format!("Line {line}"),
                });
            }
            if let Some((_, width, height)) = &self.image
                && *width > 0
            {
                details.push(format!("{width} × {height}"));
            }
            // The editor's size is what was loaded or last saved.
            let size = if loaded {
                Some(self.base.len() as u64)
            } else {
                self.state
                    .value
                    .as_deref()
                    .and_then(|p| p.size)
                    .filter(|_| !self.state.loading)
            };
            if let Some(size) = size {
                details.push(links::size(size));
            }
            if self.image.is_some() || (loaded && !editable) {
                details.push("Read-only".into());
            } else if saving {
                details.push("Saving…".into());
            } else if dirty {
                details.push("Unsaved changes".into());
            }
        }
        let (title, subtitle, icon) = match &target {
            Some(target) => (
                target.name().to_owned(),
                std::iter::once(fed::there(&target.path))
                    .chain(details.iter().map(String::as_str))
                    .collect::<Vec<_>>()
                    .join(" · "),
                match (&target.kind, target.markdown()) {
                    (FileKind::Image, _) => IconName::GalleryVerticalEnd,
                    (FileKind::Text, true) => IconName::BookOpen,
                    (FileKind::Text, false) => IconName::File,
                },
            ),
            None => (
                chrome::project_label(&self.explorer.root).to_owned(),
                std::iter::once(fed::there(&self.explorer.root))
                    .chain(details.iter().map(String::as_str))
                    .collect::<Vec<_>>()
                    .join(" · "),
                IconName::FolderOpen,
            ),
        };
        let path = fed::there(
            target
                .as_ref()
                .map_or(self.explorer.root.as_str(), |t| t.path.as_str()),
        )
        .to_owned();
        let modes = self.render_modes(p, cx);
        let back = (!self.history.is_empty())
            .then(|| back.on_click(cx.listener(|this, _, _, cx| this.back_guarded(cx))));
        let files = files.on_click(cx.listener(|this, _, _, cx| this.toggle_explorer(cx)));
        let save = save.map(|save| {
            save.on_click(cx.listener(|this, _, _, cx| {
                let force = this.conflict.is_some() && !this.dirty();
                this.save(force, cx)
            }))
        });
        let place = if window_pane {
            place.on_click(cx.listener(|this, _, window, cx| {
                this.workspace_call(window, cx, |ws, window, cx| ws.dock_popout(window, cx));
            }))
        } else {
            place.on_click(cx.listener(|this, _, window, cx| {
                this.workspace_call(window, cx, |ws, window, cx| ws.pop_out(window, cx));
            }))
        };
        let copy = copy.on_click(move |_, _, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(path.clone()))
        });
        let close = close.on_click(cx.listener(|this, _, window, cx| this.close(window, cx)));
        let header = div()
            .px_4()
            .py_3()
            .flex()
            .items_center()
            .gap_2()
            .border_b_1()
            .border_color(rgb(p.border))
            .children(back)
            .child(files)
            .child(
                Icon::new(icon)
                    .size(px(icon_size::XL))
                    .text_color(rgb(p.muted))
                    .flex_shrink_0(),
            )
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
                                    .debug_selector(|| "file-viewer-title".into())
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(scale::LABEL))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(title),
                            )
                            .when(dirty, |d| {
                                d.child(
                                    div()
                                        .debug_selector(|| "file-viewer-dirty".into())
                                        .size(px(7.))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .bg(rgb(p.warning)),
                                )
                            }),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .child(subtitle),
                    ),
            )
            .children(modes)
            .children(save)
            .child(place)
            .child(copy)
            .child(close);
        let banner = |id: &'static str, tone: u32, icon: IconName, text: String| {
            div()
                .debug_selector(move || id.into())
                .px_4()
                .py_2()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .border_b_1()
                .border_color(rgb(p.border))
                .bg(gpui::Hsla::from(rgb(tone)).opacity(0.08))
                .text_size(px(scale::META))
                .child(
                    Icon::new(icon)
                        .size(px(icon_size::MD))
                        .text_color(rgb(tone))
                        .flex_shrink_0(),
                )
                .child(div().flex_1().min_w(px(160.)).child(text))
        };
        let notice = self.notice.clone().map(|notice| {
            div()
                .debug_selector(|| "file-viewer-notice".into())
                .px_4()
                .py_2()
                .flex()
                .items_center()
                .gap_2()
                .border_b_1()
                .border_color(rgb(p.border))
                .text_size(px(scale::META))
                .text_color(rgb(p.warning))
                .child(
                    Icon::new(IconName::Info)
                        .size(px(icon_size::SM))
                        .flex_shrink_0(),
                )
                .child(div().flex_1().min_w_0().child(notice))
        });
        let note = self.note.clone().filter(|_| !dirty).map(|note| {
            div()
                .debug_selector(|| "file-viewer-note".into())
                .px_4()
                .py_1()
                .flex()
                .items_center()
                .gap_2()
                .border_b_1()
                .border_color(rgb(p.border))
                .text_size(px(scale::CAPTION))
                .text_color(rgb(p.success))
                .child(
                    Icon::new(IconName::Check)
                        .size(px(icon_size::SM))
                        .flex_shrink_0(),
                )
                .child(note)
        });
        let name = target
            .as_ref()
            .map(|t| t.name().to_owned())
            .unwrap_or_default();
        let conflict_buttons = conflict;
        let conflict_banner = self.conflict.clone().map(|conflict| {
            let [overwrite, reload, dismiss] = conflict_buttons;
            let text = match &conflict {
                Conflict::Changed { .. } => format!(
                    "{name} changed on disk after you opened it. Overwrite it with your version, or reload theirs (your edits are discarded)."
                ),
                Conflict::Unreadable { error } => format!(
                    "{name} could not be read back before saving ({error}). It may have been moved or deleted. Overwrite to write your version there anyway."
                ),
            };
            banner("file-viewer-conflict", p.warning, IconName::TriangleAlert, text)
                .child(overwrite.on_click(cx.listener(|this, _, _, cx| this.save(true, cx))))
                .when(matches!(conflict, Conflict::Changed { .. }), |d| {
                    d.child(reload.on_click(cx.listener(|this, _, window, cx| {
                        this.reload_from_conflict(window, cx)
                    })))
                })
                .child(dismiss.on_click(cx.listener(|this, _, _, cx| {
                    this.conflict = None;
                    cx.notify();
                })))
        });
        let pending_banner = self.pending.clone().filter(|_| dirty).map(|pending| {
            let [save, discard, cancel] = prompt;
            let next = match &pending {
                Pending::Open(target, _) => format!("before opening {}", target.name()),
                Pending::Back => "before going back".into(),
                Pending::Close | Pending::CloseChat => "before closing".into(),
                Pending::CloseWindow => "before quitting".into(),
                Pending::FinishUpdate => "before installing the update".into(),
                Pending::Replace => match self.deferred.as_ref().map(|s| &s.request) {
                    Some(Some(WorkspaceRequest::FilePreview { target, .. })) => {
                        format!("before opening {} from the chat", target.name())
                    }
                    _ => "before opening another file".into(),
                },
            };
            banner(
                "file-viewer-unsaved",
                p.warning,
                IconName::TriangleAlert,
                format!("{name} has unsaved changes. Save them {next}?"),
            )
            .child(save.on_click(cx.listener(|this, _, _, cx| this.pending_save(cx))))
            .child(
                discard
                    .on_click(cx.listener(|this, _, window, cx| this.pending_discard(window, cx))),
            )
            .child(cancel.on_click(cx.listener(|this, _, _, cx| this.pending_cancel(cx))))
        });
        let searching = self.searching_files(cx);
        let explorer = tree.map(|tree| {
            let pane = cx.entity().downgrade();
            let on_row: explorer::OnRow = std::rc::Rc::new(move |row, window, cx| {
                let _ = pane.update(cx, |pane, cx| pane.explorer_row(row, window, cx));
            });
            let selected = target.as_ref().map(|t| t.path.clone());
            let root = self.explorer.root.clone();
            div()
                .id("file-viewer-explorer")
                .debug_selector(|| "file-viewer-explorer".into())
                .w(px(if searching {
                    // Lines of code need more room than file names.
                    (f32::from(self.width) * 0.5).clamp(EXPLORER_WIDTH, 420.)
                } else {
                    EXPLORER_WIDTH
                }))
                .flex_shrink_0()
                .h_full()
                .flex()
                .flex_col()
                .border_r_1()
                .border_color(rgb(p.border))
                .bg(rgb(p.surface))
                .child(
                    div()
                        .px_3()
                        .py_2()
                        .flex()
                        .items_center()
                        .gap_1()
                        .border_b_1()
                        .border_color(rgb(p.border))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(chrome::scale::CAPTION))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.muted))
                                .child(chrome::project_label(&root).to_uppercase()),
                        )
                        .child(ignored.on_click(cx.listener(move |this, _, _, cx| {
                            this.workspace_call_app(cx, move |ws, cx| {
                                ws.set_show_ignored(!show_ignored, cx)
                            });
                            this.search_soon(cx);
                        })))
                        .child(refresh.on_click(cx.listener(move |this, _, _, cx| {
                            let root = this.explorer.root.clone();
                            this.workspace_call_app(cx, move |ws, cx| {
                                ws.refresh_explorer(&root, cx)
                            });
                            this.explore_open_folders(cx);
                            this.search_now(true, cx);
                        }))),
                )
                .children(self.render_search_field(p, cx))
                .child(if searching {
                    self.render_search_results(p, cx)
                } else {
                    div()
                        .id("file-viewer-explorer-scroll")
                        .flex_1()
                        .min_h_0()
                        .flex()
                        .flex_col()
                        .child(explorer::render_tree(
                            "file-viewer-tree",
                            &tree,
                            selected.as_deref(),
                            &Default::default(),
                            p,
                            on_row,
                        ))
                        .into_any_element()
                })
        });
        div()
            .id("file-viewer")
            .debug_selector(|| "file-viewer".into())
            .size_full()
            .when(!window_pane, |d| {
                d.rounded(px(p.panel_radius))
                    .border_1()
                    .border_color(rgb(p.border))
            })
            .when(self.presentation == Presentation::Sheet, |d| {
                d.shadow(chrome::floating_shadow(p))
            })
            .bg(rgb(p.surface))
            .text_color(rgb(p.text))
            .when(window_pane, |d| {
                d.font_family(gpui_component::Theme::global(cx).font_family.clone())
                    .text_size(px(interface_size))
            })
            .overflow_hidden()
            .flex()
            .flex_col()
            // Inside the main window the shell drops its workspace context
            // while this has focus (always, as a sheet); Tab must not walk
            // focus out to the composer either.
            .key_context("FileViewer")
            .track_focus(&self.focus)
            .on_action(cx.listener(|_, _: &ViewerTab, _, _| {}))
            .on_action(cx.listener(|this, _: &ViewerToggleSource, window, cx| {
                let next = match this.mode {
                    Mode::Preview => Mode::Source,
                    Mode::Source => Mode::Preview,
                };
                this.set_mode(next, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ViewerFind, window, cx| this.find(window, cx)))
            .on_action(cx.listener(|this, _: &SearchProject, window, cx| {
                this.start_project_search(window, cx)
            }))
            .on_action(cx.listener(|this, _: &ViewerSave, _, cx| this.save(false, cx)))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                // A separate window closes like any window; Esc is for the
                // editor's search there.
                if event.keystroke.key == "escape" && this.escape_search(window, cx) {
                    cx.stop_propagation();
                } else if event.keystroke.key == "escape"
                    && this.presentation != Presentation::Window
                {
                    this.close(window, cx);
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if this.scroll_key(event, cx) {
                    cx.stop_propagation();
                }
            }))
            .child(header)
            .children(notice)
            .children(conflict_banner)
            .children(pending_banner)
            .children(note)
            .child(
                div().flex_1().min_h_0().flex().children(explorer).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .flex_col()
                        .child(body),
                ),
            )
            .into_any_element()
    }
}

/// The pane's controls, styled by the workspace before listeners attach.
struct PaneButtons {
    back: Stateful<Div>,
    files: Stateful<Div>,
    save: Option<Stateful<Div>>,
    place: Stateful<Div>,
    copy: Stateful<Div>,
    close: Stateful<Div>,
    refresh: Stateful<Div>,
    ignored: Stateful<Div>,
    prompt: [Stateful<Div>; 3],
    conflict: [Stateful<Div>; 3],
}

impl Workspace {
    /// The main window's viewer is open as a modal sheet.
    pub(in crate::ui) fn viewer_modal(&self, window: &Window) -> bool {
        self.on_screen && self.chat.viewer.pane.is_some() && self.dock(window).is_none()
    }

    /// Keys go to the viewer, not the workspace: it is modal, or focused.
    pub(in crate::ui) fn viewer_owns_keys(&self, window: &Window, cx: &App) -> bool {
        (self.viewer_modal(window) && self.sheet_has_keyboard(window, cx))
            || self.viewer_has_focus(window, cx)
    }

    pub(in crate::ui) fn close_file_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Unsaved edits are never closed away: the editor asks first.
        if let Some(pane) = self.showing_pane()
            && !pane.update(cx, |pane, cx| pane.guard_close(Pending::Close, cx))
        {
            return;
        }
        if let Some(popout) = self.chat.viewer.popout.take() {
            self.chat
                .dismissed
                .insert(KEY.into(), popout.pane.read(cx).state.number);
            // Already removed when its own close button ran; harmless twice.
            let _ = popout
                .window
                .update(cx, |_, window, _| window.remove_window());
        }
        if let Some(pane) = self.chat.viewer.pane.take() {
            let (number, inside) = {
                let pane = pane.read(cx);
                (pane.state.number, pane.has_focus(window, cx))
            };
            self.chat.dismissed.insert(KEY.into(), number);
            self.leave_viewer(inside, window, cx);
        }
        cx.notify();
    }

    /// The main window holds a viewer (docked or as a sheet), which owns the
    /// right-side slot the background-task panel otherwise uses.
    pub(in crate::ui) fn viewer_in_slot(&self) -> bool {
        self.chat.viewer.pane.is_some()
    }

    /// The editor on screen: the popped-out window's, else the main window's.
    pub(in crate::ui) fn showing_pane(&self) -> Option<Entity<PreviewPane>> {
        self.chat
            .viewer
            .popout
            .as_ref()
            .map(|p| p.pane.clone())
            .or_else(|| self.chat.viewer.pane.clone())
    }

    /// The main window is closing. `false` keeps it open while the app asks
    /// about agents and commands still at work, or the editor about unsaved
    /// edits (their answers then close it).
    pub fn confirm_window_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.commit_archives(cx);
        !self.ask_before_closing(window, cx) && self.confirm_unsaved_close(window, cx)
    }

    pub(in crate::ui) fn confirm_unsaved_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.confirm_close(Pending::CloseWindow, window, cx)
            && self.confirm_beside(
                |chat, window, cx| chat.confirm_close(Pending::CloseWindow, window, cx),
                window,
                cx,
            )
    }

    /// Saving/discarding an update prompt must recheck helper readiness, not
    /// blindly close the app after a potentially long unsaved-edits decision.
    pub(in crate::ui) fn confirm_update_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.confirm_close(Pending::FinishUpdate, window, cx)
            && self.confirm_beside(
                |chat, window, cx| chat.confirm_close(Pending::FinishUpdate, window, cx),
                window,
                cx,
            )
    }

    fn confirm_close(
        &mut self,
        pending: Pending,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(pane) = self.showing_pane().filter(|p| p.read(cx).dirty()) else {
            return true;
        };
        // Its chat may rest, with nothing of it drawn: it comes back to ask.
        let elsewhere = self.selected_in_window().map(str::to_owned);
        if let Some(session) = elsewhere.filter(|_| !self.viewer_popped_out()) {
            if !self.take_from_window(&session, cx) {
                return false;
            }
            self.new_session = false;
            self.screen = Screen::Conversation;
            self.wake(window, cx);
        }
        pane.update(cx, |pane, cx| pane.guard_close(pending, cx));
        match &self.chat.viewer.popout {
            Some(popout) => {
                let _ = popout
                    .window
                    .update(cx, |_, window, _| window.activate_window());
            }
            None => window.activate_window(),
        }
        cx.notify();
        false
    }

    /// The window of this one chat is closing.
    pub(in crate::ui) fn confirm_chat_close(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.confirm_close(Pending::CloseChat, window, cx)
    }

    /// The editor has a question up about its unsaved edits.
    pub(in crate::ui) fn asks_about_edits(&self, cx: &App) -> bool {
        self.showing_pane()
            .is_some_and(|pane| pane.read(cx).pending.is_some())
    }

    pub(in crate::ui) fn viewer_popped_out(&self) -> bool {
        self.chat.viewer.popout.is_some()
    }

    /// An editor's question was answered: the next chat's asks, or the
    /// window closes.
    fn close_when_saved(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tell_window(window, cx, |this, window, cx| {
            this.close_when_saved(window, cx)
        }) {
            return;
        }
        if self.confirm_unsaved_close(window, cx) {
            self.close_main_window(window, cx);
        }
    }

    /// Close the main window.
    pub(in crate::ui) fn close_main_window(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(main) = self.main_window {
            cx.defer(move |cx| {
                let _ = main.update(cx, |_, window, _| window.remove_window());
            });
        }
    }

    /// Ask the hub to write a file. Returns the request number the answer
    /// will exceed, or why nothing was sent.
    pub(in crate::ui) fn save_file(
        &mut self,
        session: &str,
        path: &str,
        contents: String,
        base: String,
        force: bool,
        cx: &mut Context<Self>,
    ) -> Result<u64, String> {
        if !self.view.shell.connected {
            return Err("Reconnect to the hub to save. Your edits are kept.".into());
        }
        let current = &self.view.workspace.file_save;
        if current.is_loading() {
            return Err("Another save is still in progress; try again in a moment.".into());
        }
        let after = current.number;
        self.controller
            .command(Command::Request(
                wks_native::requests::ContextRequest::Workspace(WorkspaceRequest::SaveFile {
                    session: session.to_owned(),
                    path: path.to_owned(),
                    contents,
                    base,
                    force,
                }),
            ))
            .map_err(|e| e.to_string())?;
        cx.notify();
        Ok(after)
    }

    /// Run `f` on the editor on screen, in the window it is in.
    pub(in crate::ui) fn in_viewer_window(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut PreviewPane, &mut Window, &mut Context<PreviewPane>),
    ) {
        if let Some(popout) = &self.chat.viewer.popout {
            let (handle, pane) = (popout.window, popout.pane.clone());
            let _ = handle.update(cx, |_, window, cx| {
                pane.update(cx, |pane, cx| f(pane, window, cx))
            });
        } else if let Some(pane) = self.chat.viewer.pane.clone() {
            pane.update(cx, |pane, cx| f(pane, window, cx));
        }
    }

    /// Open the editor on a folder (its explorer), keeping any open file.
    pub(in crate::ui) fn open_editor(
        &mut self,
        session: &str,
        root: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if root.is_empty() {
            self.extras.notice = "This session has no folder to browse.".into();
            cx.notify();
            return;
        }
        let root = root.to_owned();
        let owner = session.to_owned();
        if let Some(popout) = &self.chat.viewer.popout {
            let (handle, pane) = (popout.window, popout.pane.clone());
            let _ = handle.update(cx, |_, window, cx| {
                pane.update(cx, |pane, cx| {
                    pane.explorer.session = owner;
                    pane.show_explorer(Some(root), cx)
                });
                window.activate_window();
            });
            return;
        }
        if let Some(pane) = self.chat.viewer.pane.clone() {
            pane.update(cx, |pane, cx| {
                pane.explorer.session = owner;
                pane.show_explorer(Some(root), cx);
                pane.wants_focus = true;
            });
            self.hold_viewer_focus(window, cx);
            cx.notify();
            return;
        }
        let state = PreviewState {
            request: Some(WorkspaceRequest::FilePreview {
                session: session.to_owned(),
                target: FileTarget {
                    path: root.clone(),
                    line: None,
                    column: None,
                    kind: FileKind::Text,
                },
            }),
            ..Default::default()
        };
        let presentation = if self.dock(window).is_some() {
            Presentation::Docked
        } else {
            Presentation::Sheet
        };
        let workspace = cx.entity().downgrade();
        let pane = cx.new(|cx| {
            let mut pane = PreviewPane::new(workspace, presentation, &state, window, cx);
            pane.explorer.session = owner;
            pane.show_explorer(Some(root), cx);
            pane
        });
        self.chat.viewer.pane = Some(pane);
        self.chat.viewer.opened += 1;
        self.panel.asked += 1;
        self.hold_viewer_focus(window, cx);
        cx.notify();
    }

    /// Keep keyboard focus where the viewer needs it. As a sheet it is
    /// modal: focus stays inside so nothing typed or bound reaches the
    /// composer, sidebar or conversation behind it. Docked, it takes focus
    /// when content arrives and otherwise leaves focus where the user put
    /// it. Runs after every view update.
    pub(in crate::ui) fn hold_viewer_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.chat.viewer.pane.clone() else {
            return;
        };
        let inside = pane.read(cx).has_focus(window, cx);
        if !inside && !self.sheet_has_keyboard(window, cx) {
            // Nor later, when the user comes to this chat.
            pane.update(cx, |pane, _| pane.wants_focus = false);
            return;
        }
        let modal = self.viewer_modal(window);
        let wants = pane.update(cx, |pane, _| std::mem::take(&mut pane.wants_focus));
        // Docked, arriving content never takes the keyboard from a draft
        // being typed beside it.
        let typing = !modal && self.composer.read(cx).focus_handle(cx).is_focused(window);
        let take = if modal {
            true
        } else {
            (wants && !typing) || pane.read(cx).focus.is_focused(window)
        };
        if !take {
            return;
        }
        if !inside && self.viewer_return.is_none() {
            self.viewer_return = window.focused(cx);
        }
        // Text takes focus once loaded (scrolling, selection, Ctrl+F);
        // focus already in its search field stays there.
        if !inside || pane.read(cx).focus.is_focused(window) {
            pane.read(cx).focus_content(window, cx);
        }
    }

    /// Focus is on the viewer or inside it. A just-built editor is not in
    /// the rendered tree yet, so it is checked by identity too.
    pub(in crate::ui) fn viewer_has_focus(&self, window: &Window, cx: &App) -> bool {
        self.chat
            .viewer
            .pane
            .as_ref()
            .is_some_and(|pane| pane.read(cx).has_focus(window, cx))
    }

    /// The file goes. The keyboard goes back to where it was, unless the user
    /// has taken it to another chat since.
    fn leave_viewer(&mut self, inside: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !inside && self.keyboard_elsewhere(window, cx) {
            self.viewer_return = None;
        } else if inside || self.viewer_return.is_some() {
            self.release_viewer_focus(window, cx);
        }
    }

    /// Return focus to the composer if it had it, otherwise the workspace.
    fn release_viewer_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let composer = self.composer.read(cx).focus_handle(cx);
        if self.viewer_return.take().as_ref() == Some(&composer) {
            window.focus(&composer);
        } else {
            window.focus(&self.focus);
        }
    }

    /// Route one link from `owner`'s conversation. Web links need no hub;
    /// files are only requested for the selected, connected session.
    pub(in crate::ui) fn open_link(&mut self, owner: &str, link: Link, cx: &mut Context<Self>) {
        match link {
            Link::Web(url) => cx.open_url(&url),
            Link::Anchor => {}
            Link::Refused(message) => {
                self.extras.notice = message;
                cx.notify();
            }
            Link::File(target) => {
                if self.view.selected_id() != Some(owner) {
                    return;
                }
                // As the chat writes it: a path on its own machine.
                let target = FileTarget {
                    path: fed::place(owner, &target.path),
                    ..target
                };
                if let Err(message) = self.request_preview(owner, target, cx) {
                    self.extras.notice = message;
                    cx.notify();
                }
            }
            Link::Commit(hash) => {
                if self.view.selected_id() != Some(owner) {
                    return;
                }
                // Changing screens needs the main window, which a link
                // clicked in a popped-out viewer is not.
                let (Some(window), workspace) = (self.main_window, cx.entity().downgrade()) else {
                    return;
                };
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, cx| {
                        workspace.update(cx, |this, cx| this.open_commit(&hash, window, cx))
                    });
                });
            }
            Link::Ticket(key) => {
                // Changing screens needs the main window, as for commits.
                let (Some(window), workspace) = (self.main_window, cx.entity().downgrade()) else {
                    return;
                };
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, cx| {
                        workspace.update(cx, |this, cx| this.show_ticket(key, window, cx))
                    });
                });
            }
            Link::Reference(number) => match self.reference_url(number) {
                Some(url) => cx.open_url(&url),
                None => {
                    self.extras.notice = format!(
                        "#{number} needs a repository: type #{number} in the composer, or link this session to a pull request."
                    );
                    cx.notify();
                }
            },
        }
    }

    /// Where `#number` goes for the selected session: its linked pull
    /// request's repository.
    /// Without one, the repository the hub found in the session's folder
    /// (for its `#` menu, or the Pull request page's detection).
    pub(in crate::ui) fn reference_url(&self, number: u64) -> Option<String> {
        use wks_native::workspace::{pull_requests, references};
        let session = self.selected_session()?;
        if let Some(url) = session
            .pull_request
            .as_ref()
            .and_then(|link| pull_requests::reference_url(link, number))
        {
            return Some(url);
        }
        // Its folder there says nothing about a repository here.
        let cwd = session.folder_here()?;
        let workspace = &self.view.workspace;
        let searched = workspace.pr_search.ready().filter(|_| {
            matches!(&workspace.pr_search.request,
                Some(WorkspaceRequest::PrSearch { cwd: was, .. }) if *was == cwd)
        });
        if let Some(url) = searched.and_then(|m| references::reference_url(m, number)) {
            return Some(url);
        }
        let detected = workspace.pr_detect.ready().filter(|_| {
            matches!(&workspace.pr_detect.request,
                Some(WorkspaceRequest::PrDetect { cwd: was }) if *was == cwd)
        })?;
        references::github_reference(
            detected.provider.as_deref()?,
            detected.repo.as_deref()?,
            number,
        )
    }

    /// Ask the connected hub to read a file of `owner`'s session, on that
    /// session's machine. `target` says which machine that is
    /// ([`fed::place`]); a bare path is a file here, never one there. The
    /// result arrives as a `file-preview` request state.
    pub(in crate::ui) fn request_preview(
        &mut self,
        owner: &str,
        target: FileTarget,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if !self.view.shell.connected {
            return Err("Reconnect to the hub to open files.".into());
        }
        if !fed::same_machine(owner, &target.path) {
            return Err("That file is on another machine than this session.".into());
        }
        self.request(
            WorkspaceRequest::FilePreview {
                session: owner.into(),
                target,
            },
            cx,
        );
        Ok(())
    }

    /// Link callback for Markdown/HTML views of the selected conversation.
    /// Relative paths resolve against the session cwd at click time.
    pub(in crate::ui) fn link_handler(&self, cx: &mut Context<Self>) -> Arc<LinkClickFn> {
        let workspace = cx.entity().downgrade();
        let owner = self.view.sessions.selected.clone().unwrap_or_default();
        Arc::new(move |url, _, cx| {
            let _ = workspace.update(cx, |this, cx| {
                let cwd = this
                    .selected_session()
                    .map(|s| s.cwd.to_string())
                    .unwrap_or_default();
                this.open_link(owner.as_str(), links::classify(cwd.as_str(), url), cx);
            });
        })
    }

    /// Hand a newer `file-preview` state to the showing pane, opening the
    /// main window's pane for a new request. Each pane keeps its own
    /// snapshot, so a dismissed or superseded request never comes back, and
    /// a pane waiting on a request that disappeared says so.
    pub(in crate::ui) fn sync_file_viewer(
        &mut self,
        next: &View,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The main window's viewer belongs to the session that opened it:
        // selecting another one closes it (asking first about unsaved
        // edits) instead of leaving that session's file beside the new
        // chat. A popped-out window is the user's to close.
        if next.sessions.selected != self.view.sessions.selected
            && self.chat.viewer.popout.is_none()
            && let Some(pane) = &self.chat.viewer.pane
            && next
                .sessions
                .selected
                .as_ref()
                .is_none_or(|id| id.as_str() != pane.read(cx).session())
        {
            self.close_file_viewer(window, cx);
        }
        let dismissed = self.chat.dismissed.get(KEY).copied().unwrap_or(0);
        let incoming = Some(&next.workspace.file_preview).filter(|s| {
            s.number > dismissed && matches!(s.request, Some(WorkspaceRequest::FilePreview { .. }))
        });
        // A popped-out window destroyed without a close request (killed by
        // the window system) docks its content back instead of swallowing
        // every later file.
        if let Some(popout) = &self.chat.viewer.popout {
            let id = popout.window.window_id();
            if !cx.windows().iter().any(|w| w.window_id() == id) {
                self.dock_closing_popout(window, cx);
            }
        }
        let showing = match &self.chat.viewer.popout {
            Some(popout) => Some((popout.pane.clone(), Some(popout.window))),
            None => self.chat.viewer.pane.clone().map(|pane| (pane, None)),
        };
        if let (Some((pane, popout)), Some(save)) = (
            &showing,
            Some(&next.workspace.file_save).filter(|s| s.request.is_some()),
        ) {
            let save = save.clone();
            match popout {
                Some(handle) => {
                    let _ = handle.update(cx, |_, window, cx| {
                        pane.update(cx, |pane, cx| pane.save_result(&save, window, cx))
                    });
                }
                None => pane.update(cx, |pane, cx| pane.save_result(&save, window, cx)),
            }
        }
        if let (Some((pane, _)), Some(pictures)) = (
            &showing,
            Some(&next.workspace.document_images).filter(|s| s.request.is_some()),
        ) {
            let pictures = pictures.clone();
            pane.update(cx, |pane, cx| pane.receive_pictures(&pictures, cx));
        }
        let Some((pane, popout)) = showing else {
            if let Some(state) = incoming {
                let presentation = if self.dock(window).is_some() {
                    Presentation::Docked
                } else {
                    Presentation::Sheet
                };
                let workspace = cx.entity().downgrade();
                self.chat.viewer.pane =
                    Some(cx.new(|cx| PreviewPane::new(workspace, presentation, state, window, cx)));
                self.chat.viewer.opened += 1;
                self.panel.asked += 1;
            }
            return;
        };
        let current = pane.read(cx).state.number;
        let shown = pane.read(cx).target();
        let named = |state: &PreviewState| match &state.request {
            Some(WorkspaceRequest::FilePreview { target, .. }) => shown != Some(target),
            _ => false,
        };
        if incoming.is_some_and(named) {
            self.panel.asked += 1;
        }

        match incoming {
            Some(state) if state.number >= current => {
                let state = state.clone();
                match popout {
                    // The popped-out window builds its own widgets.
                    Some(handle) => {
                        let fresh = state.number != current;
                        let _ = handle.update(cx, |_, window, cx| {
                            pane.update(cx, |pane, cx| {
                                pane.load(&state, window, cx);
                                if std::mem::take(&mut pane.wants_focus)
                                    && (!pane.has_focus(window, cx)
                                        || pane.focus.is_focused(window))
                                {
                                    pane.focus_content(window, cx);
                                }
                            });
                            if fresh {
                                window.activate_window();
                            }
                        });
                    }
                    None => pane.update(cx, |pane, cx| pane.load(&state, window, cx)),
                }
            }
            _ => pane.update(cx, |pane, cx| pane.interrupt(cx)),
        }
    }

    /// Move the main window's viewer into a window of its own. The window
    /// opens after this update (its first render reads the workspace); on
    /// failure the viewer stays where it was and says why.
    pub(in crate::ui) fn pop_out(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.chat.viewer.pane.clone() else {
            return;
        };
        let snapshot = pane.read(cx).snapshot(cx);
        let workspace = cx.entity();
        let main = window.window_handle();
        cx.defer(move |cx| {
            let opened = open_popout(workspace.downgrade(), snapshot, cx);
            let _ = main.update(cx, |_, window, cx| {
                workspace.update(cx, |ws, cx| ws.popped_out(pane, opened, window, cx))
            });
        });
    }

    fn popped_out(
        &mut self,
        pane: Entity<PreviewPane>,
        opened: anyhow::Result<OpenedPopout>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match opened {
            Ok(OpenedPopout {
                window: handle,
                pane: popped,
                watch,
            }) => {
                // Superseded meanwhile (closed, or another window): the
                // newest state wins and this window goes.
                if self.chat.viewer.pane.as_ref() != Some(&pane) {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                    return;
                }
                // Edits typed while the window opened, and a save in flight,
                // move with it.
                let (snapshot, saving) = {
                    let pane = pane.read(cx);
                    (pane.snapshot(cx), pane.saving.clone())
                };
                let _ = handle.update(cx, |_, window, cx| {
                    popped.update(cx, |popped, cx| {
                        if let (Some((text, base)), Some(editor)) =
                            (snapshot.edit, popped.editor.clone())
                            && editor.read(cx).value() != text
                        {
                            popped.base = base;
                            editor.update(cx, |e, cx| e.set_value(text, window, cx));
                            popped.dirty = editor.read(cx).value() != popped.base;
                        }
                        popped.saving = saving;
                    })
                });
                let inside = pane.read(cx).has_focus(window, cx);
                self.chat.viewer.pane = None;
                self.chat.viewer.popout = Some(Popout {
                    window: handle,
                    pane: popped,
                });
                self.leave_viewer(inside, window, cx);
                self.watch_popout(handle.window_id(), watch, window, cx);
            }
            Err(error) => pane.update(cx, |pane, cx| {
                pane.notice = Some(format!("Couldn't open a separate window: {error}").into());
                cx.notify();
            }),
        }
        cx.notify();
    }

    /// Consume the actual watch protocol. Closed channels are terminal too:
    /// worker startup/panic/connection failures must never strand the viewer.
    pub(in crate::ui) fn watch_popout(
        &mut self,
        id: gpui::WindowId,
        watch: super::window_destroy::Watch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use super::window_destroy::{Event, Watch};
        let Watch::Started(events) = watch else {
            self.popout_attached(id, cx);
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            loop {
                let event = events.recv().await;
                let attached = matches!(event, Ok(Event::Attached));
                if !attached && !matches!(event, Ok(Event::Destroyed)) {
                    eprintln!("File preview watch ended; docking viewer: {event:?}");
                }
                let result = this.update_in(cx, |ws, window, cx| {
                    if attached {
                        ws.popout_attached(id, cx);
                    } else {
                        ws.popout_destroyed(id, window, cx);
                    }
                });
                if !attached || result.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    fn popout_attached(&mut self, id: gpui::WindowId, cx: &mut App) {
        let Some(popout) = self
            .chat
            .viewer
            .popout
            .as_ref()
            .filter(|popout| popout.window.window_id() == id)
        else {
            return;
        };
        let _ = popout.window.update(cx, |_, window, cx| {
            popout.pane.update(cx, |pane, _| {
                pane.title_ready = true;
                if let Some(target) = pane.target() {
                    window.set_window_title(&popout_title(target.name()));
                }
            });
        });
    }

    /// Bring a popped-out viewer back beside the conversation (or as a
    /// sheet when the window is narrow), keeping its file, mode and history.
    pub(in crate::ui) fn dock_popout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(popout) = &self.chat.viewer.popout {
            let handle = popout.window;
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
        self.dock_closing_popout(window, cx);
    }

    /// The window system destroyed the popped-out window without a close
    /// request (see `window_destroy`). GPUI still holds it, so updates to it
    /// keep succeeding invisibly: dock its viewer back and drop the dead
    /// window. Its normal closes (Dock, its close button, the app quitting)
    /// have already replaced or cleared `popout` by then and are ignored.
    pub(in crate::ui) fn popout_destroyed(
        &mut self,
        id: gpui::WindowId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(handle) = self
            .chat
            .viewer
            .popout
            .as_ref()
            .map(|popout| popout.window)
            .filter(|handle| handle.window_id() == id)
        else {
            return;
        };
        self.dock_closing_popout(window, cx);
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }

    /// Dock back from a window the platform is already closing.
    fn dock_closing_popout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(popout) = self.chat.viewer.popout.take() else {
            return;
        };
        let (snapshot, saving) = {
            let pane = popout.pane.read(cx);
            (pane.snapshot(cx), pane.saving.clone())
        };
        let presentation = if self.dock(window).is_some() {
            Presentation::Docked
        } else {
            Presentation::Sheet
        };
        let workspace = cx.entity().downgrade();
        let pane = cx.new(|cx| {
            let mut pane = PreviewPane::new(workspace, presentation, &snapshot.state, window, cx);
            pane.restore(snapshot, window, cx);
            pane.saving = saving;
            pane
        });
        self.chat.viewer.pane = Some(pane);
        self.chat.viewer.opened += 1;
        self.panel.asked += 1;
        self.hold_viewer_focus(window, cx);
        cx.notify();
    }

    /// Redraw a popped-out viewer after appearance or text settings change.
    pub(in crate::ui) fn refresh_popout(&self, cx: &mut App) {
        if let Some(popout) = &self.chat.viewer.popout {
            let _ = popout.window.update(cx, |_, window, _| window.refresh());
        }
    }

    /// Close a popped-out window with its owner (main window closing).
    pub(in crate::ui) fn close_popout_window(&mut self, cx: &mut App) {
        if let Some(popout) = self.chat.viewer.popout.take() {
            let _ = popout
                .window
                .update(cx, |_, window, _| window.remove_window());
        }
    }

    /// The docked viewer: right of the main content, or below the
    /// conversation in a tall window.
    pub(in crate::ui) fn render_docked_viewer(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pane = self.chat.viewer.pane.clone()?;
        let width = match self.dock(window)? {
            Dock::Side(width) => px(width),
            Dock::Below { width, height } => {
                pane.update(cx, |pane, _| {
                    pane.presentation = Presentation::Docked;
                    pane.width = px(width - 8.);
                });
                return Some(
                    self.dock_below_slot("file-viewer-panel", height, pane, cx)
                        .with_animation(
                            ("file-viewer-slide", self.chat.viewer.opened),
                            Animation::new(SLIDE).with_easing(ease_out_cubic),
                            move |slot, progress| slot.h(px(height * progress)),
                        )
                        .into_any_element(),
                );
            }
        };
        pane.update(cx, |pane, _| {
            pane.presentation = Presentation::Docked;
            pane.width = width - px(8.);
        });
        // The slot grows from the window's right edge while the pane keeps
        // its full width, pinned to the slot's left edge: the viewer slides
        // in from the right and the conversation narrows with it.
        Some(
            div()
                .id("file-viewer-panel")
                .debug_selector(|| "file-viewer-panel".into())
                .relative()
                .h_full()
                .w(width)
                .flex_shrink_0()
                .overflow_hidden()
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .h_full()
                        .w(width)
                        .py_2()
                        .pr_2()
                        // Under an app-drawn caption the header starts below
                        // the window buttons instead of under them.
                        .when(chrome::custom_caption(), |d| {
                            d.pt(px(chrome::CAPTION_HEIGHT + 4.))
                        })
                        .child(pane),
                )
                .with_animation(
                    ("file-viewer-slide", self.chat.viewer.opened),
                    Animation::new(SLIDE).with_easing(ease_out_cubic),
                    move |panel, progress| panel.w(width * progress),
                )
                .into_any_element(),
        )
    }

    /// Narrow windows: the viewer slides over the conversation from the
    /// right as a modal sheet. Backdrop, ✕ and Esc close it.
    pub(in crate::ui) fn render_file_viewer(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        if !self.viewer_modal(window) {
            return None;
        }
        let pane = self.chat.viewer.pane.clone()?;
        let p = self.palette();
        let width = (self.chat_size(window).width - px(24.))
            .min(px(820.))
            .max(px(280.));
        pane.update(cx, |pane, _| {
            pane.presentation = Presentation::Sheet;
            pane.width = width;
        });
        Some(
            deferred(
                div()
                    .id("file-viewer-backdrop")
                    .debug_selector(|| "file-viewer-backdrop".into())
                    .map(|d| self.over_chat(d))
                    .occlude()
                    .bg(gpui::Hsla::from(rgb(p.shadow)).opacity(0.45))
                    .flex()
                    .justify_end()
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _, window, cx| this.close_file_viewer(window, cx)),
                    )
                    .child(
                        div()
                            .id("file-viewer-sheet")
                            .occlude()
                            .relative()
                            .w(width)
                            .h_full()
                            .p_2()
                            .child(pane)
                            .with_animation(
                                ("file-viewer-sheet-slide", self.chat.viewer.opened),
                                Animation::new(SLIDE).with_easing(ease_out_cubic),
                                move |sheet, progress| sheet.left(width * (1. - progress)),
                            ),
                    ),
            )
            .with_priority(2),
        )
    }
}

struct OpenedPopout {
    window: WindowHandle<Root>,
    pane: Entity<PreviewPane>,
    watch: super::window_destroy::Watch,
}

/// Open the viewer's own window with a pane built from `snapshot`.
fn open_popout(
    workspace: WeakEntity<Workspace>,
    snapshot: Snapshot,
    cx: &mut App,
) -> anyhow::Result<OpenedPopout> {
    let Some(WorkspaceRequest::FilePreview { target, .. }) = &snapshot.state.request else {
        anyhow::bail!("nothing to show");
    };
    let name = if snapshot.state.number == 0 {
        chrome::project_label(&snapshot.explorer.root).to_owned()
    } else {
        target.name().to_owned()
    };
    let title = super::window_destroy::discovery_title(&popout_title(&name), cx);
    let mut created = None;
    let bounds = gpui::Bounds::centered(None, gpui::size(px(880.), px(760.)), cx);
    let handle = cx.open_window(
        gpui::WindowOptions {
            window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
            window_min_size: Some(gpui::size(px(420.), px(320.))),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some(title.clone().into()),
                ..Default::default()
            }),
            app_id: Some("workspacer-native".into()),
            ..Default::default()
        },
        |window, cx| {
            window.set_window_title(&title);
            window.set_app_id("workspacer-native");
            let popped = cx.new(|cx| {
                let mut pane = PreviewPane::new(
                    workspace.clone(),
                    Presentation::Window,
                    &snapshot.state,
                    window,
                    cx,
                );
                pane.restore(snapshot, window, cx);
                pane.wants_focus = false;
                pane
            });
            popped.read(cx).focus_content(window, cx);
            // The window's own close button docks the viewer back rather
            // than losing it.
            window.on_window_should_close(cx, move |_, cx| {
                let workspace = workspace.clone();
                cx.defer(move |cx| {
                    let Some(workspace) = workspace.upgrade() else {
                        return;
                    };
                    let Some(main) = workspace.read(cx).main_window else {
                        return;
                    };
                    let _ = main.update(cx, |_, window, cx| {
                        workspace.update(cx, |ws, cx| ws.dock_closing_popout(window, cx))
                    });
                });
                true
            });
            created = Some(popped.clone());
            cx.new(|cx| Root::new(gpui::AnyView::from(popped), window, cx))
        },
    )?;
    let popped = created.ok_or_else(|| anyhow::anyhow!("no viewer was created"))?;
    let watch = super::window_destroy::watch(&title, cx);
    Ok(OpenedPopout {
        window: handle,
        pane: popped,
        watch,
    })
}

fn popout_title(name: &str) -> String {
    format!("{name} — Workspacer")
}

/// Place the editor's cursor without moving keyboard focus: the editor's
/// own `set_cursor_position` also focuses it, which would take the keyboard
/// from a draft beside a docked viewer.
fn move_cursor(editor: &Entity<InputState>, position: Position, window: &mut Window, cx: &mut App) {
    let before = window.focused(cx);
    editor.update(cx, |editor, cx| {
        editor.set_cursor_position(position, window, cx)
    });
    match before {
        Some(handle) => window.focus(&handle),
        None => window.blur(),
    }
}

/// The editor scrolls to a position only once it has a layout, which the
/// first frames after creation provide; until then only the cursor moves.
fn reveal(editor: WeakEntity<InputState>, position: Position, frames: u8, window: &mut Window) {
    window.on_next_frame(move |window, cx| {
        if frames > 1 {
            reveal(editor, position, frames - 1, window);
        } else if let Some(editor) = editor.upgrade() {
            move_cursor(&editor, position, window, cx);
        }
    });
}

/// Link routing for tool output: relative paths resolve against `cwd` (the
/// tool's own working directory) when it is absolute, else the selected
/// session's. Ownership is read on click, like [`Workspace::link_handler`]
/// reads it on render.
pub(in crate::ui) fn output_link_handler(
    workspace: WeakEntity<Workspace>,
    cwd: String,
) -> Arc<LinkClickFn> {
    Arc::new(move |url, _, cx| {
        let _ = workspace.update(cx, |this, cx| {
            let Some(owner) = this.view.sessions.selected.clone() else {
                return;
            };
            let cwd = if wks_native::conversation::presentation::absolute(cwd.as_str()) {
                cwd.to_string()
            } else {
                this.selected_session()
                    .map(|s| s.cwd.to_string())
                    .unwrap_or_default()
            };
            this.open_link(owner.as_str(), links::classify(&cwd, url), cx);
        });
    })
}

/// A file a tool read, opened at the first line it read
/// ([`links::tool_line`]).
pub(in crate::ui) fn tool_link(cwd: &str, line: Option<u32>, path: &str) -> Link {
    links::tool_file(cwd, path, line)
}

#[cfg(all(test, feature = "ui-tests"))]
impl Workspace {
    /// The main window's open viewer, docked or as a sheet.
    pub(in crate::ui) fn file_viewer(&self) -> Option<&Entity<PreviewPane>> {
        self.chat.viewer.pane.as_ref()
    }
    pub(in crate::ui) fn viewer_popout(&self) -> Option<(WindowHandle<Root>, Entity<PreviewPane>)> {
        self.chat
            .viewer
            .popout
            .as_ref()
            .map(|p| (p.window, p.pane.clone()))
    }
}

#[cfg(all(test, feature = "ui-tests"))]
impl PreviewPane {
    pub(in crate::ui) fn open_from_tree(&mut self, target: FileTarget, cx: &mut Context<Self>) {
        self.open(target, Navigation::Forward, cx);
    }
    pub(in crate::ui) fn state(&self) -> &PreviewState {
        &self.state
    }
    pub(in crate::ui) fn mode(&self) -> Mode {
        self.mode
    }
    pub(in crate::ui) fn editor(&self) -> Option<&Entity<InputState>> {
        self.editor.as_ref()
    }
    pub(in crate::ui) fn rendered_for_test(&self) -> String {
        self.rendered.1.to_string()
    }
    pub(in crate::ui) fn notice_for_test(&self) -> Option<String> {
        self.notice.as_ref().map(|n| n.to_string())
    }
    pub(in crate::ui) fn pending_heading_for_test(&self) -> Option<&(String, String)> {
        self.pending_heading.as_ref()
    }
    pub(in crate::ui) fn pictures_for_test(&self) -> usize {
        self.pictures.loaded.as_ref().map_or(0, |p| p.len())
    }
    pub(in crate::ui) fn document(&self) -> Option<&TextViewHandle> {
        self.document.as_ref()
    }
    pub(in crate::ui) fn notice(&self) -> Option<&str> {
        self.notice.as_ref().map(|n| n.as_ref())
    }
    pub(in crate::ui) fn conflict(&self) -> Option<&Conflict> {
        self.conflict.as_ref()
    }
    /// The unsaved-changes question is showing.
    pub(in crate::ui) fn asking(&self) -> bool {
        self.pending.is_some() && self.dirty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_targets_keep_the_read_offset_as_their_line() {
        let input = serde_json::json!({"file_path":"src/lib.rs","offset":40});
        let Link::File(target) = tool_link("/repo", links::tool_line(&input), "src/lib.rs") else {
            panic!("tool path is a file");
        };
        assert_eq!(
            (target.path.as_str(), target.line),
            ("/repo/src/lib.rs", Some(40))
        );
        let Link::File(target) = tool_link(
            "/repo",
            links::tool_line(&serde_json::json!({})),
            "/tmp/a.png",
        ) else {
            panic!("absolute image path is a file");
        };
        assert_eq!((target.line, target.kind), (None, FileKind::Image));
    }
}
