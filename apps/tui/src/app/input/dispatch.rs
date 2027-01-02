//! The top of the key funnel: which context a key belongs to, the key →
//! action resolution, and the two paths a keystroke can leave by — a signal or
//! a message send.

use super::*;
use crate::composer::{pasted, pasted_line, Motion};

impl App {
    pub fn handle_key(&mut self, key: KeyEvent) {
        // A second press confirms only when nothing came between.
        self.armed_before = self.armed.take();
        // The help overlay swallows input: any key dismisses it (Ctrl-C still
        // quits, so a stuck overlay can never trap the user).
        if self.help {
            if is_ctrl_c(&key) {
                self.request_quit();
            } else {
                self.help = false;
            }
            return;
        }
        // Text-entry / raw modes capture keys literally — before the keymap.
        if self.spawn_form.is_some() {
            self.handle_spawn_key(key);
            return;
        }
        if self.palette.is_some() {
            self.handle_palette_key(key);
            return;
        }
        // The model / handoff-provider picker captures keys while it's open.
        if self.picker.is_some() {
            self.handle_picker_key(key);
            return;
        }
        // The content-search modal captures keys while it's open.
        if self.search.is_some() {
            self.handle_search_key(key);
            return;
        }
        // So does the note of a refusal.
        if self.deny_note.is_some() {
            self.handle_deny_note_key(key);
            return;
        }
        // The rename overlay captures text until enter/esc.
        if self.rename.is_some() {
            self.handle_rename_key(key);
            return;
        }
        // The notes scratchpad is a modal with view/edit modes.
        if self.notes_view.is_some() {
            self.handle_notes_key(key);
            return;
        }
        // The remote-nodes overlay captures keys while it's open, so `w` means
        // wake here and nothing else — and so the confirmation step can own
        // EVERY key while it is armed.
        if self.nodes_view.is_some() {
            self.handle_nodes_key(key);
            return;
        }
        // The sidebar-cleanup chooser owns every key while it is open.
        if self.cleanup_chooser {
            self.handle_cleanup_key(key);
            return;
        }
        // A docked pane owns the keys while it holds focus. Ctrl-w h/l moves focus
        // back to the chat, so the binding that got you here also gets you out.
        if self.side_focused() {
            // Ctrl-w alone hands focus back — a docked pane is one window, so
            // there is no direction to pick, and the pane's own keys stay free.
            if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('w') {
                self.focus_side(false);
                return;
            }
            if let Some(crate::app::SideKind::Changes) = self.side.as_ref().map(|p| p.kind) {
                self.handle_changes_key(key);
                return;
            }
        }
        // The runs overlay is read-only — it only needs a way out.
        if self.runs_open.is_some() {
            match key.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('h') | KeyCode::Char('W') => {
                    self.close_runs();
                }
                // A manual nudge, for when you don't want to wait for the tick.
                KeyCode::Char('r') => self.refresh_runs(),
                _ => {}
            }
            return;
        }
        // The sidebar filter captures keys literally while it's being typed.
        if self.filter_editing {
            self.handle_filter_key(key);
            return;
        }
        // The `:` ex-command line captures keys while it's open.
        if self.cmdline.is_some() {
            self.handle_cmdline_key(key);
            return;
        }
        // When attached to the live terminal, every key goes to Claude (so
        // Ctrl-C interrupts the agent, not the TUI). Ctrl-] detaches.
        if self.term_attached() {
            self.handle_terminal_key(key);
            return;
        }
        // The composer captures characters when typing a message/answer.
        if matches!(self.view, View::Agent { .. }) && self.insert_mode {
            self.handle_insert_key(key);
            return;
        }

        // Normal / navigation mode: feed the key into the pending sequence and
        // let the keymap decide. This powers the leader (which-key) menu and any
        // multi-key binding, while single-key bindings still fire on first press.
        let chord = Chord::from_event(&key);

        // Esc abandons a half-typed sequence (or a pending count) — and only
        // that; it doesn't also fire Esc's own binding.
        if (!self.pending_keys.is_empty() || self.count.is_some()) && key.code == KeyCode::Esc {
            self.pending_keys.clear();
            self.count = None;
            return;
        }

        // Question stepper keys, intercepted before the keymap (like the
        // positional 1-9 answer keys): Enter confirms the current multi-select
        // question's toggles; Esc steps back to the previous question mid-set.
        // Only where the stepper is actually visible (the list detail pane and
        // the transcript's ask block) — in terminal mode no stepper renders
        // and Enter must keep meaning attach.
        if self.pending_keys.is_empty()
            && self.target_has_question()
            && self.key_context() != Context::AgentTerminal
        {
            if key.code == KeyCode::Enter && self.current_question_is_multiselect() {
                self.question_confirm_multiselect();
                return;
            }
            if key.code == KeyCode::Esc && self.question_can_step_back() {
                self.question_back();
                return;
            }
        }

        // Vim count prefix: a leading digit accumulates a count for the next
        // motion (e.g. `3j`). Skipped when a question is pending — there `1`-`9`
        // answer it — and `0` only extends an existing count (never starts one).
        if self.pending_keys.is_empty() && !self.target_has_question() {
            if let KeyCode::Char(c @ '0'..='9') = key.code {
                if !key.modifiers.contains(KeyModifiers::CONTROL) {
                    let d = (c as u8 - b'0') as usize;
                    if !(d == 0 && self.count.is_none()) {
                        self.count =
                            Some(self.count.unwrap_or(0).saturating_mul(10).saturating_add(d));
                        return;
                    }
                }
            }
        }

