//! Hub settings that used to live only in `config.yaml`: keep-warm
//! (`claude.keepWarm`), worktree artifact cleanup (`agents.artifactCleanup`),
//! the assistant's provider and the hub's startup
//! checks. The hub runs all of them, so they are its shared settings, read
//! and verified on readback like child access (see `wks_native::shell::hub_settings`).
use super::*;
use gpui_component::{Disableable, switch::Switch};
use wks_native::kernel::methods;
use wks_native::requests::{ShellRequest, WorkspaceRequest};
use wks_native::shell::hub_settings::{
    AssistantAgent, DIAGNOSE_CLAUDE_MODELS, DIAGNOSE_PROVIDERS, HubChange, HubSettings, JIRA_APIS,
    JiraSettings, KEEP_WARM_PROVIDERS, MANAGER_PROVIDERS, parse_jira_projects, shift_daily_at,
};

const INTERVALS: [f64; 6] = [1., 2., 3., 5., 8., 12.];
const MIN_AGES: [f64; 4] = [1., 2., 6., 24.];

fn hours_label(hours: f64) -> String {
    if hours == 24. {
        "1 day".into()
    } else if hours.fract() == 0. {
        format!("{hours:.0} h")
    } else {
        format!("{hours} h")
    }
}

/// Presets plus a configured value they do not list (shown, never replaced).
fn hour_options(presets: &[f64], current: f64) -> Vec<(f64, String)> {
    let mut options: Vec<(f64, String)> = presets.iter().map(|h| (*h, hours_label(*h))).collect();
    if current.is_finite() && current >= 0. && !presets.contains(&current) {
        options.push((current, hours_label(current)));
        options.sort_by(|a, b| a.0.total_cmp(&b.0));
    }
    options
}

fn provider_label(provider: &Provider) -> &'static str {
    match provider {
        Provider::Claude => "Claude",
        Provider::Codex => "Codex",
        Provider::Antigravity => "Antigravity",
        Provider::Copilot => "Copilot",
        _ => "Other",
    }
}

/// A switch and what it does, one of several in a group.
fn switch_row(switch: Switch, label: &'static str, id: &'static str) -> Div {
    div()
        .debug_selector(move || id.into())
        .flex()
        .items_center()
        .gap_3()
        .child(switch)
        .child(div().text_size(px(scale::META)).child(label))
}

impl Workspace {
    pub(in crate::ui) fn hub_value(&self) -> Option<&HubSettings> {
        self.extras.hub_settings.as_deref()
    }

    pub(super) fn hub_writable(&self) -> bool {
        self.view.shell.connected
            && !self.demo
            && self.hub_value().is_some()
            && !self.view.loading("hub-settings")
    }

    pub(super) fn change_hub(&mut self, change: HubChange, cx: &mut Context<Self>) {
        if !self.hub_writable() {
            return;
        }
        self.request(ShellRequest::HubSettings { set: Some(change) }, cx);
    }

    /// The status for one group: a failed write shows only under the group
    /// whose setting it was; reading and offline show under every group.
    pub(super) fn hub_status(&self, prefixes: &[&str]) -> Option<(String, chrome::Tone)> {
        let state = self.view.shell.hub_settings.status();
        if let Some(state) = state.filter(|s| !s.loading)
            && let Some(error) = state.error
        {
            let mine = match state.request {
                ShellRequest::HubSettings { set: Some(change) } => {
                    prefixes.iter().any(|p| change.touches(p))
                }
                // A failed read leaves every group unknown.
                _ => true,
            };
            if mine {
                return Some((
                    format!("Couldn't reach the hub's setting: {error}"),
                    chrome::Tone::Error,
                ));
            }
        }
        match self.hub_value() {
            Some(_) => None,
            None if self.view.shell.connected && !self.demo => {
                Some(("Reading the hub's setting…".into(), chrome::Tone::Loading))
            }
            None => Some((
                "Connect to a hub to change this.".into(),
                chrome::Tone::Info,
            )),
        }
    }

    pub(super) fn hub_bool(&self, read: fn(&HubSettings) -> bool) -> Option<bool> {
        self.hub_value().map(read)
    }

