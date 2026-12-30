//! How a turn ended, as the row says it (`last_turn`).

use serde_json::json;

use super::*;
use crate::providers::{apply_updates, AgentUpdate, UsageAcc};
use crate::session::conversation::{ConversationItem, ConversationStore};
use crate::session::state::{TurnEnd, TurnOutcome};

struct Agent {
    store: SessionStore,
    conv: ConversationStore,
    mode: SessionMode,
    acc: UsageAcc,
    generation: u64,
}

impl Agent {
    /// A managed agent whose first turn runs.
    fn working() -> Self {
        let store = SessionStore::new();
        store.register_managed("a", "/work", "codex");
        let generation = store.claim_generation("a");
        let mut agent = Self {
            store,
            conv: ConversationStore::new(),
            mode: SessionMode::Input,
            acc: UsageAcc::default(),
            generation,
        };
        agent.says(vec![AgentUpdate::Busy]);
        agent
    }

    fn says(&mut self, updates: Vec<AgentUpdate>) {
        apply_updates(
            &self.store,
            &self.conv,
            "a",
            updates,
            &mut self.mode,
            &mut self.acc,
        );
    }

    fn ended(&self) -> Option<(TurnOutcome, Option<String>)> {
        self.store
            .get("a")
            .unwrap()
            .last_turn
            .map(|turn| (turn.outcome, turn.reason))
    }
}

fn error(text: &str) -> AgentUpdate {
    AgentUpdate::Error(text.into())
}

fn text(text: &str) -> AgentUpdate {
    AgentUpdate::AssistantText(text.into())
}

#[test]
fn a_turn_says_how_it_ended() {
    let limit = "You've hit your session limit · resets 3pm";
    for (updates, outcome, reason) in [
        (vec![text("Done")], TurnOutcome::Finished, None),
        (vec![error("boom")], TurnOutcome::Failed, Some("boom")),
        (vec![error(limit)], TurnOutcome::Limit, Some(limit)),
        (
            vec![error("401 Unauthorized")],
            TurnOutcome::SignIn,
            Some("401 Unauthorized"),
        ),
        // It got over the error, or the error was not the turn's.
        (
            vec![error("retrying"), text("Done")],
            TurnOutcome::Finished,
            None,
        ),
        (
            vec![AgentUpdate::SideError("extension".into())],
            TurnOutcome::Finished,
            None,
        ),
        // An error on the way down after a stop is the stop.
        (
            vec![error("aborted"), AgentUpdate::Interrupted],
            TurnOutcome::Stopped,
            None,
        ),
    ] {
        let mut agent = Agent::working();
        assert_eq!(agent.ended(), None, "nothing ended yet");
        agent.says(updates.clone());
        agent.says(vec![AgentUpdate::Idle]);
        assert_eq!(
            agent.ended(),
            Some((outcome, reason.map(str::to_owned))),
            "{updates:?}"
        );
        agent.says(vec![AgentUpdate::Busy]);
        assert_eq!(agent.ended(), None, "the next turn runs");
        agent.says(vec![AgentUpdate::Idle]);
        assert_eq!(agent.ended(), Some((TurnOutcome::Finished, None)));
    }
}

#[test]
fn a_stop_that_was_asked_for_is_a_stop() {
    let mut agent = Agent::working();
    agent.store.note_stop_asked("a");
    agent.says(vec![error("request aborted"), AgentUpdate::Idle]);
    assert_eq!(agent.ended(), Some((TurnOutcome::Stopped, None)));

    // Asked at the prompt it is about no turn.
    agent.store.note_stop_asked("a");
    agent.says(vec![AgentUpdate::Busy]);
    agent.says(vec![AgentUpdate::Idle]);
    assert_eq!(agent.ended(), Some((TurnOutcome::Finished, None)));
}

#[test]
fn a_process_that_ends_mid_turn_says_why() {
    // It died by itself: its input was still open.
    let agent = Agent::working();
    let (tx, _rx) = mpsc::unbounded_channel::<String>();
    agent.store.register_managed_input("a", tx);
    agent
        .store
        .note_exit("a", agent.generation, "it was killed (signal 9)".into());
    assert!(agent.store.deregister_managed("a", agent.generation));
    let (outcome, reason) = agent.ended().unwrap();
    assert_eq!(outcome, TurnOutcome::Failed);
    assert_eq!(reason.as_deref(), Some("it was killed (signal 9)"));

    // Somebody ended it.
    let agent = Agent::working();
    assert!(agent.store.deregister_managed("a", agent.generation));
    assert_eq!(agent.ended(), Some((TurnOutcome::Stopped, None)));

    // The engine went down.
    let agent = Agent::working();
    agent.store.note_cut("a");
    assert!(agent.store.deregister_managed("a", agent.generation));
    assert_eq!(agent.ended(), Some((TurnOutcome::Interrupted, None)));

    // At its prompt, its last turn stands.
    let mut agent = Agent::working();
    agent.says(vec![AgentUpdate::Idle]);
    agent.store.note_cut("a");
    assert!(agent.store.deregister_managed("a", agent.generation));
    assert_eq!(agent.ended(), Some((TurnOutcome::Finished, None)));
}

