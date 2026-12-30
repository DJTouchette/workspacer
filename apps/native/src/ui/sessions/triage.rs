//! The Triage view's actions and row words: pins, Do later, Mark done and
//! Bring back, all sent to the hub's shared triage document
//! (`sessionTriage.*`) and keyed by lineage root.
use super::sidebar::RowTime;
use super::*;
use wks_native::sessions::requests::TriageChange;
use wks_native::sessions::sets::{MERGED_NOTE, MERGED_TAG, Triage};
use wks_native::shell::navigation::{SessionSection, SidebarView};

/// How often an open Triage view redraws for its rows' ages.
const AGE_TICK_MS: i64 = 60_000;
/// The longest single wait of the redraw clock.
const MAX_CLOCK_WAIT_MS: i64 = 24 * 60 * 60 * 1000;

/// Line 2's tag on a root the Lookout pinned, set aside or marked done:
/// "by Juno", with the assistant's display name.
pub(in crate::ui) fn lookout_tag(name: &str) -> String {
    format!("by {name}")
}

/// The Triage view's window-local state.
pub(in crate::ui) struct TriageUi {
    /// Later/Done sections opened here (both start collapsed).
    pub open: std::collections::BTreeSet<SessionSection>,
    /// How many Done lineages are listed.
    pub done_shown: usize,
    /// Only the rows with this mark are listed (a count above the list was
    /// clicked).
    pub mark: Option<wks_native::kernel::sidebar::mark::Mark>,
    /// Pin moves asked for while one was on its way: each is computed from
    /// the document the one before it leaves, so none is lost to its own
    /// compare-and-swap.
    moves: std::collections::VecDeque<(String, i32)>,
    move_sent: bool,
    /// The newest settled change already handled; `None` until the first
    /// view, which skips what settled before this window existed.
    receipt_seen: Option<u64>,
    /// The next redraw: the soonest Later wake, or the age tick.
    pub(in crate::ui) clock: Option<(i64, gpui::Task<()>)>,
}

impl Default for TriageUi {
    fn default() -> Self {
        Self {
            open: Default::default(),
            done_shown: super::sidebar::DONE_PAGE,
            mark: None,
            moves: Default::default(),
            move_sent: false,
            receipt_seen: None,
            clock: None,
        }
    }
}

impl TriageUi {
    /// Back to the first page and closed sections (a new view or hub).
    pub(in crate::ui) fn reset_listing(&mut self) {
        self.open.clear();
        self.done_shown = super::sidebar::DONE_PAGE;
        self.mark = None;
    }
}

/// "Could not … : why", for a failed change.
fn failure(change: &TriageChange, error: &str) -> String {
    let what = match change {
        TriageChange::Pin { .. } => "pin the session",
        TriageChange::Unpin { .. } => "unpin the session",
        TriageChange::Reorder { .. } => "move the pin",
        TriageChange::Later { .. } => "set the session aside",
        TriageChange::Done { .. } => "mark the session done",
        TriageChange::Restore { .. } => "bring the session back",
    };
    format!("Could not {what}: {error}")
}

impl Workspace {
    /// After each view: say why a change failed (a lost compare-and-swap
    /// only re-reads the document), send the next queued pin move, and arm
    /// the redraw clock.
    pub(in crate::ui) fn sync_triage(&mut self, cx: &mut Context<Self>) {
        if !self.view.shell.connected {
            self.triage.moves.clear();
            self.triage.move_sent = false;
        }
        let receipts = &self.view.sessions.triage_receipts;
        let Some(seen) = self.triage.receipt_seen else {
            // A new window: earlier failures belong to the windows that
            // made them.
            self.triage.receipt_seen = Some(receipts.iter().map(|r| r.number).max().unwrap_or(0));
            self.arm_triage_clock(cx);
            return;
        };
        let settled: Vec<_> = receipts
            .iter()
            .filter(|r| r.number > seen)
            .cloned()
            .collect();
        for receipt in settled {
            self.triage.receipt_seen = Some(receipt.number);
            if let Some(error) = &receipt.error
                && !wks_native::sessions::requests::triage_conflict(error)
            {
                self.extras.notice = failure(&receipt.change, error);
            }
            if matches!(receipt.change, TriageChange::Reorder { .. }) {
                self.triage.move_sent = false;
                // Another client moved pins first: what it did stands.
                if receipt.error.is_some() {
                    self.triage.moves.clear();
                }
            }
        }
        if !self.triage.move_sent
            && let Some((root, step)) = self.triage.moves.pop_front()
        {
            self.move_pin(&root, step, cx);
        }
        self.arm_triage_clock(cx);
    }

