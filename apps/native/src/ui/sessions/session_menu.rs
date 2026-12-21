//! A sidebar session's right-click menu: the everyday actions on one agent
//! (open, rename, stop, resume, start another in its folder, copy, triage,
//! archive) without first opening it. Every row runs the same path its button
//! elsewhere does; the menu only gathers them.
use super::*;
use gpui::{AnyElement, MouseButton, Pixels, Point};
use wks_native::kernel::SessionId;
use wks_native::sessions::requests::TriageChange;
use wks_native::sessions::triage::LaterPreset;

pub(in crate::ui) struct SessionMenu {
    pub session: SessionId,
    /// Its lineage root, which triage acts on.
    pub root: SessionId,
    pub position: Point<Pixels>,
}

/// One menu row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Item {
    Open,
    Rename,
    Stop,
    Resume,
    NewHere,
    FilterProject,
    CopyFolder,
    CopyId,
    ShowFolder,
    Pin,
    Unpin,
    MoveUp,
    MoveDown,
    Later(LaterPreset),
    Done,
    BringBack,
    Clear,
    Archive,
    Restore,
}

impl Item {
    fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Rename => "Rename…",
            Self::Stop => "Stop current turn",
            Self::Resume => "Resume…",
            Self::NewHere => "New session in this folder",
            Self::FilterProject => "Show only this project",
            Self::CopyFolder => "Copy folder path",
            Self::CopyId => "Copy session ID",
            Self::ShowFolder => "Show folder",
            Self::Pin => "Pin",
            Self::Unpin => "Unpin",
            Self::MoveUp => "Move up",
            Self::MoveDown => "Move down",
            Self::Later(LaterPreset::Hour) => "Do later · in 1 hour",
            Self::Later(LaterPreset::Evening) => "Do later · this evening",
            Self::Later(LaterPreset::Tomorrow) => "Do later · tomorrow",
            Self::Later(LaterPreset::NextWeek) => "Do later · next week",
            Self::Later(LaterPreset::Open) => "Do later · until I bring it back",
            Self::Done => "Mark done",
            Self::BringBack => "Bring back",
            Self::Clear => "Clear from sidebar",
            Self::Archive => "Archive",
            Self::Restore => "Restore from archive",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Rename => "rename",
            Self::Stop => "stop",
            Self::Resume => "resume",
            Self::NewHere => "new-here",
            Self::FilterProject => "filter-project",
            Self::CopyFolder => "copy-folder",
            Self::CopyId => "copy-id",
            Self::ShowFolder => "show-folder",
            Self::Pin => "pin",
            Self::Unpin => "unpin",
            Self::MoveUp => "move-up",
            Self::MoveDown => "move-down",
            Self::Later(LaterPreset::Hour) => "later-hour",
            Self::Later(LaterPreset::Evening) => "later-evening",
            Self::Later(LaterPreset::Tomorrow) => "later-tomorrow",
            Self::Later(LaterPreset::NextWeek) => "later-next-week",
            Self::Later(LaterPreset::Open) => "later-open",
            Self::Done => "done",
            Self::BringBack => "bring-back",
            Self::Clear => "clear",
            Self::Archive => "archive",
            Self::Restore => "restore",
        }
    }

    fn icon(self) -> IconName {
        match self {
            Self::Open => IconName::ArrowRight,
            Self::Rename => IconName::Replace,
            Self::Stop => IconName::CircleX,
            Self::Resume => IconName::Redo,
            Self::NewHere => IconName::Plus,
            Self::FilterProject => IconName::Search,
            Self::CopyFolder | Self::CopyId => IconName::Copy,
            Self::ShowFolder => IconName::FolderOpen,
            Self::Pin => IconName::Star,
            Self::Unpin => IconName::StarOff,
            Self::MoveUp => IconName::ChevronUp,
            Self::MoveDown => IconName::ChevronDown,
            Self::Later(_) => IconName::Calendar,
            Self::Done => IconName::CircleCheck,
            Self::BringBack => IconName::Undo,
            Self::Clear => IconName::EyeOff,
            Self::Archive | Self::Restore => IconName::Inbox,
        }
    }

    /// Rows sit in groups, a divider between: everyday actions, triage,
    /// then those that change or end something.
    fn group(self) -> u8 {
        match self {
            Self::Clear | Self::Archive | Self::Restore => 2,
            Self::Pin
            | Self::Unpin
            | Self::MoveUp
            | Self::MoveDown
            | Self::Later(_)
            | Self::Done
            | Self::BringBack => 1,
            _ => 0,
        }
    }
}

