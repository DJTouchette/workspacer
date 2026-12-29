//! The file explorer shared by the editor and the review view. Directories
//! are listed on the session's machine by the connected hub (`fs.listEntries`),
//! one at a time, and cached per window workspace so both trees and a
//! popped-out editor read one copy. Every file is listed, tracked or not,
//! except `.git`; git-ignored entries (build output, dependencies) are hidden
//! until "Show ignored" is on, and a hub too old to include them says so.
//! The hub also marks what git tracks, so the review tree can hide untracked
//! files without listing anything again.
use super::*;
use gpui::AnyElement;
use std::collections::{BTreeSet, VecDeque};
use wks_native::requests::ContextRequest;
use wks_native::requests::WorkspaceRequest;

/// Rows a tree draws before it says the rest are hidden.
const MAX_ROWS: usize = 4_000;

#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::ui) struct Dir {
    pub loading: bool,
    pub error: Option<String>,
    pub entries: Vec<Entry>,
    /// The hub left git-ignored entries out of this listing.
    pub hides_ignored: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct Entry {
    pub name: String,
    pub path: String,
    pub dir: bool,
    /// Git tracks it (a folder: holds a tracked file). None when the hub
    /// could not tell: outside a repository, or a hub that predates it.
    pub tracked: Option<bool>,
}

#[derive(Default)]
pub(in crate::ui) struct Explorer {
    dirs: HashMap<String, Dir>,
    /// Bumped by every change to `dirs`; a flattened tree is reused until
    /// it moves, or its root, open folders or filter change.
    generation: u64,
    trees: std::cell::RefCell<HashMap<String, TreeCache>>,
    queue: VecDeque<String>,
    inflight: Option<String>,
    seen: u64,
    /// List git-ignored entries too (an explicit choice; off by default).
    pub show_ignored: bool,
}

/// One line of a flattened tree.
#[derive(Clone, Debug)]
pub(in crate::ui) struct TreeRow {
    pub depth: usize,
    pub entry: Entry,
    pub expanded: bool,
    pub loading: bool,
    pub error: Option<String>,
}

struct TreeCache {
    generation: u64,
    expanded: BTreeSet<String>,
    tracked_only: bool,
    tree: std::rc::Rc<Tree>,
}

pub(in crate::ui) struct Tree {
    pub rows: Vec<TreeRow>,
    /// The root's own state, for its loading/error line.
    pub root: Dir,
    pub truncated: bool,
    /// Untracked entries were left out.
    pub hides_untracked: bool,
    /// Untracked entries were asked to be hidden, but the root listing does
    /// not say what git tracks.
    pub untracked_unknown: bool,
}

impl Explorer {
    fn dirs_mut(&mut self) -> &mut HashMap<String, Dir> {
        self.generation += 1;
        &mut self.dirs
    }

    /// `root`'s tree with the `expanded` directories open, leaving out what
    /// git does not track when `tracked_only`. Built once per change: both
    /// trees ask for it on every frame.
    pub fn tree(
        &self,
        root: &str,
        expanded: &BTreeSet<String>,
        tracked_only: bool,
    ) -> std::rc::Rc<Tree> {
        let mut trees = self.trees.borrow_mut();
        if let Some(held) = trees.get(root)
            && held.generation == self.generation
            && held.tracked_only == tracked_only
            && held.expanded == *expanded
        {
            return held.tree.clone();
        }
        let tree = std::rc::Rc::new(self.build(root, expanded, tracked_only));
        trees.insert(
            root.to_owned(),
            TreeCache {
                generation: self.generation,
                expanded: expanded.clone(),
                tracked_only,
                tree: tree.clone(),
            },
        );
        tree
    }

    fn build(&self, root: &str, expanded: &BTreeSet<String>, tracked_only: bool) -> Tree {
        let mut rows = Vec::new();
        let mut truncated = false;
        self.walk(root, 0, expanded, tracked_only, &mut rows, &mut truncated);
        let root = self.dirs.get(root).cloned().unwrap_or(Dir {
            loading: true,
            ..Default::default()
        });
        let marked = root.entries.iter().any(|e| e.tracked.is_some());
        Tree {
            rows,
            hides_untracked: tracked_only && marked,
            untracked_unknown: tracked_only && !marked && !root.entries.is_empty(),
            root,
            truncated,
        }
    }