    /// A switch bound to one boolean the snapshot reports at `read`, saved
    /// to the config at `write`.
    fn hub_switch(
        &self,
        id: &'static str,
        read: fn(&HubSettings) -> bool,
        write: &'static str,
        tooltip: &'static str,
        cx: &mut Context<Self>,
    ) -> Switch {
        Switch::new(id)
            .checked(self.hub_bool(read) == Some(true))
            .disabled(!self.hub_writable())
            .tooltip(tooltip)
            .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                this.change_hub(HubChange::new(write, *checked), cx);
            }))
    }

    fn hub_note(&self, prefixes: &[&str], text: Option<(String, chrome::Tone)>) -> Option<Div> {
        let p = self.palette();
        self.hub_status(prefixes)
            .or(text)
            .map(|(text, tone)| div().child(chrome::notice_line(text, tone, p)))
    }

    pub(in crate::ui) fn labelled(&self, label: &'static str, control: impl IntoElement) -> Div {
        let p = self.palette();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .child(
                div()
                    .w(px(96.))
                    .flex_shrink_0()
                    .text_size(px(scale::META))
                    .text_color(rgb(p.muted))
                    .child(label),
            )
            .child(control)
    }

    pub(in crate::ui) fn render_keep_warm(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let writable = self.hub_writable();
        let warm = self.hub_value().map(|v| v.keep_warm.clone());
        let enabled = self.hub_bool(|s| s.keep_warm.enabled) == Some(true);
        let providers: Vec<String> = warm
            .as_ref()
            .map(|w| w.providers.clone())
            .unwrap_or_default();
        let has = |id: &str| providers.iter().any(|p| p == id);
        let chosen = match (has("claude"), has("codex")) {
            (true, true) => "both",
            (false, true) => "codex",
            _ => "claude",
        };
        let mode = warm
            .as_ref()
            .map_or_else(|| "auto".to_owned(), |w| w.mode.clone());
        let interval = warm.as_ref().map_or(5., |w| w.interval_hours);
        let daily_at = warm
            .as_ref()
            .map_or_else(|| "08:00".to_owned(), |w| w.daily_at.clone());
        let settings_enabled = writable && enabled;

        let mode_detail = match mode.as_str() {
            "interval" => Some(
                self.labelled(
                    "Check every",
                    self.segmented_enabled(
                        "keep-warm-interval",
                        hour_options(&INTERVALS, interval),
                        interval,
                        settings_enabled,
                        |this, hours, _, cx| {
                            this.change_hub(
                                HubChange::new("/claude/keepWarm/intervalHours", hours),
                                cx,
                            )
                        },
                        cx,
                    ),
                )
                .into_any_element(),
            ),
            "daily" => {
                let earlier = shift_daily_at(&daily_at, -1);
                let later = shift_daily_at(&daily_at, 1);
                Some(
                    self.labelled(
                        "Check at",
                        div()
                            .debug_selector(|| "keep-warm-daily-at".into())
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                self.icon_button(
                                    "keep-warm-earlier",
                                    "An hour earlier",
                                    IconName::Minus,
                                    settings_enabled,
                                )
                                .when(settings_enabled, |d| {
                                    d.on_click(cx.listener(move |this, _, _, cx| {
                                        this.change_hub(
                                            HubChange::new(
                                                "/claude/keepWarm/dailyAt",
                                                earlier.clone(),
                                            ),
                                            cx,
                                        )
                                    }))
                                }),
                            )
                            .child(
                                div()
                                    .min_w(px(52.))
                                    .flex()
                                    .justify_center()
                                    .text_size(px(scale::BODY))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(if settings_enabled {
                                        p.text
                                    } else {
                                        p.disabled
                                    }))
                                    .child(daily_at.clone()),
                            )
                            .child(
                                self.icon_button(
                                    "keep-warm-later",
                                    "An hour later",
                                    IconName::Plus,
                                    settings_enabled,
                                )
                                .when(settings_enabled, |d| {
                                    d.on_click(cx.listener(move |this, _, _, cx| {
                                        this.change_hub(
                                            HubChange::new(
                                                "/claude/keepWarm/dailyAt",
                                                later.clone(),
                                            ),
                                            cx,
                                        )
                                    }))
                                }),
                            )
                            .child(
                                div()
                                    .text_size(px(scale::CAPTION))
                                    .text_color(rgb(p.muted))
                                    .child("hub machine's local time"),
                            ),
                    )
                    .into_any_element(),
                )
            }
            _ => None,
        };

        let summary = match (enabled, mode.as_str()) {
            (false, _) => (
                "Off: windows start with your first message.".to_owned(),
                chrome::Tone::Info,
            ),
            (true, "interval") => (
                format!(
                    "On: every {} the hub starts a window for any provider whose window has lapsed.",
                    hours_label(interval)
                ),
                chrome::Tone::Success,
            ),
            (true, "daily") => (
                format!(
                    "On: at {daily_at} each day the hub starts a window for any provider whose window has lapsed."
                ),
                chrome::Tone::Success,
            ),
            (true, _) => (
                "On: the hub starts a new window as soon as one lapses.".to_owned(),
                chrome::Tone::Success,
            ),
        };

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .debug_selector(|| "keep-warm-switch".into())
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(self.hub_switch(
                        "settings-keep-warm",
                        |s| s.keep_warm.enabled,
                        "/claude/keepWarm/enabled",
                        "Keep usage windows warm",
                        cx,
                    ))
                    .child(
                        div()
                            .text_size(px(scale::META))
                            .child("Keep usage windows warm"),
                    ),
            )
            .child(self.labelled(
                "Providers",
                self.segmented_enabled(
                    "keep-warm-providers",
                    vec![
                        ("claude", "Claude".into()),
                        ("codex", "Codex".into()),
                        ("both", "Both".into()),
                    ],
                    chosen,
                    settings_enabled,
                    |this, choice, _, cx| {
                        let list: Vec<&str> = match choice {
                            "both" => KEEP_WARM_PROVIDERS.iter().map(Provider::as_str).collect(),
                            one => vec![one],
                        };
                        this.change_hub(HubChange::new("/claude/keepWarm/providers", list), cx)
                    },
                    cx,
                ),
            ))
            .child(self.labelled(
                "When",
                self.segmented_enabled(
                    "keep-warm-mode",
                    vec![
                        ("auto", "When a window lapses".into()),
                        ("interval", "On an interval".into()),
                        ("daily", "Once a day".into()),
                    ],
                    match mode.as_str() {
                        "interval" => "interval",
                        "daily" => "daily",
                        _ => "auto",
                    },
                    settings_enabled,
                    |this, mode, _, cx| {
                        this.change_hub(HubChange::new("/claude/keepWarm/mode", mode), cx)
                    },
                    cx,
                ),
            ))
            .children(mode_detail)
            .children(self.hub_note(&["/claude/keepWarm"], Some(summary)))
    }

    pub(in crate::ui) fn render_artifact_cleanup(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let writable = self.hub_writable();
        let cleanup = self.hub_value().map(|v| v.artifact_cleanup.clone());
        let enabled = self.hub_bool(|s| s.artifact_cleanup.enabled) == Some(true);
        let min_age = cleanup.as_ref().map_or(1., |c| c.min_age_hours);
        let root = cleanup
            .as_ref()
            .map(|c| c.worktree_root.clone())
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| "~/.workspacer/worktrees".into());
        let summary = if enabled {
            (
                format!(
                    "On: every 15 minutes, worktrees under {root} idle for {} or more.",
                    hours_label(min_age)
                ),
                chrome::Tone::Info,
            )
        } else {
            (
                "Off: run `workspacer cleanup-agents` to clean up by hand.".to_owned(),
                chrome::Tone::Info,
            )
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .debug_selector(|| "artifact-cleanup-switch".into())
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(self.hub_switch(
                        "settings-artifact-cleanup",
                        |s| s.artifact_cleanup.enabled,
                        "/agents/artifactCleanup/enabled",
                        "Clean up stopped sessions' build output",
                        cx,
                    ))
                    .child(
                        div()
                            .text_size(px(scale::META))
                            .child("Clean up stopped sessions' build output"),
                    ),
            )
            .child(self.labelled(
                "Idle for",
                self.segmented_enabled(
                    "artifact-cleanup-age",
                    hour_options(&MIN_AGES, min_age),
                    min_age,
                    writable && enabled,
                    |this, hours, _, cx| {
                        this.change_hub(
                            HubChange::new("/agents/artifactCleanup/minAgeHours", hours),
                            cx,
                        )
                    },
                    cx,
                ),
            ))
            .children(self.hub_note(&["/agents/artifactCleanup"], Some(summary)))
            .child(
                div()
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child("Only recognised output beside its project file is removed (node_modules next to package.json, target next to Cargo.toml, and similar). Worktrees, branches, source and tracked files are never touched."),
            )
    }

    pub(in crate::ui) fn fleet_access_parts(&self, cx: &mut Context<Self>) -> (Div, Option<Div>) {
        let on = self.hub_bool(|s| s.fleet_full_access) == Some(true);
        let switch = div()
            .debug_selector(|| "fleet-access-switch".into())
            .flex_shrink_0()
            .child(self.hub_switch(
                "settings-fleet-access",
                |s| s.fleet_full_access,
                "/agents/fleetFullAccess",
                "Fleet workers start with full access",
                cx,
            ));
        let note = self.hub_note(
            &["/agents/fleetFullAccess"],
            Some(if on {
                (
                    "On: the Fleet Manager and its workers skip provider approval prompts.".into(),
                    chrome::Tone::Warning,
                )
            } else {
                (
                    "Off: Fleet workers follow Child sessions start with full access.".into(),
                    chrome::Tone::Info,
                )
            }),
        );
        (switch, note)
    }

    pub(in crate::ui) fn render_manager_provider(&self, cx: &mut Context<Self>) -> Div {
        let settings = self.hub_value();
        let current = settings.map_or(AssistantAgent::Provider(Provider::Claude), |v| {
            v.assistant.clone()
        });
        let mut options: Vec<(AssistantAgent, String)> = MANAGER_PROVIDERS
            .iter()
            .map(|id| {
                let label = provider_label(id).to_owned();
                (AssistantAgent::Provider(id.clone()), label)
            })
            .chain(settings.into_iter().flat_map(|v| {
                let agents = v.acp_agents.iter();
                agents.map(|a| (AssistantAgent::Custom(a.id.clone()), a.name.clone()))
            }))
            .collect();
        // Chosen, and gone from the list since.
        if let AssistantAgent::Custom(id) = &current
            && !options.iter().any(|(agent, _)| *agent == current)
        {
            options.push((current.clone(), format!("{id} (removed)")));
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(self.segmented_enabled(
                "manager-provider",
                options,
                current,
                self.hub_writable(),
                |this, agent, _, cx| this.change_hub(HubChange::assistant(&agent), cx),
                cx,
            ))
            .children(self.hub_note(
                &["/agents/managerProvider", "/agents/lookout/provider"],
                None,
            ))
    }

    fn diagnose_value(&self, key: &str) -> String {
        self.hub_value()
            .map(|v| match key {
                "provider" => v.diagnose_provider.clone(),
                _ => v.diagnose_claude_model.clone(),
            })
            .unwrap_or_default()
    }

    fn diagnose_segmented(
        &self,
        id: &'static str,
        pointer: &'static str,
        presets: &[&'static str],
        current: String,
        label: fn(&str) -> String,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut ids: Vec<String> = presets.iter().map(|p| (*p).to_owned()).collect();
        if !ids.contains(&current) {
            ids.push(current.clone());
        }
        let selected = ids.iter().position(|i| *i == current).unwrap_or(0);
        let options = ids
            .iter()
            .enumerate()
            .map(|(ix, id)| (ix, label(id)))
            .collect();
        self.segmented_enabled(
            id,
            options,
            selected,
            self.hub_writable(),
            move |this, ix: usize, _, cx| {
                if let Some(value) = ids.get(ix) {
                    this.change_hub(HubChange::new(pointer, value.clone()), cx)
                }
            },
            cx,
        )
    }

    fn diagnose_claude_label(id: &str) -> String {
        match id {
            "" => "Default".into(),
            id => wks_native::launch::model_catalog::model_display_name(id),
        }
    }

    /// General tab: which harness diagnoses errors, with a hint pointing to
    /// the Claude tab for Claude's diagnose model.
    pub(in crate::ui) fn render_diagnose_provider(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let provider = self.diagnose_value("provider");
        // The hint names the model in a sentence, so the default reads as the
        // model it resolves to rather than "Default".
        let claude_model = match self.diagnose_value("claudeModel").as_str() {
            "" => wks_native::launch::model_catalog::model_display_name("sonnet"),
            id => wks_native::launch::model_catalog::model_display_name(id),
        };
        let harness = self.diagnose_segmented(
            "diagnose-provider",
            "/agents/diagnose/provider",
            &DIAGNOSE_PROVIDERS,
            provider,
            |id| match id {
                "" => "Same as the error".into(),
                id => provider_label(&Provider::from(id)).into(),
            },
            cx,
        );
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(harness)
            .child(
                div()
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(format!(
                        "Claude diagnoses use {claude_model} (change in the Claude tab)."
                    )),
            )
            .children(self.hub_note(&["/agents/diagnose"], None))
    }

    /// Claude tab: which Claude model explains errors (`agents.diagnose.models.claude`).
    pub(in crate::ui) fn render_diagnose_claude_model(&self, cx: &mut Context<Self>) -> Div {
        let claude = self.diagnose_segmented(
            "diagnose-claude-model",
            "/agents/diagnose/models/claude",
            &DIAGNOSE_CLAUDE_MODELS,
            self.diagnose_value("claudeModel"),
            Self::diagnose_claude_label,
            cx,
        );
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(claude)
            .children(self.hub_note(&["/agents/diagnose/models/claude"], None))
    }

    /// Which harness and Claude model explain errors (`agents.diagnose`).
    /// Used in Settings search so both controls remain reachable together.
    pub(in crate::ui) fn render_diagnose_settings(&self, cx: &mut Context<Self>) -> Div {
        let harness = self.diagnose_segmented(
            "diagnose-provider",
            "/agents/diagnose/provider",
            &DIAGNOSE_PROVIDERS,
            self.diagnose_value("provider"),
            |id| match id {
                "" => "Same as the error".into(),
                id => provider_label(&Provider::from(id)).into(),
            },
            cx,
        );
        let claude = self.diagnose_segmented(
            "diagnose-claude-model",
            "/agents/diagnose/models/claude",
            &DIAGNOSE_CLAUDE_MODELS,
            self.diagnose_value("claudeModel"),
            Self::diagnose_claude_label,
            cx,
        );
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(self.labelled("Provider", harness))
            .child(self.labelled("Claude model", claude))
            .children(self.hub_note(&["/agents/diagnose"], None))
    }

    pub(in crate::ui) fn render_startup_checks(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(switch_row(
                self.hub_switch(
                    "settings-poll-usage",
                    |s| s.poll_usage_on_boot,
                    "/usage/pollOnBoot",
                    "Read account usage at startup",
                    cx,
                ),
                "Read account usage at startup (takes effect at the next start)",
                "poll-usage-switch",
            ))
            .child(switch_row(
                self.hub_switch(
                    "settings-provider-check",
                    |s| s.check_provider_on_startup,
                    "/agents/checkProviderOnStartup",
                    "Check the assistant's provider at startup",
                    cx,
                ),
                "Check the assistant's provider at startup",
                "provider-check-switch",
            ))
            .children(self.hub_note(
                &["/usage/pollOnBoot", "/agents/checkProviderOnStartup"],
                None,
            ))
    }

    /// What the hub does with the pull requests sessions work on
    /// (`pullRequests`).
    pub(in crate::ui) fn render_pull_request_settings(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(switch_row(
                self.hub_switch(
                    "settings-pr-auto-link",
                    |s| s.pull_request_auto_link,
                    "/pullRequests/autoLink",
                    "Link sessions to their branch's pull request",
                    cx,
                ),
                "Link a session to the open pull request of its branch",
                "pr-auto-link-switch",
            ))
            .child(switch_row(
                self.hub_switch(
                    "settings-pr-notify-agent",
                    |s| s.pull_request_notify_agent,
                    "/pullRequests/notifyAgent",
                    "Tell the agent about pull request updates",
                    cx,
                ),
                "Tell the agent about new comments, reviews, failed checks and merges",
                "pr-notify-agent-switch",
            ))
            .children(self.hub_note(&["/pullRequests"], None))
    }

    /// Record agent runs in the built-in browser, and for how long.
    pub(in crate::ui) fn render_browser_recording(&self, cx: &mut Context<Self>) -> Div {
        use wks_native::shell::hub_settings::BROWSER_KEEP_DAYS;
        let record = self.hub_bool(|s| s.browser_record) == Some(true);
        let days = self.hub_value().map_or(7, |s| s.browser_keep_days);
        let mut choices = BROWSER_KEEP_DAYS.to_vec();
        // A number set in the config that is not offered here is shown, and
        // never replaced by looking.
        if !choices.contains(&days) {
            choices.push(days);
            choices.sort_unstable();
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(switch_row(
                self.hub_switch(
                    "settings-browser-record",
                    |s| s.browser_record,
                    "/browser/record",
                    "Record agent runs",
                    cx,
                ),
                "Record what agents do in the browser",
                "browser-record-switch",
            ))
            .child(
                self.labelled(
                    "Keep for",
                    self.segmented_enabled(
                        "browser-keep-days",
                        choices
                            .into_iter()
                            .map(|n| {
                                let unit = if n == 1 { "day" } else { "days" };
                                (n, format!("{n} {unit}"))
                            })
                            .collect(),
                        days,
                        self.hub_writable() && record,
                        |this, days, _, cx| {
                            this.change_hub(HubChange::new("/browser/keepRecordingsDays", days), cx)
                        },
                        cx,
                    ),
                ),
            )
            .children(self.hub_note(&["/browser/record", "/browser/keepRecordingsDays"], None))
    }

    /// Copy the hub's `browser.path` into Settings' field when it changes.
    pub(in crate::ui) fn sync_browser_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.hub_value().map(|s| s.browser_path.clone()) else {
            return;
        };
        match &mut self.browser.path {
            Some((_, applied)) if *applied == path => {}
            Some((field, applied)) => {
                *applied = path.clone();
                let field = field.clone();
                field.update(cx, |field, cx| field.set_value(path, window, cx));
            }
            None => {
                let field = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder("/usr/bin/chromium")
                        .default_value(path.clone())
                });
                self.browser.path = Some((field, path));
            }
        }
    }

    /// Which Chromium the hub runs (`browser.path`).
    pub(in crate::ui) fn render_browser_path(&self, cx: &mut Context<Self>) -> Div {
        let writable = self.hub_writable();
        let browser = &self.view.browser;
        let note = (browser.available == Some(false)).then(|| {
            let reason = browser.reason.trim();
            (
                if reason.is_empty() {
                    "The hub found no Chromium. On Arch: pacman -S chromium.".to_owned()
                } else {
                    reason.to_owned()
                },
                chrome::Tone::Warning,
            )
        });
        div()
            .flex()
            .flex_col()
            .gap_2()
            .children(self.browser.path.as_ref().map(|(field, _)| {
                let saved = field.clone();
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .debug_selector(|| "browser-path-input".into())
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(field).disabled(!writable)),
                    )
                    .child(
                        self.primary_button("browser-path-save", "Save", writable)
                            .debug_selector(|| "browser-path-save".into())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let path = saved.read(cx).value().trim().to_owned();
                                this.change_hub(HubChange::new("/browser/path", path), cx)
                            })),
                    )
            }))
            .children(self.hub_note(&["/browser/path"], note))
    }

    /// Whether agents are asked about sites at all, and the sites answered
    /// about for good, each with a way to be asked again.
    pub(in crate::ui) fn render_browser_sites(&self, cx: &mut Context<Self>) -> Div {
        use wks_native::browser::{self, site_name};
        let p = self.palette();
        let state = &self.view.browser;
        let connected = self.view.shell.connected;
        let all = self.hub_bool(|s| s.browser_allow_all_sites) == Some(true);
        let switch = switch_row(
            self.hub_switch(
                "settings-browser-allow-all",
                |s| s.browser_allow_all_sites,
                "/browser/allowAllSites",
                "Allow all sites",
                cx,
            ),
            "Allow all sites",
            "browser-allow-all-switch",
        );
        let rows = state.sites.iter().enumerate().map(|(ix, site)| {
            let forgotten = site.site.clone();
            div()
                .debug_selector(move || format!("browser-site-{ix}"))
                .flex()
                .items_center()
                .gap_2()
                .text_size(px(scale::BODY))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(site_name(&site.site).to_owned()),
                )
                .when(!site.allowed, |d| {
                    d.child(
                        div()
                            .text_size(px(scale::META))
                            .text_color(rgb(p.muted))
                            .child("Not allowed"),
                    )
                })
                .child(
                    self.icon_button(
                        SharedString::from(format!("browser-site-remove-{ix}")),
                        "Remove",
                        IconName::Close,
                        connected,
                    )
                    .debug_selector(move || format!("browser-site-remove-{ix}"))
                    .when(connected, |d| {
                        d.on_click(cx.listener(move |this, _, _, cx| {
                            this.command(
                                Command::Browser(browser::Command::ForgetSite {
                                    site: forgotten.clone(),
                                }),
                                cx,
                            )
                        }))
                    }),
                )
        });
        div()
            .debug_selector(|| "browser-sites".into())
            .flex()
            .flex_col()
            .gap_1()
            .child(switch)
            .child(chrome::notice_line(
                if all {
                    "Agents open any site, and devices on your network, without asking. Sites below that are not allowed stay closed."
                } else {
                    "When on, agents open any site, and devices on your network, without asking."
                },
                if all { chrome::Tone::Warning } else { chrome::Tone::Info },
                p,
            ))
            .children(self.hub_note(&["/browser/allowAllSites"], None))
            .children(rows)
            .when(state.sites.is_empty() && !all, |d| {
                d.child(chrome::notice_line(
                    "No answers saved. The browser asks the first time an agent opens another site.",
                    chrome::Tone::Info,
                    p,
                ))
            })
            .children(
                state
                    .refused
                    .get("")
                    .map(|error| chrome::notice_line(error.clone(), chrome::Tone::Error, p)),
            )
    }

    /// Whether agents hear about the tickets attached to their sessions
    /// (`tickets.notifyAgent`).
    pub(in crate::ui) fn render_ticket_update_settings(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(switch_row(
                self.hub_switch(
                    "settings-ticket-notify-agent",
                    |s| s.ticket_notify_agent,
                    "/tickets/notifyAgent",
                    "Tell the agent about ticket updates",
                    cx,
                ),
                "Tell the agent about new comments, status changes and description edits",
                "ticket-notify-agent-switch",
            ))
            .children(self.hub_note(&["/tickets/notifyAgent"], None))
    }

    /// Copy the hub's saved `tickets.jira` settings into the Settings inputs
    /// whenever the hub's value changes.
    pub(in crate::ui) fn sync_jira_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(jira) = self.hub_value().map(|h| h.jira.clone()) else {
            return;
        };
        if self.extras.jira_applied.as_ref() == Some(&jira) {
            return;
        }
        let projects = jira.projects.join(", ");
        self.extras
            .jira_site
            .update(cx, |i, cx| i.set_value(jira.site.clone(), window, cx));
        self.extras
            .jira_email
            .update(cx, |i, cx| i.set_value(jira.email.clone(), window, cx));
        self.extras
            .jira_token_file
            .update(cx, |i, cx| i.set_value(jira.token_file.clone(), window, cx));
        self.extras
            .jira_projects
            .update(cx, |i, cx| i.set_value(projects, window, cx));
        self.extras
            .jira_jql
            .update(cx, |i, cx| i.set_value(jira.jql.clone(), window, cx));
        self.extras.jira_api = jira.api.clone();
        self.extras.jira_applied = Some(jira);
    }

    fn save_jira_settings(&mut self, cx: &mut Context<Self>) {
        if !self.hub_writable() {
            return;
        }
        let site = self.extras.jira_site.read(cx).value().trim().to_owned();
        let email = self.extras.jira_email.read(cx).value().trim().to_owned();
        let token_file = self
            .extras
            .jira_token_file
            .read(cx)
            .value()
            .trim()
            .to_owned();
        let projects = parse_jira_projects(self.extras.jira_projects.read(cx).value().as_ref());
        let jql = self.extras.jira_jql.read(cx).value().trim().to_owned();
        let api = self.extras.jira_api.trim().to_owned();
        self.change_hub(
            HubChange::jira(&JiraSettings {
                site,
                email,
                token_file,
                api,
                projects,
                jql,
            }),
            cx,
        );
    }

    /// Copy the hub's assistant name (`lookout.status`'s `name`) into
    /// Settings' field when it changes on the hub.
    pub(in crate::ui) fn sync_assistant_name(
        &mut self,
        next: &View,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = next.sessions.lookout().map(|status| status.name.clone()) else {
            return;
        };
        if self.extras.assistant_name_applied.as_ref() == Some(&name) {
            return;
        }
        self.extras
            .assistant_name
            .update(cx, |input, cx| input.set_value(name.clone(), window, cx));
        self.extras.assistant_name_applied = Some(name);
    }

    /// The name field can save: the hub's settings are writable and it has
    /// the Lookout.
    pub(in crate::ui) fn assistant_name_writable(&self) -> bool {
        self.hub_writable() && self.view.sessions.lookout().is_some()
    }

    /// Save Settings' "Assistant name" as `agents.lookout.name`, as the hub
    /// stores it (trimmed, spaces collapsed; blank is the default). The hub
    /// refuses a name it will not show, and says why under the field.
    pub(in crate::ui) fn save_assistant_name(&mut self, cx: &mut Context<Self>) {
        if !self.assistant_name_writable() {
            return;
        }
        let typed = self.extras.assistant_name.read(cx).value().to_string();
        let name = typed.split_whitespace().collect::<Vec<_>>().join(" ");
        let name = if name.is_empty() {
            wks_native::sessions::lookout::DEFAULT_ASSISTANT_NAME.to_owned()
        } else {
            name
        };
        self.change_hub(HubChange::new("/agents/lookout/name", name), cx);
    }

    /// Settings' "Assistant name": a field and Save, with the hub's answer.
    pub(in crate::ui) fn render_assistant_name(&self, cx: &mut Context<Self>) -> Div {
        let writable = self.assistant_name_writable();
        let note = if self.hub_value().is_some()
            && self.view.shell.connected
            && self.view.sessions.lookout().is_none()
        {
            Some(("This hub has no assistant.".to_owned(), chrome::Tone::Info))
        } else {
            None
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .debug_selector(|| "assistant-name-input".into())
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.extras.assistant_name).disabled(!writable)),
                    )
                    .child(
                        self.primary_button("assistant-name-save", "Save", writable)
                            .debug_selector(|| "assistant-name-save".into())
                            .on_click(cx.listener(|this, _, _, cx| this.save_assistant_name(cx))),
                    ),
            )
            // Its own key only: a failed write of another `agents.lookout`
            // setting (Running summaries) shows under that setting.
            .when_some(self.hub_note(&["/agents/lookout/name"], note), |d, note| {
                d.child(note.debug_selector(|| "assistant-name-status".into()))
            })
    }

    /// Copy the hub's `agents.lookout.cwd` into Settings' "Assistant
    /// folder" field when it changes on the hub.
    pub(in crate::ui) fn sync_assistant_folder(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(folder) = self.hub_value().map(|h| h.lookout_cwd.clone()) else {
            return;
        };
        if self.extras.assistant_folder_applied.as_ref() == Some(&folder) {
            return;
        }
        self.extras
            .assistant_folder
            .update(cx, |input, cx| input.set_value(folder.clone(), window, cx));
        self.extras.assistant_folder_applied = Some(folder);
    }

    /// Save Settings' "Assistant folder" as `agents.lookout.cwd` (trimmed;
    /// blank is the default folder). The hub refuses a relative path and
    /// says why under the field.
    pub(in crate::ui) fn save_assistant_folder(&mut self, cx: &mut Context<Self>) {
        if !self.assistant_name_writable() {
            return;
        }
        let typed = self
            .extras
            .assistant_folder
            .read(cx)
            .value()
            .trim()
            .to_owned();
        self.change_hub(HubChange::new("/agents/lookout/cwd", typed), cx);
    }

    /// Settings' "Assistant folder": a field and Save, the default as its
    /// placeholder, and the hub's answer.
    pub(in crate::ui) fn render_assistant_folder(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let writable = self.assistant_name_writable();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .debug_selector(|| "assistant-folder-input".into())
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.extras.assistant_folder).disabled(!writable)),
                    )
                    .child(
                        self.primary_button("assistant-folder-save", "Save", writable)
                            .debug_selector(|| "assistant-folder-save".into())
                            .on_click(cx.listener(|this, _, _, cx| this.save_assistant_folder(cx))),
                    ),
            )
            .child(
                div()
                    .text_size(px(scale::CAPTION))
                    .text_color(rgb(p.muted))
                    .child(format!(
                        "Leave blank for {}. A folder that does not exist falls back to it. Changing it starts a fresh conversation.",
                        wks_native::shell::hub_settings::DEFAULT_LOOKOUT_FOLDER
                    )),
            )
            .when_some(self.hub_note(&["/agents/lookout/cwd"], None), |d, note| {
                d.child(note.debug_selector(|| "assistant-folder-status".into()))
            })
    }

    /// Settings' "Fresh conversation after": `agents.lookout.freshAfterIdleHours`,
    /// Off, 4, 8 or 24 hours since the user last wrote to the assistant.
    pub(in crate::ui) fn render_assistant_idle(&self, cx: &mut Context<Self>) -> Div {
        use wks_native::shell::hub_settings::{DEFAULT_LOOKOUT_IDLE_HOURS, LOOKOUT_IDLE_HOURS};
        let writable = self.assistant_name_writable();
        let current = self.hub_value().map_or(DEFAULT_LOOKOUT_IDLE_HOURS, |h| {
            h.lookout_fresh_after_idle_hours
        });
        let options: Vec<(u64, String)> = LOOKOUT_IDLE_HOURS
            .iter()
            .map(|h| {
                (
                    *h,
                    if *h == 0 {
                        "Off".to_owned()
                    } else {
                        format!("{h} h")
                    },
                )
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .items_end()
            .gap_2()
            .child(
                div()
                    .debug_selector(|| "assistant-idle-choice".into())
                    .child(self.segmented_enabled(
                        "assistant-idle",
                        options,
                        current,
                        writable,
                        |this, hours, _, cx| {
                            this.change_hub(
                                HubChange::new("/agents/lookout/freshAfterIdleHours", hours),
                                cx,
                            )
                        },
                        cx,
                    )),
            )
            .children(
                self.hub_note(&["/agents/lookout/freshAfterIdleHours"], None)
                    .map(|note| note.debug_selector(|| "assistant-idle-status".into())),
            )
    }

    /// Settings' "Pause quiet sessions after": `sessions.idleShutdownMinutes`.
    pub(in crate::ui) fn render_idle_pause(&self, cx: &mut Context<Self>) -> Div {
        use wks_native::shell::hub_settings::{DEFAULT_IDLE_PAUSE_MINUTES, IDLE_PAUSE_MINUTES};
        let current = self
            .hub_value()
            .map_or(DEFAULT_IDLE_PAUSE_MINUTES, |s| s.idle_pause_minutes);
        let mut choices = IDLE_PAUSE_MINUTES.to_vec();
        // One set in the config that is not offered here is shown too.
        if !choices.contains(&current) {
            choices.push(current);
            choices.sort_unstable();
        }
        let label = |minutes: u64| match minutes {
            0 => "Never".to_owned(),
            m if m % 60 == 0 => format!("{} h", m / 60),
            m => format!("{m} min"),
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().debug_selector(|| "idle-pause-choice".into()).child(
                self.segmented_enabled(
                    "idle-pause",
                    choices.into_iter().map(|m| (m, label(m))).collect(),
                    current,
                    self.hub_writable(),
                    |this, minutes, _, cx| {
                        this.change_hub(
                            HubChange::new("/sessions/idleShutdownMinutes", minutes),
                            cx,
                        )
                    },
                    cx,
                ),
            ))
            .children(self.hub_note(&["/sessions/idleShutdownMinutes"], None))
    }

    /// Settings' "Pre-warm paused sessions": `sessions.prewarmResume`, a
    /// switch with the hub's answer under it.
    pub(in crate::ui) fn render_prewarm_resume(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .items_end()
            .gap_2()
            .child(
                div()
                    .debug_selector(|| "prewarm-resume-switch".into())
                    .child(self.hub_switch(
                        "settings-prewarm-resume",
                        |s| s.prewarm_resume,
                        "/sessions/prewarmResume",
                        "Pre-warm paused sessions",
                        cx,
                    )),
            )
            .children(
                self.hub_note(&["/sessions/prewarmResume"], None)
                    .map(|note| note.debug_selector(|| "prewarm-resume-status".into())),
            )
    }

    /// Settings' "Keep the computer awake while agents work":
    /// `agents.keepAwake`.
    pub(in crate::ui) fn render_keep_awake(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .items_end()
            .gap_2()
            .child(
                div()
                    .debug_selector(|| "keep-awake-switch".into())
                    .child(self.hub_switch(
                        "settings-keep-awake",
                        |s| s.keep_awake,
                        "/agents/keepAwake",
                        "Keep the computer awake while agents work",
                        cx,
                    )),
            )
            .children(self.hub_note(&["/agents/keepAwake"], None))
    }

    /// Settings' "Suggest the next prompt": `sessions.promptSuggestions`, with
    /// how the ones shown here fared.
    pub(in crate::ui) fn render_prompt_suggestions(&self, cx: &mut Context<Self>) -> Div {
        let tally = self
            .suggestion_tally()
            .map(|text| (text, chrome::Tone::Info));
        div()
            .flex()
            .flex_col()
            .items_end()
            .gap_2()
            .child(
                div()
                    .debug_selector(|| "prompt-suggestions-switch".into())
                    .child(self.hub_switch(
                        "settings-prompt-suggestions",
                        |s| s.prompt_suggestions,
                        "/sessions/promptSuggestions",
                        "Suggest the next prompt",
                        cx,
                    )),
            )
            .children(
                self.hub_note(&["/sessions/promptSuggestions"], tally)
                    .map(|note| note.debug_selector(|| "prompt-suggestions-status".into())),
            )
    }

    /// Settings' "Share notes between agents": `agents.sharedMemory`,
    /// a switch with the hub's answer under it.
    pub(in crate::ui) fn render_shared_memory(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .items_end()
            .gap_2()
            .child(
                div()
                    .debug_selector(|| "shared-memory-switch".into())
                    .child(self.hub_switch(
                        "settings-shared-memory",
                        |s| s.shared_memory,
                        "/agents/sharedMemory",
                        "Share notes between agents",
                        cx,
                    )),
            )
            .children(
                self.hub_note(&["/agents/sharedMemory"], None)
                    .map(|note| note.debug_selector(|| "shared-memory-status".into())),
            )
    }

    /// Follow the hub's Simplified chat. Where this client may not save the hub's
    /// config, or nobody has chosen yet, it keeps its own.
    pub(in crate::ui) fn adopt_simple_chat(&mut self, next: &View, cx: &mut Context<Self>) {
        let shared = self.hub_value().and_then(|hub| hub.simple_chat);
        if let Some(on) = shared
            && next.may_call(methods::CONFIG_SAVE)
            && on != self.settings.simplified_chat
        {
            self.settings.simplified_chat = on;
            self.remeasure_chat();
            self.save_settings(cx);
        }
    }

    /// Settings' "Simplified chat": `ui.simpleChat`, with the hub's answer under
    /// it, or this device's own where the hub's config may not be saved.
    pub(in crate::ui) fn render_simple_chat(&self, cx: &mut Context<Self>) -> Div {
        let own =
            self.demo || (self.view.shell.connected && !self.view.may_call(methods::CONFIG_SAVE));
        div()
            .flex()
            .flex_col()
            .items_end()
            .gap_2()
            .child(
                div().debug_selector(|| "simple-chat-switch".into()).child(
                    Switch::new("settings-simple-chat")
                        .checked(self.settings.simplified_chat)
                        .disabled(!own && !self.hub_writable())
                        .tooltip("Simplified chat")
                        .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                            if own {
                                this.settings.simplified_chat = *checked;
                                this.remeasure_chat();
                                this.save_settings(cx);
                            } else {
                                this.change_hub(HubChange::new("/ui/simpleChat", *checked), cx);
                            }
                        })),
                ),
            )
            .children(
                (!own)
                    .then(|| self.hub_note(&["/ui/simpleChat"], None))
                    .flatten(),
            )
    }

    /// Settings' "Running summaries": `agents.lookout.summaries`, a switch
    /// with the hub's answer under it.
    pub(in crate::ui) fn render_running_summaries(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .items_end()
            .gap_2()
            .child(
                div()
                    .debug_selector(|| "running-summaries-switch".into())
                    .child(self.hub_switch(
                        "settings-running-summaries",
                        |s| s.lookout_summaries,
                        "/agents/lookout/summaries",
                        "Running summaries",
                        cx,
                    )),
            )
            .children(
                self.hub_note(&["/agents/lookout/summaries"], None)
                    .map(|note| note.debug_selector(|| "running-summaries-status".into())),
            )
    }

    /// `tickets.jira`: site, email, token file, projects, API version and JQL.
    pub(in crate::ui) fn render_jira_settings(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let writable = self.hub_writable();
        let field = |label: &'static str, selector: &'static str, input: &Entity<InputState>| {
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
                        .debug_selector(move || selector.into())
                        .flex()
                        .child(Input::new(input).flex_1().disabled(!writable)),
                )
        };
        let api_label = |api: &str| match api {
            "cloud" => "Cloud (v3)",
            "server" => "Server / DC (v2)",
            _ => "Auto",
        };
        let api_options: Vec<(String, String)> = JIRA_APIS
            .iter()
            .map(|&a| (a.to_owned(), api_label(a).to_owned()))
            .collect();
        let api_control = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_size(px(scale::CAPTION))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(p.muted))
                    .child("API"),
            )
            .child(
                div()
                    .flex()
                    .debug_selector(|| "jira-api-control".into())
                    .child(self.segmented_enabled(
                        "jira-api",
                        api_options,
                        self.extras.jira_api.clone(),
                        writable,
                        |this, value, _, cx| {
                            this.extras.jira_api = value;
                            cx.notify();
                        },
                        cx,
                    )),
            );
        let providers = &self.view.workspace.ticket_providers;
        // Jira's: the others have forms of their own (`git_servers`).
        let tracker = providers.value.as_ref().and_then(|t| t.of(""));
        let signed_in = tracker.is_some_and(|t| t.available && t.signed_in);
        let status = if let Some(hub_status) = self.hub_status(&["/tickets/jira"]) {
            Some(hub_status)
        } else if !self
            .view
            .may_call(wks_native::kernel::methods::TICKETS_PROVIDERS)
        {
            Some((
                "This connection's access does not include tickets.".into(),
                chrome::Tone::Info,
            ))
        } else if providers.is_loading() {
            Some(("Checking the issue tracker…".into(), chrome::Tone::Loading))
        } else if let Some(tracker) = tracker {
            if tracker.available && tracker.signed_in {
                let via = if tracker.transport == "acli" {
                    "acli"
                } else {
                    "API token"
                };
                let who = if tracker.user.is_empty() {
                    "signed in".into()
                } else {
                    format!("as {}", tracker.user)
                };
                let where_to = if tracker.site.is_empty() {
                    String::new()
                } else {
                    format!(" to {}", tracker.site)
                };
                Some((
                    format!("Connected{where_to} {who} ({via})."),
                    chrome::Tone::Success,
                ))
            } else if !tracker.error.is_empty() {
                Some((tracker.error.clone(), chrome::Tone::Warning))
            } else if let Some(problem) = tracker.problems.first() {
                Some((problem.clone(), chrome::Tone::Warning))
            } else {
                Some((
                    "Not signed in. Save your site, email and token file, set JIRA_API_TOKEN, or run `acli jira auth login`.".into(),
                    chrome::Tone::Info,
                ))
            }
        } else {
            None
        };
        let can_check = self.view.shell.connected
            && !self.demo
            && !providers.is_loading()
            && self
                .view
                .may_call(wks_native::kernel::methods::TICKETS_PROVIDERS);
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(field("Site URL", "jira-site-input", &self.extras.jira_site))
            .child(field("Email", "jira-email-input", &self.extras.jira_email))
            .child(field(
                "API token file (or set JIRA_API_TOKEN / `acli jira auth login`)",
                "jira-token-file-input",
                &self.extras.jira_token_file,
            ))
            .child(field(
                "Projects (optional — what `#123` tries and scopes search/links)",
                "jira-projects-input",
                &self.extras.jira_projects,
            ))
            .child(api_control)
            .child(field(
                "Custom JQL (optional)",
                "jira-jql-input",
                &self.extras.jira_jql,
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        self.primary_button("jira-settings-save", "Save", writable)
                            .debug_selector(|| "jira-settings-save".into())
                            .on_click(cx.listener(|this, _, _, cx| this.save_jira_settings(cx))),
                    )
                    .child(
                        self.button("jira-settings-refresh", "Check connection", can_check)
                            .debug_selector(|| "jira-settings-refresh".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.request(WorkspaceRequest::TicketProviders, cx);
                            })),
                    )
                    .when(signed_in, |d| {
                        d.child(
                            self.quiet_button(
                                "jira-settings-open-tickets",
                                "Open Tickets",
                                IconName::ArrowRight,
                                true,
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.open_feature(Screen::Tickets, window, cx)
                                },
                            )),
                        )
                    }),
            )
            .when_some(status, |d, (text, tone)| {
                d.child(
                    div()
                        .debug_selector(|| "jira-settings-status".into())
                        .child(chrome::notice_line(text, tone, p)),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{hour_options, hours_label};

    #[test]
    fn hour_presets_keep_a_configured_value_they_do_not_list() {
        assert_eq!(hours_label(5.), "5 h");
        assert_eq!(hours_label(1.5), "1.5 h");
        assert_eq!(hours_label(24.), "1 day");
        let options = hour_options(&[1., 5.], 3.);
        assert_eq!(
            options.iter().map(|(h, _)| *h).collect::<Vec<_>>(),
            vec![1., 3., 5.]
        );
        assert_eq!(hour_options(&[1., 5.], 5.).len(), 2);
        assert_eq!(hour_options(&[1., 5.], f64::NAN).len(), 2);
    }
}
