//! What is known of the composer of a Claude terminal.
//!
//! A turn that is interrupted before Claude said a word leaves its prompt
//! there, and so does a `/compact`. What is pasted next stands behind it and is
//! sent as one message with it. So it is taken out before, but only where it is
//! certain that all of it was typed here: what a person typed never is.
//!
//! What a person has half typed is put aside with Claude's own key for that
//! (Ctrl-S), and Claude brings it back once it has the message.

use std::time::Duration;

use super::*;
use crate::session::pasted::plain;

/// What empties the composer: the lines before the cursor (Ctrl-U) and behind it
/// (Ctrl-K). An empty composer and a turn at work ignore them. Ctrl-C or a second
/// Esc could end Claude or open its rewind list, and Down can leave the composer
/// for good.
///
/// Claude takes no more than about 60 of them in one read, and none with the
/// message right behind it. So it has to have read the first ones before the rest
/// goes. It draws then: at the start of a line Ctrl-U does nothing, hence Ctrl-E.
const FIRST: &[u8] = &[
    0x05, 0x15, 0x15, 0x15, 0x15, 0x15, 0x15, 0x15, 0x15, 0x15, 0x15, 0x15, 0x15, 0x15, 0x15, 0x15,
    0x15, 0x15, 0x15, 0x15, 0x15,
];
const BEFORE: &[u8] = &[0x15; 20];
const BEHIND: &[u8] = &[0x0b; 20];
const REST: [&[u8]; 5] = [BEFORE, BEFORE, BEHIND, BEHIND, BEHIND];
/// How long it may stand still. After that the message goes without them.
const DRAWS: Duration = Duration::from_secs(30);
const BETWEEN_WRITES: Duration = Duration::from_millis(30);
const BEFORE_THE_MESSAGE: Duration = Duration::from_millis(120);

/// Puts what stands in the composer aside. In an empty one it brings back what is
/// aside, or does nothing. Claude takes it in one read with the message behind it,
/// so nothing that is typed can come between.
const PUT_ASIDE: &[u8] = b"\x13";
/// What Claude reads at once with a message goes into it, behind its Enter too.
const MESSAGE_GOES_IN: Duration = Duration::from_millis(100);
const BETWEEN_KEYS: Duration = Duration::from_millis(5);
/// By then Claude has brought a draft back, if it does.
const BROUGHT_BACK: Duration = Duration::from_millis(1000);
/// And by then what this engine brought back is there.
const NEXT_MESSAGE: Duration = Duration::from_millis(1300);

/// Where a draft of a person's may be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Draft {
    None,
    /// In the composer, from where it can be put aside.
    Here,
    /// Put aside by the person. There is room for one only, and the key would bring
    /// that back before the message.
    Aside,
}

/// What the screen shows of Claude's composer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Look {
    /// Not even a suggestion stands there.
    is_blank: bool,
    /// Claude says that a draft is put aside.
    is_aside: bool,
}

impl Look {
    /// `None` where no composer is to be seen.
    fn at(rows: &[String]) -> Option<Self> {
        let is_rule = |row: &String| row.starts_with("──");
        let below = rows.iter().rposition(is_rule)?;
        let above = rows[..below].iter().rposition(is_rule)?;
        let first = rows[above + 1..below].first()?;
        let is_prompt = first.starts_with(['❯', '>', '!']);
        let says_aside = |row: &String| {
            let row = row.to_lowercase();
            row.contains("draft stashed") || row.contains("› stashed")
        };
        let around = rows[above.saturating_sub(2)..above].iter();
        is_prompt.then(|| Self {
            is_blank: above + 2 == below && matches!(first.trim(), "❯" | ">"),
            is_aside: around.chain(&rows[below..]).any(says_aside),
        })
    }
}

/// The composer of a terminal whose input all comes through this engine.
pub(super) enum Composer {
    /// A person may have something there. This is what they typed since they
    /// last pressed Enter, or more than that.
    Unknown(String),
    /// They typed `/compact` and pressed Enter, and nothing since.
    Compacts,
    /// Nobody typed here yet.
    Untouched,
    /// This message was typed here last, and whether nobody else typed since
    /// Claude began with the one before.
    Typed(String, bool),
    /// Claude began with just that message: nothing else stood there.
    Begun,
    /// Claude put it back.
    PutBack,
    /// That is being taken out.
    Clearing,
}

