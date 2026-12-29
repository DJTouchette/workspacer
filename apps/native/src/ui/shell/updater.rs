//! Native self-update UI: background checks on the build's own channel, the
//! Settings → About card, the sidebar "Update" pill, the handoff once a
//! verified download lands, and (macOS and Linux) rolling back to the kept
//! previous version.
use super::*;
use wks_native::requests::ShellRequest;
use wks_native::shell::updates::UpdateCheck;

/// First check shortly after launch, then this often.
const RECHECK: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);

impl Workspace {
    /// Called by the app after the window opens; tests never start it, so
    /// they make no network requests and read no update state.
    pub fn start_update_checks(&mut self, cx: &mut Context<Self>) {
        use wks_native::shell::updates;
        // What the previous update did, reported once after the relaunch.
        if let Some(outcome) = updates::state_dir()
            .ok()
            .and_then(|dir| updates::take_outcome(&dir))
        {
            self.extras.update_notice = updates::outcome_notice(&outcome);
        }
        // A swap recovered at launch, then a rollback (or a refused one).
        for notice in updates::take_launch_notices() {
            self.extras.update_notice = notice;
        }
        if let Some(notice) = updates::take_trial_notice() {
            self.extras.update_notice = notice;
        }
        self.extras.update_rollback = updates::rollback_offer();
        // A version on trial is healthy once its window stays up.
        updates::window_came_up();
        cx.spawn(async move |_, cx| {
            cx.background_executor().timer(updates::HEALTHY_AFTER).await;
            cx.background_executor()
                .spawn(async { updates::mark_healthy() })
                .await;
        })
        .detach();
        self.start_cli_release_checks(cx);
        self.extras._update_timer = Some(cx.spawn(async move |this, cx| {
            let mut wait = std::time::Duration::from_secs(8);
            loop {
                cx.background_executor().timer(wait).await;
                wait = RECHECK;
                let gone = this
                    .update(cx, |this, cx| {
                        let downloading = this.view.loading("update-download");
                        if !downloading {
                            this.request(ShellRequest::Updates, cx);
                        }
                    })
                    .is_err();
                if gone {
                    break;
                }
            }
        }));
    }

    /// The last successful check.
    pub(in crate::ui) fn update_status(&self) -> Option<&UpdateCheck> {
        self.view.shell.updates.ready()
    }

    pub(in crate::ui) fn update_available(&self) -> bool {
        self.update_status()
            .is_some_and(|s| s.update_available == Some(true))
    }

