//! Telling the user that a session needs them, failed or finished: which
//! changes of a session say so, and the bell and desktop notification the
//! terminal is asked for.
//!
//! What counts follows the desktop app's own alerts (`attention_transition` in
//! `apps/native/src/sessions/session.rs`).

use std::fmt;
use std::time::{Duration, Instant};

use crossterm::Command;
use workspacer_kernel::sidebar::state::Life;
use workspacer_kernel::sidebar::status::{asks_answer, asks_site, asks_tool, one_line, ASKS_PLAN};
use workspacer_kernel::sidebar::{delegated, provider_running, Delegated, Row, Work};
use workspacer_kernel::turn::{TurnEnd, TurnOutcome};
use workspacer_kernel::{Provider, SessionMode};

use crate::types::{question_fingerprint, Agent};

/// How an alert reaches the user (`alerts` in `tui.json`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Alerts {
    /// The bell, and a desktop notification from a terminal that has them.
    #[default]
    Desktop,
    /// The bell alone.
    Bell,
    /// Nothing, not even in the header.
    Off,
}

impl Alerts {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "desktop" => Some(Self::Desktop),
            "bell" => Some(Self::Bell),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

/// Something about a session the user should hear of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    pub title: &'static str,
    /// What it asks for, or why it failed.
    pub about: Option<String>,
}

const SITE: &str = "A site needs your OK";

/// What became of `new` since it was `old` that the user should hear of.
pub fn alert(old: &Agent, new: &Agent, fleet: &[Agent]) -> Option<Alert> {
    // A linked machine out of reach: this is its last known state.
    if new.hub_offline {
        return None;
    }
    if new.is_waiting() {
        return request(old, new).map(|title| Alert {
            title,
            about: match new.site.as_deref() {
                Some(site) if new.site != old.site && title == SITE => Some(asks_site(site)),
                _ => wants(new),
            },
        });
    }
    let was_working = old.is_busy() || old.is_waiting();
    if !was_working || !(new.is_stopped() || new.mode == SessionMode::Input) {
        return None;
    }
    // A child's result goes to its parent, and a turn that only handed work
    // to agents is not done: neither waits on the user.
    let elsewhere = || {
        let fleet: Vec<_> = fleet.iter().map(Rostered).collect();
        new.parent.is_some() || delegated(&Rostered(new), &fleet) == Some(Delegated::Agents)
    };
    let title = match new.last_turn.as_ref().map(|turn| turn.outcome) {
        Some(TurnOutcome::Failed) => "Work failed",
        Some(TurnOutcome::Limit) => "Usage limit reached",
        Some(TurnOutcome::SignIn) => "Sign-in needed",
        Some(TurnOutcome::Blocked) => "An action was blocked",
        // Whoever stopped it, or closed the app under it, knows.
        Some(TurnOutcome::Stopped | TurnOutcome::Interrupted) => return None,
        None | Some(TurnOutcome::Finished) if new.is_stopped() => return None,
        None | Some(TurnOutcome::Finished) => "Work completed",
    };
    if elsewhere() {
        return None;
    }
    let short = new.last_turn.as_ref().filter(|t| t.outcome.fell_short());
    Some(Alert {
        title,
        about: short.and_then(|turn| turn.reason.clone()),
    })
}

/// What `new` asks for that `old` did not.
fn request(old: &Agent, new: &Agent) -> Option<&'static str> {
    // The mode may come ahead of the request itself: that is told once.
    let told = |mode| old.mode == mode && old.pending.is_none();
    if new.approval().is_some() && !same_approval(old, new) && !told(SessionMode::Approval) {
        return Some("Approval needed");
    }
    if let Some(questions) = new.questions().filter(|questions| !questions.is_empty()) {
        let before = old.questions().map(question_fingerprint);
        if before != Some(question_fingerprint(questions)) && !told(SessionMode::Question) {
            return Some("Your answer is needed");
        }
    }
    if new.site.is_some() && new.site != old.site {
        return Some(SITE);
    }
    if old.is_waiting() {
        return None;
    }
    match new.mode {
        SessionMode::Approval => Some("Approval needed"),
        SessionMode::Question => Some("Your answer is needed"),
        _ => None,
    }
}

/// By the engine's id where both have one, else by what would run.
fn same_approval(old: &Agent, new: &Agent) -> bool {
    let (Some((was, before)), Some((tool, raw))) = (old.approval(), new.approval()) else {
        return false;
    };
    let id = |raw: &serde_json::Value| {
        raw.get("pending_id")
            .and_then(|id| id.as_str().map(str::to_owned))
    };
    match (id(before), id(raw)) {
        (Some(before), Some(id)) => before == id,
        _ => was == tool && old.approval_input() == new.approval_input(),
    }
}

