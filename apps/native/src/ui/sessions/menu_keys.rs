//! The keyboard in the sidebar's right-click menus. An open one holds it: the
//! arrows and Tab go round its rows, Enter runs one and Escape closes it, and
//! no key reaches what is behind. Then whoever had it has it again.
use super::*;

/// More rows than a menu offers.
const MOST_ROWS: usize = 40;

/// The keyboard's place in the open menu, and where it was before.
#[derive(Default)]
pub(in crate::ui) struct MenuKeys {
    focus: Option<FocusHandle>,
    before: Option<FocusHandle>,
    /// Handles for the rows, given out by name: one that comes or goes while
    /// the menu is open leaves the others theirs.
    rows: Vec<FocusHandle>,
    names: std::cell::RefCell<Vec<&'static str>>,
    /// The rows as last drawn: which child of the menu, and whose handle.
    drawn: std::cell::RefCell<Vec<(usize, usize)>>,
    scroll: gpui::ScrollHandle,
}

impl Workspace {
    /// A right-click menu of the sidebar is on screen.
    pub(in crate::ui) fn menu_shown(&self, cx: &App) -> bool {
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
        // After this is drawn: the row that had it may be gone.
        cx.defer_in(window, |this, window, _| this.keep_menu_focus(window));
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
            ..Default::default()
        };
        window.focus(&focus);
    }

    /// From a row no longer offered back to the menu itself, so that Enter
    /// runs no other in its place.
    fn keep_menu_focus(&self, window: &mut Window) {
        let keys = &self.menu_keys;
        let held = keys.rows.iter().position(|row| row.is_focused(window));
        let gone =
            held.is_some_and(|held| !keys.drawn.borrow().iter().any(|(_, row)| *row == held));
        if let Some(focus) = keys.focus.as_ref().filter(|_| gone) {
            window.focus(focus);
        }
    }

    /// `list` as the menu that holds the keyboard.
    pub(in crate::ui) fn with_menu_keys(
        &self,
        list: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.menu_keys.drawn.borrow_mut().clear();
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

    /// The menu's child number `at`, called `name`, as a row the arrows reach.
    pub(in crate::ui) fn menu_stop(
        &self,
        at: usize,
        name: &'static str,
        row: Stateful<Div>,
    ) -> Stateful<Div> {
        let keys = &self.menu_keys;
        let mut names = keys.names.borrow_mut();
        let slot = names.iter().position(|known| *known == name);
        let slot = slot.unwrap_or_else(|| {
            names.push(name);
            names.len() - 1
        });
        row.when_some(keys.rows.get(slot), |row, focus| {
            keys.drawn.borrow_mut().push((at, slot));
            row.track_focus(focus)
        })
    }

    /// To the next row, and round.
    fn step_menu(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let keys = &self.menu_keys;
        let drawn = keys.drawn.borrow();
        if drawn.is_empty() {
            return;
        }
        let now = drawn
            .iter()
            .position(|(_, slot)| keys.rows[*slot].is_focused(window));
        let last = drawn.len() - 1;
        let (at, slot) = drawn[match (now, forward) {
            (None, true) => 0,
            (None, false) => last,
            (Some(now), true) => (now + 1) % drawn.len(),
            (Some(now), false) => now.checked_sub(1).unwrap_or(last),
        }];
        window.focus(&keys.rows[slot]);
        keys.scroll.scroll_to_item(at);
        cx.notify();
    }
}
