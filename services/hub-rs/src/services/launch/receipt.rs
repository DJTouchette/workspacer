//! [`SpawnReceipt`]: a typed read of what `launch.spawn` answers, for the
//! callers that only need the new session and whether its first message was
//! queued (jobs, the work queue, MCP `spawn_agent`, remote dispatch). The
//! receipt itself stays the `Value` the coordinator built; callers that
//! return or extend it still do so unchanged.
use crate::runtime::params::{lenient, present};
use serde::Deserialize;
use serde_json::Value;
use workspacer_kernel::SessionId;

/// The fields of a spawn receipt its callers read. Each reads exactly what
/// indexing the receipt read: absent and wrongly typed values are absent.
#[derive(Deserialize, Default, Debug)]
#[serde(default, rename_all = "camelCase")]
pub struct SpawnReceipt {
    /// The launched session (`sessionId`), as sent.
    #[serde(deserialize_with = "lenient")]
    pub session_id: Option<SessionId>,
    /// `messageQueued` as sent: absent when the spawn carried no message.
    #[serde(deserialize_with = "present")]
    pub message_queued: Option<Value>,
}

impl SpawnReceipt {
    /// Read `receipt`; a receipt that is not an object reads as empty.
    pub fn read(receipt: &Value) -> Self {
        Self::deserialize(receipt).unwrap_or_default()
    }

    /// The launched session, when the receipt names a non-empty one.
    pub fn session(&self) -> Option<&str> {
        self.session_id
            .as_ref()
            .map(SessionId::as_str)
            .filter(|id| !id.is_empty())
    }

    /// The host queued the first message (`messageQueued: true`).
    pub fn message_queued(&self) -> bool {
        self.message_queued == Some(Value::Bool(true))
    }

    /// The host tried to queue the first message and could not confirm it:
    /// `messageQueued` is present and not `true`.
    pub fn message_unconfirmed(&self) -> bool {
        self.message_queued.is_some() && !self.message_queued()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_like_indexing_the_receipt() {
        for receipt in [
            json!(null),
            json!("s"),
            json!({}),
            json!({"sessionId":null,"messageQueued":null}),
            json!({"sessionId":7,"messageQueued":"yes"}),
            json!({"sessionId":"","messageQueued":false}),
            json!({"sessionId":"s1","messageQueued":true,"extra":1}),
        ] {
            let read = SpawnReceipt::read(&receipt);
            assert_eq!(
                read.session_id.as_ref().map(SessionId::as_str),
                receipt["sessionId"].as_str(),
                "{receipt}"
            );
            assert_eq!(
                read.session(),
                receipt["sessionId"].as_str().filter(|s| !s.is_empty()),
                "{receipt}"
            );
            assert_eq!(
                read.message_queued(),
                receipt["messageQueued"] == true,
                "{receipt}"
            );
            assert_eq!(
                read.message_unconfirmed(),
                receipt.get("messageQueued").is_some() && receipt["messageQueued"] != true,
                "{receipt}"
            );
        }
    }
}
