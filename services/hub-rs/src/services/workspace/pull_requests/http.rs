//! One authenticated request against a provider's API, retried once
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
    let bytes = Box::pin(send(credentials, kind, host, usize::MAX, &request)).await?;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&bytes).map_err(|_| {
        unanswered(format!(
            "{} returned a response that is not JSON",
            kind.label()
        ))
    })
}

/// An answer that is not JSON (a file, a diff); `None` when it is over `max`
/// bytes.
pub(crate) async fn bytes(
    credentials: &Credentials,
    kind: Kind,
    host: &str,
    max: usize,
    request: impl Fn() -> reqwest::RequestBuilder + Send + Sync,
) -> Result<Option<Vec<u8>>> {
    match Box::pin(send(credentials, kind, host, max, &request)).await {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.is::<TooLarge>() => Ok(None),
        Err(error) => Err(error),
    }
}

#[derive(Debug)]
struct TooLarge;

impl std::fmt::Display for TooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the answer is too large")
    }
}
impl std::error::Error for TooLarge {}

async fn send(
    credentials: &Credentials,
    kind: Kind,
    host: &str,
    max: usize,
    request: &(dyn Fn() -> reqwest::RequestBuilder + Send + Sync),
) -> Result<Vec<u8>> {
    for attempt in 0..2 {
        let auth = credentials.get(kind, host).await?;
        let mut response = request()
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
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            let problem = format!("{} returned {status}: {}", kind.label(), message(&text));
            if status.is_server_error() {
                return Err(unanswered(problem));
            }
            bail!(problem);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| unanswered(format!("{} answer broke off: {error}", kind.label())))?
        {
            if bytes.len() + chunk.len() > max {
                return Err(anyhow::Error::new(TooLarge));
            }
            bytes.extend_from_slice(&chunk);
        }
        return Ok(bytes);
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
