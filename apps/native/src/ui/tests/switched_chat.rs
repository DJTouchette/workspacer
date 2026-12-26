//! Reading the part of a conversation from before it switched provider: one
//! list row of hundreds of messages, laid out by guessed heights until they
//! show. The guesses are wrong here, and the reader must not notice.
use super::long_chat::{folded, switched, turns, wheel};
use super::*;
use gpui::{Bounds, Pixels};

fn show(workspace: &Entity<Workspace>, visual: &mut VisualTestContext, view: &View) {
    let view = Arc::new(view.clone());
    visual.update(|window, cx| workspace.update(cx, |this, cx| this.update_view(view, window, cx)));
    visual.run_until_parked();
}

/// Messages of very different heights for their length: prose, tables, code,
/// headings, lists and closed tool cards.
fn uneven() -> View {
    let mut items = turns(4);
    for n in 0..60 {
        let text = match n % 5 {
            0 => format!("# Heading {n}\n\n## Another\n\n### And another"),
            1 => "| a | b |\n|---|---|\n".to_owned() + &"| one | two |\n".repeat(n % 9 + 1),
            2 => format!("Word {n}. ").repeat(n * 3 + 1),
            3 => "- item\n".repeat(n % 17 + 1),
            _ => format!("Short {n}."),
        };
        items.push(Item {
            kind: "assistant_text".into(),
            text,
            ..Default::default()
        });
    }
    let mut view = switched(items);
    let said = |kind: &str, text: &str| Item {
        kind: kind.into(),
        text: text.into(),
        ..Default::default()
    };
    view.conversation.transcript = folded(vec![
        said("user_message", "Go on from there."),
        said("assistant_text", "I'll read what was done first."),
    ]);
    view
}

fn count(view: &View) -> usize {
    view.conversation.earlier.value.as_ref().unwrap().parts[0]
        .rows
        .len()
}

/// The rows of the earlier part painted since the bounds were cleared, with
/// where they are. They follow each other without a gap.
fn rows(visual: &mut VisualTestContext, count: usize) -> Vec<(usize, Bounds<Pixels>)> {
    let rows: Vec<_> = (0..count)
        .filter_map(|ix| {
            let selector: &'static str = Box::leak(format!("earlier-row-{ix}").into_boxed_str());
            Some((ix, visual.debug_bounds(selector)?))
        })
        .collect();
    for pair in rows.windows(2) {
        assert_eq!(pair[0].0 + 1, pair[1].0, "a row between was not painted");
        let gap = pair[1].1.top() - pair[0].1.bottom();
        assert!(gap.abs() <= px(1.), "{gap} between {pair:?}");
    }
    rows
}

/// Do `act`, then the rows as the first frame after it painted them. The
/// next frame paints them in the same places.
fn after(
    workspace: &Entity<Workspace>,
    visual: &mut VisualTestContext,
    count: usize,
    act: impl FnOnce(&mut VisualTestContext),
) -> Vec<(usize, Bounds<Pixels>)> {
    visual.update(|window, _| window.clear_debug_bounds());
    act(visual);
    let first = rows(visual, count);
    visual.update(|window, _| window.clear_debug_bounds());
    redraw(workspace, visual);
    let second = rows(visual, count);
    for (ix, bounds) in &second {
        let before = at(&first, *ix).unwrap_or_else(|| panic!("row {ix} came a frame late"));
        assert!(
            (before.top() - bounds.top()).abs() <= px(1.)
                && (before.bottom() - bounds.bottom()).abs() <= px(1.),
            "row {ix} settled a frame late: {before:?}, then {bounds:?}"
        );
    }
    first
}

fn redraw(workspace: &Entity<Workspace>, visual: &mut VisualTestContext) {
    visual.update(|_, cx| workspace.update(cx, |_, cx| cx.notify()));
    visual.run_until_parked();
}

/// Where the conversation's first message starts at the top of the reading
/// area: under the header, and under the line naming its day.
fn first_message_line(workspace: &Entity<Workspace>, visual: &mut VisualTestContext) -> Pixels {
    top_line(workspace, visual) + px(tokens::chat::MARKER_HEIGHT)
}

/// The top of the reading area, under the header.
fn top_line(workspace: &Entity<Workspace>, visual: &mut VisualTestContext) -> Pixels {
    workspace.read_with(visual, |this, _| {
        this.list.viewport_bounds().top() + this.header_bounds.size.height + px(16.)
    })
}

