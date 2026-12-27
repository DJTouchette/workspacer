//! Live facts a managed provider reports beside a session's state: delivery
//! receipts for the messages we sent, MCP server health, hooks that are
//! running, the CLI's fast mode, and what an interrupt left queued.
//!
//! Every field is only what the provider reported (claudemon
//! `session::provider_status`); nothing here is inferred from what the client
//! asked for, and a field the row omits shows nothing.
use serde_json::Value;

/// Receipts, hooks and servers kept per session (the daemon keeps 32/32/128).
const MAX_RECEIPTS: usize = 64;
const MAX_HOOKS: usize = 32;
const MAX_SERVERS: usize = 128;
const MAX_TEXT: usize = 512;

/// One MCP server's health in Claude's vocabulary: `connected`, `failed`,
/// `needs-auth`, `pending` or `disabled`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McpServer {
    pub name: String,
    pub status: String,
    pub error: Option<String>,
}

impl McpServer {
    pub fn failed(&self) -> bool {
        self.status == "failed"
    }
    /// What the status reads as in a list.
    pub fn status_label(&self) -> &str {
        match self.status.as_str() {
            "connected" => "Connected",
            "failed" => "Failed",
            "needs-auth" => "Needs sign-in",
            "pending" => "Connecting…",
            "disabled" => "Disabled",
            other => other,
        }
    }
}

/// A hook that started and has not reported a result yet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hook {
    pub id: String,
    pub name: String,
    pub event: String,
    /// Epoch milliseconds.
    pub started_at: Option<i64>,
}

/// What the provider said about one message we sent, by its uuid.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MessageReceipt {
    pub uuid: String,
    /// `queued`, `started`, `completed` or `cancelled`.
    pub state: String,
    pub at: Option<i64>,
    /// It was sent into a turn already running. An engine too old to say
    /// leaves it false.
    pub mid_turn: bool,
}

impl MessageReceipt {
    /// The agent took it up: not while it waits, nor once it was cancelled.
    pub fn read(&self) -> bool {
        matches!(self.state.as_str(), "started" | "completed")
    }

    /// The words on the user's bubble. The CLI queues every message it
    /// reads, also one it starts at once (a resume's sits there while the
    /// CLI loads): "Queued by the agent" is said only of one sent while a
    /// turn was running, which holds it until it starts.
    pub fn label(&self) -> Option<&'static str> {
        Some(match self.state.as_str() {
            "queued" if self.mid_turn => "Queued by the agent",
            "started" => "Started",
            "completed" => "Completed",
            "cancelled" => "Cancelled",
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// `None` until the provider first reports; `Some(empty)` is a confirmed
    /// "no servers".
    pub mcp_servers: Option<Vec<McpServer>>,
    pub hooks: Vec<Hook>,
    /// The CLI's own `on`, `off` or `cooldown`.
    pub fast_mode: Option<String>,
    pub fast_mode_disabled_reason: Option<String>,
    pub receipts: Vec<MessageReceipt>,
    /// The provider found no conversation to resume in the session's latest
    /// life: what it was sent was never read.
    pub resume_refused: bool,
    /// The session's latest start failed before its provider wrote anything,
    /// a first message included, and why in the provider's own words. The
    /// engine starts such a session anew, under the same id, when resumed.
    pub start_failed: Option<String>,
    /// The engine proved the stopped session was never used: there is no
    /// conversation to resume. False from an engine that does not say.
    pub never_written: bool,
    /// Its own hub has the stopped session as Paused. Read for a linked
    /// machine's session only: this hub's are in its open set.
    pub paused: bool,
    /// The request the provider is waiting to send again, after a failure.
    pub api_retry: Option<ApiRetry>,
    /// Why the stopped session's process ended, when nobody here ended it.
    pub exit_reason: Option<String>,
    /// The next prompt the provider suggests, until the next turn begins.
    pub prompt_suggestion: Option<PromptSuggestion>,
    /// The launch profile the session runs under, where the row names it.
    pub profile_id: Option<String>,
}

/// The next prompt the provider predicts for the user.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PromptSuggestion {
    pub id: String,
    pub text: String,
}

/// The provider's API failed and it is about to try the request again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApiRetry {
    pub attempt: u64,
    pub max_retries: u64,
    /// The HTTP status of the failure, when there was a response.
    pub status: Option<u64>,
}

impl ApiRetry {
    /// "Overloaded · retry 3 of 10".
    pub fn label(&self) -> String {
        let why = match self.status {
            Some(429) => "Rate limited".into(),
            Some(529) => "Overloaded".into(),
            Some(401 | 403) => "Sign-in refused".into(),
            Some(status) => format!("API error {status}"),
            None => "Connection failed".into(),
        };
        format!("{why} · retry {} of {}", self.attempt, self.max_retries)
    }
}

