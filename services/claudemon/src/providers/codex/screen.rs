//! Whether a Codex TUI in a plain PTY takes a message now.
//!
//! A message is typed: a paste and an Enter. At a question of Codex's (whether
//! to trust the folder, how to sign in, which model to use, whether a command
//! may run) that Enter is an answer, which is the user's to give. What tells
//! the two apart is the screen: at its prompt the cursor is in it, at a question
//! Codex hides the cursor, or has it in a field of the question's own. A newer
//! one also says it. In doubt nothing is typed.

use std::time::Duration;

use tokio::sync::broadcast::{error::TryRecvError, Receiver};
use tokio::time::Instant;

use crate::providers::{find, TITLE};
use crate::session::SessionStore;

/// What newer versions write once they are up: they show their prompt before
/// that too, and may still ask something. It is there without titles as well.
const IDLE: &[u8] = b"\x1b]7501;state=idle";

/// Before what a newer version is at: `idle`, `working`, `done`, or `blocked`
/// while it asks something, however that looks.
const STATE: &[u8] = b"\x1b]7501;state=";
const BLOCKED: &[u8] = b"blocked";

/// It asks where the cursor is, as it starts and after each resize, and does
/// nothing else for two seconds unless the terminal says so.
const ASKS_WHERE: &[u8] = b"\x1b[6n";

/// How long what it asks may be for a resize of ours: two, one after the other.
const AFTER_OURS: Duration = Duration::from_secs(4);

/// It reads its first input just after that, several messages as one.
const SETTLES: Duration = Duration::from_millis(250);

/// The same where only the screen says that it is up.
const SETTLES_UNSAID: Duration = Duration::from_secs(2);

/// What is on the screen for less may be a frame that is not all there yet.
const A_FRAME: Duration = Duration::from_millis(80);

/// An answer of the user's leads to a prompt before that.
const LEADS_ON: Duration = Duration::from_secs(5);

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
    /// Where the cursor was each time it asked, until it is told.
    asked_where: Vec<(u16, u16)>,
    /// When the engine gave it another size.
    resized: Option<Instant>,
    /// From when on it takes input.
    up: Option<Instant>,
    /// It said so itself.
    said_up: bool,
    /// It says that it asks something.
    is_blocked: bool,
    /// It asked whether to trust the folder, and was at no prompt so far.
    asks_trust: bool,
    was_ready: bool,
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
            asked_where: Vec::new(),
            resized: None,
            up: None,
            said_up: false,
            is_blocked: false,
            asks_trust: false,
            was_ready: false,
            shows: Shows::Neither,
            since: Instant::now(),
        }
    }

    /// Of a TUI that an earlier engine left running.
    pub(super) async fn of_left(store: &SessionStore, session_id: &str) -> Option<Self> {
        let (shown, output) = store.snapshot_and_subscribe(session_id).await?;
        let mut screen = Self::of_new(store, session_id, output);
        screen.take(&shown);
        // That was a while ago.
        screen.asked_where.clear();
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
                    self.asked_where.clear();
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
        let mut drawn = self.tail.len();
        self.tail.extend(chunk);
        for at in memchr::memmem::find_iter(&self.tail, ASKS_WHERE) {
            let asked = at + ASKS_WHERE.len();
            if asked > drawn {
                self.parser.process(&self.tail[drawn..asked]);
                self.asked_where
                    .push(self.parser.screen().cursor_position());
                drawn = asked;
            }
        }
        self.parser.process(&self.tail[drawn..]);
        let mut signs = [TITLE, IDLE].iter();
        if !self.said_up && signs.any(|sign| find(&self.tail, sign).is_some()) {
            self.said_up = true;
            self.is_up_in(SETTLES);
        }
        if let Some(is_blocked) = says_blocked(&self.tail) {
            self.is_blocked = is_blocked;
        }
        let sign = STATE.len() + BLOCKED.len() + 1;
        let over = self.tail.len().saturating_sub(sign);
        self.tail.drain(..over);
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
            // Newer versions show it before they come to ask.
            Shows::Prompt => self.was_ready |= self.up.is_some(),
            Shows::Question(_) => {
                let text = self.parser.screen().contents().to_lowercase();
                self.asks_trust |= !self.was_ready && text.contains("trust");
            }
            Shows::Neither => {}
        }
        if shows != self.shows {
            (self.shows, self.since) = (shows, Instant::now());
        }
    }

    /// The engine gives it another size now.
    pub(super) fn resized(&mut self) {
        self.resized = Some(Instant::now());
    }

    /// What a terminal answers to the questions where the cursor is that came
    /// since the last call.
    pub(super) fn says_where(&mut self, store: &SessionStore, session_id: &str) -> Vec<u8> {
        let asked = std::mem::take(&mut self.asked_where);
        // A browser's terminal that is there answers too, one of our own panes
        // does not, and they look the same. Codex drops a second answer, but an
        // older one takes it for an Escape and text should it read only its
        // first byte. So there is one to ours only, which would hold it up after
        // every restart. This screen is one of the readers.
        let is_ours = (self.resized).is_some_and(|at| at.elapsed() < AFTER_OURS);
        if store.byte_readers(session_id) > 1 && !is_ours {
            return Vec::new();
        }
        let answer = |(row, col)| format!("\x1b[{};{}R", row + 1, col + 1).into_bytes();
        asked.into_iter().flat_map(answer).collect()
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
        is_up && !self.is_blocked && self.shows == Shows::Prompt && self.since.elapsed() >= A_FRAME
    }

    /// Whether the user's answer led away from a prompt for this session: not
    /// trusting its folder leads to the list of all tasks. Says so once.
    pub(super) fn was_declined(&mut self) -> bool {
        let is_up = self.said_up && self.up.is_some_and(|up| up <= Instant::now());
        let elsewhere = self.shows == Shows::Neither && self.since.elapsed() >= LEADS_ON;
        let declined = self.asks_trust && !self.was_ready && is_up && elsewhere;
        self.asks_trust &= !declined;
        declined
    }

    /// Why `text`, which was typed, is back in the prompt: a command that Codex
    /// does not know, or not while it works.
    pub(super) fn gave_back(&self, text: &str) -> Option<&'static str> {
        let screen = self.parser.screen();
        let rows: Vec<String> = screen.rows(0, screen.size().1).collect();
        let name = text.split_whitespace().next().unwrap_or_default();
        let refusals = [
            (format!("Unrecognized command '{name}'"), "it does not know"),
            (
                format!("'{name}' is disabled while"),
                "it does not take while it works",
            ),
        ];
        let (row, _) = screen.cursor_position();
        // Longer ones go on in the rows below.
        let mut above = rows[..=usize::from(row)].iter().rev();
        let begins = above.find_map(|line| line.strip_prefix('›'));
        let plain = |text: &str| text.split_whitespace().collect::<String>();
        let is_there = begins.is_some_and(|line| {
            let line = plain(line);
            !line.is_empty() && plain(text).starts_with(&line)
        });
        let said = |refusal: &String| rows.iter().any(|line| line.contains(refusal));
        let mut refusals = refusals.iter().filter(|(refusal, _)| said(refusal));
        let (_, why) = refusals.next_back()?;
        (is_there && !screen.hide_cursor()).then_some(why)
    }
}

