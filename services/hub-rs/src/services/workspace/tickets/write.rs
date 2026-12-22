//! Changes to Jira: a comment, a move and a new ticket, as one typed
//! [`Write`].
//!
//! A write takes two steps that can be used apart: [`Service::prepare`]
//! checks it against Jira as it is now and builds the exact request without
//! sending anything, and [`Service::apply`] prepares and sends it, once.
//! Neither asks who is calling: the bus handlers do ([`owner`]), and so must
//! any other way in.
//!
//! A write is never sent twice by itself. Jira answering says what happened
//! ([`Outcome`]); no answer after the request may have left is
//! [`Outcome::Uncertain`], for the user to look into, never a retry.
use super::{
    Service, adf,
    forms::{self, Answers, Presence, Unfilled},
    jira::{self, Api, Jira, Transport},
    ledger::{self, Begin, Expect, Made},
};
use crate::Caller;
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{sync::Arc, time::Duration};

/// How long Jira has to answer a write.
const WRITE_TIMEOUT: Duration = Duration::from_secs(40);
/// Jira Cloud's limit on a comment or description, and Server's default.
const MAX_BODY: usize = 32_767;
/// Jira's limit on a title.
const MAX_TITLE: usize = 255;

/// One change to Jira, as a form or a proposal states it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub(crate) enum Write {
    Comment {
        key: String,
        /// Markdown.
        body: String,
    },
    Transition {
        key: String,
        /// A [`forms::Move`]'s id.
        transition_id: String,
        #[serde(default, skip_serializing_if = "Answers::is_empty")]
        fields: Answers,
    },
    Create {
        /// The project's key.
        project: String,
        /// The type's id or name.
        issue_type: String,
        title: String,
        /// Markdown.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        description: String,
        /// The parent ticket's key.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
        #[serde(default, skip_serializing_if = "Answers::is_empty")]
        fields: Answers,
    },
}

/// What came of a write.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "outcome",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum Outcome {
    /// Jira made the change.
    Done {
        /// The ticket it is on; the new one's key after a create.
        key: String,
        url: String,
        /// The new comment.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        comment_id: Option<String>,
        /// The status the ticket moved to.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<String>,
    },
    /// Nothing changed, and why.
    Rejected { message: String },
    /// Nothing was sent: Jira requires fields Workspacer has no control for.
    NeedsJira {
        message: String,
        fields: Vec<String>,
        /// Where to do it instead.
        url: String,
    },
    /// Nothing changed: Jira is limiting requests.
    RateLimited {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_after_seconds: Option<u64>,
    },
    /// No (readable) answer: the change may have been made.
    Uncertain { message: String, url: String },
}

/// A write checked against Jira, ready to send.
#[derive(Clone, Debug)]
pub(crate) struct Prepared {
    /// Under `/rest/api/<version>`.
    path: String,
    body: Value,
    effect: Effect,
    /// The ticket's page; the project's for a new ticket.
    url: String,
}

#[derive(Clone, Debug)]
enum Effect {
    Comment { key: String },
    Move { key: String, status: String },
    Create,
}

impl Prepared {
    /// How a watch would see this on the ticket before (or without) Jira's
    /// answer to it.
    fn expect(&self) -> Option<Expect> {
        match &self.effect {
            // As Jira gives it back, not as it was typed.
            Effect::Comment { .. } => Some(Expect::Comment {
                print: ledger::text_print(&adf::body(&self.body["body"])),
            }),
            Effect::Move { status, .. } => Some(Expect::Status {
                name: status.clone(),
            }),
            Effect::Create => None,
        }
    }
}

/// Refuses every caller but the server's owner on their own connection. A
/// session's token has operator scope, so scope alone would let an agent
/// write to Jira without the user.
pub(crate) fn owner(caller: &Caller, method: &str) -> Result<()> {
    if owns(caller) {
        return Ok(());
    }
    bail!("{method} requires the server owner");
}

