//! Answering a pending approval or question set: the target lookups, the
//! multi-question stepper, and multi-select confirmation.

use super::*;
use crate::app::DenyForm;

impl App {
    /// The agent a key action targets: the chat's agent when in chat, else the
    /// selected sidebar agent.
    pub(in crate::app) fn target_session(&self) -> Option<String> {
        match &self.view {
            View::Agent { .. } => self.chat_session_id(),
            View::List => self.selected_agent().map(|a| a.session_id.to_string()),
        }
    }

    pub(in crate::app) fn target_agent(&self) -> Option<&crate::types::Agent> {
        match &self.view {
            View::Agent { .. } => self.chat_agent(),
            View::List => self.selected_agent(),
        }
    }

    /// Whether the targeted agent has a pending question — if so, `1`-`9` answer
    /// it rather than starting a vim count.
    pub(in crate::app) fn target_has_question(&self) -> bool {
        self.target_agent().is_some_and(|a| a.has_question())
    }

    pub(in crate::app) fn approve(&mut self, decision: &str, ok: &str) {
        self.decide(decision, None, ok);
    }

    /// Open the note box on the target's pending approval.
    pub(in crate::app) fn open_deny_note(&mut self) {
        let Some(agent) = self.target_agent() else {
            return;
        };
        let Some((_, request)) = agent.approval() else {
            return;
        };
        let form = DenyForm {
            session_id: agent.session_id.to_string(),
            request: request.clone(),
            plan: agent.waiting_plan().is_some(),
            input: String::new(),
        };
        if !self.blocked(&form.session_id) {
            self.deny_note = Some(form);
        }
    }

