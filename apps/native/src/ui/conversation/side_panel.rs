//! The one place for a panel beside the chats: an open file, a browser or
//! background tasks. It is the chat's that last opened something there, and
//! using another chat never moves it. Where it does not fit beside the
//! chats, the panel opens over the chat it belongs to.
//!
//! A panel is drawn in the window's own view, so one of a chat beside it
//! needs a view of its own there ([`SidePanel`]). Who has the place is
//! settled after every change of a chat and before anything is drawn.
use super::*;
use crate::ui::shell::portrait::Dock;
use gpui::{Bounds, EntityId, Pixels};

/// What is open in the place, for noticing that it changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    File,
    Tasks,
    Browser,
}

#[derive(Clone, Copy, PartialEq)]
struct Seen {
    chat: EntityId,
    kind: Kind,
    slot: Option<Bounds<Pixels>>,
    /// While its edge is dragged.
    share: Option<f32>,
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(in crate::ui) struct PanelPlace {
    /// The chat beside the window's own that has the place.
    side: Option<EntityId>,
    /// The window's own chat has it.
    home: bool,
    seen: Option<Seen>,
}

/// What a chat knows about the place.
#[derive(Default)]
pub(in crate::ui) struct PanelRoom {
    /// The room the window has there, for a chat beside its own.
    pub offered: Option<Dock>,
    /// Another chat keeps the place: unsaved edits.
    kept_out: bool,
    /// How often something was opened in this chat's panel.
    pub asked: u64,
    /// As many as [`Self::opened`] is for.
    counted: u64,
    /// When its panel was opened, in the window's count; 0 for none.
    opened: u64,
    /// The panel this one did not make way for: it is not asked again.
    kept_from: u64,
}

impl PanelRoom {
    pub(in crate::ui) fn may_dock(&self) -> bool {
        !self.kept_out
    }
}

/// The docked panel of a chat beside the window's own.
pub(in crate::ui) struct SidePanel {
    chat: gpui::WeakEntity<Workspace>,
    _watch: gpui::Subscription,
}

impl SidePanel {
    pub(in crate::ui) fn new(chat: &Entity<Workspace>, cx: &mut Context<Self>) -> Self {
        // A file and a page are views that redraw themselves.
        let watch = cx.observe(chat, |_, chat, cx| {
            if chat.read(cx).tasks_showing() {
                cx.notify();
            }
        });
        Self {
            chat: chat.downgrade(),
            _watch: watch,
        }
    }
}

impl Render for SidePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.chat
            .update(cx, |chat, cx| chat.render_docked(window, cx))
            .ok()
            .flatten()
            .unwrap_or_else(|| div().into_any_element())
    }
}

impl Workspace {
    fn panel_kind(&self) -> Option<Kind> {
        if !self.on_screen || self.resting {
            None
        } else if self.viewer_in_slot() {
            Some(Kind::File)
        } else if self.tasks_showing() {
            Some(Kind::Tasks)
        } else {
            self.browser_showing().then_some(Kind::Browser)
        }
    }

    /// The panel that is open, in its place beside the chats.
    pub(in crate::ui) fn render_docked(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        self.render_docked_viewer(window, cx)
            .or_else(|| self.render_docked_tasks(window, cx))
            .or_else(|| self.render_docked_browser(window, cx))
    }

