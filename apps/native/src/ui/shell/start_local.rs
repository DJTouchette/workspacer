//! "Start Workspacer on this computer": what a window that was given no
//! address offers when no hub answers on this machine, instead of waiting for
//! one that may never come.
use super::super::*;
use std::{
    net::{SocketAddr, TcpStream},
    rc::Rc,
    time::Duration,
};

/// How often the default address is tried while the window waits.
const LOOK: Duration = Duration::from_secs(2);

/// Opens the app with a backend of its own, and lets this one go.
pub type Launch = Rc<dyn Fn(&mut App) -> anyhow::Result<()>>;

pub(in crate::ui) struct StartLocal {
    launch: Launch,
    /// Nothing listens at the default address.
    pub silent: bool,
    /// Why the app could not be opened.
    pub failed: Option<String>,
}

impl Workspace {
    /// Offer to start a local app while nothing answers at `address`, the
    /// default one: the user named none.
    pub fn configure_start_local(
        &mut self,
        address: SocketAddr,
        launch: Launch,
        cx: &mut Context<Self>,
    ) {
        self.extras.start_local = Some(StartLocal {
            launch,
            silent: false,
            failed: None,
        });
        cx.spawn(async move |this, cx| {
            loop {
                let answers = cx
                    .background_spawn(async move {
                        TcpStream::connect_timeout(&address, Duration::from_millis(500)).is_ok()
                    })
                    .await;
                let waiting = this.update(cx, |this, cx| {
                    if this.has_connected || this.view.shell.connected {
                        this.extras.start_local = None;
                    }
                    let Some(offer) = &mut this.extras.start_local else {
                        return false;
                    };
                    if offer.silent == answers {
                        offer.silent = !answers;
                        cx.notify();
                    }
                    true
                });
                if !waiting.unwrap_or(false) {
                    return;
                }
                cx.background_executor().timer(LOOK).await;
            }
        })
        .detach();
    }

    /// The offer, while there is one to make.
    pub(in crate::ui) fn start_local_offer(&self) -> Option<&StartLocal> {
        self.extras
            .start_local
            .as_ref()
            .filter(|offer| offer.silent && !self.view.shell.connected && !self.has_connected)
    }

    pub(in crate::ui) fn start_local_button(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        self.primary_button("start-local", "Start Workspacer on this computer", true)
            .debug_selector(|| "start-local".into())
            .on_click(cx.listener(|this, _, _, cx| {
                let Some(launch) = this.extras.start_local.as_ref().map(|o| o.launch.clone())
                else {
                    return;
                };
                if let Err(error) = launch(cx)
                    && let Some(offer) = &mut this.extras.start_local
                {
                    offer.failed = Some(format!("{error:#}"));
                    cx.notify();
                }
            }))
    }
}
