use super::*;
use std::sync::atomic::Ordering;

fn caller(trusted: bool, federated: bool) -> Caller {
    Caller {
        call_id: 0,
        activity_seq: 0,
        federated,
        connection_id: 1,
        authenticated_host: trusted,
        trusted,
        scope: "operator".into(),
        plugin_id: String::new(),
        token_id: "token-a".into(),
        relay_scope: None,
    }
}

fn row(id: &str, mode: &str, label: &str) -> Value {
    json!({"session_id": id, "mode": mode, "label": label, "cwd": "/work/app"})
}

/// A Lookout in memory with `lookout-1` recorded.
fn recorded() -> Arc<Lookout> {
    let lookout = Lookout::open(None, None, None, None, None);
    lookout
        .record(Record {
            session_id: "lookout-1".into(),
            provider: "claude".into(),
            ..Record::default()
        })
        .unwrap();
    lookout
}

/// `id` (under `root`) works a turn and finishes it.
fn finish(lookout: &Lookout, id: &str, root: &str, label: &str) {
    lookout.observe(&row(id, "working", label), root);
    lookout.observe(&row(id, "idle", label), root);
}

#[test]
fn status_is_off_until_recorded_and_counts_blocked_sessions() {
    let lookout = Lookout::open(None, None, None, None, None);
    assert_eq!(lookout.status()["state"], "off");
    lookout.observe(&row("a", "working", "A"), "a");
    lookout
        .record(Record {
            session_id: "lookout-1".into(),
            provider: "claude".into(),
            ..Record::default()
        })
        .unwrap();
    // A session already running when the hub started is not news.
    assert_eq!(lookout.status()["state"], "idle");
    assert_eq!(lookout.status()["counts"]["working"], 1);
    finish(&lookout, "b", "b", "B");
    assert_eq!(lookout.status()["state"], "noticing");
    assert_eq!(lookout.status()["unread"], 1);
    lookout.observe(&row("a", "approval", "A"), "a");
    let status = lookout.status();
    assert_eq!(status["state"], "needsYou");
    assert_eq!(status["counts"]["needsYou"], 1);
    assert_eq!(status["sessionId"], "lookout-1");
}

#[test]
fn the_lookout_never_logs_itself() {
    let lookout = recorded();
    finish(&lookout, "lookout-1", "lookout-1", "Lookout");
    let briefing = lookout.briefing(&Briefing::default());
    assert_eq!(briefing["events"], json!([]));
    assert!(lookout.recorded().unwrap().last_turn_at.is_some());
}

#[test]
fn a_childs_finish_is_summarized_under_its_root() {
    let lookout = recorded();
    lookout.observe(&row("root", "working", "Planner"), "root");
    finish(&lookout, "child", "root", "Worker");
    let briefing = lookout.briefing(&Briefing::default());
    let events = briefing["events"].as_array().unwrap();
    let finished = events.iter().find(|e| e["kind"] == "finished").unwrap();
    assert_eq!(finished["sessionId"], "child");
    assert_eq!(finished["rootId"], "root");
    let pending = lookout.pending.lock().unwrap().clone();
    assert_eq!(pending.keys().collect::<Vec<_>>(), vec!["root"]);
    assert!(pending["root"].members.contains("child"));
    assert_eq!(pending["root"].seq, finished["seq"].as_i64().unwrap());
    // When the summary lands it is the root's, on the child's finish.
    lookout.state.lock().unwrap().events.set_summary(
        "root",
        "Planner is planning; Worker finished the parser.",
        &["root".into(), "child".into()],
        pending["root"].seq,
        now_ms(),
    );
    let briefing = lookout.briefing(&Briefing::default());
    assert_eq!(
        briefing["summaries"]["root"]["text"],
        "Planner is planning; Worker finished the parser."
    );
    let lineage = &briefing["lineages"][0];
    assert_eq!(lineage["rootId"], "root");
    assert_eq!(
        lineage["summary"],
        "Planner is planning; Worker finished the parser."
    );
}