/// Who decides a proposal through `method`: the owner, or a paired device the
/// owner lets do it. Everyone else is refused.
pub(super) fn decider(caller: &Caller, method: &str) -> Result<Decider> {
    if owns(caller) {
        return Ok(Decider::Computer);
    }
    let device = caller.ticket_decider.as_deref();
    match device {
        Some(name)
            if crate::auth::may_decide_tickets(method, device)
                && caller.scope == "operator"
                && !caller.federated
                && caller.plugin_id.is_empty() =>
        {
            Ok(Decider::Device { name: name.into() })
        }
        _ => bail!(
            "{method} requires the server owner, or a paired device allowed to approve ticket changes"
        ),
    }
}

/// Who decided a proposal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "by", rename_all = "camelCase")]
pub(crate) enum Decider {
    /// The server's owner, at their own connection.
    Computer,
    /// A paired device, by its name.
    Device { name: String },
}

pub(crate) fn owns(caller: &Caller) -> bool {
    caller.authenticated_host
        && caller.trusted
        && caller.scope == "operator"
        && !caller.federated
        && caller.plugin_id.is_empty()
}

/// The user in person: the owner, and not one of the hub's own services, which
/// may be running a job an agent proposed.
pub(crate) fn in_person(caller: &Caller) -> bool {
    owns(caller) && !caller.hub_service
}

pub(crate) fn hex(bytes: impl AsRef<[u8]>) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn rejected(message: impl Into<String>) -> Outcome {
    Outcome::Rejected {
        message: message.into(),
    }
}

/// A read before the write failed: nothing was sent.
fn unread(error: anyhow::Error) -> Outcome {
    match error.downcast_ref::<jira::Throttled>() {
        Some(throttled) => throttle(throttled),
        None => rejected(format!("{error:#}. Nothing was sent to Jira.")),
    }
}

fn throttle(throttled: &jira::Throttled) -> Outcome {
    Outcome::RateLimited {
        message: format!("{throttled}. Nothing was changed."),
        retry_after_seconds: throttled.0.map(|wait| wait.as_secs().max(1)),
    }
}

fn unfilled(unfilled: Unfilled, what: &str, url: &str) -> Outcome {
    match unfilled {
        Unfilled::Invalid(message) => rejected(message),
        Unfilled::Unsupported(fields) => Outcome::NeedsJira {
            message: format!(
                "Jira requires {} to {what}, which Workspacer cannot fill in. Do it in Jira.",
                fields.join(", ")
            ),
            fields,
            url: url.to_owned(),
        },
    }
}

fn long_text(text: &str, what: &str) -> Result<String> {
    let text = text.trim_end().trim_start_matches(['\n', '\r']).to_owned();
    if text.chars().count() > MAX_BODY {
        bail!("{what} is longer than Jira's {MAX_BODY} characters");
    }
    Ok(text)
}

impl Write {
    /// The write with its keys normalised, or what is wrong with it. Says
    /// nothing about whether Jira will take it.
    pub(crate) fn checked(self) -> Result<Self> {
        Ok(match self {
            Write::Comment { key, body } => {
                let body = long_text(&body, "the comment")?;
                if body.trim().is_empty() {
                    bail!("write a comment first");
                }
                Write::Comment {
                    key: jira::key(&key)?,
                    body,
                }
            }
            Write::Transition {
                key,
                transition_id,
                fields,
            } => {
                let transition_id = transition_id.trim().to_owned();
                if transition_id.is_empty()
                    || transition_id.len() > 20
                    || !transition_id.bytes().all(|b| b.is_ascii_digit())
                {
                    bail!("transitionId must be a number");
                }
                Write::Transition {
                    key: jira::key(&key)?,
                    transition_id,
                    fields,
                }
            }
            Write::Create {
                project,
                issue_type,
                title,
                description,
                parent,
                fields,
            } => {
                let title = title.trim().to_owned();
                if title.is_empty() {
                    bail!("write a title first");
                }
                if title.contains(['\n', '\r']) || title.chars().count() > MAX_TITLE {
                    bail!("the title must be one line of at most {MAX_TITLE} characters");
                }
                let issue_type = issue_type.trim().to_owned();
                if issue_type.is_empty() || issue_type.chars().count() > 100 {
                    bail!("issueType is required");
                }
                Write::Create {
                    project: jira::project(&project)?,
                    issue_type,
                    title,
                    description: long_text(&description, "the description")?,
                    parent: parent
                        .filter(|p| !p.trim().is_empty())
                        .map(|p| jira::key(&p))
                        .transpose()?,
                    fields,
                }
            }
        })
    }

