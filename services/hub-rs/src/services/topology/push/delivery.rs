//! What one Web Push attempt's answer means, how long to wait before the
//! next, and the size-capped payload. Pure functions: the manager owns the
//! loop, permits and persistence.
use super::{Kind, Notification, Preferences};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

/// Web Push services accept about 4 KiB of ciphertext; 3072 bytes of
/// plaintext leaves room for the encryption overhead on every service.
pub(super) const MAX_PAYLOAD: usize = 3072;

/// A push service's answer to one attempt.
#[derive(Clone, Debug)]
pub(super) struct Reply {
    pub status: u16,
    /// The raw `Retry-After` header, when the service sent one.
    pub retry_after: Option<String>,
}

/// An attempt that got no answer.
#[derive(Clone, Debug)]
pub(super) enum Failure {
    /// The request could not be built (bad keys, encryption, header). The
    /// same request would fail again: never retried.
    Build(String),
    /// Timed out or the connection failed. The service may or may not have
    /// accepted the message, so a retry can duplicate it.
    Transport(String),
}

pub(super) type Attempt<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<Reply, Failure>> + Send + 'a>>;

/// Attempts and waits. Production uses [`Policy::default`]; tests shrink it.
#[derive(Clone, Debug)]
pub(super) struct Policy {
    /// Waits before the 2nd, 3rd and 4th attempt.
    pub waits: Vec<Duration>,
    /// One attempt's deadline.
    pub timeout: Duration,
    /// A `Retry-After` longer than this gives up instead of waiting.
    pub max_retry_after: Duration,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            waits: vec![
                Duration::from_secs(2),
                Duration::from_secs(8),
                Duration::from_secs(30),
            ],
            timeout: Duration::from_secs(10),
            max_retry_after: Duration::from_secs(120),
        }
    }
}

impl Policy {
    /// `push.test` answers a person who is waiting: one retry, short wait.
    pub fn for_test(&self) -> Self {
        Self {
            waits: self.waits.iter().take(1).copied().collect(),
            timeout: self.timeout,
            max_retry_after: self.waits.first().copied().unwrap_or_default(),
        }
    }
    #[cfg(test)]
    pub fn attempts(&self) -> usize {
        self.waits.len() + 1
    }
}

/// What to do after an attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    Delivered(u16),
    /// 404/410: the subscription no longer exists; prune it.
    Gone(u16),
    /// Try again after this long.
    Retry {
        wait: Duration,
        status: Option<u16>,
        reason: String,
    },
    /// Stop: the reason is recorded and logged.
    Failed {
        status: Option<u16>,
        reason: String,
    },
}

fn status_reason(status: u16) -> String {
    match status {
        400 => "the push service rejected the request (400)".into(),
        401 | 403 => format!(
            "the push service refused this hub's VAPID credentials ({status}); the device may have subscribed under another key"
        ),
        413 => "the notification was too large for the push service (413)".into(),
        429 => "the push service is rate limiting this hub (429)".into(),
        500..=599 => format!("the push service had an error ({status})"),
        _ => format!("the push service answered {status}"),
    }
}

/// `Retry-After` as delta-seconds or an HTTP date.
pub(super) fn retry_after(value: &str, now: chrono::DateTime<chrono::Utc>) -> Option<Duration> {
    let value = value.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let at = chrono::DateTime::parse_from_rfc2822(value).ok()?;
    Some(
        (at.with_timezone(&chrono::Utc) - now)
            .to_std()
            .unwrap_or_default(),
    )
}

/// Decide after attempt number `attempt` (1-based).
pub(super) fn judge(
    outcome: &Result<Reply, Failure>,
    attempt: usize,
    policy: &Policy,
    now: chrono::DateTime<chrono::Utc>,
) -> Verdict {
    let (status, reason, asked) = match outcome {
        Ok(reply) if (200..300).contains(&reply.status) => {
            return Verdict::Delivered(reply.status);
        }
        Ok(reply) if matches!(reply.status, 404 | 410) => return Verdict::Gone(reply.status),
        Ok(reply) if matches!(reply.status, 429 | 500 | 502 | 503 | 504) => (
            Some(reply.status),
            status_reason(reply.status),
            reply
                .retry_after
                .as_deref()
                .and_then(|value| retry_after(value, now)),
        ),
        Ok(reply) => {
            return Verdict::Failed {
                status: Some(reply.status),
                reason: status_reason(reply.status),
            };
        }
        Err(Failure::Build(reason)) => {
            return Verdict::Failed {
                status: None,
                reason: reason.clone(),
            };
        }
        Err(Failure::Transport(reason)) => (None, reason.clone(), None),
    };
    if let Some(asked) = asked.filter(|asked| *asked > policy.max_retry_after) {
        return Verdict::Failed {
            status,
            reason: format!(
                "{reason}; it asked to wait {}s, longer than {}s, so this notification was dropped",
                asked.as_secs(),
                policy.max_retry_after.as_secs()
            ),
        };
    }
    let Some(wait) = policy.waits.get(attempt.saturating_sub(1)) else {
        return Verdict::Failed {
            status,
            reason: format!("{reason} (gave up after {attempt} attempts)"),
        };
    };
    Verdict::Retry {
        wait: asked.map_or(*wait, |asked| asked.max(*wait)),
        status,
        reason,
    }
}

