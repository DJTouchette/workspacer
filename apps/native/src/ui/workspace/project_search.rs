//! Text search in the editor's file explorer: what is typed in the field
//! above the tree is looked for in the files under it (`search.project`, on
//! the session's machine), and the matches take the tree's place, grouped by
//! file. Each opens the file at its line. The field keeps the keyboard while
//! the results are walked, so several can be looked at in turn.
use super::file_viewer::PreviewPane;
use super::*;
use gpui::{AnyElement, HighlightStyle, ScrollStrategy, StyledText, Task};
use gpui_component::input::{Enter, Input, InputEvent, InputState, MoveDown, MoveUp};
use gpui_component::{Sizable, tooltip::Tooltip};
use std::{ops::Range, rc::Rc, time::Duration};
use wks_native::conversation::links::{FileTarget, Link, join_within, tool_file};
use wks_native::kernel::methods;
use wks_native::requests::{ContextRequest, WorkspaceRequest};
use wks_native::workspace::search::{FileMatches, LineMatch, Matches, Options, Query};

/// How long typing pauses before the hub is asked.
pub(in crate::ui) const SEARCH_AFTER: Duration = Duration::from_millis(250);
const ROW_HEIGHT: f32 = 24.;
const NOT_OFFERED: &str = "This hub doesn’t offer search in files.";
/// Characters shown before a match, which may be far along its line.
const BEFORE_MATCH: usize = 14;

/// A row of the results: a file, or one of its lines.
type Row = (usize, Option<usize>);
type Found = Result<Arc<Matches>, String>;

pub(in crate::ui) struct ProjectSearch {
    input: Entity<InputState>,
    options: Options,
    /// Waits for typing to pause.
    pending: Option<Task<()>>,
    /// The search in flight, and the newest request number before it: its
    /// answer is the first newer one.
    asked: Option<(Query, u64)>,
    /// The last answer, which stays up while the next one is on its way.
    answer: Option<(Query, Found)>,
    rows: Rc<Vec<Row>>,
    /// The highlighted row.
    cursor: usize,
    /// The match Enter opened last: Enter on it again goes to its text.
    opened: Option<usize>,
    scroll: gpui::UniformListScrollHandle,
    _watch: gpui::Subscription,
}

/// What moves with the viewer into another window.
#[derive(Clone, Default)]
pub(in crate::ui) struct Kept {
    text: String,
    options: Options,
    answer: Option<(Query, Found)>,
    cursor: usize,
}

impl ProjectSearch {
    pub fn new(window: &mut Window, cx: &mut Context<PreviewPane>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search in files"));
        let _watch = cx.subscribe_in(&input, window, |pane, _, event, window, cx| match event {
            InputEvent::Change => pane.search_soon(cx),
            InputEvent::PressEnter { .. } => pane.search_enter(window, cx),
            _ => {}
        });
        Self {
            input,
            options: Options::default(),
            pending: None,
            asked: None,
            answer: None,
            rows: Default::default(),
            cursor: 0,
            opened: None,
            scroll: Default::default(),
            _watch,
        }
    }

    pub fn focused(&self, window: &Window, cx: &App) -> bool {
        self.input
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx)
    }

    pub fn kept(&self, cx: &App) -> Kept {
        Kept {
            text: self.input.read(cx).value().to_string(),
            options: self.options,
            answer: self.answer.clone(),
            cursor: self.cursor,
        }
    }

    /// The results are on screen instead of the tree.
    fn showing(&self, cx: &App) -> bool {
        !self.input.read(cx).value().trim().is_empty()
    }

    fn waiting(&self) -> bool {
        self.pending.is_some() || self.asked.is_some()
    }

    fn forget(&mut self) {
        self.pending = None;
        self.asked = None;
        self.show(None);
    }

    fn show(&mut self, answer: Option<(Query, Found)>) {
        let mut rows = Vec::new();
        if let Some((_, Ok(matches))) = &answer {
            for (file, found) in matches.files.iter().enumerate() {
                rows.push((file, None));
                rows.extend((0..found.lines.len()).map(|line| (file, Some(line))));
            }
        }
        self.answer = answer;
        self.cursor = rows.len().min(1);
        self.rows = Rc::new(rows);
        self.opened = None;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn matches(&self) -> Option<&Arc<Matches>> {
        self.answer.as_ref()?.1.as_ref().ok()
    }

    /// Row `ix`'s file and line, a file's own row standing for its first.
    fn at(&self, ix: usize) -> Option<(&FileMatches, &LineMatch)> {
        let (file, line) = *self.rows.get(ix)?;
        let file = self.matches()?.files.get(file)?;
        Some((file, file.lines.get(line.unwrap_or(0))?))
    }

    fn step(&mut self, step: isize) {
        // A file's own row is a heading: the arrows go from line to line.
        let mut ix = self.cursor;
        while let Some(next) = ix
            .checked_add_signed(step)
            .filter(|ix| *ix < self.rows.len())
        {
            ix = next;
            if self.rows[ix].1.is_some() {
                self.cursor = ix;
                break;
            }
        }
        // The first match brings its file's name along.
        let shown = if self.cursor == 1 { 0 } else { self.cursor };
        self.scroll.scroll_to_item(shown, ScrollStrategy::Center);
    }
}

