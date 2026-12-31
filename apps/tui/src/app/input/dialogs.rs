//! Modal forms: rename, the notes scratchpad, and the spawn form with the
//! agent-launch paths behind it.

use super::dispatch::is_ctrl_c;
use super::*;

impl App {
    /// Open the rename overlay for the targeted agent, prefilled with its
    /// current name (if it has one).
    pub(in crate::app) fn open_rename(&mut self) {
        let Some(agent) = self.target_agent() else {
            return;
        };
        // The agent's own hub keeps its name. Only without a hub is there the
        // local file, whose names are per directory.
        if self.has_bus() {
            let form = RenameForm {
                session: Some(agent.session_id.clone()),
                cwd: agent.cwd.clone().unwrap_or_default(),
                input: agent.label.clone().unwrap_or_default(),
            };
            let sid = form.session.clone().unwrap_or_default();
            if self.blocked_by_launch(sid.as_str()) || self.blocked_by_offline_hub(sid.as_str()) {
                return;
            }
            self.rename = Some(form);
            return;
        }
        if agent.is_remote() {
            self.set_toast("remote session — rename it on its own machine");
            return;
        }
        let Some(cwd) = agent.cwd.clone().filter(|cwd| !cwd.is_empty()) else {
            self.set_toast("no working directory to name");
            return;
        };
        let input = self.names.get(&cwd).cloned().unwrap_or_default();
        self.rename = Some(RenameForm {
            session: None,
            cwd,
            input,
        });
    }

