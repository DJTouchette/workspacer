//! A Triage device may not put words in front of a session that runs with its
//! permission checks off.
//!
//! Triage is for approving and replying: the agent still asks before it acts,
//! and someone answers. A session started with full access (Claude's
//! `bypassPermissions`, the others' `yolo`) asks nobody, so a message to it
//! is as good as running a command on this machine, which is what Full
//! control is for. The assistant is one of these unless its owner turned that
//! off. So a triage credential's message is refused there, unless the owner
//! allowed it when the device was paired (`auth::Record::drives_full_access`).
//!
//! The broker applies this to every call a triage caller makes, before the
//! handler runs: on this hub from its own rows ([`check_local`]), and for a
//! linked hub (`hub:<peer>/…`) from the row that hub answers with
//! ([`check_row`]). The linked hub sees only this hub's link, not the phone
//! behind it, so it cannot refuse for us. A Node's call is checked by the
//! Node, which holds the session (`ProviderCaller::drives_full_access`).
//!
//! It fails closed: a session whose mode the hub cannot tell is refused too.
use super::{fleet_hooks::FleetHooks, peer_lookout::Reader};
use anyhow::{Result, bail};
use serde_json::Value;
use workspacer_kernel::methods;

/// Whether `method` hands the session words, or lets go of queued ones.
/// Stopping, approving and reordering are not: they are what Triage is for.
/// A denial's `reason` is read by the agent, so it counts, and so does
/// starting such an agent again.
pub(crate) fn guards(method: &str, params: &Value) -> bool {
    match method {
        methods::SESSIONS_END_AND_RESUME => true,
        methods::SESSIONS_SEND_MESSAGE
        | methods::SESSIONS_QUEUE_ADD
        | methods::SESSIONS_QUEUE_UPDATE
        | methods::SESSIONS_QUEUE_SEND_NOW
        | methods::SESSIONS_QUEUE_RESUME
        | methods::SESSIONS_CONTINUE_AT_RESET => params["cancel"] != true,
        methods::SESSIONS_APPROVE => match &params["reason"] {
            Value::Null => false,
            Value::String(reason) => !reason.trim().is_empty(),
            _ => true,
        },
        _ => false,
    }
}

/// Whether a session asks before it acts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Checks {
    On,
    Off,
    Unknown,
}

/// Codex's `workspace` stays inside its sandbox, but it runs there without
/// asking, which is what these methods are held back for.
fn bypasses(mode: &str) -> bool {
    matches!(mode, "bypassPermissions" | "yolo" | "workspace")
}

/// What a session row says of its permission checks. The live mode wins over
/// the one it was launched with, and any sign that they are off wins over
/// one that they are on.
pub(crate) fn checks(row: &Value) -> Checks {
    let text = |value: &Value| {
        value
            .as_str()
            .map(str::trim)
            .filter(|mode| !mode.is_empty())
            .map(str::to_owned)
    };
    let settings = &row["settings"];
    // The profile's own arguments turn them off, whatever mode is recorded.
    if settings["argsSkipPermissions"] == true {
        return Checks::Off;
    }
    let live: Vec<String> = ["livePermissionMode", "permission_mode", "permissionMode"]
        .iter()
        .filter_map(|key| text(&row[*key]))
        .collect();
    if live.iter().any(|mode| bypasses(mode)) {
        return Checks::Off;
    }
    // Plan mode ends in the mode the session was started with.
    if live.iter().any(|mode| mode == "plan") && settings["bypassAvailable"] == true {
        return Checks::Off;
    }
    if !live.is_empty() {
        return Checks::On;
    }
    match text(&settings["permissionMode"]) {
        Some(mode) if bypasses(&mode) => Checks::Off,
        Some(_) => Checks::On,
        None => Checks::Unknown,
    }
}

/// Refuse unless `checks` are on. A phone shows this text as it is.
fn admit(method: &str, checks: Checks) -> Result<()> {
    let why = match checks {
        Checks::On => return Ok(()),
        Checks::Off => "This agent runs without asking for permission",
        Checks::Unknown => "This hub can't tell whether this agent asks for permission",
    };
    bail!(
        "{why}, and this device is paired with Triage, so it can't send it messages. To allow it, pair the device again with \"Can message agents that don't ask for permission\" on, or with Full control. ({method})"
    )
}

/// The refusal for a session held by a provider that would not be told who
/// is calling.
pub(crate) fn unverifiable(method: &str) -> anyhow::Error {
    admit(method, Checks::Unknown).unwrap_err()
}

/// A triage caller's guarded `method` on another hub's session, as the row
/// that hub answered with has it.
pub(crate) fn check_row(method: &str, row: &Value) -> Result<()> {
    admit(method, checks(row))
}

