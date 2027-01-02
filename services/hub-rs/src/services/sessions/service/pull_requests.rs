//! Linking a session to a pull request: `sessions.linkPullRequest {sessionId, url, source?}`,
//! `sessions.unlinkPullRequest {sessionId}` and `sessions.pullRequest {sessionId}`. A change republishes
//! the session's snapshot, whose `pullRequest` field carries the link.
use super::Sessions;
use super::handlers::{Target, session};
use crate::runtime::params::lenient;
use crate::services::platform::paths;
use crate::services::sessions::chat_items;
use crate::services::sessions::roster;
use crate::services::sessions::row::SessionRow;
use crate::services::sessions::session_references::Kind as ReferenceKind;
use crate::services::workspace::pull_requests::{
    Service as PullRequests,
    create::Ticket,
    links::{Link, Source},
    model::PullRequest,
    remote::{Kind, PrRef, parse_pull_request},
};
use anyhow::{Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};
use workspacer_kernel::SessionId;

/// `sessions.linkPullRequest { sessionId, url, source?, provider? }`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct LinkPullRequest {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    url: Option<String>,
    #[serde(deserialize_with = "lenient")]
    source: Option<String>,
    #[serde(deserialize_with = "lenient")]
    provider: Option<String>,
}

/// A link that was made.
pub(super) struct Linked {
    session: String,
    pr: PrRef,
    /// As its provider has it, if that answered now or earlier.
    pub(super) title: Option<String>,
    source: Source,
}

/// The title in a link as clients read it.
fn title_in(wire: &Option<Value>) -> Option<String> {
    wire.as_ref()?["title"].as_str().map(str::to_owned)
}

impl LinkPullRequest {
    pub(super) fn new(session: &str, url: &str, source: Source) -> Self {
        Self {
            session_id: Some(SessionId::new(session)),
            url: Some(url.to_owned()),
            source: Some(
                match source {
                    Source::User => "user",
                    Source::Branch => "branch",
                    Source::Agent => "agent",
                }
                .to_owned(),
            ),
            provider: None,
        }
    }
}

impl Sessions {
    /// The pull request service and the local session a method names: a
    /// remote session's link is kept on its owning hub.
    fn pull_request_session(
        &self,
        id: &Option<SessionId>,
    ) -> Result<(
        &Arc<crate::services::workspace::pull_requests::Service>,
        String,
    )> {
        let service = self
            .pull_requests
            .as_ref()
            .ok_or_else(|| anyhow!("pull requests are not available on this hub"))?;
        let id = session(id)?.to_owned();
        if self.is_remote(&id) {
            bail!("link a remote session's pull request on its owning hub");
        }
        Ok((service, id))
    }

    /// The provider the settings of `session`'s project name.
    fn project_provider(&self, service: &PullRequests, session: &str) -> Option<Kind> {
        let cwd = {
            let rows = self.rows.read().unwrap();
            SessionRow::new(rows.get(session)?).cwd()?.to_owned()
        };
        service.project_git(Path::new(&cwd)).provider
    }

    /// `sessions.pullRequest`.
    pub(super) async fn pull_request_link(self: Arc<Self>, params: Target) -> Result<Value> {
        let (service, id) = self.pull_request_session(&params.session_id)?;
        let existing = service.links.get(&id);
        Ok(json!({
            "pullRequest": existing.as_ref().and_then(Link::wire),
            "unlinked": existing.as_ref().is_some_and(|l| l.url.is_none()),
        }))
    }

    /// `sessions.unlinkPullRequest`.
    pub(super) async fn unlink_pull_request(self: Arc<Self>, params: Target) -> Result<Value> {
        let (service, id) = self.pull_request_session(&params.session_id)?;
        let mut unlinked = Link::unlinked();
        unlinked.role = service.links.get(&id).map(|l| l.role).unwrap_or_default();
        service.links.set(&id, unlinked)?;
        self.pull_request_changed(&id).await;
        Ok(json!({"ok": true}))
    }

