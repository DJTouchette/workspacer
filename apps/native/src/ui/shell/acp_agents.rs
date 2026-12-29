//! Settings → Providers: the agents that speak ACP (`acp.agents`), with a
//! form to add or change one and a test that starts it. What an environment
//! variable is set to is typed here and never shown again.
use super::*;
use std::collections::BTreeSet;
use wks_native::kernel::methods;
use wks_native::requests::ShellRequest;
use wks_native::shell::acp_agents::{
    AcpAgent, AcpChange, Tested, command_problem, parse_args, parse_env,
};
use wks_native::shell::hub_settings::HubChange;

#[derive(Default)]
pub(in crate::ui) struct AcpUi {
    pub form: Option<AcpForm>,
    /// The agent whose Remove was pressed once.
    pub removing: Option<String>,
    /// The hub's list when it was last read.
    applied: Option<Vec<AcpAgent>>,
    /// The last test asked for when the list changed: its answer is about
    /// the agent as it was.
    outdated: u64,
    /// `ShellState::acp_saves` when it was last read.
    saves: u64,
}

pub(in crate::ui) struct AcpForm {
    /// Empty for a new agent.
    pub id: String,
    pub name: Entity<InputState>,
    pub command: Entity<InputState>,
    pub args: Entity<InputState>,
    /// The arguments as the form was opened with; `None` when it cannot
    /// show them.
    args_were: Option<Vec<String>>,
    /// Variables to set, `NAME=value`.
    pub env: Entity<InputState>,
    /// The variables the hub has, and those to remove.
    known: Vec<String>,
    pub unset: BTreeSet<String>,
    pub error: String,
}

impl Workspace {
    /// Follow the hub's list: a saved form is done, and with it every value
    /// typed in it.
    pub(super) fn sync_acp_agents(&mut self, next: &View) {
        let agents = self.hub_value().map(|hub| hub.acp_agents.clone());
        let acp = &mut self.extras.acp;
        if agents.is_some() && acp.applied != agents {
            acp.applied = agents;
            acp.outdated = next.shell.acp_test.number;
        }
        if acp.saves != next.shell.acp_saves {
            acp.saves = next.shell.acp_saves;
            // The values of a variable may be all that changed.
            acp.outdated = next.shell.acp_test.number;
            acp.form = None;
            acp.removing = None;
        }
    }

