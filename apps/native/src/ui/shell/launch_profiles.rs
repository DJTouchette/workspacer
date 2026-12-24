//! Settings → Agents → Claude → Launch profiles: the hub's Claude profiles
//! (`profiles.*`) edited as typed launch options, a catalog of every other
//! flag, setting and environment variable the CLI accepts, and the profile new
//! Claude sessions launch with (the default one). The argv logic lives in
//! `wks_native::shell::launch_profiles`; this is the form around it.
use super::*;
use gpui::Subscription;
use gpui_component::input::InputEvent;
use gpui_component::{Disableable, switch::Switch};
use std::sync::Arc;
use wks_native::requests::ShellRequest;
use wks_native::shell::launch_profiles::{
    AGENT_TEAMS_ENV, CODE_MODE_ENV, LaunchOptions, Profile, ProfileChange, Profiles, ShareOutcome,
    catalog, env_lines, parse_arg_lines, parse_env_lines,
};

/// The pane's state: the hub's list as last read, the profile shown, and its
/// fields (copied from the hub only when another profile is shown or the hub's
/// copy changed, so a refresh never overwrites an edit in progress).
pub(in crate::ui) struct ProfilePane {
    pub profiles: Option<Arc<Profiles>>,
    pub receipt: u64,
    pub selected: String,
    applied: Option<Profile>,
    name: Entity<InputState>,
    config_dir: Entity<InputState>,
    model: Entity<InputState>,
    fallback_model: Entity<InputState>,
    agent: Entity<InputState>,
    add_dirs: Entity<InputState>,
    allowed_tools: Entity<InputState>,
    disallowed_tools: Entity<InputState>,
    prompt: Entity<InputState>,
    env: Entity<InputState>,
    settings: Entity<InputState>,
    raw: Entity<InputState>,
    search: Entity<InputState>,
    chrome: Option<bool>,
    safe_mode: bool,
    debug: bool,
    /// Why the last save was refused here, before reaching the hub.
    error: String,
    /// The "New profile" form: open, its fields, and whether the new
    /// profile shares the default profile's assets (the default answer).
    pub(in crate::ui) adding: bool,
    pub(in crate::ui) new_name: Entity<InputState>,
    new_dir: Entity<InputState>,
    pub(in crate::ui) share: bool,
    /// The name of a profile just asked for, whose sign-in window opens
    /// once the hub lists it.
    sign_in_after_add: Option<String>,
    /// Why the sign-in window did not open.
    pub sign_in_error: String,
    /// What the last add could not share, said once it is listed.
    pub(in crate::ui) share_note: String,
    /// The account picked on the New session form, for this launch only.
    pub(in crate::ui) launch: Option<String>,
    _watch: Vec<Subscription>,
}

