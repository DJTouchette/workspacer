//! [`AgentUpdate`], the vocabulary every adapter translates into, and the
//! shared apply layer that drives the stores from it.

use serde_json::Value;
use time::OffsetDateTime;

use crate::session::conversation::{ConversationItem, Decision};
use crate::session::state::{
    Capabilities, Pending, PendingOwner, PendingWrite, Plan, PlanStatus, PlanStep, SessionMode,
    SubagentUpdate,
};
use crate::session::{ConversationStore, SessionStore};

use super::{UsageAcc, WindowReading};

/// A typed update distilled from one native provider event, in the common
/// vocabulary every adapter maps onto. Several can come from a single event
/// (e.g. a streamed text chunk is both "the agent is busy" and "here's text").
#[derive(Debug, Clone, PartialEq)]
pub enum AgentUpdate {
    /// The assistant text that follows belongs to the provider's message with
    /// this id (see `ConversationItem::AssistantText::message_id`).
    Message(String),
    /// The agent finished responding — session is ready for input.
    Idle,
    /// The agent is actively producing output.
    Busy,
    /// A permission/approval request is outstanding (waiting on the user). `id`
    /// is the provider's permission/request identifier, needed to forward the
    /// decision back (OpenCode permission reply); None when the transport
    /// already carries the id out of band (Codex JSON-RPC request id).
    PermissionPending {
        id: Option<String>,
        tool: Option<String>,
        summary: Option<String>,
        /// The provider's raw request payload, so the GUI can render the full
        /// approval detail (argv, diff, dialog fields) the way it does for
        /// Claude hook approvals. `Value::Null` when the adapter has no richer
        /// payload than the tool/summary it already carries.
        raw: Value,
    },
    /// A chunk of assistant text to append to the conversation.
    AssistantText(String),
    /// A driver-authored notice for the conversation (never coalesced with
    /// the agent's text) — [`ConversationItem::AssistantNotice`].
    Notice(String),
    /// The turn that ends now fell short though nothing failed: the agent
    /// refused, or came to a limit. A notice says so, and the turn's end.
    CutShort(String),
    /// A complete assistant message that asks the user questions without
    /// blocking the turn (Codex `request_user_input_async`). Lands as
    /// [`ConversationItem::AssistantQuestions`]; never parks a pending card.
    AssistantQuestions {
        text: String,
        questions: Vec<crate::session::conversation::AsyncQuestion>,
        item_id: Option<String>,
    },
    /// A user message echoed back by the server.
    UserText(String),
    /// A user message the driver did not send, under the provider's id for it.
    UserMessage { id: String, text: String },
    /// A fragment of the model's reasoning for the block `item_id` — lands as
    /// a [`ConversationItem::Reasoning`] fragment (never assistant text).
    /// `complete` marks the provider's finished copy of a block (Codex's
    /// completed `reasoning` item): it is dropped when deltas for the same
    /// id already streamed, so the block is never shown twice.
    Reasoning {
        item_id: String,
        text: String,
        complete: bool,
    },
    /// The provider started (`true`) or finished (`false`) compacting the
    /// conversation — the session row's `compacting` flag. A finish without
    /// a boundary (a failed compaction) only clears the flag.
    Compacting(bool),
    /// A compaction boundary: a [`ConversationItem::Compaction`] item, the
    /// row's `compaction_count`/`last_compact_at`, and `compacting` cleared.
    /// `legacy` marks a provider's deprecated duplicate report (Codex's
    /// `thread/compacted`), dropped when this turn already has a boundary.
    Compacted {
        trigger: Option<String>,
        pre_tokens: Option<u64>,
        post_tokens: Option<u64>,
        legacy: bool,
    },
    /// The agent entered (`Some(duration_ms)`) or left (`None`) a timed wait
    /// inside its turn — Codex Persistent mode's `sleep` tool, which the
    /// desktop app shows as "Resting". The row's `resting_until` (unix ms)
    /// is set from it; a turn end clears it too.
    Resting(Option<u64>),
    /// A tool invocation.
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    /// The result of a tool invocation, joined to its `ToolUse` by id so the GUI
    /// can render the call and its output as one card.
    ToolResult {
        tool_use_id: String,
        content: String,
        is_error: bool,
    },
    /// Token/cost telemetry for the session.
    Usage {
        model: Option<String>,
        input_tokens: Option<u64>,
        output_tokens: Option<u64>,
        /// Cache-read subset of `input_tokens` (cumulative, like it). Only
        /// matters to providers without a native cost figure — cache reads
        /// bill at a much lower rate, so the estimate needs the split.
        cached_input_tokens: Option<u64>,
        cost_usd: Option<f64>,
        /// Tokens currently occupying the model's context window (the latest
        /// turn's total, including cache) — NOT cumulative like input/output.
        context_tokens: Option<u64>,
        /// The model's context window size, when the provider reports it.
        /// Absent → [`context_window_for`] falls back to a table by model id.
        context_window: Option<u64>,
    },
    /// The account's rolling rate-limit windows, when the provider reports them
    /// (Codex does; Claude's stream `rate_limit_event` does) — same meaning as
    /// the fields Claude's statusLine carries. `monthly` is the overage/credit
    /// window (Claude's `overage` `rateLimitType`); providers without one leave
    /// it `None`.
    RateLimits {
        five_hour_pct: Option<f64>,
        five_hour_resets_at: Option<i64>,
        /// The window's length in minutes, when it is known: Codex reports it
        /// per window, Claude's is implied by the window's name. `None` means
        /// "not reported", and clients render the window without a duration.
        five_hour_window_minutes: Option<u64>,
        seven_day_pct: Option<f64>,
        seven_day_resets_at: Option<i64>,
        seven_day_window_minutes: Option<u64>,
        monthly_pct: Option<f64>,
        monthly_resets_at: Option<i64>,
        monthly_window_minutes: Option<u64>,
    },
    /// Account rate-limit *status* (distinct from the utilization windows above,
    /// which Claude only sends near a limit). `warning` is a human message when a
    /// window crosses its warning threshold (`status: allowed_warning`), else
    /// `None` (which clears a prior warning). `out_of_credits` reflects the
    /// monthly overage being disabled for lack of credits. Latest-wins.
    RateLimitStatus {
        warning: Option<String>,
        out_of_credits: Option<bool>,
    },
    /// One API request against the session's prompt cache, for its warmth
    /// (see `session::prompt_cache`). `at_ms` is when it ran when the source
    /// records it (a rollout row), else `None` for "now" (a live frame).
    /// `ttl_seconds` is the cache lifetime it bought, when the wire says.
    ApiRequest {
        at_ms: Option<i64>,
        message_id: Option<String>,
        ttl_seconds: Option<u64>,
        context_tokens: u64,
        model: Option<String>,
    },
    /// Session capabilities parsed from the stream `init` frame (fast mode,
    /// output style, MCP/skill/plugin/agent/memory counts). Set once per session.
    Capabilities(Capabilities),
    /// Claude's command catalog: the `commands` list of its `initialize`
    /// response or a `system/commands_changed` frame (raw; see
    /// [`crate::session::slash_commands::claude_catalog`]). Latest wins. The
    /// only place an MCP prompt's description arrives, and the only command
    /// list before the first turn's init frame.
    CommandCatalog(serde_json::Value),
    /// The reasoning-effort level now in force, as *confirmed by the provider*
    /// (Codex's `thread/settings/updated`). Latest-wins, and the only trustworthy
    /// effort signal there is: it also catches a change made in the provider's
    /// own TUI, which no request of ours would tell us about. Claude reports no
    /// equivalent — see the composer's optimistic path.
    Effort(String),
    /// Somebody stopped the turn that ends now, by any client or in the
    /// provider's own terminal.
    Interrupted,
    /// The provider refused a tool call by itself: Claude's Auto mode, or a
    /// deny rule. Shown in the chat. `holds`: the turn is stuck on it, in
    /// these words, until [`Self::Unblocked`]; `None` for a subagent's call,
    /// which its own agent answers for.
    Blocked {
        decision: Decision,
        holds: Option<String>,
    },
    /// The agent got on after the refusal: a later tool call of its worked.
    Unblocked,
    /// An error beside the turn (an extension's), which does not end it.
    SideError(String),
    /// A session-level error message.
    Error(String),
    /// The agent's current plan / checklist (Codex's `update_plan` / todo list).
    /// Last-write-wins full replacement — carried into the conversation store as
    /// a `plan` item by `apply_updates` (via `SessionStore::set_plan`), never as
    /// a `conversation_item`.
    Plan(Plan),
    /// Managed-provider subagent row update.
    Subagent(SubagentUpdate),
}