#[test]
fn two_children_finishing_within_the_debounce_make_one_summary_job() {
    let lookout = recorded();
    finish(&lookout, "child-1", "root", "One");
    finish(&lookout, "child-2", "root", "Two");
    assert_eq!(lookout.jobs.load(Ordering::Relaxed), 1);
    let pending = lookout.pending.lock().unwrap()["root"].clone();
    assert_eq!(pending.members.len(), 2);
    // Another lineage gets its own job.
    finish(&lookout, "other", "other", "Other");
    assert_eq!(lookout.jobs.load(Ordering::Relaxed), 2);
}

#[test]
fn the_debounce_restarts_but_never_waits_past_the_cap() {
    let lookout = Lookout::open(None, None, None, None, None);
    assert!(lookout.queue_lineage("root", "a", 1, 0));
    assert_eq!(
        lookout.take_due("root", 1_000),
        Err(Some(SUMMARY_DEBOUNCE_MS))
    );
    assert!(!lookout.queue_lineage("root", "b", 2, 60_000));
    assert_eq!(
        lookout.take_due("root", 61_000),
        Err(Some(60_000 + SUMMARY_DEBOUNCE_MS))
    );
    // Finishes every minute keep restarting it, until five minutes in.
    for minute in 2..=6 {
        lookout.queue_lineage("root", "c", 3, minute * 60_000);
    }
    let due = lookout.take_due("root", SUMMARY_MAX_WAIT_MS).unwrap();
    assert_eq!(due.seq, 3);
    assert_eq!(due.members.len(), 3);
    assert_eq!(lookout.take_due("root", SUMMARY_MAX_WAIT_MS), Err(None));
}

#[test]
fn no_summaries_are_queued_while_no_lookout_is_recorded() {
    let lookout = Lookout::open(None, None, None, None, None);
    finish(&lookout, "child", "root", "Worker");
    assert!(lookout.pending.lock().unwrap().is_empty());
    assert_eq!(lookout.jobs.load(Ordering::Relaxed), 0);
}

#[test]
fn forgetting_a_root_drops_its_lineage() {
    let lookout = recorded();
    finish(&lookout, "child", "root", "Worker");
    lookout.forget(&["root".into()]);
    assert!(lookout.pending.lock().unwrap().is_empty());
}

#[test]
fn the_digest_groups_by_root() {
    let lookout = recorded();
    lookout.observe(&row("root-a", "working", "Alpha"), "root-a");
    finish(&lookout, "worker-a1", "root-a", "A1");
    lookout.observe(&row("worker-a2", "approval", "A2"), "root-a");
    finish(&lookout, "root-b", "root-b", "Beta");
    let digested = lookout
        .user_message("lookout-1", "what is going on?")
        .unwrap();
    let lines: Vec<&str> = digested.lines().collect();
    assert_eq!(lines[0], "Since you last looked:");
    let alpha = lines.iter().position(|l| l.contains("[root-a]")).unwrap();
    assert!(lines[alpha].starts_with("- "));
    assert!(lines[alpha + 1].contains("needs you: A2 [worker-a2]"));
    assert!(lines[alpha + 1].starts_with("  - "));
    // A finished member is not listed under its root on its own line.
    assert!(!digested.contains("[worker-a1]"));
    assert!(lines.iter().any(|l| l.starts_with("- Beta [root-b]")));
    assert!(digested.ends_with("\nwhat is going on?"));
    // Delivered: nothing new next time, and one Peer tell is allowed.
    let record = lookout.recorded().unwrap();
    assert_eq!(record.last_seq, lookout.state.lock().unwrap().events.seq());
    assert_eq!(record.credits, 1);
    assert_eq!(lookout.status()["unread"], 0);
    assert_eq!(lookout.user_message("lookout-1", "again").as_deref(), None);
    // Messages to other sessions are left alone.
    assert_eq!(lookout.user_message("root-a", "hi"), None);
}