/// Where the session's lineage stands in the hub's triage document.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) enum TriageFacts {
    /// The hub keeps no triage, or this session cannot use it here.
    #[default]
    Off,
    /// Shown in the Status view: only bringing a lineage back is offered.
    Status { set_aside: bool },
    /// Shown in the Triage view.
    Triage {
        pinned: bool,
        /// First and last among the pins (no Move up / Move down).
        first: bool,
        last: bool,
        later: bool,
        done: bool,
        /// Which Do later choices are offered now, in
        /// [`LaterPreset::ALL`]'s order (a time past or skipped is not).
        presets: [bool; 5],
    },
}

/// What the menu can do for a session, given where things stand.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::ui) struct Facts {
    pub connected: bool,
    pub demo: bool,
    /// On a linked machine: its folder and archive are not this computer's.
    pub remote: bool,
    /// A linked machine's Lookout: read here, never controlled.
    pub read_only: bool,
    pub working: bool,
    pub stopped: bool,
    pub resumable: bool,
    /// This window is pinned to one session by `--session`.
    pub pinned: bool,
    pub archived: bool,
    /// A finished nested child, which the sidebar clears rather than archives.
    pub finished_child: bool,
    /// Its folder exists on this computer.
    pub folder_here: bool,
    pub has_folder: bool,
    pub triage: TriageFacts,
}

/// A context menu's narrowest width.
const MENU_MIN_WIDTH: f32 = 220.;
/// Its widest: longer titles truncate.
const MENU_MAX_WIDTH: f32 = 320.;
/// The space between rows, and around a group's divider.
const MENU_GAP: f32 = 2.;
/// A row's vertical padding.
const MENU_ROW_PAD: f32 = 6.;
/// How far a menu stays from the window's edges.
const MENU_MARGIN: f32 = 8.;

/// A right-click menu's surface: rows stack inside; clicks inside never
/// reach the backdrop.
pub(in crate::ui) fn menu_surface(id: &'static str, p: Palette) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || id.into())
        .min_w(px(MENU_MIN_WIDTH))
        .p_1()
        .flex()
        .flex_col()
        .rounded(px(p.control_radius))
        .border_1()
        .border_color(rgb(p.border))
        .bg(rgb(p.surface))
        .shadow(chrome::floating_shadow(p))
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
}

/// The hairline between a menu's groups.
pub(in crate::ui) fn menu_divider(p: Palette) -> Div {
    div().my(px(MENU_GAP)).h(px(1.)).bg(rgb(p.border))
}

/// One menu row: icon and label, in the error colour when it ends
/// something. The caller adds its click.
pub(in crate::ui) fn menu_row(
    id: &'static str,
    selector: String,
    icon: IconName,
    label: impl Into<SharedString>,
    danger: bool,
    p: Palette,
) -> Stateful<Div> {
    chrome::interactive_control(div().id(id), p, true)
        .debug_selector(move || selector.clone())
        .px_2()
        .py(px(MENU_ROW_PAD))
        .rounded(px(p.control_radius))
        .flex()
        .items_center()
        .gap_2()
        .cursor_pointer()
        .text_size(px(scale::META))
        .text_color(rgb(if danger { p.error } else { p.text }))
        .hover(|d| d.bg(rgb(p.selected)))
        .child(
            Icon::new(icon)
                .size(px(icon_size::MD))
                .text_color(rgb(if danger { p.error } else { p.muted })),
        )
        .child(div().flex_1().child(label.into()))
}

/// A press outside the menu: `dismiss` closes it.
pub(in crate::ui) fn menu_closer(
    cx: &mut Context<Workspace>,
    dismiss: fn(&mut Workspace),
) -> impl Fn(&gpui::MouseDownEvent, &mut Window, &mut App) + Clone + 'static {
    let workspace = cx.entity().downgrade();
    move |_: &gpui::MouseDownEvent, _: &mut Window, cx: &mut App| {
        let _ = workspace.update(cx, |this, cx| {
            dismiss(this);
            cx.notify();
        });
    }
}

/// The menu over a backdrop that closes it, anchored where it was opened.
pub(in crate::ui) fn menu_layer(
    id: &'static str,
    position: Point<Pixels>,
    list: Stateful<Div>,
    close: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    let layer = div()
        .id(id)
        .absolute()
        .inset_0()
        .occlude()
        .on_mouse_down(MouseButton::Left, close.clone())
        .on_mouse_down(MouseButton::Right, close)
        .child(
            gpui::anchored()
                .anchor(gpui::Corner::TopLeft)
                .position(position)
                .snap_to_window_with_margin(px(MENU_MARGIN))
                .child(list),
        );
    gpui::deferred(layer).with_priority(2).into_any_element()
}

