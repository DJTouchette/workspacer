//! What is known of the composer of a Claude terminal.
//!
//! A turn that is interrupted before Claude said a word leaves its prompt
//! there, and so does a `/compact`. What is pasted next stands behind it and is
//! sent as one message with it, so it is taken out before. What a person typed
//! there never is, and Claude puts nothing back where a draft stands.

use std::time::Duration;

use super::*;

/// The line before the cursor (Ctrl-U). An empty composer and a turn at work
/// ignore it; Ctrl-C or a second Esc could end Claude or open its rewind list.
const RUB_OUT: u8 = 0x15;
/// Claude does nothing for 64 in one write.
const AT_ONCE: usize = 20;
const WRITES: usize = 3;
const BETWEEN_WRITES: Duration = Duration::from_millis(20);
const BEFORE_THE_MESSAGE: Duration = Duration::from_millis(50);

/// The composer of a terminal whose input all comes through this engine.
#[derive(Default)]
pub(super) struct Composer {
    /// A person's draft may stand there.
    typed: bool,
    /// It was entered, and no hook has told yet that Claude took it.
    entered: bool,
    /// Claude put the last prompt back.
    put_back: bool,
}

impl Composer {
    fn enter(&mut self) {
        self.entered |= std::mem::take(&mut self.typed);
    }
}

impl SessionStore {
    /// An agent's terminal begins. One that an earlier engine launched
    /// (`is_new` false) may have a draft that only that engine saw.
    pub(crate) fn composer_begins(&self, session_id: &str, is_new: bool) {
        let composer = Composer {
            typed: !is_new,
            ..Composer::default()
        };
        self.pty.composers.insert(session_id.to_owned(), composer);
    }

    /// A client wrote `bytes` to the terminal.
    pub(super) fn composer_gets(&self, session_id: &str, bytes: &[u8]) {
        let asks = |state: SessionState| {
            matches!(state.mode, SessionMode::Approval | SessionMode::Question)
        };
        // An Enter that answers what Claude asks leaves a draft where it is.
        let answers = self.get(session_id).is_some_and(asks);
        let Some(mut composer) = self.pty.composers.get_mut(session_id) else {
            return;
        };
        match bytes.strip_suffix(b"\r").filter(|_| !answers) {
            Some(line) => {
                composer.typed |= is_typing(line);
                composer.enter();
            }
            None => composer.typed |= is_typing(bytes),
        }
    }

    /// A message is typed and entered here.
    pub(super) fn composer_entered(&self, session_id: &str) {
        if let Some(mut composer) = self.pty.composers.get_mut(session_id) {
            composer.enter();
        }
    }

    /// Claude began with what was entered.
    pub(super) fn composer_sent(&self, session_id: &str) {
        if let Some(mut composer) = self.pty.composers.get_mut(session_id) {
            (composer.entered, composer.put_back) = (false, false);
        }
    }

    /// Claude put the prompt back there, if nothing else stands there.
    pub(crate) fn composer_put_back(&self, session_id: &str) {
        if let Some(mut composer) = self.pty.composers.get_mut(session_id) {
            composer.put_back = true;
        }
    }

    /// Take out what Claude put back, if it is certain that it is all there is.
    pub(super) async fn clear_put_back(&self, session_id: &str) {
        for _ in 0..WRITES {
            if !self.rub_out(session_id) {
                return;
            }
            tokio::time::sleep(BETWEEN_WRITES).await;
        }
        tokio::time::sleep(BEFORE_THE_MESSAGE).await;
        if let Some(mut composer) = self.pty.composers.get_mut(session_id) {
            composer.put_back = false;
        }
    }

    /// Whether there was something to rub out. The lock is held until it is
    /// written: what is typed from then on comes behind it.
    fn rub_out(&self, session_id: &str) -> bool {
        let Some(handle) = self.wrapper(session_id) else {
            return false;
        };
        let Some(composer) = self.pty.composers.get_mut(session_id) else {
            return false;
        };
        if !composer.put_back || composer.typed || composer.entered {
            return false;
        }
        let bytes = B64.encode([RUB_OUT; AT_ONCE]);
        handle.tx.send(WrapperMessage::Input { bytes }).is_ok()
    }
}

/// Whether a composer may hold something of `bytes`: all but what a terminal
/// answers by itself, the mouse, Esc, Ctrl-C and the keys that move about.
fn is_typing(mut bytes: &[u8]) -> bool {
    while !bytes.is_empty() {
        let Some(rest) = after_no_typing(bytes) else {
            return true;
        };
        bytes = rest;
    }
    false
}

