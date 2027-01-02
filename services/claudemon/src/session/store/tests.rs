use super::composer::Draft;
use super::messages::{FLUSH_DELAY_MS, MAX_PENDING_MESSAGES, SUBMIT_VERIFY_DELAY_MS};
use super::pending::{post_switch_context_confirmation_policy, PostSwitchContextConfirmation};
use super::pty::{PasteModeTracker, MAX_TERM_SIZE};
use super::*;

mod turn_ends;
use crate::session::state::ContextHealth;

/// A burst of provider-status changes is read at once but published as
/// one row carrying all of them.
#[tokio::test]
async fn provider_status_bursts_publish_one_row() {
    let store = SessionStore::new();
    store.register_managed("burst", "/tmp", "claude");
    let mut updates = store.subscribe();
    for state in ["queued", "started", "completed"] {
        assert!(store.update_provider_status("burst", |s| s.record_receipt("u1", state, 1, false)));
    }
    assert_eq!(
        store.get("burst").unwrap().provider_status.message_receipts[0].state,
        "completed",
        "reads see the change at once"
    );
    assert!(updates.try_recv().is_err(), "nothing published yet");
    let update = tokio::time::timeout(std::time::Duration::from_secs(2), updates.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        update.state.provider_status.message_receipts[0].state,
        "completed"
    );
    tokio::time::sleep(STATUS_PUBLISH_DEBOUNCE * 2).await;
    assert!(updates.try_recv().is_err(), "one publish for the burst");
}

/// A message held before the managed driver registered keeps the uuid
/// its sender was told: the drain hands that uuid to the driver.
#[test]
fn a_held_message_reaches_the_driver_with_its_reported_uuid() {
    let store = SessionStore::new();
    store.register_managed("held", "/tmp", "claude");
    store.set_transport("held", Transport::Stream);
    store.states.get_mut("held").unwrap().mode = SessionMode::Unknown;
    let uuid = "6f1c0d52-0000-4000-8000-0000000000aa".to_string();
    assert_eq!(
        store.submit_message_tracked(
            "held",
            "early".into(),
            Delivery::Steer,
            MessageSender::Human,
            Some(uuid.clone()),
        ),
        MessageOutcome::Queued
    );
    let (tx, mut rx) = mpsc::unbounded_channel::<ManagedPrompt>();
    store.register_managed_prompt("held", tx);
    let prompt = rx.try_recv().unwrap();
    assert_eq!(prompt.text, "early");
    assert_eq!(prompt.uuid, Some(uuid));
}

#[test]
fn a_managed_prompt_carries_the_callers_uuid_and_its_images_together() {
    let store = SessionStore::new();
    store.register_managed("both", "/tmp", "claude");
    let (tx, mut rx) = mpsc::unbounded_channel::<ManagedPrompt>();
    store.register_managed_prompt("both", tx);
    let uuid = "6f1c0d52-0000-4000-8000-0000000000bb".to_string();
    let image = super::super::images::ImageInput {
        source: "/uploads/m-1-abcdef01.png".into(),
        path: "/uploads/m-1-abcdef01.png".into(),
        media_type: "image/png",
        data: "iVBORw0KGgo=".into(),
    };
    assert_eq!(
        store.submit_message_full(
            "both",
            "look".into(),
            Delivery::Steer,
            MessageSender::Human,
            Some(uuid.clone()),
            vec![image.clone()],
        ),
        MessageOutcome::Sent
    );
    let prompt = rx.try_recv().unwrap();
    assert_eq!(prompt.text, "look");
    assert_eq!(prompt.uuid, Some(uuid));
    assert_eq!(prompt.images, vec![image]);
}

#[test]
fn post_switch_context_confirmation_policy_is_evidence_backed() {
    assert_eq!(
        post_switch_context_confirmation_policy(&Provider::from("codex"), &Transport::Stream),
        Some(PostSwitchContextConfirmation::AnyFreshPair)
    );
    assert_eq!(
        post_switch_context_confirmation_policy(&Provider::from("claude"), &Transport::Stream),
        Some(PostSwitchContextConfirmation::SelectionCompatiblePair)
    );
    assert_eq!(
        post_switch_context_confirmation_policy(&Provider::from("claude"), &Transport::Pty),
        None,
        "Claude PTY has no UsageAcc cached-pair ingress"
    );
    for provider in ["copilot", "opencode", "pi", "future-provider"] {
        assert!(
            post_switch_context_confirmation_policy(&Provider::from(provider), &Transport::Stream)
                .is_none(),
            "{provider} was blanket-fenced without a demonstrated cached-pair ingress"
        );
    }
}

fn hook(event: &str, session_id: &str, cwd: &str) -> HookEvent {
    HookEvent {
        event: event.into(),
        session_id: session_id.into(),
        cwd: Some(cwd.into()),
        timestamp: None,
        payload: serde_json::Map::new(),
    }
}

/// A real but immediately-exiting PTY child. `PtyHandle` is three trait
/// objects over a live pty pair, so there is nothing to fake — and the
/// ownership check under test is `Arc::ptr_eq`, which needs two genuinely
/// distinct handles.
fn fake_pty_handle() -> Arc<crate::wrapper::pty::PtyHandle> {
    let handle = crate::wrapper::pty::spawn(
        &["true".to_string()],
        ".",
        portable_pty::PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        },
        &std::collections::HashMap::new(),
    )
    .expect("spawn a throwaway pty");
    Arc::new(handle)
}

fn handle() -> WrapperHandle {
    let (tx, _rx) = mpsc::unbounded_channel();
    WrapperHandle { tx }
}

/// A wrapper handle whose receiver is returned so tests can inspect the
/// input frames the store writes to the child.
fn handle_with_rx() -> (WrapperHandle, mpsc::UnboundedReceiver<WrapperMessage>) {
    let (tx, rx) = mpsc::unbounded_channel();
    (WrapperHandle { tx }, rx)
}

/// Decode the next `Input` frame's bytes, asserting one is present.
fn next_input(rx: &mut mpsc::UnboundedReceiver<WrapperMessage>) -> Vec<u8> {
    match rx.try_recv().expect("expected an Input frame") {
        WrapperMessage::Input { bytes } => B64.decode(bytes).expect("valid base64"),
        other => panic!("expected Input frame, got {other:?}"),
    }
}

/// A chat line as it's injected into the PTY: a bracketed paste of the text
/// followed by a submitting CR (see `send_message_now`).
fn pasted(text: &str) -> Vec<u8> {
    let mut b = b"\x1b[200~".to_vec();
    b.extend_from_slice(text.as_bytes());
    b.extend_from_slice(b"\x1b[201~\r");
    b
}

#[test]
fn note_term_size_clamps_absurd_grids() {
    let store = SessionStore::new();
    // `/resize`, the wrapper's Register and spawn all land here, and the
    // screen reconstruction allocates cols*rows cells from what's stored.
    store.note_term_size("s1", u16::MAX, u16::MAX);
    assert_eq!(store.term_size("s1"), MAX_TERM_SIZE);
    // Real sizes pass through untouched, and a zero dimension is ignored.
    store.note_term_size("s2", 213, 57);
    assert_eq!(store.term_size("s2"), (213, 57));
    store.note_term_size("s2", 0, 40);
    assert_eq!(store.term_size("s2"), (213, 57));
}

#[test]
fn register_wrapper_refuses_to_displace_a_live_wrapper() {
    let store = SessionStore::new();
    let (incumbent, mut rx) = handle_with_rx();
    assert!(store.register_wrapper("s1", "/w", incumbent).is_some());

    let (hijacker, _hijacker_rx) = handle_with_rx();
    assert!(
        store.register_wrapper("s1", "/w", hijacker).is_none(),
        "a second wrapper must not take over a live session"
    );

    // Input still routes to the original wrapper.
    store
        .wrapper("s1")
        .expect("incumbent still registered")
        .tx
        .send(WrapperMessage::Input {
            bytes: B64.encode("hi"),
        })
        .unwrap();
    assert_eq!(next_input(&mut rx), b"hi");
}

#[test]
fn register_wrapper_reclaims_a_dead_slot() {
    // The incumbent's channel is closed (its pump task is gone), so the id is
    // free again — a reconnecting wrapper must not be locked out forever.
    let store = SessionStore::new();
    let (dead, rx) = handle_with_rx();
    assert!(store.register_wrapper("s1", "/w", dead).is_some());
    drop(rx);

    let (fresh, mut fresh_rx) = handle_with_rx();
    assert!(store.register_wrapper("s1", "/w", fresh).is_some());
    store
        .wrapper("s1")
        .expect("registered")
        .tx
        .send(WrapperMessage::Input {
            bytes: B64.encode("hi"),
        })
        .unwrap();
    assert_eq!(next_input(&mut fresh_rx), b"hi");
}

#[test]
fn deregister_wrapper_sweeps_per_session_aux_maps() {
    let store = SessionStore::new();
    store.register_wrapper("s1", "/w", handle());
    // Populate the per-session auxiliary maps the way live traffic would.
    store.flush_epochs.insert("s1".into(), 3);
    store
        .input_since
        .insert("s1".into(), tokio::time::Instant::now());
    store
        .client_input_at
        .insert("s1".into(), tokio::time::Instant::now());
    store.pty.term_sizes.insert("s1".into(), (80, 24));
    store
        .pty
        .paste_modes
        .insert("s1".into(), PasteModeTracker::default());

    store.deregister_wrapper("s1");

    // Transport maps AND the auxiliary maps must all be swept so they don't
    // accrue a permanent entry per session across spawn/stop churn.
    assert!(!store.pty.wrappers.contains_key("s1"), "wrappers leaked");
    assert!(
        !store.flush_epochs.contains_key("s1"),
        "flush_epochs leaked"
    );
    assert!(!store.input_since.contains_key("s1"), "input_since leaked");
    assert!(
        !store.client_input_at.contains_key("s1"),
        "client_input_at leaked"
    );
    assert!(
        !store.pty.term_sizes.contains_key("s1"),
        "term_sizes leaked"
    );
    assert!(
        !store.pty.paste_modes.contains_key("s1"),
        "paste_modes leaked"
    );
}

#[test]
fn heartbeat_hooks_never_register_a_session() {
    let store = SessionStore::new();
    let mut hook_rx = store.subscribe_hooks();
    let mut update_rx = store.subscribe();

    // A warm ping's headless claude fires its lifecycle hooks. Marked as a
    // heartbeat, they must leave no trace: no state row, and nothing on the
    // hook / update broadcast channels a sidebar would render.
    store.mark_heartbeat("warm-1");
    store.ingest(hook("SessionStart", "warm-1", "/home/u"));
    store.ingest(hook("Stop", "warm-1", "/home/u"));

    assert!(store.get("warm-1").is_none(), "heartbeat leaked a session");
    assert!(store.list().is_empty(), "heartbeat surfaced in the list");
    assert!(
        hook_rx.try_recv().is_err(),
        "heartbeat hook was rebroadcast"
    );
    assert!(
        update_rx.try_recv().is_err(),
        "heartbeat produced a session update"
    );

    // Once unmarked, hooks for the same id behave normally again.
    store.unmark_heartbeat("warm-1");
    store.ingest(hook("SessionStart", "warm-1", "/home/u"));
    assert!(
        store.get("warm-1").is_some(),
        "post-unmark hook should register a session"
    );
}

/// Whoever records a hook does so later, and has to know when it arrived.
#[test]
fn a_hook_is_passed_on_with_the_time_it_arrived() {
    let store = SessionStore::new();
    let mut hooks = store.subscribe_hooks();
    let before = OffsetDateTime::now_utc();
    store.ingest(hook("SessionStart", "timed", "/w"));
    let at = hooks.try_recv().unwrap().timestamp.unwrap();
    assert!(before <= at && at <= OffsetDateTime::now_utc());
}

#[test]
fn unregister_ask_answer_if_only_removes_its_own_channel() {
    // The MCP AskUserQuestion endpoint parks one short-lived channel per
    // question, last-writer-wins. A stale registrant's unregister (its 6h
    // timeout or drop guard firing while a NEWER question is parked) must
    // be a no-op, or the newer question's channel is silently deleted and
    // /answer falls through to the PTY keystroke path.
    let store = SessionStore::new();
    store.register_managed("s1", "/w", "codex");
    let (tx1, _rx1) = mpsc::unbounded_channel::<ManagedAnswer>();
    let (tx2, mut rx2) = mpsc::unbounded_channel::<ManagedAnswer>();
    store.register_ask_answer("s1", tx1.clone());
    store.register_ask_answer("s1", tx2.clone()); // overwrites tx1

    // Stale unregister (tx1 lost the slot) leaves tx2's registration alone.
    store.unregister_ask_answer_if("s1", &tx1);
    assert!(store.submit_managed_answer(
        "s1",
        ManagedAnswer {
            option: Some(2),
            text: None,
            answers: None,
            answer_kinds: None,
            request_id: None,
        },
    ));
    let got = rx2.try_recv().expect("answer reaches the live channel");
    assert_eq!(got.option, Some(2));

    // The rightful (last) owner may remove its own channel.
    store.unregister_ask_answer_if("s1", &tx2);
    assert!(!store.submit_managed_answer(
        "s1",
        ManagedAnswer {
            option: Some(1),
            text: None,
            answers: None,
            answer_kinds: None,
            request_id: None,
        },
    ));
}

/// An answer for the shim's card never falls through to the driver just
/// because the shim's channel is gone (it unregisters as its ask ends):
/// the driver is not asking, so that answer is refused, not misdelivered.
#[test]
fn an_answer_for_a_known_owner_without_a_channel_is_refused() {
    use crate::session::state::{PendingQuestion, PendingWrite};
    let store = SessionStore::new();
    store.register_managed("s1", "/w", "codex");
    let (driver, mut driver_rx) = mpsc::unbounded_channel::<ManagedAnswer>();
    store.register_managed_answer("s1", driver);
    store.set_managed_mode(
        "s1",
        SessionMode::Question,
        PendingWrite::Park(
            PendingOwner::Ask,
            Pending::Question {
                questions: vec![PendingQuestion {
                    question: "ask?".into(),
                    header: None,
                    multi_select: false,
                    options: Vec::new(),
                    secret: false,
                    elicitation: None,
                }],
                raw: Value::Null,
            },
        ),
    );
    // No shim channel registered (already gone) while its card is up.
    assert!(!store.submit_managed_answer(
        "s1",
        ManagedAnswer {
            option: Some(1),
            text: None,
            answers: None,
            answer_kinds: None,
            request_id: None,
        },
    ));
    assert!(driver_rx.try_recv().is_err());
}

/// The driver's own answer channel (codex parks `requestUserInput`
/// questions) and the MCP shim's are separate: an answer goes to the feed
/// whose card is displayed, and the shim's register/unregister can never
/// strip the driver's channel — which a shared last-writer-wins slot did,
/// for the rest of the session.
#[test]
fn answers_route_to_the_feed_whose_question_is_displayed() {
    use crate::session::state::{PendingQuestion, PendingWrite};
    let store = SessionStore::new();
    store.register_managed("s1", "/w", "codex");
    let (driver, mut driver_rx) = mpsc::unbounded_channel::<ManagedAnswer>();
    store.register_managed_answer("s1", driver);
    let question = |q: &str| Pending::Question {
        questions: vec![PendingQuestion {
            question: q.into(),
            header: None,
            multi_select: false,
            options: Vec::new(),
            secret: false,
            elicitation: None,
        }],
        raw: Value::Null,
    };
    let answer = |text: &str| ManagedAnswer {
        option: None,
        text: Some(text.into()),
        answers: None,
        answer_kinds: None,
        request_id: None,
    };

    // The driver's question is up; the shim then asks over it.
    store.set_managed_mode(
        "s1",
        SessionMode::Question,
        PendingWrite::Park(PendingOwner::Primary, question("driver?")),
    );
    let (ask, mut ask_rx) = mpsc::unbounded_channel::<ManagedAnswer>();
    store.register_ask_answer("s1", ask.clone());
    store.set_managed_mode(
        "s1",
        SessionMode::Question,
        PendingWrite::Park(PendingOwner::Ask, question("ask?")),
    );
    assert!(store.submit_managed_answer("s1", answer("for ask")));
    assert_eq!(ask_rx.try_recv().unwrap().text.as_deref(), Some("for ask"));
    assert!(driver_rx.try_recv().is_err());

    // The shim finishes: its card goes, the driver's comes back, and the
    // driver's channel is still there to answer it.
    store.unregister_ask_answer_if("s1", &ask);
    store.set_managed_mode(
        "s1",
        SessionMode::Responding,
        PendingWrite::Resolve(PendingOwner::Ask),
    );
    assert!(store.submit_managed_answer("s1", answer("for driver")));
    assert_eq!(
        driver_rx.try_recv().unwrap().text.as_deref(),
        Some("for driver")
    );

    // The driver's card on top of a live shim question routes to the driver.
    let (ask, mut ask_rx) = mpsc::unbounded_channel::<ManagedAnswer>();
    store.register_ask_answer("s1", ask);
    assert!(store.submit_managed_answer("s1", answer("driver again")));
    assert!(ask_rx.try_recv().is_err());
    assert!(driver_rx.try_recv().is_ok());
}

#[test]
fn message_sent_immediately_when_input() {
    let store = SessionStore::new();
    let (h, mut rx) = handle_with_rx();
    store.register_wrapper("s1", "/w", h); // synthetic SessionStart → Input
    assert_eq!(
        store.submit_message("s1", "hello".into()),
        MessageOutcome::Sent
    );
    assert_eq!(
        next_input(&mut rx),
        pasted("hello"),
        "line submitted as bracketed paste + CR"
    );
}

#[test]
fn message_queued_in_unknown_flushes_on_session_start() {
    let store = SessionStore::new();
    let (h, mut rx) = handle_with_rx();
    store.register_spawn("s1", "/w", h); // mode stays Unknown until SessionStart
    assert_eq!(
        store.submit_message("s1", "hi".into()),
        MessageOutcome::Queued
    );
    assert!(rx.try_recv().is_err(), "nothing written while queued");

    // Claude's real SessionStart lands → Input → the queued line flushes.
    store.ingest(hook("SessionStart", "s1", "/w"));
    assert_eq!(next_input(&mut rx), pasted("hi"));
}

