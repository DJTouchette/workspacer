//! A sidebar session's right-click menu: the everyday actions on one agent
//! (open, rename, stop, resume, start another in its folder, copy, archive)
//! without first opening it. Every row runs the same path its button
//! elsewhere does; the menu only gathers them.
use super::*;
use gpui::{AnyElement, MouseButton, Pixels, Point};
use wks_native::kernel::SessionId;

pub(in crate::ui) struct SessionMenu {
    pub session: SessionId,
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
            Self::Clear => IconName::EyeOff,
            Self::Archive | Self::Restore => IconName::Inbox,
        }
    }

    /// Rows that change or end something sit below a divider.
    fn grouped_last(self) -> bool {
        matches!(self, Self::Clear | Self::Archive | Self::Restore)
    }
}

/// What the menu can do for a session, given where things stand.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::ui) struct Facts {
    pub connected: bool,
    pub demo: bool,
    /// On a linked machine: its folder and archive are not this computer's.
    pub remote: bool,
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
}

/// The rows offered, in order.
pub(in crate::ui) fn items(f: Facts) -> Vec<Item> {
    let live = f.connected && !f.demo;
    let mut rows = vec![Item::Open];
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
        self.session_menu = Some(SessionMenu { session, position });
        cx.notify();
    }

    fn session_menu_facts(&self, session: &Session) -> Facts {
        let remote = wks_native::topology::federation::host_of(session.id.as_str()).is_some();
        let cwd = session.cwd.as_str();
        Facts {
            connected: self.view.shell.connected,
            demo: self.demo,
            remote,
            working: session.working(),
            stopped: session.stopped(),
            resumable: session.provider.resumable(),
            pinned: self.requested_session.is_some(),
            archived: self.archived(session.id.as_str()),
            finished_child: !session.parent_session_id.is_empty()
                && wks_native::sessions::child_agents::session_finished(session),
            folder_here: !remote && !cwd.is_empty() && std::path::Path::new(cwd).is_dir(),
            has_folder: !cwd.is_empty(),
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
        let rows = items(self.session_menu_facts(session));
        let title = self.session_title(session);
        let workspace = cx.entity().downgrade();
        let close = move |_: &gpui::MouseDownEvent, _: &mut Window, cx: &mut App| {
            let _ = workspace.update(cx, |this, cx| {
                this.session_menu = None;
                cx.notify();
            });
        };
        let mut list = div()
            .id("session-menu")
            .debug_selector(|| "session-menu".into())
            .min_w(px(220.))
            .max_w(px(320.))
            .p_1()
            .flex()
            .flex_col()
            .gap(px(2.))
            .rounded(px(p.control_radius))
            .border_1()
            .border_color(rgb(p.border))
            .bg(rgb(p.surface))
            .shadow(chrome::floating_shadow(p))
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .px_2()
                    .pt_1()
                    .pb(px(2.))
                    .truncate()
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(title),
            );
        let mut divided = false;
        for item in rows {
            if item.grouped_last() && !divided {
                divided = true;
                list = list.child(div().my(px(2.)).h(px(1.)).bg(rgb(p.border)));
            }
            let danger = matches!(item, Item::Archive | Item::Stop);
            list = list.child(
                chrome::interactive_control(div().id(item.id()), p, true)
                    .debug_selector(move || format!("session-menu-{}", item.id()))
                    .px_2()
                    .py(px(6.))
                    .rounded(px(p.control_radius))
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .text_size(px(scale::META))
                    .text_color(rgb(if danger { p.error } else { p.text }))
                    .hover(|d| d.bg(rgb(p.selected)))
                    .child(
                        Icon::new(item.icon())
                            .size(px(icon_size::MD))
                            .text_color(rgb(if danger { p.error } else { p.muted })),
                    )
                    .child(div().flex_1().child(item.label()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.run_session_menu(item, window, cx)
                    })),
            );
        }
        let layer = div()
            .id("session-menu-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(MouseButton::Left, close.clone())
            .on_mouse_down(MouseButton::Right, close)
            .child(
                gpui::anchored()
                    .anchor(gpui::Corner::TopLeft)
                    .position(menu.position)
                    .snap_to_window_with_margin(px(8.))
                    .child(list),
            );
        Some(gpui::deferred(layer).with_priority(2).into_any_element())
    }

    fn run_session_menu(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        let Some(SessionMenu { session: id, .. }) = self.session_menu.take() else {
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
        if !items(self.session_menu_facts(&session)).contains(&item) {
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
