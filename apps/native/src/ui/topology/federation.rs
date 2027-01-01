//! Linked machines (hub federation) in the window: their sessions in the
//! sidebar, labelled with their machine and greyed while it cannot be
//! reached, a filter by machine, and Settings → Remote → Linked machines,
//! the owner's editor for the connected hub's `peers.json`. The model lives
//! in `wks_native::topology::federation`.
use super::*;
use gpui_component::{Disableable, switch::Switch};
use std::collections::BTreeSet;
use wks_native::requests::TopologyRequest;
use wks_native::topology::federation::{self as fed, ConfiguredPeer, PeerAction};

/// Which machines' sessions the sidebar lists.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) enum HostFilter {
    #[default]
    All,
    /// The connected hub's own sessions.
    Local,
    Peer(String),
}

/// The sidebar's machine filter and the peer editor's form.
pub(in crate::ui) struct LinkedUi {
    pub host_filter: HostFilter,
    pub(in crate::ui) name: Entity<InputState>,
    pub(in crate::ui) url: Entity<InputState>,
    pub(in crate::ui) token_file: Entity<InputState>,
    dispatch: bool,
    /// The peer whose Remove was clicked once.
    confirm_remove: Option<String>,
    /// The editor answer last looked at, so a successful Add clears the
    /// form once.
    settled: u64,
    /// Moving a session to or from a linked machine.
    pub moving: super::session_move::MoveUi,
}

impl LinkedUi {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        Self {
            host_filter: HostFilter::All,
            name: cx.new(|cx| InputState::new(window, cx).placeholder("Name, e.g. studio")),
            url: cx.new(|cx| {
                InputState::new(window, cx).placeholder("Address, e.g. wss://studio.example.ts.net")
            }),
            token_file: cx.new(|cx| {
                InputState::new(window, cx).placeholder("Token file in the config folder")
            }),
            dispatch: false,
            confirm_remove: None,
            settled: 0,
            moving: Default::default(),
        }
    }
}

/// Why Archive is off for a linked machine's session.
pub(in crate::ui) const REMOTE_ARCHIVE: &str =
    "Archive is kept by each machine: not available for a session on another machine";

impl Workspace {
    /// The open session runs on a linked machine.
    pub(in crate::ui) fn selected_remote(&self) -> bool {
        self.view
            .sessions
            .selected
            .as_ref()
            .is_some_and(|id| fed::host_of(id.as_str()).is_some())
    }

    /// Refuse a control that runs on this machine while a linked machine's
    /// session is open; `true` when it was refused.
    pub(in crate::ui) fn refuse_remote(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.selected_remote() {
            return false;
        }
        self.extras.notice = fed::REMOTE_ONLY_THERE.into();
        cx.notify();
        true
    }

    /// Whether a linked machine's sessions can be reached now.
    pub(in crate::ui) fn host_reachable(&self, host: &str) -> bool {
        self.view.shell.connected && self.view.topology.peers.reachable(host)
    }

    /// `session` is on a linked machine that cannot be reached now.
    pub(in crate::ui) fn unreachable(&self, session: &Session) -> bool {
        fed::host_of(session.id.as_str()).is_some_and(|host| !self.host_reachable(host))
    }

    /// Why the open chat takes nothing now: it is on a linked machine that
    /// cannot be reached. What was written or picked stays for when it is.
    pub(in crate::ui) fn away_notice(&self) -> Option<String> {
        let session = self
            .selected_session()
            .filter(|s| self.view.shell.connected && self.unreachable(s))?;
        let host = fed::host_of(session.id.as_str())?;
        Some(format!("{host} can't be reached now"))
    }

    /// Machines the sidebar can filter to: linked ones, and any a row names.
    fn host_choices(&self) -> Vec<String> {
        let mut hosts: BTreeSet<String> = self.view.topology.peers.links.keys().cloned().collect();
        hosts.extend(
            self.view
                .sessions
                .roster
                .iter()
                .filter_map(|s| fed::host_of(s.id.as_str()))
                .map(str::to_owned),
        );
        hosts.into_iter().collect()
    }

    /// Whether the machine filter keeps roster row `ix`.
    pub(in crate::ui) fn host_holds(&self, ix: usize) -> bool {
        let host = fed::host_of(self.view.sessions.roster[ix].id.as_str());
        match &self.linked.host_filter {
            HostFilter::All => true,
            HostFilter::Local => host.is_none(),
            HostFilter::Peer(name) => host == Some(name.as_str()),
        }
    }

    pub(in crate::ui) fn host_filtered(&self) -> bool {
        self.linked.host_filter != HostFilter::All
    }

