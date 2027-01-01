//! The Hosts page: every machine's load, live agents and work queue, this
//! hub first and then its federation peers (`docs/host-work-queue.md`). The
//! owner cancels queued work here and tunes this hub's limits. The model,
//! parsing and live overlay live in `wks_native::topology::hosts`.
//!
//! While the page is open the controller watches `hosts.*` and `queue.*`
//! (see `Command::WatchHosts`) and the page re-reads every 10s as a
//! fallback for events a peer did not forward.
use super::*;
use crate::ui::fleet::jobs;
use crate::ui::kit::sparkline::sparkline;
use crate::ui::workspace::projects;
use gpui_component::tooltip::Tooltip;
use wks_native::conversation::timing::now_ms;
use wks_native::requests::ContextRequest;
use wks_native::requests::TopologyRequest;
use wks_native::requests::WorkspaceRequest;
use wks_native::topology::hosts::{
    self, Card, HostChoice, Item, Level, Point, QueueLimits, Resources, Snapshot, State, Support,
};
use wks_native::topology::requests::HostAction;

pub(in crate::ui) const HOSTS_DESCRIPTION: &str =
    "How busy each machine is, and the work waiting for it.";
const UNSUPPORTED_TITLE: &str = "Not supported by this hub";
const UNSUPPORTED: &str =
    "This hub predates the work queue. Update it to see host resources and queued work here.";
const UNAVAILABLE_TITLE: &str = "Couldn’t load hosts";
const UNAVAILABLE: &str = "The hub didn’t answer for its hosts. The request may have failed.";
const POLL: std::time::Duration = std::time::Duration::from_secs(10);
/// A machine whose newest reading is older than this says so.
const STALE_MS: i64 = 90_000;
const GRAPH: f32 = 44.;
/// How soon after it was queued an agent counts as started at once. One that
/// had to wait leaves the reader where they are.
const AT_ONCE: std::time::Duration = std::time::Duration::from_secs(15);

