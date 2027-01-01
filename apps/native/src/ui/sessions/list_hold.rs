//! The list's order holds still under the pointer: a chat that starts a turn
//! would otherwise jump to the top and push another row under a click already
//! on its way. Only the order is held: marks, words and rows that come or go are
//! shown as they happen, and a row above that grows still pushes those below.
use super::*;
use std::collections::BTreeMap;
use wks_native::kernel::SessionId;
use wks_native::shell::navigation::{SessionSection, TriageLineage};

/// A pointer that lies still this long holds nothing any more (it may be up
/// to twice this), so one parked on the list does not leave it out of date.
const REST: std::time::Duration = std::time::Duration::from_secs(10);

/// The order of the open lineages when the pointer came over the list.
pub(in crate::ui) struct ListHold {
    /// Each member with its lineage's place: one that loses its root keeps it.
    order: BTreeMap<SessionId, usize>,
    /// The pointer moved since the rest clock last looked.
    moved: bool,
    _rest: gpui::Task<()>,
    _keys: gpui::Subscription,
}

impl ListHold {
    /// Put the open lineages back in the held order. One that was not there
    /// goes below them, where it moves no other row.
    pub(in crate::ui) fn keep(
        &self,
        sessions: &[Session],
        sections: &mut [(SessionSection, Vec<TriageLineage>)],
    ) {
        for (section, lineages) in sections {
            if *section == SessionSection::Open {
                lineages.sort_by_key(|lineage| {
                    let known = |row: &(usize, usize)| self.order.get(&sessions[row.0].id);
                    lineage
                        .rows
                        .iter()
                        .filter_map(known)
                        .min()
                        .copied()
                        .unwrap_or(usize::MAX)
                });
            }
        }
    }
}

impl Workspace {
    /// The pointer moved or scrolled over the list.
    fn hold_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(hold) = &mut self.triage.hold {
            hold.moved = true;
            return;
        }
        let order = self
            .all_sections()
            .into_iter()
            .filter(|(section, _)| *section == SessionSection::Open)
            .flat_map(|(_, lineages)| lineages)
            .enumerate()
            .flat_map(|(at, lineage)| lineage.rows.into_iter().map(move |row| (row.0, at)))
            .map(|(ix, at)| (self.view.sessions.roster[ix].id.clone(), at))
            .collect();
        let _rest = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(REST).await;
                let resting = this.update(cx, |this, cx| {
                    let hold = this.triage.hold.as_mut();
                    let resting = !hold.is_some_and(|hold| std::mem::take(&mut hold.moved));
                    if resting {
                        this.release_list(cx);
                    }
                    resting
                });
                if resting.unwrap_or(true) {
                    return;
                }
            }
        });
        // Somebody at the keyboard is not about to click: a parked pointer
        // holds nothing against them.
        let (own, this) = (window.window_handle(), cx.entity().downgrade());
        let _keys = cx.intercept_keystrokes(move |_, window, cx| {
            if window.window_handle() == own {
                let _ = this.update(cx, |this, cx| this.release_list(cx));
            }
        });
        self.triage.hold = Some(ListHold {
            order,
            moved: false,
            _rest,
            _keys,
        });
    }

    fn release_list(&mut self, cx: &mut Context<Self>) {
        if self.triage.hold.take().is_some() {
            cx.notify();
        }
    }

    /// Follows the pointer over the list this lies behind.
    pub(in crate::ui) fn list_pointer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity().downgrade();
        let left = entity.clone();
        canvas(
            |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
            move |_, hitbox, window, _| {
                let (moving, over) = (entity.clone(), hitbox.clone());
                window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, window, cx| {
                    if !phase.capture() {
                        return;
                    }
                    let _ = moving.update(cx, |this, cx| {
                        if over.is_hovered(window) {
                            this.hold_list(window, cx);
                        } else if event.pressed_button.is_none() {
                            this.release_list(cx);
                        }
                    });
                });
                // Straight out of the window: no move follows.
                window.on_mouse_event(move |_: &gpui::MouseExitEvent, phase, _, cx| {
                    if phase.capture() {
                        let _ = left.update(cx, |this, cx| this.release_list(cx));
                    }
                });
                window.on_mouse_event(move |_: &gpui::ScrollWheelEvent, phase, window, cx| {
                    if phase.capture() && hitbox.should_handle_scroll(window) {
                        let _ = entity.update(cx, |this, cx| this.hold_list(window, cx));
                    }
                });
            },
        )
        .absolute()
        .size_full()
    }
}
