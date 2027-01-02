//! Codex adapter — translate `codex app-server` notifications into claudemon's
//! session model.
//!
//! Codex's app server speaks JSON-RPC 2.0. We run it as a WebSocket daemon
//! (`codex app-server --listen ws://127.0.0.1:<port>`) rather than over stdio,
//! because a plain-TCP ws endpoint is the one transport a live TUI
//! (`codex --remote ws://…`) and our RPC client can *share* — so the session is
//! a **hybrid** (GUI + Term), like the OpenCode `serve` + `attach` pairing.
//! (`--listen unix://` is gated in current Codex builds and the `remote-control`
//! daemon needs the standalone installer, so ws is the portable choice — and
//! works on Windows too, unlike the unix-socket paths.)
//!
//! Ownership is TUI-first: the native TUI (`codex --remote`, in a PTY = the Term
//! view) creates and runs the session's thread — a real, "running", resumable
//! rollout — and our RPC client discovers it (`thread/loaded/list`) and *rejoins*
//! it (`thread/resume`, which subscribes us to the live stream). The reverse (RPC
//! `thread/start` + TUI `resume`) fails: a just-started thread has no rollout, so
//! `resume` errors with "no rollout found for thread id …". Once rejoined we
//! `turn/start` each GUI prompt (or `turn/steer` it into the running turn) and
//! consume the streamed notifications: `turn/started|completed|failed`,
//! `item/started|completed` (commandExecution / fileChange / mcpToolCall / …),
//! `item/agentMessage/delta` (streamed text), `thread/tokenUsage/updated`, and
//! answer every server request: approvals (`item/*/requestApproval`, MCP
//! tool-call elicitations) and questions (`item/tool/requestUserInput`) park
//! for the user, anything else is answered at once — or, in a hybrid session,
//! left to the TUI (see `handle_server_request`).
//!
//! The pure `translate(method, params)` is unit-tested; the live ws client
//! needs a real `codex` binary to validate end-to-end.

mod adapter;
mod client;
mod extras;
mod hearing;
#[cfg(test)]
mod joining_tests;
mod messages;
mod models;
mod persistent;
mod prompt;
mod reattach;
mod refusals;
mod rejoin;
mod requests;
mod rpc;
mod screen;
mod settling;
mod spawn;
#[cfg(test)]
mod tests;
mod translate;
mod tui;
mod turns;

use client::*;
use prompt::*;
use requests::*;
use rpc::*;
use spawn::*;
use translate::*;
use tui::*;
use turns::*;

pub use adapter::{CodexAdapter, ADAPTER};
pub(super) use client::DriverEvidence;
pub(crate) use extras::proposed_plan;
pub use models::list_models;
pub use reattach::reattach_session;
pub use rpc::CodexFork;
pub use spawn::spawn_session;
pub use translate::translate;
pub(crate) use translate::{async_questions, command_as_written, translate_item};
pub(crate) use tui::thread_id_of;

/// Declared in `contracts/context-health-cases.json` as the
/// `services/claudemon/src/providers/codex.rs::cumulativeCodex` loader, so it
/// stays in this file.
#[cfg(test)]
mod contract_tests {
    use super::*;

    use serde_json::{json, Value};

    use crate::providers::{apply_updates, UsageAcc};

    use crate::session::state::SessionMode;

    use crate::session::{ConversationStore, SessionStore};

    #[test]
    fn cumulative_codex_contract_never_publishes_context_health() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../../contracts/context-health-cases.json"
        ))
        .unwrap();
        assert_eq!(
            fixture["vocabulary"]["blocks"]["cumulativeCodex"]["loaders"],
            json!([
                "services/claudemon/src/providers/codex.rs::cumulativeCodex",
                "services/hub-rs/src/services/fleet/thresholds.rs::shared_context_contract_does_not_launder_cumulative_usage"
            ]),
            "every active cumulativeCodex consumer must stay declared"
        );
        let cases = fixture["cumulativeCodex"]
            .as_array()
            .expect("cumulativeCodex case block");
        assert_eq!(cases.len(), 1, "one laundering regression case");
        let c = &cases[0];
        let input = c["inputTokens"].as_u64().unwrap();
        let output = c["outputTokens"].as_u64().unwrap();
        let window = c["windowTokens"].as_u64().unwrap();
        let threshold = c["thresholdPct"].as_f64().unwrap();
        assert!(input as f64 / window as f64 * 100.0 > threshold);

        let updates = translate(
            "thread/tokenUsage/updated",
            &json!({ "usage": {
                "input_tokens": input,
                "output_tokens": output,
                "model_context_window": window
            }}),
        );
        let store = SessionStore::new();
        store.register_managed("cumulative", "/tmp", "codex");
        let conv = ConversationStore::new();
        let mut mode = SessionMode::Input;
        let mut acc = UsageAcc::new();
        apply_updates(&store, &conv, "cumulative", updates, &mut mode, &mut acc);
        let line = store.get("cumulative").unwrap().status_line.unwrap();
        assert_eq!(line.total_input_tokens, Some(input));
        assert_eq!(line.total_output_tokens, Some(output));
        assert_eq!(line.context_window_size, Some(window));
        assert_eq!(
            line.context_usage_state,
            Some(crate::session::state::ContextUsageState::WaitingForRuntimeUsage)
        );
        assert!(
            line.context_health.is_none(),
            "restoring the legacy fallback would create an >80% false health sample"
        );
    }
}