impl Workspace {
    /// Watch host and queue events, read now, and keep re-reading while
    /// the page stays open.
    pub(in crate::ui) fn open_hosts(&mut self, cx: &mut Context<Self>) {
        self.command(Command::WatchHosts(true), cx);
        self.request(TopologyRequest::Hosts, cx);
        // Project links are not polled: the matrix asks every peer, and
        // `projectLinks.changed` re-reads it.
        self.command(
            Command::Request(ContextRequest::Workspace(WorkspaceRequest::ProjectLinks)),
            cx,
        );
        if self.extras.hosts_poll.is_some() {
            return;
        }
        self.extras.hosts_poll = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL).await;
                let open = this
                    .update(cx, |this, cx| {
                        let open = this.screen == Screen::Hosts && !this.new_session;
                        if !open {
                            this.extras.hosts_poll = None;
                            this.command(Command::WatchHosts(false), cx);
                        } else if this.view.shell.connected
                            && !this.view.topology.hosts.is_loading()
                        {
                            // Not `request`: that clears the page's notice
                            // (a launch's confirmation).
                            this.command(
                                Command::Request(ContextRequest::Topology(TopologyRequest::Hosts)),
                                cx,
                            );
                        }
                        open
                    })
                    .unwrap_or(false);
                if !open {
                    break;
                }
            }
        }));
    }

    /// The newest snapshot the hub returned, from a read or a write.
    pub(in crate::ui) fn host_snapshot(&self) -> Option<Snapshot> {
        self.view.topology.host_snapshot().cloned()
    }

    /// Where a launch could run, for the New Agent host picker: the latest
    /// `queue.targets` read, else the Hosts snapshot's. `None` when this hub
    /// has not answered one (older hubs), which hides the picker.
    pub(in crate::ui) fn launch_targets(&self) -> Option<hosts::Targets> {
        // A re-read, running or failed, leaves the last answer: the picker
        // neither blinks nor drops the chosen host.
        let read = self.view.topology.targets.ready().cloned();
        let read = read.or_else(|| self.extras.targets_last.as_deref().cloned());
        read.or_else(|| self.host_snapshot().and_then(|s| s.targets.ok()))
    }

    /// Settle the limits editor and a launch sent through the queue.
    pub(in crate::ui) fn sync_hosts(
        &mut self,
        next: &View,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A targets read for the form's local project preselects that
        // project's folder on the chosen peer, unless the user picked one.
        if !next.shell.connected {
            // The next connection may be to another hub.
            self.extras.targets_last = None;
            self.extras.targets_cwd = None;
        }
        let state = &next.topology.targets;
        if state.request.is_some() && !state.loading && state.number > self.extras.targets_seen {
            self.extras.targets_seen = state.number;
            if let (Some(TopologyRequest::QueueTargets { cwd, .. }), Some(answer), None) =
                (&state.request, &state.value, &state.error)
            {
                self.extras.targets_cwd = cwd.clone();
                self.extras.targets_last = Some(answer.clone());
            }
            if state.error.is_none()
                && !self.extras.launch_host_cwd_picked
                && let HostChoice::Peer(peer) = &self.extras.launch_host
                && let Some(TopologyRequest::QueueTargets { cwd: Some(cwd), .. }) = &state.request
                && !cwd.is_empty()
                && *cwd == self.projects.cwd
                && let Some(resolved) = state
                    .value
                    .as_deref()
                    .and_then(|t| t.find(peer).and_then(|t| t.resolved_cwd.clone()))
            {
                self.extras.launch_host_cwd = resolved;
            }
        }
        // "Link & use" landed: use the folder, and re-read the targets so
        // the peer reports it as linked.
        if let Some((after, peer, path)) = self.extras.link_use.clone()
            && let Some(state) = next.status("link-action")
            && !state.loading
            && state.number > after
        {
            self.extras.link_use = None;
            match state.error {
                Some(error) => self.spawn_error = error.to_owned(),
                None => {
                    if self.extras.launch_host == HostChoice::Peer(peer) {
                        self.extras.launch_host_cwd = path;
                        self.extras.launch_host_cwd_picked = true;
                    }
                    self.spawn_error.clear();
                    self.refresh_launch_targets(cx);
                }
            }
        }
        if self.extras.limits_sent
            && let Some(state) = next.topology.host_action.status()
            && !state.loading
            && state.number > self.extras.limits_after
            && matches!(
                state.request,
                TopologyRequest::HostAction(HostAction::SetConfig(_))
            )
        {
            self.extras.limits_sent = false;
            match state.error {
                Some(error) => self.extras.limits_error = error.to_owned(),
                None => {
                    self.extras.limits_open = false;
                    self.extras.limits_error.clear();
                }
            }
        }
        if self.extras.queue_sent
            && let Some(state) = Some(&next.topology.submit).filter(|s| s.request.is_some())
            && !state.loading
            && state.number > self.extras.queue_receipt
        {
            self.extras.queue_receipt = state.number;
            self.extras.queue_sent = false;
            match &state.error {
                Some(error) => self.spawn_error = error.clone(),
                None => {
                    let best = matches!(&state.request,
                        Some(TopologyRequest::QueueSubmit(params)) if params["host"] == "any");
                    let line = state
                        .value
                        .as_deref()
                        .map(|placed| hosts::submitted_line(&placed.host, &placed.item, best))
                        .unwrap_or_else(|| "Submitted to the queue.".into());
                    self.prompt
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    self.unsent_mut().attachments.remove(NEW_SESSION);
                    self.spawn_error.clear();
                    self.open_feature(Screen::Hosts, window, cx);
                    self.extras.notice = line;
                    self.extras.queue_follow = state
                        .value
                        .as_deref()
                        .map(|p| (p.host.clone(), p.item.id.clone(), std::time::Instant::now()));
                }
            }
        }
    }

    /// A launch through the queue opens its chat when it starts at once, as a
    /// direct one does, unless the reader has left the Hosts page meanwhile.
    pub(in crate::ui) fn follow_queued(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((host, item, since)) = &self.extras.queue_follow else {
            return;
        };
        if self.screen != Screen::Hosts
            || self.new_session
            || self.extras.limits_open
            || since.elapsed() > AT_ONCE
        {
            self.extras.queue_follow = None;
            return;
        }
        let topology = &self.view.topology;
        // This hub's own landing carries the hub's name, not a link's.
        let peer = topology.peers.links.contains_key(host).then_some(host);
        let key = peer.map_or(hosts::LOCAL, String::as_str);
        // Its start may be an event, or already in the page's own read.
        let listed = topology.host_snapshot().and_then(|snapshot| {
            let card = hosts::cards(snapshot, &topology.hosts_live)
                .into_iter()
                .find(|card| card.host == key)?;
            card.items.into_iter().find(|i| i.id == *item)
        });
        let live = || topology.hosts_live.items.get(key)?.get(item).cloned();
        let Some(id) = listed
            .or_else(live)
            .map(|item| item.session_id)
            .filter(|id| !id.is_empty())
        else {
            return;
        };
        let id = match peer {
            Some(host) => wks_native::topology::federation::qualify(host, &id),
            None => id.into(),
        };
        // Its row follows its start.
        if self.view.sessions.roster.iter().any(|s| s.id == id) {
            self.extras.queue_follow = None;
            self.extras.notice.clear();
            self.pick_session(id, false, window, cx);
        }
    }

    pub(in crate::ui) fn render_hosts(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let page = div().flex().flex_col().gap_3();
        let read_error = self.view.topology.hosts.failure().map(str::to_owned);
        let Some(snapshot) = self.host_snapshot() else {
            return page.child(match read_error {
                Some(error) => jobs::jobs_state(
                    IconName::TriangleAlert,
                    UNAVAILABLE_TITLE,
                    UNAVAILABLE,
                    p.warning,
                    p,
                )
                .debug_selector(|| "hosts-unavailable".into())
                .child(
                    div()
                        .max_w(px(420.))
                        .text_center()
                        .font_family(mono_font())
                        .text_size(px(chrome::scale::CAPTION))
                        .text_color(rgb(p.muted))
                        .child(error),
                ),
                None => div().py_2().child(chrome::notice_line(
                    "Loading hosts…",
                    chrome::Tone::Loading,
                    p,
                )),
            });
        };
        if snapshot.support() == Support::Unsupported {
            return page.child(
                jobs::jobs_state(IconName::Info, UNSUPPORTED_TITLE, UNSUPPORTED, p.muted, p)
                    .debug_selector(|| "hosts-unsupported".into()),
            );
        }
        // A failed cancel says why above the cards; a refused limits change
        // says so in the editor.
        let cancel_error = Some(&self.view.topology.host_action)
            .filter(|s| {
                matches!(
                    s.request,
                    Some(TopologyRequest::HostAction(HostAction::Cancel { .. }))
                )
            })
            .filter(|s| !s.loading)
            .and_then(|s| s.error.clone());
        let limits = snapshot.limits.as_ref().ok().cloned();
        let cards = hosts::cards(&snapshot, &self.view.topology.hosts_live);
        let mut page = page
            .when_some(read_error, |d, e| {
                d.child(chrome::notice_line(e, chrome::Tone::Error, p))
            })
            .when_some(cancel_error, |d, e| {
                d.child(
                    chrome::notice_line(e, chrome::Tone::Error, p)
                        .debug_selector(|| "hosts-cancel-error".into()),
                )
            });
        if let Some(fleet) = hosts::fleet(&cards) {
            let best = snapshot
                .targets
                .as_ref()
                .ok()
                .and_then(|t| t.best.as_ref())
                .and_then(|best| cards.iter().find(|c| c.host == *best));
            page = page.child(fleet_strip(&fleet, best, p));
        }
        for (ix, card) in cards.iter().enumerate() {
            page = page.child(self.render_host_card(ix, card, limits.as_ref(), cx));
        }
        if cards.len() == 1 {
            page = page.child(
                div()
                    .pt_1()
                    .text_size(px(chrome::scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child("No other machines yet. Machines you link to this one show here with their load and queues."),
            );
        }
        page.child(self.render_project_links(cx))
    }

    fn render_host_card(
        &self,
        ix: usize,
        card: &Card,
        limits: Option<&QueueLimits>,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let now = now_ms();
        let resources = card.resources.as_ref().filter(|_| !card.offline());
        let state_color = match resources.and_then(|r| r.gate.as_ref()) {
            Some(g) if g.open => p.success,
            Some(_) => p.warning,
            None => p.muted,
        };
        let state = match resources {
            Some(r) => r.state_label(),
            None if card.offline() => "Offline",
            None => "No reading yet",
        };
        let can_limit = self.view.shell.connected && limits.is_some();
        let title = div()
            .flex()
            .items_center()
            .gap_2()
            .min_w_0()
            .child(
                div()
                    .size(px(8.))
                    .rounded_full()
                    .flex_shrink_0()
                    .bg(rgb(state_color)),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(chrome::scale::HEADING))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(if card.offline() { p.muted } else { p.text }))
                    .child(card.name.clone()),
            )
            .children(badges(card).into_iter().map(|(ix_badge, text, why)| {
                pill(text.to_owned(), p.muted, p)
                    .id(SharedString::from(format!("host-badge-{ix}-{ix_badge}")))
                    .debug_selector(move || format!("host-{ix_badge}-{ix}"))
                    .tooltip(move |window, cx| Tooltip::new(why).build(window, cx))
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(chrome::scale::META))
                    .text_color(rgb(p.muted))
                    .when(card.offline(), |d| {
                        d.child("Its stats come back when it reconnects.")
                    }),
            )
            .child(
                pill(state.to_owned(), state_color, p)
                    .debug_selector(move || format!("host-state-{ix}")),
            )
            .when(card.local, |d| {
                d.child(
                    self.quiet_button("host-limits", "Limits", IconName::Settings2, can_limit)
                        .debug_selector(|| "host-limits".into())
                        // Its padding is for the pointer: the title row
                        // stays as tall, and as wide, as a peer's.
                        .my(px(-8.))
                        .mr(px(-8.))
                        .when(can_limit, |d| {
                            d.on_click(
                                cx.listener(|this, _, window, cx| this.toggle_limits(window, cx)),
                            )
                        }),
                )
            });
        let machine = resources.map(Resources::machine_line).unwrap_or_default();
        let header = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(title)
            .when(!machine.is_empty(), |d| {
                d.child(
                    div()
                        .debug_selector(move || format!("host-machine-{ix}"))
                        // Under the name, past the dot.
                        .pl(px(16.))
                        .text_size(px(chrome::scale::META))
                        .text_color(rgb(p.muted))
                        .child(machine),
                )
            });
        let mut body = chrome::card(p)
            .debug_selector(move || format!("host-card-{ix}"))
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(header);
        match resources {
            Some(r) => {
                let limits = limits.filter(|_| card.local);
                body = body
                    .children((r.holding() && !r.gate_reasons().is_empty()).then(|| {
                        let why: Vec<String> = r
                            .gate_reasons()
                            .iter()
                            .map(|r| hosts::readable(r))
                            .collect();
                        chrome::notice_line(
                            format!("New work waits here: {}.", why.join(", ")),
                            chrome::Tone::Warning,
                            p,
                        )
                        .debug_selector(move || format!("host-holding-{ix}"))
                    }))
                    .children(r.overload.as_ref().map(|_| {
                        chrome::notice_line(
                            format!("Overloaded: {}.", r.overload_line()),
                            chrome::Tone::Warning,
                            p,
                        )
                        .debug_selector(move || format!("host-overloaded-{ix}"))
                    }))
                    .child(stat_tiles(ix, r, &card.history, limits, p))
                    .child(facts(ix, r, now, p))
                    .children(self.render_host_agents(ix, &card.host, r, cx));
            }
            None if card.offline() => {}
            None => {
                body = body.child(
                    div()
                        .pl(px(16.))
                        .text_size(px(chrome::scale::META))
                        .text_color(rgb(p.muted))
                        .child("It has not reported its load."),
                );
            }
        }
        if card.local && self.extras.limits_open {
            body = body.child(self.render_limits(limits, cx));
        }
        // An offline machine cannot list its queue; that is not news.
        if !card.error.is_empty() && !card.offline() {
            body = body.child(chrome::notice_line(
                format!("Its queue could not be read: {}", card.error),
                chrome::Tone::Error,
                p,
            ));
        }
        if card.items.is_empty() {
            return body;
        }
        let mut list = div()
            .flex()
            .flex_col()
            .rounded(px(p.control_radius))
            .border_1()
            .border_color(rgb(p.border))
            .overflow_hidden();
        for (row, item) in card.items.iter().enumerate() {
            list = list.child(self.render_queue_row(ix, row, &card.host, item, now, cx));
        }
        body.child(
            div()
                .pt_1()
                .flex()
                .flex_col()
                .gap_2()
                .child(jobs::group_label("Queue", p.muted))
                .child(list),
        )
    }

    fn render_queue_row(
        &self,
        card: usize,
        row: usize,
        host: &str,
        item: &Item,
        now: i64,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let color = state_color(&item.state, p);
        let busy = self.view.topology.host_action.is_loading();
        let can_cancel = item.cancellable() && self.view.shell.connected && !busy;
        let note = item.note();
        let (id, host) = (item.id.clone(), host.to_owned());
        div()
            .debug_selector(move || format!("queue-row-{card}-{row}"))
            .when(row > 0, |d| d.border_t_1().border_color(rgb(p.border)))
            .px_3()
            .py_2()
            .flex()
            .items_center()
            .gap_3()
            .min_w_0()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(chrome::scale::META))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(item.title()),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(chrome::scale::CAPTION))
                                    .text_color(rgb(p.muted))
                                    .child(format!("{} · {}", item.tags(), item.when(now))),
                            ),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(mono_font())
                            .text_size(px(chrome::scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .child(item.what()),
                    )
                    .when(!note.is_empty(), |d| {
                        d.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(chrome::scale::CAPTION))
                                .text_color(rgb(if item.state == State::Failed {
                                    p.error
                                } else {
                                    p.muted
                                }))
                                .child(note),
                        )
                    }),
            )
            .child(pill(item.state.label().to_owned(), color, p))
            .when(item.cancellable(), |d| {
                d.child(
                    self.quiet_button(
                        SharedString::from(format!("queue-cancel-{card}-{row}")),
                        "Cancel",
                        IconName::Close,
                        can_cancel,
                    )
                    .debug_selector(move || format!("queue-cancel-{card}-{row}"))
                    .when(can_cancel, |d| {
                        d.on_click(cx.listener(move |this, _, _, cx| {
                            this.request(
                                TopologyRequest::HostAction(HostAction::Cancel {
                                    id: id.clone(),
                                    host: host.clone(),
                                }),
                                cx,
                            );
                        }))
                    }),
                )
            })
    }

    fn toggle_limits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.extras.limits_open = !self.extras.limits_open;
        self.extras.limits_error.clear();
        if self.extras.limits_open
            && let Some(limits) = self.host_snapshot().and_then(|s| s.limits.ok())
        {
            for (input, (key, ..)) in self.extras.limit_inputs.iter().zip(hosts::LIMITS) {
                let value = limits.text(key);
                input.update(cx, |input, cx| input.set_value(value, window, cx));
            }
        }
        cx.notify();
    }

    fn save_limits(&mut self, cx: &mut Context<Self>) {
        let Some(current) = self.host_snapshot().and_then(|s| s.limits.ok()) else {
            return;
        };
        let fields: Vec<(&'static str, String)> = hosts::LIMITS
            .iter()
            .zip(&self.extras.limit_inputs)
            .map(|((key, ..), input)| (*key, input.read(cx).value().to_string()))
            .collect();
        match hosts::config_patch(&current, &fields) {
            Ok(Some(patch)) => {
                self.extras.limits_error.clear();
                self.extras.limits_sent = true;
                self.extras.limits_after = self.view.topology.host_action.number;
                self.request(
                    TopologyRequest::HostAction(HostAction::SetConfig(patch)),
                    cx,
                );
            }
            Ok(None) => {
                self.extras.limits_open = false;
                self.extras.limits_error.clear();
            }
            Err(error) => self.extras.limits_error = error,
        }
        cx.notify();
    }

    /// This hub's six `queue.*` limits; only the owner may change them, and
    /// the hub's refusal shows here.
    fn render_limits(&self, limits: Option<&QueueLimits>, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let busy = self.extras.limits_sent;
        let mut grid = div().flex().flex_wrap().gap_3();
        for (ix, ((key, label, unit, _), input)) in hosts::LIMITS
            .iter()
            .zip(&self.extras.limit_inputs)
            .enumerate()
        {
            let effective = limits.map(|l| l.text(key)).unwrap_or_default();
            grid = grid.child(
                div()
                    .debug_selector(move || format!("limit-{ix}"))
                    .w(px(200.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(chrome::scale::CAPTION))
                            .text_color(rgb(p.muted))
                            .child(if unit.is_empty() {
                                (*label).to_owned()
                            } else {
                                format!("{label} ({unit})")
                            }),
                    )
                    .child(Input::new(input).disabled(busy))
                    .when(effective.is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(px(chrome::scale::CAPTION))
                                .text_color(rgb(p.muted))
                                .child("Not reported"),
                        )
                    }),
            );
        }
        div()
            .debug_selector(|| "host-limits-editor".into())
            .pt_1()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(projects::section_label("When new work waits", p))
                    .child(
                        div()
                            .text_size(px(chrome::scale::META))
                            .text_color(rgb(p.muted))
                            .child(
                                "Agents and scripts sent here wait while the machine is past any of \
                                 these, and scripts also while that many run. Work already running \
                                 is never stopped.",
                            ),
                    ),
            )
            .child(grid)
            .when(!self.extras.limits_error.is_empty(), |d| {
                d.child(
                    chrome::notice_line(self.extras.limits_error.clone(), chrome::Tone::Error, p)
                        .debug_selector(|| "host-limits-error".into()),
                )
            })
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        self.primary_button(
                            "host-limits-save",
                            if busy { "Saving…" } else { "Save limits" },
                            !busy && self.view.shell.connected,
                        )
                        .debug_selector(|| "host-limits-save".into())
                        .when(!busy && self.view.shell.connected, |d| {
                            d.on_click(cx.listener(|this, _, _, cx| this.save_limits(cx)))
                        }),
                    )
                    .child(
                        self.button("host-limits-close", "Close", !busy)
                            .when(!busy, |d| {
                                d.on_click(cx.listener(|this, _, _, cx| {
                                    this.extras.limits_open = false;
                                    this.extras.limits_error.clear();
                                    cx.notify();
                                }))
                            }),
                    ),
            )
    }
}