/// The rows offered, in order.
pub(in crate::ui) fn items(f: Facts) -> Vec<Item> {
    let live = f.connected && !f.demo;
    let mut rows = vec![Item::Open];
    let live = live && !f.read_only;
    if live {
        rows.push(Item::Rename);
    }
    if live && f.working {
        rows.push(Item::Stop);
    }
    if live && f.stopped && f.resumable && !f.remote && !f.pinned {
        rows.push(Item::Resume);
    }
    if f.has_folder {
        if live && !f.remote && !f.pinned {
            rows.push(Item::NewHere);
        }
        rows.push(Item::FilterProject);
        rows.push(Item::CopyFolder);
    }
    rows.push(Item::CopyId);
    if f.folder_here && !f.remote {
        rows.push(Item::ShowFolder);
    }
    match f.triage {
        TriageFacts::Off => {}
        TriageFacts::Status { set_aside } => {
            if set_aside {
                rows.push(Item::BringBack);
            }
        }
        TriageFacts::Triage {
            pinned,
            first,
            last,
            later,
            done,
            presets,
        } => {
            if pinned {
                rows.push(Item::Unpin);
                if !first {
                    rows.push(Item::MoveUp);
                }
                if !last {
                    rows.push(Item::MoveDown);
                }
            } else {
                rows.push(Item::Pin);
            }
            if later || done {
                rows.push(Item::BringBack);
            }
            if !later {
                rows.extend(
                    LaterPreset::ALL
                        .into_iter()
                        .zip(presets)
                        .filter(|(_, offered)| *offered)
                        .map(|(preset, _)| Item::Later(preset)),
                );
            }
            if !done {
                rows.push(Item::Done);
            }
        }
    }
    if f.finished_child {
        rows.push(Item::Clear);
    } else if live && !f.remote {
        rows.push(if f.archived {
            Item::Restore
        } else {
            Item::Archive
        });
    }
    rows
}

impl Workspace {
    /// Open the menu for `session` where the pointer was pressed.
    pub(in crate::ui) fn open_session_menu(
        &mut self,
        session: SessionId,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.nav_menu = None;
        self.links.menu = None;
        self.lookout.menu = None;
        let root = SessionId::from(self.lineage_root(session.as_str(), cx).as_str());
        self.session_menu = Some(SessionMenu {
            session,
            root,
            position,
        });
        cx.notify();
    }

    fn session_menu_facts(&self, session: &Session, root: &str, cx: &App) -> Facts {
        let remote = wks_native::topology::federation::host_of(session.id.as_str()).is_some();
        let triage = self.menu_triage_facts(root, remote, cx);
        let cwd = session.cwd.as_str();
        Facts {
            connected: self.view.shell.connected,
            demo: self.demo,
            remote,
            read_only: session.read_only_here(),
            working: session.working(),
            stopped: session.stopped(),
            resumable: session.provider.resumable(),
            pinned: self.requested_session.is_some(),
            archived: self.archived(session.id.as_str()),
            finished_child: !session.parent_session_id.is_empty()
                && wks_native::sessions::child_agents::session_finished(session),
            folder_here: !remote && !cwd.is_empty() && std::path::Path::new(cwd).is_dir(),
            has_folder: !cwd.is_empty(),
            triage,
        }
    }

    fn menu_triage_facts(&self, root: &str, remote: bool, cx: &App) -> TriageFacts {
        use wks_native::sessions::sets::Triage;
        if remote || !self.triage_available() {
            return TriageFacts::Off;
        }
        let state = self.triage_state(root);
        if self.settings.sidebar_view == wks_native::shell::navigation::SidebarView::Status {
            return TriageFacts::Status {
                set_aside: matches!(state, Some(Triage::Later(_) | Triage::Done(_))),
            };
        }
        let set = self.view.sessions.triage_set();
        // Moves are among the pins listed: a pin a filter hides keeps its
        // place after them.
        let order = self.listed_pins(cx);
        let now = chrono::Local::now();
        TriageFacts::Triage {
            pinned: set.is_some_and(|set| set.pinned.contains_key(root)),
            first: order.first().is_none_or(|id| id == root),
            last: order.last().is_none_or(|id| id == root),
            later: matches!(state, Some(Triage::Later(_))),
            done: matches!(state, Some(Triage::Done(_))),
            presets: LaterPreset::ALL.map(|preset| preset.until(&now).is_some()),
        }
    }

