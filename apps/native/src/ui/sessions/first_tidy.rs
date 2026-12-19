//! The Triage view's first tidy: a one-time card at the top of the list
//! (below the Lookout row) offering to move lineages that have sat in Idle
//! for more than a week to Done, in one hub change
//! (`sessionTriage.doneMany`), with a short Undo
//! (`sessionTriage.restoreMany`) of exactly the roots the hub moved.
//!
//! Offered once per device: moving, or "Not now", is remembered in this
//! device's settings and the card never returns. It is not offered in the
//! Status view, while disconnected, or by a hub without the bulk methods.
use super::*;
use wks_native::kernel::methods::SESSION_TRIAGE_DONE_MANY;
use wks_native::requests::SessionsRequest;
use wks_native::shell::navigation::{FIRST_TIDY_MIN, SidebarView};

/// How long the Undo after a tidy stays up.
pub(in crate::ui) const UNDO_MS: i64 = 10_000;

/// The first tidy's window-local state.
#[derive(Default)]
pub(in crate::ui) struct FirstTidyUi {
    /// The newest `session-tidy` / `session-tidy-undo` replies handled;
    /// `None` until the first view, which skips what settled before this
    /// window existed.
    seen_tidy: Option<u64>,
    seen_undo: Option<u64>,
    /// This connection's hub answered that it has no bulk move: not offered
    /// again until it reconnects (an updated hub may have it).
    pub(in crate::ui) unsupported: bool,
    /// The roots the last tidy moved, offered back until `until` (ms).
    pub(in crate::ui) undo: Option<TidyUndo>,
    expiry: Option<gpui::Task<()>>,
}

pub(in crate::ui) struct TidyUndo {
    pub(in crate::ui) ids: Vec<String>,
    pub(in crate::ui) skipped: usize,
    pub(in crate::ui) until: i64,
}

/// The Undo card's words: "Moved 6 to Done", or "Moved 6 (2 skipped)".
pub(in crate::ui) fn moved_text(moved: usize, skipped: usize) -> String {
    if skipped == 0 {
        format!("Moved {moved} to Done")
    } else {
        format!("Moved {moved} ({skipped} skipped)")
    }
}

impl Workspace {
    /// The roots the first tidy would move: lineages listed under Idle in
    /// the Triage view (whatever the search or filters) whose newest
    /// activity is more than a week old. This hub's own sessions only, not
    /// the Lookout's.
    pub(in crate::ui) fn first_tidy_roots(&self) -> Vec<String> {
        let Some(triage) = self.view.sessions.triage_set() else {
            return Vec::new();
        };
        let sessions = &self.view.sessions.roster;
        let continued = wks_native::shell::navigation::continued(sessions);
        let visible: Vec<usize> = (0..sessions.len())
            .filter(|&ix| {
                let s = &sessions[ix];
                !self.archived(s.id.as_str())
                    && !continued.contains(&s.id)
                    && !self.view.sessions.hidden_by_lookout(s)
            })
            .collect();
        let now = timing::now_ms();
        let sections = wks_native::shell::navigation::triage_sections(
            sessions,
            &visible,
            |ix| self.sidebar_unseen(ix),
            |ix| self.needs_you_since(ix),
            triage,
            now,
        );
        wks_native::shell::navigation::stale_idle_roots(&sections, now)
            .into_iter()
            .map(|ix| sessions[ix].id.to_string())
            .filter(|id| wks_native::topology::federation::host_of(id).is_none())
            .collect()
    }

    /// The roots the card offers to move, while it is offered: the Triage
    /// view, connected to a hub with the bulk move, every shared set this
    /// count depends on read, not answered on this device, nothing on its
    /// way, and at least [`FIRST_TIDY_MIN`] lineages to move.
    pub(in crate::ui) fn first_tidy_offer(&self) -> Option<Vec<String>> {
        let sessions = &self.view.sessions;
        if self.demo
            || !self.view.shell.connected
            || self.settings.sidebar_view != SidebarView::Triage
            || self.settings.first_tidy_decided
            || self.first_tidy.unsupported
            || !self.view.may_call(SESSION_TRIAGE_DONE_MANY)
            || sessions.tidy.is_loading()
            || sessions.archive().is_none()
            || sessions.unseen_set().is_none()
            || self.archive_loading()
        {
            return None;
        }
        let roots = self.first_tidy_roots();
        (roots.len() >= FIRST_TIDY_MIN).then_some(roots)
    }

    /// The Undo for the last tidy, while it is still offered.
    pub(in crate::ui) fn first_tidy_undo(&self) -> Option<&TidyUndo> {
        self.first_tidy
            .undo
            .as_ref()
            .filter(|undo| timing::now_ms() < undo.until)
    }

