//! What the heavy parts of a chat cost the window: typing with a long draft,
//! a big paste, a long turn still going, retained history, and open tool
//! output and diffs. Part of `make bench-native-long-chat`.
use super::long_chat::{Samples, folded, reply, turns};
use super::*;
use serde_json::json;

fn items(value: serde_json::Value) -> Vec<Item> {
    serde_json::from_value(value).unwrap()
}

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: &View) {
    let view = Arc::new(view.clone());
    visual.update(|window, cx| workspace.update(cx, |this, cx| this.update_view(view, window, cx)));
    visual.run_until_parked();
}

fn redraw(workspace: &Entity<Workspace>, visual: &mut VisualTestContext) {
    visual.update(|_, cx| workspace.update(cx, |_, cx| cx.notify()));
    visual.run_until_parked();
}

/// A log of about `bytes`, `width` of them a line (none broken at zero).
fn log(bytes: usize, width: usize) -> String {
    let mut text = String::new();
    let mut line = 0;
    while text.len() < bytes {
        text += "alpha beta gamma delta ";
        if width > 0 && text.len() / width > line {
            line += 1;
            text += &format!("{line}\n");
        }
    }
    text
}

/// One turn still going: `edits` edits of forty lines, each done.
fn long_turn(edits: usize) -> Vec<Item> {
    let code = (1..=40)
        .map(|n| format!("    let value_{n} = compute({n}).context(\"step {n}\")?;"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut all = items(json!([{"kind":"user_message","text":"Rename it everywhere."}]));
    for n in 0..edits {
        all.extend(items(json!([
            {"kind":"tool_use","id":format!("e{n}"),"name":"Edit","input":{
                "file_path":format!("src/module_{}.rs", n % 90),
                "old_string":code,"new_string":code.replace("compute", "checked")}},
            {"kind":"tool_result","tool_use_id":format!("e{n}"),"content":"ok"},
        ])));
    }
    all.extend(items(
        json!([{"kind":"assistant_text","text":"All done. "}]),
    ));
    all
}

/// `items` as the History page of session "a" holds them.
fn with_history(items: Vec<Item>) -> View {
    use wks_native::conversation::state::{HistoryPart, HistoryRows};
    let mut view = state("a");
    let rows = folded(items).rows;
    view.conversation.history.value = Some(Arc::new(HistoryRows {
        rows: rows
            .iter()
            .map(|row| HistoryPart {
                row: row.as_ref().clone(),
                part: None,
            })
            .collect(),
        first_seq: 1,
        omitted: false,
    }));
    view
}

/// A recorded turn of twenty files, 200 added lines each, all open.
fn open_diffs(workspace: &Entity<Workspace>, visual: &mut VisualTestContext) {
    let mut view = state("a");
    view.conversation.transcript = folded(items(json!([
        {"kind":"user_message","text":"Write it","timestamp":"2026-12-01T10:00:00Z"},
        {"kind":"assistant_text","text":"Done.","timestamp":"2026-12-01T10:00:05Z"},
    ])));
    show(workspace, visual, &state("b"));
    show(workspace, visual, &view);
    let at = |s| wks_native::conversation::timing::parse_timestamp(s).unwrap();
    request_state(
        workspace,
        visual,
        SessionsRequest::Checkpoints {
            session: "a".into(),
        }
        .into(),
        1,
        json!({"sessionId":"a","enabled":true,"available":true,"working":false,"turns":[
            {"turn":1,"complete":true,"files":20,"insertions":4000,"deletions":0,
             "startedAt":at("2026-12-01T10:00:00Z"),"endedAt":at("2026-12-01T10:00:06Z"),
             "anchorAt":at("2026-12-01T10:00:05Z")}]}),
    );
    let path = |n| format!("src/file_{n}.rs");
    let patch: String = (0..20)
        .map(|n| {
            let p = path(n);
            let lines: String = (1..=200)
                .map(|n| format!("+    let value_{n} = compute({n}).context(\"step {n}\")?;\n"))
                .collect();
            format!("diff --git a/{p} b/{p}\n--- a/{p}\n+++ b/{p}\n@@ -0,0 +1,200 @@\n{lines}")
        })
        .collect();
    workspace.update(visual, |this, _| {
        this.turn_changes.open = Some(("a".into(), 1));
        for n in 0..20 {
            this.chat
                .open
                .insert(format!("turn-file:a:1:{}", path(n)), true);
        }
    });
    let files: Vec<_> = (0..20)
        .map(|n| json!({"path":path(n),"status":"added","insertions":200,"deletions":0,"binary":false}))
        .collect();
    request_state(
        workspace,
        visual,
        SessionsRequest::TurnDiff {
            session: "a".into(),
            turn: 1,
        }
        .into(),
        2,
        json!({"sessionId":"a","turn":1,"truncated":false,"files":files,"patch":patch}),
    );
    assert!(visual.debug_bounds("turn-changes-diff").is_some());
}

/// The History page, showing the history `view` holds.
fn open_history(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: &View) {
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.open_feature(Screen::History, window, cx);
            this.update_view(Arc::new(view.clone()), window, cx);
        })
    });
    visual.run_until_parked();
}

