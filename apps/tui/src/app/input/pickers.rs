//! The model and handoff pickers, and the permission-mode cycle — the
//! overlays that change what the *session* is rather than what is on screen.

use super::*;
use crate::types::Agent;
use workspacer_kernel::CodexAccess;

impl App {
    /// Open the live model-switch picker for the target session. Managed
    /// sessions (codex/opencode/pi this TUI spawned) fetch their launchable
    /// models from the daemon; Claude and remote sessions allow free text.
    pub(in crate::app) fn open_model_picker(&mut self) {
        let Some(sid) = self.target_session() else {
            self.set_toast("no agent selected");
            return;
        };
        // A launch still being answered, a linked machine's Lookout (its
        // hub refuses the switch) or an offline hub's session: say so
        // instead of a picker that cannot apply.
        if self.blocked(&sid) {
            return;
        }
        let remote = self.is_remote_session(&sid);
        let provider = self.provider_for(&sid);
        let managed = !provider.is_claude();
        let cwd = self
            .target_agent()
            .and_then(|a| a.cwd.clone())
            .unwrap_or_default();
        self.picker = Some(Picker {
            title: format!("model · {provider}"),
            kind: PickerKind::Model {
                provider: provider.to_string(),
                effort: None,
            },
            session_id: sid.clone(),
            query: String::new(),
            items: Vec::new(),
            matched: Vec::new(),
            selected: 0,
            pending: managed && !remote,
            allow_free_text: true,
        });
        if managed && !remote {
            let cm = self.claudemon.clone();
            let tx = self.tx.clone();
            tokio::spawn(async move {
                let models = cm
                    .provider_models(provider.as_str(), cwd.as_str())
                    .await
                    .unwrap_or_default();
                let _ = tx.send(AppMsg::PickerModels {
                    session_id: sid,
                    models,
                });
            });
        }
    }

    /// Open the handoff provider chooser for the target session: pick who takes
    /// over, then build a brief and spawn that provider primed to read it.
    pub(in crate::app) fn open_handoff_picker(&mut self) {
        let Some(sid) = self.target_session() else {
            self.set_toast("no agent selected");
            return;
        };
        if self.blocked_by_launch(&sid) {
            return;
        }
        let Some(cwd) = self
            .target_agent()
            .and_then(|a| a.cwd.clone())
            .filter(|c| !c.is_empty())
        else {
            self.set_toast("no working directory for a handoff");
            return;
        };
        // The successor starts on the session's own machine, so only what that
        // one can launch: a missing CLI dies on argv. The SOURCE session's own
        // harness is kept listed either way: same-harness handoff (fresh
        // context) is the common case, and that session did run. Until the
        // machine has answered, every harness is listed.
        let items = crate::providers::successors(None, None);
        tokio::spawn(crate::providers::probe_successors(
            self.driver_for(&sid),
            sid.as_str().into(),
            self.tx.clone(),
        ));
        let mut picker = Picker {
            title: "hand off to".into(),
            kind: PickerKind::Handoff {
                cwd: cwd.into_string(),
            },
            session_id: sid,
            query: String::new(),
            items,
            matched: Vec::new(),
            selected: 0,
            pending: false,
            allow_free_text: false,
        };
        picker.rematch();
        self.picker = Some(picker);
    }

    /// Narrow the handoff picker open on `sid` to what its machine can start.
    pub(in crate::app) fn set_successors(&mut self, sid: &str, rows: &serde_json::Value) {
        let agent = self.all_agents.iter().find(|a| a.session_id == *sid);
        let source = agent.map(|a| a.provider.clone());
        let Some(p) = self
            .picker
            .as_mut()
            .filter(|p| p.session_id == sid && matches!(p.kind, PickerKind::Handoff { .. }))
        else {
            return;
        };
        let chosen = p.chosen().map(|item| item.id.clone());
        p.items = crate::providers::successors(Some(rows), source.as_ref());
        p.rematch();
        // The row under the cursor stays under it.
        let at = p
            .matched
            .iter()
            .position(|&i| Some(&p.items[i].id) == chosen.as_ref());
        p.selected = at.unwrap_or(0);
    }

