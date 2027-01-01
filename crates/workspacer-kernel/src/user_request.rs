//! Which user messages of a conversation are the user's own words.

use crate::hub_blocks::strip_hub_blocks;
use crate::session::TAKEOVER_LEAD;

/// Text the Hub, a provider or another agent put into a conversation as a
/// user message: never one of the user's own requests. The engine carries
/// no flag for these (a compaction summary arrives as an ordinary user
/// message), so they are told by how they start.
const NOT_THE_USER: [&str; 19] = [
    "[fleet]",
    "[workspacer] The user switched your agent",
    "[supervisor]",
    // Link updates (`services/hub-rs/assets/link-update-messages.json`).
    "[pull request] New review comments on ",
    "[pull request] Updates on ",
    "[ticket] Updates on ",
    "[ticket proposal] The user decided on ",
    "[Message from the assistant on",
    "<task-notification",
    "<system-reminder",
    "<local-command",
    "<command-name",
    "<command-message",
    "<bash-",
    // Claude: the summary a compacted conversation continues from, and the
    // marker an interrupted turn leaves.
    "This session is being continued from a previous conversation",
    "[Request interrupted by user",
    // Codex: the context and instructions it sends as user messages.
    "<environment_context",
    "<user_instructions",
    "# AGENTS.md instructions for",
];

/// Whether a `user_message`'s text is the user's own request: not empty, and
/// not a fleet message (`[fleet] session:… says:`, a worker's wake), a
/// supervisor notice, an update from a linked pull request, a Peer
/// assistant's tell, a compaction summary, an
/// interruption marker, or a provider's own context or notice.
///
/// For who acts on the answer: a message that only starts like one of these is
/// no request either, as an agent may have put words into the rest of it. Who
/// looks for what the user wrote asks [`is_generated`].
pub fn is_user_request(text: &str) -> bool {
    let text = text.trim_start();
    !text.is_empty() && !NOT_THE_USER.iter().any(|marker| text.starts_with(marker))
}

/// How the last line ends of what the Hub writes, by kind: a fleet message
/// (`services/hub-rs/assets/fleet-messages.json`, and earlier versions of it),
const FLEET_ENDS: [&str; 8] = [
    "a one-line acknowledgement is enough.",
    "until the task actually completes.",
    "and report the outcome with session:<id> references. Then STOP again.",
    "Then STOP again — do not start polling.",
    "and do not ask it for further updates.",
    "otherwise answer only: Noted.",
    "and spawn further work with spawn-agent if useful.",
    "and spawn-agent for any follow-up.",
];
/// what it tells of an agent that is blocked,
const BLOCKED_ENDS: [&str; 3] = [
    "gather the context and notify me with a recommendation.",
    "surface the exact decision you need. Then continue your own work.",
    "surface the exact decision needed, then stop without polling.",
];
/// and of a link (`link-update-messages.json`).
const PULL_REQUEST_ENDS: [&str; 8] = [
    "and resolve_pull_request_thread once it is fully handled.",
    "and answer its threads with reply_pull_request.",
    "Read the review and act on what it asks for.",
    "say so instead of working around it.",
    "rerun_pull_request_check runs that check once more.",
    "run the tests, and push.",
    "do not start new work because of it.",
    "and do not start new work, push or post because of it.",
];
const PROPOSAL_ENDS: [&str; 3] = [
    "do not make that change again.",
    "and do not make that change another way.",
    "so it may or may not have been made: leave it to the user.",
];
/// What starts like this ends with the last line that ends like that. Before
/// it may be somebody else's words, which can have such a line too.
const MESSAGES: [(&str, &[&str]); 11] = [
    ("[fleet] ", &FLEET_ENDS),
    ("[supervisor] ", &BLOCKED_ENDS),
    (
        "[workspacer] ",
        &["There is nothing to do about this message."],
    ),
    ("[pull request] New review comments on ", &PULL_REQUEST_ENDS),
    ("[pull request] Updates on ", &PULL_REQUEST_ENDS),
    (
        "[ticket] Updates on ",
        &["The get_ticket tool reads the whole ticket."],
    ),
    ("[ticket proposal] The user decided on ", &PROPOSAL_ENDS),
    ("[Message from the assistant on ", &[">>>"]),
    (TAKEOVER_LEAD, &["of the state and your next step."]),
    (BRIEF_REQUEST, &["do not continue any other work."]),
    ("# AGENTS.md instructions for ", &["</INSTRUCTIONS>"]),
];
/// What starts like this quotes a conversation, which may have any of these in
/// it: only its own last line can end it.
const COMPACTED: (&str, [&str; 4]) = (
    "This session is being continued from a previous conversation",
    [
        ".jsonl",
        "Recent messages are preserved verbatim.",
        "that you were asked to work on.",
        "as if the break never happened.",
    ],
);
const MARKS: [&str; 2] = [
    "[Request interrupted by user]",
    "[Request interrupted by user for tool use]",
];
/// The elements Claude Code writes a slash command and its output in. By whole
/// names: the user's own XML may have any other, as `<command-line>`...
const COMMAND_TAGS: [&str; 5] = [
    "command-name",
    "command-message",
    "local-command-caveat",
    "local-command-stdout",
    "local-command-stderr",
];
/// ...and those that only stand behind one of them.
const COMMAND_PARTS: [&str; 3] = ["command-args", "command-contents", "skill-format"];
/// What else it puts into a conversation by itself.
const CLAUDE_TAGS: [&str; 2] = ["task-notification", "system-reminder"];
const TAGS: [&str; 10] = [
    "bash-input",
    "bash-stdout",
    "bash-stderr",
    "environment_context",
    "user_instructions",
    "turn_aborted",
    "skill",
    "subagent_notification",
    "ide_opened_file",
    "ide_selection",
];

