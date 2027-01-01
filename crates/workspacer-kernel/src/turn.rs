//! How a session's last turn ended, and what a provider's failure text says
//! about it.
//!
//! The engine records a [`TurnEnd`] on the session row whenever a turn is
//! over (`last_turn`; `lastTurn` from the hub), and every client reads the
//! same record: the sidebar's words, the alerts, `ps` and `wait`, and the
//! message queue that must not feed a limit.
use serde::{Deserialize, Serialize};

/// How a turn ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome {
    /// The agent finished it.
    Finished,
    /// An error ended it, its process died, or the agent gave up on it: it
    /// refused, or came to its token or request limit.
    Failed,
    /// The account ran into a usage limit.
    Limit,
    /// The provider refused the login.
    SignIn,
    /// Somebody stopped it.
    Stopped,
    /// Workspacer or the machine went down under it.
    Interrupted,
    /// A tool call was refused without asking anybody (Claude's Auto mode, a
    /// deny rule), and nothing the agent did after it worked.
    Blocked,
}

impl TurnOutcome {
    /// Every outcome.
    pub const ALL: [Self; 7] = [
        Self::Finished,
        Self::Failed,
        Self::Limit,
        Self::SignIn,
        Self::Stopped,
        Self::Interrupted,
        Self::Blocked,
    ];

    /// Its name on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Finished => "finished",
            Self::Failed => "failed",
            Self::Limit => "limit",
            Self::SignIn => "sign_in",
            Self::Stopped => "stopped",
            Self::Interrupted => "interrupted",
            Self::Blocked => "blocked",
        }
    }

    /// The outcome `name` spells; `None` for one this build does not know.
    pub fn from_wire(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|it| it.as_str() == name)
    }

    /// What an error message says ended the turn.
    pub fn of_error(text: &str) -> Self {
        const LIMIT: [&str; 7] = [
            "out of usage credits",
            "out of extra usage",
            "out of credits",
            "credit balance is too low",
            "usage_limit_reached",
            "insufficient_quota",
            "exceeded your current quota",
        ];
        const SIGN_IN: [&str; 8] = [
            "authentication_error",
            "authentication_failed",
            "401 unauthorized",
            "invalid api key",
            "oauth token has expired",
            "not logged in",
            "access token could not be refreshed",
            "please run /login",
        ];
        let lower = text.to_lowercase();
        let says = |words: &[&str]| words.iter().any(|word| lower.contains(word));
        if usage_limit(text).is_some() || says(&LIMIT) {
            Self::Limit
        } else if signed_out(text) || says(&SIGN_IN) {
            Self::SignIn
        } else {
            Self::Failed
        }
    }

    /// An error ended it: the work is not done, and nobody chose that.
    pub fn errored(self) -> bool {
        matches!(self, Self::Failed | Self::Limit | Self::SignIn)
    }

    /// The session needs you until somebody goes on with it or ends it: it
    /// failed, was cut off, or was refused what it had to do. A limit lifts
    /// by itself.
    pub fn needs_you(self) -> bool {
        matches!(
            self,
            Self::Failed | Self::SignIn | Self::Interrupted | Self::Blocked
        )
    }

    /// The work it was given is not done: an error ended it, or it was
    /// refused what it had to do.
    pub fn fell_short(self) -> bool {
        self.errored() || self == Self::Blocked
    }

    /// The turn did what it was asked or somebody stopped it: nothing is
    /// left over once its session is ended.
    pub fn settled(self) -> bool {
        matches!(self, Self::Finished | Self::Stopped)
    }
}

/// How and when a session's last turn ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnEnd {
    /// How.
    pub outcome: TurnOutcome,
    /// Why, for one that did not finish: the provider's words, or how its
    /// process exited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The first words of the last reply, for one that finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
    /// When (epoch ms).
    pub at: i64,
}

impl TurnEnd {
    /// Read a row's `lastTurn`; `None` when it says nothing this build knows.
    pub fn read<'de, D: serde::Deserializer<'de>>(value: D) -> Option<Self> {
        Self::deserialize(value).ok()
    }

    /// Why, in one line that always says something.
    pub fn why(&self) -> &str {
        match self.reason.as_deref().map(str::trim) {
            Some(reason) if !reason.is_empty() => reason,
            _ => match self.outcome {
                TurnOutcome::Finished => "it finished",
                TurnOutcome::Failed => "its turn failed",
                TurnOutcome::Limit => "it hit a usage limit",
                TurnOutcome::SignIn => "its provider needs a sign-in",
                TurnOutcome::Stopped => "it was stopped before it finished",
                TurnOutcome::Interrupted => "it was cut off before it finished",
                TurnOutcome::Blocked => "it was refused a permission it needed",
            },
        }
    }
}

