//! The line the Hub puts above a message one agent sends another, naming who
//! wrote it, and how to read it back.
//!
//! The message reaches its session as an ordinary user turn, so the text is
//! all that says the user did not write it: the receiving agent reads the
//! line, and every client shows the sender's name in its place. The browser
//! clients parse the same grammar (`parseAgentMessage` in
//! `services/hub-rs/assets/web/`); `contracts/agent-message-cases.json` pins
//! it for all of them.

const LEAD: &str = "[fleet] session:";
const TAIL: &str = " says:";
/// Follows the name of the user's own assistant. The user may have named it
/// anything, so this is what says the sender is it.
const ASSISTANT: &str = ", the user's assistant";

/// The header of a message from `session`, up to and including its newline.
/// `label` names the sender; empty when nothing recorded a name.
pub fn agent_message_header(session: &str, label: &str) -> String {
    // The header is one line, whatever the name holds.
    let label = label.split_whitespace().collect::<Vec<_>>().join(" ");
    // Only the assistant is called that: see [`assistant_message_header`].
    let mut label = label.as_str();
    while let Some(name) = label.strip_suffix(ASSISTANT) {
        label = name.trim_end();
    }
    if label.is_empty() {
        format!("{LEAD}{session}{TAIL}\n")
    } else {
        format!("{LEAD}{session} ({label}){TAIL}\n")
    }
}

/// The header of a message from the user's assistant, by the `name` they gave
/// it.
pub fn assistant_message_header(session: &str, name: &str) -> String {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    format!("{LEAD}{session} ({name}{ASSISTANT}){TAIL}\n")
}

/// A message another agent wrote, as a client shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgentMessage<'a> {
    /// The sender's session.
    pub session: &'a str,
    /// The sender's name; empty when the Hub knew none.
    pub label: &'a str,
    /// The sender is the user's assistant.
    pub assistant: bool,
    /// What it wrote.
    pub text: &'a str,
}

impl AgentMessage<'_> {
    /// Who a client says the message is from.
    pub fn sender(&self) -> &str {
        if self.label.is_empty() {
            "another agent"
        } else {
            self.label
        }
    }
}

/// Reads a user message another agent wrote; `None` for anything else.
pub fn agent_message(text: &str) -> Option<AgentMessage<'_>> {
    let (header, body) = text.trim_start().strip_prefix(LEAD)?.split_once('\n')?;
    let who = header.trim_end_matches('\r').strip_suffix(TAIL)?;
    let (session, label) = match who.split_once(' ') {
        Some((session, label)) => (session, label.strip_prefix('(')?.strip_suffix(')')?),
        None => (who, ""),
    };
    let (label, assistant) = match label.strip_suffix(ASSISTANT) {
        Some(name) => (name, true),
        None => (label, false),
    };
    let id = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
    (!session.is_empty() && session.bytes().all(id) && !body.trim().is_empty()).then_some(
        AgentMessage {
            session,
            label,
            assistant,
            text: body,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_contract_case_reads_back() {
        let corpus: serde_json::Value =
            serde_json::from_str(include_str!("../../../contracts/agent-message-cases.json"))
                .unwrap();
        for case in corpus["messages"].as_array().unwrap() {
            let field = |key: &str| case[key].as_str().unwrap();
            let message = agent_message(field("wire")).unwrap();
            assert_eq!(message.session, field("session"));
            assert_eq!(message.label, field("label"));
            assert_eq!(message.text, field("text"));
            assert_eq!(message.sender(), field("sender"));
            assert_eq!(message.assistant, case["assistant"].as_bool().unwrap());
            let header = if message.assistant {
                assistant_message_header
            } else {
                agent_message_header
            };
            assert_eq!(
                header(message.session, message.label) + message.text,
                field("wire")
            );
        }
        for text in corpus["others"].as_array().unwrap() {
            assert_eq!(agent_message(text.as_str().unwrap()), None, "{text}");
        }
    }

    #[test]
    fn a_name_never_breaks_the_line() {
        let wire = agent_message_header("w1", " Fix\nlogin ") + "hi";
        assert_eq!(agent_message(&wire).unwrap().label, "Fix login");
    }

    #[test]
    fn only_the_assistant_is_called_the_assistant() {
        let named = "Juno, the user's assistant, the user's assistant";
        let wire = agent_message_header("w1", named) + "hi";
        let message = agent_message(&wire).unwrap();
        assert_eq!((message.label, message.assistant), ("Juno", false));
    }
}