/// A subagent call with its transcript of fifty long messages open under it.
fn open_child(workspace: &Entity<Workspace>, visual: &mut VisualTestContext) {
    let mut view = state("a");
    Arc::make_mut(&mut view.sessions.roster)[0].merge(&json!({"provider":"codex","subagents":[
        {"id":"child","toolUseId":"dispatch","type":"Explore","description":"Look",
         "status":"complete","startedAt":1000,"completedAt":4000}]}));
    view.conversation.transcript = folded(items(json!([
        {"kind":"tool_use","id":"dispatch","name":"Agent","input":{"prompt":"Look"}}])));
    show(workspace, visual, &state("b"));
    show(workspace, visual, &view);
    let rows: Vec<_> = (1..=50)
        .map(|n| json!({"key":n,"role":"Assistant","text":format!("Message {n}. {}", log(1_500, 0))}))
        .collect();
    let request = wks_native::requests::ConversationRequest::SubagentHistory {
        session: "a".into(),
        agent: "child".into(),
    };
    request_state(
        workspace,
        visual,
        request.into(),
        3,
        json!({ "rows": rows }),
    );
    assert!(visual.debug_bounds("child-transcript-panel").is_some());
}

/// An open diff builds the lines on screen, not its whole length.
#[gpui::test]
fn open_turn_diffs_build_only_the_lines_that_show(cx: &mut TestAppContext) {
    use crate::ui::kit::fixed_rows::rows_built;
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(700.)));
    open_diffs(&workspace, &mut visual);
    let height = visual
        .debug_bounds("turn-changes-files")
        .unwrap()
        .size
        .height;
    assert!(
        height > px(20. * 200. * crate::ui::workspace::review::ROW_HEIGHT),
        "every line has its room: {height:?}"
    );
    for back in [px(0.), px(3000.), px(20_000.)] {
        workspace.update(&mut visual, |this, _| this.list.scroll_by(-back));
        redraw(&workspace, &mut visual);
        let before = rows_built();
        redraw(&workspace, &mut visual);
        let built = rows_built() - before;
        assert!((21..=100).contains(&built), "{built} of 4,020 rows built");
    }
}

/// The History page builds the messages on screen, keeps its place when the
/// same page is read again, and starts another page at its top.
#[gpui::test]
fn the_history_page_builds_only_the_messages_that_show(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(700.)));
    let texts = (1..=120)
        .map(|n| json!({"kind":"user_message","text":format!("Message {n}. {}", log(1_500, 0))}))
        .collect();
    let view = with_history(items(serde_json::Value::Array(texts)));
    show(&workspace, &mut visual, &view);
    open_history(&workspace, &mut visual, &view);
    assert!(visual.debug_bounds("history-row-0").is_some());
    assert!(
        visual.debug_bounds("history-row-30").is_none(),
        "a message far below is not built"
    );
    let to = |ix| ListOffset {
        item_ix: ix,
        offset_in_item: px(0.),
    };
    workspace.update(&mut visual, |this, _| {
        this.extras.history_list.scroll_to(to(30))
    });
    redraw(&workspace, &mut visual);
    assert!(visual.debug_bounds("history-row-30").is_some());
    let mut again = view.clone();
    let read = view.conversation.history.value.as_deref().unwrap().clone();
    again.conversation.history.value = Some(Arc::new(read));
    show(&workspace, &mut visual, &again);
    let top = |visual: &VisualTestContext| {
        workspace.read_with(visual, |this, _| {
            this.extras.history_list.logical_scroll_top().item_ix
        })
    };
    assert_eq!(top(&visual), 30, "read again: the reader stays put");
    workspace.update(&mut visual, |this, _| this.extras.history_page = 2);
    redraw(&workspace, &mut visual);
    assert_eq!(top(&visual), 0);
    assert!(visual.debug_bounds("history-row-100").is_some());
    workspace.read_with(&visual, |this, _| {
        assert_eq!(this.extras.history_list.item_count(), 20, "the last page")
    });
}