    /// The same change always has the same print.
    fn print(&self) -> String {
        hex(serde_json::to_vec(self).unwrap_or_default())
    }

    /// Where the user can look at (or do) this in Jira.
    fn page(&self, site: &str) -> String {
        match self {
            Write::Comment { key, .. } | Write::Transition { key, .. } => {
                format!("{site}/browse/{key}")
            }
            Write::Create { project, .. } => format!("{site}/browse/{project}"),
        }
    }
}

impl Jira<'_> {
    async fn me(&self, api: Api, answers: &Answers) -> Result<Option<Value>, Outcome> {
        if !forms::names_me(answers) {
            return Ok(None);
        }
        let myself = self.rest("/myself", &[]).await.map_err(unread)?;
        Ok(forms::me(api, &myself))
    }

    /// `write` against Jira as it is now, reads only.
    async fn prepare(&self, write: &Write) -> Result<Prepared, Outcome> {
        let (api, site) = self.token().map_err(|error| rejected(error.to_string()))?;
        let url = write.page(site);
        match write {
            Write::Comment { key, body } => Ok(Prepared {
                path: format!("/issue/{key}/comment"),
                body: json!({"body": forms::document(api, body)}),
                effect: Effect::Comment { key: key.clone() },
                url,
            }),
            Write::Transition {
                key,
                transition_id,
                fields,
            } => {
                let moves = self.moves(key).await.map_err(unread)?;
                let Some(chosen) = moves.into_iter().find(|m| m.id == *transition_id) else {
                    return Err(rejected(format!(
                        "{key} can no longer make that move; refresh it and pick again. Nothing was sent to Jira."
                    )));
                };
                let me = self.me(api, fields).await?;
                let filled = forms::fill(api, &chosen.fields, fields, me.as_ref())
                    .map_err(|e| unfilled(e, &format!("move {key} to {}", chosen.status), &url))?;
                let mut body = json!({"transition": {"id": transition_id}});
                if !filled.is_empty() {
                    body["fields"] = Value::Object(filled);
                }
                Ok(Prepared {
                    path: format!("/issue/{key}/transitions"),
                    body,
                    effect: Effect::Move {
                        key: key.clone(),
                        status: chosen.status,
                    },
                    url,
                })
            }
            Write::Create {
                project,
                issue_type,
                title,
                description,
                parent,
                fields,
            } => {
                let form = self
                    .create_form(project, issue_type)
                    .await
                    .map_err(unread)?;
                let name = &form.issue_type.name;
                for (label, presence, given) in [
                    ("description", form.description, !description.is_empty()),
                    ("parent", form.parent, parent.is_some()),
                ] {
                    match presence {
                        Presence::Required if !given => {
                            return Err(rejected(format!(
                                "A {name} in {project} needs a {label}."
                            )));
                        }
                        Presence::Absent if given => {
                            return Err(rejected(format!(
                                "A {name} in {project} takes no {label}."
                            )));
                        }
                        _ => {}
                    }
                }
                let me = self.me(api, fields).await?;
                let mut filled = forms::fill(api, &form.fields, fields, me.as_ref())
                    .map_err(|e| unfilled(e, &format!("create a {name} in {project}"), &url))?;
                filled.insert("project".into(), json!({"key": project}));
                filled.insert("issuetype".into(), json!({"id": form.issue_type.id}));
                filled.insert("summary".into(), json!(title));
                if !description.is_empty() {
                    filled.insert("description".into(), forms::document(api, description));
                }
                if let Some(parent) = parent {
                    filled.insert("parent".into(), json!({"key": parent}));
                }
                Ok(Prepared {
                    path: "/issue".into(),
                    body: json!({"fields": filled}),
                    effect: Effect::Create,
                    url,
                })
            }
        }
    }

    /// Send a prepared write, once. `client` must not follow redirects (the
    /// ticket's text would go wherever one points).
    async fn send(&self, client: &reqwest::Client, prepared: &Prepared) -> Outcome {
        let Transport::Rest { site, api, auth } = self.transport else {
            return rejected(jira::NEEDS_TOKEN);
        };
        let uncertain = |why: &str| Outcome::Uncertain {
            message: format!(
                "{why}. {} Check Jira before trying again.",
                match prepared.effect {
                    Effect::Comment { .. } => "The comment may have been posted.",
                    Effect::Move { .. } => "The ticket may have moved.",
                    Effect::Create => "The ticket may have been created.",
                }
            ),
            url: prepared.url.clone(),
        };
        let request = client
            .post(format!(
                "{site}/rest/api/{}{}",
                api.version(),
                prepared.path
            ))
            .header("Authorization", auth)
            .header("Accept", "application/json")
            .timeout(WRITE_TIMEOUT)
            .json(&prepared.body);
        let answer = match jira::answer(request).await {
            Ok(answer) => answer,
            Err(error) => {
                // Only a failure to connect proves nothing left.
                let unsent = error
                    .downcast_ref::<reqwest::Error>()
                    .is_some_and(|e| e.is_connect() || e.is_builder());
                return if unsent {
                    rejected("Could not reach Jira; nothing was sent.")
                } else {
                    uncertain("Jira did not answer")
                };
            }
        };
        let status = answer.status;
        let message = || jira::error_message(&answer.body);
        match status.as_u16() {
            200..=299 => {}
            300..=399 => {
                return rejected(format!(
                    "Jira redirected the request ({status}); check tickets.jira.site. Nothing was changed."
                ));
            }
            401 => return rejected(jira::BAD_TOKEN),
            // The server gave up waiting, or a proxy did.
            408 => return uncertain(&format!("Jira returned {status}")),
            429 => return throttle(&jira::Throttled(answer.retry_after)),
            400..=499 => return rejected(format!("Jira refused it ({status}): {}", message())),
            _ => return uncertain(&format!("Jira returned {status}")),
        }
        let made: Value = serde_json::from_str(&answer.body).unwrap_or(Value::Null);
        match &prepared.effect {
            Effect::Comment { key } => Outcome::Done {
                key: key.clone(),
                url: prepared.url.clone(),
                comment_id: match &made["id"] {
                    Value::Number(n) => Some(n.to_string()),
                    id => id.as_str().map(str::to_owned),
                },
                status: None,
            },
            Effect::Move { key, status } => Outcome::Done {
                key: key.clone(),
                url: prepared.url.clone(),
                comment_id: None,
                status: Some(status.clone()),
            },
            Effect::Create => match made["key"].as_str().map(jira::key) {
                Some(Ok(key)) => Outcome::Done {
                    url: format!("{site}/browse/{key}"),
                    key,
                    comment_id: None,
                    status: None,
                },
                _ => uncertain("Jira accepted the ticket but did not say which one it is"),
            },
        }
    }
}

