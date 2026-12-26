//! How a turn ended, as the row says it (`last_turn`).

use serde_json::json;

use super::*;
use crate::providers::{apply_updates, AgentUpdate, UsageAcc};
use crate::session::conversation::ConversationStore;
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
        at: 1,
    });
    store.note_found_running("a");
    assert_eq!(store.get("a").unwrap().last_turn, None);
}
