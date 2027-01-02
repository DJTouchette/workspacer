//! Who may look for a provider's own files (Claude's transcripts, Codex's
//! rollouts, Antigravity's brain, the folders of Copilot, OpenCode and Pi), and
//! what for. What people and agents are
//! shown of a chat comes from the saved chat (`chats.db`), never from there.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// What names one of those files, or gets at what is in it.
const NAMES: &[&str] = &[
    "source_transcript",
    "find_transcript",
    "discover_parent",
    "child_chat_files",
    "child_files",
    "children_of(",
    "transcript_parent_of",
    "replay_transcript_plan",
    "rollout_for_",
    "rollout_of",
    "rollout_by_id",
    "collect_rollouts",
    "child_rollouts",
    "last_turn_access",
    "models_of_thread",
    "codex_turns",
    "codex_says_anything",
    "codex_home(",
    "brain_root",
    "transcript_path_in",
    "antigravity_artifacts::",
    "parse_jsonl",
    "allowed_roots",
    "projects_dir",
    r#".jsonl""#,
    ".claude/projects",
    r#"join("projects")"#,
    r#"antigravity-cli""#,
    ".codex/sessions",
    // OpenCode's are not read at all: its server is asked.
    r#"join(".copilot")"#,
    "session-state",
    r#"join(".pi")"#,
    ".pi/agent",
    "PI_CODING_AGENT_DIR",
    "opencode.db",
    "opencode/storage",
    "share/opencode",
    "archived_sessions",
    "transcript_path",
    "transcriptPath",
    "chat_file(",
    "import_chat(",
    "ClaudeFile",
    "CodexFile",
    "ChildFile",
];