    pub(in crate::app) fn handle_picker_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => self.picker = None,
            KeyCode::Enter => self.submit_picker(),
            KeyCode::Down => {
                if let Some(p) = self.picker.as_mut() {
                    if !p.matched.is_empty() {
                        p.selected = (p.selected + 1).min(p.matched.len() - 1);
                    }
                }
            }
            KeyCode::Up => {
                if let Some(p) = self.picker.as_mut() {
                    p.selected = p.selected.saturating_sub(1);
                }
            }
            KeyCode::Backspace => {
                if let Some(p) = self.picker.as_mut() {
                    p.query.pop();
                    p.rematch();
                }
            }
            KeyCode::Char(c) => {
                if let Some(p) = self.picker.as_mut() {
                    p.query.push(c);
                    p.rematch();
                }
            }
            _ => {}
        }
    }

    /// Apply the picker's selection: switch the model, or run the handoff.
    pub(in crate::app) fn submit_picker(&mut self) {
        let Some(p) = self.picker.take() else { return };
        // A highlighted list row wins; free text (the model picker) is the fallback.
        let chosen_id = p.chosen().map(|it| it.id.clone());
        let Picker {
            kind,
            session_id,
            query,
            ..
        } = p;
        match kind {
            PickerKind::Model { provider, effort } => {
                let model = chosen_id.or_else(|| {
                    let q = query.trim();
                    (!q.is_empty()).then(|| q.to_string())
                });
                let Some(model) = model else {
                    self.set_toast("no model chosen");
                    return;
                };
                self.apply_model_switch(session_id, provider, effort, model);
            }
            PickerKind::Handoff { cwd } => {
                let Some(target) = chosen_id else { return };
                self.do_handoff(session_id, cwd, target);
            }
        }
    }

    /// Push every model switch through the structural owner endpoint. Claudemon
    /// alone translates an accepted Claude PTY selection to `/model <marker>`.
    pub(in crate::app) fn apply_model_switch(
        &mut self,
        sid: String,
        provider: String,
        effort: Option<String>,
        model: String,
    ) {
        if self.blocked_by_offline_hub(&sid) {
            return;
        }
        let drv = self.driver_for(&sid);
        let cm = self.claudemon.clone();
        let roster = self.roster();
        let tx = self.tx.clone();
        let reopen = self.chat_session_id().filter(|id| !self.is_launch_row(id));
        let reopen_hub = reopen.as_deref().and_then(|id| self.hub_of(id));
        let limit = reopen
            .as_deref()
            .map_or(crate::app::CONVERSATION_PAGE, |id| self.conv_limit(id));
        let bus = self.bus.clone();
        tokio::spawn(async move {
            match drv
                .set_model(&sid, &provider, Some(&model), effort.as_deref())
                .await
            {
                Ok(outcome) => {
                    let message = if outcome.queued {
                        "Model switch queued — applies after the current turn"
                    } else {
                        "Model switch accepted"
                    };
                    let _ = tx.send(AppMsg::Toast(message.into()));
                    roster.read().await;
                    if let Some(reopen_sid) = reopen {
                        match (reopen_hub, bus) {
                            (Some(hub), Some(bus)) => {
                                crate::federation::fetch_remote_conversation(
                                    bus, hub, reopen_sid, limit, tx,
                                )
                                .await;
                            }
                            (Some(_), None) => {}
                            (None, _) => {
                                crate::app::tasks::fetch_transcript(&cm, &tx, reopen_sid, limit)
                                    .await
                            }
                        }
                    }
                }
                Err(err) => {
                    let _ = tx.send(AppMsg::Toast(format!("Model switch failed: {err}")));
                }
            }
        });
    }

    /// Build a handoff brief from `sid`, then spawn `target` (in `cwd`) primed to
    /// read it and continue — any harness → any harness, on the machine `sid` is
    /// on. A claude successor here seeds the brief into its composer (pasted,
    /// unsent) like the library-spawn flow; any other receives it as its first
    /// message.
    pub(in crate::app) fn do_handoff(&mut self, sid: String, cwd: String, target: String) {
        let target = Provider::from(target);
        let drv = self.driver_for(&sid);
        let roster = self.roster();
        let tx = self.tx.clone();
        let default_profile = self
            .profiles
            .iter()
            .find(|p| p.is_default)
            .or_else(|| self.profiles.first())
            .cloned();
        let source = self.all_agents.iter().find(|a| a.session_id == *sid);
        let held = source.and_then(|agent| handed_on(agent, &target));
        self.set_toast("Building handoff brief…");
        tokio::spawn(async move {
            let brief = match drv.handoff(&sid).await {
                Ok(b) => b,
                Err(e) => {
                    let _ = tx.send(AppMsg::Toast(format!("Handoff failed: {e}")));
                    return;
                }
            };
            let path = brief.path.unwrap_or_default();
            let prompt = format!(
                "You are taking over an in-progress session from another AI coding agent. \
                 First read the handoff brief at {path}, then continue the work from where it \
                 left off — don't start over or redo completed steps. Reply with a one-paragraph \
                 summary of the state and your next step."
            );
            if target.is_claude() && drv.hub.is_none() {
                let Some(profile) = default_profile else {
                    let _ = tx.send(AppMsg::Toast("no claude profile to hand off to".into()));
                    return;
                };
                let spawned = match held {
                    Some(_) => drv.spawn_asking(cwd, &profile).await,
                    None => drv.spawn(cwd, &profile, None).await,
                };
                match spawned {
                    Ok(new_sid) => {
                        let _ = tx.send(AppMsg::Toast(format!("Handed off → {target}")));
                        seed_prompt(&drv.claudemon, &roster, new_sid.as_str(), &prompt).await;
                    }
                    Err(e) => {
                        let _ = tx.send(AppMsg::Toast(format!("Successor spawn failed: {e}")));
                    }
                }
            } else {
                // The brief's prompt rides the launch (see `spawn_managed_as`).
                match drv
                    .spawn_managed_as(
                        target.as_str(),
                        &cwd,
                        None,
                        None,
                        false,
                        held,
                        None,
                        Some(&prompt),
                    )
                    .await
                {
                    Ok(launch) => {
                        let _ = tx.send(AppMsg::ManagedSpawned {
                            session_id: launch.session_id.clone(),
                            provider: match target.as_str().starts_with("acp:") {
                                true => Provider::Acp,
                                false => target.clone(),
                            },
                        });
                        let _ = tx.send(AppMsg::Toast(format!("Handed off → {target}")));
                        roster.read().await;
                        if let Some(error) = launch.message_error {
                            let _ = tx.send(AppMsg::FirstMessageUnsent {
                                session_id: launch.session_id,
                                text: prompt,
                                error,
                            });
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(AppMsg::Toast(format!("Successor spawn failed: {e}")));
                    }
                }
            }
        });
    }

    /// Cycle the target session's permission mode one step and push it to the
    /// daemon. Codex sessions cycle their access levels from the one they
    /// report ([`next_codex_access`]); other managed ones cycle ask⇄yolo; PTY
    /// (claude) sessions cycle default→acceptEdits→plan. A capability cliff
    /// (yolo→ask when spawned in bypass, opencode/pi) surfaces as a toast
    /// rather than crashing.
    pub(in crate::app) fn cycle_permission_mode(&mut self) {
        let Some(sid) = self.target_session() else {
            self.set_toast("no agent selected");
            return;
        };
        if self.blocked_by_launch(&sid) {
            return;
        }
        // `sessions.setPermissionMode` isn't routed across federation.
        if self.is_remote_session(&sid) {
            self.set_toast("remote session — change its mode on its own machine");
            return;
        }
        let provider = self.provider_for(&sid);
        let managed = !provider.is_claude();
        let cycle: &[&str] = if managed {
            &["ask", "yolo"]
        } else {
            &["default", "acceptEdits", "plan"]
        };
        let cur = self
            .perm_modes
            .get(sid.as_str())
            .map(String::as_str)
            .unwrap_or(cycle[0]);
        let idx = cycle.iter().position(|m| *m == cur).unwrap_or(0);
        let next = if provider == Provider::Codex {
            let agent = self.all_agents.iter().find(|a| a.session_id == *sid);
            let switched = self.perm_modes.get(sid.as_str());
            next_codex_access(agent, switched.map(String::as_str)).to_string()
        } else {
            cycle[(idx + 1) % cycle.len()].to_string()
        };
        let drv = self.driver();
        let tx = self.tx.clone();
        let sid2 = sid.clone();
        tokio::spawn(async move {
            match drv.set_permission_mode(&sid2, &next).await {
                Ok(mode) => {
                    let _ = tx.send(AppMsg::PermissionMode {
                        session_id: sid2.into(),
                        mode,
                    });
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::Toast(format!("mode: {e}")));
                }
            }
        });
    }
}