/// Parse a plan / todo-list payload from a provider event into a [`Plan`].
///
/// Codex surfaces the agent's plan in a few near-identical shapes depending on
/// the channel: the `update_plan` tool's arguments (`{ plan: [{ step, status
/// }] }`), an app-server `todoList`/`plan` item, or a rollout equivalent. This
/// reads whichever list key is present (`plan` / `steps` / `items` / `todos`)
/// and maps each entry defensively: step text from `content` / `step` / `text`
/// / `title`; status from an explicit `status` string (via
/// [`PlanStatus::from_wire`]) or a boolean `completed` flag. Returns `None` when
/// no recognizable step list is present, so it's safe to probe any item.
pub(crate) fn plan_from_value(v: &Value) -> Option<Plan> {
    let steps: Vec<PlanStep> = ["plan", "steps", "items", "todos"]
        .iter()
        .find_map(|k| v.get(*k).and_then(Value::as_array))?
        .iter()
        .filter_map(plan_step_from_value)
        .collect();
    if steps.is_empty() {
        return None;
    }
    Some(Plan {
        steps,
        updated_at: None,
    })
}

fn plan_step_from_value(v: &Value) -> Option<PlanStep> {
    let content = ["content", "step", "text", "title"]
        .iter()
        .find_map(|k| v.get(*k).and_then(Value::as_str))?
        .to_string();
    let status = v
        .get("status")
        .and_then(Value::as_str)
        .map(PlanStatus::from_wire)
        .or_else(|| {
            v.get("completed").and_then(Value::as_bool).map(|done| {
                if done {
                    PlanStatus::Completed
                } else {
                    PlanStatus::Pending
                }
            })
        })
        .unwrap_or(PlanStatus::Pending);
    let active_form = ["activeForm", "active_form"]
        .iter()
        .find_map(|k| v.get(*k).and_then(Value::as_str))
        .map(str::to_owned);
    Some(PlanStep {
        content,
        status,
        active_form,
    })
}

