//! Which harnesses this machine can actually launch — the app half of
//! [`crate::providers`].
//!
//! The spawn modal and the handoff picker offer what the hub says is installed
//! (`launch.providers`), as the desktop's pickers do.

use super::*;

impl App {
    /// The installed harnesses, for the spawn modal. With no detection answer
    /// this is every harness: see [`crate::providers`].
    pub fn offered_providers(&self) -> Vec<Provider> {
        crate::providers::offered(self.installed_providers.as_deref(), None)
    }

    /// Re-probe `launch.providers`. Fired when a provider picker opens, so
    /// installing a CLI mid-session is picked up without restarting the TUI.
    /// No-op without a bus (`--direct` claudemon mode), which leaves the list
    /// unanswered and every harness on offer.
    pub(in crate::app) fn probe_providers(&self) {
        let Some(bus) = self.bus.clone() else { return };
        tokio::spawn(crate::providers::probe(bus, self.tx.clone()));
    }
}
