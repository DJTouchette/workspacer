//! `lookout.*` replies and the `lookout.changed` payload, parsed into
//! [`crate::sessions::lookout`]. Lenient like every hub reply: a missing or
//! mistyped field reads as absent (counts as zero), and a state this build
//! does not know reads as Off.
use serde::Deserialize;
use serde_json::Value;

use super::decode::{lenient, non_empty, object};
use crate::kernel::SessionId;
use crate::sessions::lookout::{
    LookoutCounts, LookoutOpened, LookoutState, LookoutStatus, assistant_name,
};

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatusDto {
    #[serde(default, deserialize_with = "lenient")]
    name: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(default, deserialize_with = "lenient")]
    state: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    provider: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    model: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    last_turn_at: Option<i64>,
    #[serde(default, deserialize_with = "lenient")]
    unread: Option<u64>,
    #[serde(default, deserialize_with = "lenient")]
    counts: Option<CountsDto>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CountsDto {
    #[serde(default, deserialize_with = "lenient")]
    needs_you: Option<u64>,
    #[serde(default, deserialize_with = "lenient")]
    working: Option<u64>,
}

/// A `lookout.status` reply or `lookout.changed` payload. `None` for
/// anything that is not an object (an older hub's refusal never reads as
/// "off").
pub fn status(value: &Value) -> Option<LookoutStatus> {
    if !value.is_object() || value.get("ok") == Some(&Value::Bool(false)) {
        return None;
    }
    let dto: StatusDto = object(value);
    let counts = dto.counts.unwrap_or_default();
    Some(LookoutStatus {
        name: assistant_name(dto.name.as_deref()),
        session_id: non_empty(dto.session_id),
        state: dto
            .state
            .as_deref()
            .map_or(LookoutState::Off, LookoutState::parse),
        provider: non_empty(dto.provider),
        model: non_empty(dto.model),
        last_turn_at: dto.last_turn_at,
        unread: dto.unread.unwrap_or(0),
        counts: LookoutCounts {
            needs_you: counts.needs_you.unwrap_or(0),
            working: counts.working.unwrap_or(0),
        },
    })
}

/// `lookout.status`: no answer without the status shape.
impl crate::requests::Reply for LookoutStatus {
    fn parse(reply: &Value) -> Option<Self> {
        status(reply)
    }
}

/// `lookout.open`: no answer without the Session to open.
impl crate::requests::Reply for LookoutOpened {
    fn parse(reply: &Value) -> Option<Self> {
        #[derive(Default, Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Opened {
            #[serde(default, deserialize_with = "lenient")]
            session_id: Option<SessionId>,
            #[serde(default, deserialize_with = "lenient")]
            started: Option<bool>,
        }
        let opened: Opened = object(reply);
        Some(LookoutOpened {
            session_id: non_empty(opened.session_id)?,
            started: opened.started.unwrap_or(false),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::requests::Reply;
    use serde_json::json;

    #[test]
    fn a_full_status_reads_every_field() {
        let parsed = status(&json!({
            "sessionId": "look-1", "state": "needsYou", "provider": "claude", "name": "Iris",
            "model": "opus", "lastTurnAt": 1700, "unread": 4,
            "counts": {"needsYou": 2, "working": 3},
        }))
        .unwrap();
        assert_eq!(
            parsed,
            LookoutStatus {
                name: "Iris".into(),
                session_id: Some("look-1".into()),
                state: LookoutState::NeedsYou,
                provider: Some("claude".into()),
                model: Some("opus".into()),
                last_turn_at: Some(1700),
                unread: 4,
                counts: LookoutCounts {
                    needs_you: 2,
                    working: 3
                },
            }
        );
    }

    #[test]
    fn missing_and_mistyped_fields_default_and_unknown_states_read_as_off() {
        let parsed = status(&json!({
            "sessionId": "", "state": "dreaming", "unread": "lots", "name": 7,
            "counts": {"needsYou": -1}, "extra": true,
        }))
        .unwrap();
        assert_eq!(parsed, LookoutStatus::default());
        assert_eq!(status(&json!({})), Some(LookoutStatus::default()));
        assert_eq!(status(&json!({"name": "  "})).unwrap().name, "Juno");
        assert_eq!(
            status(&json!({"state": "noticing", "counts": "none"}))
                .unwrap()
                .state,
            LookoutState::Noticing
        );
        assert_eq!(
            status(&json!({"state": "idle"})).unwrap().state,
            LookoutState::Idle
        );
        // Not a status at all.
        assert_eq!(status(&json!(null)), None);
        assert_eq!(status(&json!([1])), None);
        assert_eq!(status(&json!({"ok": false, "error": "nope"})), None);
    }

    #[test]
    fn an_open_answer_needs_the_session_to_open() {
        assert_eq!(
            LookoutOpened::parse(&json!({"sessionId": "look-1", "started": true})),
            Some(LookoutOpened {
                session_id: "look-1".into(),
                started: true
            })
        );
        assert_eq!(
            LookoutOpened::parse(&json!({"sessionId": "look-1"})).map(|o| o.started),
            Some(false)
        );
        assert_eq!(LookoutOpened::parse(&json!({"started": true})), None);
        assert_eq!(LookoutOpened::parse(&json!({"sessionId": ""})), None);
    }
}
