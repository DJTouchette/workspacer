//! "Continue with…" and "Start fresh from a summary": who takes the open
//! session over, its launch settings and who writes the brief. The settings reuse the New Agent pickers
//! (catalog models, effort, access); the folder is the source's own and is
//! not offered as a choice. The controller writes the brief, then starts the
//! successor; see `wks_native::launch::handoff`.
use super::*;
use crate::ui::launch::model_menu::Harness;
use crate::ui::workspace::projects;
use gpui::AnyElement;
use wks_native::workspace::{references::ChoiceKind, session_mentions};
use wks_native::{
    kernel::Provider,
    launch::catalog_slot,
    launch::handoff::{self, Brief, Stage},
    requests::LaunchRequest,
    topology::federation,
};

impl Workspace {
    /// Seed the shared launch pickers for the selected session's successor.
    /// Model and effort start on the target's defaults (the catalogs share no
    /// ids); access carries the source's, never wider.
    pub(in crate::ui) fn open_handoff(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.extras.handoff_seen = self
            .view
            .launch
            .handoff_receipt
            .as_ref()
            .map_or(0, |receipt| receipt.number);
        self.extras.handoff_sent = false;
        let Some(source) = self.selected_session().cloned() else {
            return;
        };
        self.seed_handoff(&source, false, None, window, cx);
    }

    /// "Start fresh from a summary" for `session`: the handoff page with a
    /// new agent of the same provider and a cheap model's summary as the
    /// brief, so a session whose prompt cache has gone cold is continued
    /// without being resumed. The user reviews the settings and starts it.
    /// A session that is not open yet is selected first; the page follows
    /// once the selection lands.
    pub(in crate::ui) fn start_summary_handoff(
        &mut self,
        session: &Session,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.spawn_pending || self.view.launch.creating {
            return;
        }
        if self.send_to_window(session.id.as_str(), cx, |chat, window, cx| {
            chat.start_summary_handoff(session, window, cx)
        }) {
            return;
        }
        if !self.view.is_selected(session.id.as_str()) {
            self.extras.summary_pending = Some(session.id.to_string());
            self.command(Command::Select(session.id.clone()), cx);
            return;
        }
        self.extras.summary_pending = None;
        self.show_screen(Screen::Handoff, window, cx);
        if self.screen != Screen::Handoff {
            return;
        }
        self.extras.notice.clear();
        self.extras.confirm_end = None;
        self.extras.handoff_seen = self
            .view
            .launch
            .handoff_receipt
            .as_ref()
            .map_or(0, |receipt| receipt.number);
        self.extras.handoff_sent = false;
        let own = handoff::own(session).is_some();
        self.seed_handoff(session, own, None, window, cx);
        self.extras.handoff_brief = match self.extras.handoff_brief {
            Brief::Agent => Brief::Summary,
            brief => brief,
        };
        cx.notify();
    }

    /// Open the page `start_summary_handoff` asked for once its session is
    /// the selected one; a selection that went elsewhere drops the request.
    pub(in crate::ui) fn resume_summary_handoff(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.extras.summary_pending.clone() else {
            return;
        };
        if !self.view.is_selected(&id) {
            if !self.view.sessions.roster.iter().any(|s| s.id == id) {
                self.extras.summary_pending = None;
            }
            return;
        }
        if let Some(session) = self.selected_session().cloned() {
            self.start_summary_handoff(&session, window, cx);
        }
    }

    /// The agents that can take `source` over, the usual one first; its own
    /// is not among them. A linked machine's custom agents are not known here.
    fn handoff_others(&self, source: &Session) -> Vec<Harness> {
        let Ok(usual) = handoff::target(source) else {
            return Vec::new();
        };
        let here = federation::host_of(source.id.as_str()).is_none();
        let launch = &self.view.launch;
        let own = handoff::own(source).map(|(provider, agent)| catalog_slot(&provider, &agent));
        let missing = |p: &Provider| here && launch.installed.get(p.as_str()) == Some(&false);
        std::iter::once(&usual)
            .chain(HARNESSES.iter().filter(|p| **p != usual && !missing(p)))
            .map(Harness::builtin)
            .chain(
                (launch.acp_agents.iter())
                    .filter(|agent| here && agent.found && agent.problem.is_none())
                    .map(Harness::custom),
            )
            .filter(|harness| Some(&harness.slot) != own.as_ref())
            .collect()
    }

    /// Who takes `source` over as the page stands: its own agent afresh, the
    /// one picked, or the usual one. `None` where it cannot be handed off.
    pub(in crate::ui) fn handoff_target(&self, source: &Session) -> Option<Harness> {
        if self.extras.handoff_fresh {
            return self.handoff_own(source);
        }
        let others = self.handoff_others(source);
        let picked = self.extras.handoff_to.as_ref();
        (others.iter().find(|h| Some(*h) == picked))
            .or(others.first())
            .cloned()
    }

    /// `source`'s own agent, where it can be started again.
    fn handoff_own(&self, source: &Session) -> Option<Harness> {
        let (provider, agent) = handoff::own(source)?;
        if provider != Provider::Acp {
            return Some(Harness::builtin(&provider));
        }
        let known = self.view.launch.acp_agents.iter().find(|a| a.id == agent);
        Some(known.map(Harness::custom).unwrap_or_else(|| Harness {
            slot: catalog_slot(&provider, &agent),
            name: agent.clone(),
            provider,
            agent,
        }))
    }

    /// Point the shared launch pickers at the chosen successor.
    fn seed_handoff(
        &mut self,
        source: &Session,
        fresh: bool,
        to: Option<Harness>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.extras.handoff_fresh = fresh;
        self.extras.handoff_to = to;
        let Some(target) = self.handoff_target(source) else {
            return;
        };
        if target.provider == Provider::Acp {
            self.choose_acp_agent(target.agent.clone(), window, cx);
        } else {
            self.choose_provider(target.provider.clone(), window, cx);
        }
        let target = target.provider;
        let here = federation::host_of(source.id.as_str()).is_none();
        // Codex lists models for the folder the successor will run in, which
        // this machine has not when the session is another's.
        self.projects.cwd = match here {
            true => self.successor_folder(source),
            false => String::new(),
        };
        self.model_choice.clear();
        self.context_window = None;
        self.effort.clear();
        self.model
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.reset_model_picker(window, cx);
        self.reconcile_effort(window, cx);
        self.permission = handoff::carried_access(source, &target);
        // Starting fresh exists to leave the source's context alone, and an
        // ended agent cannot write its own brief: both default to the summary.
        // At a usage limit neither the agent nor a model on its account answers.
        self.extras.handoff_brief = if self.limited(source) {
            Brief::Mechanical
        } else if source.stopped() || fresh {
            Brief::Summary
        } else {
            Brief::Agent
        };
        self.load_models(false, cx);
        // A custom agent's row says whether it is there, and nothing here says
        // it of another machine.
        if !here || target == Provider::Acp {
            return;
        }
        // Installed check only: no test request to the provider.
        self.request(
            LaunchRequest::Setup {
                provider: target,
                check: false,
            },
            cx,
        );
    }