/// So does a subagent's transcript, in its own small panel.
#[gpui::test]
fn a_child_transcript_builds_only_the_messages_that_show(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1000.), px(700.)));
    open_child(&workspace, &mut visual);
    let panel = visual.debug_bounds("child-transcript-panel").unwrap();
    redraw(&workspace, &mut visual);
    let before = gpui_component::blocks_built();
    redraw(&workspace, &mut visual);
    let built = gpui_component::blocks_built() - before;
    assert!((1..=12).contains(&built), "{built} blocks built");
    assert_eq!(
        visual.debug_bounds("child-transcript-panel"),
        Some(panel),
        "the panel takes the same room"
    );
}

/// A word that was shaped before draws like the first time: at another size,
/// and next to text that runs right to left. Only with `WKS_BENCH_REAL_TEXT=1`
/// (the usual tests shape no text), so by hand after a change to the Linux
/// text system.
#[gpui::test]
fn words_kept_shaped_draw_as_new_ones(cx: &mut TestAppContext) {
    if std::env::var_os("WKS_BENCH_REAL_TEXT").is_none() {
        return;
    }
    let (_workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut shape = |text: &'static str, at: f32| -> Vec<(gpui::GlyphId, f32, usize)> {
        visual.update(|window, _| {
            let run = window.text_style().to_run(text.len());
            let line = window
                .text_system()
                .shape_line(text.into(), px(at), &[run], None);
            let glyphs = line.runs.iter().flat_map(|run| &run.glyphs);
            glyphs
                .map(|g| (g.id, f32::from(g.position.x) / at, g.index))
                .collect()
        })
    };
    let line = "office (a) 12:30, naïve ❤️ (b) [12] office";
    let first = shape(line, 10.);
    assert!(!first.is_empty());
    let hebrew = "שלום (a) 12:30 [12] (b)";
    let alone = shape(hebrew, 10.);
    for size in [20., 40.] {
        for (text, first) in [(line, &first), (hebrew, &alone)] {
            let again = shape(text, size);
            assert_eq!(again.len(), first.len());
            for (a, b) in again.iter().zip(first) {
                assert!(
                    a.0 == b.0 && a.2 == b.2 && (a.1 - b.1).abs() < 0.01,
                    "{text}: {a:?} was {b:?}"
                );
            }
        }
    }
}