fn text(value: &Value, names: &[&str]) -> Option<String> {
    names
        .iter()
        .find_map(|name| value.get(*name).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| crate::conversation::presentation::head(s, MAX_TEXT))
}

fn field<'a>(row: &'a Value, names: &[&str]) -> Option<&'a Value> {
    names.iter().find_map(|name| row.get(*name))
}

impl Status {
    /// Fold a snapshot row in. A key present replaces its fact (`null`
    /// clears it); a `full` row (one carrying the daemon's always-present
    /// state, so an omitted key means "nothing reported now") also clears
    /// what it omits. Partial rows leave the rest alone.
    pub fn merge(&mut self, row: &Value, full: bool) {
        match field(row, &["mcpServers", "mcp_servers"]) {
            Some(Value::Array(servers)) => {
                self.mcp_servers = Some(
                    servers
                        .iter()
                        .filter_map(|s| {
                            Some(McpServer {
                                name: text(s, &["name"])?,
                                status: text(s, &["status"]).unwrap_or_default(),
                                error: text(s, &["error"]),
                            })
                        })
                        .take(MAX_SERVERS)
                        .collect(),
                )
            }
            Some(_) => self.mcp_servers = None,
            None if full => self.mcp_servers = None,
            None => {}
        }
        match field(row, &["activeHooks", "active_hooks"]) {
            Some(hooks) => {
                self.hooks = hooks
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|h| {
                        Some(Hook {
                            id: text(h, &["id"]).unwrap_or_default(),
                            name: text(h, &["name"]).or_else(|| text(h, &["event"]))?,
                            event: text(h, &["event"]).unwrap_or_default(),
                            started_at: field(h, &["startedAt", "started_at"])
                                .and_then(Value::as_i64),
                        })
                    })
                    .take(MAX_HOOKS)
                    .collect()
            }
            None if full => self.hooks.clear(),
            None => {}
        }
        match field(row, &["fastMode", "fast_mode"]) {
            Some(mode) => {
                self.fast_mode = mode
                    .as_str()
                    .map(|m| crate::conversation::presentation::head(m, 32))
            }
            None if full => self.fast_mode = None,
            None => {}
        }
        match field(
            row,
            &["fastModeDisabledReason", "fast_mode_disabled_reason"],
        ) {
            Some(_) => {
                self.fast_mode_disabled_reason = text(
                    row,
                    &["fastModeDisabledReason", "fast_mode_disabled_reason"],
                )
            }
            None if full => self.fast_mode_disabled_reason = None,
            None => {}
        }
        match field(row, &["resumeRefused", "resume_refused"]) {
            Some(refused) => self.resume_refused = *refused == true,
            None if full => self.resume_refused = false,
            None => {}
        }
        match field(row, &["startFailed", "start_failed"]) {
            Some(_) => self.start_failed = text(row, &["startFailed", "start_failed"]),
            None if full => self.start_failed = None,
            None => {}
        }
        match field(row, &["exitReason", "exit_reason"]) {
            Some(_) => self.exit_reason = text(row, &["exitReason", "exit_reason"]),
            None if full => self.exit_reason = None,
            None => {}
        }
        match field(row, &["promptSuggestion", "prompt_suggestion"]) {
            Some(offered) => {
                self.prompt_suggestion = text(offered, &["id"])
                    .zip(text(offered, &["text"]))
                    .map(|(id, text)| PromptSuggestion { id, text })
            }
            None if full => self.prompt_suggestion = None,
            None => {}
        }
        match field(row, &["apiRetry", "api_retry"]) {
            Some(retry) => {
                self.api_retry = retry["attempt"].as_u64().map(|attempt| ApiRetry {
                    attempt,
                    max_retries: field(retry, &["maxRetries", "max_retries"])
                        .and_then(Value::as_u64)
                        .unwrap_or(attempt),
                    status: retry["status"].as_u64(),
                })
            }
            None if full => self.api_retry = None,
            None => {}
        }
        match row.get("settings") {
            Some(settings) => self.profile_id = text(settings, &["profileId"]),
            None if full => self.profile_id = None,
            None => {}
        }
        match field(row, &["neverWritten", "never_written"]) {
            Some(unused) => self.never_written = *unused == true,
            None if full => self.never_written = false,
            None => {}
        }
        match row.get("paused") {
            Some(paused) => self.paused = *paused == true,
            None if full || row.get("mode").is_some() => self.paused = false,
            None => {}
        }
        match field(row, &["messageReceipts", "message_receipts"]) {
            Some(receipts) => {
                self.receipts = receipts
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|r| {
                        Some(MessageReceipt {
                            uuid: text(r, &["uuid"])?,
                            state: text(r, &["state"])?,
                            at: r["at"].as_i64(),
                            mid_turn: r["mid_turn"] == true,
                        })
                    })
                    .take(MAX_RECEIPTS)
                    .collect()
            }
            None if full => self.receipts.clear(),
            None => {}
        }
    }

    /// The latest receipt for a message, by its uuid.
    pub fn receipt(&self, uuid: &str) -> Option<&MessageReceipt> {
        if uuid.is_empty() {
            return None;
        }
        self.receipts.iter().rev().find(|r| r.uuid == uuid)
    }

    pub fn failed_servers(&self) -> usize {
        self.mcp_servers
            .iter()
            .flatten()
            .filter(|s| s.failed())
            .count()
    }

    /// The fast-mode chip's words, when the CLI reported a state.
    pub fn fast_label(&self) -> Option<&'static str> {
        Some(match self.fast_mode.as_deref()? {
            "on" => "Fast",
            "cooldown" => "Fast · cooling down",
            "off" => "Fast off",
            _ => return None,
        })
    }
}