impl Default for Composer {
    fn default() -> Self {
        Self::Unknown(String::new())
    }
}

impl Composer {
    /// What a person typed comes to it.
    fn take(&mut self, bytes: &[u8]) {
        const COMPACT: &str = "/compact";
        let mut line = match std::mem::take(self) {
            Self::Unknown(line) => line,
            _ => String::new(),
        };
        let enter = bytes.strip_suffix(b"\r");
        // With a word behind it, it is not that.
        if line.trim_end().len() <= COMPACT.len() {
            line.push_str(&String::from_utf8_lossy(enter.unwrap_or(bytes)));
        }
        *self = match enter {
            // Claude completes it.
            Some(_) if line.len() > 1 && COMPACT.starts_with(line.trim_end()) => Self::Compacts,
            Some(_) => Self::default(),
            None => Self::Unknown(line),
        };
    }
}

impl SessionStore {
    /// A Claude terminal is launched here, or taken over from an earlier engine.
    pub(crate) fn composer_begins(&self, session_id: &str, is_launched: bool) {
        let composer = if is_launched {
            self.pty.drafts_aside.remove(session_id);
            self.pty.behind_draft_at.remove(session_id);
            Composer::Untouched
        } else {
            self.pty.drafts_aside.insert(session_id.to_owned());
            Composer::default()
        };
        self.pty.composers.insert(session_id.to_owned(), composer);
    }

    /// Whether what Claude begins with now is only what this engine typed.
    pub(super) fn composer_is_ours(&self, session_id: &str) -> bool {
        let composer = self.pty.composers.get(session_id);
        let composer = composer.as_deref();
        matches!(
            composer,
            Some(Composer::Typed(_, true) | Composer::Untouched)
        )
    }

    /// Write what a client sent to the terminal (keystrokes, answers to what
    /// Claude asks), and remember it: an in-flight verify ladder then knows that
    /// the composer is no longer exclusively ours and stands down. `false` when
    /// the terminal is gone.
    pub(crate) fn write_client_input(
        &self,
        session_id: &str,
        handle: &WrapperHandle,
        bytes: &[u8],
    ) -> bool {
        // Ctrl-S.
        if [&b"\x13"[..], b"\x1b[115;5u"]
            .iter()
            .any(|key| bytes.windows(key.len()).any(|at| at == *key))
        {
            self.pty.drafts_aside.insert(session_id.to_owned());
        }
        // Held until it is written, so that nothing typed here comes between.
        let mut composer = self.pty.composers.get_mut(session_id);
        if let Some(composer) = composer.as_deref_mut().filter(|_| is_typing(bytes)) {
            composer.take(bytes);
        }
        if let Some(mut held) = self.pty.held_keys.get_mut(session_id) {
            held.push_back(bytes.to_vec());
        } else {
            let bytes = B64.encode(bytes);
            if handle.tx.send(WrapperMessage::Input { bytes }).is_err() {
                return false;
            }
        }
        self.client_input_at
            .insert(session_id.to_string(), tokio::time::Instant::now());
        drop(composer);
        true
    }

    /// Whether this may be a Claude terminal (a wrapped one says nothing).
    fn is_claude(&self, session_id: &str) -> bool {
        let session = self.native_get(session_id);
        session.is_none_or(|session| session.provider == Provider::Claude)
    }

    /// How the composer of a Claude terminal looks.
    pub(super) async fn look_at_composer(&self, session_id: &str) -> Option<Look> {
        if !self.is_claude(session_id) {
            return None;
        }
        let bytes = self.output_snapshot(session_id).await?;
        let (cols, rows) = self.term_size(session_id);
        let mut parser = vt100::Parser::new(rows, cols, 0);
        parser.process(&bytes);
        let rows: Vec<String> = parser.screen().rows(0, cols).collect();
        Look::at(&rows)
    }