    pub(in crate::app) fn handle_deny_note_key(&mut self, key: KeyEvent) {
        if super::dispatch::is_ctrl_c(&key) {
            self.request_quit();
            return;
        }
        let Some(form) = self.deny_note.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Esc => self.deny_note = None,
            KeyCode::Enter => self.submit_deny_note(),
            KeyCode::Backspace => {
                form.input.pop();
            }
            KeyCode::Char(c) => form.input.push(c),
            _ => {}
        }
    }

    /// Refuse the request the box was opened on, with what was typed. An
    /// empty box refuses without a note.
    fn submit_deny_note(&mut self) {
        let Some(form) = self.deny_note.take() else {
            return;
        };
        let waits = self
            .target_agent()
            .filter(|agent| agent.session_id.as_str() == form.session_id)
            .and_then(|agent| agent.approval())
            .is_some_and(|(_, request)| *request == form.request);
        if !waits {
            self.set_toast("That request is already settled; the note was not sent");
            return;
        }
        let note = Some(form.input.trim().to_owned()).filter(|note| !note.is_empty());
        let ok = if form.plan { "Kept planning" } else { "Denied" };
        self.decide("no", note, ok);
    }

    fn decide(&mut self, decision: &str, note: Option<String>, ok: &str) {
        let Some(agent) = self.target_agent() else {
            return;
        };
        if agent.approval().is_none() {
            return;
        }
        let request = agent.approval_id().map(str::to_owned);
        let sid = agent.session_id.clone();
        if self.blocked(sid.as_str()) {
            return;
        }
        // `driver_for`: a remote session's approve goes hub-qualified
        // (`hub:<peer>/sessions.approve`) over the federation link.
        let drv = self.driver_for(sid.as_str());
        let decision = decision.to_string();
        self.dispatch(ok, async move {
            drv.approve(sid.as_str(), &decision, note, request).await
        });
    }

    /// The target's pending questions as `(session id, questions)`, when any.
    pub(in crate::app) fn target_questions(&self) -> Option<(String, Vec<crate::types::Question>)> {
        let agent = self.target_agent()?;
        let qs = agent.questions().filter(|q| !q.is_empty())?;
        Some((agent.session_id.to_string(), qs.to_vec()))
    }

    /// The index of the question currently on screen (the flow's position, or
    /// the first question before any interaction). Only a flow that tracks
    /// this exact set counts — a stale flow for a superseded set must not
    /// position us on a question the user never stepped to.
    pub(in crate::app) fn current_question_idx(
        &self,
        sid: &str,
        qs: &[crate::types::Question],
    ) -> usize {
        self.question_flow
            .as_ref()
            .filter(|f| f.tracks(sid, qs))
            .map(|f| f.idx.min(qs.len() - 1))
            .unwrap_or(0)
    }

    /// Whether the question currently on screen is a multi-select (so Enter
    /// confirms toggles instead of falling through to the keymap).
    pub(in crate::app) fn current_question_is_multiselect(&self) -> bool {
        let Some((sid, qs)) = self.target_questions() else {
            return false;
        };
        let idx = self.current_question_idx(&sid, &qs);
        qs[idx].multi_select
    }

    /// Whether Esc should step back to the previous question (mid-set only).
    pub(in crate::app) fn question_can_step_back(&self) -> bool {
        let Some((sid, qs)) = self.target_questions() else {
            return false;
        };
        self.question_flow
            .as_ref()
            .is_some_and(|f| f.tracks(&sid, &qs) && f.idx > 0)
    }

    /// The stepper state for the pending set, created (or reset) on demand —
    /// including when the tracked set was superseded by a different one of
    /// the same length (its answers would otherwise leak into the new set).
    pub(in crate::app) fn ensure_question_flow(
        &mut self,
        sid: &str,
        qs: &[crate::types::Question],
    ) -> &mut crate::app::QuestionFlow {
        let stale = self
            .question_flow
            .as_ref()
            .is_none_or(|f| !f.tracks(sid, qs));
        if stale {
            self.question_flow = Some(crate::app::QuestionFlow::new(sid.to_string(), qs));
        }
        self.question_flow.as_mut().expect("flow just ensured")
    }

    /// Record the current question's raw answer, then advance — or, after the
    /// last question, POST the whole set as `{answers: [raw…]}` (the daemon
    /// maps digit strings to labels on both transports and types them
    /// sequentially into the PTY picker).
    pub(in crate::app) fn question_record_and_advance(
        &mut self,
        sid: &str,
        qs: &[crate::types::Question],
        raw: String,
    ) {
        let n = qs.len();
        let flow = self.ensure_question_flow(sid, qs);
        let idx = flow.idx.min(n - 1);
        flow.answers[idx] = Some(raw);
        if idx + 1 < n {
            flow.idx = idx + 1;
            return;
        }
        let mut answers: Vec<String> = flow
            .answers
            .iter()
            .map(|a| a.clone().unwrap_or_default())
            .collect();
        self.question_flow = None;
        // Remote: there is no `sessions.answer` across federation — the set goes
        // down the message path, so digit picks must first be resolved to the
        // option text they meant (a bare "2" in a chat message answers nothing).
        if self.hub_of(sid).is_some() {
            answers = remote_answers(qs, answers);
        }
        let sid = sid.to_string();
        let drv = self.driver_for(&sid);
        self.dispatch(
            "Answered",
            async move { drv.answer_all(&sid, answers).await },
        );
    }

    /// Revisit the previous question (its recorded pick renders highlighted).
    pub(in crate::app) fn question_back(&mut self) {
        if let Some(f) = self.question_flow.as_mut() {
            f.idx = f.idx.saturating_sub(1);
        }
    }

    /// Confirm the current multi-select question: the toggled labels, joined
    /// `", "`, become its raw answer. A single-question set answers
    /// immediately on the `{text}` fast path; mid-set it records and advances.
    pub(in crate::app) fn question_confirm_multiselect(&mut self) {
        let Some((sid, qs)) = self.target_questions() else {
            return;
        };
        let n = qs.len();
        let idx = self.current_question_idx(&sid, &qs);
        let q = &qs[idx];
        if !q.multi_select {
            return;
        }
        let picks = self
            .question_flow
            .as_ref()
            .filter(|f| f.tracks(&sid, &qs))
            .map(|f| f.picks[idx].clone())
            .unwrap_or_default();
        let labels: Vec<String> = picks
            .iter()
            .filter_map(|&i| q.options.get(i))
            .map(|o| o.label.clone())
            .collect();
        if labels.is_empty() {
            self.set_toast("nothing selected — 1-9 toggle options");
            return;
        }
        let raw = labels.join(", ");
        if n == 1 {
            if self.blocked(&sid) {
                return;
            }
            self.question_flow = None;
            // `driver_for`: remotely, `answer_text` rides the message path.
            let drv = self.driver_for(&sid);
            self.dispatch("Answered", async move { drv.answer_text(&sid, &raw).await });
            return;
        }
        self.question_record_and_advance(&sid, &qs, raw);
    }

    /// A digit key (1-9) against the pending question set: toggles an option
    /// of a multi-select, answers a single question immediately (the `{option}`
    /// fast path), or answers the current question of a multi-question set and
    /// advances the stepper.
    pub(in crate::app) fn answer_option(&mut self, c: char) {
        let Some((sid, qs)) = self.target_questions() else {
            return;
        };
        let n = qs.len();
        let digit = (c as u8 - b'1') as usize; // '1'..='9' → 0-based option
        let idx = self.current_question_idx(&sid, &qs);
        let q = &qs[idx];
        // In terminal mode no stepper renders (mirroring the Enter/Esc gate at
        // the top of handle_key), so digits must not drive an invisible flow —
        // recording hidden answers or toggling unseen checkboxes, then blind-
        // submitting the set. Only the single plain question keeps its
        // immediate `{option}` fast path: the daemon types that pick into the
        // PTY picker where the user can see it.
        if self.key_context() == Context::AgentTerminal && (n > 1 || q.multi_select) {
            self.set_toast("switch to transcript (t) to answer");
            return;
        }
        if q.multi_select {
            if digit < q.options.len() {
                let flow = self.ensure_question_flow(&sid, &qs);
                let set = &mut flow.picks[idx];
                if !set.remove(&digit) {
                    set.insert(digit);
                }
            }
            return;
        }
        // Out-of-range picks are ignored (when the option list is known).
        if !q.options.is_empty() && digit >= q.options.len() {
            return;
        }
        if n == 1 {
            if self.blocked(&sid) {
                return;
            }
            // Single question keeps the immediate `{option}` fast path — except
            // remotely, where `sessions.answer` isn't available across federation:
            // the CHOSEN OPTION'S TEXT goes down the message path instead.
            self.question_flow = None;
            if self.hub_of(&sid).is_some() {
                let text = q
                    .options
                    .get(digit)
                    .map(|o| o.label.clone())
                    .unwrap_or_else(|| (digit + 1).to_string());
                let drv = self.driver_for(&sid);
                self.dispatch(
                    "Answered",
                    async move { drv.answer_text(&sid, &text).await },
                );
                return;
            }
            let option = (digit + 1) as u64;
            let drv = self.driver();
            self.dispatch(
                "Answered",
                async move { drv.answer_option(&sid, option).await },
            );
            return;
        }
        self.question_record_and_advance(&sid, &qs, (digit + 1).to_string());
    }
}

