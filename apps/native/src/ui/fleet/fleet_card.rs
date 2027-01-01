//! Fleet and supervisor wakes as cards, following desktop `FleetMessageCard`
//! and the mobile `fleetCardHtml`. A wake arrives as a plain user turn, so
//! without this it reads as a giant "You" bubble with raw session IDs. The
//! card names the worker(s) instead of the user, shows each one's live state,
//! and keeps the delivered text one disclosure away.
use super::*;
use gpui_component::tooltip::Tooltip;
use wks_native::conversation::presentation::{
    Fleet, FleetEnding, FleetEntry, FleetKind, LimitReset, UsageLimit, fleet_ending,
};
use wks_native::kernel::Provider;

/// How a session ended, as a wake or a watch says it.
fn ending(words: &str, p: Palette) -> Option<(&'static str, u32)> {
    Some(match fleet_ending(words)? {
        FleetEnding::ByUser => ("Stopped by you", p.muted),
        FleetEnding::Process => ("Process ended", p.error),
        FleetEnding::Interrupted => ("Interrupted", p.warning),
    })
}

/// The moment a watch was asked for (`notify_when` with `on`), said as the
/// hub words it. None when a number was crossed.
fn watched_moment(entry: &FleetEntry, p: Palette) -> Option<(&'static str, u32)> {
    let crossed = entry.crossed.as_deref()?;
    if crossed.starts_with("finished its turn") {
        Some(("Finished", p.success))
    } else if crossed.starts_with("failed: ") {
        Some(("Failed", p.error))
    } else if crossed.starts_with("waiting for ") {
        Some(("Waiting", p.warning))
    } else if crossed.starts_with("ended;") || crossed.starts_with("gone from the hub;") {
        Some(("Ended", p.muted))
    } else {
        ending(crossed, p)
    }
}

/// The card's face: a watch that reports a moment is no crossed threshold.
fn card_face(fleet: &Fleet, p: Palette) -> (&'static str, Icon, u32) {
    let moments = || fleet.entries.iter().map(|e| watched_moment(e, p));
    if fleet.kind != FleetKind::Threshold
        || fleet.entries.is_empty()
        || moments().any(|moment| moment.is_none())
    {
        return kind_face(fleet.kind, p);
    }
    let saw = |wanted| moments().flatten().any(|(_, tone)| tone == wanted);
    let (icon, tone) = if saw(p.error) {
        (IconName::CircleX, p.error)
    } else if saw(p.warning) {
        (IconName::TriangleAlert, p.warning)
    } else if saw(p.success) {
        (IconName::CircleCheck, p.success)
    } else {
        (IconName::Info, p.muted)
    };
    ("Fleet · watched agent", Icon::new(icon), tone)
}

/// How the card reads at a glance: overline, icon and tone.
fn kind_face(kind: FleetKind, p: Palette) -> (&'static str, Icon, u32) {
    let lucide = |path: &'static str| Icon::empty().path(path);
    match kind {
        FleetKind::Finished => (
            "Fleet · worker finished",
            Icon::new(IconName::CircleCheck),
            p.success,
        ),
        FleetKind::Failed => (
            "Fleet · worker failed",
            Icon::new(IconName::CircleX),
            p.error,
        ),
        FleetKind::Ended => (
            "Fleet · worker ended",
            Icon::new(IconName::TriangleAlert),
            p.warning,
        ),
        FleetKind::Escalated => (
            "Fleet · worker escalated",
            Icon::new(IconName::TriangleAlert),
            p.warning,
        ),
        FleetKind::CatchUp => ("Fleet · catch-up", Icon::new(IconName::Inbox), p.success),
        FleetKind::Blocked => (
            "Supervisor · decision needed",
            Icon::new(IconName::TriangleAlert),
            p.warning,
        ),
        FleetKind::Threshold => (
            "Fleet · threshold crossed",
            Icon::new(IconName::TriangleAlert),
            p.warning,
        ),
        // Not a completion: accent and a megaphone, never the success check.
        FleetKind::Progress => (
            "Fleet · progress update",
            lucide("lucide/megaphone.svg"),
            p.accent,
        ),
        FleetKind::Report => (
            "Fleet · agent reports",
            Icon::new(IconName::Inbox),
            p.accent,
        ),
    }
}