    /// The source's account is out of usage.
    fn limited(&self, source: &Session) -> bool {
        handoff::limited(source, timing::now_ms() / 1000)
    }

    /// "Continue with…" on the usage-limit card: `session` goes on with the
    /// other provider in place, at once and from the hub's own brief.
    pub(in crate::ui) fn continue_past_limit(
        &mut self,
        session: &Session,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(target) = handoff::target(session) else {
            return self.open_feature(Screen::Handoff, window, cx);
        };
        // Not installed: the page says so, with the way to its setup.
        let installed = &self.view.launch.installed;
        if installed.get(target.as_str()) == Some(&false) {
            return self.open_feature(Screen::Handoff, window, cx);
        }
        let successor = wks_native::controller::NewSession {
            provider: target,
            ..Default::default()
        };
        self.send_switch(handoff::switch(session, successor), session, cx);
    }

    /// Send a provider switch; whether it went out.
    pub(in crate::ui) fn send_switch(
        &mut self,
        request: handoff::Request,
        source: &Session,
        cx: &mut Context<Self>,
    ) -> bool {
        cx.notify();
        if self.view.launch.handoff.is_some() || self.view.launch.creating {
            self.extras.notice = "A switch or launch is already in progress".into();
            return false;
        }
        let sent = request
            .validate(source)
            .and_then(|()| self.controller.command(Command::Handoff(request)));
        if let Err(error) = &sent {
            self.extras.notice = error.to_string();
        }
        // The controller's notice says when the new agent is up.
        sent.is_ok()
    }

    /// A provider switch took: what was typed, quoted, picked and attached for the earlier
    /// session, and not sent, is the new one's.
    pub(in crate::ui) fn carry_draft(
        &mut self,
        view: &View,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(receipt) = view
            .launch
            .handoff_receipt
            .as_ref()
            .filter(|receipt| receipt.number > self.last_handoff_receipt)
        else {
            return;
        };
        self.last_handoff_receipt = receipt.number;
        let (from, Some(to)) = (receipt.source.as_str(), &receipt.successor) else {
            return;
        };
        if !receipt.switched {
            return;
        }
        let held = self.unsent_mut().drafts.remove(from).unwrap_or_default();
        let mut typed = held;
        if self.view.is_selected(from) {
            typed = self.composer.read(cx).value().to_string();
            // Nothing is saved under the id it had.
            Arc::make_mut(&mut self.view).sessions.selected = None;
        }
        if !typed.trim().is_empty() {
            let open = self.view.is_selected(to.as_str());
            let since = if open {
                self.composer.read(cx).value().to_string()
            } else {
                self.unsent()
                    .drafts
                    .get(to.as_str())
                    .cloned()
                    .unwrap_or_default()
            };
            if !since.trim().is_empty() {
                typed = format!("{typed}\n{since}");
            }
            if open {
                self.composer
                    .update(cx, |input, cx| input.set_value(typed.clone(), window, cx));
            }
            self.unsent_mut().drafts.insert(to.to_string(), typed);
        }
        self.unsent_mut().carry(from, to.as_str());
        self.move_uploads(from, Some(to.as_str()));
        let picked = self.unsent_mut().picked.remove(from);
        if let Some(mut picked) = picked {
            // A session is only named to an agent that could read it.
            let reads = view.sessions.roster.iter().find(|s| s.id == *to);
            if reads.is_some_and(|s| !session_mentions::has_hub_tools(s)) {
                picked.retain(|c| !matches!(c.kind, ChoiceKind::Session { .. }));
            }
            let mut unsent = self.unsent_mut();
            let kept = unsent.picked.entry(to.to_string()).or_default();
            kept.retain(|item| !picked.iter().any(|p| p.id() == item.id()));
            kept.extend(picked);
        }
        self.carry_comments(from, to.as_str());
        self.keep_drafts_soon(cx);
    }

    /// A handoff is in flight on this connection, or this window just asked
    /// for one and has not yet seen its outcome.
    pub(in crate::ui) fn handoff_busy(&self) -> bool {
        self.view.launch.handoff.is_some()
            || self.view.launch.creating
            || (self.extras.handoff_sent
                && self
                    .view
                    .launch
                    .handoff_receipt
                    .as_ref()
                    .is_none_or(|receipt| receipt.number <= self.extras.handoff_seen))
    }

    pub(in crate::ui) fn handoff_title(&self) -> String {
        match self.selected_session().and_then(|s| self.handoff_target(s)) {
            Some(_) if self.extras.handoff_fresh => "Start fresh from a summary".into(),
            Some(target) => format!("Continue with {}", target.name),
            None => "Continue with another provider".into(),
        }
    }