/// `sessions.signal` SIGINT's receipt: which of our messages still run after
/// the interrupt, and which it dropped (uuids).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Interrupt {
    pub supported: bool,
    pub still_queued: Vec<String>,
    pub cancelled: Vec<String>,
}

impl Interrupt {
    pub fn parse(reply: &Value) -> Option<Self> {
        let receipt = reply.get("interrupt").filter(|r| r.is_object())?;
        let ids = |names: &[&str]| -> Vec<String> {
            field(receipt, names)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .take(64)
                .map(|s| crate::conversation::presentation::head(s, 128))
                .collect()
        };
        Some(Self {
            supported: receipt["supported"].as_bool().unwrap_or(false),
            still_queued: ids(&["stillQueued", "still_queued"]),
            cancelled: ids(&["cancelled"]),
        })
    }

    /// The notice after Stop: which messages will still run, named by their
    /// text when the conversation shows them (`text_of`), else counted.
    pub fn notice(&self, text_of: impl Fn(&str) -> Option<String>) -> String {
        if !self.supported {
            return String::new();
        }
        let quote = |uuid: &String| {
            text_of(uuid)
                .map(|t| {
                    format!(
                        "“{}”",
                        crate::conversation::presentation::head(t.trim(), 60)
                    )
                })
                .unwrap_or_else(|| "a message you sent".into())
        };
        let mut parts = vec!["Stopped.".to_owned()];
        match self.still_queued.len() {
            0 => {}
            1 => parts.push(format!(
                "{} will still run next.",
                quote(&self.still_queued[0])
            )),
            n => parts.push(format!(
                "{n} of your messages will still run: {}.",
                self.still_queued
                    .iter()
                    .take(3)
                    .map(quote)
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
        match self.cancelled.len() {
            0 => {}
            1 => parts.push(format!("{} was cancelled.", quote(&self.cancelled[0]))),
            n => parts.push(format!("{n} queued messages were cancelled.")),
        }
        parts.join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rows_report_retries_exit_reasons_and_the_profile() {
        let mut status = Status::default();
        status.merge(
            &json!({"apiRetry":{"attempt":3,"maxRetries":10,"retryAt":1,"status":529},
                "exitReason":"it was stopped by signal 9","settings":{"profileId":"work"}}),
            true,
        );
        let label = |status: &Status| status.api_retry.as_ref().map(ApiRetry::label);
        assert_eq!(
            label(&status).as_deref(),
            Some("Overloaded · retry 3 of 10")
        );
        assert_eq!(
            status.exit_reason.as_deref(),
            Some("it was stopped by signal 9")
        );
        assert_eq!(status.profile_id.as_deref(), Some("work"));
        // The engine's own spelling, and a failure with no response.
        status.merge(&json!({"api_retry":{"attempt":1,"max_retries":10}}), false);
        assert_eq!(
            label(&status).as_deref(),
            Some("Connection failed · retry 1 of 10")
        );
        status.merge(&json!({"mode":"input"}), true);
        assert_eq!(status, Status::default());
    }

    #[test]
    fn rows_report_servers_hooks_fast_mode_and_receipts() {
        let mut status = Status::default();
        status.merge(
            &json!({
                "mcpServers":[{"name":"github","status":"connected"},{"name":"db","status":"failed","error":"spawn ENOENT"}],
                "activeHooks":[{"id":"h1","name":"lint-on-save","event":"PostToolUse","startedAt":5}],
                "fastMode":"cooldown","fastModeDisabledReason":"free",
                "messageReceipts":[{"uuid":"u1","state":"queued","at":1},{"uuid":"u1","state":"started","at":2}]
            }),
            true,
        );
        assert_eq!(status.failed_servers(), 1);
        assert_eq!(
            status.mcp_servers.as_ref().unwrap()[1].error.as_deref(),
            Some("spawn ENOENT")
        );
        assert_eq!(status.hooks[0].name, "lint-on-save");
        assert_eq!(status.fast_label(), Some("Fast · cooling down"));
        assert_eq!(status.receipt("u1").unwrap().label(), Some("Started"));
        // A partial row keeps everything; a full one clears what it omits.
        status.merge(&json!({"mode":"input"}), false);
        assert_eq!(status.hooks.len(), 1);
        status.merge(&json!({"compacting":false}), true);
        assert!(status.hooks.is_empty() && status.fast_mode.is_none());
        assert!(status.mcp_servers.is_none() && status.receipts.is_empty());
    }

    /// The CLI queues a message it is about to start too, so a resume's own
    /// message is "queued" while the CLI loads. Only one sent into a running
    /// turn says so, and it says so until it starts: whatever order the
    /// receipts come in, or whether the running turn has one at all.
    #[test]
    fn only_a_message_sent_mid_turn_reads_queued_by_the_agent() {
        let status = |list: Value| {
            let mut status = Status::default();
            status.merge(&json!({ "messageReceipts": list }), true);
            status
        };
        let label =
            |list: Value, uuid: &str| status(list).receipt(uuid).and_then(MessageReceipt::label);
        let queued = Some("Queued by the agent");
        let held = json!({"uuid":"held","state":"queued","at":2,"mid_turn":true});
        // The message it waited behind started since: its receipt moved to
        // the end.
        let started = json!({"uuid":"first","state":"started","at":3});
        assert_eq!(label(json!([held, started]), "held"), queued);
        // That receipt aged out, or the turn never had one (an agent's
        // result, a schedule).
        assert_eq!(label(json!([held]), "held"), queued);
        assert_eq!(label(json!([started, held]), "held"), queued);
        // A resume's or an idle session's own message, even behind the
        // receipts of an earlier life.
        let own = json!({"uuid":"own","state":"queued","at":4});
        let killed = json!({"uuid":"killed","state":"started","at":1});
        assert_eq!(label(json!([own]), "own"), None);
        assert_eq!(label(json!([killed, own]), "own"), None);
        assert_eq!(label(json!([own, held]), "own"), None);
        for (state, says) in [
            ("started", "Started"),
            ("completed", "Completed"),
            ("cancelled", "Cancelled"),
        ] {
            let row = json!([{"uuid":"held","state":state,"at":5,"mid_turn":true}]);
            assert_eq!(label(row, "held"), Some(says));
        }
    }

    #[test]
    fn an_interrupt_names_what_still_runs() {
        let reply =
            json!({"ok":true,"interrupt":{"supported":true,"stillQueued":["u2"],"cancelled":[]}});
        let interrupt = Interrupt::parse(&reply).unwrap();
        let notice = interrupt.notice(|uuid| (uuid == "u2").then(|| "run the tests".to_owned()));
        assert_eq!(notice, "Stopped. “run the tests” will still run next.");
        let two = Interrupt {
            supported: true,
            still_queued: vec!["a".into(), "b".into()],
            cancelled: vec!["c".into(), "d".into()],
        };
        assert_eq!(
            two.notice(|_| None),
            "Stopped. 2 of your messages will still run: a message you sent, a message you sent. 2 queued messages were cancelled."
        );
        assert!(Interrupt::parse(&json!({"ok":true,"interrupt":null})).is_none());
        assert_eq!(
            Interrupt {
                supported: false,
                ..Default::default()
            }
            .notice(|_| None),
            ""
        );
    }

    /// The hub's row holds a suggestion until the next turn begins; a partial
    /// update that does not mention it keeps it.
    #[test]
    fn a_suggested_prompt_follows_the_row() {
        let mut status = Status::default();
        let row = json!({"promptSuggestion": {"id": "s1", "text": "Run the tests"}});
        status.merge(&row, true);
        let offered = Some(PromptSuggestion {
            id: "s1".into(),
            text: "Run the tests".into(),
        });
        assert_eq!(status.prompt_suggestion, offered);
        status.merge(&json!({"mode": "input"}), false);
        assert_eq!(status.prompt_suggestion, offered);
        status.merge(&json!({"promptSuggestion": null}), false);
        assert_eq!(status.prompt_suggestion, None);
        status.merge(&row, true);
        status.merge(&json!({}), true);
        assert_eq!(status.prompt_suggestion, None);
    }
}
