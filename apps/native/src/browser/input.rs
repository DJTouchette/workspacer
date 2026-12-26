//! What the user does to a page: pointer, wheel, keys and text, in page
//! coordinates and with the names browsers use for keys.
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MouseKind {
    Move,
    Down,
    Up,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Button {
    Left,
    Middle,
    Right,
}

/// One input event, as `browser.input` takes it.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Input {
    Mouse {
        kind: MouseKind,
        x: f32,
        y: f32,
        #[serde(skip_serializing_if = "Option::is_none")]
        button: Option<Button>,
        #[serde(skip_serializing_if = "is_zero")]
        clicks: u8,
        #[serde(skip_serializing_if = "is_zero")]
        modifiers: u8,
    },
    Wheel {
        x: f32,
        y: f32,
        dx: f32,
        dy: f32,
        #[serde(skip_serializing_if = "is_zero")]
        modifiers: u8,
    },
    /// A press and its release.
    Key {
        key: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(skip_serializing_if = "is_zero")]
        modifiers: u8,
    },
    /// A paste, or what an input method made.
    Text { text: String },
}

fn is_zero(value: &u8) -> bool {
    *value == 0
}

/// The keys held, as the DevTools protocol counts them.
pub fn modifiers(alt: bool, control: bool, meta: bool, shift: bool) -> u8 {
    u8::from(alt) | u8::from(control) << 1 | u8::from(meta) << 2 | u8::from(shift) << 3
}

/// A key press for the page. `key` is GPUI's name for the key, `typed` what
/// it types. `None` for a key a page has no use for (a modifier alone).
pub fn key(key: &str, typed: Option<&str>, modifiers: u8) -> Option<Input> {
    let named = match key {
        "enter" => "Enter",
        "tab" => "Tab",
        "escape" => "Escape",
        "backspace" => "Backspace",
        "delete" => "Delete",
        "insert" => "Insert",
        "up" => "ArrowUp",
        "down" => "ArrowDown",
        "left" => "ArrowLeft",
        "right" => "ArrowRight",
        "home" => "Home",
        "end" => "End",
        "pageup" => "PageUp",
        "pagedown" => "PageDown",
        "space" => " ",
        "menu" => "ContextMenu",
        "shift" | "control" | "alt" | "platform" | "cmd" | "super" | "function" | "" => {
            return None;
        }
        _ => "",
    };
    // Control, Alt and Meta make a command of a letter; what it would have
    // typed is not text then. AltGr types: it arrives as text with no Alt.
    let command = modifiers & 0b0111 != 0;
    let typed = typed.filter(|text| !text.is_empty() && !text.chars().any(char::is_control));
    let (name, text) = match named {
        "Enter" => ("Enter".to_owned(), Some("\r".to_owned())),
        " " => (" ".to_owned(), (!command).then(|| " ".to_owned())),
        "" => {
            let function_key = key.len() > 1
                && key.starts_with('f')
                && key[1..].bytes().all(|b| b.is_ascii_digit());
            if function_key {
                (key.to_uppercase(), None)
            } else {
                let shown = typed.map_or_else(
                    || {
                        if modifiers & 0b1000 != 0 {
                            key.to_uppercase()
                        } else {
                            key.to_owned()
                        }
                    },
                    str::to_owned,
                );
                let text = typed.filter(|_| !command).map(str::to_owned);
                (shown, text)
            }
        }
        named => (named.to_owned(), None),
    };
    Some(Input::Key {
        key: name,
        text,
        modifiers,
    })
}

/// Events held while the hub has not answered the last batch. More than this
/// and the hub is not keeping up: the oldest are kept, so that a press is
/// never lost while its release arrives.
const MAX_QUEUED: usize = 512;
/// Text held the same way.
const MAX_TEXT: usize = 1024 * 1024;
/// Events sent in one call.
const MAX_BATCH: usize = 64;

/// Input on its way to one browser, in order. A pointer that moves on
/// replaces where it was; only the last place matters to the page.
#[derive(Debug, Default)]
pub struct Queue {
    events: std::collections::VecDeque<Input>,
    text: usize,
}