    pub(in crate::ui) fn open_acp_form(
        &mut self,
        agent: Option<&AcpAgent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let agent = agent.cloned().unwrap_or_default();
        let mut field = |value: String, placeholder: &'static str, lines: Option<usize>| {
            cx.new(|cx| {
                let input = InputState::new(window, cx).placeholder(placeholder);
                match lines {
                    Some(most) => input.auto_grow(2, most),
                    None => input,
                }
                .default_value(value)
            })
        };
        let form = AcpForm {
            args_were: (!agent.args_fixed).then(|| agent.args.clone()),
            name: field(agent.name, "Gemini CLI", None),
            command: field(agent.command, "gemini", None),
            args: field(agent.args.join("\n"), "--experimental-acp", Some(8)),
            env: field(String::new(), "NAME=value", Some(8)),
            id: agent.id,
            known: agent.env,
            unset: BTreeSet::new(),
            error: String::new(),
        };
        form.name.update(cx, |input, cx| input.focus(window, cx));
        self.extras.acp.form = Some(form);
        self.extras.acp.removing = None;
        cx.notify();
    }

    pub(in crate::ui) fn save_acp_form(&mut self, cx: &mut Context<Self>) {
        if !self.hub_writable() {
            return;
        }
        let Some(form) = &mut self.extras.acp.form else {
            return;
        };
        let text = |field: &Entity<InputState>| field.read(cx).value().trim().to_owned();
        let (name, command) = (text(&form.name), text(&form.command));
        let checked = if name.is_empty() {
            Err("Enter a name for the agent".to_owned())
        } else if let Some(problem) = command_problem(&command) {
            Err(problem.to_owned())
        } else {
            parse_env(&form.env.read(cx).value()).map_err(|error| error.to_string())
        };
        let set = match checked {
            Ok(set) => set,
            Err(error) => {
                form.error = error;
                cx.notify();
                return;
            }
        };
        form.error.clear();
        let change = AcpChange::Save {
            id: form.id.clone(),
            name,
            command,
            // Sent only when edited.
            args: form
                .args_were
                .as_ref()
                .map(|were| (were, parse_args(&form.args.read(cx).value())))
                .filter(|(were, args)| *were != args || form.id.is_empty())
                .map(|(_, args)| args),
            set,
            unset: form.unset.iter().cloned().collect(),
        };
        self.change_hub(HubChange::acp_agent(change), cx);
    }

    pub(super) fn render_acp_agents(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let writable = self.hub_writable();
        let agents = self
            .hub_value()
            .map_or(&[][..], |hub| hub.acp_agents.as_slice());
        let editing = self.extras.acp.form.as_ref();
        let adding = editing.is_some_and(|form| form.id.is_empty());
        div()
            .debug_selector(|| "acp-agents".into())
            .flex()
            .flex_col()
            .gap_3()
            .children(agents.iter().enumerate().map(|(at, agent)| {
                match editing.filter(|form| form.id == agent.id) {
                    Some(form) => self.render_acp_form(form, cx),
                    // A save closes the form, so none starts beside an open one.
                    None => self.render_acp_agent(at, agent, writable && editing.is_none(), cx),
                }
            }))
            .children(
                editing
                    .filter(|form| adding || !agents.iter().any(|a| a.id == form.id))
                    .map(|form| self.render_acp_form(form, cx)),
            )
            .when(editing.is_none(), |d| {
                d.child(
                    div().flex().child(
                        self.button("acp-agent-add", "Add an agent", writable)
                            .debug_selector(|| "acp-agent-add".into())
                            .when(writable, |d| {
                                d.on_click(cx.listener(|this, _, window, cx| {
                                    this.open_acp_form(None, window, cx)
                                }))
                            }),
                    ),
                )
            })
            .children(
                self.hub_status(&["/acp"])
                    .map(|(text, tone)| chrome::notice_line(text, tone, p)),
            )
    }

    fn render_acp_agent(
        &self,
        at: usize,
        agent: &AcpAgent,
        writable: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let testing = self.view.shell.acp_test.is_loading();
        let may_test = self.view.shell.connected
            && !self.demo
            && !testing
            && self.view.may_call(methods::LAUNCH_MODELS);
        let removing = self.extras.acp.removing.as_ref() == Some(&agent.id);
        let line = std::iter::once(&agent.command).chain(&agent.args);
        let line: Vec<&str> = line.map(String::as_str).collect();
        let id = |what: &str| SharedString::from(format!("acp-agent-{what}-{at}"));
        let named = |what: &'static str| move || format!("acp-agent-{what}-{at}");
        let (test, edit, remove) = (agent.id.clone(), agent.clone(), agent.id.clone());
        div()
            .debug_selector(named("row"))
            .flex()
            .flex_col()
            .gap_2()
            .pb_3()
            .border_b_1()
            .border_color(rgb(p.border))
            .child(
                div()
                    .text_size(px(scale::BODY))
                    .font_weight(FontWeight::MEDIUM)
                    .child(agent.name.clone()),
            )
            .child(
                div()
                    .font_family(mono_font())
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(line.join(" ")),
            )
            .when(!agent.env.is_empty(), |d| {
                d.child(
                    div()
                        .text_size(px(scale::CAPTION))
                        .text_color(rgb(p.muted))
                        .child(format!("Environment: {}", agent.env.join(", "))),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        self.button(id("test"), "Test", may_test)
                            .debug_selector(named("test"))
                            .when(may_test, |d| {
                                d.on_click(cx.listener(move |this, _, _, cx| {
                                    let id = test.clone();
                                    this.request(ShellRequest::TestAcpAgent { id }, cx);
                                }))
                            }),
                    )
                    .child(
                        self.button(id("edit"), "Edit", writable)
                            .debug_selector(named("edit"))
                            .when(writable, |d| {
                                d.on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_acp_form(Some(&edit), window, cx)
                                }))
                            }),
                    )
                    .child(
                        self.danger_button(
                            id("remove"),
                            if removing { "Remove it" } else { "Remove…" },
                            writable,
                        )
                        .debug_selector(named("remove"))
                        .when(writable, |d| {
                            d.on_click(cx.listener(move |this, _, _, cx| {
                                let id = remove.clone();
                                if this.extras.acp.removing.as_ref() == Some(&id) {
                                    let change = AcpChange::Remove { id };
                                    this.change_hub(HubChange::acp_agent(change), cx);
                                } else {
                                    this.extras.acp.removing = Some(id);
                                    cx.notify();
                                }
                            }))
                        }),
                    )
                    .when(removing, |d| {
                        d.child(
                            self.button(id("keep"), "Keep it", true)
                                .debug_selector(named("keep"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.extras.acp.removing = None;
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .children(
                self.acp_agent_status(agent)
                    .map(|(text, tone)| chrome::notice_line(text, tone, p)),
            )
    }

    /// What the last test of `agent` said, or why the hub cannot start it.
    pub(in crate::ui) fn acp_agent_status(
        &self,
        agent: &AcpAgent,
    ) -> Option<(String, chrome::Tone)> {
        use chrome::Tone;
        let name = &agent.name;
        let test = &self.view.shell.acp_test;
        let mine = matches!(&test.request,
            Some(ShellRequest::TestAcpAgent { id }) if *id == agent.id)
            && test.number > self.extras.acp.outdated;
        if mine {
            if test.is_loading() {
                return Some((format!("Starting {name}…"), Tone::Loading));
            }
            if let Some(error) = test.failure() {
                return Some((format!("{name} does not answer: {error}"), Tone::Error));
            }
            if let Some(Tested { models }) = test.ready() {
                let offers = match models.as_slice() {
                    [] => String::new(),
                    [one] => format!(" It offers {one}."),
                    [first, .., last] => {
                        format!(" It offers {} models, {first} to {last}.", models.len())
                    }
                };
                return Some((format!("{name} answers.{offers}"), Tone::Success));
            }
        }
        // As the hub last looked for its command.
        let known = self.view.launch.acp_agents.iter();
        known
            .filter(|a| a.id == agent.id && (a.problem.is_some() || !a.found))
            .map(|a| (crate::ui::launch::acp_agent_detail(a), Tone::Warning))
            .next()
    }

    fn render_acp_form(&self, form: &AcpForm, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let writable = self.hub_writable();
        let note = |text: &'static str| {
            div()
                .text_size(px(scale::CAPTION))
                .text_color(rgb(p.muted))
                .child(text)
        };
        let field = |label: &'static str, name: &'static str, input: &Entity<InputState>| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(px(scale::CAPTION))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(p.muted))
                        .child(label),
                )
                .child(
                    div()
                        .debug_selector(move || format!("acp-form-{name}"))
                        .flex()
                        .child(Input::new(input).flex_1().disabled(!writable)),
                )
        };
        let known = form.known.iter().enumerate().map(|(at, name)| {
            let gone = form.unset.contains(name);
            let toggled = name.clone();
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .font_family(mono_font())
                        .text_size(px(scale::CAPTION))
                        .when(gone, |d| d.text_color(rgb(p.muted)).line_through())
                        .child(format!("{name}=••••••")),
                )
                .child(
                    self.button(
                        SharedString::from(format!("acp-form-unset-{at}")),
                        if gone { "Keep" } else { "Remove" },
                        writable,
                    )
                    .debug_selector(move || format!("acp-form-unset-{at}"))
                    .when(writable, |d| {
                        d.on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(form) = &mut this.extras.acp.form
                                && !form.unset.remove(&toggled)
                            {
                                form.unset.insert(toggled.clone());
                            }
                            cx.notify();
                        }))
                    }),
                )
        });
        div()
            .debug_selector(|| "acp-form".into())
            .flex()
            .flex_col()
            .gap_3()
            .child(field("Name", "name", &form.name))
            .child(field("Command", "command", &form.command).child(note(
                "On the hub's machine: a name on its PATH, an absolute path or ~/…. No shell runs it.",
            )))
            .child(match form.args_were {
                Some(_) => field("Arguments", "args", &form.args)
                    .child(note("One per line, without quotes.")),
                None => note(
                    "Its arguments do not fit one per line. They stay as they are; change them in config.yaml.",
                ),
            })
            .children(known)
            .child(field("Environment", "env", &form.env).child(note(
                "NAME=value, one per line, to add a variable or replace its value. Values are kept in config.yaml on the hub's machine and are not shown again here.",
            )))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        self.primary_button("acp-form-save", "Save", writable)
                            .debug_selector(|| "acp-form-save".into())
                            .when(writable, |d| {
                                d.on_click(cx.listener(|this, _, _, cx| this.save_acp_form(cx)))
                            }),
                    )
                    .child(
                        self.button("acp-form-cancel", "Cancel", true)
                            .debug_selector(|| "acp-form-cancel".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.extras.acp.form = None;
                                cx.notify();
                            })),
                    ),
            )
            .when(!form.error.is_empty(), |d| {
                d.child(chrome::notice_line(
                    form.error.clone(),
                    chrome::Tone::Error,
                    p,
                ))
            })
    }
}
