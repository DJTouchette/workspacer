//! How Fleet's own messages reach a session: child wakes, watches, progress
//! notes and a paired worker's results. They go through the session service's
//! send, the one that brings a session back when it was paused for idleness,
//! so a parent that stopped to wait for its child still hears of it.
use super::{
    hooks::Lineage,
    progress::{Deliver, UncertainDelivery},
    wakes,
};
use crate::services::sessions::fleet_hooks::{HubSend, HubSent};
use anyhow::{Result, anyhow};
use std::sync::{Arc, OnceLock};

/// How long to wait before trying a refused delivery again, by how often it
/// was refused, or `None` to give up. About forty minutes in all.
pub(crate) fn retry_after(refused: u32) -> Option<i64> {
    (refused <= 12).then(|| (5_000_i64 << refused.saturating_sub(1).min(6)).min(300_000))
}

/// Whether a failed delivery definitely never arrived, so it can be repeated.
pub(crate) fn refused(error: &anyhow::Error) -> bool {
    error.downcast_ref::<UncertainDelivery>().is_none()
}

/// The way out for Fleet's messages. Sessions attaches its send when it is
/// installed; until then every delivery is refused, and so retried.
pub(crate) struct FleetDelivery {
    send: OnceLock<HubSend>,
    lineage: Option<Arc<Lineage>>,
}

impl FleetDelivery {
    pub(crate) fn new(lineage: Option<Arc<Lineage>>) -> Arc<Self> {
        Arc::new(Self {
            send: OnceLock::new(),
            lineage,
        })
    }

    pub(crate) fn attach(&self, send: HubSend) {
        let _ = self.send.set(send);
    }

    /// Send `text` to `id`, and on success keep the finish `signatures` it
    /// carried, so the same finish is not told twice. A refusal is an
    /// ordinary error; one that may have arrived is [`UncertainDelivery`].
    async fn deliver(
        self: Arc<Self>,
        id: String,
        text: String,
        signatures: Vec<(String, String)>,
    ) -> Result<()> {
        // A task of its own: a caller that gives up while the session is
        // being resumed leaves the send to finish and be recorded.
        tokio::spawn(async move {
            let send = self
                .send
                .get()
                .ok_or_else(|| anyhow!("the session service is not running yet"))?;
            match send(id, text).await {
                HubSent::Delivered => (),
                HubSent::Refused(error) => return Err(error),
                HubSent::Uncertain(error) => {
                    return Err(UncertainDelivery(format!("{error:#}")).into());
                }
            }
            if let Some(lineage) = &self.lineage {
                for (worker, signature) in &signatures {
                    // It arrived: failing to note that must not repeat it.
                    if let Err(error) = lineage.state.record_signature(worker, signature) {
                        eprintln!("a delivered wake could not be recorded: {error}");
                    }
                }
            }
            Ok(())
        })
        .await
        .unwrap_or_else(|error| Err(UncertainDelivery(error.to_string()).into()))
    }

    pub(crate) fn messages(self: &Arc<Self>) -> Deliver {
        let me = self.clone();
        Arc::new(move |id, text| Box::pin(me.clone().deliver(id, text, Vec::new())))
    }

    pub(crate) fn wakes(self: &Arc<Self>) -> wakes::Delivery {
        let me = self.clone();
        Arc::new(move |id, text, signatures| Box::pin(me.clone().deliver(id, text, signatures)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_delivery_is_tried_again_ever_later_and_then_dropped() {
        let waits: Vec<_> = (1..).map_while(retry_after).collect();
        assert_eq!(waits[..3], [5_000, 10_000, 20_000]);
        assert_eq!(waits.last(), Some(&300_000));
        assert_eq!(waits.len(), 12);
    }

    #[tokio::test]
    async fn before_sessions_is_installed_a_delivery_is_refused_not_lost() {
        let delivery = FleetDelivery::new(None);
        let error = delivery.messages()("s".into(), "hi".into())
            .await
            .unwrap_err();
        assert!(refused(&error), "{error}");
        delivery.attach(Arc::new(|_, _| {
            Box::pin(async { HubSent::Uncertain(anyhow!("timed out")) })
        }));
        let error = delivery.messages()("s".into(), "hi".into())
            .await
            .unwrap_err();
        assert!(!refused(&error), "{error}");
    }
}