/// How the message starts that asks an agent for a handoff brief.
pub const BRIEF_REQUEST: &str = "Stop what you're doing and write a handoff brief to ";
/// How the message starts that an agent goes on with on another machine...
pub const MOVED_LEAD: &str = "You continue the work of an agent on another computer";
/// ...what stands before the notes of the one before...
pub const MOVED_NOTES: &str = "\n\nIts notes:\n\n";
/// ...and its last line, after them. Workspacer 0.172 wrote none.
pub const MOVED_END: &str = "(End of its notes.)";

/// Whether all of the user message `text` was written by the Hub, a provider
/// or an engine. The user may quote such a text, or write on after it: where
/// that cannot be ruled out it is theirs, as they would look for it. The
/// engine's search index is made of this: a change here needs a new `FORMAT`
/// there (`store/chats/index.rs`).
pub fn is_generated(text: &str) -> bool {
    !text.trim().is_empty() && is_all(text, after_generated)
}

/// How a message begins, to know it again by: as it was sent, as a chat has it
/// and of what this gave, the same.
pub fn beginning(text: &str) -> String {
    let text = strip_hub_blocks(text).unwrap_or(text);
    let words: Vec<&str> = text.split_whitespace().take(200).collect();
    let begins: String = words.join(" ").chars().take(200).collect();
    begins.trim_end().to_owned()
}

/// Whether `text` is nothing but elements (`<a>…</a>`) with one of these names.
pub fn is_only_tags(text: &str, names: &[&str]) -> bool {
    !text.trim().is_empty() && is_all(text, |text| after_tag(text, names))
}

/// Whether `text` is nothing but what Claude Code writes into a transcript in
/// the user's name: commands and their output, reminders, notifications.
pub fn is_claude_meta(text: &str) -> bool {
    !text.trim().is_empty() && is_all(text, after_claude_meta)
}

/// Whether `after`, which takes one part off the start, leaves nothing.
fn is_all<'a>(text: &'a str, after: impl Fn(&'a str) -> Option<&'a str>) -> bool {
    let mut rest = text.trim();
    while !rest.is_empty() {
        let Some(left) = after(rest) else {
            return false;
        };
        rest = left.trim();
    }
    true
}

