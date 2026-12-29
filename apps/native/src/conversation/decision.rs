//! What was decided on a pending request, as the engine records it in the
//! conversation (a `decision` item): the words its chip, line or receipt
//! shows. A decision never says who made it (a supervising agent settles
//! requests the same way), so neither do the words.
use serde::{Deserialize, Serialize};

use super::presentation::{Tool, head};
use super::transcript::Item;

/// Longest text one field keeps in the retained transcript.
const MAX_TEXT: usize = 4_000;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DecidedQuestion {
    pub question: String,
    pub header: Option<String>,
    pub multi_select: bool,
    pub options: Vec<String>,
    /// Absent when left blank, or when `secret`.
    pub answer: Option<String>,
    /// The answer was sensitive, so the engine kept none.
    pub secret: bool,
}

impl DecidedQuestion {
    /// What its row in a receipt is called.
    pub fn label(&self) -> &str {
        self.header
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .unwrap_or(&self.question)
    }

    pub fn answer_text(&self) -> &str {
        match self.answer.as_deref().map(str::trim) {
            Some(answer) if !answer.is_empty() => answer,
            _ if self.secret => "Answered, not shown",
            _ => "No answer",
        }
    }

    /// Whether the answer picked `option`: the whole of it, or one of the
    /// labels a multiple choice joins with ", ".
    pub fn chose(&self, option: &str) -> bool {
        let Some(answer) = self.answer.as_deref().map(str::trim) else {
            return false;
        };
        answer == option
            || (self.multi_select && format!(", {answer}, ").contains(&format!(", {option}, ")))
    }

    /// The answer was typed rather than picked.
    pub fn typed(&self) -> bool {
        self.answer.is_some() && !self.options.iter().any(|o| self.chose(o))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Decision {
    pub subject: String,
    pub outcome: String,
    pub request_id: String,
    pub tool: String,
    pub summary: String,
    pub rule: String,
    pub note: String,
    pub questions: Vec<DecidedQuestion>,
    pub at_ms: Option<i64>,
}

impl Decision {
    /// `None` for anything but a `decision` item this client can word.
    pub fn from_item(item: &Item) -> Option<Self> {
        if item.kind != "decision"
            || !matches!(
                item.outcome.as_str(),
                "allowed" | "allowed_always" | "denied" | "answered" | "declined" | "blocked"
            )
        {
            return None;
        }
        Some(Self {
            subject: head(&item.subject, 64),
            outcome: item.outcome.clone(),
            request_id: head(&item.request_id, 512),
            tool: head(&item.tool, 256),
            summary: head(&item.summary, MAX_TEXT),
            rule: head(&item.rule, MAX_TEXT),
            note: head(&item.note, MAX_TEXT),
            questions: item
                .questions
                .iter()
                .take(32)
                .filter_map(|q| serde_json::from_value(q.clone()).ok())
                .collect(),
            at_ms: item
                .timestamp
                .as_deref()
                .and_then(super::timing::parse_timestamp),
        })
    }

    /// It did not go ahead: somebody said no, or the provider refused it by
    /// itself.
    pub fn denied(&self) -> bool {
        matches!(self.outcome.as_str(), "denied" | "declined" | "blocked")
    }

    /// What the note is: the words given with a denial, or why the provider
    /// refused.
    pub fn note_label(&self) -> &'static str {
        if self.outcome == "blocked" {
            "Why"
        } else {
            "Note"
        }
    }

    /// A question set or a plan: it reads as a card of its own, where a
    /// permission belongs to the call it let through.
    pub fn is_receipt(&self) -> bool {
        self.subject == "plan" || (self.subject == "question" && !self.questions.is_empty())
    }

    /// What was decided, in a chip's few words.
    pub fn verdict(&self) -> String {
        match (self.subject.as_str(), self.outcome.as_str()) {
            ("plan", "denied") => "Kept planning".into(),
            ("plan", _) => "Plan approved".into(),
            ("question", _) => match self.questions.len() {
                0 | 1 => "Question answered".into(),
                n => format!("{n} questions answered"),
            },
            (_, "allowed_always") => "Allowed this session".into(),
            (_, "allowed") => "Allowed once".into(),
            (_, "answered") => "Answered".into(),
            (_, "declined") => "Declined".into(),
            (_, "blocked") => "Blocked".into(),
            _ => "Denied".into(),
        }
    }

    /// What it was about: the tool, or the MCP server that asked.
    pub fn about(&self) -> String {
        match self.subject.as_str() {
            "elicitation" if !self.summary.is_empty() => format!("MCP server “{}”", self.summary),
            "question" | "plan" => String::new(),
            _ => self.tool.clone(),
        }
    }

    /// The command or target it was about.
    pub fn target(&self) -> &str {
        match self.subject.as_str() {
            "approval" => &self.summary,
            _ => "",
        }
    }

    pub fn copy_text(&self) -> String {
        let mut lines = vec![
            [self.verdict(), self.about(), self.target().to_owned()]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" · "),
        ];
        lines.extend(
            self.questions
                .iter()
                .map(|q| format!("{}: {}", q.label(), q.answer_text())),
        );
        if !self.note.is_empty() {
            lines.push(format!("{}: {}", self.note_label(), self.note));
        }
        lines.join("\n")
    }

