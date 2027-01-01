//! Turns `sessions.snapshot` rows into notifications. Owned by the push
//! manager behind a mutex; every method is pure in-memory work (no I/O), so a
//! delivery task may consult it before a retry.
use super::{Kind, Notification};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::OnceLock;
use workspacer_kernel::turn::{TurnEnd, TurnOutcome};

#[derive(Default)]
struct State {
    ambient: String,
    /// When the current run started: the first working or blocked row after
    /// an idle (or unseen) one. A blocked spell inside a run does not restart it.
    since: Option<i64>,
    checkpoints: usize,
    seen: i64,
    /// The request the session is blocked on, while it is blocked.
    request: Option<String>,
    /// Bumped for every notification this session produces, so a delivery
    /// retry can tell that a newer event has replaced the one it carries.
    generation: u64,
    /// When the hub last carried it on at a usage limit's reset.
    continued: Option<i64>,
}

#[derive(Default)]
pub(super) struct Watcher {
    states: BTreeMap<String, State>,
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}
/// Its row says it works, and its browser holds a page (`browserAsk`).
const WAITING_SITE: &str = "waiting_site";
fn blocked(s: &str) -> bool {
    matches!(s, "waiting_approval" | "waiting_input" | WAITING_SITE)
}
fn working(s: &str) -> bool {
    matches!(s, "thinking" | "streaming" | "background")
}
fn active(s: &str) -> bool {
    working(s) || blocked(s)
}

/// Bidi controls and other invisible format characters, which can reorder or
/// hide what a lock screen shows (a label that reads one way and is another).
fn format_char(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{17B4}' | '\u{17B5}'
        | '\u{180B}'..='\u{180F}'
        | '\u{200B}'..='\u{200F}'
        | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{206F}'
        | '\u{3164}' | '\u{FE00}'..='\u{FE0E}' | '\u{FEFF}' | '\u{FFA0}'
        | '\u{FFF0}'..='\u{FFFB}'
        | '\u{E0000}'..='\u{E007F}')
}