/// One entry's state, preferring what the session shows now over what the
/// wake said then: an approval that was granted reads "Resolved".
pub(in crate::ui) fn entry_status(
    kind: FleetKind,
    entry: &FleetEntry,
    live: Option<&Session>,
    p: Palette,
) -> (&'static str, u32) {
    if entry.stopped {
        return ("Stopped", p.error);
    }
    if entry.failed.is_some() {
        return ("Failed", p.error);
    }
    if let Some(ended) = entry.ended.as_deref().and_then(|words| ending(words, p)) {
        return ended;
    }
    if entry.running.is_some() {
        return ("Children still running", p.accent);
    }
    match entry.blocked_on.as_deref() {
        Some("approval") => {
            return match live {
                Some(s) if s.approval.is_some() => ("Needs approval", p.warning),
                Some(_) => ("Resolved", p.success),
                None => ("Approval requested", p.muted),
            };
        }
        Some(_) => {
            return match live {
                Some(s) if s.questions.is_some() => ("Has a question", p.busy),
                Some(_) => ("Answered", p.success),
                None => ("Question asked", p.muted),
            };
        }
        None => {}
    }
    if entry.needs_decision {
        return ("Needs a decision", p.warning);
    }
    match kind {
        FleetKind::Finished | FleetKind::CatchUp => ("Finished", p.success),
        FleetKind::Failed => ("Failed", p.error),
        FleetKind::Ended => ("Ended", p.warning),
        FleetKind::Escalated => ("Escalated", p.warning),
        FleetKind::Blocked => ("Blocked", p.warning),
        FleetKind::Threshold => {
            watched_moment(entry, p).unwrap_or(("Threshold crossed", p.warning))
        }
        FleetKind::Progress => ("Still running", p.accent),
        // One that only sends a note goes on working.
        FleetKind::Report if entry.note.is_some() => ("Reported", p.accent),
        FleetKind::Report => ("Finished", p.success),
    }
}

/// A tinted pill: the one strong mark per entry.
fn status_badge(label: impl Into<SharedString>, tone: u32) -> Div {
    div()
        .flex_shrink_0()
        .px_2()
        .py(px(1.))
        .rounded_full()
        .bg(gpui::Hsla::from(rgb(tone)).opacity(0.14))
        .text_color(rgb(tone))
        .text_size(px(scale::CAPTION))
        .font_weight(FontWeight::SEMIBOLD)
        .child(label.into())
}

/// The longest reset phrase the header badge carries; a longer one ("Resets
/// in 4 days 2 hours 3 minutes") reads as a line under the title instead.
const RESET_BADGE_CHARS: usize = 24;
/// The limit card's `pl_4` header inset, icon and gap: where its title starts.
const LIMIT_TEXT_INSET: f32 = 16. + icon_size::LG + 8.;

/// Provider mark (20px) plus the row's gap, so details align with the name.
const DETAIL_INDENT: f32 = 28.;
/// A disclosure's own border and padding, so its chevron aligns with text.
const DISCLOSURE_INSET: f32 = 6.;

/// "Structured result — Builder (session:abc):" → "Structured result · Builder".
fn report_title(title: &str) -> String {
    let title = title.trim_end_matches(':');
    let title = title.rfind(" (session:").map_or(title, |at| &title[..at]);
    title.replacen(" — ", " · ", 1)
}

fn short_id(id: &str) -> String {
    if id.chars().count() > 10 {
        format!("{}…", id.chars().take(8).collect::<String>())
    } else {
        id.to_owned()
    }
}

/// The frame of a card for something that is not the user or the agent
/// speaking: a wake, a link update, a usage limit.
pub(super) fn event_shell(selector: &'static str, tone: u32, p: Palette) -> Div {
    chrome::chat_card(p)
        .debug_selector(move || selector.into())
        .relative()
        // Tone rail, as the desktop Surface's: the kind before any words.
        // Inset and rounded, because clipping is rectangular and a flush
        // bar would poke past the card's rounded corners.
        .child(
            div()
                .absolute()
                .left(px(5.))
                .top(px(10.))
                .bottom(px(10.))
                .w(px(3.))
                .rounded_full()
                .bg(rgb(tone)),
        )
}

/// What heads an event card: whose event, about what, and its one mark.
pub(super) struct EventHeader<'a> {
    pub key: &'a str,
    /// The card's debug selector; its parts are "<selector>-title" and so on.
    pub selector: &'static str,
    pub icon: Icon,
    pub tone: u32,
    pub overline: &'a str,
    pub title: String,
    pub badge: Option<(SharedString, u32)>,
    pub copy_label: &'static str,
    pub copy: String,
}

