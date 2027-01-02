//! The overload warning: a card in the sidebar while the machine the app is
//! connected to is short of CPU or memory, with the agents that use most and
//! Stop for each. The Hosts page lists the same rows on every machine's card.
//!
//! It informs and offers. Nothing is stopped unless its button was clicked
//! and then confirmed, and nothing limits how many agents run.
use super::*;
use crate::ui::shell::portrait;
use std::collections::{BTreeMap, BTreeSet};
use wks_native::conversation::timing::now_ms;
use wks_native::requests::{ContextRequest, SessionsRequest};
use wks_native::topology::federation;
use wks_native::topology::hosts::{self, AgentUse, Resources};

const TITLE: &str = "This machine is overloaded";
/// Agents the sidebar's card lists; the Hosts page has the rest.
const LISTED: usize = 3;
/// A window lower than this shows the card without its agents: the sessions
/// need the room, and the Hosts page has them.
const LOW: f32 = 700.;
/// A stopped agent's processes have eight seconds to end and the next
/// reading comes within fifteen. Listed longer than that, it can be stopped
/// again.
const STOPPING_MS: i64 = 30_000;

#[derive(Default)]
pub(in crate::ui) struct OverloadUi {
    /// The start of the overload whose warning was closed.
    dismissed: Option<i64>,
    /// The agent whose Stop was clicked once, by session key.
    confirm: Option<String>,
    /// Agents told to stop, and when.
    stopping: BTreeMap<String, i64>,
    /// Settled stops already looked at.
    seen_ends: BTreeSet<u64>,
}

impl Workspace {
    /// The machine's latest reading while the sidebar warns about it.
    pub(in crate::ui) fn overload_warning(&self) -> Option<&Resources> {
        if self.demo || !self.view.shell.connected {
            return None;
        }
        let machine = self.view.topology.overloaded.as_deref()?;
        let since = machine.overload.as_ref()?.since;
        (self.overload.dismissed != Some(since)).then_some(machine)
    }

    /// A stop the hub refused says so, and can be tried again.
    pub(in crate::ui) fn sync_overload(&mut self, view: &View) {
        if !view.shell.connected {
            // Whether they ended is not known; the next reading tells.
            self.overload.stopping.clear();
        }
        let receipts = &view.sessions.end_receipts;
        for receipt in receipts {
            if self.overload.seen_ends.contains(&receipt.number) {
                continue;
            }
            if let Some(error) = &receipt.error
                && self.overload.stopping.remove(&receipt.session).is_some()
            {
                let name = self.agent_title(&receipt.session);
                let name = name.unwrap_or_else(|| "the agent".into());
                self.extras.notice = format!("Could not stop {name}: {error}");
            }
        }
        self.overload.seen_ends = receipts.iter().map(|r| r.number).collect();
        if view.topology.overloaded.is_none() {
            // Nothing in the sidebar to confirm on any more; a new overload
            // starts from its first click.
            if self.screen != Screen::Hosts {
                self.overload.confirm = None;
            }
        }
    }

    fn agent(&self, key: &str) -> Option<&Session> {
        self.view.sessions.roster.iter().find(|s| s.id == key)
    }

    fn agent_title(&self, key: &str) -> Option<String> {
        Some(self.session_title(self.agent(key)?))
    }

    fn stop_agent(&mut self, key: &str, cx: &mut Context<Self>) {
        self.overload.confirm = None;
        match self
            .controller
            .command(Command::Request(ContextRequest::Sessions(
                SessionsRequest::EndSession {
                    session: key.to_owned(),
                    processes: true,
                },
            ))) {
            Ok(()) => {
                self.overload.stopping.insert(key.to_owned(), now_ms());
            }
            Err(error) => self.extras.notice = format!("Could not stop the agent: {error}"),
        }
        cx.notify();
    }