/// The files that do, and why.
const READERS: &[(&str, &str)] = &[
    // Reading a file into the saved chat: the import, and following a running agent.
    (
        "services/claudemon/src/daemon/chat_import.rs",
        "imports chats, and what was said outside of Workspacer",
    ),
    (
        "services/claudemon/src/daemon/mod.rs",
        "brings a chat up to its file when its agent is picked up after a restart",
    ),
    (
        "services/claudemon/src/providers/adapter.rs",
        "declares how each provider's files are found and read into chats",
    ),
    (
        "services/claudemon/src/providers/antigravity.rs",
        "finds subagents' files for their chats; follows subagents and tasks at work",
    ),
    (
        "services/claudemon/src/providers/antigravity_artifacts.rs",
        "reads subagents' chats into the store; what subagents and tasks do meanwhile",
    ),
    (
        "services/claudemon/src/providers/claude_pty.rs",
        "finds Claude's files for the import",
    ),
    (
        "services/claudemon/src/providers/claude_stream/adapter.rs",
        "finds Claude's files for the import",
    ),
    (
        "services/claudemon/src/providers/codex/adapter.rs",
        "finds Codex's files for the import",
    ),
    (
        "services/claudemon/src/providers/codex_rollout.rs",
        "finds rollouts, and follows that of a Codex terminal into its chat",
    ),
    (
        "services/claudemon/src/providers/codex_rollout/scan.rs",
        "which of them a running Codex terminal is on",
    ),
    (
        "services/claudemon/src/providers/pi.rs",
        "follows the file of a Pi terminal into its chat",
    ),
    (
        "services/claudemon/src/session/conversation/claude_file.rs",
        "reads Claude's file into a chat",
    ),
    (
        "services/claudemon/src/session/conversation/codex_file.rs",
        "reads Codex's file into a chat; its turns, for going back",
    ),
    (
        "services/claudemon/src/session/conversation/import.rs",
        "the import into the store",
    ),
    (
        "services/claudemon/src/session/conversation/mod.rs",
        "whether a saved chat still has all of its file",
    ),
    (
        "services/claudemon/src/session/conversation/tail.rs",
        "follows the file of a Claude terminal into its chat",
    ),
    // Resuming, forking and handing messages to an agent.
    (
        "services/claudemon/src/daemon/api/account.rs",
        "copies a transcript to another account, for the resume there",
    ),
    (
        "services/claudemon/src/daemon/api/sessions.rs",
        "which agents of workflow runs a session had, where its row does not say",
    ),
    (
        "services/claudemon/src/daemon/api/conversation.rs",
        "whether the CLI took a message; importing a subagent's chat; deleting our copy",
    ),
    (
        "services/claudemon/src/daemon/history.rs",
        "keeps our copy of the file, to resume and import from",
    ),
    (
        "services/claudemon/src/daemon/outside.rs",
        "whether the copy of an outside conversation has been written yet",
    ),
    (
        "services/claudemon/src/daemon/spawn.rs",
        "where a fork continues in its source's file",
    ),
    (
        "services/claudemon/src/providers/claude_stream/driver.rs",
        "the open tasks that a resumed Claude goes on with",
    ),
    (
        "services/claudemon/src/providers/codex/prompt.rs",
        "the turns, access and models of the thread it resumes",
    ),
    (
        "services/claudemon/src/session/account_move.rs",
        "copies a transcript to another account, for the resume there",
    ),
    (
        "services/claudemon/src/session/conversation/replay.rs",
        "fork points, and the open tasks of a resumed Claude",
    ),
    (
        "services/claudemon/src/session/evidence.rs",
        "whether there is a file to resume from",
    ),
    (
        "services/claudemon/src/store/history.rs",
        "keeps our copy of the file, and where the file is",
    ),
    // What goes on in a running session, which only the provider's files say.
    (
        "services/claudemon/src/providers/codex/settling.rs",
        "brings what a driver did not hear of a turn into the chat",
    ),
    (
        "services/claudemon/src/providers/codex/refusals.rs",
        "commands that Codex refused without telling its driver",
    ),
    (
        "services/claudemon/src/session/claude_subagents.rs",
        "finds Claude's files; what its subagents do and cost",
    ),
    (
        "services/claudemon/src/session/missed_ends.rs",
        "whether a Claude terminal's turn ended without a hook that was heard",
    ),
    (
        "services/hub-rs/src/services/fleet/desktop_workflows.rs",
        "finds the files of a Claude workflow run",
    ),
    (
        "services/hub-rs/src/services/fleet/workflow_artifacts/mod.rs",
        "progress and cost of Claude's workflow runs",
    ),
    (
        "services/hub-rs/src/services/fleet/workflow_artifacts/state.rs",
        "progress and cost of Claude's workflow runs",
    ),
    (
        "apps/tui/src/app/runs.rs",
        "progress of Claude's workflow runs",
    ),
    ("apps/tui/src/runs.rs", "progress of Claude's workflow runs"),
    (
        "services/claudemon/src/session/claude_workflows.rs",
        "which agents of Claude's workflow runs are at work",
    ),
    // Usage.
    (
        "services/claudemon/src/daemon/api/ask_fork.rs",
        "what the question cost",
    ),
    (
        "services/claudemon/src/providers/antigravity_usage.rs",
        "tokens and quota",
    ),
    ("services/claudemon/src/providers/codex_usage.rs", "quota"),
    (
        "services/claudemon/src/providers/copilot_usage.rs",
        "tokens and cost",
    ),
    (
        "services/claudemon/src/session/account_usage.rs",
        "which account a session bills",
    ),
    (
        "services/claudemon/src/session/prompt_cache.rs",
        "when the prompt cache expires",
    ),
    (
        "services/claudemon/src/session/transcript.rs",
        "where Claude's files may be; the parser that usage is counted with",
    ),
    (
        "services/claudemon/src/session/usage.rs",
        "tokens, cost and context",
    ),
    (
        "services/hub-rs/src/services/usage/analytics.rs",
        "tokens and cost",
    ),
    (
        "services/hub-rs/src/services/usage/analytics/watcher.rs",
        "tokens and cost",
    ),
    // Conversations that are not Workspacer's, offered to be continued in it.
    (
        "services/hub-rs/src/services/sessions/discovery.rs",
        "their first words, for the resume picker; ours go by their name in History",
    ),
    (
        "services/hub-rs/src/services/sessions/outside.rs",
        "their first words, for the list of outside conversations",
    ),
    // They only pass on or leave out where the file is.
    (
        "services/claudemon/src/daemon/hook.rs",
        "leaves it out of what a hook is answered with",
    ),
    (
        "services/claudemon/src/session/snapshot.rs",
        "a field of the row",
    ),
    (
        "services/claudemon/src/session/state/mod.rs",
        "a field of the row",
    ),
    (
        "services/claudemon/src/session/store/hooks.rs",
        "takes it from the hook",
    ),
    (
        "services/claudemon/src/session/store/lifecycle.rs",
        "a field of the row",
    ),
    (
        "services/claudemon/src/session/store/registry.rs",
        "a field of the row",
    ),
    (
        "services/claudemon/src/store/kept.rs",
        "leaves it out of a backup",
    ),
    ("services/claudemon/src/store/mod.rs", "a column"),
    ("services/claudemon/src/store/schema.rs", "a column"),
    (
        "services/hub-rs/src/mcp/agent_rows.rs",
        "leaves it out of what agents are told",
    ),
    (
        "services/hub-rs/src/services/sessions/service/fleet_list.rs",
        "leaves it out of the list",
    ),
    ("apps/tui/src/federation.rs", "a field of the row"),
    ("apps/tui/src/types.rs", "a field of the row"),
    // Files of our own, or of a check that is not part of the app at work.
    (
        "services/claudemon/src/providers/copilot.rs",
        "the journal Workspacer writes for Copilot, and Copilot's own list of steps at work",
    ),
    (
        "services/hub-rs/src/services/browser/recordings.rs",
        "the list of browser recordings",
    ),
    (
        "apps/native/src/dev/live.rs",
        "a check run by hand looks at what a real Claude wrote",
    ),
    ("apps/native/src/shell/perf.rs", "the performance log"),
];