    fn walk(
        &self,
        path: &str,
        depth: usize,
        expanded: &BTreeSet<String>,
        tracked_only: bool,
        rows: &mut Vec<TreeRow>,
        truncated: &mut bool,
    ) {
        // A symlink loop cannot recurse forever: depth is bounded too.
        let Some(dir) = self.dirs.get(path).filter(|_| depth < 64) else {
            return;
        };
        for entry in &dir.entries {
            if tracked_only && entry.tracked == Some(false) {
                continue;
            }
            if rows.len() >= MAX_ROWS {
                *truncated = true;
                return;
            }
            let open = entry.dir && expanded.contains(&entry.path);
            let child = self.dirs.get(&entry.path);
            rows.push(TreeRow {
                depth,
                entry: entry.clone(),
                expanded: open,
                loading: open && child.is_none_or(|d| d.loading),
                error: child.filter(|_| open).and_then(|d| d.error.clone()),
            });
            if open {
                self.walk(
                    &entry.path,
                    depth + 1,
                    expanded,
                    tracked_only,
                    rows,
                    truncated,
                );
            }
        }
    }
}

impl Workspace {
    /// Make sure `path` is listed (or being listed). Failed listings retry.
    pub(in crate::ui) fn explore(&mut self, path: &str, cx: &mut Context<Self>) {
        if path.is_empty()
            || self
                .explorer
                .dirs
                .get(path)
                .is_some_and(|d| d.error.is_none())
        {
            return;
        }
        self.explorer.dirs_mut().insert(
            path.to_owned(),
            Dir {
                loading: true,
                ..Default::default()
            },
        );
        if !self.explorer.queue.iter().any(|p| p == path) {
            self.explorer.queue.push_back(path.to_owned());
        }
        self.pump_explorer(cx);
    }

    /// Forget every listing under `root` and list `root` again.
    pub(in crate::ui) fn refresh_explorer(&mut self, root: &str, cx: &mut Context<Self>) {
        let root = root.trim_end_matches(['/', '\\']).to_owned();
        self.explorer
            .dirs_mut()
            .retain(|path, _| !wks_native::conversation::links::within(&root, path));
        self.explorer
            .queue
            .retain(|path| !wks_native::conversation::links::within(&root, path));
        self.explore(&root, cx);
    }

    /// Read every listed folder in the tree holding `root` again. What is on
    /// screen stays until its new listing arrives.
    pub(in crate::ui) fn reread_explorer(&mut self, root: &str, cx: &mut Context<Self>) {
        use wks_native::conversation::links::within;
        let root = root.trim_end_matches(['/', '\\']);
        if root.is_empty() {
            return;
        }
        let mut listed: Vec<_> = self
            .explorer
            .dirs
            .iter()
            .filter(|(path, dir)| {
                !dir.loading
                    && (within(root, path) || within(path, root))
                    && !self.explorer.queue.contains(path)
            })
            .map(|(path, _)| path.clone())
            .collect();
        // Parents first: a folder that is gone leaves the tree with its row.
        listed.sort();
        self.explorer.queue.extend(listed);
        self.pump_explorer(cx);
    }

    /// Whether a file tree is on screen, here or in the editor's own window.
    fn explorer_on_screen(&self, cx: &App) -> bool {
        self.showing_pane()
            .is_some_and(|pane| pane.read(cx).lists_files())
            || self.screen == Screen::Changes && self.review.mode == super::review::Mode::Files
    }

    /// An agent's turn ended: it may have added, moved or deleted files.
    fn reread_explorer_after_turn(&mut self, next: &View, cx: &mut Context<Self>) {
        if self.explorer.dirs.is_empty() || !self.explorer_on_screen(cx) {
            return;
        }
        let ended: Vec<_> = next
            .sessions
            .roster
            .iter()
            .filter(|now| {
                !now.working()
                    && self
                        .view
                        .sessions
                        .roster
                        .iter()
                        .any(|was| was.id == now.id && was.working())
            })
            .map(|session| session.cwd.to_string())
            .collect();
        for cwd in ended {
            self.reread_explorer(&cwd, cx);
        }
    }