/// How long a push service should keep trying to reach an offline device.
pub(super) fn ttl(kind: Kind) -> Duration {
    Duration::from_secs(match kind {
        Kind::Needs | Kind::Failed | Kind::Ticket => 6 * 60 * 60,
        Kind::Finished | Kind::Resumed | Kind::Ended => 60 * 60,
        Kind::Checkpoint => 15 * 60,
        Kind::Test => 10 * 60,
    })
}

pub(super) fn urgency(kind: Kind) -> &'static str {
    match kind {
        Kind::Needs | Kind::Failed | Kind::Test => "high",
        _ => "normal",
    }
}

/// A push service keeps only the newest message per Topic for an offline
/// device. Status updates (landed, failed, ended, still running) collapse per
/// session: only the latest matters. Needs-you has NO topic: FCM keeps only
/// about four collapse keys per device, so per-session topics on needs-you
/// could silently drop requests for a phone that is offline while several
/// sessions wait. The service worker collapses on screen by session tag.
/// At most 32 characters of the URL-safe base64 alphabet (RFC 8030 §5.4).
pub(super) fn topic(kind: Kind, session: &str) -> Option<String> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use sha2::{Digest, Sha256};
    match kind {
        Kind::Finished | Kind::Failed | Kind::Resumed | Kind::Ended | Kind::Checkpoint
            if !session.is_empty() =>
        {
            let hash = Sha256::digest(session.as_bytes());
            Some(format!("s{}", URL_SAFE_NO_PAD.encode(&hash[..18])))
        }
        _ => None,
    }
}

/// One device's notification as JSON, at most [`MAX_PAYLOAD`] bytes: the
/// preview goes first, then the title and body are shortened.
pub(super) fn payload(event: &Notification, prefs: &Preferences, id: &str) -> Vec<u8> {
    let preview = prefs.preview.unwrap_or(true);
    let render = |title: &str, body: &str| {
        let mut message = json!({
            "title": title,
            "body": body,
            "sessionId": event.session,
            "kind": event.kind,
            "at": event.at,
            "id": id,
        });
        if event.kind == Kind::Ticket {
            // What tapping it opens, and its own place on the screen.
            message["proposalId"] = event.request.clone().into();
        }
        if prefs.sound == Some(false) {
            message["silent"] = true.into();
        }
        serde_json::to_vec(&message).expect("notification JSON")
    };
    let full = if preview && !event.detail.is_empty() {
        format!("{} — {}", event.body, event.detail)
    } else {
        event.body.clone()
    };
    let bytes = render(&event.title, &full);
    if bytes.len() <= MAX_PAYLOAD {
        return bytes;
    }
    let (mut title, mut body) = (event.title.clone(), event.body.clone());
    loop {
        let bytes = render(&title, &body);
        if bytes.len() <= MAX_PAYLOAD || (title.is_empty() && body.is_empty()) {
            return bytes;
        }
        // Halve whichever is longer, on a character boundary.
        let shorten = |text: &str| {
            let keep = text.chars().count() / 2;
            if keep == 0 {
                String::new()
            } else {
                format!(
                    "{}…",
                    text.chars()
                        .take(keep.saturating_sub(1))
                        .collect::<String>()
                )
            }
        };
        if title.len() >= body.len() {
            title = shorten(&title);
        } else {
            body = shorten(&body);
        }
    }
}

/// A subscription's delivery record, persisted with it.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct History {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_success: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_status: Option<u16>,
    /// Failures since the last success.
    #[serde(default)]
    pub failures: u32,
    /// Successful deliveries in total.
    #[serde(default)]
    pub delivered: u64,
}

impl History {
    pub fn success(&mut self, status: u16, at: &str) {
        self.last_success = Some(at.into());
        self.last_status = Some(status);
        self.failures = 0;
        self.delivered = self.delivered.saturating_add(1);
    }
    pub fn failure(&mut self, status: Option<u16>, reason: &str, at: &str) {
        self.last_failure = Some(at.into());
        self.last_status = status;
        self.last_error = Some(reason.into());
        self.failures = self.failures.saturating_add(1);
    }
    pub fn json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}