    /// Nothing is aside any more: what was is back in the composer, if it is not
    /// empty.
    fn nothing_is_aside(&self, session_id: &str, look: Look) {
        let composer = self.pty.composers.get_mut(session_id);
        let was_by_person = self.pty.drafts_aside.remove(session_id).is_some();
        let was_by_us = self.pty.behind_draft_at.remove(session_id).is_some();
        let Some(mut composer) = composer.filter(|_| was_by_person || was_by_us) else {
            return;
        };
        if look.is_blank {
            return;
        }
        *composer = match std::mem::take(&mut *composer) {
            Composer::Typed(message, _) => Composer::Typed(message, false),
            Composer::Untouched | Composer::Begun => Composer::default(),
            other => other,
        };
    }

    /// Where a draft of a person's may be when the next message is typed.
    pub(super) fn draft(&self, session_id: &str, look: Option<Look>) -> Draft {
        if !self.is_claude(session_id) {
            return Draft::None;
        }
        if let Some(look) = look {
            if look.is_aside {
                return Draft::Aside;
            }
            self.nothing_is_aside(session_id, look);
        }
        let composer = self.pty.composers.get(session_id);
        let is_known = matches!(
            composer.as_deref(),
            Some(Composer::Untouched | Composer::Begun | Composer::Typed(_, true))
        );
        if look.is_none() {
            // What this engine put aside came back with the message before.
            if composer.is_none() {
                return Draft::None;
            } else if self.pty.drafts_aside.contains(session_id) {
                return Draft::Aside;
            } else if self.pty.behind_draft_at.contains_key(session_id) {
                return Draft::Here;
            }
        }
        if is_known {
            Draft::None
        } else {
            Draft::Here
        }
    }

    /// A message went in behind a draft that was put aside. Claude brings a
    /// command that was begun (`/`, `!`) not back by itself.
    pub(super) async fn bring_draft_back(&self, session_id: &str, since: tokio::time::Instant) {
        tokio::time::sleep_until(since + BROUGHT_BACK).await;
        let Some(look) = self.look_at_composer(session_id).await else {
            return;
        };
        if !look.is_aside {
            self.nothing_is_aside(session_id, look);
            return;
        }
        let mode = self.states.get(session_id).map(|state| state.mode);
        let Some(handle) = self.wrapper(session_id) else {
            return;
        };
        // What is typed from here on comes behind it.
        let _composer = self.pty.composers.get_mut(session_id);
        // Else the message may still stand there.
        let is_gone = mode == Some(SessionMode::Responding)
            || look.is_blank && mode == Some(SessionMode::Input);
        if is_gone && !self.client_typed_since(session_id, since) {
            let bytes = B64.encode(PUT_ASIDE);
            let _ = handle.tx.send(WrapperMessage::Input { bytes });
        }
    }

    /// Whether the message still stands in the composer, with the draft aside:
    /// another Enter cannot send that one.
    pub(super) async fn stands_before_draft(&self, session_id: &str) -> bool {
        let look = self.look_at_composer(session_id).await;
        look.is_some_and(|look| look.is_aside && !look.is_blank)
    }

    /// Whether Claude began with the message that was typed last. Its turn may be
    /// over already.
    pub(super) fn has_taken_message(&self, session_id: &str) -> bool {
        let composer = self.pty.composers.get(session_id);
        composer.is_some_and(|composer| !matches!(*composer, Composer::Typed(..)))
    }

    /// The draft that the last message went in behind has to be back before the next.
    pub(super) async fn draft_comes_back(&self, session_id: &str) {
        let at = { self.pty.behind_draft_at.get(session_id) }.map(|at| *at);
        if let Some(at) = at {
            tokio::time::sleep_until(at + NEXT_MESSAGE).await;
        }
    }

