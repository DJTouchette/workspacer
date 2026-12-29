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
pub(crate) struct Unanswered {
    message: String,
    /// It was done, but perhaps not to what the user agreed to.
    doubtful: bool,
}

impl std::fmt::Display for Unanswered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Unanswered {}

pub(crate) fn unanswered(message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(Unanswered {
        message: message.into(),
        doubtful: false,
    })
}

/// Done, but perhaps not to what the user agreed to: that it was done, as a
/// later look will show, does not settle it.
pub(super) fn doubtful(message: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(Unanswered {
        message: message.into(),
        doubtful: true,
    })
}

pub(super) fn is_doubtful(error: &anyhow::Error) -> bool {
    let unanswered = error.downcast_ref::<Unanswered>();
    unanswered.is_some_and(|error| error.doubtful)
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

/// A log can be long and the storage it comes from slow.
const LOG_TIMEOUT: Duration = Duration::from_secs(60);
/// Past this a log is not read to its end.
const LOG_LIMIT: usize = 256 * 1024 * 1024;

/// The end of a text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tail {
    /// Whole lines.
    pub text: String,
    /// Lines there were before them.
    pub skipped: usize,
}

/// The last `keep` bytes, more or less, of a log. Providers redirect to a
/// file storage for it, where the credentials do not go along (reqwest drops
/// them when the host changes).
pub(crate) async fn tail(
    credentials: &Credentials,
    kind: Kind,
    host: &str,
    request: impl Fn() -> reqwest::RequestBuilder + Send + Sync,
    keep: usize,
) -> Result<Tail> {
    Box::pin(async move {
        for attempt in 0..2 {
            let auth = credentials.get(kind, host).await?;
            let mut response = request()
                .header("Authorization", auth.header())
                .timeout(LOG_TIMEOUT)
                .send()
                .await
                // Without the address: a storage's carries a signature.
                .map_err(|error| anyhow!("the log was not read: {}", error.without_url()))?;
            let status = response.status();
            if (status == reqwest::StatusCode::UNAUTHORIZED
                || status == reqwest::StatusCode::NON_AUTHORITATIVE_INFORMATION)
                && attempt == 0
            {
                credentials.forget(kind, host);
                continue;
            }
            if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::GONE {
                bail!("{} has no log of it (any more)", kind.label());
            }
            if !status.is_success() {
                let text = response.text().await.unwrap_or_default();
                bail!("{} returned {status}: {}", kind.label(), message(&text));
            }
            let mut end = End::new(keep);
            let mut read = 0;
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|error| anyhow!("the log was not read: {}", error.without_url()))?
            {
                read += chunk.len();
                if read > LOG_LIMIT {
                    bail!("the log is too long to read here");
                }
                end.push(&chunk);
            }
            return Ok(end.finish());
        }
        bail!(
            "{} refused the credentials from `{}`; sign in again",
            kind.label(),
            super::credentials::cli(kind)
        )
    })
    .await
}

/// Keeps the end of what is pushed, and counts the lines it lets go.
struct End {
    keep: usize,
    bytes: Vec<u8>,
    skipped: usize,
    /// In a line too long to hold, which is left out to its end.
    overlong: bool,
}

impl End {
    fn new(keep: usize) -> Self {
        Self {
            keep,
            bytes: Vec::new(),
            skipped: 0,
            overlong: false,
        }
    }

    fn push(&mut self, mut chunk: &[u8]) {
        if self.overlong {
            let Some(end) = chunk.iter().position(|b| *b == b'\n') else {
                return;
            };
            chunk = &chunk[end + 1..];
            self.skipped += 1;
            self.overlong = false;
        }
        self.bytes.extend_from_slice(chunk);
        if self.bytes.len() > 2 * self.keep {
            self.cut();
        }
    }

    /// Lets go of whole lines only. A line cut in half could hold half a
    /// secret, which nothing would recognise.
    fn cut(&mut self) {
        let from = self.bytes.len() - self.keep;
        let from = match self.bytes[from - 1..].iter().position(|b| *b == b'\n') {
            Some(at) => from + at,
            None if self.bytes.len() < 4 * self.keep => return,
            None => {
                self.skipped += self.bytes.iter().filter(|b| **b == b'\n').count();
                self.bytes.clear();
                self.overlong = true;
                return;
            }
        };
        self.skipped += self.bytes[..from].iter().filter(|b| **b == b'\n').count();
        self.bytes.drain(..from);
    }

    fn finish(mut self) -> Tail {
        if self.bytes.len() > self.keep {
            self.cut();
        }
        Tail {
            text: String::from_utf8_lossy(&self.bytes).into_owned(),
            skipped: self.skipped,
        }
    }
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
    fn the_end_of_a_log_is_whole_lines_and_counts_the_rest() {
        let all: String = (1..=1_000).map(|n| format!("line {n}\n")).collect();
        for chunk in [1, 7, 4_096] {
            let mut end = End::new(100);
            all.as_bytes().chunks(chunk).for_each(|c| end.push(c));
            let tail = end.finish();
            assert!(tail.text.len() <= 100 && tail.text.ends_with("line 1000\n"));
            let first = format!("line {}\n", tail.skipped + 1);
            assert!(tail.text.starts_with(&first), "{tail:?}");
        }
        // One line without an end is not held whole, nor is a part of it kept.
        let mut long = End::new(100);
        long.push(b"first\n");
        (0..50).for_each(|_| long.push(&[b'x'; 30]));
        assert!(long.bytes.len() < 500);
        long.push(b"xx\nlast\n");
        assert_eq!(
            long.finish(),
            Tail {
                text: "last\n".into(),
                skipped: 2
            }
        );
        let mut short = End::new(100);
        short.push(b"one\ntwo");
        assert_eq!(
            short.finish(),
            Tail {
                text: "one\ntwo".into(),
                skipped: 0
            }
        );
    }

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