    /// After each view: settle the tidy and its undo. A tidy that moved
    /// something offers its Undo and is remembered; a hub without the bulk
    /// move stops the offer; other failures say why.
    pub(in crate::ui) fn sync_first_tidy(&mut self, cx: &mut Context<Self>) {
        if !self.view.shell.connected {
            self.first_tidy.unsupported = false;
        }
        let tidy = &self.view.sessions.tidy;
        let undo = &self.view.sessions.tidy_undo;
        let (Some(seen_tidy), Some(seen_undo)) =
            (self.first_tidy.seen_tidy, self.first_tidy.seen_undo)
        else {
            self.first_tidy.seen_tidy = Some(tidy.number);
            self.first_tidy.seen_undo = Some(undo.number);
            return;
        };
        if tidy.request.is_some() && !tidy.loading && tidy.number > seen_tidy {
            self.first_tidy.seen_tidy = Some(tidy.number);
            match (tidy.error.clone(), tidy.value.clone()) {
                (Some(error), _) if wks_native::topology::hosts::unsupported(&error) => {
                    self.first_tidy.unsupported = true;
                    self.extras.notice = "This hub cannot move sessions to Done in bulk; \
                         update it to tidy from here."
                        .into();
                }
                (Some(error), _) => {
                    self.extras.notice = format!("Could not move the sessions to Done: {error}");
                }
                (None, tidied) => {
                    let tidied = tidied.map(|t| (*t).clone()).unwrap_or_default();
                    self.settings.first_tidy_decided = true;
                    self.save_settings(cx);
                    if tidied.applied.is_empty() {
                        self.extras.notice = moved_text(0, tidied.skipped);
                    } else {
                        self.offer_tidy_undo(tidied.applied, tidied.skipped, cx);
                    }
                }
            }
        }
        let undo = &self.view.sessions.tidy_undo;
        if undo.request.is_some() && !undo.loading && undo.number > seen_undo {
            self.first_tidy.seen_undo = Some(undo.number);
            if let Some(error) = undo.failure() {
                self.extras.notice = format!("Could not bring the sessions back: {error}");
            }
        }
    }

    fn offer_tidy_undo(&mut self, ids: Vec<String>, skipped: usize, cx: &mut Context<Self>) {
        self.first_tidy.undo = Some(TidyUndo {
            ids,
            skipped,
            until: timing::now_ms() + UNDO_MS,
        });
        // Redraw when the offer lapses, so the Undo leaves on its own.
        self.first_tidy.expiry = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(UNDO_MS as u64))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this
                    .first_tidy
                    .undo
                    .as_ref()
                    .is_some_and(|undo| timing::now_ms() >= undo.until)
                {
                    this.first_tidy.undo = None;
                }
                cx.notify();
            });
        }));
    }

    /// Move to Done: every root the card offers, in one change.
    pub(in crate::ui) fn run_first_tidy(&mut self, cx: &mut Context<Self>) {
        let Some(sessions) = self.first_tidy_offer() else {
            return;
        };
        self.first_tidy.undo = None;
        self.request(SessionsRequest::DoneMany { sessions }, cx);
    }

    /// Not now: never offered again on this device.
    pub(in crate::ui) fn dismiss_first_tidy(&mut self, cx: &mut Context<Self>) {
        self.settings.first_tidy_decided = true;
        self.save_settings(cx);
    }

    /// Bring back exactly the roots the last tidy moved.
    pub(in crate::ui) fn undo_first_tidy(&mut self, cx: &mut Context<Self>) {
        let Some(undo) = self.first_tidy.undo.take() else {
            return;
        };
        self.first_tidy.expiry = None;
        if self.demo || !self.view.shell.connected {
            cx.notify();
            return;
        }
        self.request(SessionsRequest::RestoreMany { sessions: undo.ids }, cx);
    }

    /// The offer, or the Undo after a tidy, at the top of the session list.
    pub(in crate::ui) fn render_first_tidy(&self, cx: &mut Context<Self>) -> Option<Div> {
        let p = self.palette();
        let card = || {
            chrome::card(p)
                .mx_3()
                .mb_2()
                .px_3()
                .py_2()
                .flex()
                .flex_col()
                .gap_1()
        };
        if let Some(undo) = self.first_tidy_undo() {
            return Some(
                card()
                    .debug_selector(|| "first-tidy-undo".into())
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(chrome::notice_line(
                        moved_text(undo.ids.len(), undo.skipped),
                        chrome::Tone::Success,
                        p,
                    )))
                    .child(
                        self.quiet_button("first-tidy-undo-button", "Undo", IconName::Undo, true)
                            .debug_selector(|| "first-tidy-undo-button".into())
                            .on_click(cx.listener(|this, _, _, cx| this.undo_first_tidy(cx))),
                    ),
            );
        }
        let roots = self.first_tidy_offer()?;
        let text = format!(
            "{} sessions have been idle for more than a week. Move them to Done?",
            roots.len()
        );
        Some(
            card()
                .debug_selector(|| "first-tidy".into())
                .child(chrome::notice_line(text, chrome::Tone::Info, p))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .child(
                            self.quiet_button(
                                "first-tidy-move",
                                "Move to Done",
                                IconName::Check,
                                true,
                            )
                            .debug_selector(|| "first-tidy-move".into())
                            .on_click(cx.listener(|this, _, _, cx| this.run_first_tidy(cx))),
                        )
                        .child(
                            self.quiet_button(
                                "first-tidy-dismiss",
                                "Not now",
                                IconName::Close,
                                true,
                            )
                            .debug_selector(|| "first-tidy-dismiss".into())
                            .on_click(cx.listener(|this, _, _, cx| this.dismiss_first_tidy(cx))),
                        ),
                ),
        )
    }
}