    pub(in crate::ui) fn continue_handoff(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.handoff_busy() || !self.view.shell.connected || self.demo {
            return;
        }
        let Some(source) = self.selected_session().cloned() else {
            return;
        };
        let Some(target) = self.handoff_target(&source) else {
            return;
        };
        let model = if self.model_choice == "__custom" {
            self.model.read(cx).value().trim().to_owned()
        } else {
            self.model_choice.clone()
        };
        if self.model_choice == "__custom" && model.is_empty() {
            self.extras.notice = "Enter a custom model or choose Provider default.".into();
            self.model.update(cx, |input, cx| input.focus(window, cx));
            cx.notify();
            return;
        }
        let mut request = handoff::Request {
            source: source.id.clone(),
            brief: self.extras.handoff_brief,
            successor: wks_native::controller::NewSession {
                provider: target.provider,
                acp_agent: target.agent,
                cwd: self.successor_folder(&source),
                model,
                context_window: self.context_window,
                permission: self.launch_access(),
                effort: self.effort.clone(),
                account_from: Some(source.id.to_string()),
                ..Default::default()
            },
            switch: false,
        };
        // At a usage limit the conversation goes on in place.
        if !self.extras.handoff_fresh && self.limited(&source) {
            let permission = request.successor.permission;
            request.successor.account_from = None;
            request = handoff::Request {
                brief: request.brief,
                ..handoff::switch(&source, request.successor)
            };
            request.successor.permission = permission;
        }
        // The controller checks again against its own session state; this
        // only keeps an invalid form from leaving the window.
        if let Err(error) = request.validate(&source) {
            self.extras.notice = error.to_string();
            cx.notify();
            return;
        }
        self.extras.notice.clear();
        self.extras.handoff_seen = self
            .view
            .launch
            .handoff_receipt
            .as_ref()
            .map_or(0, |receipt| receipt.number);
        match self.controller.command(Command::Handoff(request)) {
            Ok(()) => self.extras.handoff_sent = true,
            Err(error) => self.extras.notice = error.to_string(),
        }
        cx.notify();
    }

    /// The installed check for `target`: (in flight, found). `None` found is
    /// unknown (not checked, failed, or an older hub), which never blocks.
    fn handoff_detection(&self, source: &Session, target: &Provider) -> (bool, Option<bool>) {
        if federation::host_of(source.id.as_str()).is_some() {
            return (false, None);
        }
        let slot = &self.view.launch.setup;
        let setup = slot.status().filter(
            |state| matches!(state.request, LaunchRequest::Setup { provider, .. } if provider == target),
        );
        let found = setup
            .filter(|state| !state.loading && state.error.is_none())
            .and_then(|_| slot.value.as_deref()?.found(target.as_str()));
        (setup.is_some_and(|state| state.loading), found)
    }

    /// The page's primary action, in its header so it stays on screen at any
    /// window height; `None` where the session cannot be continued.
    pub(in crate::ui) fn handoff_continue(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let source = self.selected_session()?;
        let target = self.handoff_target(source)?;
        let enabled = !self.handoff_busy()
            && self.view.shell.connected
            && !self.demo
            && self.no_work_there(source).is_none()
            && self.handoff_detection(source, &target.provider).1 != Some(false);
        let label = SharedString::from(if self.extras.handoff_fresh {
            "Start fresh".into()
        } else {
            format!("Continue with {}", target.name)
        });
        Some(
            self.primary_button("handoff-continue", label, enabled)
                .debug_selector(|| "handoff-continue".into())
                .flex_shrink_0()
                .when(enabled, |d| {
                    d.on_click(cx.listener(|this, _, window, cx| this.continue_handoff(window, cx)))
                }),
        )
    }