/// When a usage limit lifts, as the provider put it.
#[derive(Clone, Debug, PartialEq)]
pub enum LimitReset {
    /// An epoch in seconds (Claude's older `…limit reached|<epoch>` form).
    At(i64),
    /// The provider's own words: "3pm (America/Toronto)", "in 2 hours 5
    /// minutes", "at 3:05 PM".
    Text(String),
}

/// A provider's "you've hit your limit" reply. It arrives as plain assistant
/// text (Codex's as a `⚠️ Error:` line), so without this it reads as a bare
/// sentence the agent said.
#[derive(Clone, Debug, PartialEq)]
pub struct UsageLimit {
    /// "5-hour", "Weekly", "Opus"… when the message names one.
    pub window: Option<String>,
    /// When it lifts.
    pub reset: Option<LimitReset>,
    /// Anything else it said, such as Codex's upgrade advice.
    pub detail: Option<String>,
}

impl UsageLimit {
    /// The limit in one line.
    pub fn title(&self) -> String {
        match &self.window {
            Some(window) => format!("{window} limit reached"),
            None => "Usage limit reached".into(),
        }
    }

    /// When it lifts (Unix seconds), for one said at `said`. `None` for a
    /// clock time: that is for people to read.
    pub fn resets_at(&self, said: i64) -> Option<i64> {
        let words = match self.reset.as_ref()? {
            LimitReset::At(at) => return Some(*at),
            LimitReset::Text(text) => text.strip_prefix("in ")?,
        };
        let mut wait = 0i64;
        let mut count = None;
        for word in words.split_whitespace() {
            let word = word.trim_end_matches([',', '.']);
            if let Ok(number) = word.parse::<u32>() {
                count = Some(i64::from(number));
                continue;
            }
            let unit = match word.trim_end_matches('s') {
                "day" => 86_400,
                "hour" => 3_600,
                "minute" => 60,
                "second" => 1,
                _ => continue,
            };
            wait += count.take()? * unit;
        }
        (wait > 0).then_some(said + wait)
    }
}

/// `text` without a leading `Error:` marker.
pub fn strip_error_marker(text: &str) -> &str {
    let mut text = text.trim();
    for prefix in ["⚠️ Error:", "⚠ Error:", "API Error:", "Error:"] {
        if let Some(rest) = text.strip_prefix(prefix) {
            text = rest.trim_start();
        }
    }
    text
}

/// Whether the whole row is Claude saying it has no working login ("Not
/// logged in · Please run /login", "Please run /login · API Error: 401 …"; run
/// without a terminal, "Failed to authenticate. API Error: 401 …").
/// `/login` cannot run in a chat, so the row needs another way in.
pub fn signed_out(text: &str) -> bool {
    let text = strip_error_marker(text);
    if text.len() > 400 || text.contains("\n\n") {
        return false;
    }
    let headless = text
        .strip_prefix("Failed to authenticate")
        .is_some_and(|rest| {
            [
                ". API Error: 401",
                ": OAuth ",
                ": this login ",
                ": your claude.ai login ",
            ]
            .iter()
            .any(|why| rest.starts_with(why))
        });
    headless || text.starts_with("Please run /login") || text.contains(" · Please run /login")
}