/// What a card's badges say, and the longer reason behind each.
fn badges(card: &Card) -> Vec<(&'static str, &'static str, &'static str)> {
    if card.local {
        return vec![(
            "local",
            "This machine",
            "The machine this app's hub runs on",
        )];
    }
    let mut badges = Vec::new();
    if card.connected == Some(true) {
        badges.push(("link", "Connected", "This hub is linked to it now"));
    }
    // A machine that is away takes nothing either way.
    match card.dispatch.filter(|_| !card.offline()) {
        Some(true) => badges.push((
            "dispatch",
            "Dispatch on",
            "Agents and jobs here may send work to it",
        )),
        Some(false) => badges.push((
            "dispatch",
            "Dispatch off",
            "Work is not sent to it. Turn dispatch on for this machine to allow it",
        )),
        None => {}
    }
    badges
}

fn level_color(level: Level, p: Palette) -> u32 {
    match level {
        Level::Normal => p.accent,
        Level::High => p.warning,
        Level::Over => p.error,
    }
}

/// CPU, memory and disk, side by side while there is room.
fn stat_tiles(
    ix: usize,
    r: &Resources,
    history: &[Point],
    limits: Option<&QueueLimits>,
    p: Palette,
) -> Div {
    let graph = |read: fn(&Point) -> Option<f64>| -> Vec<(i64, Option<f64>)> {
        history
            .iter()
            .map(|point| (point.at, read(point)))
            .collect()
    };
    let (cpu, memory) = (graph(|p| p.cpu), graph(|p| p.memory));
    let (cpu_past, memory_past) = (past(&cpu), past(&memory));
    let plot = |readings, level| {
        sparkline(
            readings,
            hosts::HISTORY_MS,
            hosts::HISTORY_GAP_MS,
            GRAPH,
            level_color(level, p),
            p,
        )
        .into_any_element()
    };
    let (cpu_level, memory_level, disk_level) = (
        r.cpu_level(limits),
        r.memory_level(limits),
        r.disk_level(limits),
    );
    div()
        .flex()
        .flex_wrap()
        .gap_3()
        .child(stat_tile(
            Stat {
                key: "cpu",
                card: ix,
                label: "CPU",
                value: r.cpu_pct,
                line: r.cpu_line(),
                level: cpu_level,
                tooltip: cpu_past,
            },
            plot(cpu, cpu_level),
            p,
        ))
        .child(stat_tile(
            Stat {
                key: "memory",
                card: ix,
                label: "Memory",
                value: r.memory_pct(),
                line: r.memory_line(),
                level: memory_level,
                tooltip: memory_past,
            },
            plot(memory, memory_level),
            p,
        ))
        .child(stat_tile(
            Stat {
                key: "disk",
                card: ix,
                label: "Disk",
                value: r.disk_pct(),
                line: r.disk_line(),
                level: disk_level,
                tooltip: match r.disk_path.as_str() {
                    "" => "The disk the hub keeps its state on".into(),
                    path => format!("The disk that holds {path}"),
                },
            },
            meter(r.disk_pct(), level_color(disk_level, p), p).into_any_element(),
            p,
        ))
}