impl Queue {
    /// `false` when the queue is full and the event was not taken.
    pub fn push(&mut self, event: Input) -> bool {
        match (self.events.back_mut(), &event) {
            (
                Some(
                    last @ Input::Mouse {
                        kind: MouseKind::Move,
                        ..
                    },
                ),
                Input::Mouse {
                    kind: MouseKind::Move,
                    ..
                },
            ) => {
                *last = event;
                return true;
            }
            (
                Some(Input::Wheel {
                    x,
                    y,
                    dx,
                    dy,
                    modifiers,
                }),
                Input::Wheel {
                    x: to_x,
                    y: to_y,
                    dx: more_x,
                    dy: more_y,
                    modifiers: held,
                },
            ) if modifiers == held => {
                (*x, *y) = (*to_x, *to_y);
                *dx += more_x;
                *dy += more_y;
                return true;
            }
            _ => {}
        }
        let text = match &event {
            Input::Text { text } => text.len(),
            _ => 0,
        };
        if self.events.len() >= MAX_QUEUED || self.text + text > MAX_TEXT {
            return false;
        }
        self.text += text;
        self.events.push_back(event);
        true
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    pub fn take(&mut self) -> Vec<Input> {
        let batch: Vec<_> = self
            .events
            .drain(..self.events.len().min(MAX_BATCH))
            .collect();
        self.text -= batch
            .iter()
            .map(|event| match event {
                Input::Text { text } => text.len(),
                _ => 0,
            })
            .sum::<usize>();
        batch
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn mouse(kind: MouseKind, x: f32) -> Input {
        Input::Mouse {
            kind,
            x,
            y: 5.,
            button: None,
            clicks: 0,
            modifiers: 0,
        }
    }

    #[test]
    fn events_are_what_the_contract_names() {
        let click = Input::Mouse {
            kind: MouseKind::Down,
            x: 1.5,
            y: 2.,
            button: Some(Button::Left),
            clicks: 2,
            modifiers: modifiers(false, true, false, true),
        };
        assert_eq!(
            json!([
                click,
                mouse(MouseKind::Move, 3.),
                Input::Text { text: "hé".into() }
            ]),
            json!([
                {"type":"mouse","kind":"down","x":1.5,"y":2.0,"button":"left","clicks":2,"modifiers":10},
                {"type":"mouse","kind":"move","x":3.0,"y":5.0},
                {"type":"text","text":"hé"}
            ])
        );
    }

    #[test]
    fn keys_have_the_names_pages_expect() {
        let press = |name: &str, typed: Option<&str>, held| {
            json!(key(name, typed, held).expect("a key for the page"))
        };
        assert_eq!(
            press("a", Some("a"), 0),
            json!({"type":"key","key":"a","text":"a"})
        );
        assert_eq!(
            press("a", Some("A"), 8),
            json!({"type":"key","key":"A","text":"A","modifiers":8})
        );
        // A command types nothing.
        assert_eq!(
            press("a", None, 2),
            json!({"type":"key","key":"a","modifiers":2})
        );
        assert_eq!(
            press("enter", Some("\n"), 0),
            json!({"type":"key","key":"Enter","text":"\r"})
        );
        assert_eq!(
            press("space", Some(" "), 0),
            json!({"type":"key","key":" ","text":" "})
        );
        assert_eq!(
            press("left", None, 0),
            json!({"type":"key","key":"ArrowLeft"})
        );
        assert_eq!(press("f5", None, 0), json!({"type":"key","key":"F5"}));
        // What an input method or a layout made of the key.
        assert_eq!(
            press("e", Some("é"), 0),
            json!({"type":"key","key":"é","text":"é"})
        );
        assert_eq!(key("shift", None, 8), None);
    }

    #[test]
    fn moves_and_scrolling_are_joined_but_never_past_a_press() {
        let mut queue = Queue::default();
        for x in 0..200 {
            assert!(queue.push(mouse(MouseKind::Move, x as f32)));
        }
        queue.push(mouse(MouseKind::Down, 199.));
        queue.push(mouse(MouseKind::Move, 210.));
        queue.push(mouse(MouseKind::Move, 220.));
        queue.push(mouse(MouseKind::Up, 220.));
        let wheel = |dy| Input::Wheel {
            x: 1.,
            y: 1.,
            dx: 0.,
            dy,
            modifiers: 0,
        };
        queue.push(wheel(10.));
        queue.push(wheel(15.));
        assert_eq!(
            queue.take(),
            [
                mouse(MouseKind::Move, 199.),
                mouse(MouseKind::Down, 199.),
                mouse(MouseKind::Move, 220.),
                mouse(MouseKind::Up, 220.),
                wheel(25.),
            ]
        );
        assert!(queue.is_empty());
    }

    #[test]
    fn a_stuck_hub_cannot_grow_the_queue_without_bound() {
        let mut queue = Queue::default();
        let taken = (0..2000)
            .filter(|_| queue.push(key("a", Some("a"), 0).unwrap()))
            .count();
        assert_eq!(taken, MAX_QUEUED);
        assert_eq!(queue.take().len(), MAX_BATCH);
        let mut queue = Queue::default();
        assert!(!queue.push(Input::Text {
            text: "x".repeat(MAX_TEXT + 1)
        }));
    }
}