/// What a waiting session asks for, in one line.
fn wants(agent: &Agent) -> Option<String> {
    if agent.waiting_plan().is_some() {
        return Some(ASKS_PLAN.to_owned());
    }
    if let Some((tool, _)) = agent.approval() {
        let input = agent.approval_input();
        let about = ["command", "file_path"]
            .iter()
            .find_map(|key| input?.get(key)?.as_str())
            .and_then(|text| text.lines().next());
        return Some(asks_tool(tool, about.unwrap_or("")));
    }
    if let Some((first, more)) = agent.questions().and_then(<[_]>::split_first) {
        let text = Some(first.question.as_str()).filter(|text| !text.is_empty());
        return Some(asks_answer(text.or(first.header.as_deref())?, more.len()));
    }
    agent.site.as_deref().map(asks_site)
}

/// An [`Agent`] as the kernel's shared rules read one.
struct Rostered<'a>(&'a Agent);

impl Row for Rostered<'_> {
    fn id(&self) -> &str {
        self.0.session_id.as_str()
    }
    fn parent(&self) -> &str {
        self.0.parent.as_ref().map_or("", |id| id.as_str())
    }
    fn provider(&self) -> Provider {
        self.0.provider.clone()
    }
    fn continues_from(&self) -> &str {
        ""
    }
    fn life(&self) -> Life<'_> {
        Life {
            mode: Some(&self.0.mode),
            ended: false,
            starting: self.0.starting,
            approval: self.0.approval().is_some(),
            question: self.0.has_question(),
            site: self.0.site.is_some(),
        }
    }
    fn work(&self) -> Work {
        let running = |child: &crate::types::Child| provider_running(&child.status);
        let subagents = self.0.subagents.iter().flatten();
        let mut tasks = self.0.background_task_list.iter().flatten();
        Work {
            agents: subagents.clone().any(running) || tasks.any(|task| task.is_agent_at_work()),
            subagents_ended: !subagents.clone().any(running),
            ..Work::default()
        }
    }
    fn tool_calls(&self) -> Option<u64> {
        Some(self.0.tool_calls)
    }
    fn created(&self) -> Option<i64> {
        None
    }
    fn last_activity(&self) -> Option<i64> {
        None
    }
    fn completed(&self) -> Option<i64> {
        None
    }
    fn surfaced(&self) -> Option<i64> {
        None
    }
    fn last_turn(&self) -> Option<&TurnEnd> {
        self.0.last_turn.as_ref()
    }
}

/// Whether the user is looking at this terminal, as far as it can be told.
#[derive(Debug, Default)]
pub struct Presence {
    /// What the terminal last said; `None` until it says anything.
    focused: Option<bool>,
    /// It will say when the user leaves, so until then they are here.
    pub reports: bool,
    typed: Option<Instant>,
}

impl Presence {
    /// How long after a key the user counts as here, where the terminal does
    /// not say.
    const LINGERS: Duration = Duration::from_secs(60);

    pub fn focus(&mut self, on: bool) {
        self.focused = Some(on);
    }

    pub fn typed(&mut self) {
        self.typed = Some(Instant::now());
        // Keys only come to a focused terminal.
        self.focused = self.focused.map(|_| true);
    }

    pub fn here(&self) -> bool {
        self.focused.unwrap_or_else(|| {
            self.reports || self.typed.is_some_and(|at| at.elapsed() < Self::LINGERS)
        })
    }
}

/// `text` in one line, with nothing a terminal would act on or show in another
/// order: names, questions and commands are written by agents.
pub fn plain(text: &str) -> String {
    let turns = |c| matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    one_line(&text.replace(turns, "").replace(char::is_control, " "))
}

/// What the terminal is asked for: its bell and, with a text, a desktop
/// notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ring {
    pub notify: Option<String>,
}

/// How the terminal around the TUI takes a notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Around {
    Terminal,
    /// tmux passes on only what is wrapped for it.
    Tmux,
    /// GNU screen, or a tmux that calls itself that: only the bell is sure.
    Screen,
    /// The Linux console: it has no notifications, and prints what it does
    /// not know.
    Console,
}

impl Around {
    pub fn read() -> Self {
        if std::env::var_os("TMUX").is_some() {
            Self::Tmux
        } else {
            Self::of(&std::env::var("TERM").unwrap_or_default())
        }
    }

    /// By `TERM`, which unlike `TMUX` comes along over ssh.
    fn of(term: &str) -> Self {
        match term {
            "linux" => Self::Console,
            _ if term.starts_with("tmux") => Self::Tmux,
            _ if term.starts_with("screen") => Self::Screen,
            _ => Self::Terminal,
        }
    }

