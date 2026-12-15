//! The reference tools: an agent attaches the tickets, pull requests and
//! links its work is about to its own session (or `sessionId`), always as the
//! agent, so it can never rewrite or remove what the user attached.
use crate::client::Client;
use anyhow::{Result, bail};
use serde_json::{Value, json};
use workspacer_kernel::methods;

pub(super) fn handles(name: &str) -> bool {
    method(name).is_some()
}

/// The bus method each tool is authorized as.
pub(super) fn method(name: &str) -> Option<&'static str> {
    Some(match name {
        "session_references" => methods::SESSIONS_REFERENCES,
        "attach_reference" => methods::SESSIONS_ATTACH_REFERENCE,
        "detach_reference" => methods::SESSIONS_DETACH_REFERENCE,
        _ => return None,
    })
}

/// The bus call for a tool: the caller's own session unless `sessionId`
/// names another, and `source` always `agent`.
pub(super) fn params(name: &str, params: &Value, caller: &str) -> Result<Value> {
    let session = params["sessionId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(caller);
    if session.is_empty() {
        bail!("sessionId is required when the caller is not a session");
    }
    let mut call = json!({"sessionId": session});
    if name != "session_references" {
        call["source"] = json!("agent");
        for key in ["kind", "key", "url", "title"] {
            if let Some(value) = params[key].as_str() {
                call[key] = json!(value);
            }
        }
    }
    Ok(call)
}

pub(super) async fn call(
    client: &Client,
    name: &str,
    params: Value,
    caller: &str,
) -> Result<Value> {
    let Some(method) = method(name) else {
        bail!("unknown tool {name}");
    };
    client
        .call(method, self::params(name, &params, caller)?)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_name_the_callers_session_as_the_agent() {
        let call = params(
            "attach_reference",
            &json!({"url":"https://x.test/browse/P-1","source":"user","extra":1}),
            "me",
        )
        .unwrap();
        assert_eq!(
            call,
            json!({"sessionId":"me","source":"agent","url":"https://x.test/browse/P-1"})
        );
        let call = params(
            "detach_reference",
            &json!({"sessionId":"other","kind":"ticket","key":"P-1"}),
            "me",
        )
        .unwrap();
        assert_eq!(call["sessionId"], "other");
        assert_eq!(call["source"], "agent");
        assert_eq!(
            params("session_references", &json!({}), "me").unwrap(),
            json!({"sessionId":"me"})
        );
        assert!(params("session_references", &json!({}), "").is_err());
        assert_eq!(method("attach_reference"), Some("sessions.attachReference"));
        assert!(!handles("attach"));
    }
}