/// Whether the last state in `output` is that Codex asks something; `None`
/// without one that is all there.
fn says_blocked(output: &[u8]) -> Option<bool> {
    let states = memchr::memmem::rfind_iter(output, STATE);
    let mut states = states.map(|at| &output[at + STATE.len()..]);
    states.find_map(|state| {
        let end = state.iter().position(|byte| !byte.is_ascii_alphabetic())?;
        Some(&state[..end] == BLOCKED)
    })
}

/// What is on the screen, and whether that is more than a version shows that is
/// still starting.
fn shown(screen: &vt100::Screen) -> (Shows, bool) {
    let rows: Vec<String> = screen.rows(0, screen.size().1).collect();
    let (row, col) = screen.cursor_position();
    let (above, below) = rows.split_at(usize::from(row) + 1);
    // Not one further up, which is an older message or a question. A draft of
    // more than one line waits for the user too.
    let prompt = above.last().and_then(|line| line.strip_prefix('›'));
    let is_prompt = prompt.is_some_and(|text| !is_choice(text));
    if !screen.hide_cursor() && col >= 2 && is_prompt && !below.iter().any(|row| is_form(row)) {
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

/// `enter submit · esc back`, which is under what Codex asks in a field of its
/// own.
fn is_form(row: &str) -> bool {
    row.split(['|', '·']).any(|key| {
        let key = key.trim();
        key.starts_with("enter submit") || key.starts_with("enter to submit")
    })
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
        // The user looks at all of it first.
        assert!(!tui.writes(&question("  EXEC\n\n  q close"), LONG).await);
        assert!(!tui.1.was_declined());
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

    /// The row with the cursor of Codex 0.180.0, and what is under it.
    #[tokio::test(start_paused = true)]
    async fn a_field_of_a_question_is_no_prompt_with_an_older_message_above_it() {
        let soon = Duration::from_secs(3);
        let shows = |row: &str, under: &str| {
            format!("\x1b[2J\x1b[H› drop it{ROW}{ROW}• well{ROW}{ROW}{row}{ROW}{ROW}{under}\x1b[5;7H{SHOW}")
        };
        let mut tui = Tui::new().await;
        let ready = prompt("  gpt-5.4 default") + "\x1b]7501;state=idle:app=codex\x07";
        assert!(tui.writes(&ready, soon).await);
        for (row, under) in [
            (
                "  › Type your answer",
                "  enter to submit | f6 to decline | esc to cancel",
            ),
            (
                "  › Add notes",
                "  tab or esc to clear notes | enter to submit answer",
            ),
            ("  › Add notes", ""),
            (
                "› Type instructions and press Enter",
                "  enter submit · esc back",
            ),
            ("  two", "  gpt-5.4 default"),
        ] {
            assert!(!tui.writes(&shows(row, under), LONG).await, "{row}");
            assert!(tui.writes(&shows("› one", "  gpt-5.4"), soon).await);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_codex_that_says_it_is_blocked_gets_nothing_until_it_says_more() {
        let soon = Duration::from_secs(3);
        let mut tui = Tui::new().await;
        let ready = prompt("  gpt-5.4 default") + "\x1b]7501;state=idle:app=codex\x07";
        assert!(tui.writes(&ready, soon).await);
        // In two chunks.
        assert!(tui.writes("\x1b]7501;state=bloc", soon).await);
        assert!(!tui.writes("ked:app=codex:kind=question\x07", LONG).await);
        assert!(!tui.writes(&prompt("  gpt-5.4 default"), LONG).await);
        assert!(!tui.writes("\x1b]7501;state=work", soon).await);
        assert!(tui.writes("ing:app=codex\x07", soon).await);
    }

    #[tokio::test(start_paused = true)]
    async fn a_command_codex_does_not_know_is_still_in_its_prompt() {
        let mut tui = Tui::new().await;
        let refused = format!(
            "\x1b[2J\x1b[H• Unrecognized command '/nosuch'. Type \"/\"{ROW}{ROW}› /nosuch do it{ROW}  again{ROW}{ROW}  gpt-5.4\x1b[4;8H{SHOW}"
        );
        tui.writes(&refused, LONG).await;
        let unknown = Some("it does not know");
        assert_eq!(tui.1.gave_back("/nosuch do it again"), unknown);
        assert_eq!(tui.1.gave_back("/model"), None);
        let busy = refused.replace(
            "Unrecognized command '/nosuch'. Type \"/\"",
            "'/nosuch' is disabled while a task is in progress.",
        );
        tui.writes(&busy, LONG).await;
        let not_now = Some("it does not take while it works");
        assert_eq!(tui.1.gave_back("/nosuch do it again"), not_now);
        tui.writes(&refused.replace("› /nosuch do it", "› one"), LONG)
            .await;
        assert_eq!(tui.1.gave_back("/nosuch do it again"), None);
    }

    /// It waits for that, and nobody else may be there to say it.
    #[tokio::test(start_paused = true)]
    async fn a_codex_that_asks_where_its_cursor_is_is_told_once() {
        let mut tui = Tui::new().await;
        tui.writes("\x1b[3;5H\x1b[6n\x1b[9;2H\x1b[", A_FRAME).await;
        tui.writes("6n\x1b[1;1H", A_FRAME).await;
        let Tui(store, screen) = &mut tui;
        assert_eq!(screen.says_where(store, "s"), b"\x1b[3;5R\x1b[9;2R");
        assert!(screen.says_where(store, "s").is_empty());

        // What was asked before an engine came is over.
        let mut again = Screen::of_left(store, "s").await.unwrap();
        assert!(again.says_where(store, "s").is_empty());

        // With a second reader only what a resize of the engine's led to.
        tui.writes("\x1b[6n", A_FRAME).await;
        assert!(tui.1.says_where(&tui.0, "s").is_empty());
        tui.1.resized();
        tui.writes("\x1b[6n", A_FRAME).await;
        assert_eq!(tui.1.says_where(&tui.0, "s"), b"\x1b[1;1R");
        tui.writes("\x1b[6n", AFTER_OURS).await;
        assert!(tui.1.says_where(&tui.0, "s").is_empty());
    }

    /// Codex lists all tasks then, and the folder's prompt beside them.
    #[tokio::test(start_paused = true)]
    async fn a_folder_that_is_not_trusted_leaves_no_prompt_for_this_session() {
        let mut tui = Tui::new().await;
        tui.writes(&question(TRUST), LONG).await;
        assert!(!tui.1.was_declined());
        // One that is trusted can take a moment too.
        let up = question("  Starting") + "\x1b]0;project\x07";
        tui.writes(&up, Duration::from_secs(4)).await;
        assert!(!tui.1.was_declined());
        let tasks = question("  Command Center  │  >_ OpenAI Codex\n  No tasks yet    │ ›")
            + "\x1b]0;project\x07";
        assert!(!tui.writes(&tasks, LONG).await);
        assert_eq!(tui.1.question(), None);
        assert!(tui.1.was_declined());
        assert!(!tui.1.was_declined(), "that is said once");
    }
}