/// Opt in as for `bench_long_chat`.
#[gpui::test]
fn bench_long_chat_heavy_parts(cx: &mut TestAppContext) {
    let Some(count) = std::env::var("WKS_NATIVE_BENCH_LONG_CHAT")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
    else {
        return;
    };
    let only = std::env::var("WKS_NATIVE_BENCH_ONLY").ok();
    let want = |name: &str| only.as_deref().is_none_or(|o| name.contains(o));
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.simulate_resize(size(px(1400.), px(1000.)));
    let sample = |label, times: usize, f: &mut dyn FnMut()| {
        let mut samples = Samples(label, vec![]);
        for _ in 0..times {
            let started = std::time::Instant::now();
            f();
            samples.1.push(started.elapsed().as_secs_f64() * 1000.);
        }
        samples.report();
    };
    let mut long = state("a");
    long.conversation.transcript = folded(turns(count));

    if want("type") {
        for (label, draft) in [
            ("type, empty draft", String::new()),
            ("type, 60KB draft", log(60_000, 90)),
            ("type, 60KB in one line", log(60_000, 0)),
        ] {
            show(&workspace, &mut visual, &long);
            visual.update(|window, cx| {
                workspace.update(cx, |this, cx| {
                    this.composer.update(cx, |input, cx| {
                        input.focus(window, cx);
                        input.set_value("", window, cx);
                        input.insert(draft.clone(), window, cx);
                    })
                })
            });
            visual.run_until_parked();
            // Not `simulate_input`, which adds two empty keystrokes, each
            // with a redraw of its own.
            sample(label, 60, &mut || visual.simulate_keystrokes("a"));
        }
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.composer
                    .update(cx, |input, cx| input.set_value("", window, cx))
            })
        });
    }
    if want("paste") {
        let mut view = reply(String::new());
        view.conversation.transcript = folded(items(
            json!([{"kind":"user_message","text":log(60_000, 90)}]),
        ));
        show(&workspace, &mut visual, &view);
        sample("60KB sent message, idle", 30, &mut || {
            redraw(&workspace, &mut visual)
        });
        view.conversation.transcript = folded(items(
            json!([{"kind":"user_message","text":log(60_000, 0)}]),
        ));
        show(&workspace, &mut visual, &state("b"));
        show(&workspace, &mut visual, &view);
        sample("60KB sent in one line, idle", 30, &mut || {
            redraw(&workspace, &mut visual)
        });
    }
    if want("turn") {
        for (label, simplified) in [
            ("stream after 600 edits", false),
            ("same, Simplified chat", true),
        ] {
            workspace.update(&mut visual, |this, _| {
                this.settings.simplified_chat = simplified
            });
            let mut view = state("a");
            Arc::make_mut(&mut view.sessions.roster)[0].mode = Some("responding".into());
            view.conversation.transcript = folded(long_turn(600));
            show(&workspace, &mut visual, &state("b"));
            show(&workspace, &mut visual, &view);
            sample(label, 60, &mut || {
                let transcript = &mut view.conversation.transcript;
                let seq = transcript.seq.unwrap() + 1;
                transcript.delta(
                    wks_native::conversation::transcript::Delta {
                        session_id: "a".into(),
                        seq,
                        items: items(json!([{"kind":"assistant_text","text":"More words. "}])),
                        ..Default::default()
                    },
                    true,
                );
                show(&workspace, &mut visual, &view);
            });
        }
        workspace.update(&mut visual, |this, _| this.settings.simplified_chat = false);
    }
    if want("calls") {
        // Calls that each stand alone, with a long brief and answer.
        let mut calls = vec![];
        for n in 0..12 {
            calls.extend(items(json!([
                {"kind":"tool_use","id":format!("s{n}"),"name":"Task","input":{
                    "description":format!("Review part {n}"),"prompt":log(20_000, 90)}},
                {"kind":"tool_result","tool_use_id":format!("s{n}"),"content":log(30_000, 90)},
            ])));
        }
        let mut view = state("a");
        view.conversation.transcript = folded(calls);
        show(&workspace, &mut visual, &state("b"));
        show(&workspace, &mut visual, &view);
        sample("12 subagent calls, idle", 30, &mut || {
            redraw(&workspace, &mut visual)
        });
    }
    if want("history") {
        for (label, view) in [
            ("History page, idle", with_history(turns(8))),
            ("History page of edits, idle", with_history(long_turn(49))),
        ] {
            show(&workspace, &mut visual, &view);
            open_history(&workspace, &mut visual, &view);
            assert!(workspace.read_with(&visual, |this, _| {
                this.screen == Screen::History && this.view.conversation.history.value.is_some()
            }));
            sample(label, 15, &mut || redraw(&workspace, &mut visual));
        }
        workspace.update(&mut visual, |this, _| this.screen = Screen::Conversation);
    }
    if want("child") {
        open_child(&workspace, &mut visual);
        sample("subagent transcript open, idle", 15, &mut || {
            redraw(&workspace, &mut visual)
        });
    }
    if want("diff") {
        open_diffs(&workspace, &mut visual);
        sample("turn diff, 20 files open, idle", 15, &mut || {
            redraw(&workspace, &mut visual)
        });
    }
}
