//! What a long conversation costs the window: opening it, repainting it
//! unchanged, scrolling its history, a reply streaming in at its end and
//! opening a card. `make bench-native-long-chat`.
use super::*;

/// One request and what an agent did for it: prose with code and a table,
/// commands with long output, edits, a pasted log and now and then a long
/// report. About ten items a turn.
pub(super) fn turns(count: usize) -> Vec<Item> {
    let output = (1..=120)
        .map(|n| format!("{n:>4} test module_{n}::case_{n} ... ok (src/module_{n}.rs:{n})"))
        .collect::<Vec<_>>()
        .join("\n");
    let code = (1..=40)
        .map(|n| format!("    let value_{n} = compute({n}).context(\"step {n}\")?;"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut items = Vec::new();
    // Told as if it were noon, these times would pass midnight in some minute
    // of the real day, and a line for the new day would show between the rows.
    let mut at = 1_790_000_000_000i64 - crate::ui::conversation::lines::to_noon();
    let mut push = |value: serde_json::Value| {
        at += 1000;
        let mut item: Item = serde_json::from_value(value).unwrap();
        item.timestamp = chrono::DateTime::from_timestamp_millis(at).map(|t| t.to_rfc3339());
        items.push(item);
    };
    for i in 0..count {
        use serde_json::json;
        let ask = if i % 5 == 0 {
            format!("This failed on CI, please look:\n\n{output}")
        } else {
            format!("Step {i}: review the next module and report regressions.")
        };
        push(json!({"kind":"user_message","text":ask}));
        push(
            json!({"kind":"assistant_text","text":format!("I'll look at `src/module_{i}.rs` first.")}),
        );
        for (n, name, input) in [
            (0, "Read", json!({"file_path":format!("src/module_{i}.rs")})),
            (
                1,
                "Bash",
                json!({"command":format!("cargo test -p module_{i} -- --nocapture"),"description":"Run the module's tests"}),
            ),
            (
                2,
                "Edit",
                json!({"file_path":format!("src/module_{i}.rs"),"old_string":code,"new_string":code.replace("compute", "compute_checked")}),
            ),
        ] {
            let id = format!("t{i}-{n}");
            push(json!({"kind":"tool_use","id":id,"name":name,"input":input}));
            push(json!({"kind":"tool_result","tool_use_id":id,"content":output}));
        }
        let report = format!(
            "## Module {i}\n\nThe change keeps **ordering** stable and adds `compute_checked` in src/module_{i}.rs:12.\n\n- Callers updated\n- Tests cover the error path\n\n```rust\nfn module_{i}() -> Result<()> {{\n{code}\n    Ok(())\n}}\n```\n\n| Check | Result |\n|---|---|\n| unit | pass |\n| clippy | pass |\n"
        );
        push(
            json!({"kind":"assistant_text","text":report.repeat(if i % 10 == 9 { 6 } else { 1 })}),
        );
    }
    items
}

pub(super) fn folded(items: Vec<Item>) -> Transcript {
    let mut transcript = Transcript::default();
    transcript.snapshot(ConversationSnapshot {
        seq: items.len() as u64,
        first_seq: 1,
        items,
    });
    transcript
}

pub(super) fn reply(text: String) -> View {
    let mut view = state("a");
    view.conversation.transcript = folded(vec![Item {
        kind: "assistant_text".into(),
        text,
        ..Default::default()
    }]);
    view
}

/// A conversation switched to another provider: `earlier` was said before
/// the switch, and shows above its own first row.
pub(super) fn switched(earlier: Vec<Item>) -> View {
    use wks_native::conversation::state::{EarlierPart, EarlierParts};
    let mut view = state("a");
    view.conversation.transcript = folded(turns(1)[..2].to_vec());
    Arc::make_mut(&mut view.sessions.roster)[0].continues_from = "z".into();
    let rows = folded(earlier).rows;
    view.conversation.earlier.value = Some(Arc::new(EarlierParts {
        session: "a".into(),
        parts: vec![EarlierPart {
            session: "z".into(),
            rows: rows.iter().map(|row| row.as_ref().clone()).collect(),
            omitted: false,
        }],
    }));
    view
}

fn paragraphs(count: usize) -> String {
    (1..=count)
        .map(|n| format!("Paragraph {n} calls `step_{n}` and goes on."))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// One fenced block of about `bytes` of code.
pub(super) fn code_block(bytes: usize) -> String {
    let mut code = String::from("```rust\n");
    for n in 1.. {
        if code.len() >= bytes {
            break;
        }
        code += &format!("    let value_{n} = compute({n}).context(\"step {n}\")?;\n");
    }
    code + "```\n"
}

/// Select by dragging between two window positions.
pub(super) fn drag(visual: &mut VisualTestContext, from: (f32, f32), to: (f32, f32)) {
    let at = |(x, y)| gpui::point(px(x), px(y));
    let none = gpui::Modifiers::default();
    visual.simulate_mouse_down(at(from), gpui::MouseButton::Left, none);
    visual.run_until_parked();
    visual.simulate_mouse_move(at(to), Some(gpui::MouseButton::Left), none);
    visual.run_until_parked();
    visual.simulate_mouse_up(at(to), gpui::MouseButton::Left, none);
    visual.run_until_parked();
}

/// Every paragraph has one code span, and each drawn one paints one fill.
fn spans_drawn(workspace: &Entity<Workspace>, visual: &mut VisualTestContext) -> usize {
    let color = workspace.read_with(visual, |this, _| {
        gpui::Hsla::from(rgb(this.palette().code_inline))
    });
    visual.update(|window, _| {
        window
            .rendered_fills()
            .into_iter()
            .filter(|(_, fill)| *fill == color)
            .count()
    })
}

fn column(visual: &mut VisualTestContext) -> gpui::Bounds<gpui::Pixels> {
    visual.debug_bounds("chat-content-column").unwrap()
}

pub(super) fn wheel(visual: &mut VisualTestContext, distance: f32) {
    visual.simulate_event(gpui::ScrollWheelEvent {
        position: gpui::point(px(600.), px(300.)),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(distance))),
        ..Default::default()
    });
    visual.run_until_parked();
}

/// A reply many screens tall costs what shows of it, takes the room it
/// always took, and draws whatever is scrolled to in that same frame.
#[gpui::test]
fn a_tall_reply_draws_only_the_blocks_in_view(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let show = |visual: &mut VisualTestContext, view: View| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
        });
        visual.run_until_parked();
    };
    let redraw = |visual: &mut VisualTestContext| {
        visual.update(|_, cx| workspace.update(cx, |_, cx| cx.notify()));
        visual.run_until_parked();
    };
    show(&mut visual, reply(paragraphs(300)));
    let whole = column(&mut visual);
    let below = visual.debug_bounds("last-transcript-row").unwrap();
    let built = gpui_component::blocks_built();
    redraw(&mut visual);
    let built = gpui_component::blocks_built() - built;
    assert!((1..60).contains(&built), "{built} of 300 paragraphs built");
    assert!(spans_drawn(&workspace, &mut visual) > 3);
    assert_eq!(column(&mut visual), whole, "nothing moved");
    assert_eq!(visual.debug_bounds("last-transcript-row").unwrap(), below);
    // A jump far past anything drawn before it is not blank.
    wheel(&mut visual, 4000.);
    assert!(spans_drawn(&workspace, &mut visual) > 3);
    assert_eq!(column(&mut visual).size, whole.size);
    // Another width wraps the text again: the old heights are not used.
    visual.simulate_resize(size(px(500.), px(700.)));
    visual.run_until_parked();
    let narrow = column(&mut visual).size;
    redraw(&mut visual);
    assert_eq!(column(&mut visual).size, narrow);
    visual.simulate_resize(size(px(1000.), px(700.)));
    visual.run_until_parked();
    assert_eq!(column(&mut visual).size, whole.size);
    // A reply that grows at its end takes exactly the room it would whole.
    show(&mut visual, reply(paragraphs(320)));
    std::thread::sleep(std::time::Duration::from_millis(120));
    visual.run_until_parked();
    redraw(&mut visual);
    let grown = column(&mut visual).size;
    show(&mut visual, state("b"));
    show(&mut visual, reply(paragraphs(320)));
    assert_eq!(grown, column(&mut visual).size);
    assert!(grown.height > whole.size.height);
}