impl Workspace {
    /// An event card's header row; `action` sits before its Copy button.
    pub(super) fn event_header(
        &self,
        header: EventHeader<'_>,
        action: Option<Stateful<Div>>,
    ) -> Div {
        let p = self.palette();
        let EventHeader { selector, copy, .. } = header;
        div()
            .debug_selector(move || format!("{selector}-header"))
            .pl_4()
            .pr_3()
            .pt_2()
            .pb_1()
            .flex()
            .items_center()
            .gap_2()
            .child(
                header
                    .icon
                    .size(px(icon_size::LG))
                    .text_color(rgb(header.tone))
                    .flex_shrink_0(),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(chrome::scale::OVERLINE))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.muted))
                            .child(header.overline.to_uppercase()),
                    )
                    .child(
                        div()
                            .debug_selector(move || format!("{selector}-title"))
                            .truncate()
                            .text_size(px(scale::LABEL))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(p.text))
                            .child(header.title),
                    ),
            )
            // Before the badge: hidden, it must not hold the badge off the edge.
            .child(
                self.message_icon_button(
                    SharedString::from(format!("copy-{}", header.key)),
                    header.copy_label,
                    IconName::Copy,
                )
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                }),
            )
            .when_some(header.badge, |d, (label, tone)| {
                d.child(
                    status_badge(label, tone).debug_selector(move || format!("{selector}-status")),
                )
            })
            .children(action)
    }

    /// The card title: the worker's own name, or how many there are. The
    /// session's current label wins over the one frozen into the wake.
    pub(in crate::ui) fn fleet_title(&self, fleet: &Fleet) -> String {
        match fleet.entries.as_slice() {
            [entry] => self
                .view
                .sessions
                .roster
                .iter()
                .find(|s| s.id == entry.session_id)
                .map(|s| self.session_title(s))
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| entry.label.clone()),
            entries => format!("{} sessions", entries.len()),
        }
    }

    /// Opening is offered only for this conversation's own workers (or an
    /// agent with no recorded parent), and rechecked at click time.
    fn fleet_openable(&self, owner: &str, id: &str) -> bool {
        self.view.shell.connected
            && self.view.sessions.roster.iter().any(|s| {
                s.id == id && (s.parent_session_id.is_empty() || s.parent_session_id == owner)
            })
    }

    pub(in crate::ui) fn render_fleet_card(
        &mut self,
        key: &str,
        fleet: Fleet,
        copy: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let owner = self.view.sessions.selected.clone().unwrap_or_default();
        let (overline, icon, tone) = card_face(&fleet, p);
        let single = fleet.entries.len() == 1;
        let lookup = |id: &str| {
            self.view
                .sessions
                .roster
                .iter()
                .find(|s| s.id == id)
                .cloned()
        };
        let header_status = single.then(|| {
            let entry = &fleet.entries[0];
            let (label, tone) =
                entry_status(fleet.kind, entry, lookup(&entry.session_id).as_ref(), p);
            (label.into(), tone)
        });
        let title = self.fleet_title(&fleet);
        let mut card = event_shell("fleet-card", tone, p).child(self.event_header(
            EventHeader {
                key,
                selector: "fleet-card",
                icon,
                tone,
                overline,
                title,
                badge: header_status,
                copy_label: "Copy wake",
                copy,
            },
            None,
        ));
        for (index, entry) in fleet.entries.iter().enumerate() {
            let live = lookup(&entry.session_id);
            let (status, status_tone) = entry_status(fleet.kind, entry, live.as_ref(), p);
            let openable = self.fleet_openable(owner.as_str(), &entry.session_id);
            // No live row: an unknown provider, drawn with the generic mark.
            let provider = live
                .as_ref()
                .map_or_else(|| Provider::from(""), |s| s.provider.clone());
            let model = live
                .as_ref()
                .map(Session::display_model)
                .unwrap_or_default();
            let name = live
                .as_ref()
                .map(|s| self.session_title(s))
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| entry.label.clone());
            let id = entry.session_id.clone();
            let cwd = entry.cwd.clone().filter(|c| c != "?");
            let reply = format!("Re: session:{id} ({}) — ", entry.label);
            let id_tooltip = if live.is_some() {
                format!("session:{id}")
            } else {
                format!("session:{id} · no longer in this workspace")
            };
            let mut row = div()
                .debug_selector(move || format!("fleet-entry-{index}"))
                .pl_4()
                .pr_2()
                .py_2()
                .when(!single || index > 0, |d| {
                    d.border_t_1().border_color(rgb(p.border))
                })
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(chrome::provider_mark(&provider, 20., p))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .when(!single, |d| {
                                    d.child(
                                        div()
                                            .truncate()
                                            .text_size(px(scale::BODY))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(p.text))
                                            .child(name),
                                    )
                                })
                                // Quiet metadata: model, folder and a short,
                                // hoverable ID — never the raw UUID in prose.
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .min_w_0()
                                        .text_size(px(scale::CAPTION))
                                        .text_color(rgb(p.muted))
                                        .when(!model.is_empty(), |d| {
                                            d.child(div().flex_shrink_0().child(model))
                                                .child(div().text_color(rgb(p.disabled)).child("·"))
                                        })
                                        .when_some(cwd.clone(), |d, cwd| {
                                            d.child(
                                                div()
                                                    .min_w_0()
                                                    .truncate()
                                                    .child(chrome::project_label(&cwd).to_owned()),
                                            )
                                            .child(div().text_color(rgb(p.disabled)).child("·"))
                                        })
                                        .child(
                                            div()
                                                .id(SharedString::from(format!("{key}-id-{index}")))
                                                .debug_selector(move || {
                                                    format!("fleet-entry-id-{index}")
                                                })
                                                .flex_shrink_0()
                                                .font_family(super::mono_font())
                                                .text_color(rgb(p.disabled))
                                                .child(short_id(&id))
                                                .tooltip(move |window, cx| {
                                                    Tooltip::new(id_tooltip.clone())
                                                        .build(window, cx)
                                                }),
                                        ),
                                ),
                        )
                        .when(!single, |d| {
                            d.child(
                                status_badge(status, status_tone)
                                    .debug_selector(move || format!("fleet-entry-status-{index}")),
                            )
                        })
                        .child(
                            self.icon_button(
                                SharedString::from(format!("{key}-open-{id}")),
                                if openable {
                                    "Open session"
                                } else {
                                    "Not an available worker of this conversation"
                                },
                                IconName::ArrowRight,
                                openable,
                            )
                            .debug_selector(move || format!("fleet-entry-open-{index}"))
                            .when(openable, |d| {
                                let owner = owner.clone();
                                let id = id.clone();
                                d.on_click(cx.listener(move |this, _, window, cx| {
                                    if this.view.selected_id() == Some(owner.as_str())
                                        && this.fleet_openable(owner.as_str(), &id)
                                    {
                                        this.go_to_session(id.as_str().into(), window, cx);
                                    }
                                }))
                            }),
                        )
                        .child(
                            interactive_reply(self, key, &entry.session_id, index, p).on_click(
                                cx.listener(move |this, _, window, cx| {
                                    this.prefill(&reply, window, cx)
                                }),
                            ),
                        ),
                );
            // Details line up with the worker's name, past its provider mark.
            let mut details = div().ml(px(DETAIL_INDENT)).flex().flex_col().gap_1();
            if let Some(failed) = &entry.failed {
                details = details.child(
                    div()
                        .text_size(px(scale::META))
                        .text_color(rgb(p.error))
                        .child(failed.clone()),
                );
            }
            if let Some(ended) = &entry.ended {
                details = details.child(
                    div()
                        .text_size(px(scale::META))
                        .text_color(rgb(p.muted))
                        .child(ended.clone()),
                );
            }
            if let Some(crossed) = &entry.crossed {
                let tone = watched_moment(entry, p).map_or(p.warning, |_| p.muted);
                details = details.child(
                    div()
                        .text_size(px(scale::META))
                        .text_color(rgb(tone))
                        .child(crossed.clone()),
                );
            }
            // A still-running worker's own words are shown open.
            if let Some(note) = &entry.note {
                details = details.child(
                    div()
                        .pl_2()
                        .border_l_2()
                        .border_color(rgb(p.accent))
                        .text_size(px(scale::BODY))
                        .text_color(rgb(p.prose))
                        .child(note.clone()),
                );
            }
            if let Some(last) = &entry.last_reply {
                let open_key = format!("{key}-reply-{index}");
                let open = self.chat.open.get(&open_key).copied().unwrap_or(false);
                details =
                    details.child(div().ml(px(-DISCLOSURE_INSET)).child(self.fleet_disclosure(
                        open_key,
                        "Last reply",
                        open,
                        cx,
                    )));
                if open {
                    details = details.child(
                        div()
                            .pl_2()
                            .border_l_2()
                            .border_color(rgb(p.border))
                            .text_size(px(scale::BODY))
                            .text_color(rgb(p.prose))
                            .child(last.clone()),
                    );
                }
            }
            row = row.child(details);
            card = card.child(row);
        }
        if !fleet.reports.is_empty() {
            let mut reports = div().pl_4().pr_3().pb_2().flex().flex_col().gap_2();
            for (i, (title, report)) in fleet.reports.iter().enumerate() {
                let report_key = format!("{key}-report-{i}");
                reports = reports.child(if title.starts_with("Structured result") {
                    self.render_result(&report_key, &report_title(title), report, window, cx)
                        .into_any_element()
                } else {
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_size(px(scale::CAPTION))
                                .text_color(rgb(p.muted))
                                .child(report_title(title)),
                        )
                        .child(self.render_raw(&report_key, report, window, cx))
                        .into_any_element()
                });
            }
            card = card.child(reports);
        }
        // The delivered text stays one quiet disclosure away: it is what the
        // agent read, and the identity of record.
        let original = format!("{key}-original");
        let expanded = self.chat.open.get(&original).copied().unwrap_or(false);
        card = card.child(div().pl_4().pr_2().pb_2().child(self.fleet_disclosure(
            original.clone(),
            "Original wake",
            expanded,
            cx,
        )));
        if expanded {
            card = card.child(div().pl_4().pr_2().pb_2().child(self.render_raw(
                &original,
                &fleet.text,
                window,
                cx,
            )));
        }
        card
    }

    /// A small chevron toggle that keeps the reader's place, like tool cards.
    pub(super) fn fleet_disclosure(
        &self,
        key: String,
        label: &'static str,
        open: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = self.palette();
        chrome::interactive_control(
            div().id(SharedString::from(format!("toggle-{key}"))),
            p,
            true,
        )
        .debug_selector(move || format!("fleet-toggle-{label}"))
        .flex()
        .items_center()
        .gap_1()
        .px_1()
        .rounded(px(p.control_radius))
        .text_size(px(scale::CAPTION))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(p.muted))
        .hover(move |s| s.text_color(rgb(p.text)))
        .child(
            Icon::new(if open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .size(px(12.)),
        )
        .child(label)
        .on_click(cx.listener(move |this, _, _, cx| this.toggle_open(key.clone(), false, cx)))
    }
}

