//! A sidebar session's right-click menu: the everyday actions on one agent
//! (open, rename, stop, resume, start another in its folder, copy, triage,
//! archive) without first opening it. Every row runs the same path its button
//! elsewhere does; the menu only gathers them.
use super::*;
use gpui::{AnyElement, MouseButton, Pixels, Point};
use wks_native::kernel::SessionId;
use wks_native::sessions::requests::TriageChange;
use wks_native::sessions::triage::{LaterPreset, LaterUntil as _};

pub(in crate::ui) struct SessionMenu {
    pub session: SessionId,
    /// Its lineage root, which triage acts on.
    pub root: SessionId,
    pub position: Point<Pixels>,
}

pub(in crate::ui) use wks_native::kernel::sidebar::menu::{Facts, Item, TriageFacts, items};

/// The icon a row draws, by the name the shared menu gives it.
pub(in crate::ui) fn icon(item: Item) -> IconName {
    match item.icon() {
        "arrow-right" => IconName::ArrowRight,
        "arrow-left" => IconName::ArrowLeft,
        "panel-right" => IconName::PanelRight,
        "external-link" => IconName::ExternalLink,
        "replace" => IconName::Replace,
        "circle-x" => IconName::CircleX,
        "redo" => IconName::Redo,
        "plus" => IconName::Plus,
        "search" => IconName::Search,
        "copy" => IconName::Copy,
        "folder-open" => IconName::FolderOpen,
        "star" => IconName::Star,
        "star-off" => IconName::StarOff,
        "chevron-up" => IconName::ChevronUp,
        "chevron-down" => IconName::ChevronDown,
        "calendar" => IconName::Calendar,
        "circle-check" => IconName::CircleCheck,
        "undo" => IconName::Undo,
        "eye-off" => IconName::EyeOff,
        "inbox" => IconName::Inbox,
        other => unreachable!("no icon for {other}: add it here"),
    }
}

/// A context menu's narrowest width.
const MENU_MIN_WIDTH: f32 = 220.;
/// Its widest: longer titles truncate.
pub(in crate::ui) const MENU_MAX_WIDTH: f32 = 320.;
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
    div()
        .flex_shrink_0()
        .my(px(MENU_GAP))
        .h(px(1.))
        .bg(rgb(p.border))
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
        .flex_shrink_0()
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