    /// Close what this chat has open there. An editor asks about unsaved
    /// edits first, and stays when it does.
    fn give_up_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.viewer_in_slot() {
            self.close_file_viewer(window, cx);
        }
        if self.tasks.open {
            self.close_tasks(cx);
        }
        if self.browser.open {
            self.hide_browser(window, cx);
        }
        !self.viewer_in_slot()
    }

    /// Something is open in this chat, on the screen or not.
    fn has_panel(&self) -> bool {
        self.viewer_in_slot() || self.tasks.open || self.browser.open
    }

    /// Note when the panel of `chat` (this one for `None`) was opened.
    fn count_panel(&mut self, chat: Option<&Entity<Workspace>>, cx: &mut Context<Self>) {
        let ws = chat.map_or(&*self, |chat| chat.read(cx));
        let (has, room) = (ws.has_panel(), &ws.panel);
        let news = room.opened == 0 || room.asked != room.counted;
        if (has && !news) || (!has && room.opened == 0) {
            return;
        }
        let mut now = 0;
        if has {
            self.split.panels += 1;
            now = self.split.panels;
        }
        let count = |room: &mut PanelRoom| {
            room.opened = now;
            room.counted = room.asked;

            room.kept_from = 0;
            room.kept_out = false;
        };
        match chat {
            Some(chat) => chat.update(cx, |chat, _| count(&mut chat.panel)),
            None => count(&mut self.panel),
        }
    }

    /// One chat has the place: the one that opened something last.
    pub(in crate::ui) fn settle_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.split_showing() {
            if self.open_split().is_none() {
                self.split.panel = PanelPlace::default();
                self.panel = PanelRoom::default();
            }
            return;
        }
        let me = cx.entity_id();
        let mut chats = vec![None];
        chats.extend(self.chats_on_screen().into_iter().map(Some));
        // Of several not counted yet, the one in use is the last.
        let in_use = self.chat_in_use().cloned();
        chats.sort_by_key(|chat| *chat == in_use);
        for chat in &chats {
            self.count_panel(chat.as_ref(), cx);
        }
        // The last one opened first.
        let mut open: Vec<_> = chats
            .into_iter()
            .filter_map(|chat| {
                let ws = chat.as_ref().map_or(&*self, |chat| chat.read(cx));
                ws.panel_kind()?;
                let (opened, kept_from) = (ws.panel.opened, ws.panel.kept_from);
                let id = chat.as_ref().map_or(me, |chat| chat.entity_id());
                Some((opened, kept_from, id, chat))
            })
            .collect();
        // Then the one that has the place: only its edits can keep it there.
        let place = self.split.panel;
        let had = |id: EntityId| place.side == Some(id) || (place.home && id == me);
        open.sort_by_key(|(opened, ..)| std::cmp::Reverse(*opened));
        let newest = open.first().map_or(0, |(opened, ..)| *opened);
        if let Some((_, others)) = open.split_first_mut() {
            others.sort_by_key(|(_, _, id, _)| !had(*id));
        }
        let keeps = open.iter().find(|(_, kept_from, ..)| *kept_from >= newest);
        let mut has = keeps.or(open.first()).map(|(_, _, id, _)| *id);
        if keeps.is_none() {
            for (_, _, id, chat) in open.iter().skip(1) {
                let gone = |ws: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                    let gone = ws.give_up_panel(window, cx);
                    if !gone {
                        // It asks; the other opens over its own chat meanwhile.
                        ws.panel.kept_from = newest;
                    }
                    gone
                };
                let gone = match chat {
                    Some(chat) => chat.update(cx, |chat, cx| gone(chat, window, cx)),
                    None => gone(self, window, cx),
                };
                if !gone {
                    has = Some(*id);
                    break;
                }
            }
        }
        for (.., id, chat) in &open {
            let kept_out = Some(*id) != has;
            match chat {
                Some(chat) if chat.read(cx).panel.kept_out != kept_out => {
                    chat.update(cx, |chat, cx| {
                        chat.panel.kept_out = kept_out;
                        cx.notify();
                    });
                }
                Some(_) => {}
                None => self.panel.kept_out = kept_out,
            }
        }
        let side = open.iter().find(|(.., id, _)| Some(*id) == has);
        let side = side.and_then(|(.., chat)| chat.clone());
        let seen = side.as_ref().and_then(|chat| {
            let id = chat.entity_id();
            let chat = chat.read(cx);
            let share = chat.settings.portrait_dock_share;
            let dragged = chat.dragging_dock().then_some(share);
            Some(Seen {
                chat: id,
                kind: chat.panel_kind()?,
                slot: chat.browser_slot(),
                share: dragged,
            })
        });
        let place = PanelPlace {
            side: side.map(|chat| chat.entity_id()),
            home: has == Some(me),
            seen,
        };
        if let Some(share) = seen.and_then(|seen| seen.share) {
            self.settings.portrait_dock_share = share;
        }
        if std::mem::replace(&mut self.split.panel, place) != place {
            cx.notify();
        }
    }

    /// The chat beside the window's own whose panel is docked.
    pub(in crate::ui) fn side_with_panel(&self) -> Option<Entity<Workspace>> {
        let side = self.split.panel.side.filter(|_| self.split_showing())?;
        let mut chats = self.chats_on_screen().into_iter();
        chats.find(|chat| chat.entity_id() == side)
    }

    /// The keyboard is in the docked panel of a chat beside the window's own.
    pub(in crate::ui) fn side_panel_focused(
        &self,
        window: &Window,
        cx: &App,
    ) -> Option<Entity<Workspace>> {
        self.side_with_panel().filter(|chat| {
            let chat = chat.read(cx);
            !chat.focus.contains_focused(window, cx) && chat.keyboard_inside(window, cx)
        })
    }

    /// The keyboard is in this chat, or in its panel wherever that is drawn.
    pub(in crate::ui) fn keyboard_inside(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
            || self.viewer_has_focus(window, cx)
            || self.browser_has_focus(window, cx)
    }

    /// Where a sheet over this chat goes: over it alone, when it shares the
    /// window. Below the window buttons, which stay usable.
    pub(in crate::ui) fn over_chat<D: Styled>(&self, sheet: D) -> D {
        let sheet = sheet.absolute();
        let caption = match chrome::custom_caption() && self.chat_at_top() {
            true => px(chrome::CAPTION_HEIGHT),
            false => px(0.),
        };
        let shares = self.owns_window() && self.split_showing();
        match self.chat_room.filter(|_| shares) {
            Some(room) => sheet
                .left(room.left() - self.terminal.origin.x)
                .top(room.top() - self.terminal.origin.y + caption)
                .w(room.size.width)
                .h(room.size.height - caption),
            None => sheet.inset_0().top(caption),
        }
    }
}