    /// Whether it can be counted on to say when it loses the focus. tmux does
    /// only with its `focus-events` on.
    pub fn reports_focus(self) -> bool {
        self == Self::Terminal
    }
}

impl Ring {
    pub fn within(self, around: Around) -> impl Command {
        Rung(self, around)
    }
}

struct Rung(Ring, Around);

impl Command for Rung {
    fn write_ansi(&self, f: &mut impl fmt::Write) -> fmt::Result {
        // OSC 9: iTerm2's, which kitty, Ghostty, WezTerm and foot know too.
        // The rest ignore it, but all of them know the bell.
        if let Some(text) = &self.0.notify {
            let text = plain(text);
            match self.1 {
                Around::Terminal => write!(f, "\x1b]9;{text}\x1b\\")?,
                Around::Tmux => write!(f, "\x1bPtmux;\x1b\x1b]9;{text}\x1b\x1b\\\x1b\\")?,
                Around::Console | Around::Screen => {}
            }
        }
        f.write_char('\x07')
    }

    /// A Windows console from before escape codes goes without.
    #[cfg(windows)]
    fn execute_winapi(&self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn agent(row: Value) -> Agent {
        let mut whole = json!({"session_id": "s1", "cwd": "/repo", "mode": "input"});
        for (key, value) in row.as_object().unwrap() {
            whole[key] = value.clone();
        }
        serde_json::from_value(whole).unwrap()
    }

    fn mode(mode: &str) -> Agent {
        agent(json!({ "mode": mode }))
    }

    fn ended(mode: &str, outcome: &str) -> Agent {
        agent(json!({"mode": mode, "last_turn": {"outcome": outcome, "at": 1, "reason": "why"}}))
    }

    fn approval(command: &str) -> Agent {
        agent(
            json!({"mode": "approval", "pending": {"kind": "approval", "tool": "Bash",
            "raw": {"tool_input": {"command": command}}}}),
        )
    }

    fn title(old: &Agent, new: &Agent) -> Option<&'static str> {
        alert(old, new, std::slice::from_ref(new)).map(|alert| alert.title)
    }

    #[test]
    fn a_session_that_asks_says_what_once() {
        let busy = mode("responding");
        let asks = approval("cargo test\n--all");
        assert_eq!(
            alert(&busy, &asks, &[]),
            Some(Alert {
                title: "Approval needed",
                about: Some("Bash: cargo test".into())
            })
        );
        assert_eq!(alert(&asks, &asks.clone(), &[]), None);
        // The next request, seen without the turn going on in between.
        assert_eq!(title(&asks, &approval("rm x")), Some("Approval needed"));
        // The same again is another one by its id, where there is one.
        let numbered = |id: &str| {
            agent(
                json!({"mode": "approval", "pending": {"kind": "approval", "tool": "Bash",
                "raw": {"pending_id": id, "tool_input": {"command": "ls"}}}}),
            )
        };
        assert_eq!(title(&numbered("1"), &numbered("1")), None);
        assert!(title(&numbered("1"), &numbered("2")).is_some());
        assert_eq!(title(&numbered("1"), &approval("ls")), None);
        // A question that could not be read still holds the session up.
        let unread =
            agent(json!({"mode": "question", "pending": {"kind": "question", "questions": []}}));
        assert_eq!(title(&busy, &unread), Some("Your answer is needed"));
        assert_eq!(title(&unread, &unread), None);
        // The mode came first, then the row with the request itself.
        assert_eq!(title(&busy, &mode("approval")), Some("Approval needed"));
        assert_eq!(title(&mode("approval"), &asks), None);

        let question = agent(json!({"mode": "question", "pending": {"kind": "question",
            "questions": [{"question": "Which?", "options": []}, {"question": "Why?", "options": []}]}}));
        assert_eq!(
            alert(&busy, &question, &[]),
            Some(Alert {
                title: "Your answer is needed",
                about: Some("Which? (+1 more)".into())
            })
        );
        let mut site = mode("responding");
        site.site = Some("https://a.test".into());
        assert_eq!(title(&busy, &site), Some("A site needs your OK"));
        // An approval meanwhile, and back to the site told of before.
        let mut both = asks.clone();
        both.site = site.site.clone();
        assert_eq!(title(&site, &both), Some("Approval needed"));
        assert_eq!(title(&both, &site), None);
        // The site comes while the approval is still open.
        assert_eq!(title(&asks, &both), Some("A site needs your OK"));
    }