    pub fn bytes(&self) -> usize {
        self.summary.len()
            + self.rule.len()
            + self.note.len()
            + self.request_id.len()
            + self
                .questions
                .iter()
                .map(|q| {
                    q.question.len()
                        + q.answer.as_ref().map_or(0, String::len)
                        + q.options.iter().map(String::len).sum::<usize>()
                })
                .sum::<usize>()
    }
}

/// The plan a call proposed, and its title: the first heading, else the
/// first line.
pub fn proposed_plan(tool: &Tool) -> Option<(String, String)> {
    let plan = tool.value()["plan"].as_str()?.trim().to_owned();
    let title = plan
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with('#'))
        .or_else(|| plan.lines().map(str::trim).find(|line| !line.is_empty()))?
        .trim_start_matches('#')
        .trim();
    Some((head(title, 200), plan))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn decision(value: serde_json::Value) -> Decision {
        Decision::from_item(&serde_json::from_value(value).unwrap()).unwrap()
    }

    #[test]
    fn words_say_what_was_decided_and_never_by_whom() {
        let of = |subject: &str, outcome: &str| {
            decision(json!({"kind":"decision","subject":subject,"outcome":outcome})).verdict()
        };
        assert_eq!(of("approval", "allowed"), "Allowed once");
        assert_eq!(of("approval", "allowed_always"), "Allowed this session");
        assert_eq!(of("approval", "denied"), "Denied");
        assert_eq!(of("plan", "allowed"), "Plan approved");
        assert_eq!(of("plan", "denied"), "Kept planning");
        assert_eq!(of("elicitation", "declined"), "Declined");
        let blocked = decision(
            json!({"kind":"decision","subject":"approval","outcome":"blocked",
            "tool":"Bash","summary":"git push","note":"Auto mode: skips review"}),
        );
        assert!(blocked.denied());
        assert_eq!(
            blocked.copy_text(),
            "Blocked · Bash · git push\nWhy: Auto mode: skips review"
        );
        // A newer engine's outcome is left out rather than misread.
        let unknown = json!({"kind":"decision","subject":"approval","outcome":"deferred"});
        assert!(Decision::from_item(&serde_json::from_value(unknown).unwrap()).is_none());
    }

    #[test]
    fn a_joined_answer_lights_each_option_it_names() {
        let q = |answer: &str, multi: bool| DecidedQuestion {
            multi_select: multi,
            options: vec!["Tests".into(), "Clippy, strict".into(), "Lint".into()],
            answer: Some(answer.into()),
            ..Default::default()
        };
        let many = q("Tests, Clippy, strict", true);
        assert!(many.chose("Tests") && many.chose("Clippy, strict"));
        assert!(!many.chose("Lint") && !many.typed());
        assert!(!q("Tests, Lint", false).chose("Tests"));
        assert!(q("Something else", true).typed());
    }

    #[test]
    fn a_plan_is_titled_by_its_heading() {
        let tool = Tool {
            input: json!({"plan":"Intro\n\n## Move the store\n\nSteps"}).to_string(),
            ..Default::default()
        };
        assert_eq!(proposed_plan(&tool).unwrap().0, "Move the store");
        assert!(proposed_plan(&Tool::default()).is_none());
    }
}