#[test]
fn respawn_revives_stopped_row_immediately() {
    let store = SessionStore::new();
    let (h, _rx) = handle_with_rx();
    store.register_spawn("s1", "/w", h);
    store.ingest(hook("SessionStart", "s1", "/w"));
    store.ingest(hook("SessionEnd", "s1", "/w"));
    assert_eq!(store.get("s1").unwrap().mode, SessionMode::Stopped);

    // Resume reuses the id. The row must leave Stopped at registration —
    // clients probe the mode right after attaching and treat a stopped
    // target as dead; SessionStart arrives too late to win that race.
    let (h2, _rx2) = handle_with_rx();
    let state = store.register_spawn("s1", "/w", h2);
    assert_eq!(state.mode, SessionMode::Unknown);
    assert_eq!(store.get("s1").unwrap().mode, SessionMode::Unknown);
}

// Outside a tokio runtime the flush degrades to synchronous (the daemon
// always runs inside one — there it goes through the delayed schedule,
// covered by the paused-clock tests below).
#[test]
fn message_queued_in_responding_flushes_on_stop() {
    let store = SessionStore::new();
    let (h, mut rx) = handle_with_rx();
    store.register_wrapper("s1", "/w", h); // Input
    store.ingest(hook("UserPromptSubmit", "s1", "/w")); // → Responding
    assert_eq!(
        store.submit_message("s1", "followup".into()),
        MessageOutcome::Queued
    );
    assert!(rx.try_recv().is_err(), "held while Claude is responding");

    store.ingest(hook("Stop", "s1", "/w")); // turn ends → Input → flush
    assert_eq!(next_input(&mut rx), pasted("followup"));
}

// The real (in-runtime) path: an Input transition *schedules* the flush —
// the hook that announced it fires while the TUI is still closing the
// turn, so an immediate injection strands the text in the composer. After
// the settle delay the message flushes; if no UserPromptSubmit follows,
// the Enter was swallowed and a bare CR re-submits the composer content.
#[tokio::test(start_paused = true)]
async fn scheduled_flush_delays_then_verifies_submit() {
    let store = SessionStore::new();
    let (h, mut rx) = handle_with_rx();
    store.register_wrapper("s1", "/w", h); // Input
    store.ingest(hook("UserPromptSubmit", "s1", "/w")); // → Responding
    assert_eq!(
        store.submit_message("s1", "followup".into()),
        MessageOutcome::Queued
    );

    store.ingest(hook("Stop", "s1", "/w")); // → Input; flush scheduled, not immediate
    assert!(
        rx.try_recv().is_err(),
        "no injection while the TUI is still closing the turn"
    );

    tokio::time::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS + 50)).await;
    assert_eq!(
        next_input(&mut rx),
        pasted("followup"),
        "flushed once the prompt settles"
    );

    // No UserPromptSubmit arrives → verify pass submits the stranded text.
    tokio::time::sleep(std::time::Duration::from_millis(
        SUBMIT_VERIFY_DELAY_MS + 50,
    ))
    .await;
    assert_eq!(
        next_input(&mut rx),
        b"\r".to_vec(),
        "bare CR submits the composer"
    );
}

#[tokio::test(start_paused = true)]
async fn scheduled_flush_skips_verify_when_submit_took() {
    let store = SessionStore::new();
    let (h, mut rx) = handle_with_rx();
    store.register_wrapper("s1", "/w", h);
    store.ingest(hook("UserPromptSubmit", "s1", "/w"));
    assert_eq!(
        store.submit_message("s1", "followup".into()),
        MessageOutcome::Queued
    );
    store.ingest(hook("Stop", "s1", "/w"));

    tokio::time::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS + 50)).await;
    assert_eq!(next_input(&mut rx), pasted("followup"));
    store.ingest(hook("UserPromptSubmit", "s1", "/w")); // the submit took

    tokio::time::sleep(std::time::Duration::from_millis(
        SUBMIT_VERIFY_DELAY_MS + 50,
    ))
    .await;
    assert!(
        rx.try_recv().is_err(),
        "no stray CR when the message submitted"
    );
}

#[tokio::test(start_paused = true)]
async fn scheduled_flush_holds_message_when_a_turn_starts_in_the_window() {
    // The user submits from the TUI during the settle window — the queued
    // message must not be injected into the now-running turn; it stays
    // queued and flushes after the *next* Input transition.
    let store = SessionStore::new();
    let (h, mut rx) = handle_with_rx();
    store.register_wrapper("s1", "/w", h);
    store.ingest(hook("UserPromptSubmit", "s1", "/w"));
    assert_eq!(
        store.submit_message("s1", "queued".into()),
        MessageOutcome::Queued
    );
    store.ingest(hook("Stop", "s1", "/w")); // schedules the flush
    store.ingest(hook("UserPromptSubmit", "s1", "/w")); // TUI turn starts inside the window

    tokio::time::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS + 50)).await;
    assert!(rx.try_recv().is_err(), "flush aborted — a turn is running");

    store.ingest(hook("Stop", "s1", "/w")); // next turn end reschedules
    tokio::time::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS + 50)).await;
    assert_eq!(next_input(&mut rx), pasted("queued"));
}

// A *direct* send (mode already `Input`) rides the same guarded pipeline:
// right after an Input transition it settles first — the hook that
// announced the mode fires while the TUI is still closing the turn, and an
// instant injection gets its Enter swallowed exactly like a queued one.
#[tokio::test(start_paused = true)]
async fn direct_send_settles_after_a_fresh_input_transition() {
    let store = SessionStore::new();
    let (h, mut rx) = handle_with_rx();
    store.register_wrapper("s1", "/w", h); // Input transition stamped now
    assert_eq!(
        store.submit_message("s1", "hi".into()),
        MessageOutcome::Sent
    );
    tokio::task::yield_now().await;
    assert!(rx.try_recv().is_err(), "held while the composer settles");

    tokio::time::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS + 50)).await;
    assert_eq!(next_input(&mut rx), pasted("hi"));

    store.ingest(hook("UserPromptSubmit", "s1", "/w")); // the submit took
    tokio::time::sleep(std::time::Duration::from_millis(
        2 * SUBMIT_VERIFY_DELAY_MS + 100,
    ))
    .await;
    assert!(
        rx.try_recv().is_err(),
        "no corrective CR after a clean submit"
    );
}

#[tokio::test(start_paused = true)]
async fn direct_send_into_an_idle_prompt_flushes_without_settle_wait() {
    let store = SessionStore::new();
    let (h, mut rx) = handle_with_rx();
    store.register_wrapper("s1", "/w", h);
    // The prompt has been idle far longer than the settle window.
    tokio::time::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS * 10)).await;
    assert_eq!(
        store.submit_message("s1", "hi".into()),
        MessageOutcome::Sent
    );
    tokio::task::yield_now().await;
    assert_eq!(
        next_input(&mut rx),
        pasted("hi"),
        "no settle wait on an idle prompt"
    );
}

#[tokio::test(start_paused = true)]
async fn swallowed_enter_gets_bounded_corrective_crs() {
    let store = SessionStore::new();
    let (h, mut rx) = handle_with_rx();
    store.register_wrapper("s1", "/w", h);
    tokio::time::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS * 10)).await;
    assert_eq!(
        store.submit_message("s1", "hi".into()),
        MessageOutcome::Sent
    );
    tokio::task::yield_now().await;
    assert_eq!(next_input(&mut rx), pasted("hi"));

    // No UserPromptSubmit ever arrives → each verify pass submits, capped.
    tokio::time::sleep(std::time::Duration::from_millis(
        SUBMIT_VERIFY_DELAY_MS + 50,
    ))
    .await;
    assert_eq!(next_input(&mut rx), b"\r".to_vec(), "first corrective CR");
    tokio::time::sleep(std::time::Duration::from_millis(
        SUBMIT_VERIFY_DELAY_MS + 50,
    ))
    .await;
    assert_eq!(next_input(&mut rx), b"\r".to_vec(), "second corrective CR");
    tokio::time::sleep(std::time::Duration::from_millis(SUBMIT_VERIFY_DELAY_MS * 4)).await;
    assert!(rx.try_recv().is_err(), "the ladder is bounded — no CR spam");
}

#[tokio::test(start_paused = true)]
async fn flush_holds_while_bracketed_paste_is_disabled() {
    // Cold-start screens (trust prompt, OAuth) run with DECSET 2004 off —
    // a paste there lands as literal marker text. The flush holds until
    // the TUI enables paste mode, which `record_output` observes.
    let store = SessionStore::new();
    let (h, mut rx) = handle_with_rx();
    store.register_wrapper("s1", "/w", h);
    store.record_output("s1", b"\x1b[?2004l").await; // paste explicitly off
    tokio::time::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS * 10)).await;

    assert_eq!(
        store.submit_message("s1", "hi".into()),
        MessageOutcome::Sent
    );
    tokio::time::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS + 50)).await;
    assert!(rx.try_recv().is_err(), "held while paste mode is off");

    // The composer mounts and enables paste mode → release.
    store.record_output("s1", b"\x1b[?2004h").await;
    tokio::time::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS + 50)).await;
    assert_eq!(next_input(&mut rx), pasted("hi"));
}

#[tokio::test(start_paused = true)]
async fn paste_toggle_split_across_chunks_is_detected() {
    let store = SessionStore::new();
    let (h, mut rx) = handle_with_rx();
    store.register_wrapper("s1", "/w", h);
    // Disable arrives split across two output chunks.
    store.record_output("s1", b"\x1b[?20").await;
    store.record_output("s1", b"04l").await;
    tokio::time::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS * 10)).await;

    assert_eq!(
        store.submit_message("s1", "hi".into()),
        MessageOutcome::Sent
    );
    tokio::time::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS + 50)).await;
    assert!(rx.try_recv().is_err(), "split 2004l still gates the flush");

    store.record_output("s1", b"\x1b[?2004").await;
    store.record_output("s1", b"h").await;
    tokio::time::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS + 50)).await;
    assert_eq!(next_input(&mut rx), pasted("hi"), "split 2004h releases it");
}

#[tokio::test(start_paused = true)]
async fn verify_stands_down_when_the_user_types_in_the_window() {
    // Raw terminal keystrokes land in the composer during the verify
    // window — a corrective CR would submit the user's draft, so the
    // ladder aborts instead.
    let store = SessionStore::new();
    let (h, mut rx) = handle_with_rx();
    store.register_wrapper("s1", "/w", h);
    tokio::time::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS * 10)).await;
    assert_eq!(
        store.submit_message("s1", "hi".into()),
        MessageOutcome::Sent
    );
    tokio::task::yield_now().await;
    assert_eq!(next_input(&mut rx), pasted("hi"));

    let handle = store.wrapper("s1").unwrap();
    store.write_client_input("s1", &handle, b"a"); // user starts typing in the terminal
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(next_input(&mut rx), b"a");
    tokio::time::sleep(std::time::Duration::from_millis(SUBMIT_VERIFY_DELAY_MS * 4)).await;
    assert!(
        rx.try_recv().is_err(),
        "no corrective CR while the user is typing"
    );
}

/// A terminal whose Claude put a message back that was typed here, and where
/// the next one is sent now.
async fn sent_after_an_interrupt() -> (SessionStore, mpsc::UnboundedReceiver<WrapperMessage>) {
    let store = SessionStore::new();
    let (h, mut rx) = handle_with_rx();
    store.register_wrapper("s1", "/w", h.clone());
    store.composer_begins("s1", true);
    store.write_message("s1", &h, "go on", b"go on", Draft::None);
    assert_eq!(next_input(&mut rx), b"go on");
    store.composer_sent("s1", "go on");
    store.composer_put_back("s1");
    tokio::time::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS * 10)).await;
    store.submit_message("s1", "hi".into());
    tokio::task::yield_now().await;
    assert!(next_input(&mut rx).starts_with(&[0x05, 0x15]));
    (store, rx)
}

#[tokio::test(start_paused = true)]
async fn a_long_message_that_claude_put_back_is_known_by_its_words() {
    let store = SessionStore::new();
    let (h, mut rx) = handle_with_rx();
    store.register_wrapper("s1", "/w", h.clone());
    store.composer_begins("s1", true);
    store.write_message("s1", &h, "one\n\ttwo", b"pasted", Draft::None);
    next_input(&mut rx);
    let mut hooks = store.subscribe_hooks();
    let prompt = "\n\n<pasted_content id=\"da83\">\none\n    two\n</pasted_content id=\"da83\">\n";
    let began = serde_json::json!({ "hook_event_name": "UserPromptSubmit", "session_id": "s1", "cwd": "/w",
                        "prompt": prompt });
    store.ingest(serde_json::from_value(began).unwrap());
    let heard = hooks.try_recv().unwrap();
    assert_eq!(heard.payload["prompt"], "one\n    two");
    store.composer_put_back("s1");
    let over = serde_json::json!({ "hook_event_name": "Stop", "session_id": "s1", "cwd": "/w" });
    store.ingest(serde_json::from_value(over).unwrap());
    tokio::time::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS * 10)).await;
    store.submit_message("s1", "hi".into());
    tokio::task::yield_now().await;
    assert!(next_input(&mut rx).starts_with(&[0x05, 0x15]));
}

#[tokio::test(start_paused = true)]
async fn what_claude_put_back_is_taken_out_before_a_message_is_typed() {
    let after = |ms| tokio::time::sleep(std::time::Duration::from_millis(ms));
    // Claude stands still for a while, or for too long.
    for stands in [0, 3_000, 40_000] {
        let (store, mut rx) = sent_after_an_interrupt().await;
        // More to send does not begin anew.
        store.submit_message("s1", "ho".into());
        after(stands).await;
        if stands > 30_000 {
            // What may still stand there is put aside, and comes back after it.
            assert_eq!(next_input(&mut rx), behind_draft("hi"));
            // No turn began: the next one goes the same way.
            assert_eq!(next_input(&mut rx), behind_draft("ho"));
            continue;
        }
        assert!(rx.is_empty(), "it would be read with the first keys");
        store.record_output("s1", b"drawn").await;
        after(200).await;
        for key in [0x15, 0x15, 0x0b, 0x0b, 0x0b] {
            assert_eq!(next_input(&mut rx), [key; 20]);
        }
        assert!(rx.is_empty(), "the message would be read with them");
        after(200).await;
        assert_eq!(next_input(&mut rx), pasted("hi"));
        assert_eq!(next_input(&mut rx), pasted("ho"));
    }
}

#[tokio::test(start_paused = true)]
async fn nobody_waits_for_a_composer_whose_terminal_is_gone() {
    for is_known in [true, false] {
        let (store, rx) = sent_after_an_interrupt().await;
        drop(rx);
        if !is_known {
            store.deregister_wrapper("s1");
        }
        store.record_output("s1", b"drawn").await;
        let all = async { tokio::join!(store.clear_put_back("s1"), store.clear_put_back("s1")) };
        let minute = std::time::Duration::from_secs(60);
        assert!(tokio::time::timeout(minute, all).await.is_ok());
    }
}

#[tokio::test(start_paused = true)]
async fn what_somebody_types_while_it_is_taken_out_stays() {
    let (store, mut rx) = sent_after_an_interrupt().await;
    let handle = store.wrapper("s1").unwrap();
    store.write_client_input("s1", &handle, b"x");
    store.record_output("s1", b"drawn").await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(next_input(&mut rx), b"x");
    assert_eq!(next_input(&mut rx), behind_draft("hi"));
}

/// The same with what stands in the composer put aside first (Ctrl-S), in one write.
fn behind_draft(text: &str) -> Vec<u8> {
    [&b"\x13"[..], &pasted(text)].concat()
}

/// Claude's screen with `text` in the composer and `says` above it.
fn composer(says: &str, text: &str) -> Vec<u8> {
    let rule = "─".repeat(40);
    format!("\x1b[2J\x1b[H● An answer\r\n{says}\r\n{rule}\r\n❯ {text}\r\n{rule}\r\n  auto mode on")
        .into_bytes()
}

/// A terminal launched here, with a draft of a person's on its screen.
async fn with_draft() -> (
    SessionStore,
    WrapperHandle,
    mpsc::UnboundedReceiver<WrapperMessage>,
) {
    let store = SessionStore::new();
    let (h, mut rx) = handle_with_rx();
    store.register_wrapper("s1", "/w", h.clone());
    store.pty.ensure_output("s1");
    store.composer_begins("s1", true);
    tokio::time::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS * 10)).await;
    store.write_client_input("s1", &h, b"a draft");
    next_input(&mut rx);
    store.record_output("s1", &composer("", "a draft")).await;
    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    (store, h, rx)
}

#[tokio::test(start_paused = true)]
async fn a_draft_is_put_aside_and_no_enter_sends_it_when_it_is_back() {
    let after = |ms| tokio::time::sleep(std::time::Duration::from_millis(ms));
    for is_back in [true, false] {
        let (store, _, mut rx) = with_draft().await;
        store.submit_message("s1", "hi".into());
        store.submit_message("s1", "ho".into());
        after(10).await;
        assert_eq!(next_input(&mut rx), behind_draft("hi"));
        let screen = match is_back {
            true => composer("draft restored", "a draft"),
            // Its Enter was lost.
            false => composer("draft stashed", "hi"),
        };
        store.record_output("s1", &screen).await;
        after(SUBMIT_VERIFY_DELAY_MS + 100).await;
        if is_back {
            // An Enter would send the draft. The next message goes like the first.
            assert_eq!(next_input(&mut rx), behind_draft("ho"));
            assert!(rx.try_recv().is_err());
            continue;
        } else {
            assert_eq!(next_input(&mut rx), b"\r");
            assert!(rx.try_recv().is_err(), "the message is not gone yet");
        }
        // The next one waits for the end of that turn, and the draft again.
        store.record_output("s1", &composer("", "a draft")).await;
        store.ingest(hook("UserPromptSubmit", "s1", "/w"));
        after(2_000).await;
        assert!(rx.try_recv().is_err());
        store.ingest(hook("Stop", "s1", "/w"));
        after(FLUSH_DELAY_MS + 50).await;
        assert_eq!(next_input(&mut rx), behind_draft("ho"));
    }
}

#[tokio::test(start_paused = true)]
async fn what_waits_behind_a_command_and_a_draft_needs_no_turn_to_end() {
    let (store, _, mut rx) = with_draft().await;
    store.submit_message("s1", "/model opus".into());
    store.submit_message("s1", "hi".into());
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    assert_eq!(next_input(&mut rx), behind_draft("/model opus"));
    assert!(rx.try_recv().is_err());
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    assert_eq!(next_input(&mut rx), behind_draft("hi"));
}