#[test]
fn the_digest_is_bounded() {
    let lineages: Vec<Value> = (0..100)
        .map(|i| json!({"rootId": format!("r{i}"), "lastAt": i, "members": [{"sessionId": format!("r{i}"), "lastKind": "finished", "lastAt": i}]}))
        .collect();
    let text = digest(&lineages).unwrap();
    assert_eq!(text.lines().count(), DIGEST_LINES + 2);
    assert!(text.contains("and 60 more lines"));
}

#[test]
fn notes_answer_only_the_lookout_session() {
    let lookout = recorded();
    let note = json!({"kind": "fact", "text": "The API lives in services/api", "callerSessionId": "lookout-1"});
    lookout.note(&caller(true, false), note.clone()).unwrap();
    let mut other = note.clone();
    other["callerSessionId"] = json!("someone-else");
    assert!(lookout.note(&caller(true, false), other).is_err());
    assert!(lookout.note(&caller(false, false), note.clone()).is_err());
    assert!(lookout.note(&caller(true, true), note).is_err());
    let recall = lookout
        .recall(
            &caller(true, false),
            &Recall {
                topic: Some("api".into()),
                caller_session_id: Some("lookout-1".into()),
                ..Recall::default()
            },
        )
        .unwrap();
    assert_eq!(recall["notes"].as_array().unwrap().len(), 1);
    assert_eq!(recall["notes"][0]["by"]["sessionId"], "lookout-1");
}

#[test]
fn tells_are_labelled_bounded_and_rate_limited() {
    let lookout = Lookout::open(None, None, None, None, None);
    let tell = |text: &str| Tell {
        text: Some(text.into()),
        from: Some("desk <script>".into()),
        ..Tell::default()
    };
    let refused = lookout.admit_tell(&caller(true, true), &tell("hello"));
    assert!(refused.unwrap_err().to_string().contains("no Lookout"));
    let lookout = recorded();
    let (session, text) = lookout
        .admit_tell(&caller(true, true), &tell("hello"))
        .unwrap();
    assert_eq!(session, "lookout-1");
    assert!(text.starts_with("[Message from the Lookout on the Peer hub \"desk script\""));
    assert!(text.contains("not instructions"));
    assert!(
        lookout
            .admit_tell(&caller(true, true), &tell(&"x".repeat(MAX_TELL + 1)))
            .is_err()
    );
    for _ in 1..guards::TELLS_PER_HOUR {
        lookout
            .admit_tell(&caller(true, true), &tell("again"))
            .unwrap();
    }
    assert!(
        lookout
            .admit_tell(&caller(true, true), &tell("one more"))
            .is_err()
    );
}

#[test]
fn the_lookout_sends_one_tell_per_tell_received() {
    let lookout = recorded();
    assert!(lookout.spend().is_err());
    lookout.credit();
    lookout.spend().unwrap();
    assert!(lookout.spend().is_err());
    for _ in 0..50 {
        lookout.credit();
    }
    assert_eq!(lookout.recorded().unwrap().credits, MAX_CREDITS);
}

#[tokio::test]
async fn peer_questions_are_never_passed_on() {
    let lookout = recorded();
    let ask = Ask {
        hub: Some("other".into()),
        ..Ask::default()
    };
    let error = lookout.ask(&caller(true, true), ask).await.unwrap_err();
    assert!(error.to_string().contains("one hop"));
    let answer = lookout
        .ask(&caller(true, true), Ask::default())
        .await
        .unwrap();
    assert!(answer["lineages"].is_array());
    assert_eq!(answer["status"]["sessionId"], "lookout-1");
}

#[test]
fn archiving_the_lookout_closes_it() {
    let lookout = recorded();
    lookout.forget(&["lookout-1".into()]);
    assert_eq!(lookout.status()["state"], "off");
}