    pub(in crate::app) fn handle_rename_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => self.rename = None,
            KeyCode::Enter => self.submit_rename(),
            KeyCode::Backspace => {
                if let Some(f) = self.rename.as_mut() {
                    f.input.pop();
                }
            }
            KeyCode::Char(c) => {
                if let Some(f) = self.rename.as_mut() {
                    f.input.push(c);
                }
            }
            _ => {}
        }
    }

    /// Save the rename: with the hub, or by storing (or clearing, when blank)
    /// the cwd's custom name and persisting the map.
    pub(in crate::app) fn submit_rename(&mut self) {
        let Some(form) = self.rename.take() else {
            return;
        };
        let name = form.input.trim().to_string();
        if let Some(sid) = form.session {
            if name.is_empty() {
                self.set_toast("a name cannot be empty");
                return;
            }
            let drv = self.driver_for(sid.as_str());
            self.dispatch(
                "Renamed",
                async move { drv.rename(sid.as_str(), &name).await },
            );
            return;
        }
        if name.is_empty() {
            self.names.remove(&form.cwd);
        } else {
            self.names.insert(form.cwd.clone(), name);
        }
        // The toast must report what actually happened: a success message for a
        // write that returned ENOENT is how every rename on a TUI-only machine
        // vanished on the next launch without a word.
        let msg = crate::store::save_toast("Renamed", "rename", crate::names::save(&self.names));
        self.set_toast(msg);
    }

    // ── notes scratchpad ────────────────────────────────────────────────────

    pub(in crate::app) fn open_notes(&mut self) {
        let Some(agent) = self.target_agent() else {
            return;
        };
        // Notes are keyed by cwd, and a remote cwd could collide with a local
        // repo path — the note would silently attach to the wrong project.
        if agent.is_remote() {
            self.set_toast("remote session — notes are local-only");
            return;
        }
        let Some(cwd) = agent.cwd.clone().filter(|cwd| !cwd.is_empty()) else {
            self.set_toast("no working directory for notes");
            return;
        };
        let text = self.notes.get(&cwd).cloned().unwrap_or_default();
        self.notes_view = Some(NotesState {
            cwd,
            text,
            editing: false,
            scroll: 0,
        });
    }

    pub(in crate::app) fn handle_notes_key(&mut self, key: KeyEvent) {
        let editing = self.notes_view.as_ref().is_some_and(|n| n.editing);
        if editing {
            match key.code {
                // esc leaves edit mode (stays in the pane) and saves.
                KeyCode::Esc => {
                    if let Some(n) = self.notes_view.as_mut() {
                        n.editing = false;
                    }
                    self.save_notes();
                }
                KeyCode::Enter => {
                    if let Some(n) = self.notes_view.as_mut() {
                        n.text.push('\n');
                    }
                }
                KeyCode::Backspace => {
                    if let Some(n) = self.notes_view.as_mut() {
                        n.text.pop();
                    }
                }
                KeyCode::Char(c) => {
                    if let Some(n) = self.notes_view.as_mut() {
                        n.text.push(c);
                    }
                }
                _ => {}
            }
            return;
        }
        match key.code {
            KeyCode::Char('i') | KeyCode::Char('e') | KeyCode::Enter => {
                if let Some(n) = self.notes_view.as_mut() {
                    n.editing = true;
                }
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if let Some(n) = self.notes_view.as_mut() {
                    n.scroll = n.scroll.saturating_add(1);
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if let Some(n) = self.notes_view.as_mut() {
                    n.scroll = n.scroll.saturating_sub(1);
                }
            }
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('h') => self.close_notes(),
            _ => {}
        }
    }

    /// The remote-nodes overlay.
    ///
    /// **The confirmation branch is the safety property, not decoration.** A
    /// wake starts a billable machine that this hub has no verb to stop, so
    /// while a confirmation is armed EVERY key that is not the confirm key
    /// stands it down — including `j`/`k`, `enter` and `w` itself. That is
    /// deliberately stricter than "esc cancels": the failure this guards
    /// against is a keystroke aimed at something else landing here, and a
    /// navigation key that silently left the confirmation armed would be
    /// exactly that trap. `y` is the confirm key because `y` already means
    /// approve everywhere else in this TUI.
    pub(in crate::app) fn handle_nodes_key(&mut self, key: KeyEvent) {
        // Ctrl-C still quits, so an overlay can never trap the user — and it
        // reads as "get me out", never as consent.
        if is_ctrl_c(&key) {
            self.cancel_wake();
            self.request_quit();
            return;
        }
        if self
            .nodes_view
            .as_ref()
            .is_some_and(|n| n.confirm.is_some())
        {
            match key.code {
                KeyCode::Char('y') => self.confirm_wake(),
                _ => self.cancel_wake(),
            }
            return;
        }
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => self.nodes_select_next(),
            KeyCode::Char('k') | KeyCode::Up => self.nodes_select_prev(),
            // Arms the confirmation; spends nothing. See `App::request_wake`.
            KeyCode::Char('w') => self.request_wake(),
            KeyCode::Char('r') => self.seed_nodes(),
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('h') | KeyCode::Char('N') => {
                self.close_nodes()
            }
            _ => {}
        }
    }

    pub(in crate::app) fn close_notes(&mut self) {
        self.save_notes();
        self.notes_view = None;
    }

    /// Persist the open note (clearing the entry when blank).
    pub(in crate::app) fn save_notes(&mut self) {
        let Some(n) = self.notes_view.as_ref() else {
            return;
        };
        let cwd = n.cwd.clone();
        let text = n.text.trim_end().to_string();
        if text.is_empty() {
            self.notes.remove(&cwd);
        } else {
            self.notes.insert(cwd, text);
        }
        if let Err(e) = crate::notes::save(&self.notes) {
            self.set_toast(crate::store::save_toast("", "note", Err(e)));
        }
    }

    pub(in crate::app) fn handle_spawn_key(&mut self, key: KeyEvent) {
        let n = self.profiles.len();
        // ←/→ cycle the harnesses this machine can actually launch, not the
        // full vocabulary — see App::offered_providers.
        let np = self.spawn_provider_choices().len().max(1);
        let Some(form) = self.spawn_form.as_mut() else {
            return;
        };
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            if key.code == KeyCode::Char('u') {
                form.cwd.clear();
                form.completions.clear();
            } else if key.code == KeyCode::Char('t') {
                if self.bus.is_some() {
                    form.worktree = !form.worktree;
                } else {
                    self.set_toast("only a hub can make a worktree: run without --direct");
                }
            }
            return;
        }
        match key.code {
            KeyCode::Esc => self.spawn_form = None,
            KeyCode::Enter => self.submit_spawn(),
            // Shell-style path completion on the cwd field.
            KeyCode::Tab => complete_path(form),
            // ←/→ cycle the provider; ↑/↓ cycle the (claude) profile.
            KeyCode::Right => form.provider_idx = (form.provider_idx + 1) % np,
            KeyCode::Left => form.provider_idx = (form.provider_idx + np - 1) % np,
            KeyCode::Down if n > 0 => {
                form.profile_idx = (form.profile_idx + 1) % n;
            }
            KeyCode::Up if n > 0 => {
                form.profile_idx = (form.profile_idx + n - 1) % n;
            }
            KeyCode::Backspace => {
                form.cwd.pop();
                form.completions.clear();
            }
            KeyCode::Char(c) => {
                form.cwd.push(c);
                form.completions.clear();
            }
            _ => {}
        }
    }

    // ── command palette (Ctrl-K) ──────────────────────────────────────────

    /// Open the spawn modal, prefilling the cwd with where the TUI was launched.
    pub(in crate::app) fn open_spawn(&mut self) {
        self.open_spawn_inner(None);
    }

    /// Open the spawn modal carrying a prompt to seed into the new agent.
    pub(in crate::app) fn open_spawn_with_prompt(&mut self, prompt: String) {
        self.open_spawn_inner(Some(prompt));
    }

    /// The provider list the spawn modal is cycling. The form's `provider_idx`
    /// indexes into THIS, not into the full [`crate::providers::ALL_PROVIDERS`], so
    /// a machine with only claude has a one-entry picker rather than four
    /// choices that cannot launch.
    pub(in crate::app) fn spawn_provider_choices(&self) -> Vec<Provider> {
        self.offered_providers()
    }

    pub(in crate::app) fn open_spawn_inner(&mut self, initial_prompt: Option<String>) {
        // Opening the modal is the re-check: a CLI installed since the TUI
        // started shows up here, not after a restart.
        self.probe_providers();
        let cwd = std::env::current_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        self.spawn_form = Some(SpawnForm {
            cwd,
            profile_idx: 0,
            provider_idx: 0,
            worktree: false,
            completions: Vec::new(),
            initial_prompt,
            relaunch_of: None,
            warning: None,
        });
    }

    /// Spawn a Claude session in the chosen cwd with the chosen profile, via
    /// claudemon's REST API. The new agent surfaces in the sidebar on the next
    /// state-change event (claudemon emits one once Claude starts up).
    pub(in crate::app) fn submit_spawn(&mut self) {
        let Some(form) = self.spawn_form.clone() else {
            return;
        };
        // Tilde expansion happens HERE, where a human typed the keystrokes — not
        // in normalize_cwd, which is the seam normalizer the two other providers
        // share and which BINDING DECISION 1 forbids from expanding anything
        // (contracts/path-containment-cases.json, spawnCwds). The dialog is a
        // local picker, so `~/proj` should mean what the user's shell means by
        // it; the string that then goes to claudemon is normalized by the same
        // rule the brain and the desktop apply.
        let cwd = profiles::normalize_cwd(&profiles::expand_tilde(&form.cwd));
        // An empty one normalizes to the home folder, which nobody typed.
        if form.cwd.trim().is_empty() || cwd.is_empty() {
            self.set_toast("working directory required");
            return;
        }
        let provider = self
            .spawn_provider_choices()
            .get(form.provider_idx)
            .cloned()
            .unwrap_or_default();
        // Everything is checked before anything is given up: the form stays
        // open (and a relaunch's row stays) when it cannot launch.
        let profile = if provider.is_claude() {
            let Some(profile) = self.profiles.get(form.profile_idx).cloned() else {
                self.set_toast("no profile selected");
                return;
            };
            Some(profile)
        } else {
            None
        };
        // A relaunch of a launch that is no longer a failed one (it turned
        // up after all) would start a duplicate of a live agent.
        if let Some(failed) = form.relaunch_of.as_deref() {
            if self.failed_launch(failed).is_none() {
                self.spawn_form = None;
                self.set_toast("That launch started after all: the relaunch was not sent");
                return;
            }
        }
        let initial_prompt = form.initial_prompt.clone();
        self.spawn_form = None;
        // A relaunch replaces the failed launch's row: its text rides this
        // form, so nothing is lost with it.
        if let Some(failed) = form.relaunch_of.as_deref() {
            self.drop_launch_row(failed);
        }
        match profile {
            Some(profile) => self.spawn_agent_in(cwd, profile, form.worktree, initial_prompt, None),
            None => self.spawn_managed_agent_in(provider, cwd, form.worktree, initial_prompt),
        }
    }

    /// Spawn a managed (Codex/OpenCode/Pi) agent via `/sessions/spawn-managed`,
    /// record its provider (so the model picker + permission-mode cycle pick the
    /// managed behaviour), and optionally seed a first prompt once it's up.
    pub(in crate::app) fn spawn_managed_agent_in(
        &mut self,
        provider: Provider,
        cwd: String,
        worktree: bool,
        initial_prompt: Option<String>,
    ) {
        // The agent is shown, Starting, before the daemon answers; the first
        // prompt rides the launch rather than a second call after it.
        let proposed = self.show_starting(&cwd, &provider, true);
        let mut drv = self.driver();
        drv.worktree = worktree;
        // Over the hub bus the first message rides the launch request; to
        // claudemon directly it is sent here once the launch is answered, so
        // a launch not answered in time never had it sent.
        let rides = drv.bus.is_some();
        self.remember_launch(
            &proposed,
            &cwd,
            &provider,
            None,
            worktree,
            initial_prompt.clone(),
            rides,
        );
        let roster = self.roster();
        let tx = self.tx.clone();
        let deadline = self.launch_deadline;
        tokio::spawn(async move {
            let launched = drv.spawn_managed_as(
                provider.as_str(),
                &cwd,
                None,
                None,
                false,
                None,
                Some(&proposed),
                initial_prompt.as_deref().filter(|_| rides),
            );
            match within_launch_deadline(deadline, launched).await {
                Ok(launch) => {
                    let told = launch.told(format!("Spawned {provider} agent"));
                    let sid = launch.session_id;
                    let _ = tx.send(AppMsg::ManagedSpawned {
                        session_id: sid.clone(),
                        provider: provider.clone(),
                    });
                    let _ = tx.send(told);
                    // The roster first, so the confirmation finds the
                    // daemon's own row (and its transport) already listed.
                    roster.read().await;
                    // To claudemon directly, the first message is sent by the
                    // app once it has the confirmation, ahead of anything
                    // held for the launch (see `App::send_in_order`).
                    let first_message = initial_prompt
                        .clone()
                        .filter(|text| !rides && !text.trim().is_empty());
                    let _ = tx.send(AppMsg::Spawned {
                        proposed,
                        session_id: sid.clone(),
                        first_message,
                    });
                    // After the confirmation, so the text lands in the chat
                    // the view has moved to.
                    let error = if rides { launch.message_error } else { None };
                    if let (Some(error), Some(text)) = (error, initial_prompt) {
                        let _ = tx.send(AppMsg::FirstMessageUnsent {
                            session_id: sid,
                            text,
                            error,
                        });
                    }
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::SpawnFailed {
                        proposed,
                        error: e.to_string(),
                        timed_out: outcome_unknown(&e),
                        stopped: e.is::<crate::bus::Stopped>(),
                    });
                }
            }
        });
    }

    /// Spawn a fresh Claude session in `cwd` with `profile`, optionally seeding a
    /// prompt once it reaches its input prompt. Shared by the spawn modal and the
    /// respawn action.
    pub(in crate::app) fn spawn_agent_in(
        &mut self,
        cwd: String,
        profile: profiles::Profile,
        worktree: bool,
        initial_prompt: Option<String>,
        resume_session_id: Option<String>,
    ) {
        // Resuming reuses the prior session id (which is also claude's transcript
        // uuid, since we pin `--session-id` at spawn) and passes it as `--resume`
        // so claude reopens that conversation. A fresh spawn mints a new id and
        // pins it up front so claude's transcript file, claudemon's id, and the
        // id we track all agree — no cwd-based guessing.
        // The driver builds the argv (claudemon-direct) or hands the profile id to
        // the brain (bus mode); either way it pins/returns the session id.
        let resume = resume_session_id.is_some();
        // A resume respawns a session that already exists, so it keeps that
        // row's transport; the configured transport is for fresh spawns.
        let mut drv = match &resume_session_id {
            Some(sid) => self.driver_on(self.respawn_transport(sid)),
            None => self.driver(),
        };
        drv.worktree = worktree && !resume;
        let roster = self.roster();
        let tx = self.tx.clone();
        // A fresh launch is shown, Starting, before the daemon answers. A
        // resume already has its row.
        let proposed = (!resume).then(|| {
            let stream = drv.transport == crate::config::Transport::Stream;
            let proposed = self.show_starting(&cwd, &Provider::default(), stream);
            // Its first message is seeded once the launch is answered.
            self.remember_launch(
                &proposed,
                &cwd,
                &Provider::default(),
                Some(&profile),
                worktree,
                initial_prompt.clone(),
                false,
            );
            proposed
        });
        let deadline = self.launch_deadline;
        tokio::spawn(async move {
            let launched = within_launch_deadline(
                deadline,
                drv.spawn_as(cwd, &profile, resume_session_id, proposed.clone()),
            )
            .await;
            let sid = match launched {
                Ok(launch) => {
                    let verb = if resume { "Resumed" } else { "Spawned" };
                    let _ = tx.send(launch.told(format!("{verb} agent")));
                    let sid = launch.session_id;
                    roster.read().await;
                    if let Some(proposed) = proposed {
                        let _ = tx.send(AppMsg::Spawned {
                            proposed,
                            session_id: sid.clone(),
                            first_message: None,
                        });
                    }
                    sid
                }
                Err(e) => {
                    let _ = tx.send(match proposed {
                        Some(proposed) => AppMsg::SpawnFailed {
                            proposed,
                            error: e.to_string(),
                            timed_out: outcome_unknown(&e),
                            stopped: e.is::<crate::bus::Stopped>(),
                        },
                        None => AppMsg::Toast(format!("Spawn failed: {e}")),
                    });
                    return;
                }
            };
            if let Some(prompt) = initial_prompt {
                seed_prompt(&drv.claudemon, &roster, sid.as_str(), &prompt).await;
            }
        });
    }

    /// Restart a stopped agent by resuming its conversation: spawn
    /// `claude --resume <id>` in its cwd with the default profile. The id is the
    /// agent's own session id, which doubles as claude's transcript uuid (we pin
    /// `--session-id` at spawn), so claude reopens the prior conversation instead
    /// of starting blank. (claudemon keeps the old stopped session in its list
    /// until it's pruned; this adds a live one in the same directory.)
    pub(in crate::app) fn respawn(&mut self) {
        let Some(agent) = self.target_agent() else {
            return;
        };
        if let Some(notice) = agent.read_only_notice() {
            self.set_toast(notice);
            return;
        }
        if self.failed_launch(agent.session_id.as_str()).is_some() {
            let id = agent.session_id.to_string();
            self.relaunch(&id);
            return;
        }
        // A respawn would launch a NEW process on THIS machine in a directory
        // that names the peer's filesystem — spawning stays local-only.
        if agent.is_remote() {
            self.set_toast("remote session — respawn it on its own machine");
            return;
        }
        if !agent.is_stopped() {
            self.set_toast("agent is still running");
            return;
        }
        let session_id = agent.session_id.clone();
        let cwd = agent.cwd_str().to_string();
        if cwd.is_empty() {
            self.set_toast("no working directory");
            return;
        }
        let Some(profile) = self
            .profiles
            .iter()
            .find(|p| p.is_default)
            .or_else(|| self.profiles.first())
            .cloned()
        else {
            self.set_toast("no profile available");
            return;
        };
        self.set_toast("Resuming…");
        self.spawn_agent_in(cwd, profile, false, None, Some(session_id.into_string()));
    }
}

