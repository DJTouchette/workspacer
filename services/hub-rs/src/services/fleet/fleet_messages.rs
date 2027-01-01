//! Fleet wake text is a persisted wire format parsed by every UI client.
use anyhow::{Result, anyhow};
use serde_json::Value;
use std::sync::OnceLock;
fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("")
}
fn assets() -> &'static Value {
    static ASSETS: OnceLock<Value> = OnceLock::new();
    ASSETS.get_or_init(|| {
        serde_json::from_str(include_str!("../../../assets/fleet-messages.json")).unwrap()
    })
}
/// Attribution uses a recorded label when supplied; it never invents a name.
pub fn sender_header(session: &str, label: &str) -> String {
    workspacer_kernel::agent_message::agent_message_header(session, label)
}
/// The same for the assistant, which goes by the name the user gave it.
pub fn assistant_header(session: &str, name: &str) -> String {
    workspacer_kernel::agent_message::assistant_message_header(session, name)
}

pub fn clip(text: &str, max: usize, suffix: &str) -> String {
    if text.encode_utf16().count() <= max {
        return text.into();
    }
    let units: Vec<_> = text.encode_utf16().take(max).collect();
    format!("{}{suffix}", String::from_utf16_lossy(&units))
}
pub fn excerpt(reply: &str) -> String {
    clip(
        &crate::services::fleet::progress::flatten_note(reply),
        400,
        "…",
    )
}
fn full_reply(reply: &str) -> String {
    let reply = reply.trim_matches(crate::services::fleet::progress::js_space);
    let size = reply.encode_utf16().count();
    if size <= 32768 {
        return reply.into();
    }
    clip(
        reply,
        32768,
        &format!(
            "\n[truncated: showing the first 32768 of {size} characters — fetch the rest with get_conversation (lastMessage:true)]"
        ),
    )
}
pub fn entry(row: &Value) -> String {
    let where_ = if !text(row, "blockedOn").is_empty() {
        text(row, "blockedOn").into()
    } else {
        format!(
            "cwd {}",
            if text(row, "cwd").is_empty() {
                "?"
            } else {
                text(row, "cwd")
            }
        )
    };
    let hub = match text(row, "hub") {
        "" => String::new(),
        hub => format!(" (on {hub})"),
    };
    let mut line = format!(
        "{}{hub} (session:{}, {where_})",
        text(row, "label"),
        text(row, "sessionId")
    );
    if row["stopped"] == true {
        line.push_str(" — stopped/killed");
    } else if !text(row, "ended").is_empty() {
        line.push_str(&format!(" — {}", text(row, "ended")));
    }
    match row["running"].as_u64().unwrap_or(0) {
        0 => (),
        1 => line.push_str(" — has 1 child still running"),
        count => line.push_str(&format!(" — has {count} children still running")),
    }
    for (key, label) in [("failed", "FAILED"), ("crossed", "crossed")] {
        if !text(row, key).is_empty() {
            line.push_str(&format!(" — {label}: {}", text(row, key)));
        }
    }
    if row["needsDecision"] == true {
        line.push_str(" — NEEDS A DECISION");
    }
    if !text(row, "note").is_empty() {
        line.push_str(&format!(" — reports: {}", text(row, "note")));
    } else if !text(row, "lastReply").is_empty() {
        line.push_str(&format!(" — last reply: {}", text(row, "lastReply")));
    }
    line
}
/// What the user's message to a session starts with when the closing app cut
/// its children's work short: one line for each child, in a hub block, which
/// every client leaves out of the message it shows.
pub fn children_note(lines: &[String]) -> String {
    format!(
        "{}\n```lookout-children\n{}\n{}\n```\n\n",
        workspacer_kernel::hub_blocks::CHILDREN_HEADING,
        lines.join("\n"),
        text(assets(), "childrenTail")
    )
}
pub fn build(kind: &str, entries: &[Value], ordinary_parent: bool) -> Result<String> {
    let assets = assets();
    let mut header = assets["headers"][kind]
        .as_str()
        .ok_or_else(|| anyhow!("unknown fleet message kind"))?;
    if !entries.is_empty()
        && entries.iter().all(|row| !text(row, "failed").is_empty())
        && let Some(alternate) = assets["alternateHeaders"][kind].as_str()
    {
        header = alternate;
    } else if !entries.is_empty()
        && entries.iter().all(|row| !text(row, "ended").is_empty())
        && let Some(ended) = assets["endedHeaders"][kind].as_str()
    {
        header = ended;
    }
    let tail = if ordinary_parent {
        assets["ordinaryTails"][kind].as_str()
    } else {
        None
    }
    .or_else(|| assets["tails"][kind].as_str())
    .unwrap();
    let mut extras = Vec::new();
    if !ordinary_parent {
        for row in entries {
            if !text(row, "reviewEvidenceId").is_empty() {
                extras.push(format!(
                    "Review evidence — session:{}: {}",
                    text(row, "sessionId"),
                    text(row, "reviewEvidenceId")
                ));
            }
        }
    }
    if entries.iter().any(|row| !text(row, "failed").is_empty()) {
        extras.push(
            text(
                assets,
                if ordinary_parent {
                    "ordinaryFailedNote"
                } else {
                    "failedNote"
                },
            )
            .into(),
        );
    }
    if entries.iter().any(|row| {
        text(row, "failed")
            .to_ascii_lowercase()
            .contains("credit balance is too low")
    }) {
        extras.push(text(assets, "creditBalanceNote").into());
    }
    if entries.iter().any(|row| row["stopped"] == true) {
        extras.push(text(assets, "stoppedNote").into());
    }
    if entries.iter().any(|row| {
        !text(row, "ended").is_empty() || super::child_finishes::is_ending(text(row, "crossed"))
    }) {
        extras.push(text(assets, "endedNote").into());
    }
    if entries.iter().any(|row| !text(row, "hub").is_empty()) {
        extras.push(text(assets, "hubNote").into());
    }
    if entries.iter().any(|row| row["fresh"] == true) {
        extras.push(text(assets, "freshNote").into());
    }
    if entries.iter().any(|row| row["running"].as_u64() > Some(0)) {
        extras.push(text(assets, "runningNote").into());
    }
    if !ordinary_parent {
        for row in entries {
            if !text(row, "result").is_empty() {
                extras.push(format!(
                    "Structured result — {} (session:{}):\n{}",
                    text(row, "label"),
                    text(row, "sessionId"),
                    text(row, "result")
                ));
            } else if !text(row, "resultError").is_empty() {
                extras.push(format!("Structured result MISSING — {} (session:{}): {}. Read the prose report below/above instead.",text(row,"label"),text(row,"sessionId"),text(row,"resultError")));
            }
        }
    }
    for row in entries {
        if !text(row, "escalation").is_empty() {
            extras.push(format!(
                "Worker escalation — {} (session:{}):\n{}",
                text(row, "label"),
                text(row, "sessionId"),
                text(row, "escalation")
            ));
        } else if !text(row, "escalationError").is_empty() {
            extras.push(format!("Worker escalation INVALID — {} (session:{}): {}. The terminal marker was rejected; treat the prose as an ordinary completion or refusal.",text(row,"label"),text(row,"sessionId"),text(row,"escalationError")));
        }
    }
    for row in entries {
        if !text(row, "fullReply").is_empty() {
            extras.push(format!(
                "Full final message — {} (session:{}):\n{}",
                text(row, "label"),
                text(row, "sessionId"),
                full_reply(text(row, "fullReply"))
            ));
        }
    }
    if !ordinary_parent {
        for row in entries {
            if !text(row, "workflowInstructions").is_empty() {
                extras.push(text(row, "workflowInstructions").into());
            }
        }
    }
    let head = format!(
        "{header}\n{}",
        entries
            .iter()
            .map(|row| format!("- {}", entry(row)))
            .collect::<Vec<_>>()
            .join("\n")
    );
    Ok(if extras.is_empty() {
        format!("{head}\n{tail}")
    } else {
        format!("{head}\n\n{}\n\n{tail}", extras.join("\n\n"))
    })
}