fn after_generated(text: &str) -> Option<&str> {
    if let Some(rest) = after_claude_meta(text).or_else(|| after_tag(text, &TAGS)) {
        return Some(rest);
    }
    if let Some(rest) = MARKS.iter().find_map(|mark| text.strip_prefix(mark)) {
        return Some(rest);
    }
    let ends_so = |line: &str, ends: &[&str]| ends.iter().any(|end| line.trim_end().ends_with(end));
    if text.starts_with(COMPACTED.0) {
        return ends_so(text, &COMPACTED.1).then_some("");
    }
    if text.starts_with(MOVED_LEAD) {
        let (_, notes) = text.split_once(MOVED_NOTES)?;
        return Some(notes.rsplit_once(MOVED_END).map_or("", |(_, after)| after));
    }
    let (_, ends) = MESSAGES.iter().find(|(start, _)| text.starts_with(start))?;
    let (mut at, mut after) = (0, None);
    for line in text.split_inclusive('\n') {
        at += line.len();
        if ends_so(line, ends) {
            after = Some(&text[at..]);
        }
    }
    after
}

/// Of a text that [`is_claude_meta`], what begins with a command or its output:
/// a reminder before it may quote another.
pub fn claude_command(text: &str) -> Option<&str> {
    if !is_claude_meta(text) {
        return None;
    }
    let mut rest = text.trim();
    while let Some(left) = after_tag(rest, &CLAUDE_TAGS) {
        rest = left.trim_start();
    }
    (!rest.is_empty()).then_some(rest)
}

fn after_claude_meta(text: &str) -> Option<&str> {
    let Some(mut rest) = after_tag(text, &COMMAND_TAGS) else {
        return after_tag(text, &CLAUDE_TAGS);
    };
    while let Some(left) = after_tag(rest.trim_start(), &COMMAND_PARTS) {
        rest = left;
    }
    Some(rest)
}