impl ProfilePane {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let mut line = |placeholder: &'static str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let name = line("Profile name");
        let config_dir = line("~/.claude (default config folder)");
        let model = line("Launch dialog's choice (e.g. claude-opus-5-5)");
        let fallback_model = line("None (e.g. claude-sonnet-5-5)");
        let agent = line("None (an agent from .claude/agents)");
        let add_dirs = line("/srv/shared, ~/notes");
        let allowed_tools = line("e.g. Bash(git *) Edit");
        let disallowed_tools = line("e.g. Bash(rm *) WebFetch");
        let search = line("Search flags, settings and environment variables…");
        let new_name = line("Work");
        let new_dir = line("~/.claude-work");
        let mut block = |placeholder: &'static str, rows: usize| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .auto_grow(rows, 12)
                    .placeholder(placeholder)
            })
        };
        let prompt = block("Text added to the end of Claude's system prompt", 2);
        let env = block("NAME=value, one per line", 2);
        let settings = block("{ \"outputStyle\": \"Explanatory\" }", 2);
        let raw = block("One argument per line, e.g.\n--strict-mcp-config", 2);
        let notify = |_: &mut Workspace, _, event: &InputEvent, cx: &mut Context<Workspace>| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        };
        let _watch = vec![
            cx.subscribe(&search, notify),
            cx.subscribe(&env, notify),
            cx.subscribe(&new_name, notify),
        ];
        Self {
            profiles: None,
            receipt: 0,
            selected: String::new(),
            applied: None,
            name,
            config_dir,
            model,
            fallback_model,
            agent,
            add_dirs,
            allowed_tools,
            disallowed_tools,
            prompt,
            env,
            settings,
            raw,
            search,
            chrome: None,
            safe_mode: false,
            debug: false,
            error: String::new(),
            adding: false,
            new_name,
            new_dir,
            share: true,
            sign_in_after_add: None,
            sign_in_error: String::new(),
            share_note: String::new(),
            launch: None,
            _watch,
        }
    }

    /// The profile the next Claude launch uses: the one picked for it while
    /// the hub still has it, else the hub's default one, once read.
    pub fn launch_profile_id(&self) -> Option<String> {
        let profiles = self.profiles.as_ref()?;
        self.launch
            .as_deref()
            .and_then(|id| profiles.get(id))
            .or_else(|| profiles.default_profile())
            .map(|p| p.id.clone())
    }

    /// `profile` as a model list's account: empty for the default one, whose
    /// list is the one read first (`CatalogKey::agent`).
    pub fn catalog_account(&self, profile: &str) -> String {
        let default = self.profiles.as_ref().and_then(|p| p.default_profile());
        if profile.is_empty() || default.is_none_or(|d| d.id == profile) {
            String::new()
        } else {
            profile.to_owned()
        }
    }
}

/// What to say about a shared add that did not fully share: files copied
/// rather than linked (Windows without Developer Mode), or a hub too old to
/// share at all. Empty when everything was linked.
fn share_note(outcome: &ShareOutcome) -> String {
    if outcome.not_shared {
        return "This hub doesn't share folders yet, so the profile was made separate. Update Workspacer on the hub's machine, then create it again to share.".into();
    }
    match outcome.copied.as_slice() {
        [] => String::new(),
        names => {
            let (verb, them) = if names.len() == 1 {
                ("was", "it")
            } else {
                ("were", "them")
            };
            format!(
                "{} {verb} copied, not linked: Windows only lets apps link files with Developer Mode on \
                 (Settings → System → For developers). The profile starts with the same contents, but \
                 later edits to the default profile's won't reach {them}. Folders are shared as usual. \
                 Turn on Developer Mode and create the profile again to link {them}.",
                names.join(" and "),
            )
        }
    }
}

/// Comma- or newline-separated directories.
fn split_dirs(text: &str) -> Vec<String> {
    text.split([',', '\n'])
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(str::to_owned)
        .collect()
}

impl Workspace {
    fn profiles_writable(&self) -> bool {
        self.view.shell.connected
            && !self.demo
            && self.extras.profiles.profiles.is_some()
            && !self.view.loading("claude-profiles")
            && self
                .view
                .may_call(wks_native::kernel::methods::PROFILES_UPDATE)
    }

    pub(in crate::ui) fn change_profiles(&mut self, change: ProfileChange, cx: &mut Context<Self>) {
        if !self.profiles_writable() {
            return;
        }
        self.extras.profiles.error.clear();
        self.extras.profiles.share_note.clear();
        self.request(
            ShellRequest::ClaudeProfiles {
                change: Some(change),
            },
            cx,
        );
    }

