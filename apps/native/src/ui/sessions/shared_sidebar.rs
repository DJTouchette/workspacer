//! The sidebar choices every client of a hub shares (`sidebar.settings`):
//! which view it shows, the first tidy's answer and the cleared children.
//! The settings file keeps a copy, for while the hub is away and for a hub
//! too old to keep them; the first connection to one that can hands this
//! device's own over.
use super::*;
use wks_native::requests::SessionsRequest;
use wks_native::shell::navigation::SidebarView;

/// Where this window stands with the hub's copy.
#[derive(Default)]
pub(in crate::ui) struct SharedSidebar {
    /// This connection was offered what the device kept.
    handed_over: bool,
    /// A view chosen here that the hub has not answered yet, and the last
    /// answer before it: until then the hub's copy is the older one.
    choosing: Option<(SidebarView, u64)>,
}

impl Workspace {
    /// Show `view`, here and on every client of this hub.
    pub(in crate::ui) fn choose_sidebar_view(&mut self, view: SidebarView, cx: &mut Context<Self>) {
        self.show_sidebar_view(view, cx);
        if self.view.sessions.sidebar_settings().is_some() {
            self.shared_sidebar.choosing = Some((view, self.view.sessions.sidebar_set.number));
            self.set_sidebar(Some(view), None, false, cx);
        }
    }

    fn show_sidebar_view(&mut self, view: SidebarView, cx: &mut Context<Self>) {
        if self.settings.sidebar_view != view {
            self.triage.reset_listing();
            self.settings.sidebar_view = view;
            self.save_settings(cx);
        }
    }

    /// The first tidy was answered: no client of this hub offers it again.
    pub(in crate::ui) fn decide_first_tidy(&mut self, cx: &mut Context<Self>) {
        self.settings.first_tidy_decided = true;
        self.save_settings(cx);
        if self.view.sessions.sidebar_settings().is_some() {
            self.set_sidebar(None, Some(true), false, cx);
        }
    }

    fn set_sidebar(
        &mut self,
        view: Option<SidebarView>,
        first_tidy_decided: Option<bool>,
        hand_over: bool,
        cx: &mut Context<Self>,
    ) {
        self.request(
            SessionsRequest::SetSidebar {
                view,
                first_tidy_decided,
                hand_over,
            },
            cx,
        );
    }

    /// After each view: follow the hub's choices, once it has been offered
    /// this device's.
    pub(in crate::ui) fn sync_shared_sidebar(&mut self, reconnected: bool, cx: &mut Context<Self>) {
        if reconnected {
            self.shared_sidebar = SharedSidebar::default();
        }
        let Some(shared) = self.view.sessions.sidebar_settings() else {
            return;
        };
        let (view, decided) = (shared.view, shared.first_tidy_decided);
        if !self.shared_sidebar.handed_over {
            self.shared_sidebar.handed_over = true;
            let own_view = (view.is_none() && self.settings.sidebar_view == SidebarView::Triage)
                .then_some(SidebarView::Triage);
            let own_answer = (self.settings.first_tidy_decided && !decided).then_some(true);
            if own_view.is_some() || own_answer.is_some() {
                self.set_sidebar(own_view, own_answer, true, cx);
            }
            if let Some(marks) = self.settings.cleared_children.remove(&self.project_scope) {
                self.save_settings(cx);
                // The hub keeps the ones still finished.
                self.request(
                    SessionsRequest::ClearChildren {
                        keys: marks.into_keys().take(1000).collect(),
                        cleared: true,
                    },
                    cx,
                );
            }
        }
        if decided && !self.settings.first_tidy_decided {
            self.settings.first_tidy_decided = true;
            self.save_settings(cx);
        }
        if let Some((chosen, before)) = self.shared_sidebar.choosing {
            let slot = &self.view.sessions.sidebar_set;
            if view != Some(chosen) && (slot.loading || slot.number <= before) {
                return;
            }
            if let Some(error) = slot.failure().filter(|_| view != Some(chosen)) {
                self.extras.notice = format!("Could not change the sidebar view: {error}");
            }
            self.shared_sidebar.choosing = None;
        }
        if let Some(view) = view {
            self.show_sidebar_view(view, cx);
        }
    }
}