fn sources(dir: &Path, into: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, into);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            into.push(path);
        }
    }
}

/// The code of a file that ships: no comments, no tests.
fn shipped(path: &str, text: &str) -> String {
    let name = path.rsplit('/').next().unwrap();
    let is_test = name.contains("test") || path.contains("/tests/") || name == "snapshot_cases.rs";
    let mut code = String::new();
    let mut lines = text.lines().filter(|_| !is_test).peekable();
    while let Some(line) = lines.next() {
        let tests_begin = |next: &&str| next.starts_with("mod ") && next.ends_with('{');
        if line == "#[cfg(test)]" && lines.peek().is_some_and(tests_begin) {
            break;
        }
        if !line.trim_start().starts_with("//") {
            code += line;
            code.push('\n');
        }
    }
    code
}

#[test]
fn only_those_who_say_why_look_for_a_providers_files() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let trees = [
        "services/claudemon/src",
        "services/hub-rs/src",
        "apps/native/src",
        "apps/tui/src",
    ];
    let mut files = Vec::new();
    for tree in trees {
        sources(&root.join(tree), &mut files);
    }
    let mut found = BTreeMap::new();
    for file in files {
        let path = file.strip_prefix(&root).unwrap().to_str().unwrap();
        let path = path.replace('\\', "/");
        let code = shipped(&path, &std::fs::read_to_string(&file).unwrap());
        let names: Vec<&str> = (NAMES.iter().copied())
            .filter(|name| code.contains(name))
            .collect();
        if !names.is_empty() {
            found.insert(path, names);
        }
    }
    let known: BTreeMap<&str, &str> = READERS.iter().copied().collect();
    assert_eq!(known.len(), READERS.len(), "a file is listed twice");
    let new: Vec<_> = (found.iter())
        .filter(|(path, _)| !known.contains_key(path.as_str()))
        .collect();
    assert!(
        new.is_empty(),
        "{new:#?}\nWhat is shown of a chat comes from `ConversationStore`. If this is for \
         resuming, importing, usage or what goes on in a running session, add the file to \
         READERS with the reason."
    );
    let gone: Vec<_> = (known.keys())
        .filter(|path| !found.contains_key(**path))
        .collect();
    assert!(gone.is_empty(), "no longer look for one: {gone:#?}");
}