    /// The checks every link makes: a local, known session, and a link an
    /// agent asks for never replaces one the user chose. `Err(refusal)` is
    /// the `{ok: false, …}` answer.
    async fn admit_link(
        &self,
        id: &Option<SessionId>,
        source: Source,
        url: &str,
    ) -> Result<std::result::Result<(Arc<PullRequests>, String, Option<Link>), Value>> {
        let (service, id) = self.pull_request_session(id)?;
        let service = service.clone();
        if !self.known(&id).await? {
            bail!("unknown session");
        }
        let existing = service.links.get(&id);
        // The agent may link or move a link, but never undo a person's choice.
        if source != Source::User
            && let Some(existing) = &existing
            && existing.source == Source::User
            && existing.url.as_deref() != Some(url)
            // One that was merged or closed is behind them both.
            && !existing.ended()
        {
            return Ok(Err(json!({
                "ok": false,
                "error": "the user chose this session's pull request; ask them to change it",
                "pullRequest": existing.wire(),
            })));
        }
        Ok(Ok((service, id, existing)))
    }

    /// Store `link` for `id`, carrying over what was already known about
    /// the same pull request, and republish the session.
    async fn store_link(
        &self,
        service: &PullRequests,
        id: &str,
        mut link: Link,
        existing: Option<Link>,
    ) -> Result<Option<Value>> {
        if let Some(existing) = &existing
            && (existing.url.is_none() || existing.url == link.url)
        {
            // A session started to review stays a reviewer.
            link.role = existing.role;
        }
        if let Some(existing) = existing
            && existing.url == link.url
        {
            link.seen = existing.seen;
            link.told = existing.told;
            link.during_session = existing.during_session;
            link.unresolved = existing.unresolved;
            // Already read once: what the agent has not been told is news.
            link.checked_at = existing.checked_at;
            // Merged since it was last read, or still open.
            link.merged = existing.merged;
            let read = std::mem::replace(&mut link.pull_request, existing.pull_request);
            if let Some(read) = read {
                link.read(&read);
            }
        }
        let wire = link.wire();
        service.links.set(id, link)?;
        self.pull_request_changed(id).await;
        Ok(wire)
    }

    /// `sessions.linkPullRequest`.
    pub(super) async fn link_pull_request(
        self: Arc<Self>,
        params: LinkPullRequest,
    ) -> Result<Value> {
        let (reply, linked) = self.link_named(&params).await?;
        if let Some(linked) = linked {
            let by = chat_items::by(linked.source == Source::Agent);
            let title = linked.title.as_deref();
            self.chat_items.put(
                &linked.session,
                chat_items::pull_request(&linked.pr, title, "attached", by),
            );
        }
        Ok(reply)
    }

    /// The link `params` ask for, without a word in the chat. `None` with the
    /// answer: it was refused.
    pub(super) async fn link_named(
        &self,
        params: &LinkPullRequest,
    ) -> Result<(Value, Option<Linked>)> {
        let source = match params.source.as_deref() {
            None => Source::User,
            Some(wire) => match Source::from_wire(wire) {
                Some(source @ (Source::User | Source::Agent)) => source,
                _ => bail!("source must be 'user' or 'agent'"),
            },
        };
        let (service, _) = self.pull_request_session(&params.session_id)?;
        // A GitHub Enterprise URL is only recognised with its provider; the
        // session's project says it when the caller does not.
        let hint = params
            .provider
            .as_deref()
            .and_then(Kind::from_id)
            .or_else(|| self.project_provider(service, session(&params.session_id).ok()?));
        let url = params
            .url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .ok_or_else(|| anyhow!("url is required"))?;
        let pr = service.parse(url, hint)?;
        let (service, id, existing) = match self
            .admit_link(&params.session_id, source, &pr.url())
            .await?
        {
            Ok(admitted) => admitted,
            Err(refusal) => return Ok((refusal, None)),
        };
        // Linking works offline; details fill in once the provider answers.
        let (details, warning) = match service.pull_request(&pr).await {
            Ok(details) => (Some(details), None),
            Err(error) => (None, Some(error.to_string())),
        };
        let created = details.as_ref().and_then(|pr| pr.created_at.clone());
        let mut link = Link::new(pr.url(), source, details);
        if source == Source::Agent {
            link.expect_news(created.as_deref(), self.began(&id));
        }
        let wire = self.store_link(&service, &id, link, existing).await?;
        let linked = Linked {
            session: id,
            pr,
            title: title_in(&wire),
            source,
        };
        let reply = json!({"ok": true, "pullRequest": wire, "warning": warning});
        Ok((reply, Some(linked)))
    }