    fn pump_explorer(&mut self, cx: &mut Context<Self>) {
        if self.explorer.inflight.is_some() || !self.view.shell.connected {
            return;
        }
        if let Some(path) = self.explorer.queue.pop_front() {
            self.explorer.inflight = Some(path.clone());
            let include_ignored = self.explorer.show_ignored;
            self.command(
                Command::Request(ContextRequest::Workspace(WorkspaceRequest::ListDir {
                    path,
                    include_ignored,
                })),
                cx,
            );
        }
    }

    /// Adopt a finished listing and start the next queued one.
    pub(in crate::ui) fn sync_explorer(&mut self, next: &View, cx: &mut Context<Self>) {
        self.reread_explorer_after_turn(next, cx);
        self.sync_project_search(next, cx);
        let tree = &next.workspace.file_tree;
        if let Some(state) = tree.status()
            && !state.loading
            && state.number > self.explorer.seen
        {
            self.explorer.seen = state.number;
            if let WorkspaceRequest::ListDir {
                path,
                include_ignored,
            } = state.request
            {
                // A listing made under the other ignore setting is stale.
                let current = *include_ignored == self.explorer.show_ignored;
                if self.explorer.inflight.as_ref() == Some(path) {
                    self.explorer.inflight = None;
                }
                let listing = tree.value.as_deref().cloned().unwrap_or_default();
                let dir = match state.error {
                    Some(error) => Dir {
                        loading: false,
                        error: Some(error.to_owned()),
                        entries: vec![],
                        hides_ignored: !include_ignored,
                    },
                    None => Dir {
                        loading: false,
                        error: None,
                        hides_ignored: !listing.include_ignored,
                        entries: listing
                            .entries
                            .into_iter()
                            .map(|e| Entry {
                                name: e.name,
                                path: e.path,
                                dir: e.is_dir,
                                tracked: e.tracked,
                            })
                            .collect(),
                    },
                };
                // A folder read again keeps its listing when the read fails,
                // and an unchanged one leaves the drawn tree alone.
                let held = self.explorer.dirs.get(path);
                let kept = held.is_some_and(|held| {
                    *held == dir || dir.error.is_some() && !held.loading && held.error.is_none()
                });
                if current && !kept {
                    self.explorer.dirs_mut().insert(path.clone(), dir);
                }
                self.refresh_popout(cx);
            }
        }
        // A listing lost to a disconnect is retried after reconnecting.
        if !next.shell.connected
            && let Some(path) = self.explorer.inflight.take()
        {
            self.explorer.queue.push_front(path);
        }
        if next.shell.connected && !self.view.shell.connected {
            self.explorer.inflight = None;
        }
    }

    /// Show or hide git-ignored entries: every listing is read again.
    pub(in crate::ui) fn set_show_ignored(&mut self, show: bool, cx: &mut Context<Self>) {
        if self.explorer.show_ignored == show {
            return;
        }
        self.explorer.show_ignored = show;
        let listed: Vec<_> = self.explorer.dirs.keys().cloned().collect();
        self.explorer.dirs_mut().clear();
        self.explorer.queue.clear();
        for path in listed {
            self.explore(&path, cx);
        }
        cx.notify();
    }

    /// Continue queued listings once the view (and connection) is current.
    pub(in crate::ui) fn resume_explorer(&mut self, cx: &mut Context<Self>) {
        self.pump_explorer(cx);
    }
}

/// How a tree marks a path (review status letters), keyed by absolute path.
pub(in crate::ui) type Marks = HashMap<String, (char, u32)>;

pub(in crate::ui) type OnRow = std::rc::Rc<dyn Fn(&TreeRow, &mut Window, &mut App)>;