    #[test]
    fn a_turn_that_ended_says_how() {
        let busy = mode("responding");
        for (outcome, at_prompt, over) in [
            ("finished", Some("Work completed"), None),
            ("failed", Some("Work failed"), Some("Work failed")),
            (
                "limit",
                Some("Usage limit reached"),
                Some("Usage limit reached"),
            ),
            ("sign_in", Some("Sign-in needed"), Some("Sign-in needed")),
            (
                "blocked",
                Some("An action was blocked"),
                Some("An action was blocked"),
            ),
            ("stopped", None, None),
            ("interrupted", None, None),
        ] {
            assert_eq!(title(&busy, &ended("input", outcome)), at_prompt);
            assert_eq!(title(&busy, &ended("stopped", outcome)), over);
            // It was so already when it was first seen, or did not move.
            assert_eq!(title(&mode("input"), &ended("input", outcome)), None);
            assert_eq!(title(&mode("unknown"), &ended("input", outcome)), None);
        }
        let about = |new: Agent| alert(&busy, &new, &[]).unwrap().about;
        assert_eq!(about(ended("input", "failed")).as_deref(), Some("why"));
        assert_eq!(about(ended("input", "finished")), None);
        // An older daemon says no outcome.
        assert_eq!(title(&busy, &mode("input")), Some("Work completed"));
        // Allowed and done between two reads.
        assert_eq!(
            title(&approval("ls"), &ended("input", "finished")),
            Some("Work completed")
        );
    }

    #[test]
    fn work_that_goes_on_elsewhere_is_not_finished() {
        let busy = mode("responding");
        let child = |mode: &str| {
            agent(
                json!({"session_id": "c", "mode": mode, "parentSessionId": "s1",
                "last_turn": {"outcome": "finished", "at": 1}}),
            )
        };
        // A child's result is its parent's to hear, its question is not.
        assert_eq!(title(&child("responding"), &child("input")), None);
        assert!(title(&child("responding"), &child("approval")).is_some());

        let done = ended("input", "finished");
        let with = |child: Agent| alert(&busy, &done, &[done.clone(), child]);
        assert_eq!(with(child("responding")), None);
        assert!(with(child("input")).is_some());

        for (key, row, at_work) in [
            ("subagents", json!([{"id": "a", "status": "running"}]), true),
            (
                "subagents",
                json!([{"id": "a", "status": "completed"}]),
                false,
            ),
            (
                "background_task_list",
                json!([{"id": "t", "taskType": "local_agent", "status": "running"}]),
                true,
            ),
            (
                "background_task_list",
                json!([{"id": "t", "taskType": "local_bash", "status": "running"}]),
                false,
            ),
        ] {
            let new = agent(json!({ key: row }));
            assert_eq!(title(&busy, &new).is_none(), at_work, "{key} {new:?}");
        }
    }

    #[test]
    fn an_unreachable_machine_is_not_news() {
        let mut gone = approval("ls");
        gone.hub_offline = true;
        assert_eq!(title(&mode("responding"), &gone), None);
    }

    #[test]
    fn the_terminal_gets_the_bell_and_a_text_it_cannot_act_on() {
        let written = |notify: Option<&str>, around| {
            let mut out = String::new();
            let ring = Ring {
                notify: notify.map(str::to_owned),
            };
            ring.within(around).write_ansi(&mut out).unwrap();
            out
        };
        assert_eq!(written(None, Around::Terminal), "\x07");
        assert_eq!(
            written(Some("a\x1b\\\x07b\u{9c}\n\u{202e}c"), Around::Terminal),
            "\x1b]9;a \\ b c\x1b\\\x07"
        );
        assert_eq!(
            written(Some("hi"), Around::Tmux),
            "\x1bPtmux;\x1b\x1b]9;hi\x1b\x1b\\\x1b\\\x07"
        );
        assert_eq!(written(Some("hi"), Around::Console), "\x07");
        for (term, around) in [
            ("xterm-ghostty", Around::Terminal),
            ("tmux-256color", Around::Tmux),
            ("screen-256color", Around::Screen),
            ("linux", Around::Console),
        ] {
            assert_eq!(Around::of(term), around);
            assert_eq!(around.reports_focus(), around == Around::Terminal);
        }
    }

    #[test]
    fn a_key_says_the_user_is_here_until_the_terminal_says_otherwise() {
        let mut user = Presence::default();
        assert!(!user.here());
        user.typed();
        assert!(user.here());
        user.focus(false);
        assert!(!user.here());
        user.typed();
        assert!(user.here());
        user.typed = None;
        assert!(user.here(), "the terminal has the focus");
        let user = Presence {
            reports: true,
            ..Presence::default()
        };
        assert!(user.here(), "it would have said that the user left");
    }
}
