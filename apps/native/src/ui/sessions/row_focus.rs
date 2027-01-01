//! Tab through the sidebar's list. Only the rows in view are drawn, and Tab
//! knows no others, so the list scrolls to keep the next one drawn.
use super::*;

/// Which row of the list has the keyboard.
#[derive(Default)]
pub(in crate::ui) struct RowFocus {
    /// A place for the focus inside each row, by the row's position.
    docked: Places,
    /// The rail's own: a peek draws both.
    rail: Places,
    /// What had the keyboard when it was last looked at, and in which row.
    last: Option<(FocusHandle, usize)>,
}

#[cfg(test)]
impl RowFocus {
    pub(in crate::ui) fn row(&self) -> Option<usize> {
        self.last.as_ref().map(|(_, at)| *at)
    }
}

type Places = std::cell::RefCell<Vec<FocusHandle>>;

impl Workspace {
    /// Row `at` of the docked list, or of the `rail`.
    pub(in crate::ui) fn focusable_row(&self, at: usize, rail: bool, row: Div, cx: &App) -> Div {
        let places = &self.row_focus;
        let mut rows = if rail { &places.rail } else { &places.docked }.borrow_mut();
        while rows.len() <= at {
            rows.push(cx.focus_handle());
        }
        row.track_focus(&rows[at])
    }

    /// The keyboard moved to a row: bring it and the one after it, the way
    /// it is going, into view.
    pub(in crate::ui) fn follow_row_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = window.focused(cx);
        let last = self.row_focus.last.take();
        let Some(focused) = focused else {
            return;
        };
        // A press beside what a row offers is a press on the window.
        let place = |rows: &Places| rows.borrow().contains(&focused);
        if place(&self.row_focus.docked) || place(&self.row_focus.rail) {
            window.focus(&self.focus);
            return;
        }
        let holds = |rows: &Places| {
            let rows = rows.borrow();
            rows.iter().position(|row| row.contains(&focused, window))
        };
        let docked = holds(&self.row_focus.docked);
        let Some(at) = docked.or_else(|| holds(&self.row_focus.rail)) else {
            return;
        };
        let moved = last.as_ref().is_none_or(|(was, _)| *was != focused);
        let back = last.is_some_and(|(_, was)| was > at);
        self.row_focus.last = Some((focused, at));
        if !moved || !window.last_input_was_keyboard() {
            return;
        }
        let next = match back {
            true => at.saturating_sub(1),
            false => at + 1,
        };
        if docked.is_none() {
            let rows = self.sidebar_rows(cx);
            let count = { rows.iter() }.filter(|row| !row.heading()).count();
            self.sidebar_scroll.scroll_to_item(
                next.min(count.saturating_sub(1)),
                gpui::ScrollStrategy::Center,
            );
        } else {
            let list = &self.sidebar_list;
            let view = list.viewport_bounds();
            for row in [at, next.min(list.item_count().saturating_sub(1))] {
                // Asked to reveal a row in view, the list may still move.
                let seen = list
                    .bounds_for_item(row)
                    .is_some_and(|row| row.top() >= view.top() && row.bottom() <= view.bottom());
                if !seen {
                    list.scroll_to_reveal_item(row);
                }
            }
        }
    }
}
