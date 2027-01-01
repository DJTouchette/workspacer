//! Whether a Codex TUI in a plain PTY takes a message now.
//!
//! A message is typed: a paste and an Enter. At a question of Codex's (whether
//! to trust the folder, how to sign in, which model to use, whether a command
//! may run) that Enter is an answer, which is the user's to give. What tells
//! the two apart is the screen: at its prompt the cursor is in it, at a question
//! Codex hides the cursor.

use std::time::Duration;

use tokio::sync::broadcast::{error::TryRecvError, Receiver};
use tokio::time::Instant;

use crate::providers::{find, TITLE};
use crate::session::SessionStore;

/// What newer versions write once they are up: they show their prompt before
/// that too, and may still ask something. It is there without titles as well.
const IDLE: &[u8] = b"\x1b]7501;state=idle";

/// It reads its first input just after that, several messages as one.
const SETTLES: Duration = Duration::from_millis(250);

/// The same where only the screen says that it is up.
const SETTLES_UNSAID: Duration = Duration::from_secs(2);

/// What is on the screen for less may be a frame that is not all there yet.
const A_FRAME: Duration = Duration::from_millis(80);

/// All that is under the prompt before a version that shows it early is up.
const EARLY_FOOTER: &str = "? for shortcuts";

#[derive(Debug, PartialEq, Eq)]
enum Shows {
    Prompt,
    /// The answer that an Enter gives.
    Question(String),
    Neither,
}

pub(super) struct Screen {
    parser: vt100::Parser,
    output: Receiver<Vec<u8>>,
    /// The end of the output, which may be the beginning of a sign.
    tail: Vec<u8>,
    /// From when on it takes input.
    up: Option<Instant>,
    /// It said so itself.
    said_up: bool,
    /// It asked something, and did not show its prompt since.
    asked: bool,
    shows: Shows,
    /// Since when it shows that.
    since: Instant,
}

impl Screen {
    /// Of a TUI that just started, which writes its `output` after that of the
    /// session's last one.
    pub(super) fn of_new(
        store: &SessionStore,
        session_id: &str,
        output: Receiver<Vec<u8>>,
    ) -> Self {
        let (cols, rows) = store.term_size(session_id);
        Self {
            parser: vt100::Parser::new(rows, cols, 0),
            output,
            tail: Vec::new(),
            up: None,
            said_up: false,
            asked: false,
            shows: Shows::Neither,
            since: Instant::now(),
        }
    }

    /// Of a TUI that an earlier engine left running.
    pub(super) async fn of_left(store: &SessionStore, session_id: &str) -> Option<Self> {
        let (shown, output) = store.snapshot_and_subscribe(session_id).await?;
        let mut screen = Self::of_new(store, session_id, output);
        screen.take(&shown);
        screen.look();
        Some(screen)
    }

    /// Bring it up to what the TUI has written.
    pub(super) async fn read(&mut self, store: &SessionStore, session_id: &str) {
        let (cols, rows) = store.term_size(session_id);
        if self.parser.screen().size() != (rows, cols) {
            self.parser.set_size(rows, cols);
        }
        let mut is_news = false;
        loop {
            match self.output.try_recv() {
                Ok(chunk) => self.take(&chunk),
                Err(TryRecvError::Lagged(_)) => {
                    let Some((shown, output)) = store.snapshot_and_subscribe(session_id).await
                    else {
                        break;
                    };
                    self.parser = vt100::Parser::new(rows, cols, 0);
                    self.output = output;
                    self.take(&shown);
                }
                Err(TryRecvError::Empty | TryRecvError::Closed) => break,
            }
            is_news = true;
        }
        if is_news {
            self.look();
        }
    }

    fn take(&mut self, chunk: &[u8]) {
        self.parser.process(chunk);
        if !self.said_up {
            self.tail.extend(chunk);
            if [TITLE, IDLE]
                .iter()
                .any(|sign| find(&self.tail, sign).is_some())
            {
                self.said_up = true;
                self.is_up_in(SETTLES);
            }
            self.tail
                .drain(..self.tail.len().saturating_sub(IDLE.len()));
        }
    }

    fn is_up_in(&mut self, settles: Duration) {
        let at = Instant::now() + settles;
        self.up = Some(self.up.map_or(at, |up| up.min(at)));
    }