/// What was said before a provider switch is one list row however long it
/// is; only the messages of it that show are drawn.
#[gpui::test]
fn the_part_before_a_switch_draws_only_what_shows(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let said = (1..=200)
        .map(|n| Item {
            kind: "assistant_text".into(),
            text: format!("Message {n} calls `step_{n}`."),
            ..Default::default()
        })
        .collect();
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(switched(said)), window, cx)
        })
    });
    visual.run_until_parked();
    let whole = visual.debug_bounds("earlier-parts").unwrap();
    // A jump far past anything drawn before is not blank.
    wheel(&mut visual, 6000.);
    let moved = visual.debug_bounds("earlier-parts").unwrap();
    assert_eq!(moved.size, whole.size);
    assert!(moved.top() < px(-1000.) && moved.bottom() > px(1000.));
    assert!(spans_drawn(&workspace, &mut visual) > 3);
    let built = gpui_component::blocks_built();
    visual.update(|_, cx| workspace.update(cx, |_, cx| cx.notify()));
    visual.run_until_parked();
    let built = gpui_component::blocks_built() - built;
    assert!((1..60).contains(&built), "{built} of 200 messages built");
    assert_eq!(visual.debug_bounds("earlier-parts").unwrap(), moved);
}

/// Blocks whose height is a fraction of a pixel round differently on their
/// own than in their column; that must not move the text or ask for frames.
#[gpui::test]
fn fractional_blocks_stay_where_they_were_laid_out(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let code = "```text\none\ntwo\nthree\n```\n\nThen `more`.\n\n".repeat(60);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.settings.text_size = 15;
            this.update_view(Arc::new(reply(code)), window, cx)
        })
    });
    visual.run_until_parked();
    let whole = column(&mut visual).size;
    for _ in 0..40 {
        wheel(&mut visual, 150.);
        assert_eq!(column(&mut visual).size, whole);
    }
}

