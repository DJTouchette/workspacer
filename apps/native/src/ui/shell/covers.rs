//! What lies over the chat has the keyboard: Usage, Diagnosis and a narrow
//! window's background tasks. No key of theirs answers, types or sends in the
//! chat they hide.
use super::*;

/// The keyboard's place in what is over the chat, and where it was before.
#[derive(Default)]
pub(in crate::ui) struct Cover {
    focus: Option<FocusHandle>,
    before: Option<FocusHandle>,
}

impl Cover {
    /// The keyboard is in it.
    pub(in crate::ui) fn holds(&self, window: &Window, cx: &App) -> bool {
        let focus = self.focus.as_ref();
        focus.is_some_and(|focus| focus.contains_focused(window, cx))
    }
}

impl Workspace {
    /// Something lies over this chat, and nothing with keys of its own over
    /// that.
    pub(in crate::ui) fn covered(&self, window: &Window) -> bool {
        self.cover_open(window)
            && !self.omni.open
            && self.extras.closing.asking.is_none()
            && !self.moving_open()
            && !self.viewer_modal(window)
    }

    /// Nothing of this chat is seen: something lies over it, or a browser
    /// stands in its place.
    pub(in crate::ui) fn chat_hidden(&self, window: &Window) -> bool {
        self.covered(window) || self.browser_in_place(window)
    }

    /// Over the whole window. Its own workspace draws them.
    fn dialog_open(&self) -> bool {
        self.owns_window() && (self.usage_open || self.extras.diagnosis.is_some())
    }

    fn cover_open(&self, window: &Window) -> bool {
        self.dialog_open() || self.tasks_over_chat(window)
    }

    /// Hold the keyboard in what is over the chat, and give it back after.
    pub(in crate::ui) fn hold_cover_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.cover_open(window) {
            let Cover { focus, before } = std::mem::take(&mut self.extras.cover);
            if focus.is_some_and(|focus| focus.contains_focused(window, cx)) {
                // What had it may be gone by now, and would hear no key.
                let before = before.filter(|before| self.focus.contains(before, window));
                window.focus(before.as_ref().unwrap_or(&self.focus));
            }
            return;
        }
        let cover = &mut self.extras.cover;
        let focus = cover.focus.get_or_insert_with(|| cx.focus_handle()).clone();
        if focus.contains_focused(window, cx) || !self.covered(window) {
            return;
        }
        // A menu opened beside the sheet holds it until it closes.
        let sheet = !self.menu_shown(cx) && self.sheet_has_keyboard(window, cx);
        if self.dialog_open() || sheet {
            self.extras.cover.before = window.focused(cx);
            window.focus(&focus);
        }
    }

    /// `card` as what is over the chat: Tab goes round its own controls.
    pub(in crate::ui) fn cover(
        &self,
        card: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        card.when_some(self.extras.cover.focus.as_ref(), |card, focus| {
            card.track_focus(focus)
        })
        .key_context("Cover")
        .on_action(cx.listener(|this, _: &DialogTab, window, cx| this.dialog_tab(true, window, cx)))
        .on_action(
            cx.listener(|this, _: &DialogTabBack, window, cx| this.dialog_tab(false, window, cx)),
        )
    }

    /// To the next control of the dialog on top, and round.
    pub(in crate::ui) fn dialog_tab(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let closing = &self.extras.closing;
        let focus = if closing.asking.is_some() {
            &closing.focus
        } else if self.moving_open() {
            &self.linked.moving.focus
        } else {
            &self.extras.cover.focus
        };
        let Some(focus) = focus.clone() else {
            return;
        };
        let mut first = None;
        loop {
            match forward {
                true => window.focus_next(),
                false => window.focus_prev(),
            }
            let now = window.focused(cx);
            if now.is_none() || now == first {
                window.focus(&focus);
                return;
            }
            if !focus.is_focused(window) && focus.contains_focused(window, cx) {
                return;
            }
            first = first.or(now);
        }
    }
}
