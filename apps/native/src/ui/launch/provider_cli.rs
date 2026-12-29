//! Settings → Providers → <provider>: where the provider CLI's binary lives and its
//! Update action. The path is the hub's shared `agents.binaries.<provider>`
//! (see `wks_native::launch::provider_cli`), so every spawn, keep-warm launch
//! and completion the hub starts uses it; version and Update need the hub
//! to be on this machine, and Update runs only on a click.
use super::*;
use wks_native::{
    launch::provider_cli::{self as bins, PROVIDERS},
    launch::requests::provider_cli_update_key,
    launch::state::{CliRelease, CliRow},
    requests::LaunchRequest,
};

/// How often to look for newer provider CLI releases once a check was sent.
const RELEASE_RECHECK: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);
/// How soon to try again while there is no hub to ask.
const RELEASE_RETRY: std::time::Duration = std::time::Duration::from_secs(30);

impl Workspace {
    /// Read each provider CLI's binary (and, on this machine, its version).
    pub(in crate::ui) fn load_provider_clis(&mut self, cx: &mut Context<Self>) {
        if self.demo || !self.view.shell.connected || self.view.loading("provider-clis") {
            return;
        }
        self.request(LaunchRequest::ProviderClis { set: None }, cx);
    }

    /// Ask for the newest provider CLI releases; `false` when it can't be
    /// asked now (no hub, the demo, a check or an update already running).
    pub(in crate::ui) fn check_cli_releases(&mut self, cx: &mut Context<Self>) -> bool {
        let updating = PROVIDERS.iter().any(|p| self.provider_cli_updating(p));
        if self.demo || !self.view.shell.connected || self.view.loading("cli-releases") || updating
        {
            return false;
        }
        self.request(LaunchRequest::CliReleases, cx);
        true
    }

    /// Called by the app with the self-update checks; tests never start it,
    /// so they make no network requests. Shortly after launch, then every few
    /// hours, retrying sooner while there is no hub to ask.
    pub fn start_cli_release_checks(&mut self, cx: &mut Context<Self>) {
        self.extras._cli_release_timer = Some(cx.spawn(async move |this, cx| {
            let mut wait = std::time::Duration::from_secs(10);
            loop {
                cx.background_executor().timer(wait).await;
                let Ok(sent) = this.update(cx, |this, cx| this.check_cli_releases(cx)) else {
                    break;
                };
                wait = if sent { RELEASE_RECHECK } else { RELEASE_RETRY };
            }
        }));
    }

    /// The newest release check's row for `provider`.
    pub(in crate::ui) fn cli_release(&self, provider: &str) -> Option<&CliRelease> {
        self.view.launch.cli_releases.ready()?.row(provider)
    }

    /// The first provider CLI with a newer release, for the sidebar.
    pub(in crate::ui) fn cli_release_behind(&self) -> Option<&CliRelease> {
        self.view.launch.cli_releases.ready()?.first_behind()
    }

    /// The sidebar pill for the first provider CLI behind: its provider,
    /// label and tooltip.
    pub(in crate::ui) fn cli_release_pill(&self) -> Option<(String, &'static str, String)> {
        let release = self.cli_release_behind()?;
        let (label, name) = match release.provider.as_str() {
            "codex" => ("Codex CLI", "Codex CLI"),
            _ => ("Claude CLI", "Claude Code"),
        };
        Some((
            release.provider.clone(),
            label,
            format!(
                "{name} {} is available (you have {}). Click to update.",
                release.latest.as_deref().unwrap_or_default(),
                release.installed.as_deref().unwrap_or_default(),
            ),
        ))
    }

    /// Settings → Providers → that provider's tab, where Update is.
    pub(in crate::ui) fn show_cli_update(
        &mut self,
        provider: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use settings::AgentsTab;
        let asked = provider.to_owned();
        if self.ask_window(window, cx, move |this, window, cx| {
            this.show_cli_update(&asked, window, cx)
        }) {
            return;
        }
        let tab = match provider {
            "codex" => AgentsTab::Codex,
            "antigravity" => AgentsTab::Antigravity,
            _ => AgentsTab::Claude,
        };
        self.settings_section = settings::SettingsSection::Providers;
        self.show_screen(Screen::Settings, window, cx);
        self.select_agents_tab(tab, window, cx);
    }

    fn provider_cli_row(&self, provider: &str) -> Option<&CliRow> {
        self.extras.provider_clis.as_ref()?.row(provider)
    }

    fn provider_clis_writable(&self) -> bool {
        self.view.shell.connected
            && !self.demo
            && self.extras.provider_clis.is_some()
            && !self.view.loading("provider-clis")
    }