fn at(rows: &[(usize, Bounds<Pixels>)], ix: usize) -> Option<Bounds<Pixels>> {
    rows.iter()
        .find(|(n, _)| *n == ix)
        .map(|(_, bounds)| *bounds)
}

/// The first frame builds what shows, not every earlier message, and so does
/// each new width.
#[gpui::test]
fn opening_and_resizing_build_only_what_shows(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let view = switched(turns(40));
    let count = count(&view);
    assert!(count > 150);
    let built = gpui_component::blocks_built();
    show(&workspace, &mut visual, &view);
    let opened = gpui_component::blocks_built() - built;
    assert!((1..count).contains(&opened), "{opened} of {count} built");
    let built = gpui_component::blocks_built();
    for n in 1..=10 {
        visual.simulate_resize(size(px(1000. - 20. * n as f32), px(700.)));
        visual.run_until_parked();
    }
    let resized = (gpui_component::blocks_built() - built) / 10;
    assert!((1..count).contains(&resized), "{resized} of {count} built");
}

/// Scrolling up through messages that were never drawn moves what is on
/// screen by exactly the distance scrolled, in small and in large steps.
#[gpui::test]
fn scrolling_up_through_guessed_heights_never_jumps(cx: &mut TestAppContext) {
    // The small steps stop before the start: there are many.
    for (step, most) in [(37., 150), (160., 150), (410., 400)] {
        let (workspace, mut visual, _commands, _updates) = fixture(cx);
        let view = uneven();
        let count = count(&view);
        show(&workspace, &mut visual, &view);
        let line = first_message_line(&workspace, &mut visual);
        let mut before = after(&workspace, &mut visual, count, |visual| wheel(visual, step));
        let mut compared = 0;
        let mut steps = 0;
        while at(&before, 0).is_none_or(|row| row.top() < line - px(1.)) {
            if steps == most {
                assert!(step < 400., "never reached the first message");
                break;
            }
            steps += 1;
            let now = after(&workspace, &mut visual, count, |visual| wheel(visual, step));
            assert!(!now.is_empty() || before.is_empty(), "nothing painted");
            // The start of the conversation stops the scroll short.
            let stopped = at(&now, 0).is_some_and(|row| (row.top() - line).abs() <= px(1.));
            for (ix, was) in before.iter().filter(|_| !stopped) {
                let Some(is) = at(&now, *ix) else { continue };
                let moved = is.top() - was.top();
                assert!(
                    (moved - px(step)).abs() <= px(1.5),
                    "row {ix} moved {moved} for a {step} step"
                );
                compared += 1;
            }
            before = now;
        }
        assert!(compared > 20, "{compared} rows compared");
    }
}

/// A new width wraps every message again; the message being read stays, as
/// far through it as the reader was.
#[gpui::test]
fn resizing_keeps_the_message_being_read(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let view = uneven();
    let count = count(&view);
    show(&workspace, &mut visual, &view);
    let line = top_line(&workspace, &mut visual);
    let mut widths = [980., 900., 760., 720., 1000., 1300., 740., 1000.]
        .iter()
        .cycle();
    for scrolled in [900., 700., 1300., 2100.] {
        let mut before = after(&workspace, &mut visual, count, |visual| {
            wheel(visual, scrolled)
        });
        for _ in 0..6 {
            let reading = |rows: &[(usize, Bounds<Pixels>)]| {
                rows.iter()
                    .find(|(_, row)| row.bottom() > line + px(1.))
                    .map(|(ix, row)| (*ix, (line - row.top()) / row.size.height))
                    .unwrap()
            };
            let (ix, through) = reading(&before);
            let width = *widths.next().unwrap();
            let now = after(&workspace, &mut visual, count, |visual| {
                visual.simulate_resize(size(px(width), px(700.)));
                visual.run_until_parked();
            });
            let row = at(&now, ix).unwrap_or_else(|| panic!("row {ix} left at {width}"));
            let expected = line - row.size.height * through;
            assert!(
                (row.top() - expected).abs() <= px(3.),
                "row {ix} at {width}: {row:?}, expected its top at {expected}"
            );
            before = now;
        }
    }
}