/// A launch bounded by `deadline`: one the daemon never answers is marked as
/// not confirmed rather than shown starting for good.
async fn within_launch_deadline<T>(
    deadline: std::time::Duration,
    launch: impl std::future::Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<T> {
    tokio::time::timeout(deadline, launch)
        .await
        .unwrap_or_else(|_| Err(LaunchTimedOut(deadline.as_secs()).into()))
}

/// Whether a failed launch may have happened all the same: it was not
/// answered in time, or its request went out and the answer never came (a bus
/// disconnect). Only a refusal, or a failure before the request went out,
/// says it did not.
pub(in crate::app) fn outcome_unknown(error: &anyhow::Error) -> bool {
    error.is::<LaunchTimedOut>() || error.is::<crate::bus::OutcomeUnknown>()
}

/// A launch not answered within its deadline: not a refusal, since the
/// daemon may have started the agent all the same.
#[derive(Debug)]
pub(in crate::app) struct LaunchTimedOut(u64);

impl std::fmt::Display for LaunchTimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the launch was not answered within {} s", self.0)
    }
}

impl std::error::Error for LaunchTimedOut {}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a refusal, or a failure before the request went out, says a
    /// launch did not start: a launch the deadline cut off, or whose answer
    /// was lost, is unknown. Classified as the launch task meets them, after
    /// the deadline wrapper, and through the context a caller may add.
    #[tokio::test]
    async fn a_launch_is_refused_only_when_the_hub_said_so() {
        let short = std::time::Duration::from_millis(20);
        let long = std::time::Duration::from_secs(5);
        let cut_off =
            within_launch_deadline(short, std::future::pending::<anyhow::Result<()>>()).await;
        assert!(outcome_unknown(&cut_off.unwrap_err()));
        let lost = within_launch_deadline(long, async {
            Err::<(), _>(anyhow::Error::new(crate::bus::OutcomeUnknown(
                "bus disconnected",
            )))
        })
        .await
        .unwrap_err()
        .context("launch.spawn");
        assert!(outcome_unknown(&lost), "{lost:#}");
        let refused = within_launch_deadline(long, async {
            Err::<(), _>(anyhow::anyhow!("no such provider"))
        })
        .await
        .unwrap_err();
        assert!(!outcome_unknown(&refused));
        let unsent = within_launch_deadline(long, async {
            Err::<(), _>(anyhow::anyhow!("bus write failed"))
        })
        .await
        .unwrap_err();
        assert!(!outcome_unknown(&unsent));
    }
}