fn hook(event: &str, payload: serde_json::Value) -> HookEvent {
    HookEvent {
        event: event.into(),
        session_id: "a".into(),
        cwd: Some("/work".into()),
        timestamp: None,
        payload: payload.as_object().cloned().unwrap_or_default(),
    }
}

#[test]
fn a_terminal_agent_says_it_too() {
    let store = SessionStore::new();
    let outcome = |event: HookEvent| store.ingest(event).last_turn;
    assert_eq!(outcome(hook("SessionStart", json!({}))), None);
    assert_eq!(outcome(hook("UserPromptSubmit", json!({}))), None);
    let end = outcome(hook("Stop", json!({}))).unwrap();
    assert_eq!(end.outcome, TurnOutcome::Finished);

    store.ingest(hook("UserPromptSubmit", json!({})));
    let end = store.ingest(hook(
        "StopFailure",
        json!({"error":"rate_limit","last_assistant_message":"You've hit your weekly limit · resets Mon"}),
    ));
    assert_eq!(end.mode, SessionMode::Input, "it is back at its prompt");
    assert_eq!(end.last_turn.unwrap().outcome, TurnOutcome::Limit);

    store.ingest(hook("UserPromptSubmit", json!({})));
    let end = outcome(hook(
        "StopFailure",
        json!({"error":"authentication_failed"}),
    ));
    assert_eq!(end.unwrap().outcome, TurnOutcome::SignIn);

    store.ingest(hook("UserPromptSubmit", json!({})));
    let end = outcome(hook("SessionEnd", json!({}))).unwrap();
    assert_eq!(end.outcome, TurnOutcome::Stopped);
}

/// An engine that dies under a turn never writes its end: the row says the
/// turn was cut off from the moment it runs.
#[test]
fn a_cut_off_turn_survives_the_engine_and_ending_it_settles_it() {
    let agent = Agent::working();
    let running = agent.store.get("a").unwrap();
    assert_eq!(running.last_turn, None);
    let kept = running.last_turn_on_record().unwrap();
    assert_eq!(kept.outcome, TurnOutcome::Interrupted);

    let store = SessionStore::new();
    store.register_managed("a", "/work", "codex");
    store.states.get_mut("a").unwrap().last_turn = Some(kept);
    assert!(
        store.get("a").unwrap().is_interrupted(),
        "resumed, not gone on with"
    );
    assert!(!store.end_idle_stopped("a"), "it lives");
    store.states.get_mut("a").unwrap().mode = SessionMode::Stopped;
    assert!(store.end_idle_stopped("a"));
    assert_eq!(store.get("a").unwrap().last_turn, None);

    // One found still running was never cut off.
    store.states.get_mut("a").unwrap().last_turn = Some(TurnEnd {
        outcome: TurnOutcome::Interrupted,
        reason: None,
        reply: None,
        at: 1,
    });
    store.note_found_running("a");
    assert_eq!(store.get("a").unwrap().last_turn, None);
}

#[test]
fn a_finished_turn_carries_the_first_words_of_its_reply() {
    let mut agent = Agent::working();
    agent.says(vec![
        text("Looking."),
        text("\n## **Done**: `npm test` passes\n\nDetails follow."),
        AgentUpdate::Idle,
    ]);
    let turn = agent.store.get("a").unwrap().last_turn.unwrap();
    assert_eq!(turn.reply.as_deref(), Some("Done: npm test passes"));

    agent.says(vec![AgentUpdate::Busy]);
    agent.says(vec![error("boom"), AgentUpdate::Idle]);
    let turn = agent.store.get("a").unwrap().last_turn.unwrap();
    assert_eq!(turn.reply, None, "a failure says why instead");
}

const LATER: i64 = 6 * 60_000;

#[test]
fn a_silent_turn_is_marked_until_the_next_sign_of_life() {
    let mut agent = Agent::working();
    let now = crate::session::prompt_cache::now_ms();
    let quiet = |agent: &Agent| agent.store.get("a").unwrap().quiet_since.is_some();
    agent.store.mark_quiet(&agent.conv, now);
    assert!(!quiet(&agent), "not at once");
    agent.store.mark_quiet(&agent.conv, now + LATER);
    assert!(quiet(&agent));
    agent.says(vec![text("Still here")]);
    assert!(!quiet(&agent));

    // A command that takes its time is no silence.
    let command = ConversationItem::ToolUse {
        id: "t1".into(),
        name: "Bash".into(),
        input: json!({"command": "sleep 900"}),
        timestamp: None,
    };
    agent.conv.push("a", vec![command]);
    agent.store.mark_quiet(&agent.conv, now + 2 * LATER);
    assert!(!quiet(&agent));

    // Nor is a prompt that waits for its user.
    let mut agent = Agent::working();
    agent.says(vec![AgentUpdate::Idle]);
    agent.store.mark_quiet(&agent.conv, now + 2 * LATER);
    assert!(!quiet(&agent));
}

