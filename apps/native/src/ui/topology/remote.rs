//! Settings → Remote: serve this machine's hub over Tailscale HTTPS and pair
//! phones with single-use pairing links. Reads and changes use separate
//! request keys so a refresh never cancels a Serve change that is still
//! running.
use super::*;
use gpui_component::{Disableable, switch::Switch};
use wks_native::requests::TopologyRequest;
use wks_native::topology::remote::{
    Action as RemoteAction, DEFAULT_SCOPE, PairingCode, Remote, SCOPES, scope_label,
};

/// Settings-local choices that are not worth persisting.
pub(in crate::ui) struct RemoteUi {
    pub scope: &'static str,
    /// The id of the pairing whose Revoke was clicked once.
    pub confirm_revoke: Option<String>,
    pub confirm_reset: bool,
    /// Full control was chosen and its warning is showing.
    pub confirm_operator: bool,
    /// The next Triage code lets its phone message agents that run without
    /// asking for permission. Off each time Settings opens on it.
    pub(in crate::ui) drives_full_access: bool,
    /// Redraws the pairing link when the code on screen expires, so a dead
    /// QR code is never left showing. Keyed by that code's expiry.
    expiry_clock: std::cell::RefCell<Option<(String, gpui::Task<()>)>>,
}

impl Default for RemoteUi {
    fn default() -> Self {
        Self {
            scope: DEFAULT_SCOPE,
            confirm_revoke: None,
            confirm_reset: false,
            confirm_operator: false,
            drives_full_access: false,
            expiry_clock: Default::default(),
        }
    }
}

/// A local date for an RFC 3339 instant, or empty.
fn local_date(at: &str, format: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(at)
        .map(|at| at.with_timezone(&chrono::Local).format(format).to_string())
        .unwrap_or_default()
}

/// What a phone depends on; closing the window ends it unless the app is kept
/// running.
const AWAKE: &str =
    "Your phone can only reach Workspacer while it is running and this computer is awake.";

impl Workspace {
    /// The newest successful read or change, whichever finished last.
    fn remote_state(&self) -> Option<Remote> {
        self.view.topology.remote_state().cloned()
    }

    fn remote_busy(&self) -> bool {
        self.view.topology.remote.is_loading() || self.view.topology.remote_action.is_loading()
    }

    pub(in crate::ui) fn refresh_remote(&mut self, cx: &mut Context<Self>) {
        if !self.view.topology.remote_action.is_loading() {
            self.request(TopologyRequest::Remote, cx);
        }
    }

    /// The pairing code the last change minted for `scope`, while it can
    /// still be used.
    pub(in crate::ui) fn remote_code(&self, scope: &str) -> Option<PairingCode> {
        self.view
            .topology
            .remote_action
            .ready()
            .and_then(|remote| remote.code.clone())
            .filter(|code| {
                // One minted before the switch moved does not show under it.
                scope != "triage" || code.drives_full_access == self.remote.drives_full_access
            })
            .filter(|code| code.scope == scope && code.minutes_left(chrono::Utc::now()).is_some())
    }

