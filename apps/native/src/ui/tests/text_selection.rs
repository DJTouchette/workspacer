//! Where a drag puts the ends of a selection, and what that costs.
use super::long_chat::{code_block, drag, reply};
use super::*;
use gpui::{Pixels, Point, StyledText, TextLayout, point};
use gpui_component::text::{caret_chars_placed, caret_for_point};

/// The rule, asking the layout where each character is: a caret goes after
/// every character that precedes the point in reading order.
fn caret_by_every_character(text: &str, layout: &TextLayout, at: Point<Pixels>) -> usize {
    let (left, height) = (layout.bounds().left(), layout.line_height());
    let mut caret = 0;
    for (ix, c) in text.char_indices() {
        let end = ix + c.len_utf8();
        let Some(start) = layout.position_for_index(ix) else {
            continue;
        };
        // The index of a soft wrap reads as the end of the row above.
        let (origin, width) = match layout.position_for_index(end) {
            _ if c == '\n' => (start, px(0.)),
            Some(next) if next.y == start.y => (start, next.x - start.x),
            Some(next) => (point(left, next.y), next.x - left),
            None => (start, height / 2.),
        };
        let precedes = if origin.y + height <= at.y {
            true
        } else if at.y < origin.y {
            false
        } else {
            c != '\n' && origin.x + width / 2. <= at.x
        };
        if !precedes {
            break;
        }
        caret = end;
    }
    caret
}

/// Lines that wrap, are empty, hold wide, combining and right-to-left
/// characters, and end with and without a newline; points on every row, on
/// its edges, and outside the text on each side. A drag is two such points
/// in either order.
#[gpui::test]
fn carets_match_a_look_at_every_character(cx: &mut TestAppContext) {
    let texts = [
        String::new(),
        "\n".into(),
        "\n\n\nafter empty lines\n\n".into(),
        "one line that does not end".into(),
        "wrap this sentence of plain words more than once, please\nshort\n".into(),
        "    let 値 = \"漢字かな交じり文は幅が広い\"; // 😀 emoji 👩‍👩‍👧 family e\u{301}\n\tnext\n"
            .into(),
        "שלום עולם זה משפט ארוך שנשבר לשורות with English in it שוב\nمرحبا بالعالم\n".into(),
        format!("{}\n{}", "x".repeat(400), "word ".repeat(60)),
        "crlf line\r\nanother\r\n".into(),
        code_block(2000),
    ];
    let visual = cx.add_empty_window();
    let mut compared = 0;
    for text in &texts {
        for width in [40., 133., 260.5, 2000.] {
            let element = StyledText::new(text.clone());
            let layout = element.layout().clone();
            let origin = point(px(30.25), px(50.5));
            let space = size(
                gpui::AvailableSpace::Definite(px(width)),
                gpui::AvailableSpace::MinContent,
            );
            visual.draw(origin, space, |_, _| div().w(px(width)).child(element));
            let (bounds, row) = (layout.bounds(), layout.line_height());
            let rows = (bounds.size.height / row).round() as i32;
            // All rows of a short text, and a spread of a long one's.
            for step in (-3..=rows * 2 + 4).step_by((rows as usize / 12).max(1)) {
                for nudge in [0., 0.01, -0.01, 3.7] {
                    let y = bounds.top() + row * (step as f32 / 2.) + px(nudge);
                    for x in [-50., 0., 4., 37.3, width / 2., width - 1., width + 80.] {
                        let at = point(bounds.left() + px(x), y);
                        assert_eq!(
                            caret_for_point(text, &layout, at),
                            caret_by_every_character(text, &layout, at),
                            "{at:?} in {text:?} at width {width}"
                        );
                        compared += 1;
                    }
                }
            }
        }
    }
    assert!(compared > 10_000, "{compared} points");
}

/// A selection in a long code block is worked out on every frame; only the
/// characters by its two ends are placed for it, and what is copied is what
/// was dragged over, either way.
#[gpui::test]
fn a_selection_in_long_code_places_only_the_ends(cx: &mut TestAppContext) {
    let (workspace, mut visual, _commands, _updates) = fixture(cx);
    let code = code_block(57 * 1024);
    visual.update(|window, cx| {
        workspace.update(cx, |this, cx| {
            this.update_view(Arc::new(reply(code.clone())), window, cx)
        })
    });
    visual.run_until_parked();
    let copied = |visual: &mut VisualTestContext| {
        visual.simulate_keystrokes("secondary-c");
        visual.run_until_parked();
        let item = visual.read_from_clipboard();
        item.and_then(|item| item.text()).unwrap_or_default()
    };
    drag(&mut visual, (450., 200.), (520., 420.));
    let forward = copied(&mut visual);
    assert!(forward.lines().count() > 5, "{forward:?}");
    assert!(code.contains(&forward), "{forward:?}");
    let placed = caret_chars_placed();
    visual.update(|_, cx| workspace.update(cx, |_, cx| cx.notify()));
    visual.run_until_parked();
    let placed = caret_chars_placed() - placed;
    assert!((1..2000).contains(&placed), "{placed} characters placed");
    drag(&mut visual, (520., 420.), (450., 200.));
    assert_eq!(copied(&mut visual), forward);
}