    pub(in crate::ui) fn render_handoff(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let Some(source) = self.selected_session().cloned() else {
            return div().child(chrome::notice_line(
                "Choose a session to continue.",
                chrome::Tone::Info,
                p,
            ));
        };
        let unavailable = |why: String| {
            div()
                .debug_selector(|| "handoff-unavailable".into())
                .child(chrome::notice_line(why, chrome::Tone::Warning, p))
        };
        if let Err(error) = handoff::target(&source) {
            return unavailable(error.to_string());
        }
        if let Some(host) = self.no_work_there(&source) {
            return unavailable(format!("This hub may not send work to {host}."));
        }
        let Some(target) = self.handoff_target(&source) else {
            return unavailable("No agent here can continue this session.".into());
        };
        let Harness {
            name,
            provider: target,
            ..
        } = target;
        let source_name = source.provider.label();
        let fresh = self.extras.handoff_fresh;
        let busy = self.handoff_busy() || !self.view.shell.connected;
        let (checking, found) = self.handoff_detection(&source, &target);
        let missing = found == Some(false);

        let fact = |label: &'static str, value: AnyElement| {
            div()
                .flex()
                .items_center()
                .gap_4()
                .min_w_0()
                .child(
                    div()
                        .w(px(72.))
                        .flex_shrink_0()
                        .text_size(px(chrome::scale::META))
                        .text_color(rgb(p.muted))
                        .child(label),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .text_size(px(chrome::scale::BODY))
                        .child(value),
                )
        };
        let from = chrome::card(p)
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(projects::section_label("This session", p))
            .child(fact(
                "Provider",
                chrome::model_badge(&source, p, 12.).into_any_element(),
            ))
            .child(fact(
                "Folder",
                div()
                    .debug_selector(|| "handoff-folder".into())
                    .truncate()
                    .font_family(mono_font())
                    .text_size(px(chrome::scale::META))
                    .child(self.successor_folder(&source))
                    .into_any_element(),
            ))
            .child(
                div()
                    .text_size(px(chrome::scale::CAPTION))
                    .line_height(gpui::relative(1.45))
                    .text_color(rgb(p.muted))
                    .child(if fresh {
                        format!(
                            "A new {name} session starts here with an empty context and reads a \
                             written brief, so this long context is not read again. This session \
                             keeps its history."
                        )
                    } else {
                        format!(
                            "{name} starts here and reads a written brief. This session keeps its \
                             history; {name} does not see the private context {source_name} holds."
                        )
                    }),
            );
        let machine = match federation::host_of(source.id.as_str()) {
            Some(host) => host.to_owned(),
            None => "the hub’s machine".into(),
        };
        // Which handoff: a segmented control above everything it changes.
        let chosen = self.handoff_target(&source);
        let way = |id: SharedString, label: String, value: bool, to: Option<Harness>| {
            let active = fresh == value && (value || chosen == to);
            let selector = id.to_string();
            div()
                .id(id)
                .debug_selector(move || selector.clone())
                .px_3()
                .py(px(5.))
                .rounded(px(p.control_radius))
                .text_size(px(chrome::scale::META))
                .font_weight(FontWeight::MEDIUM)
                .when(active, |d| {
                    d.bg(rgb(p.surface))
                        .text_color(rgb(if busy { p.disabled } else { p.text }))
                        .shadow(chrome::floating_shadow(p))
                })
                .when(!active, |d| {
                    d.text_color(rgb(if busy { p.disabled } else { p.muted }))
                })
                .when(!busy && !active, |d| {
                    d.cursor_pointer()
                        .hover(|s| s.text_color(rgb(p.text)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if let Some(source) = this.selected_session().cloned() {
                                this.seed_handoff(&source, value, to.clone(), window, cx);
                            }
                            cx.notify();
                        }))
                })
                .child(label)
        };
        let ways = div().flex().child(
            div()
                .p(px(2.))
                .flex()
                .flex_wrap()
                .gap(px(2.))
                .rounded(px(p.control_radius + 2.))
                .bg(rgb(p.selected))
                .children(self.handoff_others(&source).into_iter().enumerate().map(
                    |(ix, other)| match ix {
                        0 => way(
                            "handoff-way-other".into(),
                            format!("Continue with {}", other.name),
                            false,
                            Some(other),
                        ),
                        _ => way(
                            format!("handoff-way-{}", other.slot).into(),
                            other.name.clone(),
                            false,
                            Some(other),
                        ),
                    },
                ))
                .children(self.handoff_own(&source).map(|own| {
                    let label = format!("Start a fresh {}", own.name);
                    way("handoff-way-fresh".into(), label, true, None)
                })),
        );

        let detection = match (checking, found) {
            (true, _) => chrome::notice_line(
                format!("Checking that {name} is installed…"),
                chrome::Tone::Loading,
                p,
            ),
            (_, Some(true)) => chrome::notice_line(
                format!("{name} is installed on {machine}."),
                chrome::Tone::Success,
                p,
            ),
            (_, Some(false)) => chrome::notice_line(
                format!("{name} isn’t installed on {machine}. Set it up to continue."),
                chrome::Tone::Warning,
                p,
            ),
            (_, None) => chrome::notice_line(
                format!(
                    "Couldn’t confirm {name} is installed on {machine}; starting it fails if not."
                ),
                chrome::Tone::Info,
                p,
            ),
        };
        let successor = chrome::card(p)
            .p_4()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(chrome::provider_mark(&target, 32., p))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_size(px(chrome::scale::HEADING))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(if fresh {
                                        format!("Fresh {name} session")
                                    } else {
                                        format!("New {name} session")
                                    }),
                            )
                            .child(
                                div()
                                    .debug_selector(|| "handoff-detect".into())
                                    .child(detection),
                            ),
                    )
                    .when(missing, |d| {
                        d.child(
                            self.button("handoff-setup", "Provider setup", true)
                                .flex_shrink_0()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_feature(Screen::Setup, window, cx)
                                })),
                        )
                    }),
            )
            .child(self.render_launch_options(busy, cx));

        let stopped = source.stopped();
        let brief = self.extras.handoff_brief;
        // One choice per row: a radio, its name and what it costs.
        let choice =
            |id: &'static str, label: String, hint: String, value: Brief, enabled: bool| {
                let chosen = brief == value;
                div()
                    .id(id)
                    .debug_selector(move || id.into())
                    .px_3()
                    .py(px(10.))
                    .rounded(px(p.control_radius))
                    .flex()
                    .items_start()
                    .gap_3()
                    .when(chosen, |d| d.bg(chrome::tonal(p, alpha::SUBTLE)))
                    .when(enabled && !chosen, |d| {
                        d.cursor_pointer()
                            .hover(|s| s.bg(chrome::tonal(p, alpha::FAINT)))
                    })
                    .when(enabled, |d| {
                        d.on_click(cx.listener(move |this, _, _, cx| {
                            this.extras.handoff_brief = value;
                            cx.notify();
                        }))
                    })
                    .child(
                        div()
                            .mt(px(2.))
                            .size(px(14.))
                            .flex_shrink_0()
                            .rounded_full()
                            .border_1()
                            .border_color(rgb(if chosen {
                                p.accent
                            } else if enabled {
                                p.muted
                            } else {
                                p.disabled
                            }))
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(chosen, |d| {
                                d.child(div().size(px(6.)).rounded_full().bg(rgb(p.accent)))
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_size(px(chrome::scale::BODY))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(if enabled { p.text } else { p.disabled }))
                                    .child(label),
                            )
                            .child(
                                div()
                                    .text_size(px(chrome::scale::META))
                                    .line_height(gpui::relative(1.4))
                                    .text_color(rgb(if enabled { p.muted } else { p.disabled }))
                                    .child(hint),
                            ),
                    )
            };
        let fallback = "If that fails, the hub uses the quick summary and says so.";
        let brief_card = chrome::card(p)
            .p_4()
            .flex()
            .flex_col()
            .gap_2()
            .child(projects::section_label("Brief", p))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(choice(
                        "handoff-brief-agent",
                        format!("Written by {source_name}"),
                        if stopped {
                            "This session has ended, so its agent can’t write its own brief.".into()
                        } else {
                            format!(
                                "{source_name} stops its current work and writes it: one turn, \
                                 up to 2½ minutes. {fallback}"
                            )
                        },
                        Brief::Agent,
                        !busy && !stopped,
                    ))
                    .child(choice(
                        "handoff-brief-summary",
                        "Summary by a fast model".into(),
                        format!(
                            "A fast, inexpensive model (Haiku for Claude, unless Settings names \
                             another title model) reads the conversation and writes it, in about \
                             1½ minutes. {source_name} isn’t resumed or sent anything. {fallback}"
                        ),
                        Brief::Summary,
                        !busy,
                    ))
                    .child(choice(
                        "handoff-brief-quick",
                        "Quick summary".into(),
                        if stopped {
                            "The hub summarizes this session’s retained conversation right away."
                                .into()
                        } else {
                            "The hub summarizes the retained conversation right away. Nothing is \
                             sent to this agent."
                                .into()
                        },
                        Brief::Mechanical,
                        !busy,
                    )),
            );

        let progress = self
            .view
            .launch
            .handoff
            .as_ref()
            .filter(|progress| progress.source == source.id);
        let receipt = self.view.launch.handoff_receipt.as_ref().filter(|receipt| {
            receipt.number > self.extras.handoff_seen
                && receipt.source == source.id
                && receipt.successor.is_none()
        });
        let status = match (progress, receipt) {
            (Some(progress), _) => Some(chrome::notice_line(
                match progress.stage {
                    Stage::Brief(Brief::Agent) => {
                        format!("Asking {source_name} to write the brief…")
                    }
                    Stage::Brief(Brief::Summary) => "A fast model is writing the summary…".into(),
                    Stage::Brief(Brief::Mechanical) => "Summarizing the conversation…".into(),
                    Stage::Starting => format!("Starting {name}…"),
                },
                chrome::Tone::Loading,
                p,
            )),
            (None, Some(receipt)) => Some(chrome::notice_line(
                receipt.summary(),
                chrome::Tone::Error,
                p,
            )),
            (None, None) if self.view.launch.handoff.is_some() => Some(chrome::notice_line(
                "Another session’s handoff is in progress.",
                chrome::Tone::Info,
                p,
            )),
            _ => None,
        };
        div()
            .debug_selector(|| "handoff-view".into())
            .flex()
            .flex_col()
            .gap_4()
            // Progress and failures sit beside the header's Continue, not
            // below the fold.
            .children(status.map(|s| s.debug_selector(|| "handoff-status".into())))
            .child(ways)
            .child(from)
            .child(successor)
            .child(brief_card)
    }
}

