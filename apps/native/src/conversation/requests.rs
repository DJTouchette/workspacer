//! The Conversation context's requests: a session's whole history and a
//! subagent's transcript, read once for a view.
use anyhow::{Result, ensure};
use serde_json::{Value, json};

use crate::kernel::methods;
use crate::requests::Policy;
use crate::wire::backend::Backend;
use crate::wire::dto::conversation::PageHeader;

#[derive(Clone, Debug)]
pub enum Request {
    History {
        session: String,
    },
    SubagentHistory {
        session: crate::kernel::SessionId,
        agent: crate::kernel::AgentId,
    },
    /// The earlier parts of `session`'s conversation: the sessions it
    /// continues in another provider (`parts`, oldest first), read once so
    /// the timeline shows them above its own.
    Earlier {
        session: crate::kernel::SessionId,
        parts: Vec<crate::kernel::SessionId>,
    },
    /// Everywhere the conversation of `session` and its earlier `parts` says
    /// `query`, whether or not it is loaded. The message `item` of `session`
    /// is named even if too many came after it.
    Find {
        session: crate::kernel::SessionId,
        parts: Vec<crate::kernel::SessionId>,
        item: Option<u64>,
        query: String,
    },
}

/// The newest items read of each earlier part; older ones stay in its History.
pub const EARLIER_PART_ITEMS: usize = 400;

impl Policy for Request {
    fn sessions(&self) -> Vec<&str> {
        match self {
            Self::History { session } => vec![session.as_str()],
            Self::SubagentHistory { session, .. } => vec![session.as_str()],
            Self::Earlier { session, parts } | Self::Find { session, parts, .. } => {
                std::iter::once(session)
                    .chain(parts)
                    .map(|id| id.as_str())
                    .collect()
            }
        }
    }

    fn key(&self) -> &'static str {
        match self {
            Self::History { .. } => "history",
            Self::SubagentHistory { .. } => "subagent-history",
            Self::Earlier { .. } => "earlier",
            Self::Find { .. } => "find",
        }
    }
}

impl Request {
    async fn find_in(
        backend: &Backend,
        session: &str,
        query: &str,
        item: Option<u64>,
    ) -> Result<Value> {
        let params = json!({"sessionId":session,"query":query,"item":item});
        backend.call(methods::SESSIONS_FIND, params).await
    }

    /// Make the wire calls that answer this request.
    pub async fn run(&self, backend: &Backend) -> Result<Value> {
        match self {
            Self::History { session } => {
                history_document(backend.conversation(session, None, false).await?)
            }
            Self::Earlier { session, parts } => {
                let mut read = Vec::new();
                for part in parts {
                    let page = backend
                        .conversation(part.as_str(), Some(EARLIER_PART_ITEMS), false)
                        .await?;
                    let (snapshot, _) =
                        crate::conversation::transcript::ConversationSnapshot::from_reply(page)?;
                    let mut transcript = crate::conversation::transcript::Transcript::default();
                    transcript.snapshot(snapshot);
                    let rows: Vec<_> = transcript.rows.iter().map(AsRef::as_ref).collect();
                    read.push(json!({"session_id":part,"rows":rows,
                        "omitted":transcript.omitted}));
                }
                Ok(json!({"session_id":session,"parts":read}))
            }
            Self::Find {
                session,
                parts,
                item,
                query,
            } => {
                let mut found = Vec::new();
                for part in parts {
                    // One that cannot be read (deleted, or on a machine that
                    // is off) hides none of the rest.
                    let part = Self::find_in(backend, part.as_str(), query, None).await;
                    found.push(
                        part.unwrap_or_else(
                            |_| json!({"matches":[],"total":0,"older_omitted":true}),
                        ),
                    );
                }
                found.push(Self::find_in(backend, session.as_str(), query, *item).await?);
                Ok(json!({"found":found}))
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
                    PageHeader::parse(&value).belongs_to(session.as_str(), agent.as_str()),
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
    // The read is bounded: of a very long chat it starts later than the first
    // item the engine can still page to, and History says so.
    let window_first_seq = PageHeader::parse(&value).window_first_seq.unwrap_or(0);
    let snapshot: crate::conversation::transcript::ConversationSnapshot =
        serde_json::from_value(value)?;
    let first_seq = snapshot.first_seq.max(window_first_seq);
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
    fn history_that_starts_past_the_first_item_says_so() {
        let first = |window: u64| {
            history_document(json!({"seq":9000,"first_seq":1,"window_first_seq":window,
                "items":[{"kind":"assistant_text","text":"hi"}]}))
            .unwrap()["first_seq"]
                .clone()
        };
        assert_eq!((first(1), first(4001)), (json!(1), json!(4001)));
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