/// `"Last ten minutes: 9% to 78%, 24% on average"`.
fn past(readings: &[(i64, Option<f64>)]) -> String {
    let known: Vec<f64> = readings.iter().filter_map(|(_, value)| *value).collect();
    if known.is_empty() {
        return "No readings from the last ten minutes yet".into();
    }
    let low = known.iter().copied().fold(f64::MAX, f64::min);
    let high = known.iter().copied().fold(0., f64::max);
    format!(
        "Last ten minutes: {} to {}, {} on average",
        hosts::pct(Some(low)),
        hosts::pct(Some(high)),
        hosts::pct(Some(known.iter().sum::<f64>() / known.len() as f64)),
    )
}

struct Stat {
    key: &'static str,
    card: usize,
    label: &'static str,
    /// Percent in use; `None` is unknown.
    value: Option<f64>,
    line: String,
    level: Level,
    tooltip: String,
}

/// One metric: its name, how much is in use, the amounts behind that, and
/// its last ten minutes. The words stay in text colors; only the graph and
/// the flag beside the name take the state's.
fn stat_tile(stat: Stat, graph: gpui::AnyElement, p: Palette) -> Stateful<Div> {
    let Stat { key, card, .. } = stat;
    let flag = match stat.level {
        Level::Normal => None,
        Level::High => Some("High"),
        Level::Over => Some("Over limit"),
    };
    let color = level_color(stat.level, p);
    let tooltip = SharedString::from(stat.tooltip);
    div()
        .id(SharedString::from(format!("host-{key}-{card}")))
        .debug_selector(move || format!("host-{key}-{card}"))
        .flex_1()
        .min_w(px(180.))
        .p_3()
        .rounded(px(p.control_radius))
        .bg(chrome::tonal(p, alpha::FAINT))
        .flex()
        .flex_col()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .text_size(px(chrome::scale::META))
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.muted))
                        .child(stat.label),
                )
                .when_some(flag, |d, flag| {
                    d.child(
                        div()
                            .debug_selector(move || format!("host-{key}-flag-{card}"))
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_size(px(chrome::scale::CAPTION))
                            .text_color(rgb(color))
                            .child(
                                Icon::new(IconName::TriangleAlert)
                                    .size(px(icon_size::XS))
                                    .text_color(rgb(color)),
                            )
                            .child(flag),
                    )
                }),
        )
        .child(number(
            stat.value
                .map(|v| (v.round() as i64).to_string())
                .unwrap_or_else(|| hosts::UNKNOWN.into()),
            stat.value.map(|_| "%".to_owned()),
            p,
        ))
        .child(
            div()
                .text_size(px(chrome::scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(stat.line),
        )
        .child(div().flex_1().min_h(px(10.)))
        .child(graph)
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
}

/// A stat's figure and its quieter unit, on one line of one size: the
/// layout aligns boxes, not baselines.
fn number(value: String, unit: Option<String>, p: Palette) -> Div {
    let known = value != hosts::UNKNOWN;
    let gap = if unit.as_deref() == Some("%") { 1. } else { 5. };
    div()
        .flex()
        .gap(px(gap))
        .text_size(px(chrome::scale::TITLE))
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(if known { p.text } else { p.muted }))
                .child(value),
        )
        .children(unit.map(|unit| div().text_color(rgb(p.muted)).child(unit)))
}