    /// Once the installer is downloaded and verified, hand it off.
    pub(in crate::ui) fn hand_off_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let slot = &self.view.shell.update_download;
        let Some(state) = slot.status() else {
            return;
        };
        if state.loading || state.number <= self.extras.update_handoff {
            return;
        }
        self.extras.update_handoff = state.number;
        // A failed download already shows its error.
        if state.error.is_some() {
            return;
        }
        let downloaded = slot.value.as_deref();
        let (Some(installer), Some(version)) = (
            downloaded.and_then(|d| d.installer.as_deref()),
            downloaded.and_then(|d| d.version.as_deref()),
        ) else {
            self.extras.update_notice =
                "Update could not start: the download did not report its version.".into();
            cx.notify();
            return;
        };
        self.extras.update_installer = Some((installer.to_owned(), version.to_owned()));
        self.extras.update_rolling_back = false;
        self.install_update(window, cx);
    }

    pub(in crate::ui) fn has_unsaved_edits(&self, cx: &App) -> bool {
        self.showing_pane()
            .is_some_and(|pane| pane.read(cx).dirty())
    }

    /// About → Roll back: restart on the kept previous version, through the
    /// same handoff and unsaved-edits guard as an update.
    pub(in crate::ui) fn roll_back_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.extras.update_handing_off || self.extras.update_helper_ready.is_some() {
            self.extras.update_notice =
                "An update is already waiting for Workspacer to close.".into();
            cx.notify();
            return;
        }
        if self.extras.hub_service
            && self
                .extras
                .update_rollback
                .as_ref()
                .is_some_and(|offer| predates_hub_service(&offer.version))
        {
            self.extras.update_notice = "That version cannot use the hub that runs as a service. Run `workspacer service remove`, open Workspacer again, then roll back.".into();
            cx.notify();
            return;
        }
        self.extras.update_rolling_back = true;
        self.install_update(window, cx);
    }

    /// Start the helper, and quit only once it reports that it is waiting,
    /// through the same unsaved-edits guard as Quit. It installs after this
    /// process exits and relaunches the app; any failure keeps the app open.
    pub(in crate::ui) fn install_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A question about unsaved edits was answered in a chat beside.
        if self.ask_window(window, cx, |this, window, cx| {
            this.install_update(window, cx)
        }) {
            return;
        }
        let rolling_back = self.extras.update_rolling_back;
        let plan = if rolling_back {
            self.extras
                .update_rollback
                .as_ref()
                .filter(|offer| offer.blocked.is_none())
                .map(|offer| (offer.previous.display().to_string(), offer.version.clone()))
        } else {
            self.extras.update_installer.clone()
        };
        let Some((installer, version)) = plan else {
            self.extras.update_rolling_back = false;
            return;
        };
        if self.extras.update_handing_off {
            return;
        }
        // An accepted handoff may still own an installer operation. Recheck
        // its live process and receipt, never launch another based on a timer.
        if self.extras.update_helper_ready.is_some() {
            self.quit_for_update(&version, window, cx);
            return;
        }
        // Another chat's editor may be off the screen: it comes up to ask, and
        // its answer goes on from here.
        if !self.has_unsaved_edits(cx) && !self.confirm_update_close(window, cx) {
            self.extras.update_notice = if rolling_back {
                UNSAVED_BEFORE_ROLLBACK
            } else {
                UNSAVED_BEFORE_UPDATE
            }
            .into();
            cx.notify();
            return;
        }
        if self.has_unsaved_edits(cx) {
            self.extras.update_notice = if rolling_back {
                UNSAVED_BEFORE_ROLLBACK
            } else {
                UNSAVED_BEFORE_UPDATE
            }
            .into();
            self.extras.update_rolling_back = false;
            cx.notify();
            return;
        }
        let mut handoff = match wks_native::shell::updates::InstallerHelper::current(
            installer.into(),
            &version,
        ) {
            Ok(handoff) => handoff,
            Err(error) => {
                self.extras.update_notice = format!("Update could not start: {error:#}");
                self.extras.update_rolling_back = false;
                cx.notify();
                return;
            }
        };
        handoff.rollback = rolling_back;
        self.extras.update_handing_off = true;
        self.extras.update_notice = if rolling_back {
            format!("Preparing to roll back to {version}…")
        } else {
            "Starting the installer…".into()
        };
        cx.notify();
        let starter = self.extras.update_starter.clone();
        let start = cx
            .background_executor()
            .spawn(async move { starter(&handoff) });
        cx.spawn_in(window, async move |this, cx| {
            let result = start.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.extras.update_handing_off = false;
                match result {
                    Ok(helper) => {
                        this.extras.update_helper_ready = Some(helper);
                        this.quit_for_update(&version, window, cx);
                    }
                    Err(error) => {
                        if !rolling_back
                            && error.is::<wks_native::shell::updates::MissingInstaller>()
                        {
                            this.extras.update_installer = None;
                        }
                        this.extras.update_rolling_back = false;
                        this.extras.update_notice = if rolling_back {
                            format!("Roll back could not start: {error:#}")
                        } else {
                            format!("Update could not start: {error:#}")
                        };
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Quit through the unsaved-edits guard, like Quit. When the editor asks
    /// first, its Save or Discard closes the app and the waiting helper
    /// installs; Keep editing leaves the app open (and on macOS and Linux
    /// withdraws the update, see `cancel_update`).
    fn quit_for_update(&mut self, version: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(helper) = self.extras.update_helper_ready.as_mut() else {
            return;
        };
        let waiting = helper.is_waiting().unwrap_or(false);
        if !waiting && helper.can_cancel() {
            // macOS and Linux: the arm lapsed (it waits 13 minutes) or its
            // watcher stopped. Withdraw it and stay open; nothing changes.
            helper.cancel();
            self.extras.update_helper_ready = None;
            wks_native::embedded::stop_keeping_agents();
            let action = if std::mem::take(&mut self.extras.update_rolling_back) {
                "Roll back"
            } else {
                "Install and restart"
            };
            self.extras.update_notice = format!(
                "The update stopped waiting for Workspacer to close (it waits up to 13 minutes), so nothing was changed and Workspacer stays open. Choose {action} again when you are ready."
            );
            cx.notify();
            return;
        }
        if !waiting {
            self.extras.update_notice = "Update could not continue: the helper no longer confirms readiness. Restart Workspacer before retrying, or install the downloaded update manually.".into();
            cx.notify();
            return;
        }
        // The helper installs as soon as this process exits, however it
        // closes from here on: running agents stay up for the new version.
        let keeping = wks_native::embedded::keep_agents_through_restart();
        tracing::info!(keeping_agents = keeping, "closing for an update");
        if self.confirm_update_close(window, cx) {
            self.extras.update_notice = if self.extras.update_rolling_back {
                format!("Closing to roll back to {version}…")
            } else {
                format!("Closing to install {version}…")
            };
            cx.quit();
        } else {
            self.extras.update_notice = UNSAVED_DURING_UPDATE.into();
        }
        cx.notify();
    }

    /// The editor's Keep editing answered an update's close: withdraw the
    /// armed swap so a later ordinary quit installs nothing. (The Windows
    /// helper cannot be withdrawn; it installs whenever the app closes.)
    pub(in crate::ui) fn cancel_update(&mut self, cx: &mut Context<Self>) {
        if let side_chat::Role::SideChat { owner, .. } = &self.role {
            let owner = owner.clone();
            cx.defer(move |cx| {
                let _ = owner.update(cx, |owner, cx| owner.cancel_update(cx));
            });
            return;
        }
        let Some(helper) = self.extras.update_helper_ready.as_mut() else {
            // Asked before the helper was started: nothing is armed.
            if !self.extras.update_handing_off {
                self.extras.update_rolling_back = false;
            }
            return;
        };
        if !helper.cancel() {
            return;
        }
        self.extras.update_helper_ready = None;
        wks_native::embedded::stop_keeping_agents();
        self.extras.update_notice = if std::mem::take(&mut self.extras.update_rolling_back) {
            "Roll back cancelled.".into()
        } else {
            "Update cancelled. Choose Install and restart when you are ready.".into()
        };
        cx.notify();
    }

    /// Settings → About: channel, versions, status and actions.
    pub(in crate::ui) fn render_update_card(&self, cx: &mut Context<Self>) -> Div {
        let p = self.palette();
        let installed = wks_native::shell::updates::installed_version();
        let channel = wks_native::shell::updates::Channel::of(&installed);
        let checking = self.view.loading("updates");
        let downloading = self.view.loading("update-download");
        let handing_off = self.extras.update_handing_off;
        let status = self.update_status().cloned();
        let available = status
            .as_ref()
            .is_some_and(|s| s.update_available == Some(true));
        let installable = status.as_ref().is_some_and(|s| s.installable);
        let latest = status.as_ref().and_then(|s| s.latest.clone());
        let package_hint = status.as_ref().and_then(|s| s.package_hint.clone());
        let manual_reason = status
            .as_ref()
            .and_then(|s| s.manual_reason.clone())
            .filter(|_| available && !installable);
        let skipped = status.as_ref().and_then(|s| s.skipped.clone());
        let swaps = status
            .as_ref()
            .is_some_and(|s| matches!(s.install.as_str(), "archive" | "appimage" | "app"));
        let release_url = status
            .as_ref()
            .and_then(|s| s.release_url.clone())
            .unwrap_or_else(|| wks_native::shell::updates::RELEASES_URL.to_owned());
        // Where the app cannot install the update itself, Download fetches
        // this platform's package directly. A package manager's copy gets
        // the release notes and its own update command instead.
        let download_url = status
            .as_ref()
            .and_then(|s| s.download_url.clone())
            .filter(|_| available && !installable && package_hint.is_none());
        let asset = status.as_ref().map(|s| s.asset.clone());
        let (line, tone) = match (&status, latest.as_deref()) {
            (_, _) if checking => ("Checking…".to_owned(), p.muted),
            (Some(s), _) if s.update_available.is_none() => (
                "Development build: version comparison is unavailable".to_owned(),
                p.muted,
            ),
            (Some(_), Some(latest)) if available => {
                (format!("Update available: {latest}"), p.accent)
            }
            (Some(_), Some(_)) => ("You're up to date".to_owned(), p.success),
            (Some(_), None) => ("No release found on this channel".to_owned(), p.muted),
            (None, _) => ("Not checked yet".to_owned(), p.muted),
        };
        let rollback = self.extras.update_rollback.clone();
        let caption = |text: String, selector: &'static str| {
            div()
                .debug_selector(move || selector.into())
                .text_size(px(scale::CAPTION))
                .text_color(rgb(p.disabled))
                .child(text)
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .text_size(px(scale::META))
                    .text_color(rgb(p.muted))
                    .child(format!("Installed {installed}"))
                    .child(
                        div()
                            .px_2()
                            .rounded_full()
                            .bg(rgb(p.selected))
                            .text_color(rgb(
                                if channel == wks_native::shell::updates::Channel::Nightly {
                                    p.busy
                                } else {
                                    p.text
                                },
                            ))
                            .child(channel.label()),
                    ),
            )
            .child(
                div()
                    .debug_selector(|| "update-status".into())
                    .text_size(px(scale::BODY))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(tone))
                    .child(line),
            )
            .when_some(skipped.filter(|_| !checking), |d, skipped| {
                d.child(caption(
                    format!(
                        "{skipped} was rolled back on this device and is not offered again. A newer release will be."
                    ),
                    "update-skipped",
                ))
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .when(available && installable, |d| {
                        d.child(
                            self.primary_button(
                                "install-update",
                                if downloading {
                                    "Downloading…"
                                } else if handing_off {
                                    "Starting installer…"
                                } else {
                                    "Install and restart"
                                },
                                !downloading && !handing_off,
                            )
                            .debug_selector(|| "install-update".into())
                            .when(!downloading && !handing_off, |d| {
                                d.on_click(cx.listener(move |this, _, window, cx| {
                                    this.extras.update_rolling_back = false;
                                    // A verified download is reused, never fetched again.
                                    if this.extras.update_installer.is_some() {
                                        this.install_update(window, cx);
                                    } else if let Some(asset) = asset.clone() {
                                        this.request(ShellRequest::DownloadUpdate { asset }, cx);
                                    }
                                }))
                            }),
                        )
                    })
                    .child(
                        self.button(
                            "check-updates",
                            if checking {
                                "Checking…"
                            } else {
                                "Check for updates"
                            },
                            !checking && !downloading,
                        )
                        .when(!checking && !downloading, |d| {
                            d.on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.request(ShellRequest::Updates, cx)
                                }),
                            )
                        }),
                    )
                    .child(
                        self.quiet_button(
                            "open-releases",
                            if download_url.is_some() {
                                "Download"
                            } else {
                                "Release notes"
                            },
                            IconName::ExternalLink,
                            true,
                        )
                        .on_click(move |_, _, cx| {
                            cx.open_url(download_url.as_deref().unwrap_or(&release_url))
                        }),
                    ),
            )
            .when_some(package_hint, |d, hint| {
                d.child(caption(package_hint_line(&hint), "update-package-hint"))
            })
            .when_some(manual_reason, |d, reason| {
                d.child(caption(reason, "update-manual-reason"))
            })
            .child(self.feature_message("updates"))
            .child(self.feature_message("update-download"))
            .when(!self.extras.update_notice.is_empty(), |d| {
                let notice = self.extras.update_notice.clone();
                let tone = update_tone(&notice);
                d.child(
                    chrome::notice_line(notice, tone, p).debug_selector(|| "update-notice".into()),
                )
            })
            .when(available && installable, |d| {
                d.child(caption(
                    if swaps {
                        "The app closes, the new version replaces this one, and the app reopens. \
                         The current version is kept for 14 days so you can roll back. \
                         Unsaved edits are saved or discarded first."
                    } else {
                        "The app closes, the installer runs silently, and the app reopens. \
                         Unsaved edits are saved or discarded first."
                    }
                    .into(),
                    "update-install-caption",
                ))
            })
            .when_some(rollback, |d, offer| match offer.blocked {
                None => d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            self.button(
                                "rollback-update",
                                format!("Roll back to {}", offer.version),
                                !handing_off && !downloading,
                            )
                            .debug_selector(|| "rollback-update".into())
                            .when(!handing_off && !downloading, |d| {
                                d.on_click(cx.listener(|this, _, window, cx| {
                                    this.roll_back_update(window, cx)
                                }))
                            }),
                        )
                        .child(caption(
                            format!(
                                "Restarts on {}, which is kept beside this version. \
                                 Sessions and settings stay as they are: a rollback does not undo data or config upgrades.",
                                offer.version
                            ),
                            "rollback-caption",
                        )),
                ),
                Some(reason) => d.child(caption(
                    format!("Rolling back to {} is not possible. {reason}", offer.version),
                    "rollback-blocked",
                )),
            })
    }
}

