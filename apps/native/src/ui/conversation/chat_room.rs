//! The room a chat has to lay itself out in: the window, unless it shares the
//! window with other chats.
use super::*;

impl Workspace {
    /// The size the chat fits its parts to (physical pixels, like the
    /// window's own size).
    pub(in crate::ui) fn chat_size(&self, window: &Window) -> gpui::Size<gpui::Pixels> {
        match self.chat_room {
            Some(room) => room.size,
            None => window.viewport_size(),
        }
    }

    /// Whether the window is narrow and whether it is short.
    pub(in crate::ui) fn window_fit(&self, window: &Window) -> (bool, bool) {
        let size = window.viewport_size();
        // A tall window's conversation is about as wide as the window (the
        // sidebar is a rail), so it is narrow by the room the conversation
        // gets, matching a wide window's 900px less its default sidebar.
        let narrow = if self.portrait(window) {
            let width = unzoom(size.width);
            width - self.sidebar_footprint(width) < NARROW_CHAT
        } else {
            size.width < px(900.)
        };
        (narrow, size.height < px(620.))
    }

    /// [`Self::window_fit`] for the chat: by its own room when it shares the
    /// window.
    pub(in crate::ui) fn chat_fit(&self, window: &Window) -> (bool, bool) {
        // The title gives way to its close button, on either side of it.
        let close = match self.in_split() {
            true => px(split::CLOSE_ROOM * 2.),
            false => px(0.),
        };
        match self.chat_room {
            Some(room) => (
                room.size.width - close < px(NARROW_CHAT),
                room.size.height < px(620.),
            ),
            None => self.window_fit(window),
        }
    }

    /// The chat reaches the window's top edge, where a window drawn without
    /// a system title bar is dragged.
    pub(in crate::ui) fn chat_at_top(&self) -> bool {
        // A chat's own window has the system's title bar.
        !self.in_own_window() && self.chat_room.is_none_or(|room| room.top() < gpui::px(1.))
    }

    /// The window's caption buttons sit over this chat's title row, which
    /// makes way for them.
    pub(in crate::ui) fn chat_under_caption(&self, window: &Window) -> bool {
        chrome::custom_caption()
            && self.chat_at_top()
            && self
                .chat_room
                .is_none_or(|room| room.right() > window.viewport_size().width - gpui::px(1.))
    }
}