    fn binary_input(&self, provider: &str) -> Option<&Entity<InputState>> {
        PROVIDERS
            .iter()
            .position(|p| *p == provider)
            .and_then(|ix| self.extras.binary_inputs.get(ix))
    }

    /// Save the typed path (empty returns to auto-detection). On this
    /// machine a path that can't run is refused here, before the hub sees it.
    fn save_binary_path(&mut self, provider: &'static str, clear: bool, cx: &mut Context<Self>) {
        if !self.provider_clis_writable() {
            return;
        }
        let typed = match (clear, self.binary_input(provider)) {
            (false, Some(input)) => input.read(cx).value().trim().to_owned(),
            _ => String::new(),
        };
        let local = self.provider_cli_row(provider).is_some_and(|r| r.local);
        if local
            && !typed.is_empty()
            && let Err(error) = bins::validate(&typed, bins::home_dir().as_deref())
        {
            self.extras.binary_error = Some((provider.to_owned(), error));
            cx.notify();
            return;
        }
        let saved = self
            .provider_cli_row(provider)
            .map(|r| r.custom_bin.clone())
            .unwrap_or_default();
        self.extras.binary_error = None;
        if typed == saved {
            cx.notify();
            return;
        }
        self.request(
            LaunchRequest::ProviderClis {
                set: Some((provider.to_owned(), typed)),
            },
            cx,
        );
    }

    /// Fold a `provider-clis` reply and finished updates into the view.
    pub(in crate::ui) fn sync_provider_clis(
        &mut self,
        next: &View,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let slot = &next.launch.provider_clis;
        if let Some(state) = slot.status()
            && !state.loading
            && state.number > self.extras.provider_clis_receipt
        {
            self.extras.provider_clis_receipt = state.number;
            let wrote = match state.request {
                LaunchRequest::ProviderClis {
                    set: Some((provider, _)),
                } => Some(provider.clone()),
                _ => None,
            };
            match (state.error, wrote) {
                (None, wrote) => {
                    self.extras.provider_clis = slot.value.clone();
                    if wrote.is_some() {
                        self.extras.binary_error = None;
                    }
                    // Copy each saved path into its field when the hub's value
                    // changed, so typing is never overwritten by a re-read.
                    for (ix, provider) in PROVIDERS.iter().enumerate() {
                        let saved = slot
                            .value
                            .as_ref()
                            .and_then(|report| report.row(provider))
                            .map(|r| r.custom_bin.clone())
                            .unwrap_or_default();
                        if self.extras.binary_applied.get(ix) != Some(&Some(saved.clone()))
                            && let Some(input) = self.extras.binary_inputs.get(ix)
                        {
                            input
                                .update(cx, |input, cx| input.set_value(saved.clone(), window, cx));
                            self.extras.binary_applied[ix] = Some(saved);
                        }
                    }
                }
                (Some(error), Some(provider)) => {
                    self.extras.binary_error = Some((provider, error.to_owned()));
                }
                (Some(_), None) => {}
            }
        }
        for provider in PROVIDERS {
            let key = provider_cli_update_key(provider);
            if let Some(state) = next.launch.cli_update(provider).status()
                && !state.loading
                && state.number
                    > self
                        .extras
                        .provider_cli_update_seen
                        .get(key)
                        .copied()
                        .unwrap_or(0)
            {
                self.extras
                    .provider_cli_update_seen
                    .insert(key, state.number);
                // Read the versions again after an update, and whether
                // it is still behind.
                if !self.view.loading("provider-clis") {
                    self.request(LaunchRequest::ProviderClis { set: None }, cx);
                }
                self.check_cli_releases(cx);
            }
        }
    }

    fn provider_cli_status(&self) -> Option<(String, chrome::Tone)> {
        let state = self.view.launch.provider_clis.status();
        if let Some(state) = state.filter(|s| !s.loading)
            && let Some(error) = state.error
            && matches!(state.request, LaunchRequest::ProviderClis { set: None })
        {
            return Some((
                format!("Couldn't read the provider CLIs: {error}"),
                chrome::Tone::Error,
            ));
        }
        match self.extras.provider_clis {
            Some(_) => None,
            None if self.view.shell.connected && !self.demo => {
                Some(("Looking for the binary…".into(), chrome::Tone::Loading))
            }
            None => Some((
                "Connect to a hub to change this.".into(),
                chrome::Tone::Info,
            )),
        }
    }