    /// Keep back what is typed until Claude has read the message.
    fn hold_keys(&self, session_id: &str) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        self.pty.held_keys.entry(session_id.to_owned()).or_default();
        let (store, session_id) = (self.clone(), session_id.to_owned());
        runtime.spawn(async move {
            tokio::time::sleep(MESSAGE_GOES_IN).await;
            while store.write_held_key(&session_id) {
                tokio::time::sleep(BETWEEN_KEYS).await;
            }
        });
    }

    /// Write the next one. `false` when there are no more, and none is held again.
    fn write_held_key(&self, session_id: &str) -> bool {
        let _composer = self.pty.composers.get_mut(session_id);
        let next = { self.pty.held_keys.get_mut(session_id) }.and_then(|mut held| held.pop_front());
        let Some((bytes, handle)) = next.zip(self.wrapper(session_id)) else {
            // Not if one came just now.
            let is_over = |_: &_, held: &VecDeque<_>| held.is_empty();
            let over = self.pty.held_keys.remove_if(session_id, is_over);
            return over.is_none() && self.pty.held_keys.contains_key(session_id);
        };
        let bytes = B64.encode(bytes);
        handle.tx.send(WrapperMessage::Input { bytes }).is_ok()
    }

    /// Paste a message into the terminal, of which `bytes` are the keys, and put
    /// aside what stands there before if that may be a `draft`.
    pub(super) fn write_message(
        &self,
        session_id: &str,
        handle: &WrapperHandle,
        message: &str,
        bytes: &[u8],
        draft: Draft,
    ) -> bool {
        let mut composer = self.pty.composers.get_mut(session_id);
        let mut keys = Vec::new();
        if draft != Draft::None {
            let now = tokio::time::Instant::now();
            self.pty.behind_draft_at.insert(session_id.to_owned(), now);
        }
        if draft == Draft::Here {
            keys.extend_from_slice(PUT_ASIDE);
        }
        keys.extend_from_slice(bytes);
        if let Some(composer) = composer.as_deref_mut() {
            let is_ours = matches!(
                composer,
                Composer::Untouched | Composer::Begun | Composer::Typed(_, true)
            );
            *composer = Composer::Typed(message.to_owned(), is_ours);
        }
        self.hold_keys(session_id);
        let bytes = B64.encode(keys);
        handle.tx.send(WrapperMessage::Input { bytes }).is_ok()
    }

    /// Claude began with `prompt`, as its hook tells.
    pub(super) fn composer_sent(&self, session_id: &str, prompt: &str) {
        let Some(mut composer) = self.pty.composers.get_mut(session_id) else {
            return;
        };
        *composer = match std::mem::take(&mut *composer) {
            Composer::Typed(message, _) if plain(&message) == plain(prompt) => Composer::Begun,
            // It waits behind this one, or stands in one message with a draft.
            typed @ Composer::Typed(..) => typed,
            // With what it was launched with.
            Composer::Untouched => Composer::Untouched,
            // The word alone is nothing of theirs that could be lost.
            Composer::Compacts if prompt.trim() == "/compact" => Composer::Begun,
            by_a_person @ (Composer::Compacts | Composer::Unknown(_)) => by_a_person,
            _ => Composer::default(),
        };
    }

    /// Claude put the prompt back that it began with last.
    pub(crate) fn composer_put_back(&self, session_id: &str) {
        if self.pty.drafts_aside.contains(session_id)
            || self.pty.behind_draft_at.contains_key(session_id)
        {
            return;
        }
        if let Some(mut composer) = self.pty.composers.get_mut(session_id) {
            if matches!(*composer, Composer::Begun) {
                *composer = Composer::PutBack;
            }
        }
    }

    /// Take out what Claude put back, if it was typed here.
    pub(super) async fn clear_put_back(&self, session_id: &str) {
        let output = self.pty.bytes_tx.get(session_id).map(|tx| tx.subscribe());
        if !self.rub_out(session_id, FIRST) {
            // Another message may have begun with that.
            while self.is_clearing(session_id) {
                tokio::time::sleep(BETWEEN_WRITES).await;
            }
            return;
        }
        let drawn = match output {
            Some(mut output) => tokio::time::timeout(DRAWS, output.recv()).await.is_ok(),
            None => true,
        };
        for keys in REST.iter().filter(|_| drawn) {
            if !self.rub_out(session_id, keys) {
                return;
            }
            tokio::time::sleep(BETWEEN_WRITES).await;
        }
        if drawn {
            tokio::time::sleep(BEFORE_THE_MESSAGE).await;
        }
        if let Some(mut composer) = self.pty.composers.get_mut(session_id) {
            if matches!(*composer, Composer::Clearing) {
                *composer = match drawn {
                    true => Composer::Untouched,
                    false => Composer::default(),
                };
            }
        }
    }

    fn is_clearing(&self, session_id: &str) -> bool {
        let composer = self.pty.composers.get(session_id);
        matches!(composer.as_deref(), Some(Composer::Clearing))
            && self.wrapper(session_id).is_some()
    }

    /// Write `keys` if there is something to take out. The lock is held until it
    /// is written: what is typed from then on comes behind it.
    fn rub_out(&self, session_id: &str, keys: &[u8]) -> bool {
        let Some(handle) = self.wrapper(session_id) else {
            return false;
        };
        let Some(mut composer) = self.pty.composers.get_mut(session_id) else {
            return false;
        };
        match *composer {
            Composer::PutBack if keys == FIRST => *composer = Composer::Clearing,
            Composer::Clearing if keys != FIRST => {}
            _ => return false,
        }
        let bytes = B64.encode(keys);
        let is_written = handle.tx.send(WrapperMessage::Input { bytes }).is_ok();
        if !is_written {
            *composer = Composer::default();
        }
        is_written
    }
}

