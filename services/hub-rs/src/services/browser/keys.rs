//! Key names as pages know them (`Enter`, `Control+a`) into the events
//! Chromium is sent.
use anyhow::{Result, bail};
use serde_json::{Value, json};

/// CDP's modifier bits.
pub(super) const ALT: u32 = 1;
pub(super) const CONTROL: u32 = 2;
pub(super) const META: u32 = 4;
pub(super) const SHIFT: u32 = 8;

/// One press: the DOM key, what it types, and what is held with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Press {
    pub key: String,
    /// Empty when it types nothing.
    pub text: String,
    pub modifiers: u32,
}

/// `(key, code, Windows key code)` of the keys that have a name.
const NAMED: [(&str, &str, u32); 34] = [
    ("Enter", "Enter", 13),
    ("Tab", "Tab", 9),
    ("Backspace", "Backspace", 8),
    ("Delete", "Delete", 46),
    ("Escape", "Escape", 27),
    ("ArrowLeft", "ArrowLeft", 37),
    ("ArrowUp", "ArrowUp", 38),
    ("ArrowRight", "ArrowRight", 39),
    ("ArrowDown", "ArrowDown", 40),
    ("Home", "Home", 36),
    ("End", "End", 35),
    ("PageUp", "PageUp", 33),
    ("PageDown", "PageDown", 34),
    ("Insert", "Insert", 45),
    ("ContextMenu", "ContextMenu", 93),
    ("CapsLock", "CapsLock", 20),
    ("Shift", "ShiftLeft", 16),
    ("Control", "ControlLeft", 17),
    ("Alt", "AltLeft", 18),
    ("AltGraph", "AltRight", 18),
    ("Meta", "MetaLeft", 91),
    ("Pause", "Pause", 19),
    ("F1", "F1", 112),
    ("F2", "F2", 113),
    ("F3", "F3", 114),
    ("F4", "F4", 115),
    ("F5", "F5", 116),
    ("F6", "F6", 117),
    ("F7", "F7", 118),
    ("F8", "F8", 119),
    ("F9", "F9", 120),
    ("F10", "F10", 121),
    ("F11", "F11", 122),
    ("F12", "F12", 123),
];

/// The characters without and with Shift, code and Windows key code of the
/// punctuation keys of a US keyboard.
const PUNCTUATION: [(&str, &str, u32); 11] = [
    ("-_", "Minus", 189),
    ("=+", "Equal", 187),
    ("[{", "BracketLeft", 219),
    ("]}", "BracketRight", 221),
    ("\\|", "Backslash", 220),
    (";:", "Semicolon", 186),
    ("'\"", "Quote", 222),
    ("`~", "Backquote", 192),
    (",<", "Comma", 188),
    (".>", "Period", 190),
    ("/?", "Slash", 191),
];
const SHIFTED_DIGITS: &str = ")!@#$%^&*(";

fn named(key: &str) -> Option<&'static (&'static str, &'static str, u32)> {
    NAMED.iter().find(|(name, ..)| *name == key)
}

fn code(key: &str) -> (String, u32) {
    if let Some((_, code, number)) = named(key) {
        return ((*code).to_owned(), *number);
    }
    let mut chars = key.chars();
    let (Some(ch), None) = (chars.next(), chars.next()) else {
        return (String::new(), 0);
    };
    if ch.is_ascii_alphabetic() {
        let upper = ch.to_ascii_uppercase();
        return (format!("Key{upper}"), upper as u32);
    }
    if ch == ' ' {
        return ("Space".into(), 32);
    }
    let shifted = || SHIFTED_DIGITS.find(ch).map(|index| index as u32);
    if let Some(digit) = ch.to_digit(10).or_else(shifted) {
        return (format!("Digit{digit}"), 48 + digit);
    }
    PUNCTUATION
        .iter()
        .find(|(chars, ..)| chars.contains(ch))
        .map(|(_, code, number)| ((*code).to_owned(), *number))
        .unwrap_or_default()
}

fn modifier(name: &str) -> Option<u32> {
    Some(match name.trim().to_ascii_lowercase().as_str() {
        "control" | "ctrl" => CONTROL,
        "shift" => SHIFT,
        "alt" | "option" => ALT,
        "meta" | "cmd" | "command" | "super" => META,
        // The one that runs shortcuts where Chromium runs.
        "controlormeta" if cfg!(target_os = "macos") => META,
        "controlormeta" => CONTROL,
        _ => return None,
    })
}

/// `Enter`, `a`, `Control+Shift+P`: the names a DOM key event gives, with the
/// other spellings people use for them.
pub(super) fn parse(typed: &str) -> Result<Press> {
    let mut modifiers = 0;
    let mut rest = typed;
    // A `+` with nothing after it is the key itself (`Control++`).
    while let Some((held, after)) = rest.split_once('+')
        && !held.is_empty()
        && !after.is_empty()
    {
        let Some(bit) = modifier(held) else {
            bail!(
                "`{held}` is not a key to hold. Use Control, Shift, Alt or Meta, as in Control+a."
            );
        };
        modifiers |= bit;
        rest = after;
    }
    let name = rest.trim();
    let mut key = match name.to_ascii_lowercase().as_str() {
        _ if rest == " " => " ".to_owned(),
        "space" | "spacebar" => " ".into(),
        "esc" => "Escape".into(),
        "return" => "Enter".into(),
        "del" => "Delete".into(),
        "up" => "ArrowUp".into(),
        "down" => "ArrowDown".into(),
        "left" => "ArrowLeft".into(),
        "right" => "ArrowRight".into(),
        _ => NAMED
            .iter()
            .find(|(known, ..)| known.eq_ignore_ascii_case(name))
            .map_or(name, |(known, ..)| known)
            .to_owned(),
    };
    if key.is_empty() {
        bail!("Say which key to press, such as Enter, Escape or Control+a.");
    }
    if key.chars().count() > 1 && named(&key).is_none() {
        // Not repeated: it may be a password given to the wrong action.
        bail!(
            "That is not a key. Use one character, or a name such as Enter, Tab, Escape, Backspace, ArrowDown or F5. To write text, use the action `type`."
        );
    }
    if modifiers & SHIFT != 0 && key.len() == 1 {
        key = key.to_ascii_uppercase();
    }
    let types = modifiers & (CONTROL | ALT | META) == 0 && named(&key).is_none();
    let text = if types { key.clone() } else { String::new() };
    Ok(Press {
        key,
        text,
        modifiers,
    })
}