/// A triage caller's guarded `method` on one of this hub's sessions.
/// `lookout_full_access` is the owner's setting for the assistant.
pub(crate) fn check_local(
    fleet: &dyn FleetHooks,
    reader: &Reader,
    lookout_full_access: impl FnOnce() -> bool,
    method: &str,
    params: &Value,
) -> Result<()> {
    let Some(id) = params["sessionId"]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        // The handler refuses a call that names no session.
        return Ok(());
    };
    // Where the message ends up: a replaced manager's goes to its successor.
    let id = match fleet.lineage() {
        Some(lineage) => match lineage.wake_target(id) {
            Ok(id) => id,
            Err(_) => return admit(method, Checks::Unknown),
        },
        None => id.to_owned(),
    };
    // A message to the assistant may start its next conversation, which takes
    // the setting and not what this one runs with.
    let assistant = fleet.lookout().is_some_and(|l| l.is_conversation(&id)) || reader.marked(&id);
    if assistant && lookout_full_access() {
        return admit(method, Checks::Off);
    }
    let row = match (reader.lookup)(&id) {
        Some(row) => row,
        // Not listed (yet, or any more): what it was launched with.
        None => reader
            .lifecycle
            .as_ref()
            .and_then(|lifecycle| lifecycle.record(&id))
            .map(|record| record.metadata.clone())
            .unwrap_or(Value::Null),
    };
    admit(method, checks(&row))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_calls_that_carry_words_are_guarded() {
        for method in [
            "sessions.sendMessage",
            "sessions.queueAdd",
            "sessions.queueUpdate",
            "sessions.queueSendNow",
            "sessions.queueResume",
            "sessions.continueAtReset",
            "sessions.endAndResume",
        ] {
            assert!(guards(method, &json!({})), "{method}");
        }
        for method in [
            "sessions.signal",
            "sessions.approveSame",
            "sessions.taskStop",
            "sessions.queueRemove",
            "sessions.queueClear",
            "sessions.queueMove",
            "sessions.snapshot",
        ] {
            assert!(!guards(method, &json!({"text": "x"})), "{method}");
        }
        let approve = |reason: Value| guards("sessions.approve", &json!({"reason": reason}));
        assert!(!approve(Value::Null) && !approve(json!(" ")));
        assert!(approve(json!("do this instead")) && approve(json!(["x"])));
    }

    #[test]
    fn a_row_says_whether_the_session_asks() {
        for (row, expected) in [
            (
                json!({"livePermissionMode":"bypassPermissions"}),
                Checks::Off,
            ),
            (json!({"permission_mode":"yolo"}), Checks::Off),
            (json!({"settings":{"permissionMode":"yolo"}}), Checks::Off),
            // Either live reading is enough; a stale one does not hide it.
            (
                json!({"livePermissionMode":"default","permission_mode":"bypassPermissions"}),
                Checks::Off,
            ),
            // Turned back on while running.
            (
                json!({"livePermissionMode":"default","settings":{"permissionMode":"bypassPermissions","bypassAvailable":true}}),
                Checks::On,
            ),
            // A plan runs in the mode the session was started with.
            (
                json!({"livePermissionMode":"plan","settings":{"bypassAvailable":true}}),
                Checks::Off,
            ),
            (
                json!({"livePermissionMode":"plan","settings":{"bypassAvailable":false}}),
                Checks::On,
            ),
            // The profile's own arguments.
            (
                json!({"livePermissionMode":"default","settings":{"argsSkipPermissions":true}}),
                Checks::Off,
            ),
            (json!({"settings":{"permissionMode":"ask"}}), Checks::On),
            (json!({"livePermissionMode":"workspace"}), Checks::Off),
            (json!({"livePermissionMode":"read-only"}), Checks::On),
            (json!({"permission_mode":"acceptEdits"}), Checks::On),
            (json!({"sessionId":"s"}), Checks::Unknown),
            (json!({"livePermissionMode":" "}), Checks::Unknown),
            (Value::Null, Checks::Unknown),
        ] {
            assert_eq!(checks(&row), expected, "{row}");
        }
    }

    #[test]
    fn the_refusal_opens_in_plain_words() {
        let error = check_row(
            "sessions.sendMessage",
            &json!({"livePermissionMode":"yolo"}),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.starts_with("This agent runs without asking for permission"),
            "{error}"
        );
        // The phone reads this phrase as "the hub is too old for it".
        assert!(!error.contains("not authorized"), "{error}");
        assert!(check_row("sessions.sendMessage", &Value::Null).is_err());
    }
}