/// Whether `bytes` may change what stands in a composer: all but what a terminal
/// answers by itself, the mouse, Esc, Ctrl-C, and the keys that only move the
/// cursor. Up and Down can bring back an earlier prompt, which may be a person's.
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
        [0x1b, b'O', b'C' | b'D' | b'F' | b'H', rest @ ..] => Some(rest),
        [0x1b, b'[', b'M', _, _, _, rest @ ..] => Some(rest),
        [0x1b, b'[', rest @ ..] => {
            let end = rest.iter().position(|byte| (0x40..0x7f).contains(byte))?;
            let (code, key) = (&rest[..end], rest[end]);
            let no_typing = match key {
                // Left, right, Home, End, the focus, the mouse, and where the
                // cursor is.
                b'C' | b'D' | b'F' | b'H' | b'I' | b'O' | b'M' | b'm' | b'R' => true,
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
    fn what_a_terminal_answers_by_itself_is_no_typing() {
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
            "", "\x1b", "\x1b\x1b", "\x03", "\x1b[5~", "\x1b[27u", "\x1b[D", "\x1bOH",
        ];
        for bytes in reports.iter().chain(&keys) {
            assert!(!is_typing(bytes.as_bytes()), "{bytes:?}");
        }
        for bytes in [
            "a",
            "ü",
            "\x7f",
            "\r",
            "\n",
            "\\\r",
            "\x1b\r",
            "\x16",
            "\x19",
            "\x1b[A",
            "\x1bOB",
            "\x1b[1;5A",
            "\x1b[97u",
            "\x1b[200~",
            "\x1b[3~",
            "\x1b[",
        ] {
            assert!(is_typing(bytes.as_bytes()), "{bytes:?}");
        }
    }

    /// A terminal launched here; `>` in a step is a message typed here, `=` the
    /// prompt that Claude began with, and all else what a person typed.
    fn is_cleared(steps: &[&str]) -> bool {
        let store = SessionStore::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        let handle = WrapperHandle { tx };
        store.register_wrapper("a", "/work", handle.clone());
        store.composer_begins("a", true);
        for step in steps {
            match step.split_at(1) {
                (">", message) => {
                    assert!(store.write_message("a", &handle, message, b"", Draft::None))
                }
                ("=", prompt) => store.composer_sent("a", prompt),
                _ => assert!(store.write_client_input("a", &handle, step.as_bytes())),
            }
        }
        store.composer_put_back("a");
        store.rub_out("a", FIRST)
    }

    #[test]
    fn only_a_message_that_was_typed_here_and_stood_alone_is_taken_out() {
        for steps in [
            &[">one", "=one"][..],
            // As Claude's terminal took it, and interrupted there.
            &[">a\tb\r\nc", "=a    b\nc", "\x1b"],
            // Claude took all that stood there before.
            &["draft", ">one", "=draftone", ">two", "=two"],
            // Typed by a person, and only this word, whole or completed.
            &["/comp", "act", "\r", "=/compact ", "\x1b"],
            &["Q1\r", "/comp\r", "=Q1", "=/compact "],
        ] {
            assert!(is_cleared(steps), "{steps:?}");
        }
        for steps in [
            &[][..],
            &[">one"],
            &["mine", "\r", "=mine"],
            // One message with a draft.
            &["abc", ">one", "=abcone"],
            // A prompt that waits in Claude, and a draft of two lines behind it.
            &[">one", "=one", "Q1\r", "first line", "\x1b\r", "=Q1"],
            &["Q1", "\r", "first line", "\\\r", "=Q1"],
            &[">one", "=one", "\x1b[A"],
            &[">one", "x", "=one"],
            // The first of two that were typed together.
            &[">one", ">two", "=one"],
            &["/compact the plan\r", "=/compact the plan"],
            &["/compact ", "t", "\r", "=/compact t"],
            // A draft that is begun before the hook comes.
            &["/compact\r", "abc", "=/compact "],
            &["/compact\r", "abc", "\\\r", "=/compact "],
            &["/compact\r", "=/compact ", "abc"],
            // One that was put aside, and comes back.
            &["draft\x13", ">one", "=one"],
            // Claude went on with something else.
            &[">one", "=one", "=two"],
        ] {
            assert!(!is_cleared(steps), "{steps:?}");
        }
    }

    #[test]
    fn a_composer_is_told_from_the_rest_of_the_screen() {
        let look = |screen: &str| {
            let rows: Vec<String> = screen.lines().map(str::to_owned).collect();
            Look::at(&rows).map(|look| (look.is_blank, look.is_aside))
        };
        let screens = [
            // 2.0.77, 2.1.172, 2.1.358, and that one in 30 columns.
            (
                "  › Stashed (auto-restores after submit)\n────\n❯ \n────\n  ? for shortcuts",
                (true, true),
            ),
            (
                "~/work\n────\n❯\n────\n  ? for shortcuts     ● high · › stashed",
                (true, true),
            ),
            (
                "  ◐ medium · /effort · draft stashed\n────\n❯ new\n────\n  auto mode on",
                (false, true),
            ),
            (
                "     ◐ medium … · draft stashed\n────\n❯\n────\n",
                (true, true),
            ),
            (
                "  draft restored\n────\n❯ one\n  two\n────\n",
                (false, false),
            ),
            ("  \n────\n! ls\n────\n", (false, false)),
            // What Claude itself said of a stash is further up.
            ("● A draft stashed\n\n  \n────\n❯\n────\n", (true, false)),
        ];
        for (screen, is) in screens {
            assert_eq!(look(screen), Some(is), "{screen}");
        }
        for screen in [
            "",
            "$ ls\nfile",
            "────\n Do you want to proceed?\n ❯ 1. Yes",
            "────\n› codex\n────",
        ] {
            assert_eq!(look(screen), None, "{screen}");
        }
    }

    #[test]
    fn a_terminal_of_which_not_all_input_was_seen_is_left_alone() {
        // A wrapper's own, and one that an earlier engine ran.
        for is_taken_over in [false, true] {
            let store = SessionStore::new();
            let (tx, _rx) = mpsc::unbounded_channel();
            let handle = WrapperHandle { tx };
            store.register_wrapper("a", "/work", handle.clone());
            if is_taken_over {
                store.composer_begins("a", false);
            }
            store.write_message("a", &handle, "one", b"", Draft::None);
            assert!(!store.composer_is_ours("a"));
            store.composer_sent("a", "one");
            store.composer_put_back("a");
            assert!(!store.rub_out("a", FIRST));
            // Once a message stood there alone, so does the next.
            store.write_message("a", &handle, "two", b"", Draft::None);
            assert_eq!(store.composer_is_ours("a"), is_taken_over);
        }
    }
}