/// The access a handoff to `target` names. A Codex session at one of its two
/// levels below asking hands on no more than that: Codex keeps the level, and
/// any other agent, which has no such level, asks. Otherwise the launch's own
/// defaults decide.
fn handed_on(source: &Agent, target: &Provider) -> Option<CodexAccess> {
    let level = source.codex_access().filter(|level| level.is_sandboxed())?;
    Some(match target {
        Provider::Codex => level,
        _ => CodexAccess::Ask,
    })
}

/// The level a press moves a Codex session to: one step along
/// [`CodexAccess::ALL`] from the one it is at, wrapping from full access to the
/// least. `switched` is the last switch made here, for a row that says nothing.
///
/// An engine too old for the two levels below asking does not say a Codex
/// session's level, so there it is `ask` and full access; with nothing known at
/// all, the first press asks.
fn next_codex_access(agent: Option<&Agent>, switched: Option<&str>) -> CodexAccess {
    let level = agent
        .and_then(Agent::codex_access)
        .or_else(|| switched.map(CodexAccess::read));
    let Some(level) = level else {
        return CodexAccess::Ask;
    };
    let every = agent.is_some_and(|a| a.permission_mode.is_some()) || level.is_sandboxed();
    let from = CodexAccess::ALL.iter().position(|l| *l == level);
    match (every, level) {
        (false, CodexAccess::Full) => CodexAccess::Ask,
        (false, _) => CodexAccess::Full,
        (true, _) => CodexAccess::ALL[(from.unwrap_or(0) + 1) % CodexAccess::ALL.len()],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn codex(row: serde_json::Value) -> Agent {
        let mut agent = json!({"session_id":"s1","provider":"codex"});
        for (key, value) in row.as_object().unwrap() {
            agent[key] = value.clone();
        }
        serde_json::from_value(agent).unwrap()
    }

    #[test]
    fn a_codex_press_goes_one_level_on_from_the_reported_one() {
        for (at, next) in [
            ("read-only", CodexAccess::Workspace),
            ("workspace", CodexAccess::Ask),
            ("ask", CodexAccess::Full),
            ("yolo", CodexAccess::ReadOnly),
            // From a newer release: the least there is.
            ("network", CodexAccess::Workspace),
        ] {
            let agent = codex(json!({ "permission_mode": at }));
            // The row wins over a switch made here earlier.
            assert_eq!(next_codex_access(Some(&agent), Some("ask")), next, "{at}");
        }
    }

    #[test]
    fn a_handoff_never_gives_more_than_the_source_had() {
        for (at, codex_gets, claude_gets) in [
            (
                "read-only",
                Some(CodexAccess::ReadOnly),
                Some(CodexAccess::Ask),
            ),
            (
                "workspace",
                Some(CodexAccess::Workspace),
                Some(CodexAccess::Ask),
            ),
            (
                "network",
                Some(CodexAccess::ReadOnly),
                Some(CodexAccess::Ask),
            ),
            // As before: the launch's own defaults.
            ("ask", None, None),
            ("yolo", None, None),
        ] {
            let source = codex(json!({ "permission_mode": at }));
            assert_eq!(handed_on(&source, &Provider::Codex), codex_gets, "{at}");
            assert_eq!(handed_on(&source, &Provider::Claude), claude_gets, "{at}");
        }
    }

    #[test]
    fn an_older_engine_keeps_ask_and_full_access() {
        let silent = codex(json!({}));
        assert_eq!(next_codex_access(Some(&silent), None), CodexAccess::Ask);
        let asked = next_codex_access(Some(&silent), Some("ask"));
        assert_eq!(asked, CodexAccess::Full);
        let full = next_codex_access(Some(&silent), Some("yolo"));
        assert_eq!(full, CodexAccess::Ask);
    }
}