/// The share of a whole in use. Unknown stays an empty track.
fn meter(value: Option<f64>, color: u32, p: Palette) -> Div {
    let fill = match value {
        Some(v) if v > 0. => (v.clamp(2., 100.) / 100.) as f32,
        _ => 0.,
    };
    div()
        .w_full()
        .h(px(6.))
        .rounded_full()
        .bg(rgb(p.border))
        .child(
            div()
                .h_full()
                .rounded_full()
                .bg(rgb(color))
                .w(gpui::relative(fill)),
        )
}

/// Under the tiles: who works here, what waits, and Linux's stall shares.
fn facts(ix: usize, r: &Resources, now: i64, p: Palette) -> Div {
    let item = |icon: Option<Icon>, text: String| {
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .children(icon.map(|icon| icon.size(px(icon_size::SM)).text_color(rgb(p.muted))))
            .child(text)
    };
    let stale = r.sampled_at.filter(|at| now - at > STALE_MS);
    div()
        .debug_selector(move || format!("host-facts-{ix}"))
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x_4()
        .gap_y_1()
        .text_size(px(chrome::scale::META))
        .text_color(rgb(p.muted))
        .child(
            item(Some(Icon::new(IconName::Bot)), r.agents_line())
                .text_color(rgb(p.text))
                .debug_selector(move || format!("host-agents-{ix}")),
        )
        .child(item(
            Some(Icon::empty().path("lucide/hourglass.svg")),
            r.queued_line(),
        ))
        .children(
            r.scripts_line()
                .map(|line| item(Some(Icon::new(IconName::SquareTerminal)), line)),
        )
        .children(stale.map(|at| {
            item(
                None,
                format!("Last reading {}", wks_native::fleet::jobs::since(at, now)),
            )
            .text_color(rgb(p.warning))
        }))
        .child(div().flex_1())
        .children(r.pressure_line().map(|line| {
            div()
                .id(("host-pressure", ix))
                .debug_selector(move || format!("host-pressure-{ix}"))
                .text_size(px(chrome::scale::CAPTION))
                .child(format!("Pressure: {line}"))
                .tooltip(|window, cx| {
                    Tooltip::new(
                        "How much of the last 10 seconds some task spent waiting for each (Linux PSI)",
                    )
                    .build(window, cx)
                })
        }))
}