#[cfg(all(test, feature = "ui-tests"))]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext, size};
    use wks_native::requests::{ContextRequest, WorkspaceRequest};
    use wks_native::{
        controller::SpawnReceipt,
        launch::Permission,
        launch::handoff::{HandoffReceipt, Written},
        sessions::session::Session,
    };

    fn fixture(
        cx: &mut TestAppContext,
    ) -> (
        Entity<Workspace>,
        VisualTestContext,
        tokio::sync::mpsc::Receiver<Command>,
    ) {
        let (workspace, visual, commands, updates) = crate::ui::tests::fixture(cx);
        // These tests drive the view directly; the channel stays open.
        std::mem::forget(updates);
        // Tall enough that every card on the page can be clicked; the first
        // test checks where Continue itself sits in a short window.
        visual.simulate_resize(size(px(1200.), px(1600.)));
        (workspace, visual, commands)
    }

    fn source(provider: &str) -> Session {
        let mut s = Session {
            id: "a".into(),
            label: "Alpha".into(),
            mode: Some("input".into()),
            cwd: "/work/repo-wt".into(),
            ..Default::default()
        };
        s.merge(&serde_json::json!({"provider":provider,"livePermissionMode":"default"}));
        s
    }

    fn view(sessions: Vec<Session>) -> View {
        let mut view = View::default();
        view.shell.connected = true;
        view.sessions.selected = Some("a".into());
        view.sessions.roster = Arc::new(sessions);
        view
    }

    /// The next command that is not a read (project registry, catalog,
    /// installed agents, the selected session's turn checkpoints) the window
    /// issues on its own.
    fn next_effect(commands: &mut tokio::sync::mpsc::Receiver<Command>) -> Option<Command> {
        std::iter::from_fn(|| commands.try_recv().ok()).find(|c| {
            !matches!(
                c,
                Command::LoadModels { .. }
                    | Command::Request(
                        wks_native::requests::ContextRequest::Launch(LaunchRequest::Setup {
                            check: false,
                            ..
                        }) | ContextRequest::Workspace(WorkspaceRequest::Projects)
                            | ContextRequest::Workspace(WorkspaceRequest::ProjectGroups)
                            | ContextRequest::Workspace(WorkspaceRequest::InspectProject { .. })
                            | ContextRequest::Workspace(WorkspaceRequest::BrowseFolders { .. })
                            | ContextRequest::Workspace(WorkspaceRequest::ProjectIcons { .. })
                            | ContextRequest::Sessions(
                                wks_native::requests::SessionsRequest::Checkpoints { .. }
                                    | wks_native::requests::SessionsRequest::Read { .. }
                                    | wks_native::requests::SessionsRequest::MarkRead { .. }
                            )
                    )
            )
        })
    }

    fn click(visual: &mut VisualTestContext, selector: &'static str) {
        visual.run_until_parked();
        let bounds = visual
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is not rendered"));
        visual.simulate_click(bounds.center(), gpui::Modifiers::default());
        visual.run_until_parked();
    }

    /// Rests the pointer on the title capsule, lets its secondary actions
    /// finish showing (the test platform draws no animation frames), then
    /// clicks one: hidden title actions ignore pointer clicks.
    fn click_title_action(
        workspace: &Entity<Workspace>,
        visual: &mut VisualTestContext,
        selector: &'static str,
    ) {
        visual.run_until_parked();
        let bar = visual.debug_bounds("title-bar").expect("title bar");
        visual.simulate_mouse_move(bar.center(), None, gpui::Modifiers::default());
        visual.run_until_parked();
        visual.update(|_, cx| {
            workspace.update(cx, |this, cx| {
                this.settle_title_reveal();
                cx.notify();
            })
        });
        click(visual, selector);
    }

    #[test]
    fn handoff_outcomes_take_honest_notice_tones() {
        let mut receipt = HandoffReceipt {
            number: 1,
            source: "a".into(),
            provider: "codex".into(),
            successor: Some("c".into()),
            brief: Some(Written {
                path: "/h/b.md".into(),
                fallback: None,
                kind: Brief::Agent,
                source_ended: false,
            }),
            error: None,
            switched: false,
        };
        let tone = |r: &HandoffReceipt| chrome::notice_tone(&r.summary());
        assert!(matches!(tone(&receipt), chrome::Tone::Success));
        receipt.brief.as_mut().unwrap().fallback = Some("deadline".into());
        assert!(matches!(tone(&receipt), chrome::Tone::Warning));
        receipt.successor = None;
        receipt.error = Some("codex is not installed".into());
        assert!(matches!(tone(&receipt), chrome::Tone::Error));
        receipt.brief = None;
        assert!(matches!(tone(&receipt), chrome::Tone::Error));
    }

    #[gpui::test]
    fn header_continue_with_codex_stages_the_takeover_for_review(cx: &mut TestAppContext) {
        let (workspace, mut visual, mut commands) = fixture(cx);
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                // A wider default must not widen the source's own access.
                this.settings.default_codex_access = Permission::FullAccess;
                this.update_view(Arc::new(view(vec![source("claude")])), window, cx);
                this.composer
                    .update(cx, |input, cx| input.set_value("source draft", window, cx));
            })
        });
        click_title_action(&workspace, &mut visual, "open-handoff");
        let seen: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
        assert!(seen.iter().any(|c| matches!(c,
            Command::Request(wks_native::requests::ContextRequest::Launch(LaunchRequest::Setup { provider, check: false })) if provider == "codex")));
        workspace.read_with(&visual, |this, cx| {
            assert_eq!(this.screen, Screen::Handoff);
            assert_eq!(this.provider, "codex");
            assert_eq!(this.permission, Permission::Ask);
            assert_eq!(this.extras.handoff_brief, Brief::Agent);
            assert_eq!(this.handoff_title(), "Continue with Codex");
            assert!(this.model_choice.is_empty(), "the target's default model");
            assert_eq!(this.composer.read(cx).value().as_ref(), "source draft");
        });
        assert!(visual.debug_bounds("handoff-folder").is_some());

        // Continue is the page header's action: on screen in a short window
        // without scrolling past the settings.
        visual.simulate_resize(size(px(1000.), px(520.)));
        visual.run_until_parked();
        let action = visual.debug_bounds("handoff-continue").unwrap();
        assert!(action.bottom() < px(130.), "{action:?}");
        click(&mut visual, "handoff-continue");
        let Some(Command::Handoff(request)) = next_effect(&mut commands) else {
            panic!("Continue must request one handoff");
        };
        assert_eq!(request.source, "a");
        assert_eq!(request.brief, Brief::Agent);
        assert_eq!(request.successor.provider, "codex");
        assert_eq!(request.successor.cwd, "/work/repo-wt");
        assert_eq!(request.successor.permission, Permission::Ask);
        assert!(request.successor.message.is_empty() && request.successor.model.is_empty());
        // A second click before the controller answers starts nothing.
        click(&mut visual, "handoff-continue");
        assert!(next_effect(&mut commands).is_none());

        // The controller's success: the successor is selected with its
        // takeover message staged, and the source keeps its own draft.
        let prompt = wks_native::launch::handoff::successor_prompt("/h/.workspacer/handoffs/b.md");
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let mut next = view(vec![
                    source("claude"),
                    Session {
                        id: "c".into(),
                        provider: "codex".into(),
                        cwd: "/work/repo-wt".into(),
                        mode: Some("idle".into()),
                        ..Default::default()
                    },
                ]);
                next.sessions.selected = Some("c".into());
                next.launch.spawn_receipt = Some(SpawnReceipt {
                    number: 7,
                    session: Some("c".into()),
                    error: None,
                    unsent_message: Some(prompt.clone()),
                });
                next.launch.handoff_receipt = Some(HandoffReceipt {
                    number: 7,
                    source: "a".into(),
                    provider: "codex".into(),
                    successor: Some("c".into()),
                    brief: Some(Written {
                        path: "/h/.workspacer/handoffs/b.md".into(),
                        fallback: None,
                        kind: Brief::Agent,
                        source_ended: false,
                    }),
                    error: None,
                    switched: false,
                });
                this.update_view(Arc::new(next), window, cx);
            })
        });
        visual.run_until_parked();
        workspace.read_with(&visual, |this, cx| {
            assert_eq!(this.screen, Screen::Conversation);
            assert_eq!(this.composer.read(cx).value().as_ref(), prompt);
            assert_eq!(
                this.unsent().drafts.get("a").map(String::as_str),
                Some("source draft")
            );
            assert!(!this.handoff_busy());
        });
        assert!(
            next_effect(&mut commands).is_none(),
            "nothing is sent for the user"
        );
    }

    /// Any stopped session goes on with any agent this machine can start, a
    /// custom one too; one that cannot be started again has no fresh start.
    #[gpui::test]
    fn a_stopped_pi_session_continues_with_a_custom_agent(cx: &mut TestAppContext) {
        let (workspace, mut visual, mut commands) = fixture(cx);
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                let mut stopped = source("pi");
                stopped.mode = Some("stopped".into());
                let mut view = view(vec![stopped]);
                view.launch.installed = [("antigravity".to_owned(), false)].into();
                let agent = |id: &str, name: &str, found| wks_native::launch::AcpAgentChoice {
                    id: id.into(),
                    name: name.into(),
                    found,
                    ..Default::default()
                };
                view.launch.acp_agents =
                    vec![agent("gem", "Gemini", true), agent("gone", "Gone", false)];
                this.update_view(Arc::new(view), window, cx);
                this.open_feature(Screen::Handoff, window, cx);
                assert_eq!(this.handoff_title(), "Continue with Claude");
                let source = this.selected_session().unwrap();
                let names = this.handoff_others(source).into_iter().map(|h| h.name);
                assert_eq!(names.collect::<Vec<_>>(), ["Claude", "Codex", "Gemini"]);
                assert!(this.handoff_own(source).is_none());
            })
        });
        click(&mut visual, "handoff-way-acp/gem");
        workspace.read_with(&visual, |this, _| {
            assert_eq!(this.handoff_title(), "Continue with Gemini")
        });
        click(&mut visual, "handoff-continue");
        let Some(Command::Handoff(request)) = next_effect(&mut commands) else {
            panic!("Continue must request one handoff");
        };
        assert_eq!(request.brief, Brief::Summary);
        assert_eq!(request.successor.provider, "acp");
        assert_eq!(request.successor.acp_agent, "gem");
    }

    #[gpui::test]
    fn a_sandboxed_codex_session_starts_fresh_at_its_level_or_less(cx: &mut TestAppContext) {
        let (workspace, mut visual, mut commands) = fixture(cx);
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                this.settings.default_codex_access = Permission::FullAccess;
                let mut codex = source("codex");
                codex.permission_mode = "workspace".into();
                this.update_view(Arc::new(view(vec![codex.clone()])), window, cx);
                this.open_feature(Screen::Handoff, window, cx);
                assert_eq!(this.provider, "claude");
                assert_eq!(this.launch_access(), Permission::Ask);
                this.start_summary_handoff(&codex, window, cx);
                assert_eq!(this.provider, "codex");
                assert_eq!(
                    this.access_choices(),
                    [Permission::ReadOnly, Permission::Workspace]
                );
            })
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("access-Full access").is_none());
        click(&mut visual, "access-Read only");
        click(&mut visual, "handoff-continue");
        let Some(Command::Handoff(request)) = next_effect(&mut commands) else {
            panic!("Start fresh must request one handoff");
        };
        assert_eq!(request.successor.permission, Permission::ReadOnly);
    }

    #[gpui::test]
    fn failures_are_shown_and_a_retry_is_one_new_request(cx: &mut TestAppContext) {
        let (workspace, mut visual, mut commands) = fixture(cx);
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                let mut stopped = source("codex");
                stopped.mode = Some("stopped".into());
                stopped.permission_mode = "yolo".into();
                this.update_view(Arc::new(view(vec![stopped])), window, cx);
                this.open_feature(Screen::Handoff, window, cx);
            })
        });
        visual.run_until_parked();
        workspace.read_with(&visual, |this, _| {
            assert_eq!(this.provider, "claude");
            assert_eq!(this.handoff_title(), "Continue with Claude");
            // Bypass intent carries across vocabularies; nothing wider exists.
            assert_eq!(this.permission, Permission::FullAccess);
            // An ended agent cannot take the turn to write its own brief; a
            // cheap model summarizes it instead.
            assert_eq!(this.extras.handoff_brief, Brief::Summary);
        });
        click(&mut visual, "handoff-brief-agent");
        workspace.read_with(&visual, |this, _| {
            assert_eq!(this.extras.handoff_brief, Brief::Summary)
        });
        click(&mut visual, "handoff-continue");
        let Some(Command::Handoff(first)) = next_effect(&mut commands) else {
            panic!("Continue must request a handoff");
        };
        assert_eq!(first.brief, Brief::Summary);
        assert_eq!(first.successor.provider, "claude");
        assert_eq!(first.successor.permission, Permission::FullAccess);

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let mut next = (*this.view).clone();
                next.launch.handoff_receipt = Some(HandoffReceipt {
                    number: 9,
                    source: "a".into(),
                    provider: "claude".into(),
                    successor: None,
                    brief: Some(Written {
                        path: "/h/.workspacer/handoffs/x.md".into(),
                        fallback: None,
                        kind: Brief::Summary,
                        source_ended: false,
                    }),
                    error: Some("profile unavailable".into()),
                    switched: false,
                });
                this.update_view(Arc::new(next), window, cx);
            })
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("handoff-status").is_some());
        workspace.read_with(&visual, |this, _| {
            assert_eq!(this.screen, Screen::Handoff);
            assert!(!this.handoff_busy());
        });
        click(&mut visual, "handoff-continue");
        assert!(matches!(
            next_effect(&mut commands),
            Some(Command::Handoff(_))
        ));
        assert!(next_effect(&mut commands).is_none());
    }

    #[gpui::test]
    fn managers_are_gated_and_a_missing_provider_cannot_be_chosen(cx: &mut TestAppContext) {
        let (workspace, mut visual, mut commands) = fixture(cx);
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                let mut manager = source("claude");
                manager.wake_target = true;
                this.update_view(Arc::new(view(vec![manager])), window, cx);
            })
        });
        click_title_action(&workspace, &mut visual, "open-handoff");
        assert!(visual.debug_bounds("handoff-unavailable").is_some());
        assert!(visual.debug_bounds("handoff-continue").is_none());
        assert!(next_effect(&mut commands).is_none());

        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let mut next = view(vec![source("claude")]);
                next.put_request(wks_native::requests::RequestState {
                    number: 1,
                    request: LaunchRequest::Setup {
                        provider: "codex".into(),
                        check: false,
                    }
                    .into(),
                    loading: false,
                    value: Arc::new(serde_json::json!({
                        "installed":[{"provider":"codex","found":false}]
                    })),
                    error: None,
                });
                this.update_view(Arc::new(next), window, cx);
            })
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("handoff-continue").is_some());
        click(&mut visual, "handoff-continue");
        assert!(
            next_effect(&mut commands).is_none(),
            "missing Codex is not launched"
        );
    }

    fn stopped(id: &str) -> Session {
        let mut s = source("claude");
        s.id = id.into();
        s.mode = Some("stopped".into());
        s
    }

    #[gpui::test]
    fn start_summary_handoff_starts_a_fresh_same_provider_agent(cx: &mut TestAppContext) {
        let (workspace, mut visual, mut commands) = fixture(cx);
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                this.update_view(Arc::new(view(vec![stopped("a")])), window, cx);
                let session = this.selected_session().cloned().unwrap();
                this.start_summary_handoff(&session, window, cx);
            })
        });
        visual.run_until_parked();
        let seen: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
        assert!(seen.iter().any(|c| matches!(c,
            Command::Request(wks_native::requests::ContextRequest::Launch(LaunchRequest::Setup { provider, check: false })) if provider == "claude")));
        workspace.read_with(&visual, |this, _| {
            assert_eq!(this.screen, Screen::Handoff);
            assert_eq!(this.provider, "claude");
            assert!(this.extras.handoff_fresh);
            assert_eq!(this.extras.handoff_brief, Brief::Summary);
            assert_eq!(this.handoff_title(), "Start fresh from a summary");
        });
        // The cross-provider way stays one click away, and back.
        click(&mut visual, "handoff-way-other");
        workspace.read_with(&visual, |this, _| {
            assert_eq!(this.provider, "codex");
            assert!(!this.extras.handoff_fresh);
            assert_eq!(this.handoff_title(), "Continue with Codex");
            assert_eq!(this.extras.handoff_brief, Brief::Summary, "an ended agent");
        });
        click(&mut visual, "handoff-way-fresh");
        workspace.read_with(&visual, |this, _| assert_eq!(this.provider, "claude"));
        click(&mut visual, "handoff-continue");
        let Some(Command::Handoff(request)) = next_effect(&mut commands) else {
            panic!("Start fresh must request one handoff");
        };
        assert_eq!(request.source, "a");
        assert_eq!(request.brief, Brief::Summary);
        assert_eq!(request.successor.provider, "claude");
        assert_eq!(request.successor.cwd, "/work/repo-wt");
        assert!(request.successor.message.is_empty());
        assert!(
            request.successor.resume_session_id.is_none(),
            "never a resume"
        );
        // The progress line names the cheap model, not the source.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let mut next = (*this.view).clone();
                next.launch.handoff = Some(wks_native::launch::handoff::Progress {
                    number: 3,
                    source: "a".into(),
                    provider: "claude".into(),
                    stage: Stage::Brief(Brief::Summary),
                });
                this.update_view(Arc::new(next), window, cx);
            })
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("handoff-status").is_some());
        workspace.read_with(&visual, |this, _| assert!(this.handoff_busy()));
    }

    #[gpui::test]
    fn start_summary_handoff_selects_the_session_first_and_follows_it(cx: &mut TestAppContext) {
        let (workspace, mut visual, mut commands) = fixture(cx);
        let paused = stopped("b");
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                this.update_view(
                    Arc::new(view(vec![source("claude"), paused.clone()])),
                    window,
                    cx,
                );
                this.start_summary_handoff(&paused, window, cx);
            })
        });
        visual.run_until_parked();
        assert!(matches!(
            next_effect(&mut commands),
            Some(Command::Select(id)) if id == "b"
        ));
        workspace.read_with(&visual, |this, _| {
            assert_ne!(
                this.screen,
                Screen::Handoff,
                "not before the selection lands"
            )
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                let mut next = view(vec![source("claude"), paused.clone()]);
                next.sessions.selected = Some("b".into());
                this.update_view(Arc::new(next), window, cx);
            })
        });
        visual.run_until_parked();
        workspace.read_with(&visual, |this, _| {
            assert_eq!(this.screen, Screen::Handoff);
            assert!(this.extras.handoff_fresh && this.extras.summary_pending.is_none());
            assert_eq!(this.extras.handoff_brief, Brief::Summary);
        });
    }

    #[gpui::test]
    fn session_details_offer_a_fresh_start_and_live_sessions_can_pick_the_summary(
        cx: &mut TestAppContext,
    ) {
        let (workspace, mut visual, _commands) = fixture(cx);
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                this.update_view(Arc::new(view(vec![source("codex")])), window, cx);
                this.open_feature(Screen::Session, window, cx);
            })
        });
        click(&mut visual, "fresh-session");
        workspace.read_with(&visual, |this, _| {
            assert_eq!(this.screen, Screen::Handoff);
            assert_eq!(this.provider, "codex");
            assert!(this.extras.handoff_fresh);
            // Starting fresh leaves even a live source's context alone.
            assert_eq!(this.extras.handoff_brief, Brief::Summary);
        });
        // The ordinary entry keeps its cross-provider, agent-written default,
        // and the summary is one of its brief choices.
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.open_feature(Screen::Handoff, window, cx)
            })
        });
        visual.run_until_parked();
        workspace.read_with(&visual, |this, _| {
            assert_eq!(this.provider, "claude");
            assert!(!this.extras.handoff_fresh);
            assert_eq!(this.extras.handoff_brief, Brief::Agent);
        });
        click(&mut visual, "handoff-brief-summary");
        workspace.read_with(&visual, |this, _| {
            assert_eq!(this.extras.handoff_brief, Brief::Summary)
        });
    }

    /// A switch moves what was typed and attached to the new session; the
    /// earlier one keeps nothing, and text typed there later stays there.
    #[gpui::test]
    fn a_switch_takes_the_unsent_text_along(cx: &mut TestAppContext) {
        let (workspace, mut visual, _commands) = fixture(cx);
        let switched = |typed_since: &'static str| {
            let mut next = view(vec![
                source("claude"),
                Session {
                    id: "c".into(),
                    provider: "codex".into(),
                    cwd: "/work/repo-wt".into(),
                    mode: Some("idle".into()),
                    ..Default::default()
                },
            ]);
            next.sessions.selected = Some(if typed_since.is_empty() { "c" } else { "a" }.into());
            next.launch.handoff_receipt = Some(HandoffReceipt {
                number: 7,
                source: "a".into(),
                provider: "codex".into(),
                successor: Some("c".into()),
                brief: None,
                error: None,
                switched: true,
            });
            next
        };
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                this.update_view(Arc::new(view(vec![source("claude")])), window, cx);
                this.composer
                    .update(cx, |c, cx| c.set_value("half a thought", window, cx));
                let file = ("plan.png".to_owned(), "/work/plan.png".to_owned());
                this.unsent_mut()
                    .attachments
                    .entry("a".into())
                    .or_default()
                    .push(file);
                this.update_view(Arc::new(switched("")), window, cx);
            })
        });
        visual.run_until_parked();
        workspace.read_with(&visual, |this, cx| {
            assert_eq!(this.composer.read(cx).value().as_ref(), "half a thought");
            assert!(this.unsent().drafts.get("a").is_none_or(String::is_empty));
            assert!(!this.unsent().attachments.contains_key("a"));
            assert!(this.unsent().attachments.contains_key("c"));
        });
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.update_view(Arc::new(switched("later")), window, cx);
                this.composer
                    .update(cx, |c, cx| c.set_value("later", window, cx));
                this.update_view(Arc::new(switched("later")), window, cx);
            })
        });
        workspace.read_with(&visual, |this, cx| {
            assert_eq!(this.composer.read(cx).value().as_ref(), "later");
            assert_eq!(
                this.unsent().drafts.get("c").map(String::as_str),
                Some("half a thought")
            );
        });
    }

    /// At a usage limit the page starts on the hub's own brief, and Continue
    /// goes on in place.
    #[gpui::test]
    fn a_limited_source_switches_in_place_from_the_quick_summary(cx: &mut TestAppContext) {
        let (workspace, mut visual, mut commands) = fixture(cx);
        let now = timing::now_ms();
        let mut limited = source("claude");
        limited.merge(&serde_json::json!({"lastTurn":{"outcome":"limit","at":now}}));
        assert!(handoff::limited(&limited, now / 1000));
        let mut reset = limited.clone();
        reset.merge(&serde_json::json!({
            "statusLine":{"fiveHourPct":100.0,"fiveHourResetsAt":now / 1000 + 60}}));
        assert!(!handoff::limited(&reset, now / 1000 + 61), "it has reset");
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.demo = false;
                this.update_view(Arc::new(view(vec![limited])), window, cx);
                this.open_feature(Screen::Handoff, window, cx);
            })
        });
        visual.run_until_parked();
        click(&mut visual, "handoff-continue");
        let Some(Command::Handoff(request)) = next_effect(&mut commands) else {
            panic!("Continue must request a handoff");
        };
        assert_eq!((request.brief, request.switch), (Brief::Mechanical, true));
        assert_eq!(request.successor.continues_from.as_deref(), Some("a"));
        assert_eq!(request.successor.label, "Alpha");
    }
}