    /// A fresh list from the hub: keep the shown profile (or show the one
    /// just added), and copy it into the fields when it is new to them.
    pub(in crate::ui) fn adopt_profiles(
        &mut self,
        profiles: Option<Arc<Profiles>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let before: Vec<String> = self
            .extras
            .profiles
            .profiles
            .iter()
            .flat_map(|p| p.0.iter().map(|p| p.id.clone()))
            .collect();
        self.extras.profiles.profiles = profiles;
        let Some(list) = self.extras.profiles.profiles.clone() else {
            return;
        };
        let added = (!before.is_empty())
            .then(|| list.0.iter().find(|p| !before.contains(&p.id)))
            .flatten();
        if let Some(added) = added {
            self.extras.profiles.selected = added.id.clone();
            self.extras.profiles.share_note = share_note(&list.1);
            // Only the profile this window asked for: another client's add
            // showing up in the same list opens nothing here.
            let pending = self.extras.profiles.sign_in_after_add.take();
            if let Some(name) = pending.filter(|name| *name == added.name) {
                let id = added.id.clone();
                self.open_sign_in_terminal(&id, &name, window, cx);
            }
        } else if list.get(&self.extras.profiles.selected).is_none() {
            self.extras.profiles.selected = list
                .default_profile()
                .map(|p| p.id.clone())
                .unwrap_or_default();
        }
        self.show_profile(window, cx);
    }