fn stream(view: &mut View, text: &str) {
    let transcript = &mut view.conversation.transcript;
    let seq = transcript.seq.unwrap() + 1;
    transcript.delta(
        wks_native::conversation::transcript::Delta {
            session_id: "a".into(),
            seq,
            items: vec![Item {
                kind: "assistant_text".into(),
                text: text.into(),
                ..Default::default()
            }],
            ..Default::default()
        },
        true,
    );
}

/// At the bottom the newest text stays in view while a reply streams in and
/// the window changes size; scrolled up, a streaming reply moves nothing.
#[gpui::test]
fn a_streaming_reply_follows_only_at_the_bottom(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = uneven();
    let count = count(&view);
    show(&workspace, &mut visual, &view);
    let last = visual.debug_bounds("last-transcript-row").unwrap();
    let mut seen = 0;
    for n in 0..30 {
        if n % 10 == 1 {
            // Looked at before the next update, which goes to the end anyway.
            visual.update(|window, _| window.clear_debug_bounds());
            visual.simulate_resize(size(px(980. - n as f32 * 8.), px(700.)));
            visual.run_until_parked();
            let resized = visual.debug_bounds("last-transcript-row").unwrap();
            assert!(
                (resized.bottom() - last.bottom()).abs() <= px(1.),
                "resize {n}: {resized:?}, was {last:?}"
            );
        }
        stream(&mut view, "The next step checks the callers.\n\n");
        visual.update(|window, _| window.clear_debug_bounds());
        show(&workspace, &mut visual, &view);
        let earlier = visual.debug_bounds("earlier-parts");
        seen += usize::from(earlier.is_some_and(|earlier| earlier.bottom() > px(0.)));
        let now = visual.debug_bounds("last-transcript-row").unwrap();
        assert!(
            (now.bottom() - last.bottom()).abs() <= px(1.),
            "update {n}: {now:?}, was {last:?}"
        );
    }
    assert!(seen > 0, "the earlier part showed at first");
    let mut before = Vec::new();
    for _ in 0..8 {
        before = after(&workspace, &mut visual, count, |visual| wheel(visual, 300.));
    }
    assert!(before.len() > 1);
    for _ in 0..10 {
        stream(&mut view, "And then some more of it.\n\n");
        let now = after(&workspace, &mut visual, count, |visual| {
            show(&workspace, visual, &view)
        });
        for (ix, was) in &before {
            let is = at(&now, *ix).unwrap_or_else(|| panic!("row {ix} left"));
            assert!((is.top() - was.top()).abs() <= px(1.), "row {ix} moved");
        }
        before = now;
    }
}

/// Going to a message puts it at the top, wherever the reader was and
/// whatever was measured on the way.
#[gpui::test]
fn jumping_lands_on_the_message(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let mut view = uneven();
    let count = count(&view);
    // Enough after the switch for a message to reach the top.
    let mut own = turns(4);
    own.truncate(30);
    view.conversation.transcript = folded(own);
    show(&workspace, &mut visual, &view);
    let line = first_message_line(&workspace, &mut visual);
    let jump = |visual: &mut VisualTestContext, item_ix| {
        visual.update(|_, cx| {
            workspace.update(cx, |this, cx| {
                this.pause_follow();
                this.list.scroll_to(gpui::ListOffset {
                    item_ix,
                    offset_in_item: px(0.),
                });
                cx.notify();
            })
        });
        visual.run_until_parked();
    };
    for scrolled in [0., 260., 3000.] {
        let rows = after(&workspace, &mut visual, count, |visual| jump(visual, 0));
        let first = at(&rows, 0).expect("the first message shows");
        assert!((first.top() - line).abs() <= px(1.), "{first:?}");
        after(&workspace, &mut visual, count, |visual| {
            wheel(visual, -scrolled)
        });
        let rows = after(&workspace, &mut visual, count, |visual| jump(visual, 1));
        assert!(rows.is_empty(), "the earlier part is above");
        let top = workspace.read_with(&visual, |this, _| {
            let bounds = this.list.bounds_for_item(1).unwrap();
            let top = this.list.logical_scroll_top();
            assert_eq!((top.item_ix, top.offset_in_item), (1, px(0.)));
            bounds.top() - this.list.viewport_bounds().top()
        });
        assert_eq!(top, px(0.));
    }
}