        self.pending_keys.push(chord);
        let ctxs = [Context::Global, self.key_context()];
        // Leader + a digit teleports to a harpoon slot — positional, like the
        // answer keys, so it isn't nine separate keymap entries. A user-defined
        // `<leader> <digit>` override still wins, though: only intercept when no
        // explicit keymap binding claims the sequence.
        if self.pending_keys.len() == 2
            && self.pending_keys[0] == self.keymap.leader()
            && matches!(
                self.keymap.resolve(&ctxs, &self.pending_keys),
                KeyMatch::None
            )
        {
            if let KeyCode::Char(d @ '1'..='9') = key.code {
                if !key.modifiers.contains(KeyModifiers::CONTROL) {
                    self.pending_keys.clear();
                    // Consume any pending vim count so it can't leak into the
                    // next motion (mirrors dispatch_action's `self.count.take()`).
                    self.count = None;
                    self.harpoon_jump((d as u8 - b'0') as usize);
                    return;
                }
            }
        }
        match self.keymap.resolve(&ctxs, &self.pending_keys) {
            KeyMatch::Action(action) => {
                self.pending_keys.clear();
                self.dispatch_action(action);
            }
            // Keep collecting; the which-key popup renders from `pending_keys`.
            KeyMatch::Pending => {}
            KeyMatch::None => {
                // Dead end. A lone unbound key falls back to the positional
                // answer keys (1–9), which live outside the remappable keymap.
                let was_single = self.pending_keys.len() == 1;
                self.pending_keys.clear();
                // Abandon any pending vim count too, so it can't leak into the
                // next motion (mirrors dispatch_action's `self.count.take()`
                // and the harpoon-jump reset above).
                self.count = None;
                if was_single {
                    if let KeyCode::Char(c @ '1'..='9') = key.code {
                        if !key.modifiers.contains(KeyModifiers::CONTROL) {
                            self.answer_option(c);
                        }
                    }
                }
            }
        }
    }

    /// Which binding table the current view uses.
    pub(crate) fn key_context(&self) -> Context {
        match &self.view {
            View::List => Context::List,
            View::Agent { .. } => {
                let on_shell = matches!(self.active_tab().map(|t| t.kind), Some(TabKind::Shell));
                if on_shell || self.chat_mode == ChatMode::Terminal {
                    Context::AgentTerminal
                } else {
                    Context::AgentTranscript
                }
            }
        }
    }

    /// Execute a resolved keymap action. Actions are semantic; a few check the
    /// active tab so they no-op where they don't apply (e.g. transcript toggle
    /// on a shell tab).
    pub(in crate::app) fn dispatch_action(&mut self, action: Action) {
        use Action::*;
        // Consume any pending count: motions repeat / jump by it, every other
        // action just clears it.
        let count = self.count.take();
        let n = count.unwrap_or(1);
        match action {
            Quit => self.request_quit(),
            Back => self.close_chat(),
            Refresh => self.refresh(),
            Help => self.help = true,
            Palette => self.open_palette(),
            SelectNext => {
                // `select_next` saturates at `agents.len()`, so cap the repeat
                // count to the number of rows — a huge typed count must not
                // spin a billions-of-iterations busy loop on the UI thread.
                for _ in 0..n.min(self.agents.len()) {
                    self.select_next();
                }
            }
            SelectPrev => {
                // `select_prev` saturates at 0, so at most `selected` steps do
                // any work; clamp the loop to that.
                for _ in 0..n.min(self.selected) {
                    self.select_prev();
                }
            }
            SelectFirst => self.selected = 0,
            // `G` goes to the last agent, or to agent N with a count (`5G`).
            SelectLast => {
                self.selected = match count {
                    Some(c) => c.min(self.agents.len()),
                    None => self.agents.len(),
                };
            }
            JumpAttention => self.jump_to_attention(),
            OpenAgent => self.open_agent(),
            OpenAgentTerminal => {
                if self.selected_agent().is_some() {
                    self.open_agent();
                    self.new_terminal_tab();
                }
            }
            OpenRuns => self.open_runs(),
            OpenChanges => self.toggle_side(crate::app::SideKind::Changes),
            OpenNotes => self.open_notes(),
            RemoteNodes => self.open_nodes(),
            RenameAgent => self.open_rename(),
            Respawn => self.respawn(),
            NewAgent => self.open_spawn(),
            NewTerminal => self.new_terminal_tab(),
            CloseTab => self.close_tab(),
            TabNext => self.tab_next(),
            TabPrev => self.tab_prev(),
            ToggleTranscript => {
                let on_shell = matches!(self.active_tab().map(|t| t.kind), Some(TabKind::Shell));
                if !on_shell {
                    self.toggle_chat_mode();
                }
            }
            Attach => {
                // Not to a launch still being answered: its keystrokes would
                // go to an id the daemon may not know, or may confirm under
                // another.
                if let Some(sid) = self.open_session_id() {
                    if self.open_shell_tab().is_none() && self.is_stopped_session(&sid) {
                        // Nothing takes its keys: a message to it, written in
                        // its chat, resumes it.
                        self.toggle_chat_mode();
                        self.dispatch_action(InsertMode);
                    } else if !self.blocked_by_launch(&sid) {
                        self.term_attached = true;
                    }
                }
            }
            InsertMode => {
                // Nothing typed can reach a linked machine's Lookout: say so
                // now rather than after the draft.
                let read_only = self
                    .target_agent()
                    .and_then(crate::types::Agent::read_only_notice);
                match read_only {
                    Some(notice) => self.set_toast(notice),
                    None => self.insert_mode = true,
                }
            }
            ScrollDown => {
                self.chat_follow = false;
                self.chat_scroll = self.chat_scroll.saturating_add(n);
            }
            ScrollUp => {
                self.chat_follow = false;
                // Scrolling up against the top of a windowed transcript asks
                // the daemon for the history above it.
                if self.chat_scroll == 0 {
                    self.load_older();
                }
                self.chat_scroll = self.chat_scroll.saturating_sub(n);
            }
            Approve => self.approve("yes", "Approved"),
            // A plan is refused to be changed: ask what to change.
            Deny if self
                .target_agent()
                .is_some_and(|a| a.waiting_plan().is_some()) =>
            {
                self.open_deny_note()
            }
            Deny => self.approve("no", "Denied"),
            DenyWithNote => self.open_deny_note(),
            ApproveAlways => self.approve("always", "Approved (always)"),
            Interrupt => self.signal("SIGINT", "Interrupted"),
            SendHeld => self.send_held(),
            Stop => {
                // On a failed launch's row there is nothing to stop: X
                // dismisses the row instead.
                let failed = self
                    .target_session()
                    .filter(|sid| self.failed_launch(sid).is_some());
                match failed {
                    Some(sid) => {
                        self.dismiss_launch(&sid);
                    }
                    // In the list X only dismisses failed launches: an
                    // agent is stopped from its chat.
                    None if matches!(self.view, View::List) => {}
                    None => self.signal("SIGTERM", "Stopped"),
                }
            }
            SplitRight => self.split_pane(SplitDir::Columns),
            SplitDown => self.split_pane(SplitDir::Rows),
            FocusNextPane => self.focus_pane(1),
            FocusPrevPane => self.focus_pane(-1),
            ClosePane => self.close_pane(),
            OnlyPane => self.only_pane(),
            HarpoonToggle => self.harpoon_toggle(),
            AltAgent => self.alt_agent(),
            JumpBack => self.jump_history(-1),
            JumpForward => self.jump_history(1),
            ToggleStopped => self.toggle_stopped(),
            CleanupSidebar => self.open_cleanup(),
            UndoCleanup => self.undo_cleanup(),
            ChatsProblemRead => self.chats_problem_read(),
            OpenFilter => self.open_filter(),
            OpenCmdline => {
                self.cmdline = Some(String::new());
                // `:q` repeated is a second press: opening the line for it
                // must not disarm the first.
                self.keep_quit_armed();
            }
            OpenSearch => self.open_search(),
            SwitchModel => self.open_model_picker(),
            CyclePermissionMode => self.cycle_permission_mode(),
            Handoff => self.open_handoff_picker(),
            UseFirstMessage => self.use_first_message(),
        }
    }

    // ── cross-agent content search ────────────────────────────────────────

    pub(in crate::app) fn handle_insert_key(&mut self, key: KeyEvent) {
        let held = |mods| key.modifiers.contains(mods);
        // Ctrl+Alt together is AltGr on Windows consoles
        // (`@ { } [ ] \ | ~ €`): text.
        let alt_gr = held(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let (ctrl, alt) = (
            held(KeyModifiers::CONTROL) && !alt_gr,
            held(KeyModifiers::ALT) && !alt_gr,
        );
        let by_word = ctrl || alt;
        match key.code {
            KeyCode::Esc => self.insert_mode = false,
            // Shift+Enter only where the terminal tells it from Enter.
            KeyCode::Enter if alt || held(KeyModifiers::SHIFT) => self.input.insert("\n"),
            KeyCode::Enter => self.send_input(),
            KeyCode::Backspace if by_word => self.input.delete(Motion::WordLeft),
            KeyCode::Backspace => self.input.delete(Motion::Left),
            KeyCode::Delete if by_word => self.input.delete(Motion::WordRight),
            KeyCode::Delete => self.input.delete(Motion::Right),
            KeyCode::Left if by_word => self.input.go(Motion::WordLeft),
            KeyCode::Left => self.input.go(Motion::Left),
            KeyCode::Right if by_word => self.input.go(Motion::WordRight),
            KeyCode::Right => self.input.go(Motion::Right),
            KeyCode::Up => self.input.up(),
            KeyCode::Down => self.input.down(),
            KeyCode::Home if ctrl => self.input.go(Motion::Start),
            KeyCode::Home => self.input.go(Motion::LineStart),
            KeyCode::End if ctrl => self.input.go(Motion::End),
            KeyCode::End => self.input.go(Motion::LineEnd),
            // Ctrl/Alt chords are never text: a global one that keeps the
            // user in this composer (Ctrl-C asks to quit, Ctrl-K opens the
            // palette) runs, a few edit as in a shell, any other is ignored.
            KeyCode::Char(c) if by_word => {
                let chord = Chord::from_event(&key);
                if let Some(action @ (Action::Quit | Action::Palette)) =
                    self.keymap.action(Context::Global, chord)
                {
                    self.dispatch_action(action);
                    return;
                }
                match c {
                    // A new line in every terminal.
                    'j' if ctrl => self.input.insert("\n"),
                    'a' if ctrl => self.input.go(Motion::LineStart),
                    'e' if ctrl => self.input.go(Motion::LineEnd),
                    'b' if alt => self.input.go(Motion::WordLeft),
                    'f' if alt => self.input.go(Motion::WordRight),
                    // Ctrl+Backspace, in most terminals.
                    'h' if ctrl => self.input.delete(Motion::WordLeft),
                    'w' if ctrl => self.input.delete(Motion::WordLeft),
                    'u' if ctrl => self.input.delete(Motion::LineStart),
                    _ => {}
                }
            }
            KeyCode::Char(c) => self.input.insert(c.encode_utf8(&mut [0; 4])),
            _ => {}
        }
    }

    /// Text pasted into the terminal, for whatever [`App::handle_key`] would
    /// give a typed letter to. It is only ever text: where letters are
    /// commands, nothing of it runs.
    pub fn handle_paste(&mut self, text: &str) {
        self.armed_before = None;
        self.armed = None;
        let line = pasted_line(text);
        if self.help {
        } else if let Some(form) = self.spawn_form.as_mut() {
            form.cwd.push_str(&line);
            form.completions.clear();
        } else if let Some(palette) = self.palette.as_mut() {
            palette.query.push_str(&line);
            palette.refilter();
        } else if let Some(picker) = self.picker.as_mut() {
            picker.query.push_str(&line);
            picker.rematch();
        } else if let Some(search) = self.search.as_mut() {
            search.query.push_str(&line);
            self.search_typed();
        } else if let Some(form) = self.deny_note.as_mut() {
            form.input.push_str(&line);
        } else if let Some(form) = self.rename.as_mut() {
            form.input.push_str(&line);
        } else if let Some(notes) = self.notes_view.as_mut() {
            if notes.editing {
                notes.text.push_str(&pasted(text));
            }
        } else if self.nodes_view.is_some()
            || self.cleanup_chooser
            || self.side_focused()
            || self.runs_open.is_some()
        {
        } else if self.filter_editing {
            self.filter.get_or_insert_default().push_str(&line);
            self.apply_filter();
        } else if let Some(command) = self.cmdline.as_mut() {
            command.push_str(&line);
        } else if self.term_attached() {
            self.paste_into_terminal(text);
        } else if self.insert_mode && matches!(self.view, View::Agent { .. }) {
            self.input.insert(&pasted(text));
        } else if self.key_context() == Context::AgentTranscript {
            // Outside insert mode it goes to the composer all the same.
            self.pending_keys.clear();
            self.dispatch_action(Action::InsertMode);
            if self.insert_mode {
                self.input.insert(&pasted(text));
            }
        } else if self.key_context() == Context::AgentTerminal {
            self.set_toast("attach to the terminal (i) to paste into it");
        }
    }

    // ── action helpers ────────────────────────────────────────────────────

    pub(in crate::app) fn signal(&mut self, signal: &str, ok: &str) {
        let Some(sid) = self.target_session() else {
            return;
        };
        if self.blocked(&sid) {
            return;
        }
        // `driver_for`: remote sessions signal via `hub:<peer>/sessions.signal`.
        let drv = self.driver_for(&sid);
        let signal = signal.to_string();
        self.dispatch(ok, async move { drv.signal(&sid, &signal).await });
    }

    /// Send the queued messages that the hub holds back.
    fn send_held(&mut self) {
        let Some(agent) = self.target_agent().filter(|agent| agent.held.is_some()) else {
            return;
        };
        let sid = agent.session_id.clone();
        if self.blocked(sid.as_str()) {
            return;
        }
        let drv = self.driver_for(sid.as_str());
        self.dispatch("Sent the held messages", async move {
            drv.send_held(sid.as_str()).await
        });
    }

    /// Send the composer's contents — as an answer if the agent is on a
    /// question, otherwise as a chat message. Mirrors the `/remote` heuristic.
    ///
    /// Free text against a multi-question set answers the CURRENT question and
    /// advances the stepper (submission happens after the last); a chat message
    /// echoes optimistically into the transcript until the refold carries it.
    pub(in crate::app) fn send_input(&mut self) {
        let text = self.input.trim().to_string();
        if text.is_empty() {
            return;
        }
        if let Some((sid, qs)) = self.target_questions() {
            if self.blocked(&sid) {
                return;
            }
            self.input.clear();
            // An answer is typed into a terminal agent's own question, where
            // a new line or a tab is a key.
            let text = if self.is_stream_session(&sid) {
                text
            } else {
                text.replace(['\n', '\t'], " ")
            };
            if qs.len() > 1 {
                self.question_record_and_advance(&sid, &qs, text);
                return;
            }
            self.question_flow = None;
            // `driver_for`: remotely, answer text rides the message path.
            let drv = self.driver_for(&sid);
            self.dispatch(
                "Answered",
                async move { drv.answer_text(&sid, &text).await },
            );
            return;
        }
        let Some(agent) = self.target_agent() else {
            return;
        };
        let sid = agent.session_id.clone();
        if let Some((_, failure)) = self.failed_launch(sid.as_str()) {
            // Nothing to send to: the text stays where it is.
            let what = failure.label();
            self.set_toast(format!(
                "{what} — S relaunches it with this text, X dismisses it"
            ));
            return;
        }
        if self.launching.contains(sid.as_str()) {
            self.hold_for_launch(sid.as_str(), text);
            return;
        }
        if self.blocked_by_offline_hub(sid.as_str()) {
            return;
        }
        self.input.clear();
        self.send_chat(sid, text);
    }

    /// Keep a message typed into a chat whose launch is not answered yet: it
    /// is echoed now and sent once the launch is confirmed (to the id it is
    /// confirmed under), or handed back if it is refused. One at a time; a
    /// second stays in the composer.
    fn hold_for_launch(&mut self, proposed: &str, text: String) {
        if self.launch_held.contains_key(proposed) {
            self.set_toast("still starting — one message is already waiting to be sent");
            return;
        }
        self.input.clear();
        if !text.starts_with('/') {
            self.pending_echo = Some(text.clone());
            self.invalidate_transcript_cache();
        }
        self.launch_held.insert(proposed.to_string(), text);
        self.set_toast("Will send once the agent is up");
    }

    /// Send `text` to `sid` as a chat message, with an optimistic echo when
    /// that chat is the one shown.
    /// A launch's first message, then a message held for it, from one task
    /// so the agent gets them in that order. A first message that fails is
    /// handed back with the held one after it, rather than sending the held
    /// one alone ahead of it.
    pub(in crate::app) fn send_in_order(
        &mut self,
        sid: SessionId,
        first: String,
        held: Option<String>,
    ) {
        let drv = self.driver_for(sid.as_str());
        let tx = self.tx.clone();
        tokio::spawn(async move {
            if let Err(e) = drv.message(sid.as_str(), &first).await {
                let text = match held {
                    Some(held) => crate::app::session::join_text(first, held),
                    None => first,
                };
                let _ = tx.send(AppMsg::FirstMessageUnsent {
                    session_id: sid,
                    text,
                    error: e.to_string(),
                });
                return;
            }
            if let Some(held) = held {
                if let Err(e) = drv.message(sid.as_str(), &held).await {
                    let _ = tx.send(AppMsg::SendFailed {
                        session_id: sid,
                        text: held,
                        error: e.to_string(),
                    });
                }
            }
        });
    }

    /// Stopped session `sid` of this machine, when a message may start it
    /// again. Where one to the assistant goes is the hub's to say.
    fn resumable(&self, sid: &str) -> Option<(crate::types::Agent, crate::profiles::Profile)> {
        let agent = self.all_agents.iter().find(|a| a.session_id == sid)?;
        let ready = agent.is_stopped() && !agent.lookout && !agent.cwd_str().is_empty();
        (ready && !agent.is_remote()).then(|| Some((agent.clone(), self.default_profile()?)))?
    }

    pub(in crate::app) fn send_chat(&mut self, sid: SessionId, text: String) {
        // Optimistic echo: render the message as a pending user turn now; the
        // refold that includes it (or a failure) retires it. Slash commands
        // don't echo — the daemon records them as filtered meta
        // (<command-name>…), so no refold could ever retire theirs.
        if !text.starts_with('/') && self.chat_session_id().as_deref() == Some(sid.as_str()) {
            self.pending_echo = Some(text.clone());
            self.invalidate_transcript_cache();
        }
        // `driver_for`: a remote chat sends via `hub:<peer>/sessions.sendMessage`.
        let mut drv = self.driver_for(sid.as_str());
        let stopped = self.resumable(sid.as_str());
        if stopped.is_some() {
            drv.transport = self.respawn_transport(sid.as_str());
        }
        let cm = self.claudemon.clone();
        let roster = self.roster();
        let tx = self.tx.clone();
        let limit = self.conv_limit(sid.as_str());
        tokio::spawn(async move {
            let remote = drv.hub.is_some();
            let sent = match stopped {
                Some((agent, profile)) => drv.message_stopped(agent, &profile, &text).await,
                None => drv.message(sid.as_str(), &text).await.map(|()| sid.clone()),
            };
            match sent {
                Ok(sid) => {
                    let _ = tx.send(AppMsg::Toast("Sent".into()));
                    roster.read().await;
                    // The delta feed carries the echo and the reply; this just
                    // closes the gap if the send landed before we subscribed.
                    // Remotely there is no delta feed at all: the round trip
                    // through the federation link IS the refresh.
                    if remote {
                        if let (Some(bus), Some(hub)) = (drv.bus.clone(), drv.hub.clone()) {
                            crate::federation::fetch_remote_conversation(
                                bus,
                                hub,
                                sid.into_string(),
                                limit,
                                tx,
                            )
                            .await;
                        }
                    } else {
                        crate::app::tasks::fetch_transcript(&cm, &tx, sid.into_string(), limit)
                            .await;
                    }
                }
                Err(e) => {
                    let _ = tx.send(AppMsg::SendFailed {
                        session_id: sid,
                        text,
                        error: e.to_string(),
                    });
                }
            }
        });
    }
}