impl PreviewPane {
    /// Put the keyboard in the explorer's search field, opening the explorer
    /// if it is closed.
    pub(in crate::ui) fn focus_project_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.lists_files() {
            self.show_explorer(None, cx);
        }
        self.search
            .input
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// The shortcut pressed in the editor: like [`Self::focus_project_search`],
    /// or why not, where it can be seen from here.
    pub(in crate::ui) fn start_project_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.search_offered(cx) {
            self.focus_project_search(window, cx);
        } else {
            self.explain(NOT_OFFERED, cx);
        }
    }

    pub(in crate::ui) fn restore_search(
        &mut self,
        kept: Kept,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.search.options = kept.options;
        self.search
            .input
            .update(cx, |input, cx| input.set_value(kept.text, window, cx));
        self.search.show(kept.answer);
        self.search.cursor = kept.cursor;
        self.search_soon(cx);
    }

    /// The explorer shows another folder: what was found is not in it.
    pub(in crate::ui) fn search_moved(&mut self, cx: &mut Context<Self>) {
        self.search.forget();
        self.search_soon(cx);
    }

    fn search_query(&self, cx: &App) -> Option<Query> {
        let text = self.search.input.read(cx).value().to_string();
        let cwd = self.explorer_root().to_owned();
        (!text.trim().is_empty() && !cwd.is_empty()).then(|| Query {
            cwd,
            text,
            options: self.search.options,
            include_ignored: self
                .workspace()
                .is_some_and(|ws| ws.read(cx).explorer.show_ignored),
        })
    }

    /// Search once typing pauses. (Never reads the workspace: it may be what
    /// is opening this pane.)
    pub(in crate::ui) fn search_soon(&mut self, cx: &mut Context<Self>) {
        if !self.search.showing(cx) {
            self.search.forget();
            cx.notify();
            return;
        }
        self.search.pending = Some(cx.spawn(async move |pane, cx| {
            cx.background_executor().timer(SEARCH_AFTER).await;
            let _ = pane.update(cx, |pane, cx| pane.search_now(false, cx));
        }));
        cx.notify();
    }

    /// Ask the hub, unless it already answered (or is answering) just this;
    /// `again` asks anyway.
    pub(in crate::ui) fn search_now(&mut self, again: bool, cx: &mut Context<Self>) {
        self.search.pending = None;
        cx.notify();
        let (Some(query), Some(workspace)) = (self.search_query(cx), self.workspace()) else {
            self.search.forget();
            return;
        };
        let asked = self.search.asked.as_ref().map(|(asked, _)| asked);
        if !again && asked == Some(&query) {
            return;
        }
        // Typed and taken back: what is on screen is the answer.
        if !again
            && self
                .search
                .answer
                .as_ref()
                .is_some_and(|(q, a)| *q == query && a.is_ok())
        {
            self.search.asked = None;
            return;
        }
        let sent = workspace.update(cx, |ws, cx| ws.search_project(query.clone(), cx));
        match sent {
            Ok(after) => self.search.asked = Some((query, after)),
            Err(error) => {
                self.search.asked = None;
                self.search.show(Some((query, Err(error))));
            }
        }
    }

    /// Take the answer to this pane's search. An answer to anything else
    /// (another folder, words typed over since) is not it.
    pub(in crate::ui) fn receive_search(
        &mut self,
        slot: &wks_native::requests::Slot<Matches, WorkspaceRequest>,
        cx: &mut Context<Self>,
    ) {
        let Some((query, after)) = &self.search.asked else {
            return;
        };
        if slot.loading
            || slot.number <= *after
            || !matches!(&slot.request, Some(WorkspaceRequest::SearchProject(q)) if q == query)
        {
            return;
        }
        let answer = match (&slot.error, &slot.value) {
            (Some(error), _) => Err(error.clone()),
            (None, Some(matches)) => Ok(matches.clone()),
            (None, None) => Err("The hub returned no search results.".into()),
        };
        let query = query.clone();
        self.search.asked = None;
        self.search.show(Some((query, answer)));
        cx.notify();
    }

    /// Enter: search now while typing is still being waited out, else open
    /// the highlighted match, and on the one just opened go to its text.
    fn search_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search.pending.is_some() {
            self.search_now(false, cx);
        } else if self.search.opened == Some(self.search.cursor) {
            self.focus_content(window, cx);
        } else if self.search.asked.is_none() {
            self.open_match(self.search.cursor, window, cx);
        }
    }

    fn open_match(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((file, found)) = self.search.at(ix) else {
            return;
        };
        let (line, character) = (found.line, found.character);
        // The hub names files where they really are, which a folder reached
        // through a link does not: the open file may be named either way.
        let listed = join_within(self.explorer_root(), &file.path);
        if let Link::File(target) = tool_file("", &file.file, Some(line)) {
            self.search.cursor = ix;
            self.search.opened = Some(ix);
            self.open_place(
                FileTarget {
                    column: character,
                    ..target
                },
                listed,
                window,
                cx,
            );
        }
        cx.notify();
    }

    /// Escape in the search field goes back to the tree, keeping the viewer.
    pub(in crate::ui) fn escape_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.search.focused(window, cx) || !self.search.showing(cx) {
            return false;
        }
        self.search
            .input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.search.forget();
        cx.notify();
        true
    }

    /// Whether the connected hub offers the search to this app.
    fn search_offered(&self, cx: &App) -> bool {
        self.workspace()
            .is_some_and(|ws| ws.read(cx).view.may_call(methods::SEARCH_PROJECT))
    }

    /// The results take the tree's place (and need more room than it).
    pub(in crate::ui) fn searching_files(&self, cx: &App) -> bool {
        self.search.showing(cx) && self.search_offered(cx)
    }

    /// The search field, under the explorer's heading.
    pub(in crate::ui) fn render_search_field(
        &self,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.search_offered(cx) {
            return None;
        }
        let toggle = |id: &'static str,
                      label: &'static str,
                      tip: &'static str,
                      on: bool,
                      flip: fn(&mut Options)| {
            chrome::interactive_control(div().id(id), p, true)
                .debug_selector(move || id.into())
                .h(px(control::HEIGHT_XS))
                .px_1()
                .flex()
                .items_center()
                .flex_shrink_0()
                .rounded(px(radius::TAG))
                .font_family(mono_font())
                .text_size(px(scale::CAPTION))
                .text_color(rgb(if on { p.accent } else { p.muted }))
                .when(on, |d| d.bg(rgb(p.selected)))
                .hover(|s| s.bg(rgb(p.selected)))
                .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                .on_click(cx.listener(move |this, _, window, cx| {
                    flip(&mut this.search.options);
                    this.search
                        .input
                        .update(cx, |input, cx| input.focus(window, cx));
                    this.search_now(false, cx);
                }))
                .child(label)
        };
        let options = self.search.options;
        Some(
            div()
                .px_2()
                .py_1()
                .flex()
                .items_center()
                .border_b_1()
                .border_color(rgb(p.border))
                // A single-line field hands Enter on once it has answered it,
                // and by then the open file may have the keyboard.
                .on_action(|_: &Enter, _, _| {})
                .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                    this.search.step(-1);
                    cx.stop_propagation();
                    cx.notify();
                }))
                .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                    this.search.step(1);
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(
                    div()
                        .debug_selector(|| "project-search".into())
                        .flex_1()
                        .min_w_0()
                        .text_size(px(scale::META))
                        .child(
                            Input::new(&self.search.input)
                                .appearance(false)
                                .small()
                                .cleanable(true)
                                .prefix(
                                    Icon::new(IconName::Search)
                                        .size(px(icon_size::SM))
                                        .text_color(rgb(p.muted)),
                                ),
                        ),
                )
                .when(self.search.showing(cx), |d| {
                    d.child(toggle(
                        "project-search-case",
                        "Aa",
                        "Match case",
                        options.match_case,
                        |o| o.match_case ^= true,
                    ))
                    .child(toggle(
                        "project-search-word",
                        "ab",
                        "Whole words only",
                        options.whole_word,
                        |o| o.whole_word ^= true,
                    ))
                    .child(toggle(
                        "project-search-regex",
                        ".*",
                        "Regular expression",
                        options.regex,
                        |o| o.regex ^= true,
                    ))
                })
                .into_any_element(),
        )
    }

    /// The results, in the tree's place while the field has words in it.
    pub(in crate::ui) fn render_search_results(
        &self,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let line = |text: String, tone: u32| {
            div()
                .px_3()
                .py_1()
                .text_size(px(scale::CAPTION))
                .text_color(rgb(tone))
                .child(text)
        };
        let mut head = div()
            .debug_selector(|| "project-search-status".into())
            .py_1();
        for (text, warns) in self.search_status() {
            head = head.child(line(text, if warns { p.error } else { p.muted }));
        }
        let search = &self.search;
        let Some(matches) = search.matches().cloned() else {
            return div().flex_1().min_h_0().child(head).into_any_element();
        };
        let (rows, cursor) = (search.rows.clone(), search.cursor);
        let root = self.explorer_root().to_owned();
        let pane = cx.entity().downgrade();
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(head)
            .child(
                gpui::uniform_list(
                    "project-search-results",
                    rows.len(),
                    move |range: Range<usize>, _, _| {
                        range
                            .map(|ix| {
                                let (file, line) = rows[ix];
                                let file = &matches.files[file];
                                let row = match line {
                                    None => file_row(within(&file.path, &root), file.count, p),
                                    Some(line) => line_row(&file.lines[line], p),
                                };
                                let pane = pane.clone();
                                row.id(("project-search-row", ix))
                                    .debug_selector(move || format!("project-search-row-{ix}"))
                                    .when(ix == cursor, |d| d.bg(rgb(p.selected)))
                                    .hover(|s| s.bg(rgb(p.selected)))
                                    .cursor_pointer()
                                    .on_click(move |_, window, cx| {
                                        let _ = pane.update(cx, |pane, cx| {
                                            pane.open_match(ix, window, cx);
                                            pane.focus_content(window, cx);
                                        });
                                    })
                            })
                            .collect::<Vec<_>>()
                    },
                )
                .track_scroll(search.scroll.clone())
                .flex_1()
                .pb_1(),
            )
            .into_any_element()
    }

    /// The lines above the results, and whether each is an error.
    fn search_status(&self) -> Vec<(String, bool)> {
        let search = &self.search;
        if search.waiting() {
            return vec![("Searching…".into(), false)];
        }
        let Some((query, answer)) = &search.answer else {
            return vec![];
        };
        let matches = match answer {
            Ok(matches) => matches,
            Err(error) => return vec![(error.clone(), true)],
        };
        let count = |n: usize, one: &str, many: &str| match n {
            1 => format!("1 {one}"),
            n => format!("{n} {many}"),
        };
        let found = count(matches.count(), "match", "matches");
        let files = count(matches.files.len(), "file", "files");
        let mut lines = vec![if matches.files.is_empty() {
            "No matches.".into()
        } else if matches.truncated && !matches.timed_out {
            format!("Showing {found} in {files}. There are more: narrow the search.")
        } else {
            format!("{found} in {files}")
        }];
        if matches.timed_out {
            lines.push("It took too long, so some files were not searched.".into());
        }
        if matches.skipped {
            lines.push("Some files could not be searched in full.".into());
        }
        if !query.include_ignored {
            lines.push("Git-ignored files are left out.".into());
        }
        lines.into_iter().map(|line| (line, false)).collect()
    }
}