    /// Copy the selected profile into the fields, unless they already hold
    /// exactly that stored copy.
    fn show_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = self
            .extras
            .profiles
            .profiles
            .as_ref()
            .and_then(|list| list.get(&self.extras.profiles.selected))
            .cloned()
        else {
            return;
        };
        if self.extras.profiles.applied.as_ref() == Some(&profile) {
            return;
        }
        let options = LaunchOptions::parse(&profile.extra_args);
        let pane = &self.extras.profiles;
        let settings = wks_native::shell::launch_profiles::settings_text(&options.settings);
        for (input, value) in [
            (&pane.name, profile.name.clone()),
            (&pane.config_dir, profile.config_dir.clone()),
            (&pane.model, options.model.clone()),
            (&pane.fallback_model, options.fallback_model.clone()),
            (&pane.agent, options.agent.clone()),
            (&pane.add_dirs, options.add_dirs.join(", ")),
            (&pane.allowed_tools, options.allowed_tools.clone()),
            (&pane.disallowed_tools, options.disallowed_tools.clone()),
            (&pane.prompt, options.append_system_prompt.clone()),
            (&pane.env, env_lines(&options.env)),
            (&pane.settings, settings),
            (&pane.raw, options.raw.join("\n")),
        ] {
            input.update(cx, |i, cx| i.set_value(value, window, cx));
        }
        let pane = &mut self.extras.profiles;
        pane.chrome = options.chrome;
        pane.safe_mode = options.safe_mode;
        pane.debug = options.debug.is_some();
        pane.error.clear();
        pane.applied = Some(profile);
        cx.notify();
    }

    fn select_profile(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.extras.profiles.selected = id;
        self.extras.profiles.applied = None;
        self.show_profile(window, cx);
    }

    /// The fields as launch options (the stored profile's debug filter kept).
    fn profile_draft(&self, cx: &App) -> anyhow::Result<LaunchOptions> {
        let pane = &self.extras.profiles;
        let value = |input: &Entity<InputState>| input.read(cx).value().to_string();
        let stored = pane
            .applied
            .as_ref()
            .map(|p| LaunchOptions::parse(&p.extra_args))
            .unwrap_or_default();
        let settings_text = value(&pane.settings);
        let settings = wks_native::shell::launch_profiles::parse_settings_text(&settings_text)?;
        let options = LaunchOptions {
            model: value(&pane.model).trim().into(),
            fallback_model: value(&pane.fallback_model).trim().into(),
            agent: value(&pane.agent).trim().into(),
            add_dirs: split_dirs(&value(&pane.add_dirs)),
            allowed_tools: value(&pane.allowed_tools).trim().into(),
            disallowed_tools: value(&pane.disallowed_tools).trim().into(),
            append_system_prompt: value(&pane.prompt),
            chrome: pane.chrome,
            safe_mode: pane.safe_mode,
            debug: pane.debug.then(|| stored.debug.clone().unwrap_or_default()),
            env: parse_env_lines(&value(&pane.env))?,
            settings,
            raw: parse_arg_lines(&value(&pane.raw)),
        };
        options.check()?;
        Ok(options)
    }

    fn save_profile(&mut self, cx: &mut Context<Self>) {
        let id = self.extras.profiles.selected.clone();
        if id.is_empty() {
            return;
        }
        match self.profile_draft(cx) {
            Ok(options) => {
                let pane = &self.extras.profiles;
                let name = pane.name.read(cx).value().trim().to_owned();
                let config_dir = pane.config_dir.read(cx).value().trim().to_owned();
                self.change_profiles(
                    ProfileChange::Update {
                        id,
                        name: if name.is_empty() {
                            "Profile".into()
                        } else {
                            name
                        },
                        config_dir,
                        extra_args: options.args(),
                    },
                    cx,
                );
            }
            Err(error) => {
                self.extras.profiles.error = error.to_string();
                cx.notify();
            }
        }
    }

    /// The hub refused a profile change: no sign-in is waiting on it.
    pub(in crate::ui) fn profiles_change_failed(&mut self) {
        self.extras.profiles.sign_in_after_add = None;
    }

    /// Whether this connection may open a sign-in terminal on the hub.
    pub(in crate::ui) fn sign_in_available(&self) -> bool {
        self.view.shell.connected
            && !self.demo
            && self
                .view
                .may_call(wks_native::kernel::methods::TERMINALS_CREATE)
    }

    /// Show or hide the "New profile" form, cleared for a fresh entry.
    pub(in crate::ui) fn toggle_new_profile(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane = &mut self.extras.profiles;
        pane.adding = !pane.adding;
        pane.share = true;
        for input in [pane.new_name.clone(), pane.new_dir.clone()] {
            input.update(cx, |i, cx| i.set_value("", window, cx));
        }
        cx.notify();
    }

    /// Ask the hub for the new profile; its sign-in opens once it is listed.
    pub(in crate::ui) fn create_profile(&mut self, cx: &mut Context<Self>) {
        let pane = &self.extras.profiles;
        let typed = pane.new_name.read(cx).value().trim().to_owned();
        let name = if typed.is_empty() {
            "New profile".to_owned()
        } else {
            typed
        };
        let folder = pane.new_dir.read(cx).value().trim().to_owned();
        let config_dir = if folder.is_empty() {
            wks_native::shell::launch_profiles::suggested_config_dir(&name)
        } else {
            folder
        };
        let share_assets = pane.share;
        let sign_in = self.sign_in_available();
        let pane = &mut self.extras.profiles;
        pane.adding = false;
        pane.sign_in_error.clear();
        pane.sign_in_after_add = sign_in.then(|| name.clone());
        self.change_profiles(
            ProfileChange::Add {
                name,
                config_dir,
                share_assets,
            },
            cx,
        );
    }

    /// The Environment box with one switch turned on (`1`) or off.
    fn toggle_env(
        &mut self,
        name: &'static str,
        on: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.extras.profiles.env.clone();
        let text = input.read(cx).value().to_string();
        let Ok(mut env) = parse_env_lines(&text) else {
            self.extras.profiles.error =
                "Fix the Environment box first (NAME=value per line)".into();
            cx.notify();
            return;
        };
        if on {
            env.insert(name.into(), "1".into());
        } else {
            env.remove(name);
        }
        input.update(cx, |i, cx| i.set_value(env_lines(&env), window, cx));
        cx.notify();
    }

    fn env_switch_on(&self, name: &str, cx: &App) -> bool {
        parse_env_lines(&self.extras.profiles.env.read(cx).value())
            .ok()
            .and_then(|env| env.get(name).cloned())
            .is_some_and(|v| matches!(v.trim(), "1" | "true"))
    }

    /// Add a catalog entry to the box it belongs in, ready for its value.
    fn add_catalog_entry(
        &mut self,
        entry: &'static catalog::Entry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane = &self.extras.profiles;
        let (input, text) = match entry.kind {
            catalog::Kind::Env => {
                let text = pane.env.read(cx).value().to_string();
                if text
                    .lines()
                    .any(|l| l.trim_start().starts_with(&format!("{}=", entry.name)))
                {
                    return;
                }
                let sep = if text.trim().is_empty() { "" } else { "\n" };
                (
                    pane.env.clone(),
                    format!("{}{sep}{}=", text.trim_end(), entry.name),
                )
            }
            catalog::Kind::Flag => {
                let text = pane.raw.read(cx).value().to_string();
                let sep = if text.trim().is_empty() { "" } else { "\n" };
                (
                    pane.raw.clone(),
                    format!("{}{sep}{}", text.trim_end(), entry.name),
                )
            }
            catalog::Kind::Setting => {
                let text = pane.settings.read(cx).value().to_string();
                let Some(text) =
                    wks_native::shell::launch_profiles::with_setting_key(&text, &entry.name)
                else {
                    self.extras.profiles.error =
                        "Fix the Settings box first (one JSON object)".into();
                    cx.notify();
                    return;
                };
                (pane.settings.clone(), text)
            }
        };
        input.update(cx, |i, cx| i.set_value(text, window, cx));
        cx.notify();
    }

    fn profile_status(&self) -> Option<(String, chrome::Tone)> {
        let pane = &self.extras.profiles;
        if !pane.error.is_empty() {
            return Some((pane.error.clone(), chrome::Tone::Error));
        }
        if !pane.sign_in_error.is_empty() {
            return Some((pane.sign_in_error.clone(), chrome::Tone::Error));
        }
        if !pane.share_note.is_empty() && !self.view.loading("claude-profiles") {
            return Some((pane.share_note.clone(), chrome::Tone::Warning));
        }
        if let Some(state) = self.view.shell.claude_profiles.status() {
            if state.loading {
                return Some(("Saving to the hub…".into(), chrome::Tone::Loading));
            }
            if let Some(error) = state.error {
                return Some((
                    format!("The hub did not take the change: {error}"),
                    chrome::Tone::Error,
                ));
            }
        }
        match &pane.profiles {
            Some(_) => None,
            None if self.view.shell.connected && !self.demo => {
                Some(("Reading the hub's profiles…".into(), chrome::Tone::Loading))
            }
            None => Some((
                "Connect to a hub to edit launch profiles.".into(),
                chrome::Tone::Info,
            )),
        }
    }

    pub(in crate::ui) fn render_launch_profiles(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let writable = self.profiles_writable();
        let pane = &self.extras.profiles;
        let label = |text: &'static str| {
            div()
                .text_size(px(scale::CAPTION))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(p.muted))
                .child(text)
        };
        let field = |text: &'static str, selector: &'static str, input: &Entity<InputState>| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .min_w(px(220.))
                .flex_1()
                .child(label(text))
                .child(
                    div()
                        .debug_selector(move || selector.into())
                        .flex()
                        .child(Input::new(input).flex_1().disabled(!writable)),
                )
        };
        let pair = |a: Div, b: Div| div().flex().flex_wrap().gap_3().child(a).child(b);
        let list = pane.profiles.clone();
        let selected = pane.selected.clone();
        let chosen = list.as_ref().and_then(|l| l.get(&selected)).cloned();

        // Which profile, and what to do with it.
        let picker = list.as_ref().map(|list| {
            let options: Vec<(String, String)> = list
                .0
                .iter()
                .map(|p| {
                    let name = if p.name.is_empty() {
                        "Unnamed"
                    } else {
                        &p.name
                    };
                    let label = if p.is_default {
                        format!("{name} · default")
                    } else {
                        name.to_owned()
                    };
                    (p.id.clone(), label)
                })
                .collect();
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(self.segmented_enabled(
                    "launch-profile",
                    options,
                    selected.clone(),
                    !self.view.loading("claude-profiles"),
                    |this, id, window, cx| this.select_profile(id, window, cx),
                    cx,
                ))
                .child(
                    self.button("launch-profile-new", "New profile", writable)
                        .debug_selector(|| "launch-profile-new".into())
                        .on_click(
                            cx.listener(|this, _, window, cx| this.toggle_new_profile(window, cx)),
                        ),
                )
                .when_some(chosen.clone(), |d, chosen| {
                    let (id, name) = (chosen.id.clone(), chosen.name.clone());
                    d.child(
                        self.button(
                            "launch-profile-sign-in",
                            "Sign in…",
                            self.sign_in_available(),
                        )
                        .debug_selector(|| "launch-profile-sign-in".into())
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.extras.profiles.sign_in_error.clear();
                                this.open_sign_in_terminal(&id, &name, window, cx)
                            },
                        )),
                    )
                })
                .when(chosen.as_ref().is_some_and(|c| !c.is_default), |d| {
                    let id = selected.clone();
                    let remove = selected.clone();
                    d.child(
                        self.button("launch-profile-default", "Use for new sessions", writable)
                            .debug_selector(|| "launch-profile-default".into())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.change_profiles(
                                    ProfileChange::SetDefault { id: id.clone() },
                                    cx,
                                );
                            })),
                    )
                    .child(
                        self.danger_button("launch-profile-remove", "Delete", writable)
                            .debug_selector(|| "launch-profile-remove".into())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.change_profiles(
                                    ProfileChange::Remove { id: remove.clone() },
                                    cx,
                                );
                            })),
                    )
                })
        });

        let code_mode = self.env_switch_on(CODE_MODE_ENV, cx);
        let teams = self.env_switch_on(AGENT_TEAMS_ENV, cx);
        let switch_row =
            |id: &'static str, title: &'static str, about: &'static str, switch: Switch| {
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(scale::BODY))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_size(px(scale::META))
                                    .text_color(rgb(p.muted))
                                    .child(about),
                            ),
                    )
                    .child(div().debug_selector(move || id.into()).child(switch))
            };
        let switches = div()
            .flex()
            .flex_col()
            .gap_3()
            .child(switch_row(
                "launch-profile-code-mode",
                "Code Mode (experimental)",
                "Claude writes JavaScript that makes many tool calls in one step (CLAUDE_CODE_EXPERIMENTAL_CODE_MODE). Needs Claude Code 2.1.323+ and a full model name.",
                Switch::new("launch-profile-code-mode-switch")
                    .checked(code_mode)
                    .disabled(!writable)
                    .on_click(cx.listener(|this, checked: &bool, window, cx| {
                        this.toggle_env(CODE_MODE_ENV, *checked, window, cx)
                    })),
            ))
            .child(switch_row(
                "launch-profile-agent-teams",
                "Agent teams (experimental)",
                "Lets Claude run a team of teammates in one session (CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS).",
                Switch::new("launch-profile-agent-teams-switch")
                    .checked(teams)
                    .disabled(!writable)
                    .on_click(cx.listener(|this, checked: &bool, window, cx| {
                        this.toggle_env(AGENT_TEAMS_ENV, *checked, window, cx)
                    })),
            ))
            .child(switch_row(
                "launch-profile-safe-mode",
                "Safe mode",
                "Start without your own hooks, plugins, skills or MCP servers (--safe-mode).",
                Switch::new("launch-profile-safe-mode-switch")
                    .checked(pane.safe_mode)
                    .disabled(!writable)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.extras.profiles.safe_mode = *checked;
                        cx.notify();
                    })),
            ))
            .child(switch_row(
                "launch-profile-debug",
                "Debug logs",
                "Write Claude Code's debug log for each session (--debug).",
                Switch::new("launch-profile-debug-switch")
                    .checked(pane.debug)
                    .disabled(!writable)
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.extras.profiles.debug = *checked;
                        cx.notify();
                    })),
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .text_size(px(scale::BODY))
                            .font_weight(FontWeight::MEDIUM)
                            .child("Claude in Chrome"),
                    )
                    .child(self.segmented_enabled(
                        "launch-profile-chrome",
                        vec![
                            (None, "Default".into()),
                            (Some(true), "On".into()),
                            (Some(false), "Off".into()),
                        ],
                        pane.chrome,
                        writable,
                        |this, value, _, cx| {
                            this.extras.profiles.chrome = value;
                            cx.notify();
                        },
                        cx,
                    )),
            );

        // The catalog: everything else the CLI takes, searchable.
        let query = pane.search.read(cx).value().to_string();
        let hits = catalog::search(&query, 8);
        let results = div()
            .flex()
            .flex_col()
            .gap_1()
            .children(hits.into_iter().enumerate().map(|(ix, entry)| {
                let kind = match entry.kind {
                    catalog::Kind::Flag => "Flag",
                    catalog::Kind::Setting => "Setting",
                    catalog::Kind::Env => "Env",
                };
                div()
                    .id(("launch-catalog", ix))
                    .debug_selector(move || format!("launch-catalog-{ix}"))
                    .flex()
                    .items_start()
                    .gap_3()
                    .py_1()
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
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(scale::OVERLINE))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(p.accent))
                                            .child(kind),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(scale::META))
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(entry.name.clone()),
                                    )
                                    .when(entry.experimental, |d| {
                                        d.child(
                                            div()
                                                .text_size(px(scale::OVERLINE))
                                                .text_color(rgb(p.warning))
                                                .child("Experimental"),
                                        )
                                    })
                                    .when(!entry.value.is_empty(), |d| {
                                        d.child(
                                            div()
                                                .text_size(px(scale::CAPTION))
                                                .text_color(rgb(p.muted))
                                                .child(entry.value.clone()),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(scale::CAPTION))
                                    .text_color(rgb(p.muted))
                                    .child(entry.about.clone()),
                            ),
                    )
                    .child(
                        self.button(
                            SharedString::from(format!("launch-catalog-add-{ix}")),
                            "Add",
                            writable,
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| this.add_catalog_entry(entry, window, cx),
                        )),
                    )
            }));

        // The "New profile" form: a name, its own folder (the sign-in lives
        // there) and whether everything else is shared with the default.
        let new_form = pane.adding.then(|| {
            let typed = pane.new_name.read(cx).value().trim().to_owned();
            let suggestion =
                wks_native::shell::launch_profiles::suggested_config_dir(if typed.is_empty() {
                    "New profile"
                } else {
                    &typed
                });
            let about = if pane.share {
                "Uses the default profile's CLAUDE.md, settings, skills, agents, commands, plugins and project memory. Only the sign-in is separate."
            } else {
                "Starts empty: its own settings, skills and memory, set up separately."
            };
            chrome::card(p)
                .debug_selector(|| "launch-profile-new-form".into())
                .p_3()
                .flex()
                .flex_col()
                .gap_3()
                .child(pair(
                    field("Name", "launch-profile-new-name", &pane.new_name),
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .min_w(px(220.))
                        .flex_1()
                        .child(label("Config folder (its own sign-in lives here)"))
                        .child(
                            div()
                                .debug_selector(|| "launch-profile-new-dir".into())
                                .flex()
                                .child(Input::new(&pane.new_dir).flex_1().disabled(!writable)),
                        )
                        .child(
                            div()
                                .text_size(px(scale::CAPTION))
                                .text_color(rgb(p.muted))
                                .child(format!("Empty: {suggestion}")),
                        ),
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(label("Skills, memory and settings"))
                        .child(self.segmented_enabled(
                            "launch-profile-share",
                            vec![
                                (true, "Same as the default profile".to_owned()),
                                (false, "Separate".to_owned()),
                            ],
                            pane.share,
                            writable,
                            |this, share, _, cx| {
                                this.extras.profiles.share = share;
                                cx.notify();
                            },
                            cx,
                        ))
                        .child(
                            div()
                                .text_size(px(scale::CAPTION))
                                .text_color(rgb(p.muted))
                                .child(about),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            self.primary_button(
                                "launch-profile-create",
                                "Create and sign in",
                                writable,
                            )
                            .debug_selector(|| "launch-profile-create".into())
                            .on_click(cx.listener(|this, _, _, cx| this.create_profile(cx))),
                        )
                        .child(
                            self.button("launch-profile-create-cancel", "Cancel", true)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_new_profile(window, cx)
                                })),
                        ),
                )
        });

        let notes: Vec<&'static str> = self
            .profile_draft(cx)
            .map(|o| o.notes())
            .unwrap_or_default();
        let status = self.profile_status();
        let pane = &self.extras.profiles;

        div()
            .flex()
            .flex_col()
            .gap_3()
            .when_some(picker, |d, picker| d.child(picker))
            .when_some(new_form, |d, form| d.child(form))
            .when(chosen.is_some(), |d| {
                d.child(pair(
                    field("Name", "launch-profile-name", &pane.name),
                    field("Config folder (CLAUDE_CONFIG_DIR)", "launch-profile-config-dir", &pane.config_dir),
                ))
                .child(pair(
                    field("Pin model (--model)", "launch-profile-model", &pane.model),
                    field("Fallback model (--fallback-model)", "launch-profile-fallback", &pane.fallback_model),
                ))
                .child(pair(
                    field("Agent (--agent)", "launch-profile-agent", &pane.agent),
                    field("Extra directories (--add-dir)", "launch-profile-dirs", &pane.add_dirs),
                ))
                .child(pair(
                    field("Allow tools (--allowed-tools)", "launch-profile-allowed", &pane.allowed_tools),
                    field("Deny tools (--disallowed-tools)", "launch-profile-denied", &pane.disallowed_tools),
                ))
                .child(field(
                    "Append to system prompt (--append-system-prompt)",
                    "launch-profile-prompt",
                    &pane.prompt,
                ))
                .child(switches)
                .child(field(
                    "Environment (sent as --settings env; NAME=value per line)",
                    "launch-profile-env",
                    &pane.env,
                ))
                .child(field(
                    "Settings (a JSON object, merged above your user and project settings)",
                    "launch-profile-settings",
                    &pane.settings,
                ))
                .child(field(
                    "Extra arguments (one per line)",
                    "launch-profile-raw",
                    &pane.raw,
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(label("Everything else Claude Code accepts"))
                        .child(
                            div()
                                .debug_selector(|| "launch-catalog-search".into())
                                .flex()
                                .child(Input::new(&pane.search).flex_1()),
                        )
                        .child(results)
                        .child(
                            div()
                                .text_size(px(scale::CAPTION))
                                .text_color(rgb(p.muted))
                                .child(format!(
                                    "Checked against Claude Code {} and its documentation. Flags Workspacer sets on each launch are left out.",
                                    catalog::cli_version()
                                )),
                        ),
                )
                .children(notes.into_iter().map(|note| {
                    chrome::notice_line(note.to_owned(), chrome::Tone::Info, p)
                }))
                .child(
                    div().flex().items_center().gap_2().child(
                        self.primary_button("launch-profile-save", "Save profile", writable)
                            .debug_selector(|| "launch-profile-save".into())
                            .on_click(cx.listener(|this, _, _, cx| this.save_profile(cx))),
                    ),
                )
            })
            .when_some(status, |d, (text, tone)| {
                d.child(
                    div()
                        .debug_selector(|| "launch-profile-status".into())
                        .child(chrome::notice_line(text, tone, p)),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{ShareOutcome, share_note, split_dirs};

    #[test]
    fn a_partial_share_names_the_files_and_the_fix() {
        assert_eq!(share_note(&ShareOutcome::default()), "");
        let both = share_note(&ShareOutcome {
            copied: vec!["CLAUDE.md".into(), "settings.json".into()],
            not_shared: false,
        });
        assert!(both.starts_with("CLAUDE.md and settings.json were copied, not linked"));
        assert!(both.contains("Developer Mode") && both.ends_with("to link them."));
        let one = share_note(&ShareOutcome {
            copied: vec!["CLAUDE.md".into()],
            not_shared: false,
        });
        assert!(one.starts_with("CLAUDE.md was copied") && one.ends_with("to link it."));
        let older = share_note(&ShareOutcome {
            copied: vec![],
            not_shared: true,
        });
        assert!(older.contains("made separate"));
    }

    #[test]
    fn directories_split_on_commas_and_lines() {
        assert_eq!(split_dirs(" /a , ~/b\n/c d,,"), ["/a", "~/b", "/c d"]);
    }
}