    /// Redraw once `code` expires, so its QR code gives way to "Create
    /// pairing link" instead of offering a link that no longer works.
    fn arm_pairing_expiry(&self, code: &PairingCode, cx: &mut Context<Self>) {
        let mut clock = self.remote.expiry_clock.borrow_mut();
        if clock.as_ref().is_some_and(|(at, _)| *at == code.expires) {
            return;
        }
        let Ok(at) = chrono::DateTime::parse_from_rfc3339(&code.expires) else {
            return;
        };
        let wait = (at.with_timezone(&chrono::Utc) - chrono::Utc::now())
            .to_std()
            .unwrap_or_default()
            + std::time::Duration::from_secs(1);
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        });
        *clock = Some((code.expires.clone(), task));
    }

    fn remote_action(&mut self, action: RemoteAction, cx: &mut Context<Self>) {
        if self.remote_busy() {
            return;
        }
        self.remote.confirm_revoke = None;
        self.remote.confirm_reset = false;
        self.remote.confirm_operator = false;
        self.request(TopologyRequest::RemoteAction(action), cx);
    }

    fn note(&self, text: impl Into<SharedString>, color: u32) -> Div {
        div()
            .text_size(px(scale::META))
            .text_color(rgb(color))
            .child(text.into())
    }

    /// Tailscale status and the HTTPS switch.
    pub(in crate::ui) fn render_remote_sharing(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let busy = self.remote_busy();
        let state = self.remote_state();
        let refresh = self
            .quiet_button("remote-refresh", "Check again", IconName::Redo, !busy)
            .when(!busy, |d| {
                d.on_click(cx.listener(|this, _, _, cx| this.refresh_remote(cx)))
            });
        let body = match &state {
            None if busy => div().child(self.note("Checking Tailscale…", p.muted)),
            None => div().child(self.note("Not checked yet.", p.muted)),
            Some(remote) if !remote.error.is_empty() => div()
                .flex()
                .flex_col()
                .gap_1()
                .child(self.note(remote.error.clone(), p.warning))
                .child(self.note(
                    "Remote sharing is managed by the machine that owns this hub.",
                    p.muted,
                )),
            Some(remote) if !remote.available => div()
                .flex()
                .flex_col()
                .gap_2()
                .child(self.note(
                    "Tailscale isn't running on this machine. Install it, sign in, then check again.",
                    p.muted,
                ))
                .child(
                    self.quiet_button(
                        "tailscale-download",
                        "Get Tailscale",
                        IconName::ExternalLink,
                        true,
                    )
                    .on_click(|_, _, cx| cx.open_url(wks_native::topology::remote::TAILSCALE_DOWNLOAD)),
                ),
            Some(remote) => self.render_serve_switch(remote, busy, cx),
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(body)
            .child(self.feature_message("remote-action"))
            .child(self.feature_message("remote"))
            .child(div().flex().child(refresh))
    }

    fn render_serve_switch(&self, remote: &Remote, busy: bool, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let serving = remote.serving;
        let enabled = remote.can_serve && !busy;
        let confirm = self.remote.confirm_reset;
        let hint_link = wks_native::topology::remote::hint_link(&remote.hint).map(str::to_owned);
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(status_dot(if remote.reachable() {
                        p.success
                    } else {
                        p.disabled
                    }))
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
                                    .child(if remote.reachable() {
                                        format!("https://{}", remote.magic_name)
                                    } else if remote.magic_name.is_empty() {
                                        "Tailscale is running".to_owned()
                                    } else {
                                        remote.magic_name.clone()
                                    }),
                            )
                            .child(self.note(
                                if busy {
                                    "Applying…"
                                } else if serving {
                                    "Shared with your tailnet over HTTPS"
                                } else {
                                    "Only this computer can reach Workspacer"
                                },
                                p.muted,
                            )),
                    )
                    .child(
                        Switch::new("tailscale-serve")
                            .checked(serving)
                            .disabled(!enabled)
                            .tooltip("Share over Tailscale HTTPS")
                            .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                                if *checked {
                                    this.remote_action(RemoteAction::Serve(true), cx);
                                } else {
                                    // Reset clears every Serve handler, not just ours.
                                    this.remote.confirm_reset = true;
                                    cx.notify();
                                }
                            })),
                    ),
            )
            .child(chrome::notice_line(
                remote.encryption(),
                if remote.reachable() {
                    chrome::Tone::Success
                } else {
                    chrome::Tone::Info
                },
                p,
            ))
            .when(!remote.hint.is_empty(), |d| {
                d.child(self.note(remote.hint.clone(), p.warning))
                    .when_some(hint_link, |d, link| {
                        d.child(
                            div().flex().child(
                                self.quiet_button(
                                    "tailscale-hint",
                                    "Open Tailscale admin",
                                    IconName::ExternalLink,
                                    true,
                                )
                                .on_click(move |_, _, cx| cx.open_url(&link)),
                            ),
                        )
                    })
            })
            .when(confirm, |d| {
                d.child(
                    div()
                        .p_3()
                        .rounded(px(p.control_radius))
                        .bg(rgb(p.base))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(self.note(
                            "Turning this off runs `tailscale serve reset`, which removes every Tailscale Serve handler on this machine, not only Workspacer's.",
                            p.warning,
                        ))
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(
                                    self.primary_button("tailscale-reset", "Stop sharing", true)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.remote_action(RemoteAction::Serve(false), cx)
                                        })),
                                )
                                .child(self.button("tailscale-keep", "Keep sharing", true).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.remote.confirm_reset = false;
                                        cx.notify();
                                    }),
                                )),
                        ),
                )
            })
            .when_some(self.keep_running_switch("remote-keep-running", cx), |d, keep| {
                d.child(self.note(AWAKE, p.muted)).child(keep)
            })
    }

    /// Scope picker, then a single-use pairing link as a QR code.
    pub(in crate::ui) fn render_phone_pairing(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let busy = self.remote_busy();
        let Some(remote) = self.remote_state() else {
            return div().child(self.note("Check Tailscale above first.", p.muted));
        };
        if !remote.reachable() {
            return div().child(self.note(
                "Turn on Tailscale HTTPS sharing above, then pair a phone signed in to the same tailnet.",
                p.muted,
            ));
        }
        if !remote.can_manage_tokens {
            return div().child(self.note(
                "Only the machine that owns this hub can create pairing links.",
                p.muted,
            ));
        }
        let scope = self.remote.scope;
        let operator = scope == "operator";
        let description = SCOPES
            .iter()
            .find(|(id, ..)| *id == scope)
            .map(|(.., text)| *text)
            .unwrap_or_default();
        let code = self.remote_code(scope);
        if let Some(code) = &code {
            self.arm_pairing_expiry(code, cx);
        }
        let url = code.as_ref().and_then(|code| remote.phone_url(code));
        let picker = self.segmented(
            "pairing-scope",
            SCOPES
                .iter()
                .map(|(id, label, _)| (*id, (*label).to_owned()))
                .collect(),
            scope,
            |this, scope, _, cx: &mut Context<Self>| {
                this.remote.scope = scope;
                this.remote.confirm_operator = false;
                cx.notify();
            },
            cx,
        );
        let create = move |this: &mut Self, cx: &mut Context<Self>| {
            let action = RemoteAction::Pair {
                scope: scope.to_owned(),
                drives_full_access: scope == "triage" && this.remote.drives_full_access,
            };
            this.remote_action(action, cx)
        };
        let pairing = match (url, code) {
            (Some(url), Some(code)) => {
                let copy = url.clone();
                let expires = local_date(&code.expires, "%H:%M");
                div()
                    .flex()
                    .gap_4()
                    .items_start()
                    .child(qr_code(&url).debug_selector(|| "pairing-qr".into()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(self.note(
                                "Scan with your phone's camera. On iPhone, add Workspacer to the Home Screen first, then open it from there and paste a fresh link (Copy link): the installed app keeps its own sign-in.",
                                p.muted,
                            ))
                            .child(self.note(
                                format!("Works once, until {expires}. The phone stays paired for 30 days after its last use."),
                                p.muted,
                            ))
                            .child(
                                div()
                                    .p_2()
                                    .rounded(px(p.control_radius))
                                    .bg(rgb(p.base))
                                    .font_family(self.fonts.resolved(&self.settings.code_font, "JetBrains Mono", cx))
                                    .text_size(px(scale::CAPTION))
                                    .text_color(rgb(p.muted))
                                    .overflow_hidden()
                                    .child(url),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap_2()
                                    .child(
                                        self.quiet_button("pairing-copy", "Copy link", IconName::Copy, true)
                                            .on_click(move |_, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                                            }),
                                    )
                                    .child(
                                        self.quiet_button("pairing-new", "New link", IconName::Redo, !busy)
                                            .debug_selector(|| "pairing-new".into())
                                            .when(!busy, |d| {
                                                d.on_click(cx.listener(move |this, _, _, cx| create(this, cx)))
                                            }),
                                    ),
                            ),
                    )
            }
            _ if operator && self.remote.confirm_operator => div()
                .p_3()
                .rounded(px(p.control_radius))
                .bg(rgb(p.base))
                .flex()
                .flex_col()
                .gap_2()
                .child(chrome::notice_line(
                    "Full control lets whoever pairs start sessions, open terminals and run commands on this computer. Choose it only for your own devices.",
                    chrome::Tone::Warning,
                    p,
                ))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            self.danger_button("pairing-create-operator", "Create full-control link", !busy)
                                .debug_selector(|| "pairing-create-operator".into())
                                .when(!busy, |d| {
                                    d.on_click(cx.listener(move |this, _, _, cx| create(this, cx)))
                                }),
                        )
                        .child(self.button("pairing-cancel-operator", "Cancel", true).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.remote.confirm_operator = false;
                                cx.notify();
                            }),
                        )),
                ),
            _ => div().child(
                self.primary_button(
                    "pairing-create",
                    if busy {
                        "Creating…"
                    } else {
                        "Create pairing link"
                    },
                    !busy,
                )
                .debug_selector(|| "pairing-create".into())
                .when(!busy, |d| {
                    d.on_click(cx.listener(move |this, _, _, cx| {
                        if operator {
                            // Full control is never one click away.
                            this.remote.confirm_operator = true;
                            cx.notify();
                        } else {
                            create(this, cx)
                        }
                    }))
                }),
            ),
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(picker)
            .child(self.note(description, if operator { p.warning } else { p.muted }))
            .when(scope == "triage", |d| {
                d.child(self.render_full_access_switch(busy, cx))
            })
            .child(pairing)
    }

    /// What the owner may let this one device decide, each off until they turn
    /// it on here.
    fn render_device_rights(
        &self,
        ix: usize,
        pairing: &wks_native::topology::remote::Pairing,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> Vec<Div> {
        let mut rights = Vec::new();
        if pairing.may_approve_tickets {
            rights.push(self.render_device_right(
                ("pairing-tickets", ix),
                pairing,
                pairing.approves_tickets,
                busy,
                "Can approve ticket changes",
                "Whoever holds this device can approve or reject what agents want to change in your issue tracker, as you.",
                |id, enabled| RemoteAction::TicketApprovals { id, enabled },
                cx,
            ));
        }
        if pairing.may_decide_sites {
            rights.push(self.render_device_right(
                ("pairing-sites", ix),
                pairing,
                pairing.decides_sites,
                busy,
                "Can allow sites for agents",
                "Whoever holds this device can let an agent’s browser open a site it asks for, until that browser closes. Always allowing a site stays here.",
                |id, enabled| RemoteAction::SiteApprovals { id, enabled },
                cx,
            ));
        }
        rights
    }

    #[allow(clippy::too_many_arguments)]
    fn render_device_right(
        &self,
        (name, ix): (&'static str, usize),
        pairing: &wks_native::topology::remote::Pairing,
        on: bool,
        busy: bool,
        label: &'static str,
        about: &'static str,
        action: fn(String, bool) -> RemoteAction,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let id = pairing.id.clone();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .debug_selector(move || format!("{name}-{ix}"))
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(Switch::new((name, ix)).checked(on).disabled(busy).on_click(
                        cx.listener(move |this, enabled: &bool, _, cx| {
                            this.remote_action(action(id.clone(), *enabled), cx)
                        }),
                    ))
                    .child(div().text_size(px(scale::META)).child(label)),
            )
            .when(on, |d| d.child(self.note(about, p.muted)))
    }

    /// Whether the next Triage phone may message agents that run without
    /// asking for permission: off unless the owner says so for this one.
    fn render_full_access_switch(&self, busy: bool, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let on = self.remote.drives_full_access;
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .debug_selector(|| "pairing-full-access".into())
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        Switch::new("pairing-full-access")
                            .checked(on)
                            .disabled(busy)
                            .on_click(cx.listener(|this, on: &bool, _, cx| {
                                this.remote.drives_full_access = *on;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .text_size(px(scale::META))
                            .child("Can message agents that don't ask for permission"),
                    ),
            )
            .child(if on {
                self.note(
                    "Whoever holds this phone can have those agents, Juno included, change files and run commands on this computer without anyone being asked.",
                    p.warning,
                )
            } else {
                self.note(
                    "Messages from this phone to agents with full access, Juno included, are refused.",
                    p.muted,
                )
            })
    }

    /// Paired devices and old long-lived links, each revocable.
    pub(in crate::ui) fn render_paired_devices(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let busy = self.remote_busy();
        let pairings = self
            .remote_state()
            .filter(|remote| remote.can_manage_tokens)
            .map(|remote| remote.pairings)
            .unwrap_or_default();
        if pairings.is_empty() {
            return div().child(self.note("No paired devices yet.", p.muted));
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .children(pairings.into_iter().enumerate().map(|(ix, pairing)| {
                let confirming = self.remote.confirm_revoke.as_deref() == Some(&pairing.id);
                let id = pairing.id.clone();
                let kind = if pairing.device {
                    "Paired device"
                } else {
                    "Old link: the credential is in the URL"
                };
                let detail = match (
                    local_date(&pairing.created, "%b %-d, %Y"),
                    local_date(&pairing.expires, "%b %-d, %Y"),
                ) {
                    // The hub's name for it says when it was paired.
                    (_, expires) if !expires.is_empty() && !pairing.name.is_empty() => {
                        format!("{kind} · until {expires} unless used")
                    }
                    (created, expires) if !expires.is_empty() => {
                        format!("{kind} · since {created} · until {expires} unless used")
                    }
                    (created, _) if !created.is_empty() => format!("{kind} · created {created}"),
                    _ => kind.to_owned(),
                };
                let detail = if pairing.drives_full_access {
                    format!("{detail} · can message agents that don't ask for permission")
                } else {
                    detail
                };
                let approvals = self.render_device_rights(ix, &pairing, busy, cx);
                div().flex().flex_col().gap_1().child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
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
                                    .child(match pairing.name.as_str() {
                                        "" => scope_label(&pairing.scope).to_owned(),
                                        name => {
                                            format!("{name} · {}", scope_label(&pairing.scope))
                                        }
                                    }),
                            )
                            .child(self.note(
                                detail,
                                if pairing.device { p.muted } else { p.warning },
                            )),
                    )
                    .child(
                        self.button(
                            format!("pairing-revoke-{ix}"),
                            if confirming {
                                "Confirm revoke"
                            } else {
                                "Revoke"
                            },
                            !busy,
                        )
                        .debug_selector(move || format!("pairing-revoke-{ix}"))
                        .when(confirming, |d| d.text_color(rgb(p.warning)))
                        .when(!busy, |d| {
                            d.on_click(cx.listener(move |this, _, _, cx| {
                                if this.remote.confirm_revoke.as_deref() == Some(&id) {
                                    this.remote_action(RemoteAction::Revoke(id.clone()), cx);
                                } else {
                                    this.remote.confirm_revoke = Some(id.clone());
                                    cx.notify();
                                }
                            }))
                        }),
                    )
                ).children(approvals)
            }))
            .child(self.note(
                "Revoking disconnects that device immediately. Revoking an old link also signs out every device paired through it.",
                p.disabled,
            ))
    }
}

/// Black modules on a white quiet zone so it scans in every theme.
fn qr_code(text: &str) -> Div {
    let Some(rows) = wks_native::topology::remote::qr_modules(text) else {
        return div();
    };
    let module = px((176. / rows.len() as f32).floor().max(2.));
    div()
        .flex_shrink_0()
        .p_3()
        .rounded(px(radius::BADGE))
        .bg(rgb(0xffffff))
        .flex()
        .flex_col()
        .children(rows.into_iter().map(move |row| {
            div().flex().children(
                row.into_iter()
                    .map(move |dark| div().size(module).when(dark, |d| d.bg(rgb(0x000000)))),
            )
        }))
}