/// Every reachable machine added up, and where the next piece of work would
/// go. Shown from two machines on.
fn fleet_strip(fleet: &hosts::Fleet, best: Option<&Card>, p: Palette) -> Div {
    let unknown = || hosts::UNKNOWN.to_owned();
    let whole = |v: f64| (v.round() as i64).to_string();
    let away = fleet.machines - fleet.online;
    let memory = hosts::megabytes(fleet.memory_free_mb);
    let (free, free_unit) = match memory.split_once(' ') {
        Some((n, unit)) => (n.to_owned(), Some(unit.to_owned())),
        None => (memory, None),
    };
    let stats = [
        (
            "Machines online",
            fleet.online.to_string(),
            None,
            match (fleet.holding, away) {
                (0, 0) => "all accepting work".into(),
                (0, away) => format!("{away} offline"),
                (holding, 0) => format!("{holding} holding work"),
                (holding, away) => format!("{holding} holding work · {away} offline"),
            },
        ),
        (
            "Cores idle",
            fleet.idle_cores.map(whole).unwrap_or_else(unknown),
            None,
            fleet
                .cores
                .map_or("not measured".into(), |n| format!("of {n}")),
        ),
        (
            "Memory free",
            free,
            free_unit,
            fleet.memory_mb.map_or("not measured".into(), |mb| {
                format!("of {}", hosts::megabytes(Some(mb)))
            }),
        ),
        (
            "Agents working",
            fleet.working.map(|n| n.to_string()).unwrap_or_else(unknown),
            None,
            fleet
                .agents
                .map_or("not counted".into(), |n| format!("of {n} live")),
        ),
    ];
    chrome::card(p)
        .debug_selector(|| "hosts-fleet".into())
        .p_4()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_4()
                .children(stats.into_iter().map(|(label, value, unit, line)| {
                    div()
                        .flex_1()
                        .min_w(px(120.))
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(px(chrome::scale::META))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(p.muted))
                                .child(label),
                        )
                        .child(number(value, unit, p))
                        .child(
                            div()
                                .text_size(px(chrome::scale::CAPTION))
                                .text_color(rgb(p.muted))
                                .child(line),
                        )
                })),
        )
        .children(best.map(|best| {
            div()
                .debug_selector(|| "hosts-best".into())
                .pt_3()
                .border_t_1()
                .border_color(rgb(p.border))
                .flex()
                .items_center()
                .gap_1()
                .text_size(px(chrome::scale::META))
                .text_color(rgb(p.muted))
                .child("Most room for new work:")
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(p.text))
                        .child(best.name.clone()),
                )
        }))
}

fn state_color(state: &State, p: Palette) -> u32 {
    match state {
        State::Queued => p.accent,
        State::Running => p.success,
        State::Done => p.muted,
        State::Failed => p.error,
        State::Cancelled => p.muted,
        State::Unknown | State::Other(_) => p.warning,
    }
}

/// A small state pill: its tone's text on a faint wash of the same tone.
pub(in crate::ui) fn pill(text: String, color: u32, p: Palette) -> Div {
    div()
        .flex_shrink_0()
        .px_2()
        .py(px(1.))
        .rounded_full()
        .bg(if color == p.muted {
            chrome::tonal(p, alpha::REST)
        } else {
            gpui::Hsla::from(rgb(color)).opacity(0.14)
        })
        .text_size(px(chrome::scale::CAPTION))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(color))
        .child(text)
}