/// Map an `AgentUpdate` to a conversation item, when it represents one.
/// What a batch of updates does to the row's compaction state.
#[derive(Debug, Clone, Copy)]
enum Compaction {
    /// Set or clear `compacting` only.
    Flag(bool),
    /// A boundary landed: clear `compacting`, count it, stamp the time.
    Boundary,
}

/// Now, as conversation items carry it. A message sent to a live agent takes
/// it as it is echoed: nothing later tells when it was sent.
pub(crate) fn now_rfc3339() -> Option<String> {
    OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .ok()
}

/// [`now_rfc3339`] of a provider's time in milliseconds.
pub(crate) fn rfc3339_of_ms(ms: i64) -> Option<String> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .ok()?
        .format(&time::format_description::well_known::Rfc3339)
        .ok()
}

pub fn conversation_item(update: &AgentUpdate) -> Option<ConversationItem> {
    // Managed adapters have no transcript rows to inherit timestamps from, so
    // stamp arrival time. Clients derive tool durations from the gap between a
    // tool_use and its tool_result — without stamps everything reads 0s.
    conversation_item_at(update, now_rfc3339())
}

/// [`conversation_item`] of something that happened at `now`, for a replay.
pub(crate) fn conversation_item_at(
    update: &AgentUpdate,
    now: Option<String>,
) -> Option<ConversationItem> {
    match update {
        AgentUpdate::AssistantText(text) => Some(ConversationItem::AssistantText {
            text: text.clone(),
            message_id: None,
            timestamp: now,
        }),
        AgentUpdate::AssistantQuestions {
            text,
            questions,
            item_id,
        } => Some(ConversationItem::AssistantQuestions {
            text: text.clone(),
            questions: questions.clone(),
            is_async: true,
            item_id: item_id.clone(),
            timestamp: now,
        }),
        AgentUpdate::Notice(text) | AgentUpdate::CutShort(text) => {
            Some(ConversationItem::AssistantNotice {
                text: text.clone(),
                notice: true,
                timestamp: now,
            })
        }
        AgentUpdate::UserText(text) => Some(ConversationItem::UserMessage {
            text: text.clone(),
            uuid: None,
            receipt_uuid: None,
            message_id: None,
            timestamp: now,
        }),
        AgentUpdate::UserMessage { id, text } => Some(ConversationItem::UserMessage {
            text: text.clone(),
            uuid: None,
            receipt_uuid: None,
            message_id: Some(id.clone()),
            timestamp: now,
        }),
        AgentUpdate::ToolUse { id, name, input } => Some(ConversationItem::ToolUse {
            id: id.clone(),
            name: name.clone(),
            input: input.clone(),
            timestamp: now,
        }),
        AgentUpdate::ToolResult {
            tool_use_id,
            content,
            is_error,
        } => Some(ConversationItem::ToolResult {
            tool_use_id: tool_use_id.clone(),
            content: content.clone(),
            is_error: *is_error,
            timestamp: now,
        }),
        _ => None,
    }
}