/// Draw `tree`: chevrons for folders, file icons, an optional status mark.
pub(in crate::ui) fn render_tree(
    id: &'static str,
    tree: &std::rc::Rc<Tree>,
    selected: Option<&str>,
    marks: &Marks,
    p: Palette,
    on_row: OnRow,
) -> AnyElement {
    let status = |text: String, tone: u32| {
        div()
            .px_3()
            .py_2()
            .text_size(px(chrome::scale::CAPTION))
            .text_color(rgb(tone))
            .child(text)
    };
    let mut head = div().flex().flex_col().pt_1();
    if tree.root.hides_ignored && !tree.root.loading && tree.root.error.is_none() {
        head = head.child(status("Git-ignored files are hidden.".into(), p.disabled));
    }
    if tree.hides_untracked && !tree.root.loading && tree.root.error.is_none() {
        head = head.child(status("Untracked files are hidden.".into(), p.disabled));
    } else if tree.untracked_unknown && tree.root.error.is_none() {
        head = head.child(status(
            "Git can’t say which files are tracked here, so all are shown.".into(),
            p.disabled,
        ));
    }
    if let Some(error) = &tree.root.error {
        head = head.child(status(
            format!("Couldn’t list this folder: {error}"),
            p.error,
        ));
    } else if tree.root.loading {
        head = head.child(status("Loading files…".into(), p.muted));
    } else if tree.rows.is_empty() {
        head = head.child(status(
            if tree.hides_untracked && !tree.root.entries.is_empty() {
                "Git tracks nothing in this folder.".into()
            } else {
                "This folder is empty.".into()
            },
            p.muted,
        ));
    }
    // Each row, and each folder's listing error, is one fixed-height line,
    // so the list builds only the lines in view (a tree can hold thousands).
    let lines: Vec<(usize, bool)> = tree
        .rows
        .iter()
        .enumerate()
        .flat_map(|(ix, row)| {
            std::iter::once((ix, false)).chain(row.error.is_some().then_some((ix, true)))
        })
        .collect();
    let truncated = tree.truncated.then(|| {
        status(
            format!("Showing the first {MAX_ROWS} entries. Collapse folders to see more."),
            p.muted,
        )
    });
    let tree = tree.clone();
    let selected = selected.map(str::to_owned);
    let marks = std::rc::Rc::new(marks.clone());
    let count = lines.len();
    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(head)
        .child(
            gpui::uniform_list(id, count, move |range, _, _| {
                range
                    .map(|line| {
                        let (ix, error) = lines[line];
                        let row = &tree.rows[ix];
                        let indent = 8. + row.depth as f32 * 14.;
                        if error {
                            return div()
                                .id((id, line))
                                .h(px(24.))
                                .pl(px(indent + 26.))
                                .pr_2()
                                .flex()
                                .items_center()
                                .text_size(px(chrome::scale::CAPTION))
                                .text_color(rgb(p.error))
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .child(row.error.clone().unwrap_or_default()),
                                );
                        }
                        tree_row(id, ix, row, indent, &selected, &marks, p, &on_row)
                    })
                    .collect::<Vec<_>>()
            })
            .flex_1()
            .pb_1(),
        )
        .children(truncated)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn tree_row(
    id: &'static str,
    ix: usize,
    row: &TreeRow,
    indent: f32,
    selected: &Option<String>,
    marks: &Marks,
    p: Palette,
    on_row: &OnRow,
) -> gpui::Stateful<Div> {
    let active = selected.as_deref() == Some(row.entry.path.as_str());
    let mark = marks.get(&row.entry.path).copied();
    let on_row = on_row.clone();
    let clicked = row.clone();
    div()
        .id((id, ix))
        .debug_selector({
            let name = format!("{id}-row-{}", row.entry.name);
            move || name
        })
        .h(px(24.))
        .pl(px(indent))
        .pr_2()
        .flex()
        .items_center()
        .gap_1()
        .cursor_pointer()
        .text_size(px(chrome::scale::META))
        .when(active, |d| d.bg(rgb(p.selected)))
        .hover(|s| s.bg(rgb(p.selected)))
        .on_click(move |_, window, cx| on_row(&clicked, window, cx))
        .child(div().w(px(12.)).flex_shrink_0().when(row.entry.dir, |d| {
            d.child(
                Icon::new(if row.expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size(px(12.))
                .text_color(rgb(p.muted)),
            )
        }))
        .child(
            Icon::new(if row.entry.dir {
                if row.expanded {
                    IconName::FolderOpen
                } else {
                    IconName::Folder
                }
            } else {
                IconName::File
            })
            .size(px(13.))
            .flex_shrink_0()
            .text_color(rgb(if active { p.accent } else { p.muted })),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(rgb(match mark {
                    Some((_, color)) => color,
                    None if active => p.text,
                    None => p.prose,
                }))
                .child(row.entry.name.clone()),
        )
        .when(row.loading, |d| {
            d.child(
                div()
                    .text_size(px(scale::OVERLINE))
                    .text_color(rgb(p.muted))
                    .child("…"),
            )
        })
        .when_some(mark, |d, (letter, color)| {
            d.child(
                div()
                    .flex_shrink_0()
                    .font_family(mono_font())
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(color))
                    .child(letter.to_string()),
            )
        })
}