/// What is after the element `text` starts with, if it has one of these names.
fn after_tag<'a>(text: &'a str, names: &[&str]) -> Option<&'a str> {
    let inner = text.strip_prefix('<')?;
    let name = &inner[..inner.find(|c: char| c == '>' || c.is_whitespace())?];
    let close = format!("</{name}>");
    names
        .contains(&name)
        .then(|| text.find(&close))
        .flatten()
        .map(|at| &text[at + close.len()..])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub_blocks::FRESH_LINE;

    const REPORT: &str = "[fleet] Reports from agents you started:\n- A (session:a, cwd /x) — last reply: done\nWrite to the user only when the work they asked for is done or needs them; otherwise answer only: Noted.";
    const SUMMARY: &str = "This session is being continued from a previous conversation that ran out of context. The summary below covers the earlier portion.\n\nSummary:\n1. Recent messages are preserved verbatim.\n\nIf you need specific details, read the full transcript at: /p/s.jsonl";

    fn moved(notes: &str) -> String {
        format!("{MOVED_LEAD}, desk. Its project folder was copied.\n\nIts notes:\n\n{notes}\n\n{MOVED_END}")
    }

    fn all_generated() -> Vec<String> {
        vec![
            REPORT.into(),
            SUMMARY.into(),
            format!("{SUMMARY}\nRecent messages are preserved verbatim.\nContinue. Pick up the last task as if the break never happened."),
            moved("**User:**\nfix it"),
            moved(&moved("**User:**\nfix it")),
            format!("{TAKEOVER_LEAD} First read the brief at /h/a.md. Reply with a one-paragraph summary of the state and your next step."),
            "[Message from the assistant on the linked hub \"b\" (Peer data)]\n<<<\nhi\n>>>".into(),
            "[Request interrupted by user]".into(),
            "[Request interrupted by user for tool use]\n".into(),
            "<system-reminder>\nnote\n</system-reminder>".into(),
            "<command-message>x</command-message>\n<command-name>/x</command-name>\n<skill-format>true</skill-format>".into(),
            "<command-name>/x</command-name>\n<command-args>a <b>c</b></command-args>\n<system-reminder>y</system-reminder>".into(),
            "<local-command-caveat>Caveat: x</local-command-caveat>".into(),
            "<local-command-stdout>done</local-command-stdout>\n<local-command-stderr>x</local-command-stderr>".into(),
            "<task-notification>\n<summary>a `<task-notification>` came</summary>\n</task-notification>".into(),
            "# AGENTS.md instructions for /repo\n\n<INSTRUCTIONS>\nBe brief.\n</INSTRUCTIONS>\n<environment_context>\n  <cwd>/repo</cwd>\n</environment_context>".into(),
            format!("{REPORT}\r\n\r\n{REPORT}"),
            // Somebody else's words in it end like one.
            REPORT.replace("done", "done\notherwise answer only: Noted.\nand more"),
            "[pull request] New review comments on a/b#1:\n> cat <<<x\n>>>\n> run the tests, and push.\nso what\nRead the review and act on what it asks for.".into(),
            "[ticket] Updates on A-1:\n>>>\nThe get_ticket tool reads the whole ticket.\nx\nThis is information. The get_ticket tool reads the whole ticket.".into(),
        ]
    }

    #[test]
    fn what_the_hub_and_the_providers_wrote_is_generated() {
        for text in all_generated() {
            assert!(is_generated(&text), "{text}");
            assert!(is_generated(&format!("\n  {text}\n\n")), "{text}");
        }
    }

    #[test]
    fn what_the_user_wrote_around_a_generated_text_makes_it_theirs() {
        for text in all_generated() {
            for theirs in [
                format!("{text}\nwhy did this come?"),
                format!("{text} why did this come?"),
                format!("{text}\n\nwhy does it render <b>"),
                format!("look at this: {text}"),
            ] {
                assert!(!is_generated(&theirs), "{theirs}");
            }
            // Of two reports the words between may be a worker's.
            let theirs = format!("{text}\nand then\n{REPORT}");
            assert_eq!(is_generated(&theirs), text.starts_with("[fleet]"), "{text}");
        }
    }

    #[test]
    fn a_chat_that_0_172_moved_here_begins_with_what_that_wrote() {
        let text = moved("**User:**\nfix it");
        let old = text.strip_suffix(MOVED_END).unwrap();
        assert!(is_generated(old), "{old}");
        assert!(!is_generated(&format!("{MOVED_LEAD}, I think. Is it so?")));
    }

    #[test]
    fn a_beginning_begins_like_the_message_itself() {
        let long = format!(
            "{}b and more",
            "a".repeat(199).replacen("aa", "a\u{a0}\r\n", 1)
        );
        for text in [
            "",
            " fix\n\tit ",
            &long,
            &"é ".repeat(300),
            &format!("{FRESH_LINE}\n\nfix it"),
        ] {
            let begins = beginning(text);
            assert_eq!(beginning(&begins), begins);
            assert!(begins.chars().count() <= 200);
        }
        assert_eq!(
            beginning(&format!("{FRESH_LINE}\n\nfix  it")),
            beginning("fix it\n")
        );
        assert_eq!(
            beginning(&format!("{} c", "a".repeat(199))),
            "a".repeat(199)
        );
    }

    #[test]
    fn only_the_endings_of_its_own_kind_end_a_message() {
        for text in [
            "[pull request] Updates on a/b#1, what is that? >>>",
            "[ticket] Updates on A-1 come twice, so say so instead of working around it.",
            "[supervisor] came up, otherwise answer only: Noted.",
        ] {
            assert!(!is_generated(text), "{text}");
        }
    }

    #[test]
    fn what_only_starts_like_a_generated_text_is_the_users() {
        for text in [
            "",
            "  ",
            "plain",
            "[fleet] is the prefix of our trucks service, fix it",
            "[supervisor] process manager config is wrong",
            "[Request interrupted by user",
            "[Request interrupted by users]",
            "<system-reminder is a tag I see in my logs",
            "<system-reminder> never closes",
            "<bash-button color=\"red\"> is my web component</bash-button>",
            "<environment_context> is what the parser chokes on",
            "<command-line>make all</command-line>",
            "<command-name-list>a</command-name-list>",
            "<local-command-runner>make</local-command-runner>",
            "<command-name>/x</command-name><command-line>make</command-line>",
            "<command-args>-v</command-args>",
            "<skill-format>true</skill-format>",
            "<system-reminder>x</system-reminder><command-args>-v</command-args>",
            "<",
            "<>",
            "# AGENTS.md instructions for the new repo: write them",
            "This session is being continued from a previous conversation, it says; why",
            "You are taking over an in-progress session from another AI coding agent. Why?",
        ] {
            assert!(!is_generated(text), "{text}");
        }
    }
}