    fn look(&mut self) {
        let (shows, is_up) = shown(self.parser.screen());
        if is_up && self.up.is_none() {
            self.is_up_in(SETTLES_UNSAID);
        }
        match &shows {
            Shows::Prompt => self.asked &= self.up.is_none(),
            Shows::Question(_) => self.asked = true,
            Shows::Neither => {}
        }
        if shows != self.shows {
            (self.shows, self.since) = (shows, Instant::now());
        }
    }

    /// The question that waits for the user, by the answer that an Enter gives.
    pub(super) fn question(&self) -> Option<&str> {
        match &self.shows {
            Shows::Question(answer) if self.since.elapsed() >= 4 * A_FRAME => Some(answer),
            _ => None,
        }
    }

    /// Whether what is typed now is a message to Codex.
    pub(super) fn takes_messages(&self) -> bool {
        let is_up = self.up.is_some_and(|up| up <= Instant::now());
        is_up && self.shows == Shows::Prompt && self.since.elapsed() >= A_FRAME
    }

    /// Whether the user's answer led away from a prompt for this session: not
    /// trusting its folder leads to the list of all tasks. Says so once.
    pub(super) fn was_declined(&mut self) -> bool {
        let settled = self
            .up
            .is_some_and(|up| up + SETTLES_UNSAID <= Instant::now());
        let declined = self.asked && self.said_up && settled && self.shows == Shows::Neither;
        self.asked &= !declined;
        declined
    }
}

/// What is on the screen, and whether that is more than a version shows that is
/// still starting.
fn shown(screen: &vt100::Screen) -> (Shows, bool) {
    let rows: Vec<String> = screen.rows(0, screen.size().1).collect();
    let (row, col) = screen.cursor_position();
    let (above, below) = rows.split_at(usize::from(row) + 1);
    // A draft of more than one line is indented.
    let begins = above.iter().rev().find(|line| {
        let text = line.trim_start();
        !text.is_empty() && !line.starts_with("  ")
    });
    let prompt = begins.and_then(|line| line.strip_prefix('›'));
    if !screen.hide_cursor() && col >= 2 && prompt.is_some_and(|text| !is_choice(text)) {
        let is_up = below
            .iter()
            .map(|line| line.trim())
            .any(|line| !matches!(line, "" | EARLY_FOOTER) && !line.starts_with('─'));
        return (Shows::Prompt, is_up);
    }
    let marked = |line: &String| {
        let text = line.trim_start();
        let text = text.strip_prefix(['›', '>'])?;
        is_choice(text).then(|| text.trim().to_owned())
    };
    let question = rows.iter().rev().find_map(marked);
    let question = question.filter(|_| screen.hide_cursor());
    (question.map_or(Shows::Neither, Shows::Question), false)
}