    /// The open session menu over everything, with a backdrop that closes it.
    pub(in crate::ui) fn render_session_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.session_menu.as_ref()?;
        let session = self
            .view
            .sessions
            .roster
            .iter()
            .find(|s| s.id == menu.session)?;
        let p = self.palette();
        let rows = items(self.session_menu_facts(session, menu.root.as_str(), cx));
        let title = self.session_title(session);
        let close = menu_closer(cx, |this| this.session_menu = None);
        let mut list = menu_surface("session-menu", p)
            .max_w(px(MENU_MAX_WIDTH))
            .gap(px(MENU_GAP))
            .child(
                div()
                    .px_2()
                    .pt_1()
                    .pb(px(MENU_GAP))
                    .truncate()
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(title),
            );
        let mut group = 0;
        for item in rows {
            if item.group() != group {
                group = item.group();
                list = list.child(menu_divider(p));
            }
            let danger = matches!(item, Item::Archive | Item::Stop);
            list = list.child(
                menu_row(
                    item.id(),
                    format!("session-menu-{}", item.id()),
                    item.icon(),
                    item.label(),
                    danger,
                    p,
                )
                .on_click(
                    cx.listener(move |this, _, window, cx| this.run_session_menu(item, window, cx)),
                ),
            );
        }
        Some(menu_layer(
            "session-menu-backdrop",
            menu.position,
            list,
            close,
        ))
    }

    fn run_session_menu(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        let Some(SessionMenu {
            session: id, root, ..
        }) = self.session_menu.take()
        else {
            return;
        };
        // Read now, not when painted: the row may have changed since.
        let Some(session) = self
            .view
            .sessions
            .roster
            .iter()
            .find(|s| s.id == id)
            .cloned()
        else {
            cx.notify();
            return;
        };
        if !items(self.session_menu_facts(&session, root.as_str(), cx)).contains(&item) {
            cx.notify();
            return;
        }
        let copy = |text: String, cx: &mut Context<Self>| {
            cx.write_to_clipboard(ClipboardItem::new_string(text))
        };
        match item {
            Item::Open => self.open_from_menu(&id, cx),
            Item::Rename => {
                if self.view.sessions.selected.as_ref() == Some(&id)
                    && self.view.sessions.child.is_none()
                {
                    self.new_session = false;
                    self.open_feature(Screen::Session, window, cx);
                } else {
                    // Details read the selected session: open them once
                    // the selection has landed.
                    self.details_pending = Some(id.clone());
                    self.open_from_menu(&id, cx);
                }
            }
            Item::Stop => self.command(
                Command::Act {
                    session: id,
                    action: Action::Stop,
                },
                cx,
            ),
            Item::Resume => self.resume_session(&session, window, cx),
            Item::NewHere => self.new_agent_in_project(session.cwd.to_string(), window, cx),
            Item::FilterProject => {
                self.project_filter = Some(session.cwd.to_string());
                self.search
                    .update(cx, |input, cx| input.set_value("", window, cx));
            }
            Item::CopyFolder => copy(session.cwd.to_string(), cx),
            Item::CopyId => copy(id.to_string(), cx),
            Item::ShowFolder => cx.open_with_system(std::path::Path::new(session.cwd.as_str())),
            Item::Pin | Item::Unpin | Item::Done | Item::BringBack => {
                let session = root.to_string();
                self.change_triage(
                    match item {
                        Item::Pin => TriageChange::Pin { session },
                        Item::Unpin => TriageChange::Unpin { session },
                        Item::Done => TriageChange::Done { session },
                        _ => TriageChange::Restore { session },
                    },
                    cx,
                );
            }
            Item::MoveUp => self.move_pin(root.as_str(), -1, cx),
            Item::MoveDown => self.move_pin(root.as_str(), 1, cx),
            Item::Later(preset) => {
                if let Some(until) = preset.until(&chrono::Local::now()) {
                    self.change_triage(
                        TriageChange::Later {
                            session: root.to_string(),
                            until,
                        },
                        cx,
                    );
                }
            }
            Item::Clear => self.clear_children(vec![super::sidebar::session_clear(&session)], cx),
            Item::Archive | Item::Restore => self.archive_from_ui(id.as_str(), window, cx),
        }
        cx.notify();
    }

    fn open_from_menu(&mut self, id: &SessionId, cx: &mut Context<Self>) {
        self.new_session = false;
        self.screen = Screen::Conversation;
        self.command(Command::Select(id.clone()), cx);
    }

    /// Session details asked for from a menu, opened once that session is
    /// the one shown. Dropped if another selection wins first.
    pub(in crate::ui) fn open_pending_details(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.details_pending.as_ref() else {
            return;
        };
        if self.view.sessions.selected.as_ref() == Some(id) {
            self.details_pending = None;
            self.open_feature(Screen::Session, window, cx);
        } else if self.navigation_selected.as_ref() != Some(id) {
            self.details_pending = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live() -> Facts {
        Facts {
            connected: true,
            has_folder: true,
            folder_here: true,
            ..Default::default()
        }
    }

    #[test]
    fn a_running_local_session_offers_stop_and_archive_but_not_resume() {
        let rows = items(Facts {
            working: true,
            resumable: true,
            ..live()
        });
        assert!(rows.contains(&Item::Stop));
        assert!(rows.contains(&Item::Archive));
        assert!(!rows.contains(&Item::Resume));
        assert_eq!(rows[0], Item::Open);
    }

    #[test]
    fn a_stopped_session_offers_resume_only_when_its_provider_can() {
        let stopped = Facts {
            stopped: true,
            ..live()
        };
        assert!(!items(stopped).contains(&Item::Resume));
        assert!(
            items(Facts {
                resumable: true,
                ..stopped
            })
            .contains(&Item::Resume)
        );
        assert!(
            !items(Facts {
                resumable: true,
                pinned: true,
                ..stopped
            })
            .contains(&Item::Resume)
        );
    }

    #[test]
    fn a_linked_machines_session_offers_no_local_folder_or_archive_actions() {
        let rows = items(Facts {
            remote: true,
            stopped: true,
            resumable: true,
            ..live()
        });
        for local in [Item::Resume, Item::NewHere, Item::ShowFolder, Item::Archive] {
            assert!(!rows.contains(&local), "{local:?}");
        }
        assert!(rows.contains(&Item::CopyFolder));
    }

    #[test]
    fn a_linked_machines_lookout_offers_no_controls() {
        let rows = items(Facts {
            remote: true,
            read_only: true,
            working: true,
            ..live()
        });
        for control in [Item::Rename, Item::Stop, Item::Resume, Item::Archive] {
            assert!(!rows.contains(&control), "{control:?}");
        }
        assert!(rows.contains(&Item::Open));
        assert!(rows.contains(&Item::CopyId));
    }

    #[test]
    fn offline_keeps_only_reading_and_copying() {
        let rows = items(Facts {
            connected: false,
            working: true,
            ..live()
        });
        assert_eq!(
            rows,
            [
                Item::Open,
                Item::FilterProject,
                Item::CopyFolder,
                Item::CopyId,
                Item::ShowFolder
            ]
        );
    }

    #[test]
    fn triage_rows_follow_the_lineages_state() {
        let triage = |pinned, first, last, later, done, evening: bool| Facts {
            triage: TriageFacts::Triage {
                pinned,
                first,
                last,
                later,
                done,
                presets: [true, evening, true, true, true],
            },
            ..live()
        };
        let fresh = items(triage(false, false, false, false, false, false));
        assert!(fresh.contains(&Item::Pin) && fresh.contains(&Item::Done));
        assert!(!fresh.contains(&Item::BringBack));
        assert!(
            !fresh.contains(&Item::Later(LaterPreset::Evening)),
            "past 18:00"
        );
        assert!(fresh.contains(&Item::Later(LaterPreset::Open)));
        // A Done group stays below the triage rows.
        assert_eq!(fresh.last(), Some(&Item::Archive));
        let top_pin = items(triage(true, true, false, false, false, true));
        assert!(top_pin.contains(&Item::Unpin) && top_pin.contains(&Item::MoveDown));
        assert!(!top_pin.contains(&Item::MoveUp));
        assert!(top_pin.contains(&Item::Later(LaterPreset::Evening)));
        let later = items(triage(false, false, false, true, false, true));
        assert!(later.contains(&Item::BringBack) && later.contains(&Item::Done));
        assert!(!later.iter().any(|item| matches!(item, Item::Later(_))));
        // The Status view only brings a set-aside lineage back.
        let status = items(Facts {
            triage: TriageFacts::Status { set_aside: true },
            ..live()
        });
        assert!(status.contains(&Item::BringBack) && !status.contains(&Item::Pin));
        assert!(!items(live()).contains(&Item::BringBack));
    }

    #[test]
    fn finished_children_clear_and_archived_sessions_restore() {
        assert!(
            items(Facts {
                finished_child: true,
                ..live()
            })
            .contains(&Item::Clear)
        );
        let archived = items(Facts {
            archived: true,
            ..live()
        });
        assert!(archived.contains(&Item::Restore));
        assert!(!archived.contains(&Item::Archive));
    }
}