/// What follows the first key or report in `bytes`, if that is no typing.
fn after_no_typing(bytes: &[u8]) -> Option<&[u8]> {
    match bytes {
        [0x03, rest @ ..] => Some(rest),
        [0x1b] | [0x1b, 0x1b, ..] => Some(&bytes[1..]),
        [0x1b, b'O', b'A'..=b'D' | b'F' | b'H', rest @ ..] => Some(rest),
        [0x1b, b'[', b'M', _, _, _, rest @ ..] => Some(rest),
        [0x1b, b'[', rest @ ..] => {
            let end = rest.iter().position(|byte| (0x40..0x7f).contains(byte))?;
            let (code, key) = (&rest[..end], rest[end]);
            let no_typing = match key {
                // Arrows, Home, End, the focus, the mouse, and where the cursor is.
                b'A'..=b'D' | b'F' | b'H' | b'I' | b'O' | b'M' | b'm' | b'R' => true,
                // Shift-Tab, and what the terminal is, how large, and in which mode.
                b'Z' | b'c' | b'n' | b't' | b'y' => true,
                b'~' => matches!(code, b"5" | b"6"),
                // Esc and Ctrl-C of a terminal that spells keys out.
                b'u' => code.starts_with(b"?") || matches!(code, b"27" | b"27;1" | b"99;5"),
                _ => false,
            };
            no_typing.then_some(&rest[end + 1..])
        }
        // A colour or a name that was asked for.
        [0x1b, b']' | b'P' | b'_', rest @ ..] => {
            let end = rest.iter().position(|byte| matches!(byte, 0x07 | 0x1b))?;
            match &rest[end..] {
                [0x07, rest @ ..] | [0x1b, b'\\', rest @ ..] => Some(rest),
                _ => None,
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_that_write_nothing_and_what_a_terminal_answers_are_no_typing() {
        let reports = [
            "\x1b[I",
            "\x1b[O",
            "\x1b[<0;10;5M\x1b[<0;10;5m",
            "\x1b[M !!",
            "\x1b[12;40R",
            "\x1b[?62;22c",
            "\x1b[?2026;2$y",
            "\x1b]11;rgb:0000/0000/0000\x1b\\",
            "\x1bP>|a terminal\x1b\\",
        ];
        let keys = [
            "",
            "\x1b",
            "\x1b\x1b",
            "\x03",
            "\x1b[A",
            "\x1bOB",
            "\x1b[1;5C",
            "\x1b[27u",
        ];
        for bytes in reports.iter().chain(&keys) {
            assert!(!is_typing(bytes.as_bytes()), "{bytes:?}");
        }
        for bytes in [
            "a",
            "ü",
            "\x7f",
            "\n",
            "\x1b\r",
            "\x16",
            "\x19",
            "\x1b[Aa",
            "\x1b[97u",
            "\x1b[200~",
            "\x1b[3~",
            "\x1b[",
        ] {
            assert!(is_typing(bytes.as_bytes()), "{bytes:?}");
        }
    }

    #[test]
    fn a_draft_stands_there_until_claude_began_with_it() {
        let store = SessionStore::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        store.register_wrapper("a", "/work", WrapperHandle { tx });
        // A terminal of which not all input is seen.
        store.composer_put_back("a");
        assert!(!store.rub_out("a"));

        store.composer_begins("a", true);
        let is_clear = |store: &SessionStore| {
            store.composer_put_back("a");
            store.rub_out("a")
        };
        assert!(is_clear(&store));
        for (typed, clear, clear_once_sent) in [
            ("\x1b", true, true),
            ("dra", false, false),
            ("ft", false, false),
            ("\r", false, true),
            ("one\r", false, true),
            ("one\rtwo", false, false),
        ] {
            store.composer_gets("a", typed.as_bytes());
            assert_eq!(is_clear(&store), clear, "{typed:?}");
            store.composer_sent("a");
            assert_eq!(is_clear(&store), clear_once_sent, "{typed:?}");
        }
        // What is there goes with the next message from here.
        store.composer_entered("a");
        assert!(!is_clear(&store));
        store.composer_sent("a");
        assert!(is_clear(&store));
        // An engine that did not see its beginning.
        store.composer_begins("a", false);
        assert!(!is_clear(&store));
    }

    #[test]
    fn an_answer_does_not_enter_the_draft_beside_it() {
        let store = SessionStore::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        store.register_wrapper("a", "/work", WrapperHandle { tx });
        store.composer_begins("a", true);
        store.composer_gets("a", b"draft");
        store.states.get_mut("a").unwrap().mode = SessionMode::Approval;
        store.composer_gets("a", b"\r");
        store.composer_sent("a");
        store.composer_put_back("a");
        assert!(!store.rub_out("a"));
    }
}