/// A selection reaches the blocks between its ends though they are off
/// screen by the time it is copied.
#[gpui::test]
fn a_selection_in_a_tall_reply_keeps_what_scrolled_off(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(reply(paragraphs(300))), window, cx)
        })
    });
    visual.run_until_parked();
    wheel(&mut visual, 3000.);
    let at = gpui::point(column(&mut visual).left() + px(40.), px(400.));
    let none = gpui::Modifiers::default();
    visual.simulate_mouse_down(at, gpui::MouseButton::Left, none);
    visual.run_until_parked();
    wheel(&mut visual, 2000.);
    visual.simulate_mouse_move(at, Some(gpui::MouseButton::Left), none);
    visual.run_until_parked();
    visual.simulate_mouse_up(at, gpui::MouseButton::Left, none);
    visual.run_until_parked();
    visual.simulate_keystrokes("secondary-c");
    visual.run_until_parked();
    let copied = visual
        .read_from_clipboard()
        .and_then(|item| item.text())
        .unwrap_or_default();
    let numbers: Vec<usize> = copied
        .split("Paragraph ")
        .skip(1)
        .filter_map(|p| p.split(' ').next()?.parse().ok())
        .collect();
    assert!(numbers.len() > 30, "{} paragraphs copied", numbers.len());
    assert!(
        numbers.windows(2).all(|pair| pair[1] == pair[0] + 1),
        "a gap in what was copied: {numbers:?}"
    );
}

/// Scrolling back over messages, and returning to a conversation, show text
/// that was already parsed; text that changed meanwhile is never shown stale.
#[gpui::test]
fn text_seen_a_moment_ago_is_not_parsed_again(cx: &mut TestAppContext) {
    use gpui_component::text::parsed_while_drawing;
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let show = |visual: &mut VisualTestContext, view: View| {
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.update_view(Arc::new(view), window, cx))
        });
        visual.run_until_parked();
    };
    let mut chat = state("a");
    chat.conversation.transcript = folded(turns(6));
    show(&mut visual, chat.clone());
    for _ in 0..10 {
        wheel(&mut visual, 150.);
    }
    let parsed = parsed_while_drawing();
    for _ in 0..10 {
        wheel(&mut visual, -150.);
    }
    show(&mut visual, state("b"));
    show(&mut visual, chat);
    assert_eq!(parsed_while_drawing(), parsed);
    show(&mut visual, reply(paragraphs(3)));
    let short = column(&mut visual).size.height;
    show(&mut visual, state("b"));
    show(&mut visual, reply(paragraphs(30)));
    assert!(column(&mut visual).size.height > short * 5.);
}

