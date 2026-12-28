//! One authenticated JSON request against a provider's API, retried once
//! with fresh credentials when the provider says the token is no good.
use super::{credentials::Credentials, remote::Kind};
use anyhow::{Result, anyhow, bail};
use serde_json::Value;
use std::time::Duration;

pub(crate) fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent("workspacer")
        .build()
        .expect("reqwest client with static settings")
}

/// A request that may have been carried out although no answer says so: the
/// connection broke, or the server failed while working on it.
#[derive(Debug)]
pub(crate) struct Unanswered(String);

impl std::fmt::Display for Unanswered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Unanswered {}

pub(crate) fn unanswered(message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(Unanswered(message.into()))
}

/// Whether what failed with `error` may have happened all the same.
pub(crate) fn uncertain(error: &anyhow::Error) -> bool {
    error.downcast_ref::<Unanswered>().is_some()
}

pub(crate) async fn json(
    credentials: &Credentials,
    kind: Kind,
    host: &str,
    request: impl Fn() -> reqwest::RequestBuilder + Send + Sync,
) -> Result<Value> {
    // Some 10 KB of state in debug builds, and several requests nest inside
    // the watch's own future: on the heap rather than a worker's stack.
    Box::pin(send(credentials, kind, host, &request)).await
}

async fn send(
    credentials: &Credentials,
    kind: Kind,
    host: &str,
    request: &(dyn Fn() -> reqwest::RequestBuilder + Send + Sync),
) -> Result<Value> {
    for attempt in 0..2 {
        let auth = credentials.get(kind, host).await?;
        let response = request()
            .header("Authorization", auth.header())
            .send()
            .await
            .map_err(|error| {
                let message = format!("{} request failed: {error}", kind.label());
                if error.is_connect() || error.is_builder() {
                    anyhow!(message)
                } else {
                    unanswered(message)
                }
            })?;
        let status = response.status();
        if (status == reqwest::StatusCode::UNAUTHORIZED
            // Azure DevOps answers an expired token with a sign-in redirect.
            || status == reqwest::StatusCode::NON_AUTHORITATIVE_INFORMATION)
            && attempt == 0
        {
            credentials.forget(kind, host);
            continue;
        }
        let text = response.text().await.unwrap_or_default();
        if status.is_server_error() {
            return Err(unanswered(format!(
                "{} returned {status}: {}",
                kind.label(),
                message(&text)
            )));
        }
        if !status.is_success() {
            bail!("{} returned {status}: {}", kind.label(), message(&text));
        }
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        return serde_json::from_str(&text).map_err(|_| {
            unanswered(format!(
                "{} returned a response that is not JSON",
                kind.label()
            ))
        });
    }
    bail!(
        "{} refused the credentials from `{}`; sign in again",
        kind.label(),
        super::credentials::cli(kind)
    )
}

/// The provider's own error message when it sent one, else a short excerpt.
pub(crate) fn message(text: &str) -> String {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| said(&v["message"]).or_else(|| said(&v["error"])))
        .unwrap_or_else(|| text.chars().take(200).collect())
}

/// A message is text, or for GitLab also a list, or the problems by field.
fn said(value: &Value) -> Option<String> {
    let all: Vec<String> = match value {
        Value::String(text) => vec![text.clone()],
        Value::Array(list) => list.iter().filter_map(said).collect(),
        Value::Object(fields) => fields
            .iter()
            .filter_map(|(field, problem)| Some(format!("{field}: {}", said(problem)?)))
            .collect(),
        _ => Vec::new(),
    };
    (!all.is_empty()).then(|| all.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_providers_message_is_read_in_each_of_its_shapes() {
        assert_eq!(message(r#"{"message":"no"}"#), "no");
        assert_eq!(message(r#"{"message":["a","b"]}"#), "a; b");
        assert_eq!(
            message(r#"{"message":{"base":["is taken"]}}"#),
            "base: is taken"
        );
        assert_eq!(
            message(r#"{"error":"insufficient_scope"}"#),
            "insufficient_scope"
        );
        assert_eq!(message("<html>"), "<html>");
    }
}
