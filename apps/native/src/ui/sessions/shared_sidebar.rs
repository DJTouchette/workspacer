//! What every client of a hub shares about its sidebar (`sidebar.settings`):
//! the first tidy's answer and the cleared children. The settings file keeps a
//! copy, for while the hub is away and for a hub too old to keep them; the
//! first connection to one that can hands this device's own over.
use super::*;
use wks_native::requests::SessionsRequest;

/// Where this window stands with the hub's copy.
#[derive(Default)]
pub(in crate::ui) struct SharedSidebar {
    /// This connection was offered what the device kept.
    handed_over: bool,
}

impl Workspace {
    /// The first tidy was answered: no client of this hub offers it again.
    pub(in crate::ui) fn decide_first_tidy(&mut self, cx: &mut Context<Self>) {
        self.settings.first_tidy_decided = true;
        self.save_settings(cx);
        if self.view.sessions.sidebar_settings().is_some() {
            self.share_first_tidy(cx);
        }
    }

    fn share_first_tidy(&mut self, cx: &mut Context<Self>) {
        self.request(
            SessionsRequest::SetSidebar {
                first_tidy_decided: true,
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
        let decided = shared.first_tidy_decided;
        if !self.shared_sidebar.handed_over {
            self.shared_sidebar.handed_over = true;
            if self.settings.first_tidy_decided && !decided {
                self.share_first_tidy(cx);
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
    }
}
