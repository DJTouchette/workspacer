//! Switching the chat between a parent and its provider-native children.
use super::*;

fn replies(texts: &[String]) -> Transcript {
    let mut transcript = Transcript::default();
    transcript.snapshot(ConversationSnapshot {
        seq: texts.len() as u64,
        first_seq: 1,
        items: texts
            .iter()
            .map(|text| Item {
                kind: "assistant_text".into(),
                text: text.clone(),
                ..Default::default()
            })
            .collect(),
    });
    transcript
}

fn family() -> View {
    let mut view = state("a");
    Arc::make_mut(&mut view.sessions.roster)[0].subagents =
        wks_native::wire::dto::session::subagent_inventory(&serde_json::json!([
            {"id": "t1", "description": "Long audit", "status": "complete", "completedAt": 2000},
            {"id": "t2", "description": "Short check", "status": "complete", "completedAt": 2000}
        ]));
    view
}

fn viewing(agent: &str, transcript: Transcript) -> View {
    let mut view = family();
    view.sessions.child = Some(wks_native::controller::ChildTarget {
        parent: "a".into(),
        agent: agent.into(),
    });
    view.conversation.transcript = transcript;
    view
}

/// Every transcript numbers its rows from zero. A row keyed only by the
/// selected session would adopt the previous transcript's parsed text view and
/// keep painting that content until the deferred reparse (200ms later in a
/// real window; never here, where the clock does not advance).
#[gpui::test]
fn switching_paints_the_new_transcript_in_its_first_frame(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut show = |view: View| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
        });
        visual.run_until_parked();
        visual
            .debug_bounds("chat-content-column")
            .expect("the transcript row painted")
            .size
            .height
    };
    let long = (1..=40)
        .map(|n| format!("Paragraph {n} of the child's audit."))
        .collect::<Vec<_>>()
        .join("\n\n");
    let parent = {
        let mut view = family();
        view.conversation.transcript = replies(&["Parent reply.".into()]);
        view
    };
    let short = show(parent.clone());
    let tall = show(viewing("t1", replies(&[long])));
    assert!(
        tall > short * 10.,
        "the child painted the parent's text: {tall:?} vs {short:?}"
    );
    let sibling = show(viewing("t2", replies(&["Short check passed.".into()])));
    assert!(
        sibling < tall / 10.,
        "a sibling painted the previous child's text: {sibling:?} vs {tall:?}"
    );
    let back = show(viewing(
        "t1",
        replies(&[(1..=40)
            .map(|n| format!("Line {n}."))
            .collect::<Vec<_>>()
            .join("\n\n")]),
    ));
    assert!(back > short * 10., "{back:?} vs {short:?}");
    assert!(
        show(parent) < tall / 10.,
        "the parent painted its child's text"
    );
}

/// What the window does with a switch that arrives with its rows (a session
/// the controller held): it paints them in that frame, at the tail, with no
/// loader, and never the previous session's text under the same row keys.
/// That the controller holds and publishes them is the protocol suite's
/// `returning_to_a_session_shows_its_held_rows_at_once_and_still_reconciles`.
#[gpui::test]
fn switching_to_a_held_session_paints_its_rows_in_the_first_frame(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let long = (1..=40)
        .map(|n| format!("Paragraph {n} of Beta's report."))
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut alpha = state("a");
    alpha.conversation.transcript = replies(&["Alpha reply.".into()]);
    let mut beta = state("b");
    beta.conversation.transcript = replies(&["Earlier.".into(), long]);
    let mut show = |view: View| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("state-conversation-loading").is_none());
        visual
            .debug_bounds("chat-content-column")
            .expect("the newest row painted")
            .size
            .height
    };
    let short = show(alpha.clone());
    let tall = show(beta);
    assert!(
        tall > short * 10.,
        "Beta painted Alpha's text: {tall:?} vs {short:?}"
    );
    let back = show(alpha);
    assert_eq!(back, short);
    workspace.read_with(&visual, |this, _| {
        assert!(this.follow && this.chat.restored, "landed on the latest");
    });
}