/// `path` in the folder searched: an older hub gives only full paths.
fn within<'a>(path: &'a str, root: &str) -> &'a str {
    path.strip_prefix(root.trim_end_matches(['/', '\\']))
        .and_then(|rest| rest.strip_prefix(['/', '\\']))
        .unwrap_or(path)
}

fn file_row(path: &str, count: usize, p: Palette) -> Div {
    let (folder, name) = match path.rfind(['/', '\\']) {
        Some(ix) => (&path[..ix], &path[ix + 1..]),
        None => ("", path),
    };
    div()
        .h(px(ROW_HEIGHT))
        .w_full()
        .overflow_hidden()
        .px_2()
        .flex()
        .items_center()
        .gap_1()
        .text_size(px(scale::META))
        .child(
            Icon::new(IconName::File)
                .size(px(icon_size::MD))
                .flex_shrink_0()
                .text_color(rgb(p.muted)),
        )
        .child(
            div()
                .max_w_full()
                .flex_shrink_0()
                .truncate()
                .text_color(rgb(p.text))
                .child(name.to_owned()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(folder.to_owned()),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(count.to_string()),
        )
}

fn line_row(found: &LineMatch, p: Palette) -> Div {
    let (text, marks) = found.from_match(BEFORE_MATCH);
    let mark = HighlightStyle {
        color: Some(rgb(p.text).into()),
        background_color: Some(gpui::Hsla::from(rgb(p.accent)).opacity(0.3)),
        ..Default::default()
    };
    div()
        .h(px(ROW_HEIGHT))
        .w_full()
        .overflow_hidden()
        .pl_2()
        .pr_2()
        .flex()
        .items_center()
        .gap_2()
        .font_family(mono_font())
        .text_size(px(scale::CAPTION))
        .child(
            div()
                .min_w(px(32.))
                .flex_shrink_0()
                .flex()
                .justify_end()
                .text_color(rgb(p.muted))
                .child(found.line.to_string()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(rgb(p.prose))
                .child(StyledText::new(text).with_highlights(marks.into_iter().map(|m| (m, mark)))),
        )
}

impl Workspace {
    /// Ctrl+Shift+F: the editor on the selected session's folder, with the
    /// keyboard in its search field.
    pub(in crate::ui) fn open_project_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_selected_editor(window, cx);
        // Without a session, or with one on a linked machine, that said why.
        let reachable = !self.selected_remote()
            && self
                .selected_session()
                .is_some_and(|session| !session.cwd.as_str().is_empty());
        if !reachable {
            return;
        }
        if !self.view.may_call(methods::SEARCH_PROJECT) {
            self.extras.notice = NOT_OFFERED.into();
            cx.notify();
            return;
        }
        self.in_viewer_window(window, cx, |pane, window, cx| {
            pane.focus_project_search(window, cx)
        });
    }

    /// Whether the command palette offers it: there are files to search.
    pub(in crate::ui) fn project_search_reachable(&self) -> bool {
        self.selected_session().is_some()
            && !self.selected_remote()
            && self.view.may_call(methods::SEARCH_PROJECT)
    }

    /// Send a search. Returns the request number its answer will exceed, or
    /// why nothing was sent.
    fn search_project(&mut self, query: Query, cx: &mut Context<Self>) -> Result<u64, String> {
        if !self.view.shell.connected {
            return Err("Reconnect to the hub to search.".into());
        }
        let after = self.view.workspace.project_search.number;
        self.controller
            .command(Command::Request(ContextRequest::Workspace(
                WorkspaceRequest::SearchProject(query),
            )))
            .map_err(|e| e.to_string())?;
        cx.notify();
        Ok(after)
    }

    /// Hand a newer answer to the editor on screen.
    pub(in crate::ui) fn sync_project_search(&mut self, next: &View, cx: &mut Context<Self>) {
        let Some(pane) = self.showing_pane() else {
            return;
        };
        pane.update(cx, |pane, cx| {
            pane.receive_search(&next.workspace.project_search, cx)
        });
    }
}

#[cfg(test)]
#[test]
fn a_full_path_reads_from_the_folder_searched() {
    assert_eq!(within("/work/proj/src/a.rs", "/work/proj"), "src/a.rs");
    assert_eq!(
        within("/work/project/a.rs", "/work/proj"),
        "/work/project/a.rs"
    );
    assert_eq!(within("C:\\work\\a.rs", "C:\\work\\"), "a.rs");
    assert_eq!(within("src/a.rs", "/work/proj"), "src/a.rs");
}

#[cfg(all(test, feature = "ui-tests"))]
impl PreviewPane {
    pub(in crate::ui) fn search_status_for_test(&self) -> Vec<String> {
        self.search_status().into_iter().map(|(s, _)| s).collect()
    }
    pub(in crate::ui) fn search_cursor_for_test(&self) -> usize {
        self.search.cursor
    }
    pub(in crate::ui) fn search_focused_for_test(&self, window: &Window, cx: &App) -> bool {
        self.search.focused(window, cx)
    }
}
