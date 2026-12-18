//! The Triage view's actions and row words: pins, Do later, Mark done and
//! Bring back, all sent to the hub's shared triage document
//! (`sessionTriage.*`) and keyed by lineage root.
use super::sidebar::RowTime;
use super::*;
use wks_native::sessions::requests::TriageChange;
use wks_native::sessions::sets::Triage;
use wks_native::shell::navigation::SidebarView;

impl Workspace {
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

    /// A session row's triage words: line 1's time (Triage view, roots),
    /// the Status view's tag for a lineage set aside, and whether it offers
    /// Mark done.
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
        let can_done = depth == 0
            && !remote
            && self.triage_available()
            && !matches!(state, Some(Triage::Done(_)));
        (label, None, can_done)
    }

    /// Move a pinned root one place up (`-1`) or down (`1`), sending the
    /// whole new order with the version it was computed from.
    pub(in crate::ui) fn move_pin(&mut self, root: &str, step: i32, cx: &mut Context<Self>) {
        let Some(set) = self.view.sessions.triage_set() else {
            return;
        };
        let mut order = set.pin_order();
        let Some(at) = order.iter().position(|id| id == root) else {
            return;
        };
        let to = at as i64 + i64::from(step);
        if to < 0 || to as usize >= order.len() {
            return;
        }
        order.swap(at, to as usize);
        let version = set.version;
        self.change_triage(
            TriageChange::Reorder {
                sessions: order.into_iter().map(|id| id.to_string()).collect(),
                if_version: Some(version),
            },
            cx,
        );
    }
}