    /// One agent: its name with Stop, what it uses, and its programs. `at`
    /// tells apart the places that list it; `peer` is the linked machine it
    /// runs on.
    pub(in crate::ui) fn render_agent_use(
        &self,
        at: &str,
        ix: usize,
        peer: Option<&str>,
        agent: &AgentUse,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let key = match peer {
            Some(peer) => federation::qualify(peer, &agent.session).to_string(),
            None => agent.session.clone(),
        };
        let title = self.agent_title(&key);
        let known = title.is_some();
        let stopping = self
            .overload
            .stopping
            .get(&key)
            .is_some_and(|at| now_ms() - at < STOPPING_MS);
        let confirming = !stopping && self.overload.confirm.as_deref() == Some(&key);
        // A linked machine's Lookout refuses it from here.
        let can_stop = self.view.shell.connected
            && !self.agent(&key).is_some_and(Session::read_only_here)
            && self
                .view
                .may_call(wks_native::kernel::methods::SESSIONS_SIGNAL);
        let caption = |text: String| {
            div()
                .min_w_0()
                .truncate()
                .text_size(px(chrome::scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(text)
        };
        let id = |what: &str| format!("{at}-{what}-{ix}");
        let selector = |what: &str| {
            let id = id(what);
            move || id
        };
        let open = key.clone();
        let name = div().id(SharedString::from(id("open")));
        let name = chrome::interactive_control(name, p, known)
            // Its focus ring reaches out, so the name lines up with the rest.
            .ml(px(-2.))
            .debug_selector(selector("open"))
            .flex_1()
            .min_w_0()
            .truncate()
            .text_size(px(chrome::scale::META))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(p.text))
            .when(known, |d| {
                d.on_click(cx.listener(move |this, _, window, cx| {
                    if this.in_open_split(&open) {
                        this.go_to_session(open.as_str().into(), window, cx)
                    } else {
                        this.open_from_menu(&open.as_str().into(), cx)
                    }
                }))
            })
            .child(title.unwrap_or_else(|| "An agent not listed here".into()));
        let ask = key.clone();
        let row = div()
            .debug_selector(selector("agent"))
            .flex()
            .flex_col()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(name)
                    .when(stopping, |d| {
                        d.child(caption("Stopping…".into()).flex_shrink_0())
                    })
                    .when(can_stop && !stopping && !confirming, |d| {
                        d.child(
                            self.quiet_button(id("stop"), "Stop", IconName::CircleX, true)
                                .debug_selector(selector("stop"))
                                .py_1()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.overload.confirm = Some(ask.clone());
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .child(caption(agent.use_line()))
            .child(caption(agent.programs_line()).font_family(mono_font()));
        if !(confirming && can_stop) {
            return row;
        }
        row.child(
            div()
                .debug_selector(selector("confirm"))
                .pt_1()
                .flex()
                .flex_col()
                .gap_2()
                .child(chrome::notice_line(
                    "Its current work stops, and so does everything it started: builds, servers, tests. You can resume its conversation later.",
                    chrome::Tone::Warning,
                    p,
                ))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            self.danger_button(id("stop-confirm"), "Stop agent", true)
                                .debug_selector(selector("stop-confirm"))
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.stop_agent(&key, cx)),
                                ),
                        )
                        .child(
                            self.button(id("stop-cancel"), "Keep running", true)
                                .debug_selector(selector("stop-cancel"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.overload.confirm = None;
                                    cx.notify();
                                })),
                        ),
                ),
        )
    }

    /// The warning below the sidebar's search.
    pub(in crate::ui) fn render_overload_banner(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let p = self.palette();
        let machine = self.overload_warning()?;
        let since = machine.overload.as_ref()?.since;
        let agents = machine.weighing();
        let caption = |text: String| {
            div()
                .text_size(px(chrome::scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(text)
        };
        let over = machine
            .over_line()
            .map(|line| caption(line).debug_selector(|| "overload-note-over".into()));
        let note = machine
            .elsewhere_line()
            .or_else(|| machine.together_line())
            .or_else(|| {
                let unknown = machine.heaviest.is_none();
                unknown.then(|| "Which agents use it is not known yet.".to_owned())
            });
        let mut list = div()
            .id("overload-agents")
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2();
        // Asked about one, the card shows only that one, as tall as it needs:
        // its buttons stay in view in a low window.
        let asked = agents
            .iter()
            .position(|agent| self.overload.confirm.as_deref() == Some(&agent.session));
        let low = asked.is_none() && unzoom(window.viewport_size().height) < LOW;
        let rows = asked.map_or(0..LISTED, |ix| ix..ix + 1);
        for (ix, agent) in agents.into_iter().enumerate() {
            if !rows.contains(&ix) {
                continue;
            }
            list = list.child(self.render_agent_use("overload", ix, None, agent, cx));
        }
        let card = div()
            .debug_selector(|| "overload-banner".into())
            // The sessions below keep their room in a low window.
            .when(asked.is_none(), |d| d.max_h(gpui::relative(0.5)))
            .flex_shrink_0()
            .mx_3()
            .mb_3()
            .px_3()
            .py_2()
            .rounded(px(p.control_radius))
            .border_1()
            .border_color(rgb(p.warning))
            .bg(rgb(p.surface))
            .flex()
            .flex_col()
            .gap_2();
        let title = chrome::notice_line(TITLE, chrome::Tone::Warning, p);
        let line = caption(machine.overload_line());
        if asked.is_some() {
            return Some(card.child(title).child(line).child(list));
        }
        let show_host = self
            .quiet_button("overload-hosts", "Show host", IconName::ChartPie, true)
            .debug_selector(|| "overload-hosts".into())
            .on_click(
                cx.listener(|this, _, window, cx| this.open_feature(Screen::Hosts, window, cx)),
            );
        let dismiss = match low {
            true => self.icon_button("overload-dismiss", "Not now", IconName::Close, true),
            false => self.quiet_button("overload-dismiss", "Not now", IconName::Close, true),
        };
        let dismiss = dismiss
            .debug_selector(|| "overload-dismiss".into())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.overload.dismissed = Some(since);
                this.overload.confirm = None;
                cx.notify();
            }));
        if low {
            // Two lines, each with its button.
            let row = || div().flex().items_center().gap_2();
            return Some(
                card.gap_0()
                    .child(
                        row()
                            .child(div().flex_1().min_w_0().child(title))
                            .child(dismiss),
                    )
                    .child(
                        row()
                            .child(line.flex_1().min_w_0().truncate())
                            .child(show_host.flex_shrink_0()),
                    ),
            );
        }
        Some(
            card.child(title)
                .child(line)
                .child(list)
                .children(over.or_else(|| note.map(caption)))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .child(show_host)
                        .child(dismiss),
                ),
        )
    }

    /// The narrow rail's mark for it; clicking shows the sidebar with the
    /// warning.
    pub(in crate::ui) fn render_overload_rail(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        self.overload_warning()?;
        Some(
            self.icon_button("overload-rail", TITLE, IconName::TriangleAlert, true)
                .debug_selector(|| "overload-rail".into())
                .text_color(rgb(self.palette().warning))
                .on_click(cx.listener(|this, _, _, cx| this.open_peek(portrait::Peek::Pinned, cx))),
        )
    }

    /// A host card's agents, heaviest first. Only those that use enough to
    /// matter.
    pub(in crate::ui) fn render_host_agents(
        &self,
        card: usize,
        host: &str,
        machine: &Resources,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let p = self.palette();
        let agents = machine.weighing();
        if agents.is_empty() {
            return None;
        }
        let peer = (host != hosts::LOCAL).then_some(host);
        let at = format!("host-{card}");
        let mut list = div()
            .debug_selector(move || format!("host-heaviest-{card}"))
            .pt_1()
            .flex()
            .flex_col()
            .gap_2()
            .child(crate::ui::fleet::jobs::group_label(
                "Agents that use most",
                p.muted,
            ));
        for (ix, agent) in agents.into_iter().enumerate() {
            list = list.child(self.render_agent_use(&at, ix, peer, agent, cx));
        }
        Some(list)
    }
}