    /// "All hosts · This machine · <machine>…", once the hub links to another.
    pub(in crate::ui) fn render_host_filter(&self, cx: &mut Context<Self>) -> Option<Div> {
        let hosts = self.host_choices();
        if hosts.is_empty() && !self.host_filtered() {
            return None;
        }
        let mut options = vec![
            (HostFilter::All, "All hosts".to_owned()),
            (HostFilter::Local, "This machine".to_owned()),
        ];
        options.extend(hosts.into_iter().map(|host| {
            let label = if self.host_reachable(&host) {
                host.clone()
            } else {
                format!("{host} · unreachable")
            };
            (HostFilter::Peer(host), label)
        }));
        Some(
            div()
                .px_3()
                .pb_2()
                .debug_selector(|| "sidebar-host-filter".into())
                .child(
                    self.segmented(
                        "host-filter",
                        options,
                        self.linked.host_filter.clone(),
                        |this, filter, _, cx: &mut Context<Self>| {
                            this.linked.host_filter = filter;
                            cx.notify();
                        },
                        cx,
                    )
                    .flex_wrap()
                    .rounded(px(radius::SEGMENTED_GROUP)),
                ),
        )
    }

    /// The machine a sidebar row runs on, as a caption chip.
    pub(in crate::ui) fn host_chip(&self, host: &str, ix: usize) -> Div {
        let p = self.palette();
        div()
            .debug_selector(move || format!("sidebar-host-{ix}"))
            .flex_shrink_0()
            .max_w(gpui::relative(0.4))
            .flex()
            .items_center()
            .gap_1()
            .text_color(rgb(if self.host_reachable(host) {
                p.accent
            } else {
                p.disabled
            }))
            .child(Icon::new(IconName::Globe).size(px(icon_size::XS)))
            .child(div().min_w_0().truncate().child(host.to_owned()))
    }

    /// Read the hub's `peers.json` when Settings → Remote opens.
    pub(in crate::ui) fn refresh_peer_config(&mut self, cx: &mut Context<Self>) {
        if !self.view.topology.peer_action.is_loading() {
            self.request(TopologyRequest::PeerConfig, cx);
        }
    }

    fn peer_busy(&self) -> bool {
        self.view.topology.peer_config.is_loading() || self.view.topology.peer_action.is_loading()
    }

    fn peer_action(&mut self, action: PeerAction, cx: &mut Context<Self>) {
        if self.peer_busy() {
            return;
        }
        self.linked.confirm_remove = None;
        self.request(TopologyRequest::PeerAction(action), cx);
    }