    /// The path field, Save and Auto-detect, and what the hub will run.
    pub(in crate::ui) fn render_binary_path(
        &self,
        provider: &'static str,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let writable = self.provider_clis_writable();
        let row = self.provider_cli_row(provider);
        let saved = row.map(|r| r.custom_bin.clone()).unwrap_or_default();
        let local = row.is_some_and(|r| r.local);
        let name = bins::binary_name(provider);
        let status = if let Some((who, error)) = &self.extras.binary_error
            && who == provider
        {
            (error.clone(), chrome::Tone::Error)
        } else if let Some(status) = self.provider_cli_status() {
            status
        } else if let Some(error) = row.and_then(|r| r.error.clone()) {
            let what = match (
                row.and_then(|r| r.source.as_deref()),
                row.and_then(|r| r.env_var.clone()),
            ) {
                (Some("environment"), Some(var)) => format!("{var} on the hub"),
                _ => "The saved path".into(),
            };
            (
                format!(
                    "{what} can't run: {error} New sessions will fail until it is fixed or cleared."
                ),
                chrome::Tone::Error,
            )
        } else {
            let place = if local { "" } else { " on the hub's machine" };
            let auto = row.and_then(|r| r.auto_path.clone());
            let from_env = (row.and_then(|r| r.source.as_deref()) == Some("environment"))
                .then(|| {
                    row.and_then(|r| r.env_var.clone())
                        .zip(row.and_then(|r| r.resolved_path.clone()))
                })
                .flatten();
            match (saved.is_empty(), auto) {
                (true, _) if from_env.is_some() => {
                    let (var, path) = from_env.unwrap_or_default();
                    (
                        format!("Using {path}{place}, from {var}. Enter a path to override it."),
                        chrome::Tone::Info,
                    )
                }
                (true, Some(auto)) => (format!("Auto-detected{place}: {auto}"), chrome::Tone::Info),
                (true, None) => (
                    format!("No `{name}` found on PATH{place}. Enter where it is installed."),
                    chrome::Tone::Warning,
                ),
                (false, Some(auto)) if local => (
                    format!("Using this path. Auto-detect would find {auto}."),
                    chrome::Tone::Info,
                ),
                (false, _) if local => (
                    format!("Using this path. Auto-detect finds no `{name}` on PATH."),
                    chrome::Tone::Info,
                ),
                (false, _) => (format!("Using this path{place}."), chrome::Tone::Info),
            }
        };
        let input = self.binary_input(provider).cloned();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .when_some(input, |d, input| {
                        d.child(
                            div()
                                .debug_selector(move || format!("binary-path-input-{provider}"))
                                .flex_1()
                                .min_w(px(220.))
                                // A flex row the input grows along: its own
                                // `size_full` resolved against this min width
                                // in a real window and stayed 220px wide.
                                .flex()
                                .child(Input::new(&input).flex_1().disabled(!writable)),
                        )
                    })
                    .child(
                        self.button(
                            SharedString::from(format!("binary-path-save-{provider}")),
                            "Save",
                            writable,
                        )
                        .debug_selector(move || format!("binary-path-save-{provider}"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.save_binary_path(provider, false, cx)
                        })),
                    )
                    .child(
                        self.button(
                            SharedString::from(format!("binary-path-clear-{provider}")),
                            "Auto-detect",
                            writable && !saved.is_empty(),
                        )
                        .debug_selector(move || format!("binary-path-clear-{provider}"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.save_binary_path(provider, true, cx)
                        })),
                    ),
            )
            .child(
                div()
                    .debug_selector(move || format!("binary-path-status-{provider}"))
                    .child(chrome::notice_line(status.0, status.1, p)),
            )
    }

    fn provider_cli_updating(&self, provider: &str) -> bool {
        self.view.launch.cli_update(provider).is_loading()
    }

    pub(in crate::ui) fn start_provider_cli_update(
        &mut self,
        provider: &'static str,
        cx: &mut Context<Self>,
    ) {
        let runnable = self
            .provider_cli_row(provider)
            .is_some_and(|r| r.local && r.update.runnable);
        if !runnable
            || self.provider_cli_updating(provider)
            || self.demo
            || !self.view.shell.connected
        {
            return;
        }
        self.request(
            LaunchRequest::ProviderCliUpdate {
                provider: provider.to_owned(),
            },
            cx,
        );
    }

    /// Settings' version line: the installed version beside the newest
    /// release, compared with this Settings read so a CLI that updated itself
    /// since the release check never shows as behind.
    pub(in crate::ui) fn version_line(
        version: &str,
        method: &str,
        release: Option<&CliRelease>,
    ) -> (String, chrome::Tone) {
        let base = format!("Version {version} · installed via {method}.");
        let channel = release.map(|r| r.channel.as_str()).unwrap_or("latest");
        match release.and_then(|r| r.latest.as_deref()) {
            Some(latest) if bins::newer(version, latest) => (
                format!(
                    "{base} {latest} is available on the {channel} channel; sessions already running keep {version} until they restart."
                ),
                chrome::Tone::Warning,
            ),
            Some(_) => (format!("{base} Up to date."), chrome::Tone::Info),
            None => (base, chrome::Tone::Info),
        }
    }

    /// The Update button for a provider CLI row.
    pub(in crate::ui) fn render_provider_cli_update_button(
        &self,
        provider: &'static str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let row = self.provider_cli_row(provider);
        let updating = self.provider_cli_updating(provider);
        let enabled = !updating
            && self.view.shell.connected
            && !self.demo
            && row.is_some_and(|r| r.local && r.update.runnable);
        self.button(
            SharedString::from(format!("harness-update-{provider}")),
            if updating { "Updating…" } else { "Update" },
            enabled,
        )
        .debug_selector(move || format!("harness-update-{provider}"))
        .on_click(cx.listener(move |this, _, _, cx| this.start_provider_cli_update(provider, cx)))
    }

    /// The version, the running/finished update, or the command to copy.
    pub(in crate::ui) fn render_provider_cli_update_status(
        &self,
        provider: &'static str,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = self.palette();
        let row = self.provider_cli_row(provider);
        let update = row.map(|r| &r.update);
        let display = update.map(|u| u.display.clone()).unwrap_or_default();
        let method = update.map(|u| u.method.clone()).unwrap_or_default();
        let runnable = update.is_some_and(|u| u.runnable);
        let is_command = update.is_some_and(|u| u.command);
        let local = row.is_some_and(|r| r.local);
        let slot = self.view.launch.cli_update(provider);
        let state = slot.status();
        let mut lines: Vec<(String, chrome::Tone)> = Vec::new();
        match state {
            Some(state) if state.loading => lines.push((
                format!("Running `{display}`… This can take a few minutes; you can keep working."),
                chrome::Tone::Loading,
            )),
            Some(state) => match state.error {
                Some(error) => lines.push((error.to_owned(), chrome::Tone::Error)),
                None => {
                    let updated = slot.value.as_deref();
                    let after = updated.and_then(|u| u.after.as_deref());
                    let before = updated.and_then(|u| u.before.as_deref());
                    lines.push((
                        match (before, after) {
                            (Some(b), Some(a)) if a == b => format!("Already up to date ({a})."),
                            (Some(b), Some(a)) => format!("Updated to {a} (was {b})."),
                            (None, Some(a)) => format!("Updated to {a}."),
                            _ => {
                                "The update finished, but the new version couldn't be read.".into()
                            }
                        },
                        chrome::Tone::Success,
                    ));
                }
            },
            None => {}
        }
        if state.is_none_or(|s| !s.loading) {
            let version = match (
                row.and_then(|r| r.version.clone()),
                row.and_then(|r| r.version_error.clone()),
            ) {
                (Some(version), _) => Some(Self::version_line(
                    &version,
                    &method,
                    self.cli_release(provider),
                )),
                (None, Some(error)) => Some((
                    format!("Couldn't read the version: {error}"),
                    chrome::Tone::Warning,
                )),
                (None, None) if !local && row.is_some() => Some((
                    "Version and Update are available when the hub runs on this machine."
                        .to_owned(),
                    chrome::Tone::Info,
                )),
                _ => None,
            };
            // A finished update already says the version.
            if state.is_none() {
                lines.extend(version);
            }
            if row.is_some() && !runnable && !display.is_empty() {
                lines.push((
                    if is_command {
                        let place = if local { "" } else { " on the hub's machine" };
                        format!("Update it yourself{place} with: {display}")
                    } else {
                        display.clone()
                    },
                    chrome::Tone::Info,
                ));
            }
        }
        if lines.is_empty()
            && let Some(status) = self.provider_cli_status()
        {
            lines.push(status);
        }
        let copy = (!runnable && is_command && !display.is_empty()).then_some(display);
        div()
            .debug_selector(move || format!("harness-update-status-{provider}"))
            .flex()
            .flex_col()
            .gap_1()
            .children(
                lines
                    .into_iter()
                    .map(|(text, tone)| chrome::notice_line(text, tone, p)),
            )
            .when_some(copy, |d, command| {
                d.child(
                    div().flex().child(
                        self.quiet_button(
                            SharedString::from(format!("harness-update-copy-{provider}")),
                            "Copy command",
                            IconName::Copy,
                            true,
                        )
                        .debug_selector(move || format!("harness-update-copy-{provider}"))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(command.clone()))
                        })),
                    ),
                )
            })
    }
}
