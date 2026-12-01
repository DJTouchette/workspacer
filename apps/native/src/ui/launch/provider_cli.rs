//! Settings → Providers → <provider>: where the provider CLI's binary lives and its
//! Update action. The path is the hub's shared `agents.binaries.<provider>`
//! (see `wks_native::launch::provider_cli`), so every spawn, keep-warm launch
//! and completion the hub starts uses it; version and Update need the hub
//! to be on this machine, and Update runs only on a click.
use super::*;
use serde_json::Value;
use wks_native::{
    features::{Request, provider_cli_update_key},
    launch::provider_cli::{self as bins, PROVIDERS},
};

impl Workspace {
    /// Read each provider CLI's binary (and, on this machine, its version).
    pub(in crate::ui) fn load_provider_clis(&mut self, cx: &mut Context<Self>) {
        if self.demo
            || !self.view.shell.connected
            || self
                .view
                .requests
                .get("provider-clis")
                .is_some_and(|s| s.loading)
        {
            return;
        }
        self.request(Request::ProviderClis { set: None }, cx);
    }

    fn provider_cli_row(&self, provider: &str) -> Option<&Value> {
        self.extras
            .provider_clis
            .as_ref()?
            .as_array()?
            .iter()
            .find(|row| row["provider"] == provider)
    }

    fn provider_clis_writable(&self) -> bool {
        self.view.shell.connected
            && !self.demo
            && self.extras.provider_clis.is_some()
            && !self
                .view
                .requests
                .get("provider-clis")
                .is_some_and(|s| s.loading)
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
        let local = self
            .provider_cli_row(provider)
            .is_some_and(|r| r["local"] == true);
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
            .and_then(|r| r["customBin"].as_str())
            .unwrap_or("")
            .to_owned();
        self.extras.binary_error = None;
        if typed == saved {
            cx.notify();
            return;
        }
        self.request(
            Request::ProviderClis {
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
        if let Some(state) = next.requests.get("provider-clis")
            && !state.loading
            && state.number > self.extras.provider_clis_receipt
        {
            self.extras.provider_clis_receipt = state.number;
            let wrote = match &state.request {
                Request::ProviderClis {
                    set: Some((provider, _)),
                } => Some(provider.clone()),
                _ => None,
            };
            match (&state.error, wrote) {
                (None, wrote) => {
                    self.extras.provider_clis = Some((*state.value).clone());
                    if wrote.is_some() {
                        self.extras.binary_error = None;
                    }
                    // Copy each saved path into its field when the hub's value
                    // changed, so typing is never overwritten by a re-read.
                    for (ix, provider) in PROVIDERS.iter().enumerate() {
                        let saved = state
                            .value
                            .as_array()
                            .and_then(|rows| rows.iter().find(|r| r["provider"] == *provider))
                            .and_then(|r| r["customBin"].as_str())
                            .unwrap_or("")
                            .to_owned();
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
                    self.extras.binary_error = Some((provider, error.clone()));
                }
                (Some(_), None) => {}
            }
        }
        for provider in PROVIDERS {
            let key = provider_cli_update_key(provider);
            if let Some(state) = next.requests.get(key)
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
                // Read the versions again after an update.
                if !self
                    .view
                    .requests
                    .get("provider-clis")
                    .is_some_and(|s| s.loading)
                {
                    self.request(Request::ProviderClis { set: None }, cx);
                }
            }
        }
    }

    fn provider_cli_status(&self) -> Option<(String, chrome::Tone)> {
        let state = self.view.requests.get("provider-clis");
        if let Some(state) = state.filter(|s| !s.loading)
            && let Some(error) = &state.error
            && matches!(state.request, Request::ProviderClis { set: None })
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
        let saved = row
            .and_then(|r| r["customBin"].as_str())
            .unwrap_or("")
            .to_owned();
        let local = row.is_some_and(|r| r["local"] == true);
        let text = |key: &str| row.and_then(|r| r[key].as_str()).map(str::to_owned);
        let name = bins::binary_name(provider);
        let status = if let Some((who, error)) = &self.extras.binary_error
            && who == provider
        {
            (error.clone(), chrome::Tone::Error)
        } else if let Some(status) = self.provider_cli_status() {
            status
        } else if let Some(error) = text("error") {
            let what = match (text("source").as_deref(), text("envVar")) {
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
            let auto = text("autoPath");
            let from_env = (text("source").as_deref() == Some("environment"))
                .then(|| text("envVar").zip(text("resolvedPath")))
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
        self.view
            .requests
            .get(provider_cli_update_key(provider))
            .is_some_and(|s| s.loading)
    }

    pub(in crate::ui) fn start_provider_cli_update(
        &mut self,
        provider: &'static str,
        cx: &mut Context<Self>,
    ) {
        let runnable = self
            .provider_cli_row(provider)
            .is_some_and(|r| r["local"] == true && r["update"]["runnable"] == true);
        if !runnable
            || self.provider_cli_updating(provider)
            || self.demo
            || !self.view.shell.connected
        {
            return;
        }
        self.request(
            Request::ProviderCliUpdate {
                provider: provider.to_owned(),
            },
            cx,
        );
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
            && row.is_some_and(|r| r["local"] == true && r["update"]["runnable"] == true);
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
        let text = |key: &str| row.and_then(|r| r[key].as_str()).map(str::to_owned);
        let update = row.map(|r| &r["update"]);
        let display = update
            .and_then(|u| u["display"].as_str())
            .unwrap_or("")
            .to_owned();
        let method = update
            .and_then(|u| u["method"].as_str())
            .unwrap_or("")
            .to_owned();
        let runnable = update.is_some_and(|u| u["runnable"] == true);
        let is_command = update.is_some_and(|u| u["command"] == true);
        let local = row.is_some_and(|r| r["local"] == true);
        let state = self.view.requests.get(provider_cli_update_key(provider));
        let mut lines: Vec<(String, chrome::Tone)> = Vec::new();
        match state {
            Some(state) if state.loading => lines.push((
                format!("Running `{display}`… This can take a few minutes; you can keep working."),
                chrome::Tone::Loading,
            )),
            Some(state) => match &state.error {
                Some(error) => lines.push((error.clone(), chrome::Tone::Error)),
                None => {
                    let after = state.value["after"].as_str();
                    let before = state.value["before"].as_str();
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
            let version = match (text("version"), text("versionError")) {
                (Some(version), _) => Some((
                    format!("Version {version} · installed via {method}."),
                    chrome::Tone::Info,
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
