//! The published view: one slice per bounded context, each owned by its
//! context module (`docs/architecture/domain-model.md` §6), plus the request
//! slots still keyed by name. The controller loop owns the one mutable copy
//! and publishes immutable clones to the window.
use std::collections::BTreeMap;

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
    pub requests: BTreeMap<&'static str, RequestState>,
}

impl View {
    /// The selected session's id as text.
    pub fn selected_id(&self) -> Option<&str> {
        self.sessions.selected.as_ref().map(SessionId::as_str)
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

    /// Where request `key` stands, whether its slot is typed (on a context's
    /// slice) or still keyed in [`Self::requests`].
    pub fn status(&self, key: &str) -> Option<Status<'_>> {
        match self.slot(key) {
            Some(slot) => slot.status(),
            None => self.requests.get(key).map(|state| state.status().erased()),
        }
    }

    /// Request `key` is in flight.
    pub fn loading(&self, key: &str) -> bool {
        self.status(key).is_some_and(|s| s.loading)
    }

    /// Hold `state` in its request's slot, typed or keyed, as the controller
    /// does when a request finishes (tests and fixtures build views this way).
    pub fn put_request(&mut self, state: RequestState) {
        let key = state.request.key();
        if matches!(key, "projects" | "project-save" | "project-touch") && state.error.is_none() {
            self.workspace
                .adopt_registry(crate::wire::dto::workspace::registry(&state.value));
        }
        match self.slot_mut(key) {
            Some(slot) => slot.put(state),
            None => {
                self.requests.insert(key, state);
            }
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
        ]
        .into_iter()
        .flatten()
        .copied()
    }
}