/// Ctrl-C, the universal escape hatch — honored even while the help overlay is
/// up so the user can always quit.
pub(super) fn is_ctrl_c(key: &KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::input::testutil::*;
    use crossterm::event::KeyCode;

    #[test]
    fn normal_q_quits() {
        let mut app = app_with_agents(2);
        app.handle_key(ch('q'));
        assert!(app.should_quit);
    }

    #[test]
    fn normal_j_k_navigate_the_sidebar() {
        let mut app = app_with_agents(3);
        app.selected = 0;
        app.handle_key(ch('j'));
        app.handle_key(ch('j'));
        assert_eq!(app.selected, 2, "two j's step down two rows");
        app.handle_key(ch('k'));
        assert_eq!(app.selected, 1, "k steps back up");
    }

    #[test]
    fn normal_g_and_shift_g_jump_first_and_last() {
        let mut app = app_with_agents(3);
        app.handle_key(ch('G'));
        assert_eq!(app.selected, 3, "G jumps to the last agent row");
        app.handle_key(ch('g'));
        assert_eq!(app.selected, 0, "g jumps to the first (dashboard) row");
    }

    #[test]
    fn ctrl_k_opens_palette_and_question_help_opens_help() {
        let mut app = app_with_agents(1);
        app.handle_key(ctrl('k'));
        assert!(app.palette.is_some(), "ctrl+k opens the command palette");
        app.palette = None;
        app.handle_key(ch('?'));
        assert!(app.help, "? opens the help overlay");
    }

    // ── vim counts ──────────────────────────────────────────────────────────

    #[test]
    fn count_prefix_repeats_a_motion_then_clears() {
        let mut app = app_with_agents(3);
        app.selected = 0;
        app.handle_key(ch('3'));
        assert_eq!(app.count, Some(3), "a leading digit accumulates a count");
        app.handle_key(ch('j'));
        assert_eq!(app.selected, 3, "3j steps down three rows");
        assert_eq!(app.count, None, "the count is consumed by the motion");
    }

    #[test]
    fn count_then_shift_g_jumps_to_that_agent() {
        let mut app = app_with_agents(3);
        feed(&mut app, "2");
        app.handle_key(ch('G'));
        assert_eq!(app.selected, 2, "2G jumps to agent #2");
    }

    #[test]
    fn leading_zero_does_not_start_a_count() {
        let mut app = app_with_agents(3);
        app.selected = 1;
        app.handle_key(ch('0'));
        assert_eq!(app.count, None, "a bare 0 never starts a count");
        assert_eq!(app.selected, 1, "and resolves to nothing here");
    }

    #[test]
    fn esc_abandons_a_pending_count() {
        let mut app = app_with_agents(2);
        app.handle_key(ch('3'));
        assert_eq!(app.count, Some(3));
        app.handle_key(code(KeyCode::Esc));
        assert_eq!(app.count, None, "esc clears the pending count");
        assert!(!app.should_quit, "and doesn't also fire Esc's own binding");
    }

    #[test]
    fn huge_count_motion_is_bounded_not_a_busy_loop() {
        use std::time::Instant;
        let mut app = app_with_agents(3);
        app.selected = 0;
        // A pathologically large vim count — as if the user held the digit
        // prefix on auto-repeat before a `j` motion. `select_next` already
        // saturates at `agents.len()`, so the repeat loop must clamp its
        // iteration count to the number of rows instead of literally spinning
        // billions of times on the UI thread.
        app.count = Some(5_000_000_000);
        let start = Instant::now();
        app.handle_key(ch('j'));
        let elapsed = start.elapsed();
        assert_eq!(app.selected, 3, "selection still clamps to the last row");
        assert!(
            elapsed.as_secs() < 1,
            "a huge count must not spin a busy loop (took {elapsed:?})"
        );
    }

    // ── leader / which-key chords ───────────────────────────────────────────

    #[test]
    fn leader_alone_is_pending_and_fires_nothing() {
        let mut app = app_with_agents(1);
        app.handle_key(ch(' '));
        assert_eq!(app.pending_keys.len(), 1, "leader is held pending");
        assert!(
            app.spawn_form.is_none() && !app.should_quit,
            "nothing fired yet"
        );
    }

    #[test]
    fn leader_a_opens_the_spawn_form() {
        let mut app = app_with_agents(1);
        feed(&mut app, " a");
        assert!(
            app.spawn_form.is_some(),
            "<leader> a is the new-agent chord"
        );
        assert!(
            app.pending_keys.is_empty(),
            "the chord resolved and cleared"
        );
    }

    #[tokio::test]
    async fn leader_slash_opens_cross_agent_search() {
        let mut app = app_with_agents(1);
        feed(&mut app, " /");
        assert!(app.search.is_some(), "<leader> / opens content search");
    }

    #[test]
    fn leader_digit_is_a_positional_harpoon_jump() {
        let mut app = app_with_agents(1);
        feed(&mut app, " 1");
        // No pins, so the jump only toasts — but the chord must be consumed and
        // must not fall through to a count or a global action.
        assert!(
            app.pending_keys.is_empty(),
            "the leader+digit chord is consumed"
        );
        assert_eq!(app.count, None);
        assert!(!app.should_quit);
    }

    #[test]
    fn user_leader_digit_override_beats_the_harpoon_jump() {
        let mut app = app_with_agents(1);
        // A user override: `<leader> 5` -> quit, stored in the Global table.
        assert!(app.keymap.set(Context::Global, "<leader> 5", "quit"));
        feed(&mut app, " 5");
        assert!(
            app.should_quit,
            "a configured <leader> 5 binding must fire, not the positional harpoon jump"
        );
        assert!(
            app.pending_keys.is_empty(),
            "the chord resolved and cleared"
        );
    }

    #[test]
    fn count_before_harpoon_jump_does_not_leak_into_the_next_motion() {
        let mut app = app_with_agents(3);
        app.selected = 0;
        // Type a count, then a <leader><digit> harpoon teleport.
        app.handle_key(ch('3'));
        assert_eq!(app.count, Some(3), "the leading digit accumulates a count");
        feed(&mut app, " 2"); // <leader>2 — jump to harpoon slot 2 (no pins: toasts)
        assert!(
            app.pending_keys.is_empty(),
            "the leader+digit chord is consumed"
        );
        assert_eq!(
            app.count, None,
            "the harpoon jump must consume the pending count, not leak it \
             into the next motion"
        );
        // Prove the leak concretely: a following `j` must move exactly one row.
        app.handle_key(ch('j'));
        assert_eq!(
            app.selected, 1,
            "j after the jump moves one row, not the stale count of 3"
        );
    }

    #[test]
    fn count_before_a_dead_end_key_does_not_leak_into_the_next_motion() {
        let mut app = app_with_agents(3);
        app.selected = 0;
        // Type a count, then an unbound / dead-end key (`z` is not a default
        // binding in Global or List), which resolves to KeyMatch::None.
        app.handle_key(ch('3'));
        assert_eq!(app.count, Some(3), "the leading digit accumulates a count");
        app.handle_key(ch('z')); // dead end — clears pending_keys
        assert!(
            app.pending_keys.is_empty(),
            "the dead-end key clears the pending sequence"
        );
        assert_eq!(
            app.count, None,
            "an interrupting dead-end key must abandon the pending count, \
             not leak it into the next motion"
        );
        // Prove the leak concretely: a following `j` must move exactly one row,
        // not the stale count of 3.
        app.handle_key(ch('j'));
        assert_eq!(
            app.selected, 1,
            "j after the dead-end key moves one row, not the stale count of 3"
        );
    }

    #[test]
    fn esc_abandons_a_pending_leader_chord() {
        let mut app = app_with_agents(1);
        app.handle_key(ch(' '));
        assert_eq!(app.pending_keys.len(), 1);
        app.handle_key(code(KeyCode::Esc));
        assert!(
            app.pending_keys.is_empty(),
            "esc drops the half-typed chord"
        );
    }

    #[test]
    fn unknown_normal_key_is_a_harmless_noop() {
        let mut app = app_with_agents(2);
        app.handle_key(ch('z'));
        assert!(app.pending_keys.is_empty() && !app.should_quit && app.count.is_none());
    }

    // ── insert / compose mode routing ───────────────────────────────────────

    #[tokio::test]
    async fn i_enters_insert_mode_in_the_transcript() {
        let mut app = app_with_agents(1);
        app.open_agent();
        app.chat_mode = ChatMode::Transcript; // 'i' = Attach in terminal mode
        app.handle_key(ch('i'));
        assert!(
            app.insert_mode,
            "i enters compose mode in the transcript context"
        );
    }

    #[tokio::test]
    async fn insert_mode_typing_appends_to_the_composer() {
        let mut app = app_with_agents(1);
        app.open_agent();
        app.insert_mode = true;
        feed(&mut app, "hi");
        assert_eq!(
            app.input, "hi",
            "characters land in the composer, not the keymap"
        );
    }

    /// `s1`'s transcript, its composer open and holding `text`.
    async fn composing(text: &str) -> App {
        let mut app = app_in_agent_view(1).await;
        app.chat_mode = ChatMode::Transcript;
        app.insert_mode = true;
        app.input = text.into();
        app
    }

    fn press(app: &mut App, code: KeyCode, mods: KeyModifiers) {
        app.handle_key(KeyEvent::new(code, mods));
    }

    #[tokio::test]
    async fn the_composers_cursor_moves_and_edits_where_it_is() {
        const CTRL: KeyModifiers = KeyModifiers::CONTROL;
        const ALT: KeyModifiers = KeyModifiers::ALT;
        const NONE: KeyModifiers = KeyModifiers::NONE;
        let cases = [
            (KeyCode::Left, NONE, "one tw_o"),
            (KeyCode::Left, CTRL, "one _two"),
            (KeyCode::Left, ALT, "one _two"),
            (KeyCode::Char('b'), ALT, "one _two"),
            (KeyCode::Home, NONE, "_one two"),
            (KeyCode::Char('a'), CTRL, "_one two"),
            (KeyCode::Up, NONE, "_one two"),
            (KeyCode::Backspace, NONE, "one tw_"),
            (KeyCode::Backspace, CTRL, "one _"),
            (KeyCode::Char('w'), CTRL, "one _"),
            (KeyCode::Char('h'), CTRL, "one _"),
            (KeyCode::Char('u'), CTRL, "_"),
        ];
        for (code, mods, want) in cases {
            let mut app = composing("one two").await;
            press(&mut app, code, mods);
            app.handle_key(ch('_'));
            assert_eq!(app.input, want, "{code:?} {mods:?}");
        }
        let cases = [
            (KeyCode::Right, NONE, "o_ne two"),
            (KeyCode::Right, CTRL, "one_ two"),
            (KeyCode::Char('f'), ALT, "one_ two"),
            (KeyCode::End, NONE, "one two_"),
            (KeyCode::Char('e'), CTRL, "one two_"),
            (KeyCode::Down, NONE, "one two_"),
            (KeyCode::Delete, NONE, "_ne two"),
            (KeyCode::Delete, CTRL, "_ two"),
        ];
        for (code, mods, want) in cases {
            let mut app = composing("one two").await;
            app.handle_key(self::code(KeyCode::Home));
            press(&mut app, code, mods);
            app.handle_key(ch('_'));
            assert_eq!(app.input, want, "{code:?} {mods:?}");
        }
    }

    /// A terminal agent's question gets the answer typed in, line breaks and all.
    #[tokio::test]
    async fn an_answer_to_a_terminal_agent_is_one_line() {
        for (transport, want) in [("pty", "one two"), ("stream", "one\ntwo")] {
            let mut app = test_app();
            let mut agent = agent_asking_many("s1");
            agent.transport = serde_json::from_value(transport.into()).unwrap();
            app.set_agents(vec![agent]);
            app.selected = 1;
            app.input = "one\ntwo".into();
            app.send_input();
            let answers = &app.question_flow.as_ref().unwrap().answers;
            assert_eq!(answers[0].as_deref(), Some(want));
        }
    }

    #[tokio::test]
    async fn a_new_line_is_typed_and_only_plain_enter_sends() {
        for (code, mods) in [
            (KeyCode::Enter, KeyModifiers::ALT),
            (KeyCode::Enter, KeyModifiers::SHIFT),
            (KeyCode::Char('j'), KeyModifiers::CONTROL),
        ] {
            let mut app = composing("one").await;
            press(&mut app, code, mods);
            feed(&mut app, "two");
            assert_eq!(app.input, "one\ntwo", "{code:?} {mods:?}");
            app.handle_key(self::code(KeyCode::Enter));
            assert!(app.input.is_empty());
            assert_eq!(app.pending_echo.as_deref(), Some("one\ntwo"));
        }
    }

    #[tokio::test]
    async fn a_paste_goes_in_at_the_cursor_and_is_not_sent() {
        let mut app = composing("ab").await;
        app.handle_key(code(KeyCode::Left));
        app.handle_paste("1\r\n2\r");
        assert_eq!(app.input, "a1\n2\nb");
        assert_eq!(app.pending_echo, None);
    }

    /// Where letters are commands a paste runs none of them. In a chat it
    /// goes to the composer.
    #[tokio::test]
    async fn a_paste_never_runs_commands() {
        let mut app = app_in_agent_view(1).await;
        app.chat_mode = ChatMode::Transcript;
        app.handle_paste("q\nX");
        assert!(app.insert_mode && !app.should_quit);
        assert_eq!(app.input, "q\nX");

        let mut app = app_with_agents(1);
        app.handle_paste("qcX\r");
        assert!(!app.should_quit && app.spawn_form.is_none() && app.input.is_empty());

        let mut app = app_in_agent_view(1).await;
        app.chat_mode = ChatMode::Terminal;
        app.handle_paste("q");
        assert!(!app.should_quit && app.input.is_empty());
        assert!(app.toast().is_some_and(|t| t.contains("attach")));
    }

    #[tokio::test]
    async fn a_paste_goes_to_the_field_being_typed_in() {
        let mut app = app_with_agents(1);
        app.handle_key(ch('c'));
        app.spawn_form.as_mut().unwrap().cwd.clear();
        app.handle_paste("/srv/app\n");
        assert_eq!(app.spawn_form.as_ref().unwrap().cwd, "/srv/app");
        app.spawn_form = None;

        app.handle_key(ch('/'));
        app.handle_paste("s1\n");
        assert_eq!(app.filter.as_deref(), Some("s1"));
        app.handle_key(code(KeyCode::Esc));

        app.handle_key(ch(':'));
        app.handle_paste("q\n");
        assert_eq!(app.cmdline.as_deref(), Some("q"), "typed, not run");
        app.handle_key(code(KeyCode::Esc));

        app.handle_key(ctrl('k'));
        app.handle_paste("Go to s1");
        assert_eq!(app.palette.as_ref().unwrap().query, "Go to s1");
        assert_eq!(app.palette.as_ref().unwrap().filtered.len(), 1);
        app.handle_key(code(KeyCode::Esc));

        app.handle_key(ch('N'));
        app.handle_paste("not editing");
        app.handle_key(ch('i'));
        app.handle_paste("a\nb");
        assert_eq!(app.notes_view.as_ref().unwrap().text, "a\nb");
    }

    #[tokio::test]
    async fn insert_mode_esc_exits_to_normal() {
        let mut app = app_with_agents(1);
        app.open_agent();
        app.insert_mode = true;
        app.handle_key(code(KeyCode::Esc));
        assert!(!app.insert_mode, "esc leaves compose mode");
    }

    #[tokio::test]
    async fn insert_mode_enter_sends_and_clears_the_composer() {
        let mut app = app_with_agents(1);
        app.open_agent();
        app.insert_mode = true;
        feed(&mut app, "ship it");
        app.handle_key(code(KeyCode::Enter));
        assert!(
            app.input.is_empty(),
            "enter dispatches the message and clears the buffer"
        );
    }

    // ── `/` sidebar filter entry / exit ─────────────────────────────────────

    #[test]
    fn keys_in_the_picker_modal_do_not_reach_global_actions() {
        let mut app = app_with_agents(1);
        app.open_model_picker();
        assert!(app.picker.is_some());
        app.handle_key(ch('q')); // would Quit in the List context
        assert!(!app.should_quit, "the picker captures the key");
        assert!(app.picker.is_some(), "and stays open");
        app.handle_key(code(KeyCode::Esc));
        assert!(app.picker.is_none(), "esc closes the picker");
    }

    #[tokio::test]
    async fn keys_in_the_search_modal_do_not_quit() {
        let mut app = app_with_agents(1);
        app.open_search();
        assert!(app.search.is_some());
        app.handle_key(ch('q'));
        assert!(
            !app.should_quit,
            "typing in search never triggers the global quit"
        );
        assert_eq!(
            app.search.as_ref().map(|s| s.query.as_str()),
            Some("q"),
            "the key lands in the search query instead"
        );
    }

    #[test]
    fn keys_in_the_spawn_form_do_not_leak_to_global_actions() {
        let mut app = app_with_agents(1);
        app.open_spawn();
        assert!(app.spawn_form.is_some());
        app.handle_key(ch('q'));
        assert!(!app.should_quit, "the spawn form captures keys");
        assert!(app.spawn_form.is_some());
    }

    // ── window splits ───────────────────────────────────────────────────────
    //
    // The dispatch tests above drive keys; these call the pane and navigation
    // mutators directly, because their interesting cases (the tile cap, the
    // wrap, the last-pane-closes-the-view rule) are reached through state that
    // is fiddly to set up a keystroke at a time.
}