pub(super) struct Samples(pub &'static str, pub Vec<f64>);
impl Samples {
    pub(super) fn report(mut self) {
        self.1.sort_by(f64::total_cmp);
        let at = |p: usize| self.1[(self.1.len() - 1) * p / 100];
        println!(
            "bench_long_chat {:<28} n={:<4} p50 {:>8.2}ms p95 {:>8.2}ms max {:>8.2}ms",
            self.0,
            self.1.len(),
            at(50),
            at(95),
            at(100)
        );
    }
}

/// Opt in with `WKS_NATIVE_BENCH_LONG_CHAT=turns` and `--nocapture`; with
/// `WKS_BENCH_REAL_TEXT=1` text is shaped and wrapped as in a real window
/// (Linux). No GPU either way.
#[gpui::test]
fn bench_long_chat(cx: &mut TestAppContext) {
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
    let mut long = state("a");
    let started = std::time::Instant::now();
    long.conversation.transcript = folded(turns(count));
    println!(
        "bench_long_chat fold {:.2}ms, {} rows, {} text bytes",
        started.elapsed().as_secs_f64() * 1000.,
        long.conversation.transcript.rows.len(),
        long.conversation.transcript.bytes
    );
    let mut short = state("b");
    short.conversation.transcript = folded(turns(1)[..2].to_vec());
    let show = |visual: &mut VisualTestContext, view: &View| {
        let view = Arc::new(view.clone());
        let started = std::time::Instant::now();
        visual.update(|window, cx| {
            workspace.update(cx, |this, cx| this.update_view(view, window, cx))
        });
        visual.run_until_parked();
        started.elapsed().as_secs_f64() * 1000.
    };
    let ms = |f: &mut dyn FnMut()| {
        let started = std::time::Instant::now();
        f();
        started.elapsed().as_secs_f64() * 1000.
    };

    if want("base") {
        // What everything but the chat costs.
        show(&mut visual, &short);
        let mut base = Samples("idle frame, two-line chat", vec![]);
        for _ in 0..60 {
            base.1.push(ms(&mut || {
                visual.update(|_, cx| workspace.update(cx, |_, cx| cx.notify()));
                visual.run_until_parked();
            }));
        }
        base.report();
    }
    if want("open") {
        let mut open = Samples("open", vec![]);
        for _ in 0..15 {
            show(&mut visual, &short);
            open.1.push(show(&mut visual, &long));
        }
        open.report();
    }
    show(&mut visual, &long);
    if want("idle") {
        let mut idle = Samples("idle frame", vec![]);
        for _ in 0..60 {
            idle.1.push(ms(&mut || {
                visual.update(|_, cx| workspace.update(cx, |_, cx| cx.notify()));
                visual.run_until_parked();
            }));
        }
        idle.report();
        let mut same = Samples("republish, nothing new", vec![]);
        for _ in 0..60 {
            same.1.push(show(&mut visual, &long));
        }
        same.report();
    }
    if want("scroll") {
        // Up through history and back over it, a 60px step a frame.
        for (name, delta) in [("scroll up", 60.), ("scroll back down", -60.)] {
            let mut scroll = Samples(name, vec![]);
            for _ in 0..600 {
                scroll.1.push(ms(&mut || {
                    visual.simulate_event(gpui::ScrollWheelEvent {
                        position: gpui::point(px(900.), px(300.)),
                        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(delta))),
                        ..Default::default()
                    });
                    visual.run_until_parked();
                }));
            }
            scroll.report();
        }
    }
    if want("stream") {
        // One reply growing to ~60KB by one publish at a time.
        let mut view = long.clone();
        let paragraph = "The next step checks `compute_checked` in src/module_3.rs:12 and keeps **ordering** stable. ";
        let mut stream = Samples("stream a long reply", vec![]);
        for n in 0..300 {
            let transcript = &mut view.conversation.transcript;
            let seq = transcript.seq.unwrap() + 1;
            transcript.delta(
                wks_native::conversation::transcript::Delta {
                    session_id: "a".into(),
                    seq,
                    items: vec![Item {
                        kind: "assistant_text".into(),
                        text: if n % 5 == 4 {
                            format!("{paragraph}\n\n")
                        } else {
                            paragraph.repeat(2)
                        },
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                true,
            );
            stream.1.push(show(&mut visual, &view));
            visual
                .executor()
                .advance_clock(std::time::Duration::from_millis(33));
        }
        stream.report();
    }
    if want("earlier") {
        let view = switched(turns(40));
        let mut first = Samples("switched chat, first frame", vec![]);
        for _ in 0..5 {
            show(&mut visual, &short);
            first.1.push(show(&mut visual, &view));
        }
        first.report();
        let mut idle = Samples("switched chat, idle frame", vec![]);
        for _ in 0..30 {
            idle.1.push(ms(&mut || {
                visual.update(|_, cx| workspace.update(cx, |_, cx| cx.notify()));
                visual.run_until_parked();
            }));
        }
        idle.report();
        // Every step is a width no height is known for.
        let mut resize = Samples("switched chat, resize step", vec![]);
        for n in 0..40 {
            resize.1.push(ms(&mut || {
                visual.simulate_resize(size(px(1000. - 6. * n as f32), px(1000.)));
                visual.run_until_parked();
            }));
        }
        resize.report();
        visual.simulate_resize(size(px(1400.), px(1000.)));
        let mut up = Samples("switched chat, scroll up", vec![]);
        for _ in 0..200 {
            up.1.push(ms(&mut || wheel(&mut visual, 60.)));
        }
        up.report();
    }
    if want("select") {
        for (kb, plain, selected) in [
            (12, "12KB code, idle", "12KB code, text selected"),
            (57, "57KB code, idle", "57KB code, text selected"),
        ] {
            show(&mut visual, &reply(code_block(kb * 1024)));
            let idle = |visual: &mut VisualTestContext, label| {
                let mut idle = Samples(label, vec![]);
                for _ in 0..30 {
                    idle.1.push(ms(&mut || {
                        visual.update(|_, cx| workspace.update(cx, |_, cx| cx.notify()));
                        visual.run_until_parked();
                    }));
                }
                idle.report();
            };
            idle(&mut visual, plain);
            drag(&mut visual, (500., 300.), (700., 500.));
            idle(&mut visual, selected);
        }
    }
    if want("cards") {
        // One agent run of 300 calls; a card holds at most twelve of them.
        let run: Vec<Item> = turns(100)
            .into_iter()
            .filter(|item| item.kind.starts_with("tool"))
            .collect();
        let mut view = state("a");
        view.conversation.transcript = folded(run);
        let idle = |visual: &mut VisualTestContext, label| {
            let mut idle = Samples(label, vec![]);
            for _ in 0..30 {
                idle.1.push(ms(&mut || {
                    visual.update(|_, cx| workspace.update(cx, |_, cx| cx.notify()));
                    visual.run_until_parked();
                }));
            }
            idle.report();
        };
        show(&mut visual, &view);
        idle(&mut visual, "300-step run, steps closed");
        let mut toggle = Samples("open one step", vec![]);
        let steps: Vec<_> = view
            .conversation
            .transcript
            .rows
            .iter()
            .rev()
            .take(6)
            .cloned()
            .collect();
        for row in &steps {
            let id = crate::ui::conversation::tools::identity(row);
            toggle.1.push(ms(&mut || {
                visual.update(|_, cx| {
                    workspace.update(cx, |this, cx| {
                        this.tool_expansion.insert(id.clone(), true);
                        this.list.splice(0..1, 1);
                        cx.notify();
                    })
                });
                visual.run_until_parked();
            }));
        }
        toggle.report();
        idle(&mut visual, "300-step run, 6 steps open");
    }
}