    /// A peer the hub took empties the add form; a refused one keeps it to
    /// correct.
    pub(in crate::ui) fn sync_linked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let slot = &self.view.topology.peer_action;
        if slot.is_loading() || slot.number == self.linked.settled {
            return;
        }
        self.linked.settled = slot.number;
        let added = matches!(
            slot.request,
            Some(TopologyRequest::PeerAction(PeerAction::Add { .. }))
        ) && slot.ready().is_some();
        if added {
            for input in [&self.linked.name, &self.linked.url, &self.linked.token_file] {
                input.update(cx, |input, cx| input.set_value("", window, cx));
            }
            self.linked.dispatch = false;
            // The answer came before the hub had dialled it. Read again for
            // how that went: most answer at once, the hub gives up after ten
            // seconds.
            cx.spawn(async move |this, cx| {
                for wait in [2, 10] {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(wait))
                        .await;
                    if this
                        .update(cx, |this, cx| this.refresh_peer_config(cx))
                        .is_err()
                    {
                        return;
                    }
                }
            })
            .detach();
        }
    }

    fn add_peer(&mut self, cx: &mut Context<Self>) {
        let read = |input: &Entity<InputState>, cx: &Context<Self>| {
            input.read(cx).value().trim().to_owned()
        };
        let action = PeerAction::Add {
            name: read(&self.linked.name, cx),
            url: read(&self.linked.url, cx),
            token_file: read(&self.linked.token_file, cx),
            dispatch: self.linked.dispatch,
        };
        self.peer_action(action, cx);
    }

    /// Settings → Remote → Linked machines: the hub's peers, their links,
    /// and adding or removing one. Token files are named, never read here.
    pub(in crate::ui) fn render_linked_machines(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let busy = self.peer_busy();
        let state = self.view.topology.peer_config_state().cloned();
        let note = |text: String, color: u32| {
            div()
                .text_size(px(scale::META))
                .text_color(rgb(color))
                .child(text)
        };
        let again = div().flex().child(
            self.quiet_button("peers-refresh", "Check again", IconName::Redo, !busy)
                .debug_selector(|| "peers-refresh".into())
                .when(!busy, |d| {
                    d.on_click(cx.listener(|this, _, _, cx| this.refresh_peer_config(cx)))
                }),
        );
        let Some(config) = state else {
            return div()
                .flex()
                .flex_col()
                .gap_2()
                .debug_selector(|| "linked-machines".into())
                .child(if busy {
                    note("Reading linked machines…".into(), p.muted)
                } else if !self
                    .view
                    .may_call(wks_native::kernel::methods::FEDERATION_PEER_CONFIG)
                {
                    note(
                        "This hub doesn't offer linked machines to this connection.".into(),
                        p.muted,
                    )
                } else {
                    div()
                })
                .child(self.feature_message("peer-config"))
                .child(again);
        };
        let rows = config
            .peers
            .iter()
            .enumerate()
            .map(|(ix, peer)| self.render_peer_row(ix, peer, busy, cx))
            .collect::<Vec<_>>();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .debug_selector(|| "linked-machines".into())
            .child(if rows.is_empty() {
                note("No linked machines yet.".into(), p.muted)
            } else {
                div().flex().flex_col().gap_2().children(rows).child(again)
            })
            .when(!config.others.is_empty(), |d| {
                d.child(note(
                    format!(
                        "Also linked, set where this hub was started: {}",
                        config.others.join(", ")
                    ),
                    p.muted,
                ))
            })
            .when(!config.apply_error.is_empty(), |d| {
                d.child(
                    chrome::notice_line(config.apply_error.clone(), chrome::Tone::Warning, p)
                        .debug_selector(|| "peers-apply-error".into()),
                )
            })
            .child(self.feature_message("peer-action"))
            .child(self.render_peer_form(&config.config_dir, busy, cx))
    }

    fn render_peer_row(
        &self,
        ix: usize,
        peer: &ConfiguredPeer,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let (status, color) = if !peer.error.is_empty() {
            (peer.error.clone(), p.error)
        } else if peer.connected {
            match peer.version.as_str() {
                "" => ("Connected".to_owned(), p.success),
                version => (format!("Connected · Workspacer {version}"), p.success),
            }
        } else if peer.linked {
            ("Unreachable".to_owned(), p.warning)
        } else {
            ("Not linked: check its token file".to_owned(), p.warning)
        };
        let token = if !peer.token_file.is_empty() {
            format!("Token file: {}", peer.token_file)
        } else if peer.inline_token {
            "Token written in peers.json".to_owned()
        } else {
            "No token".to_owned()
        };
        let confirming = self.linked.confirm_remove.as_deref() == Some(peer.name.as_str());
        let name = peer.name.clone();
        div()
            .debug_selector(move || format!("peer-row-{ix}"))
            .flex()
            .items_center()
            .gap_3()
            .child(status_dot(color))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(scale::BODY))
                            .font_weight(FontWeight::MEDIUM)
                            .child(peer.name.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(scale::META))
                            .text_color(rgb(p.muted))
                            .child(format!(
                                "{} · {token}{}",
                                peer.url,
                                if peer.dispatch {
                                    " · runs dispatched work"
                                } else {
                                    ""
                                }
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(scale::META))
                            .text_color(rgb(color))
                            .child(status),
                    )
                    .when(!peer.token_file_error.is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(px(scale::META))
                                .text_color(rgb(p.warning))
                                .child(peer.token_file_error.clone()),
                        )
                    }),
            )
            .child(
                self.button(
                    format!("peer-remove-{ix}"),
                    if confirming {
                        "Confirm remove"
                    } else {
                        "Remove"
                    },
                    !busy,
                )
                .debug_selector(move || format!("peer-remove-{ix}"))
                .when(confirming, |d| d.text_color(rgb(p.warning)))
                .when(!busy, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        if this.linked.confirm_remove.as_deref() == Some(name.as_str()) {
                            this.peer_action(PeerAction::Remove { name: name.clone() }, cx);
                        } else {
                            this.linked.confirm_remove = Some(name.clone());
                            cx.notify();
                        }
                    }))
                }),
            )
    }

    fn render_peer_form(&self, config_dir: &str, busy: bool, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let field = |input: &Entity<InputState>, selector: &'static str| {
            div()
                .debug_selector(move || selector.into())
                // A flex row gives the borderless input its width: in a
                // plain block it collapses, hiding the placeholder and
                // leaving nothing to click.
                .flex()
                .items_center()
                .px_2()
                .py_1()
                .rounded(px(p.control_radius))
                .border_1()
                .border_color(rgb(p.border))
                .bg(rgb(p.base))
                .child(Input::new(input).appearance(false).flex_1())
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_size(px(scale::BODY))
                    .font_weight(FontWeight::MEDIUM)
                    .child("Link a machine"),
            )
            .child(field(&self.linked.name, "peer-name"))
            .child(field(&self.linked.url, "peer-url"))
            .child(field(&self.linked.token_file, "peer-token-file"))
            .child(
                div()
                    .text_size(px(scale::META))
                    .text_color(rgb(p.muted))
                    .child(if config_dir.is_empty() {
                        "Put the other machine's token, on one line, in a file in this hub's config folder. Workspacer names the file but never shows what is in it.".to_owned()
                    } else {
                        format!("Put the other machine's token, on one line, in a file in {config_dir}. Workspacer names the file but never shows what is in it.")
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        Switch::new("peer-dispatch")
                            .checked(self.linked.dispatch)
                            .disabled(busy)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.linked.dispatch = *checked;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(scale::META))
                            .text_color(rgb(p.muted))
                            .child("Let this hub send dispatched work to it"),
                    )
                    .child(
                        self.primary_button(
                            "peer-add",
                            if busy { "Saving…" } else { "Link machine" },
                            !busy,
                        )
                        .debug_selector(|| "peer-add".into())
                        .when(!busy, |d| {
                            d.on_click(cx.listener(|this, _, _, cx| this.add_peer(cx)))
                        }),
                    ),
            )
    }
}
