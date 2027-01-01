//! The keyboard in the sidebar's right-click menus. An open one holds it: the
//! arrows and Tab go round its rows, Enter runs one and Escape closes it, and
//! no key reaches what is behind. Then whoever had it has it again.
use super::*;

/// More rows than a menu offers, its title and dividers counted.
const MOST_ROWS: usize = 40;

/// The keyboard's place in the open menu, and where it was before.
#[derive(Default)]
pub(in crate::ui) struct MenuKeys {
    focus: Option<FocusHandle>,
    before: Option<FocusHandle>,
    /// One for each of the menu's children; only its rows take theirs.
    rows: Vec<FocusHandle>,
    scroll: gpui::ScrollHandle,
}

impl Workspace {
    /// A right-click menu of the sidebar is on screen.
    fn menu_shown(&self, cx: &App) -> bool {
        let roster = &self.view.sessions.roster;
        let session = self.session_menu.as_ref();
        session.is_some_and(|menu| roster.iter().any(|s| s.id == menu.session))
            || self.split_menu_shown()
            || self.lookout.menu.is_some() && self.lookout_shown(cx)
    }

    /// Hold the keyboard in the open menu, and give it back after.
    pub(in crate::ui) fn hold_menu_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.menu_shown(cx) {
            let MenuKeys { focus, before, .. } = std::mem::take(&mut self.menu_keys);
            // What was chosen may have moved it on already.
            if focus.is_some_and(|focus| focus.contains_focused(window, cx)) {
                // What had it may be gone by now, and would hear no key.
                let before = before.filter(|before| self.focus.contains(before, window));
                window.focus(before.as_ref().unwrap_or(&self.focus));
            }
            return;
        }
        if self.menu_keys.focus.is_some() {
            return;
        }
        let focus = cx.focus_handle();
        self.menu_keys = MenuKeys {
            before: window.focused(cx),
            rows: (0..MOST_ROWS)
                .map(|_| cx.focus_handle().tab_stop(true))
                .collect(),
            focus: Some(focus.clone()),
            scroll: gpui::ScrollHandle::new(),
        };
        window.focus(&focus);
    }

    /// `list` as the menu that holds the keyboard.
    pub(in crate::ui) fn with_menu_keys(
        &self,
        list: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        list.key_context("SidebarMenu")
            .when_some(self.menu_keys.focus.as_ref(), |list, focus| {
                list.track_focus(focus)
            })
            .track_scroll(&self.menu_keys.scroll)
            .on_action(
                cx.listener(|this, _: &DialogTab, window, cx| this.step_menu(true, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &DialogTabBack, window, cx| {
                    this.step_menu(false, window, cx)
                }),
            )
    }

    /// The menu's child number `at` as a row the arrows reach.
    pub(in crate::ui) fn menu_stop(&self, at: usize, row: Stateful<Div>) -> Stateful<Div> {
        row.when_some(self.menu_keys.rows.get(at), |row, focus| {
            row.track_focus(focus)
        })
    }

    /// To the next row, and round.
    fn step_menu(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let keys = &self.menu_keys;
        let Some(focus) = &keys.focus else {
            return;
        };
        let drawn: Vec<usize> = (0..keys.rows.len())
            .filter(|at| focus.contains(&keys.rows[*at], window))
            .collect();
        if drawn.is_empty() {
            return;
        }
        let now = drawn
            .iter()
            .position(|at| keys.rows[*at].is_focused(window));
        let last = drawn.len() - 1;
        let to = drawn[match (now, forward) {
            (None, true) => 0,
            (None, false) => last,
            (Some(now), true) => (now + 1) % drawn.len(),
            (Some(now), false) => now.checked_sub(1).unwrap_or(last),
        }];
        window.focus(&keys.rows[to]);
        keys.scroll.scroll_to_item(to);
        cx.notify();
    }
}