impl Service {
    /// Check `write` with Jira and build its request, sending nothing: what
    /// a proposal needs before it is shown, and a submit before it is sent.
    pub(crate) async fn prepare(&self, write: &Write) -> Result<Prepared, Outcome> {
        let (settings, transport) = self.current().await.map_err(unread)?;
        self.jira(&settings, &transport).prepare(write).await
    }

    /// Make `write`, once. `request` names this submit: the same one asked
    /// for again answers with what came of it instead of sending it again.
    ///
    /// The caller must already be known to be the owner (or to hold their
    /// approval). The work outlives this future: a caller that hangs up
    /// neither cuts a write short nor loses its record.
    pub(crate) async fn apply(self: &Arc<Self>, request: &str, write: Write) -> Result<Outcome> {
        self.apply_shown(request, write, None).await
    }

    /// [`Self::apply`] for a move that was shown as leading `to` a status:
    /// a workflow that has changed since is not followed somewhere else.
    pub(super) async fn apply_shown(
        self: &Arc<Self>,
        request: &str,
        write: Write,
        to: Option<String>,
    ) -> Result<Outcome> {
        let request = request.trim().to_owned();
        if !(8..=100).contains(&request.len())
            || !request
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
        {
            bail!("requestId must be 8-100 letters, digits, `-`, `_`, `.` or `:`");
        }
        let write = write.checked()?;
        let print = write.print();
        let site = self.settings().site.unwrap_or_default();
        let unknown = |message: &str| Outcome::Uncertain {
            message: message.into(),
            url: write.page(&site),
        };
        match self.ledger.begin(&request, &print) {
            Begin::New => {}
            Begin::Sent(Some(outcome)) => return Ok(*outcome),
            Begin::Sent(None) => {
                return Ok(unknown(
                    "Workspacer stopped before Jira answered, so this may have been done. Check Jira before trying again.",
                ));
            }
            Begin::Running => {
                return Ok(unknown(
                    "This is still being sent. Check Jira before trying again.",
                ));
            }
            Begin::Twin => return Ok(rejected("The same change is already being sent.")),
            Begin::Reused => bail!("requestId was used for a different change"),
        }
        let service = self.clone();
        tokio::spawn(async move {
            // Ends the submit however the work does.
            let running = Running {
                service: &service,
                request: &request,
                outcome: None,
            };
            service.run(running, &print, &write, to.as_deref()).await
        })
        .await
        .map_err(|_| anyhow!("the hub failed while changing Jira; check Jira before trying again"))
    }