/// Text a lock screen can show as-is: control characters become spaces and
/// bidi/format characters are dropped. Variation selector 16 (emoji
/// presentation) is kept.
pub(super) fn inert(text: &str) -> String {
    text.chars()
        .filter(|c| !format_char(*c))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

pub(super) fn clip(text: &str) -> String {
    clip_to(text, 140)
}

pub(super) fn clip_to(text: &str, limit: usize) -> String {
    let text = inert(text).split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= limit {
        text
    } else {
        format!(
            "{}…",
            text.chars()
                .take(limit.saturating_sub(1))
                .collect::<String>()
                .trim_end()
        )
    }
}

/// Mask what looks like a credential in preview text. Format characters are
/// stripped first (see [`inert`]), then the shared token redaction (known
/// prefixes, PEM keys) runs; the rules below catch the
/// shapes an approval preview most often carries: assignments, JSON keys,
/// auth headers, URL passwords and the secret-taking flags of common tools.
pub(super) fn redact(text: &str) -> String {
    static RULES: OnceLock<Vec<(regex::Regex, &'static str)>> = OnceLock::new();
    let rules = RULES.get_or_init(|| {
        let name = r"(?:[A-Za-z0-9_.-]*(?:secret|token|passw(?:or)?d|passphrase|credential|private[_-]?key|access[_-]?key)[A-Za-z0-9_.-]*|[A-Za-z0-9_.-]*[_-](?:key|pass|pwd|auth)|api[_-]?key|apikey|auth|pass|pwd)";
        [
            // scheme://user:password@host
            (r"(?i)\b([a-z][a-z0-9+.-]*://[^\s:/@]+:)[^\s@/]+@", "${1}[redacted]@"),
            // Authorization: Bearer x / Basic x, and a bare `Bearer x`.
            (
                r"(?i)\b((?:proxy-)?authorization\s*:\s*)(?:[A-Za-z]+\s+)?[^\s,;]+",
                "${1}[redacted]",
            ),
            (r"(?i)\b(bearer\s+)[A-Za-z0-9._~+/=-]+", "${1}[redacted]"),
            // Cookie: session=x; theme=y and Set-Cookie: id=x; Path=/
            (
                r#"(?i)\b((?:set-)?cookie\s*:\s*)[^;'"\s]+(?:;\s*[^;'"\s]+)*"#,
                "${1}[redacted]",
            ),
            // Hyphenated headers: X-API-Key: abc, X-Auth-Token: abc.
            (
                r"(?i)\b((?:[A-Za-z0-9]+-)+(?:key|token|secret|auth|password|pass)\s*:\s*)[^\s,;]+",
                "${1}[redacted]",
            ),
            // curl -u user:pass / --user user:pass / -su user:pass
            (
                r#"(?i)((?:^|\s)(?:-[A-Za-z]*u|--user)\s*["']?[^\s:"']+:)[^\s"']+"#,
                "${1}[redacted]",
            ),
            // --password x, --token=x, --api-key x, --client-secret x,
            // --passphrase x, --cookie x
            (
                r"(?i)((?:^|\s)--?[A-Za-z0-9-]*(?:password|passwd|passphrase|token|secret|api-?key|access-key|pass|cookie)(?:\s+|=))[^\s-][^\s]*",
                "${1}[redacted]",
            ),
            // mysql -psecret (attached; a bare -p prompts)
            (
                r"(?i)(\b(?:mysql|mysqldump|mysqladmin|mariadb|mariadb-dump|mysqlimport)\b[^\n|;&]*?\s-p)[^\s]+",
                "${1}[redacted]",
            ),
            // sshpass -p secret
            (
                r"(?i)(\bsshpass\b[^\n|;&]*?\s-p\s*)[^\s]+",
                "${1}[redacted]",
            ),
            // docker login -u bob -p secret (podman, nerdctl alike)
            (
                r"(?i)(\b(?:docker|podman|nerdctl)\b[^\n|;&]*?\blogin\b[^\n|;&]*?\s-p\s*)[^\s]+",
                "${1}[redacted]",
            ),
            // redis-cli -a secret
            (
                r"(?i)(\bredis-cli\b[^\n|;&]*?\s-a\s*)[^\s]+",
                "${1}[redacted]",
            ),
            // htpasswd -b[cBm…] [-C cost] file user secret
            (
                r"(?i)(\bhtpasswd\b(?:\s+-[A-Za-z]+(?:\s+\d+)?)*?\s+-[A-Za-z]*b[A-Za-z]*(?:\s+-[A-Za-z]+(?:\s+\d+)?)*\s+[^\s-]\S*\s+[^\s-]\S*\s+)[^\s]+",
                "${1}[redacted]",
            ),
        ]
        .into_iter()
        .map(|(pattern, with)| (regex::Regex::new(pattern).unwrap(), with))
        .chain([
            // NAME=value, NAME: value, "name":"value", 'name' = 'value',
            // "name" => "value"
            (
                regex::Regex::new(&format!(
                    r#"(?i)(["']?\b{name}\b["']?\s*(?:=>|[=:])\s*["']?)[^\s"',;&}}\[\]]+"#
                ))
                .unwrap(),
                "${1}[redacted]",
            ),
            // snake_case names followed by a space-separated value:
            // `aws configure set aws_secret_access_key XYZ`.
            (
                regex::Regex::new(
                    r"(?i)(\b(?:[A-Za-z0-9]+_[A-Za-z0-9_]*(?:secret|token|password|passwd|key|pass)[A-Za-z0-9_]*|(?:secret|token|password)_[A-Za-z0-9_]+)\s+)[^\s=:\[]+",
                )
                .unwrap(),
                "${1}[redacted]",
            ),
        ])
        .collect()
    });
    // Inert first: a zero-width or bidi character inside a name
    // (`PASS\u{200B}WORD=x`) would hide it from every rule, and `clip`
    // strips it afterwards, leaving the secret readable.
    let mut text = crate::services::sessions::live_controls::summary::redact(&inert(text));
    for (rule, with) in rules {
        text = rule.replace_all(&text, *with).into_owned();
    }
    text
}

fn duration(ms: i64) -> String {
    if ms < 60_000 {
        format!("{}s", (ms + 500) / 1000)
    } else if ms < 3_600_000 {
        format!("{}m", (ms + 30_000) / 60_000)
    } else {
        let hours = ms / 3_600_000;
        let minutes = ((ms % 3_600_000) + 30_000) / 60_000;
        if minutes == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h{minutes}m")
        }
    }
}

fn digest(value: &Value) -> String {
    let hash = Sha256::digest(serde_json::to_vec(value).unwrap_or_default());
    hash.iter().take(12).map(|b| format!("{b:02x}")).collect()
}

/// The questions of a `waiting_input` row: an array now, `{questions: [...]}`
/// from older hubs and peers.
fn questions(s: &Value) -> &[Value] {
    let pending = &s["pendingQuestions"];
    pending
        .as_array()
        .or_else(|| pending["questions"].as_array())
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// What the session is blocked on, as a key that changes when the request
/// does and not when the same request is republished: the provider's request
/// id when there is one, else a digest of the request itself.
fn request_key(s: &Value, ambient: &str) -> String {
    let id = [
        text(s, "pendingRequestId"),
        text(&s["pendingApproval"], "requestId"),
    ]
    .into_iter()
    .find(|id| !id.is_empty());
    if ambient == WAITING_SITE {
        return format!("site:{}", text(&s["browserAsk"], "id"));
    }
    if let Some(id) = id {
        return format!("id:{id}");
    }
    if ambient == "waiting_approval" {
        let tool = &s["pendingApproval"];
        format!(
            "approval:{}",
            digest(&serde_json::json!({"toolName":tool["toolName"],"toolInput":tool["toolInput"]}))
        )
    } else {
        format!("question:{}", digest(&Value::Array(questions(s).to_vec())))
    }
}

/// A turn that did not finish, as title, body and detail; `None` when it did,
/// or when somebody stopped it.
fn unfinished(name: &str, turn: Option<&TurnEnd>, ran: i64) -> Option<(String, String, String)> {
    let turn = turn?;
    let said = match turn.outcome {
        TurnOutcome::Finished | TurnOutcome::Stopped => return None,
        TurnOutcome::Limit => "hit a usage limit",
        TurnOutcome::SignIn => "needs a sign-in",
        TurnOutcome::Failed => "failed",
        TurnOutcome::Interrupted => "was cut off",
        TurnOutcome::Blocked => "was blocked",
    };
    let why = turn.reason.as_deref().unwrap_or_default();
    Some((
        format!("{name} {said}"),
        format!("After {}", duration(ran)),
        clip(&redact(why)),
    ))
}

impl Watcher {
    /// The request `session` is blocked on, if it still is.
    pub fn blocked_on(&self, session: &str) -> Option<&str> {
        self.states.get(session)?.request.as_deref()
    }

    /// How many notifications `session` has produced; see [`State::generation`].
    pub fn generation(&self, session: &str) -> Option<u64> {
        self.states.get(session).map(|state| state.generation)
    }

    /// Feed every row of a `sessions.snapshots` reply (an array, or the fleet
    /// view's `{rows}`), e.g. after the event stream lagged.
    pub fn resync(&mut self, reply: &Value, now: i64) -> Vec<Notification> {
        reply
            .as_array()
            .or_else(|| reply["rows"].as_array())
            .into_iter()
            .flatten()
            .flat_map(|row| self.snapshot(row, now))
            .collect()
    }

    pub fn snapshot(&mut self, s: &Value, now: i64) -> Vec<Notification> {
        let id = text(s, "sessionId");
        if id.is_empty() || id.len() > 256 || !s.is_object() {
            return vec![];
        }
        let name = [
            text(s, "label"),
            text(s, "cwd")
                .trim_end_matches(['/', '\\'])
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(""),
            text(s, "liveCwd")
                .trim_end_matches(['/', '\\'])
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(""),
        ]
        .into_iter()
        .map(|name| clip_to(name, 60))
        .find(|name| !name.is_empty())
        .unwrap_or_else(|| "Worker".into());
        if crate::services::sessions::row::SessionRow::new(s).status_ended() {
            let turn = TurnEnd::read(&s["lastTurn"]);
            return match self.states.remove(id) {
                // Its process died under a turn, or the turn's error ended it.
                Some(previous)
                    if active(&previous.ambient)
                        && turn.as_ref().is_some_and(|turn| turn.outcome.fell_short()) =>
                {
                    let ran = previous.since.map_or(0, |since| (now - since).max(0));
                    let (title, body, detail) =
                        unfinished(&name, turn.as_ref(), ran).unwrap_or_default();
                    vec![Notification {
                        kind: Kind::Failed,
                        title,
                        body,
                        detail,
                        session: id.into(),
                        ran_for: ran,
                        at: now,
                        request: String::new(),
                        generation: previous.generation + 1,
                    }]
                }
                Some(previous) => vec![Notification {
                    kind: Kind::Ended,
                    title: name,
                    body: "Session ended".into(),
                    detail: String::new(),
                    session: id.into(),
                    ran_for: 0,
                    at: now,
                    request: String::new(),
                    generation: previous.generation + 1,
                }],
                None => vec![],
            };
        }
        // A sparse row (a peer's partial update, a metadata change) says
        // nothing about whether the agent is working: it changes nothing.
        let Some(ambient) = s["ambientState"].as_str() else {
            return vec![];
        };
        // The turn stands still until the user allows a site.
        let ambient = if working(ambient) && s["browserAsk"].is_object() {
            WAITING_SITE
        } else {
            ambient
        };
        let mut previous = self.states.remove(id).unwrap_or_default();
        let prior = std::mem::replace(&mut previous.ambient, ambient.into());
        let prior_since = previous.since;
        if active(ambient) && (!active(&prior) || previous.since.is_none()) {
            previous.since = Some(now);
            previous.checkpoints = 0;
        }
        previous.seen = now;
        let mut events = vec![];
        if working(ambient)
            && let Some(since) = previous.since
        {
            let elapsed = (now - since).max(0);
            for (index, mark) in [600_000, 1_800_000]
                .iter()
                .enumerate()
                .skip(previous.checkpoints)
            {
                if elapsed < *mark {
                    break;
                }
                previous.checkpoints = index + 1;
                events.push(Notification {
                    kind: Kind::Checkpoint,
                    title: format!("{name} still in flight"),
                    body: format!("{} so far", duration(elapsed)),
                    detail: String::new(),
                    session: id.into(),
                    ran_for: elapsed,
                    at: now,
                    request: String::new(),
                    generation: 0,
                });
            }
        }
        let request = blocked(ambient).then(|| request_key(s, ambient));
        if let Some(key) = request
            .as_ref()
            .filter(|key| !blocked(&prior) || previous.request.as_deref() != Some(key.as_str()))
        {
            let (body, detail) = if ambient == WAITING_SITE {
                let site = text(&s["browserAsk"], "site");
                ("Allow a site in its browser?".to_owned(), site.to_owned())
            } else if ambient == "waiting_approval" {
                let tool = &s["pendingApproval"];
                let input = &tool["toolInput"];
                let detail = [
                    "command",
                    "file_path",
                    "path",
                    "pattern",
                    "url",
                    "description",
                ]
                .iter()
                .map(|key| text(input, key))
                .find(|value| !value.is_empty())
                .unwrap_or("");
                (
                    "Approve a tool use".to_owned(),
                    format!("{} {detail}", text(tool, "toolName")),
                )
            } else {
                let asked = questions(s);
                let first = asked
                    .first()
                    .map(|q| {
                        [text(q, "question"), text(q, "header")]
                            .into_iter()
                            .find(|t| !t.trim().is_empty())
                            .unwrap_or("")
                    })
                    .unwrap_or("");
                let more = asked.len().saturating_sub(1);
                let first = clip(first);
                let detail = if more > 0 {
                    format!("{first} +{more} more")
                } else {
                    first
                };
                let server = clip_to(text(s, "elicitationServer"), 60);
                let body = if text(s, "pendingQuestionSource") == "elicitation" {
                    if server.is_empty() {
                        "An MCP server asks for input".to_owned()
                    } else {
                        format!("{server} asks for input")
                    }
                } else {
                    "Answer a question".to_owned()
                };
                (body, detail)
            };
            events.push(Notification {
                kind: Kind::Needs,
                title: format!("{name} needs you"),
                body,
                detail: clip(&redact(&detail)),
                session: id.into(),
                ran_for: 0,
                at: now,
                request: key.clone(),
                generation: 0,
            });
        } else if ambient == "idle"
            && active(&prior)
            && let Some(since) = prior_since
        {
            let elapsed = (now - since).max(0);
            let turn = TurnEnd::read(&s["lastTurn"]);
            let (kind, words) = match turn.as_ref().map(|turn| turn.outcome) {
                // Whoever stopped it knows.
                Some(TurnOutcome::Stopped) => (Kind::Finished, None),
                _ if crate::services::sessions::session_seen::quiet(s) => (Kind::Finished, None),
                None | Some(TurnOutcome::Finished) => {
                    let said = s["conversation"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .rev()
                        .find(|row| {
                            row["role"] == "assistant" && !text(row, "content").trim().is_empty()
                        })
                        .map(|row| clip(&redact(text(row, "content"))))
                        .unwrap_or_default();
                    let ran = format!("Ran for {}", duration(elapsed));
                    (Kind::Finished, Some((format!("{name} landed"), ran, said)))
                }
                Some(_) => (Kind::Failed, unfinished(&name, turn.as_ref(), elapsed)),
            };
            if let Some((title, body, detail)) = words {
                events.push(Notification {
                    kind,
                    title,
                    body,
                    detail,
                    session: id.into(),
                    ran_for: elapsed,
                    at: now,
                    request: String::new(),
                    generation: 0,
                });
            }
        }
        // A row that began this watch may carry an old one.
        const FRESH_MS: i64 = 2 * 60_000;
        if let Some(at) = s["continuedAt"].as_i64()
            && previous.continued != Some(at)
        {
            previous.continued = Some(at);
            if now - at < FRESH_MS {
                events.push(Notification {
                    kind: Kind::Resumed,
                    title: format!("{name} goes on"),
                    body: "Its usage limit reset".into(),
                    detail: String::new(),
                    session: id.into(),
                    ran_for: 0,
                    at: now,
                    request: String::new(),
                    generation: 0,
                });
            }
        }
        if !active(ambient) {
            previous.since = None;
            previous.checkpoints = 0;
        }
        previous.request = request;
        for event in &mut events {
            previous.generation += 1;
            event.generation = previous.generation;
        }
        if self.states.len() >= 10_000
            && let Some(oldest) = self
                .states
                .iter()
                .min_by_key(|(_, state)| state.seen)
                .map(|(id, _)| id.clone())
        {
            self.states.remove(&oldest);
        }
        self.states.insert(id.into(), previous);
        events
    }
}