fn dense(count: usize, tag: &str) -> Transcript {
    let mut transcript = Transcript::default();
    let items = wks_native::dev::fixture_hub::dense_items(count, tag)
        .into_iter()
        .map(|item| serde_json::from_value::<Item>(item).unwrap())
        .collect::<Vec<_>>();
    transcript.snapshot(ConversationSnapshot {
        seq: items.len() as u64,
        first_seq: 1,
        items,
    });
    transcript
}

/// GPUI-side cost of a switch: `update_view` plus the frame it schedules,
/// on the test platform (no-op text shaping, no GPU). Opt in with
/// `WKS_NATIVE_BENCH_SWITCH=cycles` and `--nocapture`.
#[gpui::test]
fn bench_switch_frames(cx: &mut TestAppContext) {
    let Some(cycles) = std::env::var("WKS_NATIVE_BENCH_SWITCH")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
    else {
        return;
    };
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let parent = {
        let mut view = family();
        view.conversation.transcript = dense(wks_native::controller::CONVERSATION_PAGE, "parent");
        view
    };
    let child = viewing("t1", dense(1000, "t1"));
    let sibling = viewing("t2", dense(1000, "t2"));
    // (update_view, update_view + the frame it schedules) in milliseconds.
    let mut frame = |view: &View| {
        let started = std::time::Instant::now();
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.update_view(Arc::new(view.clone()), window, cx)
            })
        });
        let update = started.elapsed().as_secs_f64() * 1000.;
        visual.run_until_parked();
        (update, started.elapsed().as_secs_f64() * 1000.)
    };
    frame(&parent);
    let mut samples: std::collections::BTreeMap<&str, Vec<(f64, f64)>> = Default::default();
    for _ in 0..cycles {
        for (name, view) in [
            ("parent_to_child", &child),
            ("child_republish", &child),
            ("child_to_sibling", &sibling),
            ("child_to_parent", &parent),
            ("parent_republish", &parent),
        ] {
            let ms = frame(view);
            samples.entry(name).or_default().push(ms);
        }
    }
    for (name, values) in samples {
        let mut update = values.iter().map(|v| v.0).collect::<Vec<_>>();
        let mut total = values.iter().map(|v| v.1).collect::<Vec<_>>();
        update.sort_by(f64::total_cmp);
        total.sort_by(f64::total_cmp);
        let at = |v: &[f64], p: usize| v[(v.len() - 1) * p / 100];
        println!(
            "bench_switch_frames {name}: total p50 {:.2}ms p95 {:.2}ms max {:.2}ms; update_view p50 {:.2}ms (debug_assertions={})",
            at(&total, 50),
            at(&total, 95),
            at(&total, 100),
            at(&update, 50),
            cfg!(debug_assertions)
        );
    }
}

/// A parent's turn clock measures the parent. Child rows number from zero
/// too, so its duration labels (keyed by row) must not be computed against,
/// or painted on, a viewed child's transcript.
#[gpui::test]
fn a_viewed_child_never_shows_its_parents_turn_durations(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let start = 1_790_852_400_000i64;
    let timed = |text: &str| {
        let mut transcript = Transcript::default();
        transcript.snapshot(ConversationSnapshot {
            seq: 1,
            first_seq: 1,
            items: vec![Item {
                kind: "assistant_text".into(),
                text: text.into(),
                timestamp: chrono::DateTime::from_timestamp_millis(start + 5_000)
                    .map(|t| t.to_rfc3339()),
                ..Default::default()
            }],
        });
        transcript
    };
    let mut labels = |view: View| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.turn_clocks.entry("a".into()).or_default().completed =
                    [timing::CompletedTurn {
                        started_ms: start,
                        ended_ms: start + 10_000,
                        stopped: false,
                    }]
                    .into();
                this.update_view(Arc::new(view), window, cx);
                this.duration_labels.clone()
            })
        })
    };
    let parent = {
        let mut view = family();
        view.conversation.transcript = timed("Parent finished.");
        view
    };
    assert_eq!(
        labels(parent.clone()).len(),
        1,
        "the parent's turn is labelled"
    );
    assert!(labels(viewing("t1", timed("Child finished."))).is_empty());
    assert_eq!(labels(parent).len(), 1);
}

