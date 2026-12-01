//! A session's pending question card (`pendingQuestions`, or a `pending`
//! of kind `question`): the questions an agent (AskUserQuestion, Codex's
//! `request_user_input`) or an MCP server (an elicitation, see
//! [`crate::sessions::elicitation`]) is waiting on. Parsed from the row in
//! `wire::dto::session`.

/// The questions on the card. A row that names a card the client cannot
/// read still holds one (with no questions), so the session reads as
/// waiting on an answer either way.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct QuestionSet {
    pub questions: Vec<Question>,
    /// Changes whenever anything the hub sent for the card changes, words
    /// or not: a new card is answered fresh even if it reads the same.
    pub revision: u64,
}

/// One question on the card.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Question {
    /// The short header (`header`), as sent.
    pub header: Option<String>,
    /// The question itself (`question`), as sent.
    pub question: Option<String>,
    /// The offered answers, one per entry the hub sent.
    pub options: Vec<QuestionOption>,
    /// More than one option may be chosen (`multiSelect`).
    pub multi_select: bool,
    /// The engine's spelling (`multi_select`), which only the elicitation
    /// shape check reads.
    pub multi_select_alias: bool,
    /// The answer must stay hidden (Codex's `secret`).
    pub secret: bool,
}

/// One offered answer: an object's `label`/`description`, or a bare string
/// label.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct QuestionOption {
    pub label: Option<String>,
    pub description: Option<String>,
}

impl Question {
    /// The question's text, trimmed (`""` when it has none).
    pub fn text(&self) -> &str {
        self.question.as_deref().unwrap_or("").trim()
    }
}