/// Editing that macOS does by command rather than in the page.
fn commands(press: &Press) -> &'static [&'static str] {
    if !cfg!(target_os = "macos") || press.modifiers & !SHIFT != META {
        return &[];
    }
    match press.key.to_ascii_lowercase().as_str() {
        "a" => &["selectAll"],
        "c" => &["copy"],
        "x" => &["cut"],
        "v" => &["paste"],
        "z" if press.modifiers & SHIFT == 0 => &["undo"],
        "z" => &["redo"],
        _ => &[],
    }
}

/// The two `Input.dispatchKeyEvent` calls of a press and release.
pub(super) fn events(press: &Press) -> [Value; 2] {
    let (code, number) = code(&press.key);
    // Enter submits a form only as the character it types, whatever else is
    // held but the shortcut keys.
    let text = match press.key.as_str() {
        "Enter" if press.modifiers & (CONTROL | ALT | META) == 0 => "\r",
        "Enter" => "",
        _ => press.text.as_str(),
    };
    let mut down = json!({
        "type": if text.is_empty() { "rawKeyDown" } else { "keyDown" },
        "key": press.key,
        "code": code,
        "windowsVirtualKeyCode": number,
        "nativeVirtualKeyCode": number,
        "modifiers": press.modifiers,
    });
    let mut up = down.clone();
    up["type"] = json!("keyUp");
    if !text.is_empty() {
        down["text"] = json!(text);
        down["unmodifiedText"] = json!(text);
    }
    let commands = commands(press);
    if !commands.is_empty() {
        down["commands"] = json!(commands);
    }
    [down, up]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(key: &str, text: &str, modifiers: u32) -> Press {
        Press {
            key: key.into(),
            text: text.into(),
            modifiers,
        }
    }

    #[test]
    fn keys_are_read_as_people_write_them() {
        for (typed, expected) in [
            ("Enter", press("Enter", "", 0)),
            ("return", press("Enter", "", 0)),
            ("esc", press("Escape", "", 0)),
            ("a", press("a", "a", 0)),
            ("A", press("A", "A", 0)),
            ("Shift+a", press("A", "A", SHIFT)),
            ("Control+a", press("a", "", CONTROL)),
            ("ctrl+shift+p", press("P", "", CONTROL | SHIFT)),
            ("Meta+Enter", press("Enter", "", META)),
            ("Shift+Tab", press("Tab", "", SHIFT)),
            ("Control++", press("+", "", CONTROL)),
            ("+", press("+", "+", 0)),
            ("Space", press(" ", " ", 0)),
            (" ", press(" ", " ", 0)),
            ("down", press("ArrowDown", "", 0)),
            ("pageup", press("PageUp", "", 0)),
            ("f5", press("F5", "", 0)),
            ("é", press("é", "é", 0)),
        ] {
            assert_eq!(parse(typed).unwrap(), expected, "{typed}");
        }
        for typed in ["", "hello", "Hyper+a", "Control+hello"] {
            assert!(parse(typed).is_err(), "{typed}");
        }
        // Text given to the wrong action is not repeated anywhere.
        let error = parse("hunter2").unwrap_err().to_string();
        assert!(
            error.contains("`type`") && !error.contains("hunter2"),
            "{error}"
        );
    }

    #[test]
    fn a_press_is_sent_down_then_up() {
        let [down, up] = events(&parse("Enter").unwrap());
        assert_eq!(down["type"], "keyDown");
        assert_eq!(down["text"], "\r");
        assert_eq!(down["windowsVirtualKeyCode"], 13);
        assert_eq!(up["type"], "keyUp");
        assert!(up.get("text").is_none());
        let [down, _] = events(&parse("Control+a").unwrap());
        assert_eq!(down["type"], "rawKeyDown");
        assert_eq!(down["code"], "KeyA");
        assert_eq!(down["modifiers"], CONTROL);
        assert!(down.get("text").is_none());
        let [down, _] = events(&parse("a").unwrap());
        assert_eq!(
            (&down["type"], &down["text"]),
            (&json!("keyDown"), &json!("a"))
        );
    }

    #[test]
    fn every_printable_ascii_key_has_a_code() {
        for ch in ' '..='~' {
            let (code, number) = code(&ch.to_string());
            assert!(!code.is_empty() && number > 0, "{ch:?}");
        }
        assert_eq!(code("!"), ("Digit1".into(), 49));
        assert_eq!(code("?"), ("Slash".into(), 191));
        assert_eq!(code("é"), (String::new(), 0));
    }
}