#[tokio::test(start_paused = true)]
async fn an_interrupt_nobody_answers_is_said_so() {
    let wait = || tokio::time::sleep(std::time::Duration::from_secs(11));
    let unanswered = |agent: &Agent| agent.store.get("a").unwrap().interrupt_unanswered.is_some();
    let mut agent = Agent::working();
    agent.store.note_stop_asked("a");
    agent.store.watch_interrupt("a");
    assert!(!unanswered(&agent));
    wait().await;
    assert!(unanswered(&agent));
    agent.says(vec![AgentUpdate::Idle]);
    assert!(!unanswered(&agent), "it ended after all");

    // One that stopped in time, and works on something else since.
    let mut agent = Agent::working();
    agent.store.note_stop_asked("a");
    agent.store.watch_interrupt("a");
    agent.says(vec![AgentUpdate::Idle, AgentUpdate::Busy]);
    wait().await;
    assert!(!unanswered(&agent));
}

/// A restarted engine learns a terminal agent's state from its old hooks,
/// which must not make an old failure a new one.
#[test]
fn a_replay_keeps_when_the_recorded_turn_ended() {
    let store = SessionStore::new();
    let hooks = |error: &str| {
        [
            hook_with("UserPromptSubmit", "r", serde_json::json!({"prompt": "go"})),
            hook_with(
                "StopFailure",
                "r",
                serde_json::json!({"error": "server_error", "last_assistant_message": error}),
            ),
        ]
    };
    for event in hooks("API Error: 529") {
        store.ingest(event);
    }
    let mut recorded = store.get("r").unwrap().last_turn.unwrap();
    recorded.at -= 3_600_000;
    store.restore_hook_state("r", &hooks("API Error: 529"));
    assert_ne!(store.get("r").unwrap().last_turn.unwrap().at, recorded.at);
    store.keep_turn_end("r", recorded.clone());
    assert_eq!(store.get("r").unwrap().last_turn, Some(recorded.clone()));
    // One that ended otherwise since is news.
    store.restore_hook_state("r", &hooks("API Error: 500"));
    store.keep_turn_end("r", recorded.clone());
    assert_ne!(store.get("r").unwrap().last_turn, Some(recorded));
}

/// What a list is ordered by: it moves when a turn begins, asks, is answered
/// into and ends, and never for the work in between.
#[test]
fn a_session_surfaces_on_events_and_not_on_output() {
    let mut agent = Agent::working();
    // Dates it in the past, so that any new time shows.
    fn settle(agent: &Agent) {
        agent.store.states.get_mut("a").unwrap().surfaced_at = Some(1);
    }
    let moved = |agent: &Agent| agent.store.get("a").unwrap().surfaced_at != Some(1);
    assert!(agent.store.get("a").unwrap().surfaced_at.is_some());

    settle(&agent);
    agent.says(vec![text("Still at it.")]);
    agent.says(vec![AgentUpdate::Busy]);
    assert!(!moved(&agent), "output");

    let card = || Pending::Question {
        questions: Vec::new(),
        raw: json!({"pending_id":"q"}),
    };
    let park = || PendingWrite::Park(PendingOwner::Primary, card());
    agent
        .store
        .set_managed_mode("a", SessionMode::Question, park());
    assert!(moved(&agent), "it asked");
    settle(&agent);
    agent
        .store
        .set_managed_mode("a", SessionMode::Question, park());
    assert!(!moved(&agent), "the same card, said again");

    agent.store.set_managed_mode(
        "a",
        SessionMode::Input,
        PendingWrite::Resolve(PendingOwner::Primary),
    );
    let row = agent.store.get("a").unwrap();
    assert_eq!(row.surfaced_at, Some(row.last_turn.unwrap().at), "it ended");

    settle(&agent);
    agent.store.states.get_mut("a").unwrap().note_message();
    assert!(moved(&agent), "a message");

    settle(&agent);
    agent.store.states.get_mut("a").unwrap().mode = SessionMode::Input;
    agent.store.set_managed_mode(
        "a",
        SessionMode::Stopped,
        PendingWrite::Resolve(PendingOwner::Primary),
    );
    assert!(!moved(&agent), "an idle session ended");
}
