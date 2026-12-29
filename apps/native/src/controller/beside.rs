//! A connection beside the window's, for one more chat: it opens on its own
//! session, on the same hub, and leaves what concerns the whole window or
//! machine to the window's connection.
//!
//! | a chat's connection                     | the window's                           |
//! |-----------------------------------------|----------------------------------------|
//! | its session, transcript and sends       | the hub's requests to the app          |
//! | the session list and its shared marks   | model names (one table per process)    |
//! | its session's terminal and browser      | jobs, where a launch could run         |
//! | usage and installed CLIs, as copies     | polling usage and installed CLIs       |
//!
//! It goes away and comes back with the window's (see [`Command::Away`]), and
//! ends with it, or when its [`Controller`] is dropped.
use super::*;

/// What the window's connection tells the others.
#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) struct Window {
    /// Away from a hub that sleeps when idle: hang up. The window's word,
    /// for a chat may not have heard yet what kind of hub this is.
    detached: bool,
    /// How often the user asked to reconnect after a power pause.
    resumed: u64,
}

/// A chat asked for: where its commands come from and its views go.
pub struct Opening {
    session: SessionId,
    incoming: tokio::sync::mpsc::Receiver<Command>,
    updates: tokio::sync::watch::Sender<Arc<View>>,
}

/// What a chat's connection follows of the window's.
pub(crate) struct Beside {
    window: tokio::sync::watch::Receiver<Window>,
    views: tokio::sync::watch::Receiver<Arc<View>>,
    seen: Window,
}

impl Beside {
    pub(crate) fn following(
        window: tokio::sync::watch::Receiver<Window>,
        mut views: tokio::sync::watch::Receiver<Arc<View>>,
    ) -> Self {
        // What the window shows already is news to the chat.
        views.mark_changed();
        Self {
            window,
            views,
            seen: Window::default(),
        }
    }
}

impl Controller {
    /// Another connection to the same hub, with `session` open. To be asked
    /// of the window's.
    pub fn beside(&self, session: SessionId) -> Result<Controller> {
        let (commands, incoming) = tokio::sync::mpsc::channel(COMMANDS);
        let mut view = View::default();
        view.sessions.selected = Some(session.clone());
        let (updates, views) = tokio::sync::watch::channel(Arc::new(view));
        self.command(Command::OpenBeside(Box::new(Opening {
            session,
            incoming,
            updates,
        })))?;
        Ok(Controller { commands, views })
    }
}

impl ControllerLoop {
    /// Start a chat's connection. `updates` is this one's.
    pub(crate) fn open_beside(
        &self,
        opening: Opening,
        views: tokio::sync::watch::Receiver<Arc<View>>,
    ) {
        let Opening {
            session,
            incoming,
            updates,
        } = opening;
        let backend = self.backend.clone();
        let window = self.window.subscribe();
        tokio::spawn(async move {
            let (backend, events) = match backend.another().await {
                Ok(connection) => connection,
                Err(error) => {
                    updates.send_modify(|view| {
                        Arc::make_mut(view).shell.notice =
                            format!("This chat could not connect: {error}");
                    });
                    return;
                }
            };
            let mut ctl = ControllerLoop::new(backend);
            ctl.view.sessions.selected = Some(session);
            ctl.beside = Some(Beside::following(window, views));
            ctl.follow_window();
            ctl.run(events, incoming, updates).await;
        });
    }

    /// Tell the chats beside this one, if this is the window's.
    pub(crate) fn tell_beside(&self, detached: Option<bool>) {
        self.window.send_modify(|window| match detached {
            Some(detached) => window.detached = detached,
            None => window.resumed += 1,
        });
    }

    /// Do as the window's connection did, and take over what it reads for
    /// everyone. Whether it is still there.
    pub(crate) fn follow_window(&mut self) -> bool {
        let Some(beside) = &mut self.beside else {
            return true;
        };
        let there = beside.window.has_changed().is_ok();
        let window = *beside.window.borrow_and_update();
        let before = std::mem::replace(&mut beside.seen, window);
        if window.detached != before.detached {
            self.backend.set_detached(window.detached);
        }
        if window.resumed != before.resumed {
            self.resume_power_pause();
        }
        there
    }

    /// Usage and installed CLIs, as the window's connection last read them.
    pub(crate) fn copy_window_reads(&mut self) {
        let Some(beside) = &mut self.beside else {
            return;
        };
        // An unchanged view: what is held here may be newer (a refresh).
        if !beside.views.has_changed().unwrap_or(false) {
            return;
        }
        let window = beside.views.borrow_and_update().clone();
        let changed = self.view.usage.copy(&window.usage);
        let launch = &mut self.view.launch;
        let installed = launch.installed != window.launch.installed
            || launch.acp_agents != window.launch.acp_agents;
        if installed {
            launch.installed = window.launch.installed.clone();
            launch.acp_agents = window.launch.acp_agents.clone();
        }
        self.dirty |= changed || installed;
    }
}

/// The window's word, or never for the window's own connection.
pub(crate) async fn window_changed(beside: &mut Option<Beside>) {
    match beside {
        // An error is news too: the window's connection is gone.
        Some(beside) => _ = beside.window.changed().await,
        None => std::future::pending().await,
    }
}