/// `1. Yes`, which is how every question of Codex's lists its answers.
fn is_choice(text: &str) -> bool {
    let text = text.trim_start();
    let rest = text.trim_start_matches(|c: char| c.is_ascii_digit());
    rest.len() < text.len() && rest.starts_with(". ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROW: &str = "\r\n";
    const SHOW: &str = "\x1b[?25h";
    const HIDE: &str = "\x1b[?25l";

    /// The prompt of Codex 0.180.0, the cursor in it, with `footer` under it.
    fn prompt(footer: &str) -> String {
        format!("\x1b[2J\x1b[H  >_ OpenAI Codex (v0.180.0){ROW}{ROW}──────{ROW}› Ask Codex to do anything{ROW}──────{ROW}{footer}\x1b[4;3H{SHOW}")
    }

    fn question(rows: &str) -> String {
        format!("{HIDE}\x1b[2J\x1b[H{}", rows.replace('\n', ROW))
    }

    const TRUST: &str = "  Trust this folder? Codex can run files here.\n\n\
        › 1. Trust and continue\n  2. Back to Agent Command Center\n\n  enter continue";

    struct Tui(SessionStore, Screen);

    impl Tui {
        async fn new() -> Self {
            let store = SessionStore::new();
            store.register_managed("s", "/", "codex");
            store.note_term_size("s", 100, 30);
            store
                .record_output("s", b"the last life's\x1b]0;project\x07")
                .await;
            let output = store.subscribe_bytes("s").unwrap();
            let screen = Screen::of_new(&store, "s", output);
            Self(store, screen)
        }

        /// It writes `text`, and so much time passes.
        async fn writes(&mut self, text: &str, and: Duration) -> bool {
            self.0.record_output("s", text.as_bytes()).await;
            self.1.read(&self.0, "s").await;
            tokio::time::sleep(and).await;
            self.1.read(&self.0, "s").await;
            self.1.takes_messages()
        }
    }

    const LONG: Duration = Duration::from_secs(600);

    #[tokio::test(start_paused = true)]
    async fn a_question_is_no_prompt_however_long_it_is_there() {
        let mut tui = Tui::new().await;
        // It shows its prompt before it comes to ask.
        assert!(!tui.writes(&prompt("  ? for shortcuts"), LONG).await);
        assert_eq!(tui.1.question(), None);
        assert!(!tui.writes(&question(TRUST), LONG).await);
        assert_eq!(tui.1.question(), Some("1. Trust and continue"));
        for other in [
            "  Welcome to Codex\n\n> 1. Sign in with ChatGPT\n  2. Provide your own API key",
            "  GPT-5.4 is no longer available\n\n› 1. Try new model\n  2. Use existing model",
        ] {
            assert!(!tui.writes(&question(other), LONG).await);
            assert!(tui.1.question().unwrap().starts_with("1. "));
        }
        // The user answered.
        let ready = prompt("  ? for shortcuts") + "\x1b]0;project\x07";
        assert!(tui.writes(&ready, Duration::from_secs(1)).await);
        assert!(!tui.1.was_declined());
        // So is one that comes up later, with what was said above it.
        let approval = "› 1. do this\n\n  Would you like to run the following command?\n\n\
            › 1. Yes, proceed (y)\n  2. No (esc)\n\n  Press enter to confirm";
        assert!(!tui.writes(&question(approval), LONG).await);
        assert_eq!(tui.1.question(), Some("1. Yes, proceed (y)"));
        assert!(tui.writes(&prompt(""), Duration::from_secs(1)).await);
    }

    #[tokio::test(start_paused = true)]
    async fn a_codex_without_titles_is_up_when_it_says_so_or_shows_more_than_its_prompt() {
        let early = prompt("  ? for shortcuts");
        let mut tui = Tui::new().await;
        assert!(!tui.writes(&early, LONG).await);
        // In two chunks.
        assert!(!tui.writes("\x1b]7501;sta", LONG).await);
        assert!(
            tui.writes("te=idle:app=codex\x07", Duration::from_secs(1))
                .await
        );
        for footer in [
            "  gpt-5.4 default · /work",
            "  ? for shortcuts         100% context left",
        ] {
            let mut tui = Tui::new().await;
            assert!(!tui.writes(&early, LONG).await);
            assert!(!tui.writes(&prompt(footer), Duration::from_secs(1)).await);
            assert!(tui.writes("", Duration::from_secs(2)).await, "{footer}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_codex_an_earlier_engine_left_is_known_by_what_it_wrote() {
        let mut tui = Tui::new().await;
        tui.writes(&(prompt("") + "\x1b]0;project\x07"), LONG).await;
        let mut again = Screen::of_left(&tui.0, "s").await.unwrap();
        assert!(!again.takes_messages());
        tokio::time::sleep(SETTLES).await;
        again.read(&tui.0, "s").await;
        assert!(again.takes_messages());
    }

    #[tokio::test(start_paused = true)]
    async fn a_draft_of_the_users_is_still_the_prompt() {
        let mut tui = Tui::new().await;
        let draft = format!("› one{ROW}{ROW}  two{ROW}{ROW}  gpt-5.4 default\x1b[3;6H{SHOW}");
        assert!(tui.writes(&draft, Duration::from_secs(3)).await);
    }

    /// Codex lists all tasks then, and the folder's prompt beside them.
    #[tokio::test(start_paused = true)]
    async fn a_folder_that_is_not_trusted_leaves_no_prompt_for_this_session() {
        let mut tui = Tui::new().await;
        tui.writes(&question(TRUST), LONG).await;
        assert!(!tui.1.was_declined());
        let tasks = question("  Command Center  │  >_ OpenAI Codex\n  No tasks yet    │ ›")
            + "\x1b]0;project\x07";
        assert!(!tui.writes(&tasks, LONG).await);
        assert_eq!(tui.1.question(), None);
        assert!(tui.1.was_declined());
        assert!(!tui.1.was_declined(), "that is said once");
    }
}