/// Write a managed session's mode through the store's guarded funnel and sync
/// the driver's own `cur_mode` mirror to what the store actually holds.
///
/// Every adapter keeps a local `cur_mode` because it drives decisions the store
/// can't (which frame re-surfaces a queued approval, whether to bother writing
/// at all). That mirror is only safe if it follows the store rather than the
/// request: a [`PendingWrite::Keep`] write is suppressed while an approval or
/// question is parked, and a driver that then believed its own `Responding`
/// would go on to make every later decision on a mode the store never adopted.
///
/// An unregistered session (teardown race) has no state to read back, so the
/// mirror takes the requested mode — the same thing the pre-funnel code did.
pub(crate) fn set_mode(
    store: &SessionStore,
    session_id: &str,
    mode: SessionMode,
    write: PendingWrite,
    cur_mode: &mut SessionMode,
) {
    *cur_mode = match store.set_managed_mode(session_id, mode, write) {
        Some(state) => state.mode,
        None => mode,
    };
}

/// Mode bookkeeping for a user message that was just written to an agent's
/// stdin. Shared by every managed driver's send arm (claude stream, codex,
/// opencode, pi) — each had its own copy, and three of the four had the copy
/// aae765a3 had to fix.
///
/// A parked approval/question is a PAUSE: the CLI is blocked on the user, not
/// working. Reasserting `Responding` here must never demote it —
/// `set_managed_mode` would also drop the `pending` card (a `Responding` write
/// carries none), leaving a session that reports `responding` (clients:
/// "streaming") while the CLI is still blocked on an unanswered
/// `can_use_tool`, with no approval record left to answer. The parked request
/// only lives inside this driver, so nothing else can repair it: the session
/// wedges silently and its transcript stops growing.
///
/// This is the same invariant as `apply_updates`' `Busy` arm and the
/// `background_tasks_changed` paths in `handle_line`: a parked request may only
/// be written by the feed that raised it, and enrichment may not touch it at
/// all. It is no longer re-derived here — the write goes in as
/// [`PendingWrite::Keep`], which carries no owner precisely because it may
/// never touch the slot whoever sends it, and the store is what refuses it.
/// Only the state write is suppressed: the message itself already went down
/// stdin and still queues in the CLI.
///
/// Note "one feed" is not the same as "one request": on codex, opencode and pi
/// the `AskUserQuestion` MCP shim (`daemon::mcp_ask`) can have a question
/// blocking the agent at the same time as this driver has an approval, and the
/// store keeps both (see [`PendingOwner`]). A driver must therefore take its
/// `cur_mode` from what `set_managed_mode` returns, never from what it asked
/// for — releasing its own card can legitimately leave the session parked on
/// the other feed's.
pub(crate) fn note_user_send(store: &SessionStore, session_id: &str, cur_mode: &mut SessionMode) {
    if *cur_mode != SessionMode::Responding {
        set_mode(
            store,
            session_id,
            SessionMode::Responding,
            PendingWrite::Keep,
            cur_mode,
        );
    }
}

/// Drive the stores from a batch of translated updates. Shared by every
/// adapter. Mode changes are debounced (Approval always re-applies since its
/// `pending` can change); conversation items are pushed together; usage
/// refreshes the status line.
pub fn apply_updates(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    updates: Vec<AgentUpdate>,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
) {
    if let Some(scope) = &store.execution_scope {
        scope.collect(session_id, None, || {
            apply_updates_current(store, conv, session_id, updates, cur_mode, acc)
        });
    } else {
        apply_updates_current(store, conv, session_id, updates, cur_mode, acc);
    }
}