    /// Link `session` to the pull request `pr.create` just opened (or found
    /// open for the branch), with `sessions.linkPullRequest`'s checks: an
    /// unknown or remote session is refused, and an agent's link never
    /// replaces one the user chose. The details are already known. The chat
    /// says that it was made (`opened`) even when its link is refused, and that
    /// one is attached only when it is.
    pub(crate) async fn link_opened_pull_request(
        &self,
        session: String,
        pull_request: PullRequest,
        source: Source,
        opened: bool,
    ) -> Result<Value> {
        let id = Some(SessionId::new(session.as_str()));
        // An error: a session that is not known here.
        let admitted = self.admit_link(&id, source, &pull_request.url).await?;
        let pr = parse_pull_request(&pull_request.url, Some(pull_request.provider));
        let item = pr.map(|pr| {
            let action = if opened { "created" } else { "attached" };
            let by = chat_items::by(source == Source::Agent);
            chat_items::pull_request(&pr, Some(&pull_request.title), action, by)
        });
        let say = |item: Option<Value>| {
            if let Some(item) = item {
                self.chat_items.put(&session, item);
            }
        };
        let (made, attached) = if opened { (item, None) } else { (None, item) };
        say(made);
        let (service, id, existing) = match admitted {
            Ok(admitted) => admitted,
            Err(refusal) => return Ok(refusal),
        };
        let created = pull_request.created_at.clone();
        let mut link = Link::new(pull_request.url.clone(), source, Some(pull_request));
        // Opened from here, whoever pressed the button.
        link.expect_news(created.as_deref(), self.began(&id));
        let wire = self.store_link(&service, &id, link, existing).await?;
        say(attached);
        Ok(json!({"ok": true, "pullRequest": wire}))
    }

    /// The tickets attached to this machine's sessions working in `cwd`: a
    /// pull request opened from there names its ticket.
    pub(super) fn tickets_in(&self, cwd: &Path) -> Vec<Ticket> {
        let Some(references) = &self.references else {
            return Vec::new();
        };
        let ctx = self.roster.ctx();
        let now = time::OffsetDateTime::now_utc();
        // Open sessions only: an old one's ticket is not this branch's.
        let sessions: Vec<(String, String)> = self
            .rows
            .read()
            .unwrap()
            .values()
            .filter(|row| roster::listed(row, &ctx, now))
            .map(SessionRow::new)
            .filter(|row| !row.is_remote())
            .filter_map(|row| Some((row.id_str().to_owned(), row.cwd()?.to_owned())))
            .collect();
        sessions
            .iter()
            .filter(|(_, at)| {
                let at = Path::new(at);
                at == cwd || paths::canonicalize(at).is_ok_and(|at| at == cwd)
            })
            .flat_map(|(id, _)| references.get(id))
            .filter(|reference| reference.kind == ReferenceKind::Ticket)
            .map(|reference| Ticket {
                key: reference.watched_key().unwrap_or(reference.key),
                url: reference.url,
            })
            .collect()
    }

    /// When `session` started, in Unix milliseconds.
    pub(super) fn began(&self, session: &str) -> Option<i64> {
        let rows = self.rows.read().unwrap();
        let at = rows.get(session)?["started_at"].as_str()?;
        let at = chrono::DateTime::parse_from_rfc3339(at).ok()?;
        Some(at.timestamp_millis())
    }

    pub(super) async fn pull_request_changed(&self, id: &str) {
        self.republish(id, "pull request").await;
    }
}