/// A long draft fills a small terminal, and its composer is not to be seen whole.
#[tokio::test(start_paused = true)]
async fn a_draft_is_put_aside_for_every_message_when_it_cannot_be_seen() {
    let (store, _, mut rx) = with_draft().await;
    store.record_output("s1", b"\x1b[2J\x1b[Hone\r\ntwo").await;
    for message in ["hi", "ho", "ha"] {
        store.submit_message("s1", message.into());
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        assert_eq!(next_input(&mut rx), behind_draft(message));
        store.ingest(hook("UserPromptSubmit", "s1", "/w"));
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        store.ingest(hook("Stop", "s1", "/w"));
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        assert!(rx.try_recv().is_err());
    }
}

/// Its keys are not all seen, and no hook may tell of its turns.
#[tokio::test(start_paused = true)]
async fn a_wrapped_terminal_gets_every_message() {
    let store = SessionStore::new();
    let (h, mut rx) = handle_with_rx();
    store.register_wrapper("s1", "/w", h);
    store.pty.ensure_output("s1");
    store.record_output("s1", &composer("", "")).await;
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    for message in ["one", "two", "three"] {
        store.submit_message("s1", message.into());
    }
    tokio::time::sleep(std::time::Duration::from_secs(6)).await;
    for message in ["one", "two", "three"] {
        assert_eq!(next_input(&mut rx), behind_draft(message));
    }
    assert!(rx.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn another_agents_terminal_gets_no_key_of_claudes() {
    let (store, _, mut rx) = with_draft().await;
    store.edit_state("s1", |state| state.provider = Provider::Codex);
    store.submit_message("s1", "one".into());
    store.submit_message("s1", "two".into());
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    assert_eq!(next_input(&mut rx), pasted("one"));
    assert_eq!(next_input(&mut rx), pasted("two"));
}

/// A turn may be over before anybody looks.
#[tokio::test(start_paused = true)]
async fn no_enter_follows_a_message_that_was_taken() {
    let (store, _, mut rx) = with_draft().await;
    store.submit_message("s1", "hi".into());
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    assert_eq!(next_input(&mut rx), behind_draft("hi"));
    let began = serde_json::json!({ "hook_event_name": "UserPromptSubmit", "session_id": "s1",
                                    "cwd": "/w", "prompt": "hi" });
    store.ingest(serde_json::from_value(began).unwrap());
    store.ingest(hook("Stop", "s1", "/w"));
    // A `!` that is not back yet, and looks like a message.
    store
        .record_output("s1", &composer("draft stashed", "a suggestion"))
        .await;
    tokio::time::sleep(std::time::Duration::from_secs(4)).await;
    assert!(rx.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn a_draft_that_a_person_put_aside_stays_there() {
    let (store, h, mut rx) = with_draft().await;
    store.write_client_input("s1", &h, b"\x13");
    next_input(&mut rx);
    store
        .record_output("s1", &composer("draft stashed", ""))
        .await;
    store.submit_message("s1", "hi".into());
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    assert_eq!(next_input(&mut rx), pasted("hi"));
    // It comes back first.
    store.submit_message("s1", "ho".into());
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(rx.try_recv().is_err(), "both would go out with it");
    store.record_output("s1", &composer("", "a draft")).await;
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    assert_eq!(next_input(&mut rx), behind_draft("ho"));
}

/// Claude does not do that by itself with a `!` or a `/`.
#[tokio::test(start_paused = true)]
async fn a_command_that_was_begun_is_brought_back() {
    for has_typed in [false, true] {
        let (store, h, mut rx) = with_draft().await;
        store.submit_message("s1", "hi".into());
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        assert_eq!(next_input(&mut rx), behind_draft("hi"));
        store.ingest(hook("UserPromptSubmit", "s1", "/w"));
        store
            .record_output("s1", &composer("draft stashed", ""))
            .await;
        if has_typed {
            store.write_client_input("s1", &h, b"x");
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let key = if has_typed { b"x" } else { b"\x13" };
        assert_eq!(next_input(&mut rx), key);
        assert!(rx.try_recv().is_err());
    }
}

#[tokio::test(start_paused = true)]
async fn what_is_typed_while_a_message_goes_in_comes_behind_it() {
    let (store, h, mut rx) = with_draft().await;
    store.submit_message("s1", "hi".into());
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    for key in [b"a", b"b", b"c"] {
        store.write_client_input("s1", &h, key);
    }
    assert_eq!(next_input(&mut rx), behind_draft("hi"));
    assert!(
        rx.try_recv().is_err(),
        "Claude would read it into the message"
    );
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    for key in [b"a", b"b", b"c"] {
        assert_eq!(next_input(&mut rx), key);
    }
    store.write_client_input("s1", &h, b"d");
    assert_eq!(next_input(&mut rx), b"d", "and then nothing is held");
}

#[tokio::test(start_paused = true)]
async fn slash_command_send_skips_submit_verification() {
    // Built-in commands (e.g. `/model`) may not fire UserPromptSubmit, so
    // "still Input" is not evidence of a swallowed Enter — and a corrective
    // CR could activate whatever picker the command opened.
    let store = SessionStore::new();
    let (h, mut rx) = handle_with_rx();
    store.register_wrapper("s1", "/w", h);
    tokio::time::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS * 10)).await;
    assert_eq!(
        store.submit_message("s1", "/model opus".into()),
        MessageOutcome::Sent
    );
    tokio::task::yield_now().await;
    assert_eq!(next_input(&mut rx), pasted("/model opus"));

    tokio::time::sleep(std::time::Duration::from_millis(SUBMIT_VERIFY_DELAY_MS * 4)).await;
    assert!(
        rx.try_recv().is_err(),
        "no corrective CR for a slash command"
    );
}

#[tokio::test(start_paused = true)]
async fn rapid_sends_coalesce_to_one_verify_task() {
    // A second send supersedes the first send's flush/verify task (epoch
    // bump), so corrective CRs never stack up from overlapping tasks.
    let store = SessionStore::new();
    let (h, mut rx) = handle_with_rx();
    store.register_wrapper("s1", "/w", h);
    tokio::time::sleep(std::time::Duration::from_millis(FLUSH_DELAY_MS * 10)).await;
    assert_eq!(
        store.submit_message("s1", "one".into()),
        MessageOutcome::Sent
    );
    tokio::task::yield_now().await;
    assert_eq!(next_input(&mut rx), pasted("one"));
    assert_eq!(
        store.submit_message("s1", "two".into()),
        MessageOutcome::Sent
    );
    tokio::task::yield_now().await;
    assert_eq!(next_input(&mut rx), pasted("two"));

    // Both tasks' timers elapse, but only the latest epoch may correct.
    tokio::time::sleep(std::time::Duration::from_millis(
        SUBMIT_VERIFY_DELAY_MS + 50,
    ))
    .await;
    assert_eq!(next_input(&mut rx), b"\r".to_vec());
    assert!(rx.try_recv().is_err(), "exactly one CR per verify window");
}

#[test]
fn message_queued_while_awaiting_approval_flushes_after_the_dialog() {
    // Typing into an open permission dialog would answer the dialog, so a
    // send during `Approval` queues and delivers once the prompt is back.
    let store = SessionStore::new();
    let (h, mut rx) = handle_with_rx();
    store.register_wrapper("s1", "/w", h); // Input
    store.ingest(hook("PermissionRequest", "s1", "/w")); // → Approval
    assert_eq!(
        store.submit_message("s1", "also do X".into()),
        MessageOutcome::Queued,
    );
    assert!(
        rx.try_recv().is_err(),
        "chat is not written while awaiting approval"
    );

    store.ingest(hook("PostToolUse", "s1", "/w")); // approved → Responding
    assert!(rx.try_recv().is_err(), "still held mid-turn");
    store.ingest(hook("Stop", "s1", "/w")); // turn ends → Input → flush
    assert_eq!(next_input(&mut rx), pasted("also do X"));
}

#[test]
fn message_rejected_when_stopped() {
    let store = SessionStore::new();
    let (h, _rx) = handle_with_rx();
    store.register_wrapper("s1", "/w", h);
    store.ingest(hook("SessionEnd", "s1", "/w")); // → Stopped
    assert_eq!(
        store.submit_message("s1", "hi".into()),
        MessageOutcome::Rejected(SessionMode::Stopped),
    );
}

#[test]
fn queued_message_dropped_when_session_ends() {
    let store = SessionStore::new();
    let (h, mut rx) = handle_with_rx();
    store.register_spawn("s1", "/w", h); // Unknown
    assert_eq!(
        store.submit_message("s1", "later".into()),
        MessageOutcome::Queued
    );

    store.ingest(hook("SessionEnd", "s1", "/w")); // → Stopped, queue cleared
    assert!(
        rx.try_recv().is_err(),
        "a stopped session drops its queued message"
    );
}

#[test]
fn a_message_queued_behind_a_clear_waits_for_the_next_conversation() {
    let store = SessionStore::new();
    let (h, mut rx) = handle_with_rx();
    store.register_spawn("s1", "/w", h);
    for text in ["/clear", "then this", "and this"] {
        let queued = store.submit_message("s1", text.into());
        assert_eq!(queued, MessageOutcome::Queued);
    }
    let mut typed = || -> String {
        let bytes = std::iter::from_fn(|| match rx.try_recv().ok()? {
            WrapperMessage::Input { bytes } => B64.decode(bytes).ok(),
            _ => Some(Vec::new()),
        });
        String::from_utf8(bytes.flatten().collect()).unwrap()
    };
    store.ingest(hook("SessionStart", "s1", "/w"));
    let first = typed();
    assert!(
        first.contains("/clear") && !first.contains("this"),
        "{first}"
    );
    let mut ended = hook("SessionEnd", "s1", "/w");
    ended.payload.insert("reason".into(), "clear".into());
    store.ingest(ended);
    assert_eq!(typed(), "");
    store.ingest(hook("SessionStart", "s1", "/w"));
    let rest = typed();
    assert!(
        rest.contains("then this") && rest.contains("and this"),
        "{rest}"
    );
}

#[test]
fn message_for_unknown_session_reports_no_session() {
    let store = SessionStore::new();
    assert_eq!(
        store.submit_message("ghost", "hi".into()),
        MessageOutcome::NoSession
    );
}

#[test]
fn output_buffer_keeps_the_newest_cap_bytes() {
    let mut buffer = OutputBuffer::new(4);
    buffer.push(b"ab");
    buffer.push(b"cde");
    assert_eq!(buffer.snapshot(), b"bcde");
    buffer.push(b"f");
    assert_eq!(buffer.snapshot(), b"cdef");
    buffer.push(b"0123456");
    assert_eq!(buffer.snapshot(), b"3456");
}

#[test]
fn evict_stale_stopped_drops_archived_but_keeps_live_and_fresh() {
    use super::super::state::ARCHIVE_AFTER_SECONDS;
    let store = SessionStore::new();

    // Three stopped sessions, aged well past the archive window, plus one
    // recently-stopped and one live — via hydrate so we control the clock.
    store.hydrate(vec![
        crate::store::RestoredSession {
            id: "old1".into(),
            cwd: Some("/w".into()),
            tool_calls: 0,
            created_at: 1000,
            last_event_at: 1000,
            user_prompt_count: 0,
            model: None,
            requested_model: None,
            requested_selection: None,
            transcript_path: None,
            earlier_transcripts: Vec::new(),
            may_be_anothers: false,
            config_root: None,
            provider: None,
            transport: None,
            conversation_on_record: false,
            surfaced_at: None,
            subagents: Vec::new(),
            last_turn: None,
        },
        crate::store::RestoredSession {
            id: "old2".into(),
            cwd: Some("/w".into()),
            tool_calls: 0,
            created_at: 1000,
            last_event_at: 1000,
            user_prompt_count: 0,
            model: None,
            requested_model: None,
            requested_selection: None,
            transcript_path: None,
            earlier_transcripts: Vec::new(),
            may_be_anothers: false,
            config_root: None,
            provider: None,
            transport: None,
            conversation_on_record: false,
            surfaced_at: None,
            subagents: Vec::new(),
            last_turn: None,
        },
        crate::store::RestoredSession {
            id: "old3".into(),
            cwd: Some("/w".into()),
            tool_calls: 0,
            created_at: 1000,
            last_event_at: 1000,
            user_prompt_count: 0,
            model: None,
            requested_model: None,
            requested_selection: None,
            transcript_path: None,
            earlier_transcripts: Vec::new(),
            may_be_anothers: false,
            config_root: None,
            provider: None,
            transport: None,
            conversation_on_record: false,
            surfaced_at: None,
            subagents: Vec::new(),
            last_turn: None,
        },
        crate::store::RestoredSession {
            id: "fresh".into(),
            cwd: Some("/w".into()),
            tool_calls: 0,
            created_at: 1000,
            last_event_at: 1000,
            user_prompt_count: 0,
            model: None,
            requested_model: None,
            requested_selection: None,
            transcript_path: None,
            earlier_transcripts: Vec::new(),
            may_be_anothers: false,
            config_root: None,
            provider: None,
            transport: None,
            conversation_on_record: false,
            surfaced_at: None,
            subagents: Vec::new(),
            last_turn: None,
        },
    ]);
    // A live session must always survive, however old the clock says it is.
    store.ingest(hook("SessionStart", "live", "/w"));

    // Force the archive clock: `now` is far past the stale sessions'
    // last_event_at (1000) but the `fresh` row we bump to just-now first.
    let now = 1000 + ARCHIVE_AFTER_SECONDS + 10;
    if let Some(mut e) = store.states.get_mut("fresh") {
        e.updated_at = OffsetDateTime::from_unix_timestamp(now).unwrap();
    }

    assert_eq!(store.states.len(), 5);
    store.aliases.insert("hook-old1".into(), "old1".into());
    store.aliases.insert("hook-live".into(), "live".into());
    store.pending_messages.insert("old2".into(), vec![]);
    store.pending_messages.insert("live".into(), vec![]);
    store
        .client_input_at
        .insert("old3".into(), tokio::time::Instant::now());
    store
        .pty
        .paste_modes
        .insert("old3".into(), Default::default());
    let evicted = store.evict_stale_stopped_at(now);
    assert!(!store.aliases.contains_key("hook-old1"), "alias leaked");
    assert!(store.aliases.contains_key("hook-live"));
    assert!(!store.pending_messages.contains_key("old2"));
    assert!(store.pending_messages.contains_key("live"));
    assert!(!store.client_input_at.contains_key("old3"));
    assert!(!store.pty.paste_modes.contains_key("old3"));
    assert_eq!(
        evicted, 3,
        "only the three archived stopped rows are dropped"
    );
    assert_eq!(store.states.len(), 2);
    assert!(store.get("old1").is_none());
    assert!(store.get("old2").is_none());
    assert!(store.get("old3").is_none());
    assert!(
        store.get("fresh").is_some(),
        "recently-stopped row survives"
    );
    assert!(store.get("live").is_some(), "live row survives");
}

/// THE $0.00 BUG, end to end.
///
/// A session restored from SQLite must fold its real cost and tokens out of
/// its transcript. Before `transcript_path` was persisted and rehydrated,
/// `usage_for_session` folded from `None` — `Usage::default()`, every field
/// zero — so on a fresh daemon 94 of 102 listed sessions reported $0.00, 0
/// context tokens and no model however much they had actually cost. This
/// test fails against that behaviour: drop the `st.transcript_path` line in
/// `hydrate` and the cost goes back to 0.0.
#[test]
fn a_rehydrated_session_folds_real_usage_from_its_transcript() {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "wks-hydrate-usage-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    crate::session::transcript::allow_root(&dir);

    // 1M output tokens of opus — a real, non-zero bill.
    let row = |id: &str| {
        let row = serde_json::json!({
        "type": "assistant",
        "message": {
            "id": id,
            "model": "claude-opus-4-8",
            "usage": {
                "input_tokens": 0,
                "cache_creation_input_tokens": 0,
                "cache_read_input_tokens": 0,
                "output_tokens": 1_000_000
            }
        }
        });
        format!("{row}\n")
    };
    let path = dir.join("restored.jsonl");
    std::fs::write(&path, row("msg-2") + &row("msg-3")).unwrap();
    // Begun anew with a `/clear`; `/branch` copies what was said.
    let earlier = ["cleared.jsonl", "branched.jsonl"].map(|name| dir.join(name));
    std::fs::write(&earlier[0], row("msg-1")).unwrap();
    std::fs::write(&earlier[1], row("msg-2")).unwrap();

    let store = SessionStore::new();
    store.hydrate(vec![crate::store::RestoredSession {
        id: "restored".into(),
        cwd: Some("/work".into()),
        tool_calls: 0,
        created_at: 1000,
        last_event_at: 2000,
        user_prompt_count: 1,
        model: None,
        requested_model: None,
        requested_selection: None,
        transcript_path: Some(path.to_str().unwrap().to_string()),
        earlier_transcripts: earlier.map(|path| path.to_str().unwrap().into()).into(),
        may_be_anothers: false,
        config_root: None,
        provider: None,
        transport: None,
        conversation_on_record: false,
        surfaced_at: None,
        subagents: Vec::new(),
        last_turn: None,
    }]);

    let state = store.get("restored").expect("hydrated");
    let u = crate::session::usage::usage_for_session(&state);
    assert!(
        u.cost_usd > 0.0,
        "a restored session must bill what its transcript says, got {u:?}",
    );
    let once = crate::session::usage::usage_for_path(state.transcript_path.as_deref());
    assert_eq!(u.cost_usd, 1.5 * once.cost_usd, "and those before it");
    assert_eq!(u.model.as_deref(), Some("claude-opus-4-8"));
}

#[test]
fn hydrate_restores_sessions_as_stopped_without_clobbering_live() {
    let store = SessionStore::new();
    // A live session already present before hydration (e.g. an early hook).
    store.ingest(hook("SessionStart", "live", "/work/live"));

    store.hydrate(vec![
        crate::store::RestoredSession {
            id: "restored".into(),
            cwd: Some("/work/restored".into()),
            tool_calls: 7,
            created_at: 1000,
            last_event_at: 2000,
            user_prompt_count: 3,
            model: Some("claude-opus-5".into()),
            // The `[1m]` marker the transcript id can never carry. Without
            // this restored, a resumed 1M session reverts to the table's
            // 200k answer for its stripped id and reads 5x too full.
            requested_model: Some("opus[1m]".into()),
            requested_selection: Some(crate::session::windows::ModelSelection {
                model: "opus".into(),
                context_window: Some(1_000_000),
            }),
            transcript_path: Some("/home/u/.claude/projects/-work/restored.jsonl".into()),
            earlier_transcripts: Vec::new(),
            may_be_anothers: false,
            config_root: None,
            provider: None,
            transport: None,
            conversation_on_record: false,
            surfaced_at: None,
            subagents: Vec::new(),
            last_turn: None,
        },
        // Same id as the live one — must NOT overwrite it back to stopped.
        crate::store::RestoredSession {
            id: "live".into(),
            cwd: Some("/work/live".into()),
            tool_calls: 0,
            created_at: 1,
            last_event_at: 2,
            user_prompt_count: 0,
            model: None,
            requested_model: None,
            requested_selection: None,
            transcript_path: None,
            earlier_transcripts: Vec::new(),
            may_be_anothers: false,
            config_root: None,
            provider: None,
            transport: None,
            conversation_on_record: false,
            surfaced_at: None,
            subagents: Vec::new(),
            last_turn: None,
        },
    ]);

    let restored = store.get("restored").expect("restored session present");
    assert_eq!(restored.mode, SessionMode::Stopped);
    assert_eq!(restored.cwd.as_deref(), Some("/work/restored"));
    assert_eq!(restored.tool_calls, 7);
    assert_eq!(
        restored.user_prompts, 3,
        "prompt count restored from the persisted event log"
    );
    assert_eq!(
        restored.transcript_path.as_deref(),
        Some("/home/u/.claude/projects/-work/restored.jsonl"),
        "the path the usage fold and the account attribution both read"
    );
    assert!(
        !restored.is_empty_stopped(),
        "a restored session with prompts is not an empty row"
    );

    let live = store.get("live").expect("live session present");
    assert_ne!(
        live.mode,
        SessionMode::Stopped,
        "live entry must win over hydrate"
    );
}

#[test]
fn hydrate_preserves_an_opaque_non_claude_dash_one_m_companion() {
    let store = SessionStore::new();
    store.hydrate(vec![crate::store::RestoredSession {
        id: "opaque".into(),
        cwd: Some("/work".into()),
        tool_calls: 0,
        created_at: 1000,
        last_event_at: 2000,
        user_prompt_count: 1,
        model: None,
        requested_model: Some("vendor/custom-1m".into()),
        requested_selection: Some(crate::session::windows::ModelSelection {
            model: "vendor/custom-1m".into(),
            context_window: Some(1_000_000),
        }),
        transcript_path: None,
        earlier_transcripts: Vec::new(),
        may_be_anothers: false,
        config_root: None,
        provider: None,
        transport: None,
        conversation_on_record: false,
        surfaced_at: None,
        subagents: Vec::new(),
        last_turn: None,
    }]);

    let restored = store.get("opaque").unwrap();
    assert_eq!(
        restored.requested_model.as_deref(),
        Some("vendor/custom-1m")
    );
    assert_eq!(
        restored.requested_selection,
        Some(crate::session::windows::ModelSelection {
            model: "vendor/custom-1m".into(),
            context_window: Some(1_000_000),
        })
    );
}

/// A hook of a Claude that was launched for the session `terminal`, in its
/// conversation `id`, as `daemon::hook` takes it in.
fn said_in(
    store: &SessionStore,
    terminal: &str,
    event: &str,
    id: &str,
    source: Option<&str>,
) -> String {
    let mut said = with_file(event, id, source);
    let started = (event == "SessionStart").then_some(source.unwrap_or_default());
    said.session_id = store.session_in(terminal, id, started);
    store.ingest(said).session_id
}

fn with_file(event: &str, id: &str, source: Option<&str>) -> HookEvent {
    let mut said = hook(event, id, "/work/repo");
    let path = format!("/home/.claude/projects/repo/{id}.jsonl");
    said.payload.insert("transcript_path".into(), path.into());
    if let Some(source) = source {
        said.payload.insert("source".into(), source.into());
    }
    said
}

/// Two Claude terminals in one folder, both at their prompts.
fn two_terminals() -> SessionStore {
    let store = SessionStore::new();
    for id in ["a", "b"] {
        store.register_spawn(id, "/work/repo", handle());
        store.set_config_root(id, "");
        assert_eq!(said_in(&store, id, "SessionStart", id, Some("startup")), id);
    }
    store
}

/// An earlier engine recorded another Claude's hooks as its.
#[test]
fn a_terminal_that_is_found_running_is_where_its_row_says() {
    let store = two_terminals();
    let hooks = ["by-hand", "a"].map(|id| with_file("UserPromptSubmit", id, None));
    store.restore_hook_state("a", &hooks);
    let row = store.get("a").unwrap();
    assert_eq!(row.mode, SessionMode::Responding);
    assert!(row.transcript_path.unwrap().ends_with("/a.jsonl"));
    assert!(row.earlier_transcripts.is_empty());
}

#[test]
fn terminals_in_one_folder_stay_sessions_of_their_own_however_often_they_clear() {
    let store = two_terminals();
    let clear = |terminal: &str, from: &str, to: &str| {
        assert_eq!(
            said_in(&store, terminal, "SessionEnd", from, None),
            terminal
        );
        assert_eq!(
            said_in(&store, terminal, "SessionStart", to, Some("clear")),
            terminal
        );
        assert_eq!(
            said_in(&store, terminal, "UserPromptSubmit", to, None),
            terminal
        );
    };
    clear("a", "a", "a2");
    clear("b", "b", "b2");
    clear("a", "a2", "a3");
    // Back to the conversation that the other one began with.
    clear("a", "a3", "b");
    assert_eq!(said_in(&store, "b", "Stop", "b2", None), "b");
    // One that it began while no engine listened.
    assert_eq!(said_in(&store, "b", "UserPromptSubmit", "b3", None), "b");
    assert_eq!(said_in(&store, "b", "UserPromptSubmit", "a", None), "b");
    assert_eq!(store.list().len(), 2);
}

#[test]
fn a_launch_that_picks_its_own_session_id_is_the_session_it_was_launched_for() {
    let store = SessionStore::new();
    store.register_spawn("ours", "/work/repo", handle());
    for event in ["SessionStart", "UserPromptSubmit"] {
        let source = (event == "SessionStart").then_some("startup");
        assert_eq!(
            said_in(&store, "ours", event, "claudes-own", source),
            "ours"
        );
    }
    assert!(store.get("claudes-own").is_none());
}

#[test]
fn a_claude_that_another_one_starts_with_its_settings_is_a_session_of_its_own() {
    let store = two_terminals();
    for event in ["SessionStart", "UserPromptSubmit", "Stop"] {
        let source = (event == "SessionStart").then_some("startup");
        assert_eq!(said_in(&store, "a", event, "mate", source), "mate");
    }
    assert_eq!(said_in(&store, "a", "Stop", "a", None), "a");
}

#[test]
fn a_hook_that_does_not_say_its_terminal_is_never_taken_for_another_session() {
    let store = two_terminals();
    let said = |event: &str, id: &str, source| {
        let state = store.ingest(with_file(event, id, source));
        state.session_id
    };
    // Started by hand in the same folder.
    assert_eq!(said("SessionStart", "by-hand", Some("startup")), "by-hand");
    assert_eq!(said("SessionEnd", "by-hand", None), "by-hand");
    assert_eq!(said("SessionStart", "by-hand2", Some("clear")), "by-hand2");
    // One of those ended right before as well.
    assert_eq!(said("SessionEnd", "a", None), "a");
    assert_eq!(said("SessionStart", "x", Some("clear")), "x");

    let store = two_terminals();
    let said = |event: &str, id: &str, source| {
        let state = store.ingest(with_file(event, id, source));
        state.session_id
    };
    // A terminal of an engine from before: its last conversation has just ended.
    assert_eq!(said("SessionEnd", "a", None), "a");
    assert_eq!(said("SessionStart", "a2", Some("clear")), "a");
    assert_eq!(said("UserPromptSubmit", "a2", None), "a");
    // Two at once: it cannot be told which.
    assert_eq!(said("SessionEnd", "a2", None), "a");
    assert_eq!(said("SessionEnd", "b", None), "b");
    assert_eq!(said("SessionStart", "a3", Some("clear")), "a3");
}

#[test]
fn a_terminal_that_was_cleared_under_an_earlier_engine_is_known_by_its_transcript() {
    let store = two_terminals();
    store.edit_state("a", |row| {
        row.goes_on_in("/home/.claude/projects/repo/a2.jsonl");
    });
    for (event, id, source) in [
        ("UserPromptSubmit", "a2", None),
        ("SessionEnd", "a2", None),
        ("SessionStart", "a3", Some("clear")),
        ("UserPromptSubmit", "a3", None),
        // A `/branch`.
        ("SessionEnd", "a3", None),
        ("SessionStart", "a4", Some("fork")),
    ] {
        assert_eq!(store.ingest(with_file(event, id, source)).session_id, "a");
    }

    // What its row names may be another's.
    let store = two_terminals();
    store.edit_state("a", |row| {
        row.goes_on_in("/home/.claude/projects/repo/a2.jsonl");
        row.may_be_anothers = true;
    });
    let prompt = with_file("UserPromptSubmit", "a2", None);
    assert_eq!(store.ingest(prompt).session_id, "a2");
}

// A statusLine payload arrives with Claude's own session id; where its address
// does not say the terminal it resolves through the alias map.
#[test]
fn status_line_resolves_alias_and_lands_on_canonical_session() {
    let store = SessionStore::new();
    let cwd = "/work/repo";
    store.register_spawn("canonical-uuid", cwd, handle());
    let alias = ("claude-own-id".into(), "canonical-uuid".into());
    store.aliases.insert(alias.0, alias.1);

    let raw = serde_json::json!({
        "session_id": "claude-own-id",
        "workspace": { "current_dir": cwd },
        "model": { "display_name": "Opus 4.8 (1M context)" },
        "context_window": { "used_percentage": 22, "total_input_tokens": 220_000, "total_output_tokens": 700 },
        "cost": { "total_cost_usd": 3.34 },
        "rate_limits": {
            "five_hour": { "used_percentage": 1.0, "resets_at": 1_738_425_600i64 },
            "seven_day": { "used_percentage": 35.0 }
        }
    });
    let state = store
        .ingest_status_line(&raw)
        .expect("should match canonical session");
    assert_eq!(state.session_id, "canonical-uuid");
    let sl = state.status_line.expect("status_line set");
    assert_eq!(sl.model_display.as_deref(), Some("Opus 4.8 (1M context)"));
    assert_eq!(sl.context_used_pct, Some(22.0));
    assert_eq!(sl.cost_usd, Some(3.34));
    assert_eq!(sl.five_hour_pct, Some(1.0));
    assert_eq!(sl.five_hour_resets_at, Some(1_738_425_600));
    assert_eq!(sl.seven_day_pct, Some(35.0));
    assert_eq!(sl.seven_day_resets_at, None);
}

// Before any SessionStart, a statusLine for an unknown id is a silent no-op
// (it fires repeatedly, so the next tick lands once the session registers).
#[test]
fn status_line_for_unknown_session_is_noop() {
    let store = SessionStore::new();
    let raw =
        serde_json::json!({ "session_id": "nobody", "context_window": { "used_percentage": 5 } });
    assert!(store.ingest_status_line(&raw).is_none());
    assert!(
        store.get("nobody").is_none(),
        "must not create a phantom session"
    );
}

#[test]
fn context_health_is_stamped_latest_received_and_cleared_at_a_new_life() {
    let store = SessionStore::new();
    let initial = store.register_managed("c1", "/tmp", "codex");
    let observed = OffsetDateTime::now_utc();
    let sample = |used: u64, at: OffsetDateTime| StatusLine {
        context_health: Some(ContextHealth {
            used_tokens: used,
            window_tokens: 200_000,
            used_pct: used as f64 / 2_000.0,
            window_source: "runtime".into(),
            observed_at: at,
            epoch: 0,
            provider: Provider::Unknown(String::new()),
        }),
        context_health_updated: true,
        ..Default::default()
    };
    let first = store
        .apply_status_line("c1", sample(120_000, observed))
        .unwrap();
    let health = first.status_line.unwrap().context_health.unwrap();
    assert_eq!(health.provider, "codex");
    assert_eq!(health.epoch, initial.context_telemetry_epoch);
    assert!(health.epoch > 0);

    // Provider-origin timestamps are not universally available (Claude's
    // statusLine and live Codex app-server usage omit them). The receipt
    // timestamp is therefore freshness metadata only: latest received wins,
    // and a lower reading may be a real compaction.
    let late = store
        .apply_status_line("c1", sample(20_000, observed - time::Duration::SECOND))
        .unwrap();
    assert_eq!(
        late.status_line
            .unwrap()
            .context_health
            .unwrap()
            .used_tokens,
        20_000
    );

    // A model switch advances ownership and clears the old model's sample.
    let selection =
        crate::session::windows::normalize_persisted_model_selection("gpt-5.5-codex").unwrap();
    store.accept_requested_model_selection("c1", &selection);
    let switched = store.get("c1").unwrap();
    assert_ne!(
        switched.context_telemetry_epoch,
        initial.context_telemetry_epoch
    );
    assert!(switched
        .status_line
        .as_ref()
        .and_then(|line| line.context_health.as_ref())
        .is_none());

    // Resume/restart/provider registration advances ownership again and
    // clears the prior process' status before successor telemetry arrives.
    let restarted = store.register_managed("c1", "/tmp", "claude");
    assert_ne!(
        restarted.context_telemetry_epoch,
        switched.context_telemetry_epoch
    );
    assert!(restarted.status_line.is_none());
}

#[test]
fn contextless_ticks_cannot_republish_cached_health_after_a_model_fence() {
    let store = SessionStore::new();
    let initial = store.register_managed("c1", "/tmp", "codex");
    let stale = ContextHealth {
        used_tokens: 180_000,
        window_tokens: 200_000,
        used_pct: 90.0,
        window_source: "runtime".into(),
        observed_at: OffsetDateTime::now_utc(),
        epoch: 0,
        provider: Provider::Unknown(String::new()),
    };
    let before = store
        .apply_status_line(
            "c1",
            StatusLine {
                context_health: Some(stale.clone()),
                context_health_updated: true,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        before.status_line.unwrap().context_health.unwrap().epoch,
        initial.context_telemetry_epoch
    );

    let selection =
        crate::session::windows::normalize_persisted_model_selection("gpt-5.5-codex").unwrap();
    store.accept_requested_model_selection("c1", &selection);
    let switched = store.get("c1").unwrap();
    let next_epoch = switched.context_telemetry_epoch;
    assert!(switched.status_line.unwrap().context_health.is_none());

    // UsageAcc status ticks include its cached display pair even when no
    // new context observation was merged. More than twice the bounded
    // model fence proves expiry cannot republish that predecessor pair.
    for _ in 0..7 {
        let state = store
            .apply_status_line(
                "c1",
                StatusLine {
                    context_used_pct: Some(90.0),
                    context_window_size: Some(200_000),
                    context_health: Some(stale.clone()),
                    context_health_updated: false,
                    ..Default::default()
                },
            )
            .unwrap();
        let line = state.status_line.unwrap();
        assert!(line.context_health.is_none());
        assert!(line.context_used_pct.is_none());
        assert!(line.context_window_size.is_none());
        assert_eq!(
            line.context_usage_state,
            Some(ContextUsageState::WaitingForRuntimeUsage)
        );
    }

    let fresh = store
        .apply_status_line(
            "c1",
            StatusLine {
                context_health: Some(ContextHealth {
                    used_tokens: 20_000,
                    window_tokens: 200_000,
                    used_pct: 10.0,
                    observed_at: OffsetDateTime::now_utc(),
                    ..stale
                }),
                context_health_updated: true,
                ..Default::default()
            },
        )
        .unwrap();
    let line = fresh.status_line.unwrap();
    assert!(line.context_usage_state.is_none());
    let health = line.context_health.unwrap();
    assert_eq!(health.epoch, next_epoch);
    assert_eq!(health.used_tokens, 20_000);
}

#[test]
fn hook_adopted_claude_session_gets_fresh_epoch_and_can_publish_health() {
    let store = SessionStore::new();
    let created = store.ingest(hook("SessionStart", "hook-only", "/tmp"));
    assert!(created.context_telemetry_epoch > 0);
    assert_eq!(created.provider, "claude");

    let state = store
        .ingest_status_line(&serde_json::json!({
            "session_id": "hook-only",
            "context_window": {
                "used_percentage": 80,
                "context_window_size": 200_000,
                "current_usage": {
                    "input_tokens": 10,
                    "cache_read_input_tokens": 159_990,
                    "cache_creation_input_tokens": 0
                }
            }
        }))
        .expect("hook-created row accepts the next status line");
    let health = state.status_line.unwrap().context_health.unwrap();
    assert_eq!(health.used_pct, 80.0);
    assert_eq!(health.provider, "claude");
    assert_eq!(health.epoch, created.context_telemetry_epoch);

    // A fresh SessionStore models a daemon restart. Its epoch source is
    // restart-distinct, and the process-local field never came from serde.
    let next_process = SessionStore::new()
        .ingest(hook("SessionStart", "hook-only", "/tmp"))
        .context_telemetry_epoch;
    assert_ne!(next_process, created.context_telemetry_epoch);
}

fn account_reading(five_pct: f64) -> AccountUsage {
    AccountUsage {
        five_hour_pct: Some(five_pct),
        five_hour_resets_at: Some(1_800_000_000),
        seven_day_pct: Some(61.0),
        seven_day_resets_at: None,
        monthly_pct: None,
        monthly_resets_at: None,
        out_of_credits: Some(false),
        model_windows: Vec::new(),
        fetched_at: OffsetDateTime::now_utc(),
    }
}

// The account-level reading must fill the utilization gaps a stream
// session's own wire leaves (rate_limit_event carries resetsAt but rarely
// utilization), while the wire's own resets keep priority over the
// account's.
#[test]
fn account_usage_patches_claude_status_lines() {
    let store = SessionStore::new();
    store.register_managed("s1", "/tmp", "claude");
    store.set_account_usage("", account_reading(42.0));

    // set_account_usage alone already pushes a patched line, so a session
    // that never produced telemetry still gets gauges.
    let sl = store.get("s1").unwrap().status_line.expect("pushed line");
    assert_eq!(sl.five_hour_pct, Some(42.0));
    assert_eq!(sl.five_hour_resets_at, Some(1_800_000_000));
    assert!(
        sl.received_at.is_some(),
        "injected line must carry a timestamp"
    );

    // A wire status line (stream shape: reset without utilization) gets the
    // account pct injected, but its own fresher reset wins.
    let wire = StatusLine {
        five_hour_resets_at: Some(1_900_000_000),
        ..Default::default()
    };
    let state = store.apply_status_line("s1", wire).unwrap();
    let sl = state.status_line.unwrap();
    assert_eq!(sl.five_hour_pct, Some(42.0));
    assert_eq!(sl.five_hour_resets_at, Some(1_900_000_000));
    assert_eq!(sl.seven_day_pct, Some(61.0));
}

// The reading is for the *Claude* account — codex/opencode/pi sessions
// must never inherit it.
#[test]
fn account_usage_never_touches_other_providers() {
    let store = SessionStore::new();
    store.register_managed("c1", "/tmp", "codex");
    store.set_account_usage("", account_reading(42.0));
    assert!(store.get("c1").unwrap().status_line.is_none());

    let state = store
        .apply_status_line("c1", StatusLine::default())
        .unwrap();
    assert_eq!(state.status_line.unwrap().five_hour_pct, None);
}

// A reading past its freshness window (poller stopped or failing) must not
// keep overwriting live wire data. The window is the refresh cadence plus a
// live cadence of grace, so "past it" means past a whole idle cycle — an
// hour here, comfortably past any legitimate schedule.
#[test]
fn stale_account_usage_is_ignored() {
    let store = SessionStore::new();
    store.register_managed("s1", "/tmp", "claude");
    let mut old = account_reading(42.0);
    old.fetched_at = OffsetDateTime::now_utc() - time::Duration::hours(1);
    store
        .account_usage
        .readings
        .write()
        .unwrap()
        .insert(String::new(), old);

    let state = store
        .apply_status_line("s1", StatusLine::default())
        .unwrap();
    assert_eq!(state.status_line.unwrap().five_hour_pct, None);
}

/// THE REPRODUCTION of the intermittent Claude usage bar.
///
/// A stream session's `rate_limit_event` carries `resetsAt` without
/// `utilization`, so the percentage on its status line comes only from the
/// account reading, injected per-rebuild and never written back. With the
/// freshness ceiling shorter than the idle poll cadence, the FIRST rebuild
/// after a poll was patched and every rebuild after the ceiling was not —
/// and because `build_status_line` stamps a fresh `received_at` regardless,
/// that pct-less line was the newest thing the renderer had and it emptied
/// the meter. Both of these must carry a percentage.
#[test]
fn the_meter_survives_a_rebuild_a_whole_idle_cadence_after_the_poll() {
    let store = SessionStore::new();
    store.register_managed("s1", "/tmp", "claude");
    store.set_account_usage("", account_reading(8.0));

    // What the stream wire actually delivers: a reset time, no percentage.
    let wire = || StatusLine {
        five_hour_resets_at: Some(1_800_000_000),
        ..StatusLine::default()
    };

    let first = store.apply_status_line("s1", wire()).unwrap();
    assert_eq!(
        first.status_line.unwrap().five_hour_pct,
        Some(8.0),
        "the rebuild right after a poll was never the broken one",
    );

    // The poller's next idle attempt has not landed yet — the reading is
    // exactly one idle cadence old, which is the ordinary state of an idle
    // root a moment before its refresh, not a pathological one.
    {
        let mut guard = store.account_usage.readings.write().unwrap();
        let u = guard.get_mut("").unwrap();
        u.fetched_at = OffsetDateTime::now_utc()
            - time::Duration::seconds(crate::session::account_usage::IDLE_INTERVAL_SECS as i64);
    }

    let second = store.apply_status_line("s1", wire()).unwrap();
    assert_eq!(
        second.status_line.unwrap().five_hour_pct,
        Some(8.0),
        "a status line rebuilt before the next poll is due must still \
         carry the account's percentage — this is the blank meter",
    );
}

// Two logged-in accounts = two config roots = two independent readings.
// A reading for one root must patch ONLY that root's sessions — the old
// single global copy stamped the default account's gauges onto every
// session, overwriting a second account's own wire truth.
#[test]
fn account_usage_is_scoped_to_the_sessions_config_root() {
    let store = SessionStore::new();
    store.register_managed("def", "/tmp", "claude"); // no transcript → default root
    store.register_managed("work", "/tmp", "claude");
    store.states.get_mut("work").unwrap().transcript_path =
        Some("/home/u/.claude/accounts/work/projects/p/t.jsonl".into());
    assert_eq!(
        store.live_claude_config_roots(),
        vec![String::new(), "/home/u/.claude/accounts/work".to_string()],
    );

    // Default-account reading: patches the default session, not "work".
    store.set_account_usage("", account_reading(42.0));
    assert_eq!(
        store.get("def").unwrap().status_line.unwrap().five_hour_pct,
        Some(42.0),
    );
    assert!(store.get("work").unwrap().status_line.is_none());

    // The second account's own reading lands on its session with its own
    // numbers, leaving the default session's gauges alone.
    store.set_account_usage("/home/u/.claude/accounts/work", account_reading(7.0));
    assert_eq!(
        store
            .get("work")
            .unwrap()
            .status_line
            .unwrap()
            .five_hour_pct,
        Some(7.0),
    );
    assert_eq!(
        store.get("def").unwrap().status_line.unwrap().five_hour_pct,
        Some(42.0),
    );

    // A wire line from the "work" session is patched from ITS root's
    // reading, not the default's.
    let state = store
        .apply_status_line("work", StatusLine::default())
        .unwrap();
    assert_eq!(state.status_line.unwrap().five_hour_pct, Some(7.0));
}

// ── first message on the spawn payload ──────────────────────────────────
//
// The race this closes, measured rather than assumed: `register_managed`
// marks the row `Input` up front but attaches no PTY wrapper, and
// `register_managed_input` only runs deep inside the provider's driver task
// (claude_stream.rs registers it AFTER `Command::spawn`), which starts after
// the spawn handler has already answered 200. So a caller that spawns and
// then posts its prompt is talking to a session that cannot take one yet.
// The store refuses it; the `/message` route waits for the driver first
// (`driver_started`).
#[test]
fn a_message_posted_before_the_driver_is_up_is_refused() {
    let store = SessionStore::new();
    store.register_managed("m1", "/tmp", "claude");
    // Exactly the window a spawn-then-send caller sits in.
    assert_eq!(
        store.submit_message("m1", "do the thing".into()),
        MessageOutcome::NoWrapper,
        "a managed session with no driver yet must refuse, not silently accept"
    );
}

// …and the fix: the prompt rides the spawn payload, is queued before the
// 200, and the driver's own registration drains it. No window to race.
#[test]
fn queued_first_message_is_delivered_when_the_managed_driver_registers() {
    let store = SessionStore::new();
    store.register_managed("m1", "/tmp", "claude");
    assert!(store.queue_first_message("m1", "do the thing", None));

    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    store.register_managed_input("m1", tx);

    assert_eq!(rx.try_recv().ok().as_deref(), Some("do the thing"));
    // Once only — the queue was drained, not copied.
    assert!(rx.try_recv().is_err(), "the first message must not repeat");
}

// Queue order is delivery order: a first message plus anything that landed
// behind it arrives in the order it was queued, never reversed or merged.
#[test]
fn queued_first_messages_drain_in_order() {
    let store = SessionStore::new();
    store.register_managed("m1", "/tmp", "codex");
    store.queue_first_message("m1", "first", None);
    store.queue_first_message("m1", "second", None);

    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    store.register_managed_input("m1", tx);

    assert_eq!(rx.try_recv().ok().as_deref(), Some("first"));
    assert_eq!(rx.try_recv().ok().as_deref(), Some("second"));
}

// Blank is the same as absent, so an empty field never mints an empty turn
// (and the spawn route reports `first_message_queued: false` for it).
#[test]
fn a_blank_first_message_is_not_queued() {
    let store = SessionStore::new();
    store.register_managed("m1", "/tmp", "pi");
    assert!(!store.queue_first_message("m1", "   \n ", None));

    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    store.register_managed_input("m1", tx);
    assert!(rx.try_recv().is_err());
}

// A PTY row is born `Unknown`, so its first message rides the existing
// cold-start ladder instead: held until the session reaches `Input`.
#[test]
fn a_pty_first_message_waits_for_the_input_transition() {
    let store = SessionStore::new();
    store.register_spawn(
        "p1",
        "/tmp",
        WrapperHandle {
            tx: mpsc::unbounded_channel().0,
        },
    );
    assert!(store.queue_first_message("p1", "do the thing", None));
    // Not drained by a managed registration it has nothing to do with, and
    // not lost: it is still queued for the Input flush.
    assert_eq!(queued_texts(&store, "p1"), vec!["do the thing".to_string()]);
}

// A fast start: its `SessionStart` was here before the message was queued.
#[test]
fn a_pty_already_at_its_prompt_gets_its_first_message() {
    let store = SessionStore::new();
    let (h, mut rx) = handle_with_rx();
    store.register_spawn("p1", "/tmp", h);
    store.ingest(hook("SessionStart", "p1", "/tmp"));
    assert!(store.queue_first_message("p1", "do the thing", None));
    assert!(rx.try_recv().is_ok(), "nothing else would type it");
    assert!(queued_texts(&store, "p1").is_empty());
}

fn queued_texts(store: &SessionStore, session_id: &str) -> Vec<String> {
    let queued = store.take_pending_prompts(session_id);
    queued.into_iter().map(|(text, _)| text).collect()
}

#[test]
fn accepted_pty_model_control_survives_later_chat_at_queue_capacity() {
    let store = SessionStore::new();
    let (h, _rx) = handle_with_rx();
    store.register_spawn("p1", "/tmp", h); // Unknown: every send stays queued.

    for index in 0..(MAX_PENDING_MESSAGES - 1) {
        assert_eq!(
            store.submit_message("p1", format!("chat-{index}")),
            MessageOutcome::Queued
        );
    }
    assert_eq!(
        store.submit_pty_control_message("p1", "/model opus[1m]".into()),
        MessageOutcome::Queued,
        "the owner accepted the control into the last queue slot"
    );

    assert_eq!(
        store.submit_message("p1", "later-chat".into()),
        MessageOutcome::Queued
    );
    let queued = queued_texts(&store, "p1");
    assert_eq!(queued.len(), MAX_PENDING_MESSAGES);
    assert!(
        queued.iter().any(|text| text == "/model opus[1m]"),
        "later chat must not evict an already-accepted model control"
    );
    assert!(!queued.iter().any(|text| text == "chat-0"));
    assert_eq!(queued.last().map(String::as_str), Some("later-chat"));
}

#[test]
fn ordinary_model_shaped_chat_remains_evictable_at_queue_capacity() {
    let store = SessionStore::new();
    let (h, _rx) = handle_with_rx();
    store.register_spawn("p1", "/tmp", h); // Unknown: every send stays queued.

    for index in 0..MAX_PENDING_MESSAGES {
        assert_eq!(
            store.submit_message("p1", format!("/model fake chat {index}")),
            MessageOutcome::Queued,
        );
    }
    assert_eq!(
        store.submit_message("p1", "later-chat".into()),
        MessageOutcome::Queued,
    );

    let queued = queued_texts(&store, "p1");
    assert_eq!(queued.len(), MAX_PENDING_MESSAGES);
    assert_eq!(
        queued.first().map(String::as_str),
        Some("/model fake chat 1")
    );
    assert_eq!(queued.last().map(String::as_str), Some("later-chat"));
    assert!(
        !queued.iter().any(|text| text == "/model fake chat 0"),
        "ordinary chat provenance, not model-shaped content, controls eviction",
    );
}

#[test]
fn a_new_pty_model_control_reclaims_ordinary_capacity_but_not_protected_capacity() {
    let store = SessionStore::new();
    let (h, _rx) = handle_with_rx();
    store.register_spawn("p1", "/tmp", h);

    assert_eq!(
        store.submit_pty_control_message("p1", "/model sonnet".into()),
        MessageOutcome::Queued,
    );
    for index in 0..(MAX_PENDING_MESSAGES - 1) {
        assert_eq!(
            store.submit_message("p1", format!("chat-{index}")),
            MessageOutcome::Queued,
        );
    }
    assert_eq!(
        store.submit_pty_control_message("p1", "/model opus".into()),
        MessageOutcome::Queued,
        "a structural control can be guaranteed by evicting ordinary chat",
    );

    let queued = queued_texts(&store, "p1");
    assert_eq!(queued.len(), MAX_PENDING_MESSAGES);
    assert!(queued.iter().any(|text| text == "/model sonnet"));
    assert!(queued.iter().any(|text| text == "/model opus"));
    assert!(!queued.iter().any(|text| text == "chat-0"));
}

// terminate_managed drops the managed prompt channel so the adapter's driver
// loop (which selects on the receiver) sees the stream close and exits —
// the only external kill path for an adapter-driven session.
#[test]
fn terminate_managed_closes_the_prompt_channel() {
    let store = SessionStore::new();
    store.register_managed("m1", "/tmp", "codex");
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    store.register_managed_input("m1", tx);
    assert!(store.is_managed("m1"));

    assert!(
        store.terminate_managed("m1"),
        "should report the session existed"
    );
    assert!(!store.is_managed("m1"), "prompt channel is gone");
    // The driver's receiver now observes the closed channel (loop-break signal).
    assert!(
        rx.try_recv().is_err(),
        "recv resolves to closed, not a value"
    );
    // Terminating an unknown / already-gone session is a no-op, not a panic.
    assert!(!store.terminate_managed("m1"));
}

// terminate_managed must clean up every managed registration, including the
// yolo handle — leaking it kept the approval-policy flag alive past teardown.
#[test]
fn terminate_managed_cleans_up_the_yolo_handle() {
    let store = SessionStore::new();
    let _live = managed_with_yolo(&store, "m1", false);
    // The yolo flag is registered, so a live policy switch is accepted.
    assert_eq!(store.set_managed_permission_mode("m1", "yolo"), Ok("yolo"));

    assert!(store.terminate_managed("m1"));
    // Re-register just the prompt channel so `is_managed` is true again but
    // the yolo handle is NOT — isolating that terminate cleaned it up. With
    // the handle gone the switch reports the session frozen rather than
    // silently mutating a leaked handle.
    let (tx, _rx) = mpsc::unbounded_channel::<String>();
    store.register_managed_input("m1", tx);
    assert_eq!(
        store.set_managed_permission_mode("m1", "yolo"),
        Err(PermissionSwitchError::Managed),
        "yolo handle should be gone after terminate"
    );
}

// The serialized session carries the provider so clients don't guess: PTY
// sessions default to claude; managed sessions report their adapter.
#[test]
fn session_state_carries_provider() {
    let store = SessionStore::new();
    let managed = store.register_managed("m1", "/tmp", "opencode");
    assert_eq!(managed.provider, "opencode");
    // A brand-new (PTY-style) state defaults to claude, and survives a
    // serde round-trip via the default when the field is absent.
    let claude = SessionState::new("c1".to_string(), Some("/tmp".to_string()));
    assert_eq!(claude.provider, "claude");
    let json = crate::session::snapshot::SessionSnapshot::from_state(&claude, None).to_value();
    assert_eq!(json["provider"], "claude");
    let mut obj = json.as_object().unwrap().clone();
    obj.remove("provider");
    let restored: SessionState = serde_json::from_value(Value::Object(obj)).unwrap();
    assert_eq!(
        restored.provider, "claude",
        "absent field defaults to claude"
    );
}

// deregister_managed reclaims the hybrid Term view's byte resources (the bulk
// of a managed session's memory) rather than leaking them past session end.
#[test]
fn deregister_managed_releases_terminal_resources() {
    let store = SessionStore::new();
    store.register_managed("m2", "/tmp", "codex");
    store.attach_pty("m2", handle());
    assert!(store.wrapper("m2").is_some());
    assert!(store.subscribe_bytes("m2").is_some());

    let _ = store.deregister_managed("m2", 1);
    assert!(store.wrapper("m2").is_none(), "input wrapper released");
    assert!(
        store.subscribe_bytes("m2").is_none(),
        "byte broadcast released"
    );
    // The lightweight state row is kept (marked Stopped) for history.
    assert_eq!(store.get("m2").map(|s| s.mode), Some(SessionMode::Stopped));
}

// ── live permission-mode switch ──

use crate::session::permission_mode::{PermissionMode, PermissionSwitchError};
use std::sync::atomic::{AtomicU32, Ordering};

const SHIFT_TAB: &[u8] = b"\x1b[Z";

/// Bottom-row footer redraw for a mode marker: park the cursor on the last
/// default row (24), erase it, write the marker — what the classifier sees.
fn footer(marker: &str) -> Vec<u8> {
    format!("\x1b[24;1H\x1b[2K{marker}").into_bytes()
}

fn marker_for(mode: &str) -> &'static str {
    match mode {
        "acceptEdits" => "⏵⏵ accept edits on (shift+tab to cycle)",
        "plan" => "⏸ plan mode on (shift+tab to cycle)",
        "bypassPermissions" => "⏵⏵ bypass permissions on (shift+tab to cycle)",
        _ => "? for shortcuts",
    }
}

/// A fake Claude TUI: consumes wrapper input frames and, on each Shift+Tab,
/// advances through `cycle` and redraws the footer accordingly. Returns a
/// press counter the test can assert on.
fn fake_tui(
    store: &SessionStore,
    sid: &'static str,
    mut rx: mpsc::UnboundedReceiver<WrapperMessage>,
    cycle: &'static [&'static str],
) -> Arc<AtomicU32> {
    let presses = Arc::new(AtomicU32::new(0));
    let presses_out = presses.clone();
    let store = store.clone();
    tokio::spawn(async move {
        let mut idx = 0usize;
        while let Some(msg) = rx.recv().await {
            let WrapperMessage::Input { bytes } = msg else {
                continue;
            };
            let Ok(decoded) = B64.decode(bytes.as_bytes()) else {
                continue;
            };
            if decoded == SHIFT_TAB {
                presses.fetch_add(1, Ordering::SeqCst);
                idx = (idx + 1) % cycle.len();
                store
                    .record_output(sid, &footer(marker_for(cycle[idx])))
                    .await;
            }
        }
    });
    presses_out
}

#[tokio::test(start_paused = true)]
async fn mode_switch_cycles_to_target_and_stops() {
    let store = SessionStore::new();
    let (h, rx) = handle_with_rx();
    store.register_wrapper("s1", "/w", h); // synthetic SessionStart → Input
    store.record_output("s1", &footer("? for shortcuts")).await;
    let presses = fake_tui(&store, "s1", rx, &["default", "acceptEdits", "plan"]);

    let got = store.set_permission_mode("s1", PermissionMode::Plan).await;
    assert_eq!(got, Ok(PermissionMode::Plan));
    assert_eq!(
        presses.load(Ordering::SeqCst),
        2,
        "default → acceptEdits → plan"
    );
}

#[tokio::test(start_paused = true)]
async fn mode_switch_is_a_noop_when_already_on_target() {
    let store = SessionStore::new();
    let (h, mut rx) = handle_with_rx();
    store.register_wrapper("s1", "/w", h);
    store
        .record_output("s1", &footer(marker_for("acceptEdits")))
        .await;

    let got = store
        .set_permission_mode("s1", PermissionMode::AcceptEdits)
        .await;
    assert_eq!(got, Ok(PermissionMode::AcceptEdits));
    assert!(rx.try_recv().is_err(), "no keystrokes for a no-op switch");
}

#[tokio::test(start_paused = true)]
async fn mode_switch_reports_unavailable_after_a_full_cycle() {
    let store = SessionStore::new();
    let (h, rx) = handle_with_rx();
    store.register_wrapper("s1", "/w", h);
    store.record_output("s1", &footer("? for shortcuts")).await;
    // Bypass isn't in this session's cycle.
    let presses = fake_tui(&store, "s1", rx, &["default", "acceptEdits", "plan"]);

    let got = store
        .set_permission_mode("s1", PermissionMode::BypassPermissions)
        .await;
    assert_eq!(
        got,
        Err(PermissionSwitchError::Unavailable(PermissionMode::Default)),
        "full loop ends back at the starting mode"
    );
    assert_eq!(
        presses.load(Ordering::SeqCst),
        3,
        "one full cycle, then stop"
    );
}

#[tokio::test(start_paused = true)]
async fn mode_switch_gives_up_when_the_tui_ignores_the_keystroke() {
    let store = SessionStore::new();
    let (h, _rx) = handle_with_rx(); // nobody redraws the footer
    store.register_wrapper("s1", "/w", h);
    store.record_output("s1", &footer("? for shortcuts")).await;

    let got = store.set_permission_mode("s1", PermissionMode::Plan).await;
    assert_eq!(
        got,
        Err(PermissionSwitchError::Unverified(PermissionMode::Default))
    );
}

#[tokio::test(start_paused = true)]
async fn mode_switch_rejected_while_a_dialog_is_open() {
    let store = SessionStore::new();
    let (h, mut rx) = handle_with_rx();
    store.register_wrapper("s1", "/w", h);
    store.ingest(hook("PermissionRequest", "s1", "/w")); // Approval pause

    let got = store
        .set_permission_mode("s1", PermissionMode::AcceptEdits)
        .await;
    assert_eq!(got, Err(PermissionSwitchError::Busy(SessionMode::Approval)));
    assert!(rx.try_recv().is_err(), "no keystrokes near an open dialog");
}

#[tokio::test(start_paused = true)]
async fn mode_switch_rejected_for_managed_sessions() {
    let store = SessionStore::new();
    store.register_managed("m1", "/tmp", "codex");
    let (tx, _rx) = mpsc::unbounded_channel::<String>();
    store.register_managed_input("m1", tx);
    let got = store
        .set_permission_mode("m1", PermissionMode::AcceptEdits)
        .await;
    assert_eq!(got, Err(PermissionSwitchError::Managed));
}

// ── managed (codex) live approval-policy switch ──

fn managed_with_yolo(
    store: &SessionStore,
    sid: &str,
    spawned_yolo: bool,
) -> Arc<std::sync::atomic::AtomicBool> {
    store.register_managed(sid, "/tmp", "codex");
    let (tx, _rx) = mpsc::unbounded_channel::<String>();
    store.register_managed_input(sid, tx);
    let live = Arc::new(std::sync::atomic::AtomicBool::new(spawned_yolo));
    store.register_managed_yolo(sid, live.clone(), spawned_yolo);
    live
}

#[test]
fn managed_switch_ask_to_yolo_flips_the_adapter_flag() {
    let store = SessionStore::new();
    let live = managed_with_yolo(&store, "m1", false);
    assert_eq!(store.set_managed_permission_mode("m1", "yolo"), Ok("yolo"));
    assert!(live.load(Ordering::SeqCst), "adapter now auto-approves");
    // …and back: the provider wasn't spawned in bypass mode, so approvals
    // still flow and 'ask' is reachable live.
    assert_eq!(store.set_managed_permission_mode("m1", "ask"), Ok("ask"));
    assert!(!live.load(Ordering::SeqCst));
}

#[test]
fn managed_switch_to_ask_unavailable_when_spawned_yolo() {
    let store = SessionStore::new();
    let live = managed_with_yolo(&store, "m1", true);
    assert_eq!(
        store.set_managed_permission_mode("m1", "ask"),
        Err(PermissionSwitchError::ManagedUnavailable { current: "yolo" }),
        "a bypass-spawned provider never asks — flipping the flag would be a silent no-op"
    );
    assert!(live.load(Ordering::SeqCst), "flag untouched on refusal");
}

#[test]
fn managed_switch_without_registered_flag_reports_frozen() {
    // opencode/pi and the codex rollout fallback never register a live
    // flag — the switch must refuse rather than pretend.
    let store = SessionStore::new();
    store.register_managed("m1", "/tmp", "codex");
    let (tx, _rx) = mpsc::unbounded_channel::<String>();
    store.register_managed_input("m1", tx);
    assert_eq!(
        store.set_managed_permission_mode("m1", "yolo"),
        Err(PermissionSwitchError::Managed)
    );
}

// ── PTY EOF teardown ────────────────────────────────────────────────────
//
// A PTY reader hitting EOF used to call `drop_pending_spawn`, which removes
// the session's state row. For a session the user had actually used that
// meant the agent vanished from the desktop's Recent/History lists the
// moment it exited, instead of appearing as a stopped, resumable row — the
// post-terminate refetch burst simply got a list without it.

#[test]
fn a_used_session_stays_resumable_after_its_pty_exits() {
    let store = SessionStore::new();
    store.ingest(hook("SessionStart", "s1", "/work"));
    store.ingest(hook("UserPromptSubmit", "s1", "/work"));
    store.register_spawn("s1", "/work", handle());

    assert!(store.is_resumable("s1"), "a prompted session is resumable");
    store.release_spawn("s1", 1);

    let state = store.get("s1").expect("row survives PTY EOF");
    assert_eq!(state.mode, SessionMode::Stopped, "nothing drives it now");
    assert!(store.wrapper("s1").is_none(), "live plumbing is gone");
}

#[tokio::test]
async fn a_session_that_never_bound_is_dropped_whole() {
    let store = SessionStore::new();
    store.register_spawn("ghost", "/work", handle());
    assert!(
        store.is_resumable("ghost"),
        "nothing says where its CLI would have written: kept"
    );
    // No SessionStart, no prompt, and no transcript under the config root it
    // ran with: claude died before it ever came up.
    let root = crate::testtmp::dir().join(format!("ghost-root-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    store.set_config_root("ghost", &root.to_string_lossy());
    assert!(store.prove_unused("ghost").await);
    assert!(!store.is_resumable("ghost"));
    store.drop_pending_spawn("ghost", 1);
    assert!(store.get("ghost").is_none(), "nothing to resume, so no row");
}

#[test]
fn terminal_state_precedes_byte_stream_closure_for_both_teardowns() {
    for retain in [false, true] {
        let store = Arc::new(SessionStore::new());
        store.register_spawn("shell", "/work", handle());
        let generation = store.claim_generation("shell");
        // Hold the byte-sender map entry so teardown cannot pass its EOF
        // boundary. Canonical state must already be terminal at that point.
        let sender_guard = store.pty.bytes_tx.get("shell").unwrap();
        let mut bytes = sender_guard.subscribe();
        let owned = store.clone();
        let task = std::thread::spawn(move || {
            if retain {
                owned.release_spawn("shell", generation);
            } else {
                owned.drop_pending_spawn("shell", generation);
            }
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let transitioned = loop {
            if store
                .get("shell")
                .is_none_or(|row| row.mode == SessionMode::Stopped)
            {
                break true;
            }
            if std::time::Instant::now() >= deadline {
                break false;
            }
            std::thread::yield_now();
        };
        drop(sender_guard); // Always release before asserting, even on failure.
        task.join().unwrap();
        assert!(
            transitioned,
            "canonical state must change before releasing the byte sender (retain={retain})"
        );
        assert!(matches!(
            bytes.try_recv(),
            Err(broadcast::error::TryRecvError::Closed)
        ));
    }
}

#[test]
fn pending_spawn_removal_notifies_once_and_rejects_foreign_generation() {
    let store = SessionStore::new();
    let old = store.claim_generation("shell");
    store.register_spawn("shell", "/work", handle());
    let current = store.claim_generation("shell");
    let mut updates = store.subscribe();
    store.drop_pending_spawn("shell", old);
    assert!(store.get("shell").is_some());
    assert!(
        updates.try_recv().is_err(),
        "stale teardown emits no removal"
    );
    store.drop_pending_spawn("shell", current);
    assert!(store.get("shell").is_none());
    let removed = updates.try_recv().expect("authoritative removal update");
    assert_eq!(removed.session_id, "shell");
    assert_eq!(removed.event, "SessionRemoved");
    assert_eq!(removed.state.mode, SessionMode::Stopped);
    store.drop_pending_spawn("shell", current);
    assert!(
        updates.try_recv().is_err(),
        "duplicate teardown emits no update"
    );
}

#[test]
fn a_tool_using_session_is_resumable_even_without_a_prompt() {
    let store = SessionStore::new();
    store.ingest(hook("SessionStart", "s1", "/work"));
    store.ingest(hook("PreToolUse", "s1", "/work"));
    assert!(
        store.is_resumable("s1"),
        "tool_calls guards a used session whose prompt events were dropped"
    );
}

#[test]
fn a_managed_provider_session_is_always_resumable() {
    let store = SessionStore::new();
    store.register_managed("s1", "/work", "codex");
    // Codex/opencode/pi drive state from native events, so the hook-derived
    // prompt/tool counters mean nothing for them and must not gate this.
    assert!(store.is_resumable("s1"));
}

#[test]
fn releasing_a_spawn_leaves_a_newer_spawn_in_the_same_cwd_alone() {
    let store = SessionStore::new();
    store.ingest(hook("SessionStart", "old", "/work"));
    store.ingest(hook("UserPromptSubmit", "old", "/work"));
    store.register_spawn("old", "/work", handle());
    // A replacement claims the cwd while the old child is still winding down.
    store.register_spawn("new", "/work", handle());

    store.release_spawn("old", 1);
    assert!(
        store.wrapper("new").is_some(),
        "the newer spawn keeps its plumbing"
    );
}

// ── spawn generations ───────────────────────────────────────────────────
//
// A restart reuses the session id on purpose: the desktop, the TUI and the
// brain all close a session and immediately respawn with `resume` pinned to
// the same id. Every close path is fire-and-forget — `terminate_managed`
// only drops the input sender and `POST /signal` only sends SIGTERM — so the
// old life's teardown routinely lands *after* its successor has registered.
// Without a generation token that teardown reaches straight past its own
// lifetime and dismantles the running one.

#[test]
fn generations_are_monotonic_per_session_and_independent_across_them() {
    let store = SessionStore::new();
    assert_eq!(store.claim_generation("s1"), 1);
    assert_eq!(store.claim_generation("s1"), 2);
    assert_eq!(store.claim_generation("s2"), 1, "ids count separately");

    assert!(store.owns_generation("s1", 2));
    assert!(
        !store.owns_generation("s1", 1),
        "the old life lost the slot"
    );
    // An unclaimed id answers true: there is no successor to protect, and
    // defaulting the other way would skip teardown and leak the plumbing.
    assert!(store.owns_generation("never-spawned", 1));
}

/// The managed restart, end to end: terminate, respawn on the same id, then
/// let the previous driver's tail finally run. It must not touch the
/// successor.
#[test]
fn a_stale_managed_driver_exit_leaves_its_successor_running() {
    let store = SessionStore::new();

    // First life.
    store.register_managed("m1", "/repo", "codex");
    let gen1 = store.claim_generation("m1");
    let (tx1, _rx1) = mpsc::unbounded_channel::<String>();
    store.register_managed_input("m1", tx1);

    // Restart: the desktop terminates and immediately respawns the same id.
    assert!(store.terminate_managed("m1"));
    store.register_managed("m1", "/repo", "codex");
    let gen2 = store.claim_generation("m1");
    let (tx2, mut rx2) = mpsc::unbounded_channel::<String>();
    store.register_managed_input("m1", tx2);
    assert_ne!(gen1, gen2);

    // Only now does the first driver's process finish winding down and its
    // tail call deregister.
    let _ = store.deregister_managed("m1", gen1);

    assert!(
        store.is_managed("m1"),
        "the successor's input channel must survive"
    );
    assert_eq!(
        store.get("m1").map(|s| s.mode),
        Some(SessionMode::Input),
        "the successor must not be marked Stopped while it is running"
    );
    // ...and the channel that survived is genuinely the successor's.
    assert!(matches!(
        store.submit_message("m1", "ping".into()),
        MessageOutcome::Sent | MessageOutcome::Queued
    ));
    assert_eq!(rx2.try_recv().ok().as_deref(), Some("ping"));
}

/// The owning generation still tears itself down — the guard must not turn
/// a normal exit into a leak.
#[test]
fn the_current_generation_still_deregisters_itself() {
    let store = SessionStore::new();
    store.register_managed("m1", "/repo", "codex");
    let generation = store.claim_generation("m1");
    let (tx, _rx) = mpsc::unbounded_channel::<String>();
    store.register_managed_input("m1", tx);

    let _ = store.deregister_managed("m1", generation);

    assert!(!store.is_managed("m1"), "its own channels are released");
    assert_eq!(store.get("m1").map(|s| s.mode), Some(SessionMode::Stopped));
}

#[test]
fn generation_transaction_excludes_supersession_after_check() {
    let store = SessionStore::new();
    let first = store.claim_generation_with("race", |g| {
        store.register_managed("race", "/old", "codex");
        g
    });
    let mut events = store.subscribe();
    let (checked_tx, checked_rx) = std::sync::mpsc::channel();
    let (attempt_tx, attempt_rx) = std::sync::mpsc::channel();
    let old = store.clone();
    let thread = std::thread::spawn(move || {
        old.with_generation("race", first, || {
            // Ownership has passed. The successor now attempts to claim
            // before the old channel is installed, the formerly open gap.
            checked_tx.send(()).unwrap();
            attempt_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            let (tx, _rx) = mpsc::unbounded_channel();
            old.register_managed_input("race", tx);
        })
        .unwrap();
    });
    checked_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    assert!(matches!(
        store.generations.try_get_mut("race"),
        dashmap::try_result::TryResult::Locked
    ));
    attempt_tx.send(()).unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let second = store.claim_generation_with("race", |g| {
        store.register_managed("race", "/new", "codex");
        store.register_managed_input("race", tx);
        g
    });
    thread.join().unwrap();
    assert!(!store.deregister_managed("race", first));
    store.submit_message("race", "new".into());
    assert_eq!(rx.try_recv().unwrap(), "new");
    assert_eq!(store.get("race").unwrap().mode, SessionMode::Input);
    while let Ok(event) = events.try_recv() {
        assert_ne!(event.event, "SessionEnd");
    }
    assert!(store.deregister_managed("race", second));
    assert!(!store.deregister_managed("race", second));
    assert_eq!(events.try_recv().unwrap().event, "SessionEnd");
    assert!(events.try_recv().is_err());
}

#[test]
fn generation_publication_excludes_old_teardown() {
    let store = SessionStore::new();
    let first = store.claim_generation("race");
    store.register_managed("race", "/old", "codex");
    let mut events = store.subscribe();
    let (published_tx, published_rx) = std::sync::mpsc::channel();
    let (attempt_tx, attempt_rx) = std::sync::mpsc::channel();
    let new = store.clone();
    let thread = std::thread::spawn(move || {
        new.claim_generation_with("race", |_| {
            new.register_managed("race", "/new", "codex");
            published_tx.send(()).unwrap();
            attempt_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
        });
    });
    published_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    // Successor row exists, but old teardown cannot even acquire its guard.
    assert!(matches!(
        store.generations.try_get_mut("race"),
        dashmap::try_result::TryResult::Locked
    ));
    attempt_tx.send(()).unwrap();
    assert!(!store.deregister_managed("race", first));
    thread.join().unwrap();
    assert_eq!(store.get("race").unwrap().mode, SessionMode::Input);
    while let Ok(event) = events.try_recv() {
        assert_ne!(event.event, "SessionEnd");
    }
}

#[test]
fn generation_teardown_keeps_conversation_removal_inside_transaction() {
    let store = SessionStore::new();
    let conv = crate::session::ConversationStore::new();
    store.register_managed("race", "/old", "codex");
    let first = store.claim_generation("race");
    let (ended_tx, ended_rx) = std::sync::mpsc::channel();
    let (attempt_tx, attempt_rx) = std::sync::mpsc::channel();
    let old = store.clone();
    let old_conv = conv.clone();
    let thread = std::thread::spawn(move || {
        assert!(old.deregister_managed_with("race", first, || {
            ended_tx.send(()).unwrap();
            attempt_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            old_conv.forget("race");
        }));
    });
    ended_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    assert!(matches!(
        store.generations.try_get_mut("race"),
        dashmap::try_result::TryResult::Locked
    ));
    attempt_tx.send(()).unwrap();
    store.claim_generation_with("race", |_| {
        store.register_managed("race", "/new", "codex");
        conv.push(
            "race",
            vec![
                crate::session::conversation::ConversationItem::AssistantText {
                    text: "successor".into(),
                    message_id: None,
                    timestamp: None,
                    error: None,
                },
            ],
        );
    });
    thread.join().unwrap();
    assert_eq!(conv.snapshot("race").unwrap().1.len(), 1);
}

#[tokio::test]
async fn generation_output_rechecks_after_waiting_for_buffer() {
    let store = SessionStore::new();
    store.register_managed("race", "/old", "codex");
    let first = store.claim_generation("race");
    let buffer = store.pty.buffers.get("race").unwrap().clone();
    let held = buffer.lock().await;
    let mut output = Box::pin(store.record_output_owned("race", b"stale", first));
    assert!(futures_util::poll!(&mut output).is_pending());
    store.claim_generation_with("race", |_| {
        store.register_managed("race", "/new", "codex");
    });
    drop(held);
    output.await;
    assert!(store.output_snapshot("race").await.unwrap().is_empty());
}

#[test]
fn managed_generation_publishes_end_once_and_never_for_successor() {
    let store = SessionStore::new();
    store.register_managed("once", "/fixture", "codex");
    let first = store.claim_generation("once");
    let mut events = store.subscribe();
    assert!(store.deregister_managed("once", first));
    assert!(!store.deregister_managed("once", first));
    assert_eq!(events.try_recv().unwrap().event, "SessionEnd");
    assert!(events.try_recv().is_err());

    store.register_managed("once", "/fixture", "codex");
    let second = store.claim_generation("once");
    while events.try_recv().is_ok() {}
    assert!(!store.deregister_managed("once", first));
    assert!(events.try_recv().is_err());
    assert_eq!(store.get("once").unwrap().mode, SessionMode::Input);
    assert!(store.deregister_managed("once", second));
    assert_eq!(events.try_recv().unwrap().event, "SessionEnd");
    assert!(events.try_recv().is_err());
}

/// The PTY twin of the same race. `reap_pty` used to remove whatever handle
/// sat under the id and SIGKILL it — so an old reader reaching EOF after the
/// restart killed the freshly spawned child.
#[tokio::test]
async fn a_stale_pty_reader_does_not_reap_the_successors_handle() {
    let store = SessionStore::new();
    let first = fake_pty_handle();
    let second = fake_pty_handle();

    store.register_pty("s1", first.clone());
    store.register_pty("s1", second.clone()); // the restart replaces it

    // The first reader hits EOF late and reaps with the handle it owns.
    store.reap_pty_owned("s1", &first);

    let live = store
        .pty_handle("s1")
        .expect("successor's PTY still registered");
    assert!(
        Arc::ptr_eq(&live, &second),
        "the successor's handle must still be the registered one"
    );
}

#[tokio::test]
async fn the_owning_pty_reader_still_clears_its_handle() {
    let store = SessionStore::new();
    let only = fake_pty_handle();
    store.register_pty("s1", only.clone());

    store.reap_pty_owned("s1", &only);

    assert!(
        store.pty_handle("s1").is_none(),
        "its own handle is cleared, so the map does not leak"
    );
}

/// A stale reader must not release the successor's plumbing or flip its row
/// to Stopped (`release_spawn` runs right after `reap_pty` in the reader).
#[test]
fn a_stale_reader_does_not_release_the_successors_plumbing() {
    let store = SessionStore::new();
    store.register_spawn("s1", "/repo", handle());
    let gen1 = store.claim_generation("s1");
    store.ingest(hook("SessionStart", "s1", "/repo"));

    // Restart on the same id.
    store.register_spawn("s1", "/repo", handle());
    let gen2 = store.claim_generation("s1");
    assert_ne!(gen1, gen2);

    store.release_spawn("s1", gen1);

    assert!(
        store.wrapper("s1").is_some(),
        "the successor keeps its input wrapper"
    );
    assert_ne!(
        store.get("s1").map(|s| s.mode),
        Some(SessionMode::Stopped),
        "the successor must not be tombstoned by the old life"
    );
}

/// The teardown reports whether it ran, so the caller can gate everything
/// else it was about to drop on the same ownership check. The conversation
/// is the one that matters: a driver-fed provider has no transcript to
/// rebuild from, so a superseded exit erased the successor's history for
/// good.
#[test]
fn a_superseded_deregister_reports_that_it_did_nothing() {
    let store = SessionStore::new();
    store.register_managed("m1", "/repo", "codex");
    let gen1 = store.claim_generation("m1");
    let (tx1, _rx1) = mpsc::unbounded_channel::<String>();
    store.register_managed_input("m1", tx1);

    // Restart on the same id.
    assert!(store.terminate_managed("m1"));
    store.register_managed("m1", "/repo", "codex");
    let gen2 = store.claim_generation("m1");
    let (tx2, _rx2) = mpsc::unbounded_channel::<String>();
    store.register_managed_input("m1", tx2);

    assert!(
        !store.deregister_managed("m1", gen1),
        "the old life must report that it tore nothing down"
    );
    assert!(
        store.deregister_managed("m1", gen2),
        "and the owning life must report that it did"
    );
}

// --- idle shutdown -----------------------------------------------------

fn idle_codex(store: &SessionStore, id: &str) -> mpsc::UnboundedReceiver<String> {
    store.register_managed(id, "/repo", "codex");
    let (tx, rx) = mpsc::unbounded_channel::<String>();
    store.register_managed_input(id, tx);
    rx
}

/// A quiet session past the threshold loses its provider, not its row:
/// the input closes (the driver's signal to wind down), the end it then
/// publishes says `idle`, and the next life clears the reason.
#[tokio::test(start_paused = true)]
async fn idle_shutdown_stops_a_quiet_session_and_marks_it_idle() {
    let store = SessionStore::new();
    let mut rx = idle_codex(&store, "m1");
    let gen = store.claim_generation("m1");
    let mut updates = store.subscribe();

    let after = std::time::Duration::from_secs(30 * 60);
    assert!(store.stop_idle_sessions(after).is_empty(), "not due yet");
    tokio::time::advance(after).await;
    assert_eq!(store.stop_idle_sessions(after), vec!["m1".to_string()]);
    assert!(rx.recv().await.is_none(), "the driver's input is closed");
    assert!(!store.is_managed("m1"));

    // The driver's own teardown publishes the end, carrying the reason.
    assert!(store.deregister_managed("m1", gen));
    let end = loop {
        let update = updates.recv().await.unwrap();
        if update.event == "SessionEnd" {
            break update;
        }
    };
    assert_eq!(end.state.mode, SessionMode::Stopped);
    assert_eq!(end.state.stop_reason.as_deref(), Some("idle"));
    assert_eq!(
        crate::session::snapshot::SessionSnapshot::from_state(&end.state, None).to_value()
            ["stop_reason"],
        "idle"
    );
    assert!(store
        .stop_idle_sessions(std::time::Duration::ZERO)
        .is_empty());

    // Resume: a new life is not an idle-stopped one.
    store.register_managed("m1", "/repo", "codex");
    assert_eq!(store.get("m1").unwrap().stop_reason, None);
}

/// A message restarts the clock, and a real transition does too; a
/// repeated liveness write does not.
#[tokio::test(start_paused = true)]
async fn activity_restarts_the_idle_clock() {
    let store = SessionStore::new();
    let mut rx = idle_codex(&store, "m1");
    let after = std::time::Duration::from_secs(600);

    tokio::time::advance(after).await;
    assert_eq!(
        store.submit_message("m1", "hi".into()),
        MessageOutcome::Sent
    );
    assert_eq!(rx.recv().await.as_deref(), Some("hi"));
    assert!(
        store.stop_idle_sessions(after).is_empty(),
        "the send restarted it"
    );

    tokio::time::advance(after).await;
    store.set_managed_mode("m1", SessionMode::Responding, PendingWrite::Keep);
    store.set_managed_mode("m1", SessionMode::Input, PendingWrite::Keep);
    assert!(
        store.stop_idle_sessions(after).is_empty(),
        "the turn restarted it"
    );

    tokio::time::advance(after / 2).await;
    store.set_managed_mode("m1", SessionMode::Input, PendingWrite::Keep);
    tokio::time::advance(after / 2).await;
    assert_eq!(
        store.stop_idle_sessions(after),
        vec!["m1".to_string()],
        "a repeated Input write is not activity"
    );
}

/// Anything outstanding keeps the process: a turn, a card, background
/// work the user expects to keep running, an attached terminal, and every
/// provider but native Claude stream and Codex.
#[tokio::test(start_paused = true)]
async fn idle_shutdown_never_stops_a_session_with_something_outstanding() {
    let store = SessionStore::new();
    let _busy = idle_codex(&store, "busy");
    store.set_managed_mode("busy", SessionMode::Responding, PendingWrite::Keep);
    let _bg = idle_codex(&store, "bg");
    store.set_background_tasks("bg", 1);
    let _term = idle_codex(&store, "term");
    store.attach_pty("term", handle());
    store.register_managed("pty-claude", "/repo", "claude");
    let (tx, _claude_rx) = mpsc::unbounded_channel::<String>();
    store.register_managed_input("pty-claude", tx);
    store.register_managed("oc", "/repo", "opencode");
    let (tx, _oc_rx) = mpsc::unbounded_channel::<String>();
    store.register_managed_input("oc", tx);
    // A Claude STREAM session at its prompt is eligible.
    store.register_managed("stream", "/repo", "claude");
    store.set_transport("stream", Transport::Stream);
    let (tx, _stream_rx) = mpsc::unbounded_channel::<String>();
    store.register_managed_input("stream", tx);

    tokio::time::advance(std::time::Duration::from_secs(3600)).await;
    let stopped = store.stop_idle_sessions(std::time::Duration::from_secs(60));
    assert_eq!(stopped, vec!["stream".to_string()]);
    for id in ["busy", "bg", "term", "pty-claude", "oc"] {
        assert!(store.is_managed(id), "{id} must keep its process");
    }
}

/// Managed teardown releases every per-id map a PTY teardown does, so
/// spawn/stop churn (idle shutdowns included) leaves nothing behind and a
/// resume of the same id starts clean.
#[test]
fn managed_teardown_leaves_no_per_session_plumbing() {
    let store = SessionStore::new();
    let _rx = idle_codex(&store, "m1");
    let gen = store.claim_generation("m1");
    store.attach_pty("m1", handle());
    store.note_term_size("m1", 80, 24);
    assert!(store.deregister_managed("m1", gen));
    assert!(!store.pty.term_sizes.contains_key("m1"));
    assert!(!store.managed_activity.contains_key("m1"));
    assert!(!store.pty.wrappers.contains_key("m1"));
    assert!(!store.pty.buffers.contains_key("m1"));
    assert!(!store.pending_messages.contains_key("m1"));
}

/// The ghost sweep is the belt for every teardown escape hatch: a row with
/// no live plumbing and no recent state change is a live-looking lie for a
/// process that is gone (observed: a PTY that died at the folder-trust
/// dialog sat in `unknown` for hours). Zero max_idle in these tests makes
/// "stale" immediate — production passes 15 minutes.
#[test]
fn sweep_stops_unplumbed_rows_but_spares_live_ones() {
    let store = SessionStore::new();

    // Ghost: a row born from a hook (or an escaped teardown) — no plumbing.
    store.ingest(hook("SessionStart", "ghost", "/repo"));
    // Live managed session: driver input registered.
    store.register_managed("managed", "/repo", "claude");
    let (tx, _rx) = mpsc::unbounded_channel::<String>();
    store.register_managed_input("managed", tx);
    // Live PTY session: wrapper registered.
    store.ingest(hook("SessionStart", "pty", "/repo"));
    store.register_spawn("pty", "/repo", handle());

    let swept = store.sweep_ghost_sessions(time::Duration::ZERO);
    assert_eq!(swept, vec!["ghost".to_string()]);
    assert_eq!(store.get("ghost").unwrap().mode, SessionMode::Stopped);
    assert_ne!(store.get("managed").unwrap().mode, SessionMode::Stopped);
    assert_ne!(store.get("pty").unwrap().mode, SessionMode::Stopped);

    // Already-stopped rows are never re-swept (no broadcast churn).
    assert!(store.sweep_ghost_sessions(time::Duration::ZERO).is_empty());

    // A swept false positive self-heals: the next hook event revives it.
    store.ingest(hook("UserPromptSubmit", "ghost", "/repo"));
    assert_eq!(store.get("ghost").unwrap().mode, SessionMode::Responding);
}

/// `background_tasks` is the wire-visible ambient-work count. It must
/// never survive the session's end — a stopped row badged "working in
/// background" is the same lie the mode used to tell.
#[test]
fn background_tasks_count_updates_and_clears_on_teardown() {
    let store = SessionStore::new();
    store.register_managed("m1", "/repo", "claude");
    let gen = store.claim_generation("m1");

    store.set_background_tasks("m1", 2);
    assert_eq!(store.get("m1").unwrap().background_tasks, 2);
    // Unknown ids are a no-op, not a panic.
    store.set_background_tasks("nope", 3);

    assert!(store.deregister_managed("m1", gen));
    let row = store.get("m1").unwrap();
    assert_eq!(row.mode, SessionMode::Stopped);
    assert_eq!(row.background_tasks, 0);
}

#[test]
fn subagent_updates_upsert_rows_and_drive_background_count() {
    let store = SessionStore::new();
    store.register_managed("m1", "/repo", "codex");

    store.apply_subagent_update(
        "m1",
        SubagentUpdate {
            id: "child-1".into(),
            agent_type: Some("codex".into()),
            status: SubagentStatus::Running,
            description: Some("inspect".into()),
            tool_use_id: Some("call-1".into()),
            model: Some("gpt-5.5-codex".into()),
            last_tool_name: Some("spawnAgent".into()),
            last_tool_summary: None,
        },
    );
    let row = store.get("m1").unwrap();
    assert_eq!(row.subagents.len(), 1);
    assert_eq!(row.subagents[0].id, "child-1");
    assert_eq!(row.subagents[0].status, SubagentStatus::Running);
    assert_eq!(row.background_tasks, 1);

    store.apply_subagent_update(
        "m1",
        SubagentUpdate {
            id: "child-1".into(),
            agent_type: None,
            status: SubagentStatus::Complete,
            description: None,
            tool_use_id: None,
            model: None,
            last_tool_name: Some("wait".into()),
            last_tool_summary: Some("done".into()),
        },
    );
    let row = store.get("m1").unwrap();
    assert_eq!(row.subagents.len(), 1);
    assert_eq!(row.subagents[0].status, SubagentStatus::Complete);
    assert_eq!(row.subagents[0].description.as_deref(), Some("inspect"));
    assert_eq!(
        row.subagents[0].model.as_deref(),
        Some("gpt-5.5-codex"),
        "a partial completion update must not erase the known child model"
    );
    assert_eq!(row.subagents[0].last_tool_summary.as_deref(), Some("done"));
    assert!(row.subagents[0].completed_at.is_some());
    assert_eq!(row.background_tasks, 0);
}

/// The false-ACTIVE half of the subagent flap, reproduced from a live
/// specimen: a codex row sat at `mode: input` with one `Running` subagent
/// and `background_tasks: 1` for ten minutes across four further user
/// turns, long after the agent itself had said the subagent was done — its
/// completion frame simply never arrived. Nothing closed the row, so the
/// parent read as working forever and its working→idle edge (the "worker
/// finished" wake) never fired.
///
/// An engine before the session a task runs in was known listed the call too.
#[test]
fn a_subagent_listed_by_its_call_gives_way_to_the_subagent() {
    let store = SessionStore::new();
    store.register_managed("m1", "/repo", "opencode");
    let row = |id: &str, call: Option<&str>| SubagentUpdate {
        id: id.into(),
        agent_type: Some("general".into()),
        status: SubagentStatus::Running,
        description: None,
        tool_use_id: call.map(str::to_owned),
        model: None,
        last_tool_name: None,
        last_tool_summary: None,
    };
    store.apply_subagent_update("m1", row("prt_1", Some("prt_1")));
    store.apply_subagent_update("m1", row("prt_2", Some("prt_2")));
    store.apply_subagent_update("m1", row("ses_1", Some("prt_1")));
    let listed = store.get("m1").unwrap().subagents;
    let ids: Vec<&str> = listed.iter().map(|sub| sub.id.as_str()).collect();
    assert_eq!(ids, ["prt_2", "ses_1"]);
}

/// The parent's own turn ending is the reconciliation point: a subagent row
/// is scoped to the tool call that spawned it, and a tool call cannot
/// outlive its turn.
#[test]
fn a_finished_child_cannot_hold_the_parent_active_past_its_turn() {
    let store = SessionStore::new();
    store.register_managed("m1", "/repo", "codex");
    let running = |id: &str| SubagentUpdate {
        id: id.into(),
        agent_type: Some("codex".into()),
        status: SubagentStatus::Running,
        description: Some("read-only check".into()),
        tool_use_id: Some("call-1".into()),
        model: None,
        last_tool_name: Some("spawnAgent".into()),
        last_tool_summary: None,
    };

    store.apply_subagent_update("m1", running("child-1"));
    store.set_managed_mode("m1", SessionMode::Responding, PendingWrite::Keep);
    assert_eq!(
        store.get("m1").unwrap().background_tasks,
        1,
        "mid-turn the child is genuinely live"
    );

    // Turn ends. The completion frame for child-1 never came.
    store.set_managed_mode("m1", SessionMode::Input, PendingWrite::Keep);
    let row = store.get("m1").unwrap();
    assert_eq!(row.mode, SessionMode::Input);
    assert_eq!(
        row.subagents[0].status,
        SubagentStatus::Complete,
        "a child still running once the parent's turn is over is stale"
    );
    assert!(row.subagents[0].completed_at.is_some());
    assert_eq!(
        row.background_tasks, 0,
        "a dead child must not hold the parent active"
    );

    // Closing is the self-healing direction: if the provider really does
    // have more to say about that agent, its next update re-opens the row.
    store.apply_subagent_update("m1", running("child-1"));
    let row = store.get("m1").unwrap();
    assert_eq!(row.subagents[0].status, SubagentStatus::Running);
    assert!(row.subagents[0].completed_at.is_none());
    assert_eq!(row.background_tasks, 1);
}

/// The reconciliation is scoped to providers that publish subagent rows.
/// A Claude stream session's `background_tasks` counts background SHELLS
/// it never has rows for, and zeroing that at every turn end would badge a
/// live `npm run dev` as gone.
#[test]
fn turn_end_leaves_a_row_less_sessions_background_count_alone() {
    let store = SessionStore::new();
    store.register_managed("m1", "/repo", "claude");
    store.set_background_tasks("m1", 2);

    store.set_managed_mode("m1", SessionMode::Input, PendingWrite::Keep);
    let row = store.get("m1").unwrap();
    assert!(row.subagents.is_empty());
    assert_eq!(row.background_tasks, 2);
}

/// A parked approval refuses the mode write, so the turn is NOT over and
/// nothing may be reconciled — the session is blocked on the user with its
/// child still genuinely running.
#[test]
fn a_refused_turn_end_reconciles_nothing() {
    let store = SessionStore::new();
    store.register_managed("m1", "/repo", "codex");
    store.apply_subagent_update(
        "m1",
        SubagentUpdate {
            id: "child-1".into(),
            agent_type: Some("codex".into()),
            status: SubagentStatus::Running,
            description: None,
            tool_use_id: None,
            model: None,
            last_tool_name: None,
            last_tool_summary: None,
        },
    );
    store.set_managed_mode(
        "m1",
        SessionMode::Approval,
        PendingWrite::Park(PendingOwner::Primary, approval("Bash")),
    );

    store.set_managed_mode("m1", SessionMode::Input, PendingWrite::Keep);
    let row = store.get("m1").unwrap();
    assert_eq!(row.mode, SessionMode::Approval, "the block still stands");
    assert_eq!(row.subagents[0].status, SubagentStatus::Running);
    assert_eq!(row.background_tasks, 1);
}

fn approval(tool: &str) -> Pending {
    Pending::Approval {
        tool: Some(tool.into()),
        summary: Some("outside allowed working directories".into()),
        raw: serde_json::json!({ "tool_name": tool }),
    }
}

/// The funnel's whole point. A `Keep` write is liveness/enrichment — a busy
/// ping, a message written to stdin, a background-task count changing —
/// and it knows nothing about whether the user is still blocking the
/// agent. While a request is parked it must change NOTHING: not the
/// pending card (dropping it strands the session, because the parked
/// request lives only inside the driver and nothing outside can rebuild
/// it), and not the mode either (reporting `responding` for a session
/// that is actually waiting on a human is the "lying state" half of the
/// same bug).
///
/// Before this guard lived in the store, every caller re-derived it by
/// hand and four of them forgot.
#[test]
fn a_keep_write_changes_nothing_while_a_request_is_parked() {
    for (parked_mode, parked) in [
        (SessionMode::Approval, approval("Read")),
        (
            SessionMode::Question,
            Pending::Question {
                questions: vec![],
                raw: serde_json::Value::Null,
            },
        ),
    ] {
        let store = SessionStore::new();
        store.register_managed("s-keep", "/w", "claude");
        store.set_managed_mode(
            "s-keep",
            parked_mode,
            PendingWrite::Park(PendingOwner::Primary, parked),
        );
        let mut rx = store.subscribe();

        let returned = store
            .set_managed_mode("s-keep", SessionMode::Responding, PendingWrite::Keep)
            .expect("registered session");

        assert_eq!(
            returned.mode, parked_mode,
            "the returned state must be what the store HOLDS, not what was asked for — \
             a driver mirrors its `cur_mode` from it"
        );
        let row = store.get("s-keep").expect("session state");
        assert_eq!(row.mode, parked_mode, "mode must not be demoted");
        assert!(
            row.pending().is_some(),
            "the pending card must survive a liveness write"
        );
        assert!(
            rx.try_recv().is_err(),
            "a suppressed write has nothing to announce — it must not broadcast"
        );
    }
}

/// The other half: with nothing parked, a `Keep` write is an ordinary
/// liveness update and applies normally. Without this the composer would
/// look dead after a nudge.
#[test]
fn a_keep_write_applies_when_nothing_is_parked() {
    let store = SessionStore::new();
    store.register_managed("s-live", "/w", "claude");
    store.set_managed_mode(
        "s-live",
        SessionMode::Input,
        PendingWrite::Resolve(PendingOwner::Primary),
    );

    let returned = store
        .set_managed_mode("s-live", SessionMode::Responding, PendingWrite::Keep)
        .expect("registered session");

    assert_eq!(returned.mode, SessionMode::Responding);
    assert_eq!(
        store.get("s-live").expect("session state").mode,
        SessionMode::Responding
    );
}

/// `Resolve` is the owner saying the block is over (the user answered, or a
/// genuine turn boundary arrived). It clears the slot even from a parked
/// state — otherwise an answered approval would leave a phantom card.
#[test]
fn a_resolve_write_clears_a_parked_request() {
    let store = SessionStore::new();
    store.register_managed("s-resolve", "/w", "claude");
    store.set_managed_mode(
        "s-resolve",
        SessionMode::Approval,
        PendingWrite::Park(PendingOwner::Primary, approval("Bash")),
    );

    store.set_managed_mode(
        "s-resolve",
        SessionMode::Responding,
        PendingWrite::Resolve(PendingOwner::Primary),
    );

    let row = store.get("s-resolve").expect("session state");
    assert_eq!(row.mode, SessionMode::Responding);
    assert!(row.pending().is_none());
}

/// `Park` replaces the card even when the mode is unchanged — a second
/// parked request taking over the single slot from the one just answered.
#[test]
fn a_park_write_replaces_the_card_it_finds() {
    let store = SessionStore::new();
    store.register_managed("s-park", "/w", "claude");
    store.set_managed_mode(
        "s-park",
        SessionMode::Approval,
        PendingWrite::Park(PendingOwner::Primary, approval("Read")),
    );
    store.set_managed_mode(
        "s-park",
        SessionMode::Approval,
        PendingWrite::Park(PendingOwner::Primary, approval("Bash")),
    );

    let row = store.get("s-park").expect("session state");
    match row.pending() {
        Some(Pending::Approval { tool, .. }) => assert_eq!(tool.as_deref(), Some("Bash")),
        other => panic!("expected the newer approval card, got {other:?}"),
    }
}

fn question(text: &str) -> Pending {
    Pending::Question {
        questions: serde_json::from_value(serde_json::json!([
            { "question": text, "options": [{ "label": "yes" }] }
        ]))
        .expect("question fixture"),
        raw: serde_json::Value::Null,
    }
}

/// The cross-feed rule. A managed session has TWO feeds that can block the
/// user at once — the driver (approval cards, held in its own FIFO) and the
/// `AskUserQuestion` MCP shim (`daemon::mcp_ask`, registered for codex,
/// opencode and pi). The slot shows one card, so the newer park takes it —
/// but the older request is displaced, not destroyed, and comes back the
/// moment the newer one is released. Dropping it instead is what strands
/// the session: the driver only re-surfaces a queued approval from its own
/// decision arm, and a decision can only arrive for a card the user can see.
#[test]
fn a_park_from_the_other_feed_displaces_the_card_and_its_resolve_restores_it() {
    let store = SessionStore::new();
    store.register_managed("s-two-feeds", "/w", "codex");
    store.set_managed_mode(
        "s-two-feeds",
        SessionMode::Approval,
        PendingWrite::Park(PendingOwner::Primary, approval("Bash")),
    );

    store.set_managed_mode(
        "s-two-feeds",
        SessionMode::Question,
        PendingWrite::Park(PendingOwner::Ask, question("Which db?")),
    );
    let row = store.get("s-two-feeds").expect("session state");
    assert!(
        matches!(row.pending(), Some(Pending::Question { .. })),
        "the newer request is the one the user is shown, got {:?}",
        row.pending()
    );
    assert_eq!(row.mode, SessionMode::Question);

    store.set_managed_mode(
        "s-two-feeds",
        SessionMode::Responding,
        PendingWrite::Resolve(PendingOwner::Ask),
    );
    let row = store.get("s-two-feeds").expect("session state");
    match row.pending() {
        Some(Pending::Approval { tool, .. }) => assert_eq!(tool.as_deref(), Some("Bash")),
        other => panic!("the displaced approval must come back, got {other:?}"),
    }
    assert_eq!(
        row.mode,
        SessionMode::Approval,
        "and the mode must report the block that is actually still live, \
         not the `Responding` the releasing feed asked for"
    );
}

/// A feed may only release what it raised. `mcp_ask`'s drop guard fires on
/// every ended ask — including one that ends with a driver approval on the
/// card — and an unattributed clear there is the unresolvable-approval
/// shape reached across feeds.
#[test]
fn a_resolve_from_a_feed_that_owns_nothing_leaves_the_card_and_mode_alone() {
    let store = SessionStore::new();
    store.register_managed("s-foreign", "/w", "codex");
    store.set_managed_mode(
        "s-foreign",
        SessionMode::Approval,
        PendingWrite::Park(PendingOwner::Primary, approval("Write")),
    );
    let mut rx = store.subscribe();

    let returned = store
        .set_managed_mode(
            "s-foreign",
            SessionMode::Responding,
            PendingWrite::Resolve(PendingOwner::Ask),
        )
        .expect("registered session");

    assert_eq!(
        returned.mode,
        SessionMode::Approval,
        "returned state is what the store HOLDS"
    );
    let row = store.get("s-foreign").expect("session state");
    assert_eq!(row.mode, SessionMode::Approval);
    match row.pending() {
        Some(Pending::Approval { tool, .. }) => assert_eq!(tool.as_deref(), Some("Write")),
        other => panic!("a foreign resolve destroyed the card, got {other:?}"),
    }
    assert!(
        rx.try_recv().is_err(),
        "a write that changed nothing must not broadcast"
    );
}

/// The other direction, and the reason a foreign resolve is not simply a
/// no-op: the releasing feed's OWN request — sitting displaced behind the
/// other's card — really is over and must not be restored later.
#[test]
fn a_foreign_resolve_still_drops_the_releasing_feeds_displaced_request() {
    let store = SessionStore::new();
    store.register_managed("s-drop", "/w", "codex");
    // Driver parks an approval; the ask displaces it with a question.
    store.set_managed_mode(
        "s-drop",
        SessionMode::Approval,
        PendingWrite::Park(PendingOwner::Primary, approval("Bash")),
    );
    store.set_managed_mode(
        "s-drop",
        SessionMode::Question,
        PendingWrite::Park(PendingOwner::Ask, question("Which db?")),
    );

    // The user approves through `/approve` while the question is up: the
    // driver answers its FIFO head and releases. Its own displaced card is
    // spent; the question is not its to touch.
    store.set_managed_mode(
        "s-drop",
        SessionMode::Responding,
        PendingWrite::Resolve(PendingOwner::Primary),
    );
    let row = store.get("s-drop").expect("session state");
    assert!(
        matches!(row.pending(), Some(Pending::Question { .. })),
        "the ask's question is still live and still displayed, got {:?}",
        row.pending()
    );

    // Now the question is answered too — and the spent approval must NOT
    // come back as a card nothing can answer.
    store.set_managed_mode(
        "s-drop",
        SessionMode::Responding,
        PendingWrite::Resolve(PendingOwner::Ask),
    );
    let row = store.get("s-drop").expect("session state");
    assert!(
        row.pending().is_none(),
        "an already-answered approval must not be resurrected, got {:?}",
        row.pending()
    );
    assert_eq!(row.mode, SessionMode::Responding);
}

/// A feed replacing its OWN card (a driver surfacing the next request in
/// its FIFO) is not a displacement — there is nothing of the other feed's
/// to preserve, and the superseded card is spent.
#[test]
fn a_same_feed_park_replaces_without_displacing() {
    let store = SessionStore::new();
    store.register_managed("s-same", "/w", "codex");
    store.set_managed_mode(
        "s-same",
        SessionMode::Approval,
        PendingWrite::Park(PendingOwner::Primary, approval("Read")),
    );
    store.set_managed_mode(
        "s-same",
        SessionMode::Approval,
        PendingWrite::Park(PendingOwner::Primary, approval("Bash")),
    );
    store.set_managed_mode(
        "s-same",
        SessionMode::Responding,
        PendingWrite::Resolve(PendingOwner::Primary),
    );

    let row = store.get("s-same").expect("session state");
    assert!(
        row.pending().is_none(),
        "the replaced card was spent, not stashed, got {:?}",
        row.pending()
    );
    assert_eq!(row.mode, SessionMode::Responding);
}

fn hook_with(event: &str, session_id: &str, payload: serde_json::Value) -> HookEvent {
    let mut h = hook(event, session_id, "/w");
    h.payload = payload.as_object().cloned().unwrap_or_default();
    h
}

/// The daemon half of the same ownership rule, on the OTHER feed. Claude
/// Code still runs the user's hooks for a headless stream session, so
/// `PreToolUse`/`PostToolUse`/`PermissionRequest` land here routinely while
/// the driver owns the pending slot — and `SessionState::apply` would
/// happily clear it, replace it with a question, or resurrect an approval
/// the driver already answered. `ingest` keeps those hooks as enrichment
/// only. It had no test until now, which is how the same shape survived on
/// the desktop's copy of this router.
#[test]
fn hooks_never_touch_the_pending_slot_of_a_daemon_owned_session() {
    for (event, payload) in [
        // Would clear the card outright.
        ("PostToolUse", serde_json::json!({ "tool_name": "Bash" })),
        // Would replace the parked approval with a question picker.
        (
            "PreToolUse",
            serde_json::json!({
                "tool_name": "AskUserQuestion",
                "tool_input": { "questions": [ { "question": "Which?", "options": [] } ] }
            }),
        ),
        // Would rewrite the card from the laggier of two feeds.
        (
            "PermissionRequest",
            serde_json::json!({ "tool_name": "Write" }),
        ),
        // Would declare the turn over while the CLI is still blocked.
        ("Stop", serde_json::json!({})),
    ] {
        let store = SessionStore::new();
        store.register_managed("s-hooked", "/w", "claude");
        store.set_transport("s-hooked", Transport::Stream);
        store.set_managed_mode(
            "s-hooked",
            SessionMode::Approval,
            PendingWrite::Park(PendingOwner::Primary, approval("Read")),
        );

        store.ingest(hook_with(event, "s-hooked", payload));

        let row = store.get("s-hooked").expect("session state");
        assert_eq!(
            row.mode,
            SessionMode::Approval,
            "a {event} hook must not drive the mode of a driver-owned session"
        );
        match row.pending() {
            Some(Pending::Approval { tool, .. }) => assert_eq!(
                tool.as_deref(),
                Some("Read"),
                "a {event} hook must not rewrite the driver's card"
            ),
            other => panic!("a {event} hook destroyed the driver's approval: {other:?}"),
        }
    }
}

/// What the hook feed IS allowed to do for a daemon-owned session: enrich.
/// `transcript_path` only ever arrives on a hook, and `/transcript` needs
/// it.
#[test]
fn hooks_still_enrich_a_daemon_owned_session_with_the_transcript_path() {
    let store = SessionStore::new();
    store.register_managed("s-enrich", "/w", "claude");
    store.set_transport("s-enrich", Transport::Stream);

    store.ingest(hook_with(
        "PostToolUse",
        "s-enrich",
        serde_json::json!({ "transcript_path": "/tmp/t.jsonl" }),
    ));

    assert_eq!(
        store.get("s-enrich").and_then(|s| s.transcript_path),
        Some("/tmp/t.jsonl".to_string())
    );
}

/// The mirror image: for a PTY claude session the hook feed IS the owner,
/// so the very same frame must raise the approval. Without this the guard
/// above could be "fixed" by ignoring hooks everywhere, which would leave
/// PTY sessions with no approvable record at all — the third defect in
/// `docs/unresolvable-approval-findings.md`.
#[test]
fn the_hook_feed_still_owns_a_pty_sessions_pending_slot() {
    let store = SessionStore::new();
    store.ingest(hook("SessionStart", "s-pty", "/w"));

    store.ingest(hook_with(
        "PermissionRequest",
        "s-pty",
        serde_json::json!({ "tool_name": "Read", "summary": "outside roots" }),
    ));

    let row = store.get("s-pty").expect("session state");
    assert_eq!(row.mode, SessionMode::Approval);
    match row.pending() {
        Some(Pending::Approval { tool, .. }) => assert_eq!(tool.as_deref(), Some("Read")),
        other => panic!("the PTY hook feed must raise an approvable card, got {other:?}"),
    }
}

/// Host quiesce stops quiet sessions at any idle age, and the ones parked on
/// the user only when asked to. A turn in flight is never touched.
#[tokio::test(start_paused = true)]
async fn quiesce_pauses_quiet_sessions_and_optionally_waiting_ones() {
    let store = SessionStore::new();
    let _quiet = idle_codex(&store, "quiet");
    let _busy = idle_codex(&store, "busy");
    store.set_managed_mode("busy", SessionMode::Responding, PendingWrite::Keep);
    let _waiting = idle_codex(&store, "waiting");
    store.set_managed_mode(
        "waiting",
        SessionMode::Approval,
        PendingWrite::Park(PendingOwner::Primary, approval("Bash")),
    );

    assert_eq!(store.quiesce_sessions(false), vec!["quiet".to_string()]);
    assert!(store.is_managed("waiting"), "kept: keepAwakeWhileWaiting");
    assert!(store.is_managed("busy"));
    assert_eq!(
        store.get("quiet").unwrap().stop_reason.as_deref(),
        Some("idle")
    );

    assert_eq!(store.quiesce_sessions(true), vec!["waiting".to_string()]);
    assert!(
        store.is_managed("busy"),
        "a turn in flight keeps its process"
    );
    assert_eq!(store.held_sessions(), vec!["busy".to_string()]);
}

/// A proof of disuse that turns out wrong is taken back, and everyone who
/// was told it hears so: on a later look, and when a copy is made.
#[tokio::test]
async fn a_withdrawn_never_used_answer_is_published() {
    let root = crate::testtmp::dir().join(format!("withdrawn-{}", std::process::id()));
    let project = root.join("projects/-work-withdrawn");
    std::fs::create_dir_all(&project).unwrap();
    for by_look in [true, false] {
        let store = SessionStore::new();
        let id = format!("withdrawn-{by_look}");
        store.register_managed_as(
            &id,
            "/work/withdrawn",
            "claude",
            Some(Transport::Stream),
            Some(&root.to_string_lossy()),
        );
        store.set_managed_mode(&id, SessionMode::Stopped, PendingWrite::Keep);
        let mut updates = store.subscribe();
        store.settle_restored().await;
        assert!(updates.try_recv().unwrap().state.is_empty_stopped());
        // Answered: not looked at again so soon, and not published again.
        store.settle_restored().await;
        store.settle_stopped(&id).await;
        assert!(updates.try_recv().is_err());
        if by_look {
            std::fs::write(project.join(format!("{id}.jsonl")), "{}\n").unwrap();
            store.settle_stopped(&id).await;
        } else {
            store.note_conversation_on_record(&id);
        }
        let update = updates.try_recv().expect("published");
        assert!(!update.state.is_empty_stopped() && !update.state.never_written);
        assert!(!store.get(&id).unwrap().is_empty_stopped());
    }
    let _ = std::fs::remove_dir_all(root);
}