    async fn run(
        &self,
        mut running: Running<'_>,
        print: &str,
        write: &Write,
        to: Option<&str>,
    ) -> Outcome {
        let outcome = match self.current().await {
            Err(error) => unread(error),
            Ok((settings, transport)) => {
                let jira = self.jira(&settings, &transport);
                match jira.prepare(write).await {
                    Err(outcome) => outcome,
                    Ok(Prepared {
                        effect: Effect::Move { key, status },
                        ..
                    }) if to.is_some_and(|to| to != status) => rejected(format!(
                        "That move now takes {key} to {status}. Nothing was sent to Jira."
                    )),
                    Ok(prepared) => {
                        self.ledger.sending(running.request, print);
                        let at = chrono::Utc::now().timestamp_millis();
                        let expect = prepared.expect();
                        if let Some(expect) = &expect {
                            self.ledger.expect(&prepared.url, at, expect.clone());
                        }
                        let outcome = jira.send(&self.writer, &prepared).await;
                        self.record(&outcome, &prepared.effect, at);
                        // Still expected without an answer, or without the
                        // new comment's id.
                        let known = match &outcome {
                            Outcome::Uncertain { .. } => false,
                            Outcome::Done { comment_id, .. } => {
                                comment_id.is_some()
                                    || !matches!(prepared.effect, Effect::Comment { .. })
                            }
                            _ => true,
                        };
                        if let Some(expect) = &expect
                            && known
                        {
                            self.ledger.answered(&prepared.url, at, expect);
                        }
                        outcome
                    }
                }
            }
        };
        running.outcome = Some(outcome.clone());
        outcome
    }

    fn record(&self, outcome: &Outcome, effect: &Effect, at: i64) {
        let Outcome::Done {
            url, comment_id, ..
        } = outcome
        else {
            return;
        };
        let made = match effect {
            Effect::Comment { .. } => match comment_id {
                Some(id) => Made::Comment { id: id.clone() },
                None => return,
            },
            Effect::Move { status, .. } => Made::Status {
                name: status.clone(),
            },
            Effect::Create => Made::Created,
        };
        self.ledger.record(url.clone(), at, made);
    }
}

struct Running<'a> {
    service: &'a Service,
    request: &'a str,
    outcome: Option<Outcome>,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        // No outcome: the work panicked, perhaps after sending.
        let outcome = self.outcome.take().unwrap_or(Outcome::Uncertain {
            message: "The hub failed while changing Jira. Check Jira before trying again.".into(),
            url: String::new(),
        });
        self.service.ledger.finish(self.request, &outcome);
    }
}

/// The write client: no redirects, and no kept connections (one the server
/// has already closed would turn a write that never left into an uncertain
/// one).
pub(super) fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .pool_max_idle_per_host(0)
        .user_agent("workspacer")
        .build()
        .expect("reqwest client with static settings")
}
