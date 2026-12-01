//! The Conversation context's requests: a session's whole history and a
//! subagent's transcript, read once for a view.
use anyhow::{Result, ensure};
use serde_json::{Value, json};

use crate::kernel::methods;
use crate::requests::Policy;
use crate::wire::backend::Backend;

#[derive(Clone, Debug)]
pub enum Request {
    History {
        session: String,
    },
    SubagentHistory {
        session: crate::kernel::SessionId,
        agent: crate::kernel::AgentId,
    },
}

impl Policy for Request {
    fn key(&self) -> &'static str {
        match self {
            Self::History { .. } => "history",
            Self::SubagentHistory { .. } => "subagent-history",
        }
    }
}

impl Request {
    /// Make the wire calls that answer this request.
    pub async fn run(&self, backend: &Backend) -> Result<Value> {
        match self {
            Self::History { session } => {
                history_document(backend.conversation(session, None).await?)
            }
            Self::SubagentHistory { session, agent } => {
                let value = backend
                    .call(
                        methods::SESSIONS_SUBAGENT_CONVERSATION,
                        json!({"sessionId":session,"agentId":agent}),
                    )
                    .await?;
                ensure!(!value.is_null(), "Child transcript is not available yet");
                ensure!(
                    value["session_id"].as_str().is_none_or(|id| id == session)
                        && value["agent_id"].as_str().is_none_or(|id| id == agent),
                    "Child transcript belongs to another session"
                );
                let snapshot: crate::conversation::transcript::ConversationSnapshot =
                    serde_json::from_value(value)?;
                let first_seq = snapshot.first_seq;
                let mut transcript = crate::conversation::transcript::Transcript::default();
                transcript.snapshot(snapshot);
                let rows: Vec<_> = transcript.rows.iter().map(AsRef::as_ref).collect();
                Ok(json!({"rows":rows,"first_seq":first_seq,
                    "omitted":transcript.omitted,"session_id":session,"agent_id":agent}))
            }
        }
    }
}

/// Chunk long messages before display, so pagination never loses their beginning.
fn history_document(value: Value) -> Result<Value> {
    let snapshot: crate::conversation::transcript::ConversationSnapshot =
        serde_json::from_value(value)?;
    let first_seq = snapshot.first_seq;
    let mut transcript = crate::conversation::transcript::Transcript::default();
    for item in snapshot.items {
        transcript.append_history(item);
    }
    let mut rows = Vec::new();
    for row in &transcript.rows {
        if row.tool.is_none() && row.text.len() > crate::conversation::transcript::MAX_ROW_BYTES {
            let mut offset = 0;
            let mut part = 1;
            while offset < row.text.len() {
                let chunk = crate::conversation::presentation::head(&row.text[offset..], 32768);
                offset += chunk.len();
                rows.push(json!({"role":row.role,"text":chunk,"part":part,"continued":true,"timestamp":row.timestamp}));
                part += 1;
            }
        } else {
            rows.push(serde_json::to_value(&**row)?);
        }
    }
    for (ix, row) in rows.iter_mut().enumerate() {
        row["key"] = json!(ix);
    }
    Ok(json!({"rows":rows,"first_seq":first_seq}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_preserves_the_start_and_end_of_long_unicode_messages() {
        let text = format!("BEGIN{}END", "🐙".repeat(40000));
        let history = history_document(
            json!({"seq":7,"first_seq":1,"items":[{"kind":"assistant_text","text":text}]}),
        )
        .unwrap();
        let rows = history["rows"].as_array().unwrap();
        assert!(rows.len() > 4);
        let rebuilt = rows
            .iter()
            .map(|row| row["text"].as_str().unwrap())
            .collect::<String>();
        assert_eq!(rebuilt, text);
        assert!(
            rows.iter()
                .all(|row| row["text"].as_str().unwrap().len() <= 32 * 1024)
        );
    }
    #[test]
    fn history_keeps_large_tool_payloads_paired_and_lossless() {
        let input = "input".repeat(20000);
        let output = "output".repeat(20000);
        let history = history_document(json!({"seq":2,"first_seq":1,"items":[
            {"kind":"tool_use","id":"t","name":"Bash","input":{"command":input}},
            {"kind":"tool_result","tool_use_id":"t","content":output}
        ]}))
        .unwrap();
        assert_eq!(history["rows"].as_array().unwrap().len(), 1);
        assert_eq!(history["rows"][0]["tool"]["output"], output);
        let tool: crate::conversation::presentation::Tool =
            serde_json::from_value(history["rows"][0]["tool"].clone()).unwrap();
        assert_eq!(tool.value()["command"], input);
        assert!(!tool.clipped);
    }
}