/// Resolve a recorded raw answer set for the MESSAGE path (remote sessions):
/// a digit string against a question with options becomes that option's label;
/// free text and multi-select labels pass through unchanged.
fn remote_answers(qs: &[crate::types::Question], answers: Vec<String>) -> Vec<String> {
    answers
        .into_iter()
        .enumerate()
        .map(|(i, raw)| {
            let Some(q) = qs.get(i) else { return raw };
            if q.options.is_empty() || q.multi_select {
                return raw; // free text, or already ", "-joined labels
            }
            raw.parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .and_then(|idx| q.options.get(idx))
                .map(|o| o.label.clone())
                .unwrap_or(raw)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use crate::app::input::testutil::*;
    use crossterm::event::KeyCode;

    /// Remote sessions answer over the message path, so recorded digit picks
    /// must arrive as the text they meant; free text and multi-select labels
    /// (already ", "-joined) pass through, as does a digit with no option list.
    #[test]
    fn remote_answers_resolves_digit_picks_to_their_labels() {
        let qs: Vec<crate::types::Question> = serde_json::from_value(serde_json::json!([
            { "question": "Pick one", "options": [{ "label": "A" }, { "label": "B" }] },
            { "question": "Choose tools", "multi_select": true,
              "options": [{ "label": "X" }, { "label": "Y" }] },
            { "question": "Anything else?", "options": [] }
        ]))
        .unwrap();
        let out = super::remote_answers(&qs, vec!["2".into(), "X, Y".into(), "42".into()]);
        assert_eq!(out, vec!["B", "X, Y", "42"]);

        // Out-of-range digits (and non-digits) survive untouched rather than
        // silently answering something the user never picked.
        let out = super::remote_answers(&qs, vec!["9".into(), "".into(), "free".into()]);
        assert_eq!(out, vec!["9", "", "free"]);
    }

    #[tokio::test]
    async fn digit_answers_a_pending_question_instead_of_starting_a_count() {
        let mut app = test_app();
        app.set_agents(vec![agent_asking("s1")]);
        app.selected = 1;
        app.handle_key(ch('3'));
        // With a question up, 1-9 answer it positionally — no count is started.
        assert_eq!(
            app.count, None,
            "a digit does not accumulate a count while a question is up"
        );
        assert!(app.pending_keys.is_empty());
    }

    #[test]
    fn digit_starts_a_count_when_no_question_is_pending() {
        let mut app = app_with_agents(2);
        app.handle_key(ch('3'));
        assert_eq!(
            app.count,
            Some(3),
            "without a question, the same digit starts a count"
        );
    }

    // ── question stepper: multi-question + multi-select routing ─────────────

    #[tokio::test]
    async fn multi_question_digits_answer_and_advance() {
        let mut app = test_app();
        app.set_agents(vec![agent_asking_many("s1")]);
        app.selected = 1;

        // Q1 (single pick): a digit records the 1-indexed raw and advances.
        app.handle_key(ch('2'));
        let flow = app.question_flow.as_ref().expect("flow started");
        assert_eq!(flow.idx, 1, "advanced to Q2");
        assert_eq!(flow.answers[0].as_deref(), Some("2"));
        assert_eq!(app.count, None, "digit answered, never a vim count");
    }

    #[tokio::test]
    async fn multiselect_digits_toggle_and_enter_confirms() {
        let mut app = test_app();
        app.set_agents(vec![agent_asking_many("s1")]);
        app.selected = 1;
        app.handle_key(ch('1')); // Q1 answered → Q2 (multi-select)

        // Digits TOGGLE options — no advance.
        app.handle_key(ch('1'));
        app.handle_key(ch('3'));
        {
            let flow = app.question_flow.as_ref().unwrap();
            assert_eq!(flow.idx, 1, "toggles don't advance");
            assert!(flow.picks[1].contains(&0) && flow.picks[1].contains(&2));
        }
        app.handle_key(ch('3')); // toggle Z back off
        assert!(!app.question_flow.as_ref().unwrap().picks[1].contains(&2));

        // Enter confirms: the chosen labels joined ", " become the raw answer.
        app.handle_key(ch('2')); // also pick Y → X + Y
        app.handle_key(code(KeyCode::Enter));
        let flow = app.question_flow.as_ref().unwrap();
        assert_eq!(flow.idx, 2, "confirmed and advanced to Q3");
        assert_eq!(flow.answers[1].as_deref(), Some("X, Y"));
    }

    #[tokio::test]
    async fn multiselect_enter_with_nothing_selected_toasts() {
        let mut app = test_app();
        app.set_agents(vec![agent_asking_many("s1")]);
        app.selected = 1;
        app.handle_key(ch('1')); // → Q2 (multi-select), nothing toggled
        app.handle_key(code(KeyCode::Enter));
        let flow = app.question_flow.as_ref().unwrap();
        assert_eq!(flow.idx, 1, "empty confirm doesn't advance");
        assert_eq!(app.toast(), Some("nothing selected — 1-9 toggle options"));
    }

    #[tokio::test]
    async fn esc_revisits_the_previous_question_mid_set() {
        let mut app = test_app();
        app.set_agents(vec![agent_asking_many("s1")]);
        app.selected = 1;
        app.handle_key(ch('1')); // Q1 → Q2
        app.handle_key(code(KeyCode::Esc));
        let flow = app.question_flow.as_ref().unwrap();
        assert_eq!(flow.idx, 0, "esc steps back");
        assert_eq!(
            flow.answers[0].as_deref(),
            Some("1"),
            "the recorded pick is kept (renders highlighted)"
        );
        // Re-answering overwrites and advances again.
        app.handle_key(ch('2'));
        let flow = app.question_flow.as_ref().unwrap();
        assert_eq!(flow.idx, 1);
        assert_eq!(flow.answers[0].as_deref(), Some("2"));
    }

    #[tokio::test]
    async fn free_text_answers_the_current_question_and_last_answer_submits() {
        let mut app = test_app();
        app.set_agents(vec![agent_asking_many("s1")]);
        app.selected = 1;
        app.handle_key(ch('1')); // Q1 → Q2

        // Free text mid-set answers the CURRENT question and advances (it
        // must not submit the whole set yet).
        app.input = "custom tools".into();
        app.send_input();
        {
            let flow = app.question_flow.as_ref().unwrap();
            assert_eq!(flow.idx, 2, "advanced, not submitted");
            assert_eq!(flow.answers[1].as_deref(), Some("custom tools"));
        }

        // Answering the final question submits {answers:[…]} and clears the flow.
        app.input = "nothing else".into();
        app.send_input();
        assert!(
            app.question_flow.is_none(),
            "the whole set posted and the stepper reset"
        );
    }

    #[tokio::test]
    async fn single_question_keeps_the_immediate_fast_path() {
        let mut app = test_app();
        app.set_agents(vec![agent_asking("s1")]);
        app.selected = 1;
        app.handle_key(ch('1'));
        assert!(
            app.question_flow.is_none(),
            "a single pick answers immediately — no stepper survives"
        );
    }

    #[tokio::test]
    async fn enter_still_opens_an_agent_on_a_single_select_question() {
        // The Enter interception only applies to multi-select questions; a
        // plain question must not shadow Enter = OpenAgent in the list.
        let mut app = test_app();
        app.set_agents(vec![agent_asking("s1")]);
        app.selected = 1;
        app.handle_key(code(KeyCode::Enter));
        assert!(
            matches!(&app.view, crate::app::View::Agent { id } if id == "s1"),
            "enter opened the agent"
        );
    }

    #[tokio::test]
    async fn enter_still_attaches_in_terminal_mode_on_a_multiselect_question() {
        // No stepper renders in terminal chat mode (its footer advertises
        // "enter to attach") — Enter must attach, not confirm invisible
        // toggles. The list detail pane and the transcript keep the stepper.
        let mut app = test_app();
        app.set_agents(vec![agent_asking_multiselect("s1")]);
        app.selected = 1;
        app.handle_key(ch('l')); // open via 'l' (Enter confirms from the list)
        assert!(matches!(&app.view, crate::app::View::Agent { id } if id == "s1"));
        assert_eq!(app.chat_mode, crate::app::ChatMode::Terminal);

        app.handle_key(code(KeyCode::Enter));
        assert!(app.term_attached(), "enter attached to the terminal");
        assert_eq!(app.toast(), None, "no 'nothing selected' toast");
    }

    #[tokio::test]
    async fn terminal_mode_digits_do_not_drive_the_invisible_stepper() {
        // In terminal chat mode no stepper renders — a digit against a
        // multi-question set must not silently record an answer and advance
        // toward a blind submit. It toasts the way out instead.
        let mut app = test_app();
        app.set_agents(vec![agent_asking_many("s1")]);
        app.selected = 1;
        app.handle_key(ch('l')); // open via 'l' → ChatMode::Terminal, unattached
        assert!(matches!(&app.view, crate::app::View::Agent { id } if id == "s1"));
        assert_eq!(app.chat_mode, crate::app::ChatMode::Terminal);

        app.handle_key(ch('1'));
        assert!(
            app.question_flow.is_none(),
            "no hidden answer was recorded in terminal mode"
        );
        assert_eq!(app.toast(), Some("switch to transcript (t) to answer"));
    }

    #[tokio::test]
    async fn terminal_mode_digits_do_not_toggle_invisible_multiselect_boxes() {
        // A single multi-select question is just as invisible in terminal
        // mode, and Enter there means attach — so the toggles could never be
        // confirmed. Digits must not accumulate hidden picks.
        let mut app = test_app();
        app.set_agents(vec![agent_asking_multiselect("s1")]);
        app.selected = 1;
        app.handle_key(ch('l'));
        assert_eq!(app.chat_mode, crate::app::ChatMode::Terminal);

        app.handle_key(ch('1'));
        assert!(
            app.question_flow.is_none(),
            "no invisible checkbox was toggled"
        );
        assert_eq!(app.toast(), Some("switch to transcript (t) to answer"));
    }

    #[tokio::test]
    async fn terminal_mode_single_question_keeps_the_visible_fast_path() {
        // One plain question keeps the immediate `{option}` POST: the daemon
        // types the pick into the PTY picker, which the terminal pane shows.
        let mut app = test_app();
        app.set_agents(vec![agent_asking("s1")]);
        app.selected = 1;
        app.handle_key(ch('l'));
        assert_eq!(app.chat_mode, crate::app::ChatMode::Terminal);

        app.handle_key(ch('1'));
        assert!(app.question_flow.is_none(), "fast path never opens a flow");
        assert_ne!(
            app.toast(),
            Some("switch to transcript (t) to answer"),
            "the single-question answer is not blocked"
        );
    }

    #[tokio::test]
    async fn a_slash_command_send_does_not_leave_a_pending_echo() {
        // Slash commands are stored as filtered meta (<command-name>…), so a
        // refold could never retire their echo — they don't echo at all.
        let mut app = test_app();
        app.set_agents(vec![agent("s1", "responding")]);
        app.selected = 1;
        app.input = "/compact".into();
        app.send_input();
        assert!(app.pending_echo.is_none(), "no ghost '…sending' turn");
        assert!(app.input.is_empty(), "the composer still clears");
    }

    // ── open modals swallow keys (no leak to global actions) ────────────────

    fn asking(tool: &str, input: serde_json::Value) -> crate::types::Agent {
        serde_json::from_value(serde_json::json!({
            "session_id": "s1", "cwd": "/work/s1", "mode": "approval",
            "pending": {"kind": "approval", "tool": tool,
                        "raw": {"tool_name": tool, "tool_input": input}}
        }))
        .unwrap()
    }

    /// The body of the first request the app sends to `base`'s listener.
    async fn first_body(listener: tokio::net::TcpListener) -> (String, serde_json::Value) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        loop {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut seen = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let n = sock.read(&mut chunk).await.unwrap();
                seen.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&seen).into_owned();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    if !head.starts_with("POST") {
                        break;
                    }
                    if let Ok(body) = serde_json::from_str(body) {
                        let ok = b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}";
                        sock.write_all(ok).await.unwrap();
                        let path = head.split(' ').nth(1).unwrap().to_owned();
                        return (path, body);
                    }
                }
                if n == 0 {
                    break;
                }
            }
        }
    }

    #[tokio::test]
    async fn refusing_a_plan_asks_what_to_change_and_sends_it() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let sent = tokio::spawn(first_body(listener));
        let mut app = test_app();
        app.claudemon = crate::claudemon::Claudemon::new(base);
        app.set_agents(vec![asking(
            "ExitPlanMode",
            serde_json::json!({"plan": "# Plan"}),
        )]);
        app.selected = 1;
        app.handle_key(ch('n'));
        assert!(app.deny_note.as_ref().is_some_and(|form| form.plan));
        // Letters that are keys elsewhere are the note's here: `y` too.
        feed(&mut app, "yes, but split step 1");
        app.handle_key(code(KeyCode::Enter));
        assert!(app.deny_note.is_none());
        let (path, body) = tokio::time::timeout(std::time::Duration::from_secs(5), sent)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(path, "/sessions/s1/approve");
        assert_eq!(body["decision"], "no");
        assert_eq!(body["reason"], "yes, but split step 1");
    }

    #[tokio::test]
    async fn a_refusals_note_is_dropped_when_its_request_is_settled() {
        let mut app = test_app();
        let bash = |command: &str| asking("Bash", serde_json::json!({"command": command}));
        app.set_agents(vec![bash("rm -rf build")]);
        app.selected = 1;
        // `n` on a tool still refuses at once; `d` takes a note.
        app.handle_key(ch('n'));
        assert!(app.deny_note.is_none());
        app.handle_key(ch('d'));
        feed(&mut app, "use cargo clean");
        app.set_agents(vec![bash("cargo test")]);
        app.handle_key(code(KeyCode::Enter));
        assert!(app.toast().unwrap().contains("already settled"));
        app.handle_key(ch('d'));
        app.handle_key(code(KeyCode::Esc));
        assert!(app.deny_note.is_none());
    }
}