/// The package-manager hint: the AUR's command, or the generic sentence.
fn package_hint_line(hint: &str) -> String {
    if hint.starts_with("yay ") {
        format!("Installed from the AUR, so updates come from there: {hint}")
    } else {
        hint.to_owned()
    }
}

const UNSAVED_BEFORE_UPDATE: &str =
    "Save or discard your unsaved edits, then choose Install and restart.";
/// Whether `version` has no `workspacer service`, which came after 0.172.0. It
/// would run a hub of its own beside the service, which holds its data, and
/// could not remove it.
fn predates_hub_service(version: &str) -> bool {
    let release = version.split(['-', '+']).next().unwrap_or(version);
    let parts: Vec<u32> = release
        .split('.')
        .map_while(|part| part.parse().ok())
        .collect();
    parts <= vec![0, 172, 0]
}
const UNSAVED_BEFORE_ROLLBACK: &str = "Save or discard your unsaved edits, then choose Roll back.";
const UNSAVED_DURING_UPDATE: &str = "Save or discard your unsaved edits to finish the update. \
     It installs when Workspacer closes.";

/// Unsaved-edit notices mention "saved", so the shared classifier would call
/// them successes.
fn update_tone(notice: &str) -> chrome::Tone {
    if notice.starts_with("Updated to ") {
        chrome::Tone::Success
    } else if notice.contains("failed") || notice.contains("could not") {
        chrome::Tone::Error
    } else if notice.ends_with('…') {
        chrome::Tone::Loading
    } else {
        chrome::Tone::Warning
    }
}