/// The menu over a backdrop that closes it, anchored where it was opened and
/// kept inside the window: one too tall for it scrolls.
pub(in crate::ui) fn menu_layer(
    id: &'static str,
    position: Point<Pixels>,
    list: Stateful<Div>,
    close: impl Fn(&gpui::MouseDownEvent, &mut Window, &mut App) + Clone + 'static,
    window: &Window,
) -> AnyElement {
    let margin = px(MENU_MARGIN);
    // Around the window on Wayland, and outside what the anchor snaps to.
    let edge = margin + window.client_inset().unwrap_or_default();
    let list = list
        .max_h(window.viewport_size().height - edge * 2.)
        .overflow_y_scroll();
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
                .snap_to_window_with_margin(margin)
                .child(list),
        );
    gpui::deferred(layer).with_priority(2).into_any_element()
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
        self.close_split_menu();
        let root = SessionId::from(self.lineage_root(session.as_str(), cx).as_str());
        self.session_menu = Some(SessionMenu {
            session,
            root,
            position,
        });
        cx.notify();
    }

    /// The menu's items for `session`, listed under `root`.
    pub(in crate::ui) fn session_menu_items(
        &self,
        session: &Session,
        root: &str,
        cx: &App,
    ) -> Vec<Item> {
        let mut items = items(self.session_menu_facts(session, root, cx));
        // A finished child is cleared, not archived: with an agent still at
        // work under it, it waits for that.
        let roster = &self.view.sessions.roster;
        if roster.iter().any(|s| s.id == session.parent_session_id)
            && wks_native::sessions::child_agents::session_finished(session)
        {
            items.retain(|item| *item != Item::Archive);
        }
        items
    }

    fn session_menu_facts(&self, session: &Session, root: &str, cx: &App) -> Facts {
        use wks_native::topology::session_move::Offer;
        let offer = self.move_offer(session);
        let remote = wks_native::topology::federation::host_of(session.id.as_str()).is_some();
        let triage = self.menu_triage_facts(root, cx);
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
            beside: self.may_open_beside(session.id.as_str()),
            own_window: self.may_open_in_window(session.id.as_str()),
            finished_child: !session.parent_session_id.is_empty() && self.clearable_child(session),
            folder_here: !remote && !cwd.is_empty() && std::path::Path::new(cwd).is_dir(),
            has_folder: !cwd.is_empty(),
            continue_there: offer == Some(Offer::There),
            continue_here: offer == Some(Offer::Here),
            triage,
        }
    }

    fn menu_triage_facts(&self, root: &str, cx: &App) -> TriageFacts {
        use wks_native::sessions::sets::Triage;
        if !self.may_triage(root) {
            return TriageFacts::Off;
        }
        let state = self.triage_state(root);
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
    pub(in crate::ui) fn render_session_menu(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.session_menu.as_ref()?;
        let session = self
            .view
            .sessions
            .roster
            .iter()
            .find(|s| s.id == menu.session)?;
        let p = self.palette();
        let rows = self.session_menu_items(session, menu.root.as_str(), cx);
        let title = self.session_title(session);
        let close = menu_closer(cx, |this| this.session_menu = None);
        let mut list = self
            .with_menu_keys(menu_surface("session-menu", p), cx)
            .max_w(px(MENU_MAX_WIDTH))
            .gap(px(MENU_GAP))
            .child(
                div()
                    .debug_selector(|| "session-menu-title".into())
                    .flex_shrink_0()
                    .px_2()
                    .pt_1()
                    .pb(px(MENU_GAP))
                    .truncate()
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(title),
            );
        let mut group = 0;
        // After the title.
        let mut at = 1;
        for item in rows {
            if item.group() != group {
                group = item.group();
                list = list.child(menu_divider(p));
                at += 1;
            }
            let danger = item.danger();
            let row = self.menu_stop(
                at,
                item.id(),
                menu_row(
                    item.id(),
                    format!("session-menu-{}", item.id()),
                    icon(item),
                    item.label(),
                    danger,
                    p,
                )
                .on_click(
                    cx.listener(move |this, _, window, cx| this.run_session_menu(item, window, cx)),
                ),
            );
            list = list.child(row);
            at += 1;
        }
        Some(menu_layer(
            "session-menu-backdrop",
            menu.position,
            list,
            close,
            window,
        ))
    }

    fn run_session_menu(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        let Some(SessionMenu {
            session: id, root, ..
        }) = self.session_menu.take()
        else {
            return;
        };
        self.run_session_item(item, id, root, window, cx);
    }

    /// Do `item` on the session `id`, listed under `root`, if it is still
    /// offered.
    pub(in crate::ui) fn run_session_item(
        &mut self,
        item: Item,
        id: SessionId,
        root: SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
        if !self
            .session_menu_items(&session, root.as_str(), cx)
            .contains(&item)
        {
            cx.notify();
            return;
        }
        let copy = |text: String, cx: &mut Context<Self>| {
            cx.write_to_clipboard(ClipboardItem::new_string(text))
        };
        match item {
            Item::Open => self.open_from_menu(&id, cx),
            Item::Beside => self.open_beside(id.as_str(), window, cx),
            Item::OwnWindow => self.open_in_window(id.as_str(), window, cx),
            // Its chat is on screen: the page is shown there.
            Item::Rename if self.in_open_split(id.as_str()) => {
                self.go_to_session(id, window, cx);
                self.with_chat_in_use(window, cx, |chat, window, cx| {
                    chat.open_feature(Screen::Session, window, cx)
                });
            }
            Item::Rename => {
                if self.view.sessions.selected.as_ref() == Some(&id)
                    && self.view.sessions.child.is_none()
                {
                    self.new_session = false;
                    self.open_feature(Screen::Session, window, cx);
                } else if !self.send_to_window(id.as_str(), cx, |chat, window, cx| {
                    chat.open_feature(Screen::Session, window, cx)
                }) {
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
            Item::ContinueThere | Item::ContinueHere => self.start_moving(id, window, cx),
            Item::FilterProject => {
                self.project_filter = Some(session.folder());
                self.triage.mark = None;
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
            Item::Clear => self.clear_child(&session, cx),
            Item::Archive | Item::Restore => self.archive_from_ui(id.as_str(), window, cx),
        }
        cx.notify();
    }

    /// A row's Stop or Continue that was refused, for a chat that is not the
    /// open one: said in the sidebar, by the chat's name.
    pub(in crate::ui) fn note_unopened_refusal(
        &mut self,
        view: &View,
        receipt: &wks_native::controller::ActionReceipt,
    ) {
        let Some(error) = &receipt.error else {
            return;
        };
        if !receipt.action.without_opening() || view.is_selected(receipt.session.as_str()) {
            return;
        }
        let title = view
            .sessions
            .roster
            .iter()
            .find(|s| s.id == receipt.session)
            .map_or_else(|| "A session".into(), |s| self.session_title(s));
        let wanted = match receipt.action {
            Action::Stop => "stopped",
            _ => "continued",
        };
        self.ui_bus
            .say(format!("{title} was not {wanted}: {error}"));
    }

    pub(in crate::ui) fn open_from_menu(&mut self, id: &SessionId, cx: &mut Context<Self>) {
        if self.raise_chat_window(id.as_str(), cx) {
            return;
        }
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
