//! The published view: one slice per bounded context, each owned by its
//! context module (`docs/architecture/domain-model.md` §6), each holding
//! its requests' typed slots. The controller loop owns the one mutable copy
//! and publishes immutable clones to the window.
use crate::kernel::SessionId;
use crate::requests::{AnySlot, Policy, RequestState, Status};

/// What the UI renders: one slice per bounded context, each owned by its
/// context module (`docs/architecture/domain-model.md` §6).
#[derive(Clone, Debug, Default)]
pub struct View {
    pub sessions: crate::sessions::state::SessionsState,
    pub conversation: crate::conversation::state::ConversationState,
    pub launch: crate::launch::state::LaunchState,
    pub fleet: crate::fleet::state::FleetState,
    pub usage: crate::usage::state::UsageState,
    pub workspace: crate::workspace::state::WorkspaceState,
    pub topology: crate::topology::state::TopologyState,
    pub shell: crate::shell::state::ShellState,
    pub browser: crate::browser::BrowserState,
}

impl View {
    /// The selected session's id as text.
    pub fn selected_id(&self) -> Option<&str> {
        self.sessions.selected.as_ref().map(SessionId::as_str)
    }

    /// Whether the selected session is a launch shown ahead of its receipt:
    /// there is no agent yet to take anything. Other sessions are untouched
    /// by a launch on its way.
    pub fn launching_selected(&self) -> bool {
        self.launch.shown.is_some() && self.launch.shown == self.sessions.selected
            || self.setup_step().is_some()
    }

    /// What the hub is doing for the selected session before its agent runs.
    pub fn setup_step(&self) -> Option<&crate::launch::state::SetupStep> {
        self.launch.setting_up.get(self.sessions.selected.as_ref()?)
    }

    /// Whether `id` is the selected session.
    pub fn is_selected(&self, id: &str) -> bool {
        self.selected_id() == Some(id)
    }

    /// Whether this connection's access tier includes `method`: controls it
    /// cannot use are hidden rather than refused after a click.
    pub fn may_call(&self, method: &str) -> bool {
        self.shell.may_call(method)
    }

    /// Where request `key` stands, on whichever slice owns its slot.
    pub fn status(&self, key: &str) -> Option<Status<'_>> {
        self.slot(key)?.status()
    }

    /// Request `key` is in flight.
    pub fn loading(&self, key: &str) -> bool {
        self.status(key).is_some_and(|s| s.loading)
    }

    /// Hold `state` in its request's slot, as the controller does when a
    /// request finishes (tests and fixtures build views this way).
    pub fn put_request(&mut self, state: RequestState) {
        let key = state.request.key();
        if matches!(key, "projects" | "project-save" | "project-touch") && state.error.is_none() {
            self.workspace
                .adopt_registry(crate::wire::dto::workspace::registry(&state.value));
        }
        if let Some(slot) = self.slot_mut(key) {
            slot.put(state);
        }
    }

    /// The typed slot for request `key`, on whichever slice owns it.
    pub(crate) fn slot(&self, key: &str) -> Option<&dyn AnySlot> {
        None.or_else(|| self.fleet.slot(key))
            .or_else(|| self.topology.slot(key))
            .or_else(|| self.workspace.slot(key))
            .or_else(|| self.sessions.slot(key))
            .or_else(|| self.launch.slot(key))
            .or_else(|| self.shell.slot(key))
            .or_else(|| self.conversation.slot(key))
            .or_else(|| self.usage.slot(key))
    }

    /// [`Self::slot`], to drive.
    pub(crate) fn slot_mut(&mut self, key: &str) -> Option<&mut dyn AnySlot> {
        None.or(self.fleet.slot_mut(key))
            .or(self.topology.slot_mut(key))
            .or(self.workspace.slot_mut(key))
            .or(self.sessions.slot_mut(key))
            .or(self.launch.slot_mut(key))
            .or(self.shell.slot_mut(key))
            .or(self.conversation.slot_mut(key))
            .or(self.usage.slot_mut(key))
    }

    /// Every typed slot's key.
    pub(crate) fn slot_keys() -> impl Iterator<Item = &'static str> {
        [
            crate::fleet::state::FleetState::SLOT_KEYS,
            crate::topology::state::TopologyState::SLOT_KEYS,
            crate::workspace::state::WorkspaceState::SLOT_KEYS,
            crate::sessions::state::SessionsState::SLOT_KEYS,
            crate::launch::state::LaunchState::SLOT_KEYS,
            crate::shell::state::ShellState::SLOT_KEYS,
            crate::conversation::state::ConversationState::SLOT_KEYS,
            crate::usage::state::UsageState::SLOT_KEYS,
        ]
        .into_iter()
        .flatten()
        .copied()
    }
}