/// The Reply affordance: Lucide's reply arrow, as desktop's icon-only button.
fn interactive_reply(
    ws: &Workspace,
    key: &str,
    session: &str,
    index: usize,
    p: Palette,
) -> Stateful<Div> {
    chrome::interactive_control(
        div().id(SharedString::from(format!("{key}-reply-{session}"))),
        p,
        true,
    )
    .debug_selector(move || format!("fleet-entry-reply-{index}"))
    .size(px(28.))
    .rounded_full()
    .flex()
    .items_center()
    .justify_center()
    .flex_shrink_0()
    .text_color(rgb(p.muted))
    .hover_text_style(move |s| s.bg(rgb(p.selected)).text_color(rgb(p.text)))
    .tooltip(|window, cx| Tooltip::new("Reply to this session").build(window, cx))
    .child(
        gpui::svg()
            .path("lucide/reply.svg")
            .size(px(icon_size::MD))
            .text_color(rgb(if ws.view.shell.connected {
                p.muted
            } else {
                p.disabled
            })),
    )
}

impl Workspace {
    /// Claude saying it has no login, with a button that opens the session's
    /// own profile's sign-in window (the one Settings uses).
    pub(in crate::ui) fn render_signed_out_card(
        &self,
        key: &str,
        copy: String,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let session = self.selected_session();
        let id = session
            .and_then(|s| s.status.profile_id.clone())
            .unwrap_or_else(|| "default".into());
        let name = self
            .extras
            .profiles
            .profiles
            .as_ref()
            .and_then(|list| list.get(&id))
            .map_or_else(|| "Claude".to_owned(), |profile| profile.name.clone());
        // The sign-in terminal runs on the connected server only.
        let here = session
            .is_some_and(|s| wks_native::topology::federation::host_of(s.id.as_str()).is_none());
        let action = (here && self.sign_in_available()).then(|| {
            self.button(
                SharedString::from(format!("sign-in-{key}")),
                "Sign in",
                true,
            )
            .debug_selector(|| "signed-out-sign-in".into())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_sign_in_terminal(&id, &name, window, cx)
            }))
        });
        event_shell("signed-out-card", p.warning, p)
            .child(self.event_header(
                EventHeader {
                    key,
                    selector: "signed-out-card",
                    icon: Icon::empty().path("lucide/user-round.svg"),
                    tone: p.warning,
                    overline: "Claude",
                    title: "Signed out".into(),
                    badge: None,
                    copy_label: "Copy message",
                    copy,
                },
                action,
            ))
            .child(
                div()
                    .pl(px(LIMIT_TEXT_INSET))
                    .pr_3()
                    .pb_2()
                    .text_size(px(scale::META))
                    .text_color(rgb(p.muted))
                    .child("Sign in, then send your message again."),
            )
    }

    /// A provider's "you've hit your limit" reply as a card in the fleet
    /// cards' shape: warning rail, what ran out, and when it comes back.
    pub(in crate::ui) fn render_usage_limit_card(
        &self,
        key: &str,
        limit: UsageLimit,
        own: bool,
        copy: String,
    ) -> Div {
        let p = self.palette();
        let tone = p.warning;
        let provider = self
            .selected_session()
            .filter(|_| own)
            .map(|s| s.provider.label().to_owned());
        let overline = match provider {
            Some(provider) => format!("{provider} · usage limit"),
            None => "Usage limit".into(),
        };
        let reset = limit.reset.as_ref().map(|reset| match reset {
            LimitReset::At(at) => {
                let now = wks_native::conversation::timing::now_ms() / 1000;
                if *at > now {
                    format!(
                        "Resets in {}",
                        wks_native::usage::accounts::resets_in(*at, now)
                    )
                } else {
                    "Limit has reset".into()
                }
            }
            LimitReset::Text(text) => format!("Resets {text}"),
        });
        let (badge, reset_line) = match reset {
            Some(r) if r.chars().count() <= RESET_BADGE_CHARS => (r, None),
            Some(r) => ("Paused".into(), Some(r)),
            None => ("Paused".into(), None),
        };
        let mut card = event_shell("usage-limit-card", tone, p).child(
            div()
                .pl_4()
                .pr_3()
                .pt_2()
                .pb_2()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    Icon::empty()
                        .path("lucide/hourglass.svg")
                        .size(px(icon_size::LG))
                        .text_color(rgb(tone))
                        .flex_shrink_0(),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(px(chrome::scale::OVERLINE))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.muted))
                                .child(overline.to_uppercase()),
                        )
                        .child(
                            div()
                                .debug_selector(|| "usage-limit-title".into())
                                .truncate()
                                .text_size(px(scale::LABEL))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(p.text))
                                .child(limit.title()),
                        ),
                )
                .child(
                    self.message_icon_button(
                        SharedString::from(format!("copy-{key}")),
                        "Copy message",
                        IconName::Copy,
                    )
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                    }),
                )
                .child(status_badge(badge, tone).debug_selector(|| "usage-limit-reset".into())),
        );
        let lines: Vec<(String, u32)> = reset_line
            .map(|r| (r, p.text))
            .into_iter()
            .chain(limit.detail.map(|d| (d, p.muted)))
            .collect();
        if !lines.is_empty() {
            card = card.child(
                div()
                    .debug_selector(|| "usage-limit-details".into())
                    // Under the title, past the rail inset and the icon.
                    .pl(px(LIMIT_TEXT_INSET))
                    .pr_3()
                    .pb_2()
                    .mt(px(-4.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_size(px(scale::META))
                    .children(
                        lines
                            .into_iter()
                            .map(|(line, color)| div().text_color(rgb(color)).child(line)),
                    ),
            );
        }
        card
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn report_titles_drop_the_raw_session_reference() {
        assert_eq!(
            super::report_title("Structured result — Session creation review (session:demo-0001):"),
            "Structured result · Session creation review"
        );
        assert_eq!(
            super::report_title("Worker escalation — A (b) (session:x)"),
            "Worker escalation · A (b)"
        );
    }
}