/// `Some` only when the whole row is a usage-limit notice: a short, single
/// paragraph, so an agent that merely talks about limits keeps its prose.
pub fn usage_limit(text: &str) -> Option<UsageLimit> {
    let text = strip_error_marker(text);
    if text.is_empty() || text.len() > 400 || text.contains("\n\n") || text.contains("```") {
        return None;
    }
    let text = text.replace('’', "'");
    let lower = text.to_lowercase();
    // Byte offsets found in `lower` index `text`; a case change that resized
    // a character would make them miss.
    if lower.len() != text.len() {
        return None;
    }
    // Claude's older form: "Claude AI usage limit reached|1752159600".
    if let Some((_, epoch)) = text
        .split_once('|')
        .filter(|(head, _)| head.to_lowercase().ends_with("usage limit reached"))
    {
        let at = epoch.trim().parse::<i64>().ok()?;
        return Some(UsageLimit {
            window: None,
            reset: Some(LimitReset::At(at)),
            detail: None,
        });
    }
    // "You've hit your weekly limit · resets …", "You've hit your usage
    // limit. Upgrade to Pro … or try again in 2 hours."
    let window = if let Some(rest) = [
        "you've hit your ",
        "you have hit your ",
        "you've reached your ",
    ]
    .iter()
    .find_map(|p| lower.strip_prefix(p))
    {
        let at = rest.find("limit")?;
        let offset = text.len() - rest.len();
        text[offset..offset + at].trim().to_owned()
    } else {
        // "5-hour limit reached ∙ resets 3pm", "Claude usage limit reached."
        let at = lower.find(" limit reached")?;
        let head = &text[..at];
        if head.contains(['.', '\n']) || head.split_whitespace().count() > 3 {
            return None;
        }
        head.trim_start_matches("Claude AI ")
            .trim_start_matches("Claude ")
            .trim()
            .to_owned()
    };
    let window = (!window.is_empty() && !window.eq_ignore_ascii_case("usage")).then(|| {
        let mut chars = window.chars();
        chars
            .next()
            .map(|c| c.to_uppercase().chain(chars).collect())
            .unwrap_or_default()
    });

    // The reset clause, in the order the providers word it.
    const MARKERS: [(&str, &str); 6] = [
        ("your limit will reset at ", "at "),
        ("resets at ", "at "),
        ("resets ", ""),
        ("reset at ", "at "),
        ("try again in ", "in "),
        ("try again at ", "at "),
    ];
    let found = MARKERS
        .iter()
        .filter_map(|(marker, lead)| lower.find(marker).map(|at| (at, *marker, *lead)))
        .min_by_key(|(at, ..)| *at);
    let reset = found.map(|(at, marker, lead)| {
        let rest = &text[at + marker.len()..];
        let rest = rest.split(". ").next().unwrap_or(rest);
        LimitReset::Text(format!("{lead}{}", rest.trim().trim_end_matches('.')))
    });

    // What is left past the first sentence and before the reset clause.
    let first_end = text.find(". ").map(|at| at + 2);
    let detail = first_end.and_then(|start| {
        let end = found.map_or(text.len(), |(at, ..)| at).max(start);
        let detail = text[start..end]
            .trim()
            .trim_end_matches(',')
            .trim_end_matches(" or")
            .trim_end_matches('.')
            .trim();
        (!detail.is_empty()).then(|| format!("{detail}."))
    });
    Some(UsageLimit {
        window,
        reset,
        detail,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_limit_says_when_it_lifts() {
        let lifts = |text: &str| usage_limit(text).unwrap().resets_at(1_000);
        assert_eq!(
            lifts("Claude AI usage limit reached|1752159600"),
            Some(1_752_159_600)
        );
        assert_eq!(
            lifts("You've hit your usage limit. Upgrade to Pro or try again in 2 hours 5 minutes."),
            Some(1_000 + 7_500)
        );
        assert_eq!(
            lifts("You've hit your usage limit. Try again in 1 day, 1 hour."),
            Some(1_000 + 90_000)
        );
        assert_eq!(lifts("You've hit your session limit · resets 3pm"), None);
    }

    #[test]
    fn an_error_is_told_from_a_limit_and_a_sign_in() {
        for (text, outcome) in [
            (
                "You've hit your session limit · resets 3pm",
                TurnOutcome::Limit,
            ),
            (
                "⚠️ Error: You've hit your usage limit. Try again in 2 hours.",
                TurnOutcome::Limit,
            ),
            (
                "Claude AI usage limit reached|1752159600",
                TurnOutcome::Limit,
            ),
            ("You're out of usage credits.", TurnOutcome::Limit),
            ("Not logged in · Please run /login", TurnOutcome::SignIn),
            (
                "API Error: 401 {\"type\":\"authentication_error\"}",
                TurnOutcome::SignIn,
            ),
            ("API Error: 529 overloaded", TurnOutcome::Failed),
            ("API Error: 429 rate_limit_error", TurnOutcome::Failed),
            ("", TurnOutcome::Failed),
        ] {
            assert_eq!(TurnOutcome::of_error(text), outcome, "{text}");
        }
    }

    #[test]
    fn a_turn_end_reads_back_and_one_not_known_reads_as_none() {
        for outcome in TurnOutcome::ALL {
            let end = TurnEnd {
                outcome,
                reason: Some("why".into()),
                reply: None,
                at: 5,
            };
            let wire = serde_json::to_value(&end).unwrap();
            assert_eq!(wire["outcome"], outcome.as_str());
            assert_eq!(TurnEnd::read(&wire), Some(end));
            assert_eq!(TurnOutcome::from_wire(outcome.as_str()), Some(outcome));
        }
        let newer = serde_json::json!({"outcome":"vaporized","at":1});
        assert_eq!(TurnEnd::read(&newer), None);
        assert_eq!(TurnEnd::read(&serde_json::Value::Null), None);
    }
}