    /// Redraw when the soonest Later comes back, and (in the Triage view)
    /// each minute for the rows' ages.
    fn arm_triage_clock(&mut self, cx: &mut Context<Self>) {
        let now = wks_native::conversation::timing::now_ms();
        let triage_view = self.settings.sidebar_view == SidebarView::Triage;
        let wake = self.view.sessions.triage_set().and_then(|set| {
            set.later
                .values()
                .filter_map(|later| later.until)
                .filter(|until| *until > now)
                .min()
        });
        let tick = triage_view.then_some(now + AGE_TICK_MS);
        let Some(next) = wake.into_iter().chain(tick).min() else {
            self.triage.clock = None;
            return;
        };
        if self
            .triage
            .clock
            .as_ref()
            .is_some_and(|(at, _)| *at > now && *at <= next)
        {
            return;
        }
        // Capped: a far-off Later from another client would overflow some
        // platforms' timers into firing at once. Waking early just re-arms.
        let wait =
            std::time::Duration::from_millis((next - now).clamp(0, MAX_CLOCK_WAIT_MS) as u64);
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                this.triage.clock = None;
                this.arm_triage_clock(cx);
                cx.notify();
            });
        });
        self.triage.clock = Some((next, task));
    }

    /// The user wrote to `session`: a lineage they marked done comes back (the
    /// hub itself does so only when it needs them). Later stays: "keep going,
    /// I'll look tomorrow" is a reason to write, not to bring it back.
    pub(in crate::ui) fn user_sent_to(&mut self, session: &str, cx: &mut Context<Self>) {
        if wks_native::topology::federation::host_of(session).is_some() {
            return;
        }
        let sessions = &self.view.sessions.roster;
        let Some(ix) = sessions.iter().position(|s| s.id == session) else {
            return;
        };
        // The root is the top-most listed ancestor; check the whole chain so
        // a filter hiding an ancestor never leaves its mark in place.
        let set_aside: Vec<String> = std::iter::once(ix)
            .chain(wks_native::shell::navigation::ancestors(sessions, ix))
            .map(|ix| sessions[ix].id.to_string())
            .filter(|id| matches!(self.triage_state(id), Some(Triage::Done(_))))
            .collect();
        for session in set_aside {
            self.change_triage(TriageChange::Restore { session }, cx);
        }
    }

    /// The pinned roots as the Triage view lists them (after filters).
    pub(in crate::ui) fn listed_pins(&self, cx: &App) -> Vec<String> {
        self.listed_sections(cx)
            .into_iter()
            .filter(|listed| listed.section == SessionSection::Pinned)
            .flat_map(|listed| listed.rows)
            .filter(|row| row.depth == 0)
            .map(|row| self.view.sessions.roster[row.index].id.to_string())
            .collect()
    }

    /// Send one triage change; the hub answers the whole document.
    pub(in crate::ui) fn change_triage(&mut self, change: TriageChange, cx: &mut Context<Self>) {
        if self.demo || !self.view.shell.connected {
            return;
        }
        self.request(
            wks_native::requests::SessionsRequest::ChangeTriage { change },
            cx,
        );
    }

    /// Whether this hub keeps triage (and this connection may change it).
    pub(in crate::ui) fn triage_available(&self) -> bool {
        !self.demo
            && self.view.shell.connected
            && self
                .view
                .may_call(wks_native::kernel::methods::SESSION_TRIAGE_DONE)
    }

    /// `root`'s triage state now, if the hub's document has one.
    pub(in crate::ui) fn triage_state(&self, root: &str) -> Option<Triage> {
        self.view
            .sessions
            .triage_set()?
            .state(root, wks_native::conversation::timing::now_ms())
    }

    /// "Moved by Juno: why" for a root whose place the Lookout decided, or
    /// that its pull request's merge did (Triage view only; the user's own
    /// marks say nothing).
    pub(in crate::ui) fn moved_note(&self, root: &str) -> Option<String> {
        if self.settings.sidebar_view != SidebarView::Triage {
            return None;
        }
        let now = wks_native::conversation::timing::now_ms();
        if self.moved_by_merge(root) {
            return Some(MERGED_NOTE.to_owned());
        }
        let set = self.view.sessions.triage_set()?;
        set.lookout_note(root, now, &self.assistant_name())
    }

    /// `root` is in Done because its pull request was merged.
    pub(in crate::ui) fn moved_by_merge(&self, root: &str) -> bool {
        let now = wks_native::conversation::timing::now_ms();
        let set = self.view.sessions.triage_set();
        set.is_some_and(|set| set.merged(root, now))
    }

    /// A session row's triage words: line 1's time (Triage view, roots),
    /// the tag on line 2 (the Status view's for a lineage set aside; the
    /// Triage view's "by Juno" on a root the Lookout placed, whose
    /// tooltip says why), and whether it offers Mark done.
    pub(in crate::ui) fn row_triage(
        &self,
        root: &str,
        depth: usize,
        time: Option<RowTime>,
        remote: bool,
    ) -> (Option<String>, Option<String>, bool) {
        let now = chrono::Local::now();
        let twelve = self.settings.twelve_hour_clock;
        let state = self.triage_state(root);
        if self.settings.sidebar_view == SidebarView::Status {
            let tag = match state {
                Some(Triage::Later(later)) => Some(wks_native::sessions::triage::later_tag(
                    later.until,
                    &now,
                    twelve,
                )),
                Some(Triage::Done(_)) => Some("Done".to_owned()),
                _ => None,
            };
            return (None, tag, false);
        }
        let label = match time {
            Some(RowTime::Age(at)) => Some(wks_native::sessions::triage::age(at, &now)),
            Some(RowTime::Until(until)) => Some(wks_native::sessions::triage::until_label(
                until, &now, twelve,
            )),
            Some(RowTime::None) | None => None,
        };
        let tag = (depth == 0 && self.moved_note(root).is_some()).then(|| {
            match self.moved_by_merge(root) {
                true => MERGED_TAG.to_owned(),
                false => lookout_tag(&self.assistant_name()),
            }
        });
        let can_done = depth == 0
            && !remote
            && self.triage_available()
            && !matches!(state, Some(Triage::Done(_)));
        (label, tag, can_done)
    }

    /// Move a listed pinned root one place up (`-1`) or down (`1`) among
    /// the pins listed, sending that order with the version it was computed
    /// from; the hub keeps pins not named (hidden by a filter) after them.
    /// A move asked for while one is on its way waits for it.
    pub(in crate::ui) fn move_pin(&mut self, root: &str, step: i32, cx: &mut Context<Self>) {
        if self.triage.move_sent {
            self.triage.moves.push_back((root.to_owned(), step));
            return;
        }
        let Some(version) = self.view.sessions.triage_set().map(|set| set.version) else {
            return;
        };
        let mut order = self.listed_pins(cx);
        let Some(at) = order.iter().position(|id| id == root) else {
            return;
        };
        let to = at as i64 + i64::from(step);
        if to < 0 || to as usize >= order.len() {
            return;
        }
        order.swap(at, to as usize);
        if self.demo || !self.view.shell.connected {
            return;
        }
        self.triage.move_sent = true;
        self.change_triage(
            TriageChange::Reorder {
                sessions: order,
                if_version: Some(version),
            },
            cx,
        );
    }
}