fn apply_updates_current(
    store: &SessionStore,
    conv: &ConversationStore,
    session_id: &str,
    updates: Vec<AgentUpdate>,
    cur_mode: &mut SessionMode,
    acc: &mut UsageAcc,
) {
    store.note_sign(session_id);
    let mut items = Vec::new();
    // The mode this batch resolves to, paired with what it means to do to the
    // session's single pending slot. Carrying the intent (rather than a bare
    // `Option<Pending>`) is what lets the store refuse a liveness write that
    // would clobber a parked request — see [`PendingWrite`].
    let mut new_mode: Option<(SessionMode, PendingWrite)> = None;
    let mut usage_changed = false;
    // Latest plan in this batch (last-write-wins); applied after the item push
    // so its own conversation item lands just past the batch's items.
    let mut plan: Option<Plan> = None;
    let mut subagents = Vec::new();
    // The batch's last compaction fact; a boundary implies "finished".
    let mut compaction: Option<Compaction> = None;
    // The batch's last resting fact: `Some(None)` clears, `Some(Some(t))`
    // rests until unix-ms `t`.
    let mut resting: Option<Option<i64>> = None;
    // The error the batch leaves the turn with: `Some(None)` when output
    // followed the last one.
    let mut fault: Option<Option<&str>> = None;

    for update in &updates {
        match update {
            // A genuine turn end (a `result` frame) really is the CLI saying
            // the turn is over, so it is allowed to clear a parked request —
            // unlike `Busy`, which is only a liveness ping.
            AgentUpdate::Idle => {
                new_mode = Some((
                    SessionMode::Input,
                    PendingWrite::Resolve(PendingOwner::Primary),
                ));
                // A turn end is also the end of any compaction in it: an
                // interrupted or failed compaction sends no closing status,
                // and a `compacting` left up holds the message queue forever.
                if compaction.is_none() {
                    compaction = Some(Compaction::Flag(false));
                }
                // Nor does anything rest past its turn: an interrupted sleep
                // may never report its completed item.
                resting = Some(None);
            }
            AgentUpdate::Busy => {
                // A parked approval/question is a PAUSE: the agent is blocked
                // on the user, not working. `Busy` is a liveness ping and says
                // nothing about that, so it goes in as `Keep` and the store
                // drops it while a request is parked. Left unguarded (as it
                // was) it demoted the pause to `Responding` AND dropped the
                // card, leaving a session that reports "streaming" while the
                // CLI is still blocked on an unanswered `can_use_tool` with no
                // approval record to answer — unrepairable from outside,
                // because the daemon is the only holder of the parked request.
                //
                // The `new_mode.is_none()` check is a different thing and
                // stays: within one batch, an explicit `Idle`/`Approval`
                // outranks a liveness ping.
                if new_mode.is_none() {
                    new_mode = Some((SessionMode::Responding, PendingWrite::Keep));
                }
            }
            AgentUpdate::PermissionPending {
                tool, summary, raw, ..
            } => {
                // NOTE: surfacing the pending approval is accurate telemetry, but
                // forwarding the user's decision back to the provider's approval
                // API is a follow-up (Phase 4).
                new_mode = Some((
                    SessionMode::Approval,
                    PendingWrite::Park(
                        PendingOwner::Primary,
                        Pending::Approval {
                            tool: tool.clone(),
                            summary: summary.clone(),
                            raw: raw.clone(),
                        },
                    ),
                ));
            }
            AgentUpdate::Usage {
                model,
                input_tokens,
                output_tokens,
                cached_input_tokens,
                cost_usd,
                context_tokens,
                context_window,
            } => {
                acc.merge(
                    model.clone(),
                    *input_tokens,
                    *output_tokens,
                    *cached_input_tokens,
                    *cost_usd,
                    *context_tokens,
                    *context_window,
                );
                usage_changed = true;
            }
            AgentUpdate::RateLimits {
                five_hour_pct,
                five_hour_resets_at,
                five_hour_window_minutes,
                seven_day_pct,
                seven_day_resets_at,
                seven_day_window_minutes,
                monthly_pct,
                monthly_resets_at,
                monthly_window_minutes,
            } => {
                acc.merge_rate_limits(
                    WindowReading {
                        pct: *five_hour_pct,
                        resets_at: *five_hour_resets_at,
                        minutes: *five_hour_window_minutes,
                    },
                    WindowReading {
                        pct: *seven_day_pct,
                        resets_at: *seven_day_resets_at,
                        minutes: *seven_day_window_minutes,
                    },
                    WindowReading {
                        pct: *monthly_pct,
                        resets_at: *monthly_resets_at,
                        minutes: *monthly_window_minutes,
                    },
                );
                usage_changed = true;
            }
            AgentUpdate::RateLimitStatus {
                warning,
                out_of_credits,
            } => {
                acc.merge_rate_limit_status(warning.clone(), *out_of_credits);
                usage_changed = true;
            }
            AgentUpdate::ApiRequest {
                at_ms,
                message_id,
                ttl_seconds,
                context_tokens,
                model,
            } => store.note_api_request(
                session_id,
                crate::session::prompt_cache::RequestObservation {
                    at_ms: at_ms.unwrap_or_else(crate::session::prompt_cache::now_ms),
                    message_id: message_id.clone(),
                    ttl_seconds: *ttl_seconds,
                    context_tokens: *context_tokens,
                    model: model.clone(),
                },
            ),
            AgentUpdate::Capabilities(caps) => {
                // The catalog may have arrived first and guessed between the
                // readings of a colon-holding MCP name; init's list decides.
                if let (Some(raw), Some(inventory)) =
                    (acc.command_catalog_raw.as_ref(), caps.inventory.as_ref())
                {
                    acc.command_catalog = crate::session::slash_commands::claude_catalog(
                        raw,
                        &inventory.slash_commands,
                    );
                }
                store.set_slash_commands(
                    session_id,
                    crate::session::slash_commands::from_claude_inventory(
                        caps.inventory.as_ref(),
                        &acc.command_catalog,
                    ),
                );
                acc.capabilities = Some(caps.clone());
                usage_changed = true;
            }
            AgentUpdate::CommandCatalog(commands) => {
                let inventory = acc.capabilities.as_ref().and_then(|c| c.inventory.as_ref());
                let known = inventory.map_or(&[][..], |i| i.slash_commands.as_slice());
                acc.command_catalog =
                    crate::session::slash_commands::claude_catalog(commands, known);
                acc.command_catalog_raw = Some(commands.clone());
                store.set_slash_commands(
                    session_id,
                    crate::session::slash_commands::from_claude_inventory(
                        inventory,
                        &acc.command_catalog,
                    ),
                );
            }
            AgentUpdate::Effort(level) => {
                acc.effort = Some(level.clone());
                usage_changed = true;
            }
            AgentUpdate::Interrupted => store.note_stop_asked(session_id),
            AgentUpdate::Error(msg) | AgentUpdate::SideError(msg) => {
                if matches!(update, AgentUpdate::Error(_)) {
                    fault = Some(Some(msg));
                }
                // A managed provider (Codex/OpenCode/Pi) reported an agent-side
                // failure. Log it and surface it in the conversation so the GUI
                // shows it instead of silently swallowing it. The renderer only
                // renders known item kinds, so ride it in as assistant text with
                // a clear marker rather than a bespoke variant it would drop.
                tracing::warn!(session = %session_id, error = %msg, "managed session error");
                // The trailing newline is load-bearing, not cosmetic: the
                // conversation store COALESCES consecutive assistant_text
                // items, so an error followed by the turn's real reply ran
                // straight into it — "…no structured questions).OK" was the
                // live shape on a copilot session whose facade failed to
                // attach. `errorMarkerReason` (the wake path) reads only the
                // first line, so it is unaffected either way.
                items.push(ConversationItem::AssistantText {
                    text: format!("⚠️ Error: {msg}\n"),
                    message_id: None,
                    timestamp: None,
                });
            }
            AgentUpdate::Blocked { decision, holds } => {
                // Below the call it refuses.
                if !items.is_empty() {
                    conv.push(session_id, std::mem::take(&mut items));
                }
                conv.keep_decision(session_id, decision.clone());
                if let Some(holds) = holds {
                    store.note_turn_blocked(session_id, Some(holds.clone()));
                }
            }
            AgentUpdate::Unblocked => store.note_turn_blocked(session_id, None),
            AgentUpdate::Message(id) => {
                // What this batch holds so far is of the message before it.
                if !items.is_empty() {
                    conv.push(session_id, std::mem::take(&mut items));
                }
                conv.begin_message(session_id, id);
            }
            AgentUpdate::Plan(p) => plan = Some(p.clone()),
            AgentUpdate::Subagent(update) => subagents.push(update.clone()),
            AgentUpdate::Reasoning {
                item_id,
                text,
                complete,
            } => {
                let streamed = *complete
                    && (items.iter().any(|i| {
                        matches!(i, ConversationItem::Reasoning { item_id: id, .. } if id == item_id)
                    }) || conv.has_reasoning(session_id, item_id));
                if !text.is_empty() && !streamed {
                    // Fragments of one block in one batch are one item.
                    match items.last_mut() {
                        Some(ConversationItem::Reasoning {
                            item_id: prev,
                            text: so_far,
                            ..
                        }) if prev == item_id => so_far.push_str(text),
                        _ => items.push(ConversationItem::Reasoning {
                            item_id: item_id.clone(),
                            text: text.clone(),
                            timestamp: now_rfc3339(),
                        }),
                    }
                }
            }
            AgentUpdate::Resting(duration_ms) => {
                resting = Some(duration_ms.map(|ms| {
                    let now = OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000;
                    i64::try_from(now)
                        .unwrap_or(i64::MAX)
                        .saturating_add(i64::try_from(ms).unwrap_or(i64::MAX))
                }));
            }
            AgentUpdate::Compacting(on) => {
                // A finish never undoes this batch's boundary (which already
                // means finished, and also counts the compaction).
                if !(matches!(compaction, Some(Compaction::Boundary)) && !*on) {
                    compaction = Some(Compaction::Flag(*on));
                }
            }
            AgentUpdate::Compacted {
                trigger,
                pre_tokens,
                post_tokens,
                legacy,
            } => {
                let duplicate = *legacy
                    && (items
                        .iter()
                        .any(|i| matches!(i, ConversationItem::Compaction { .. }))
                        || conv.compacted_this_turn(session_id));
                if !duplicate {
                    items.push(ConversationItem::Compaction {
                        trigger: trigger.clone(),
                        pre_tokens: *pre_tokens,
                        post_tokens: *post_tokens,
                        timestamp: now_rfc3339(),
                    });
                    compaction = Some(Compaction::Boundary);
                }
            }
            AgentUpdate::AssistantText(_)
            | AgentUpdate::AssistantQuestions { .. }
            | AgentUpdate::Notice(_)
            | AgentUpdate::CutShort(_)
            | AgentUpdate::UserText(_)
            | AgentUpdate::UserMessage { .. }
            | AgentUpdate::ToolUse { .. }
            | AgentUpdate::ToolResult { .. } => {
                if matches!(
                    update,
                    AgentUpdate::AssistantText(_)
                        | AgentUpdate::ToolUse { .. }
                        | AgentUpdate::ToolResult { .. }
                ) {
                    fault = Some(None);
                }
                if let AgentUpdate::CutShort(why) = update {
                    fault = Some(Some(why));
                }
                if let Some(item) = conversation_item(update) {
                    items.push(item);
                }
            }
        }
    }

    if !items.is_empty() {
        conv.push(session_id, items);
    }
    if let Some(fault) = fault {
        store.note_turn_fault(session_id, fault);
    }
    match compaction {
        Some(Compaction::Flag(on)) => store.set_compacting(session_id, on),
        Some(Compaction::Boundary) => store.note_compaction(session_id),
        None => {}
    }
    if let Some(until) = resting {
        store.set_resting_until(session_id, until);
    }
    if let Some(plan) = plan {
        store.set_plan(conv, session_id, plan);
    }
    for subagent in subagents {
        store.apply_subagent_update(session_id, subagent);
    }
    if let Some((mode, write)) = new_mode {
        // Approval always re-applies: its `pending` payload can change even
        // when the mode doesn't (a second parked request replacing the card).
        if mode != *cur_mode || mode == SessionMode::Approval {
            if mode == SessionMode::Input {
                store.note_reply(session_id, conv.last_reply(session_id));
            }
            set_mode(store, session_id, mode, write, cur_mode);
        }
    }
    if usage_changed {
        store.apply_status_line(session_id, acc.take_status_line());
    }
}