/// Git's colour for a status letter.
pub(in crate::ui) fn status_color(letter: char, p: Palette) -> u32 {
    match letter {
        'A' | '?' => p.success,
        'D' => p.error,
        'U' => p.warning,
        'R' | 'C' => p.accent,
        _ => p.warning,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, path: &str, dir: bool) -> Entry {
        Entry {
            name: name.into(),
            path: path.into(),
            dir,
            tracked: None,
        }
    }

    #[test]
    fn trees_flatten_open_folders_in_order() {
        let mut explorer = Explorer::default();
        explorer.dirs_mut().insert(
            "/r".into(),
            Dir {
                entries: vec![
                    entry("src", "/r/src", true),
                    entry("a.txt", "/r/a.txt", false),
                ],
                ..Default::default()
            },
        );
        explorer.dirs_mut().insert(
            "/r/src".into(),
            Dir {
                entries: vec![entry("lib.rs", "/r/src/lib.rs", false)],
                ..Default::default()
            },
        );
        let closed = explorer.tree("/r", &BTreeSet::new(), false);
        assert_eq!(closed.rows.len(), 2);
        let open = explorer.tree("/r", &BTreeSet::from(["/r/src".to_owned()]), false);
        let names: Vec<_> = open
            .rows
            .iter()
            .map(|r| (r.depth, r.entry.name.as_str()))
            .collect();
        assert_eq!(names, [(0, "src"), (1, "lib.rs"), (0, "a.txt")]);
        // An expanded folder not yet listed shows as loading.
        let pending = explorer.tree("/r", &BTreeSet::from(["/r/other".to_owned()]), false);
        assert!(!pending.rows[0].loading);
        let unlisted = Explorer::default().tree("/x", &BTreeSet::new(), false);
        assert!(unlisted.root.loading);
    }

    #[test]
    fn tracked_only_trees_leave_out_what_git_does_not_track() {
        let marked = |name: &str, path: &str, dir: bool, tracked: bool| Entry {
            tracked: Some(tracked),
            ..entry(name, path, dir)
        };
        let mut explorer = Explorer::default();
        explorer.dirs_mut().insert(
            "/r".into(),
            Dir {
                entries: vec![
                    marked("new", "/r/new", true, false),
                    marked("src", "/r/src", true, true),
                    marked("notes.txt", "/r/notes.txt", false, false),
                    marked("README.md", "/r/README.md", false, true),
                ],
                ..Default::default()
            },
        );
        explorer.dirs_mut().insert(
            "/r/src".into(),
            Dir {
                entries: vec![
                    marked("lib.rs", "/r/src/lib.rs", false, true),
                    marked("scratch.rs", "/r/src/scratch.rs", false, false),
                ],
                ..Default::default()
            },
        );
        let names = |tree: &Tree| -> Vec<String> {
            tree.rows.iter().map(|r| r.entry.name.clone()).collect()
        };
        let open = BTreeSet::from(["/r/src".to_owned()]);
        let all = explorer.tree("/r", &open, false);
        assert_eq!(
            names(&all),
            [
                "new",
                "src",
                "lib.rs",
                "scratch.rs",
                "notes.txt",
                "README.md"
            ]
        );
        assert!(!all.hides_untracked);
        let tracked = explorer.tree("/r", &open, true);
        assert_eq!(names(&tracked), ["src", "lib.rs", "README.md"]);
        assert!(tracked.hides_untracked && !tracked.untracked_unknown);
        // A listing without marks (no repository, an older hub) shows all.
        explorer.dirs_mut().insert(
            "/x".into(),
            Dir {
                entries: vec![entry("a.txt", "/x/a.txt", false)],
                ..Default::default()
            },
        );
        let unmarked = explorer.tree("/x", &BTreeSet::new(), true);
        assert_eq!(names(&unmarked), ["a.txt"]);
        assert!(!unmarked.hides_untracked && unmarked.untracked_unknown);
    }
}