/// A conversation's saved turn history is read, and a finished turn saved,
/// off the UI thread: opening one never waits on the disk, the labels
/// arrive when the history does, and a turn still queued when the app quits
/// is written on the way out. (The order saves are written in is
/// `timing::tests::queued_saves_are_written_in_order_and_a_flush_leaves_none_behind`.)
#[gpui::test]
fn turn_history_is_read_and_saved_off_the_ui_thread(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let dir = std::env::temp_dir().join(format!("native-turn-history-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let settings = dir.join("settings.json");
    let history = timing::history_path(&settings, "test", "a");
    let start = 1_790_852_400_000i64;
    let mut saved = TurnClock::default();
    saved.completed.push_back(timing::CompletedTurn {
        started_ms: start,
        ended_ms: start + 10_000,
        stopped: false,
    });
    saved.save(&history).unwrap();
    let showing = |mode: &str| {
        let mut view = state("a");
        Arc::make_mut(&mut view.sessions.roster)[0].mode = Some(mode.into());
        view.conversation.transcript.snapshot(ConversationSnapshot {
            seq: 1,
            first_seq: 1,
            items: vec![Item {
                kind: "assistant_text".into(),
                text: "Finished.".into(),
                timestamp: chrono::DateTime::from_timestamp_millis(start + 5_000)
                    .map(|t| t.to_rfc3339()),
                ..Default::default()
            }],
        });
        view
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.settings_path = Some(settings.clone());
            this.update_view(Arc::new(showing("input")), window, cx);
            assert!(
                this.turn_clocks["a"].completed.is_empty(),
                "the history is not read while the view is applied"
            );
            assert!(this.duration_labels.is_empty());
        })
    });
    visual.run_until_parked();
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.turn_clocks["a"].completed.len(), 1);
        assert_eq!(this.duration_labels.len(), 1, "labelled once it is read");
    });

    // A turn runs and ends: saved by the writer, merged with the file.
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(showing("responding")), window, cx);
            this.update_view(Arc::new(showing("input")), window, cx);
            assert_eq!(this.turn_clocks["a"].completed.len(), 2);
        })
    });
    assert_eq!(
        TurnClock::load(&history).unwrap().completed.len(),
        1,
        "not written while the view is applied"
    );
    visual.run_until_parked();
    assert_eq!(TurnClock::load(&history).unwrap().completed.len(), 2);
    workspace.read_with(&visual, |this, _| assert!(this.local_notice.is_empty()));

    // Another turn ends in the last view before the app quits: the writer
    // never gets to run, and the turn is saved on the way out all the same.
    let later = |mode: &str| {
        let mut view = showing(mode);
        view.conversation.transcript.snapshot(ConversationSnapshot {
            seq: 2,
            first_seq: 1,
            items: vec![
                Item {
                    kind: "assistant_text".into(),
                    text: "Finished.".into(),
                    ..Default::default()
                },
                Item {
                    kind: "assistant_text".into(),
                    text: "Finished again.".into(),
                    ..Default::default()
                },
            ],
        });
        view
    };
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(later("responding")), window, cx);
            this.update_view(Arc::new(later("input")), window, cx);
            assert_eq!(this.turn_clocks["a"].completed.len(), 3);
            assert_eq!(TurnClock::load(&history).unwrap().completed.len(), 2);
        })
    });
    // The app quits (this test still holds the workspace, so nothing but
    // the quit hook writes it).
    visual.quit();
    assert_eq!(TurnClock::load(&history).unwrap().completed.len(), 3);
    drop(workspace);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A workspace that goes away without the app quitting (its window closed)
/// writes the finished turns still queued, too.
#[gpui::test]
fn a_closed_window_writes_the_turns_still_queued(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let dir = std::env::temp_dir().join(format!("native-turn-release-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let history = dir.join("a.json");
    let mut clock = TurnClock::default();
    clock.completed.push_back(timing::CompletedTurn {
        started_ms: 1_790_852_400_000,
        ended_ms: 1_790_852_410_000,
        stopped: false,
    });
    workspace.read_with(&visual, |this, _| {
        this.timing_saves.push(history.clone(), clock);
    });
    assert!(TurnClock::load(&history).is_err() || !history.exists());
    // The window closes and nothing else holds the workspace.
    visual.update(|window, _| window.remove_window());
    drop(workspace);
    drop(visual);
    cx.update(|_| {});
    cx.run_until_parked();
    assert_eq!(TurnClock::load(&history).unwrap().completed.len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}
