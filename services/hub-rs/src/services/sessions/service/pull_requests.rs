//! Linking a session to a pull request: `sessions.linkPullRequest {sessionId, url, source?}`,
//! `sessions.unlinkPullRequest {sessionId}` and `sessions.pullRequest {sessionId}`. A change republishes
//! the session's snapshot, whose `pullRequest` field carries the link.
use super::Sessions;
use super::handlers::{Target, session};
use crate::protocol::Event;
use crate::runtime::params::lenient;
use crate::services::workspace::pull_requests::{
    links::{Link, Source},
    remote::Kind,
};
use anyhow::{Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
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
        service.links.set(&id, Link::unlinked())?;
        self.pull_request_changed(&id).await;
        Ok(json!({"ok": true}))
    }

    /// `sessions.linkPullRequest`.
    pub(super) async fn link_pull_request(
        self: Arc<Self>,
        params: LinkPullRequest,
    ) -> Result<Value> {
        let (service, id) = self.pull_request_session(&params.session_id)?;
        let existing = service.links.get(&id);
        if !self.rows.read().unwrap().contains_key(id.as_str()) {
            bail!("unknown session");
        }
        let source = match params.source.as_deref() {
            None => Source::User,
            Some(wire) => match Source::from_wire(wire) {
                Some(source @ (Source::User | Source::Agent)) => source,
                _ => bail!("source must be 'user' or 'agent'"),
            },
        };
        let hint = params.provider.as_deref().and_then(Kind::from_id);
        let url = params
            .url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .ok_or_else(|| anyhow!("url is required"))?;
        let pr = service.parse(url, hint)?;
        // The agent may link or move a link, but never undo a person's choice.
        if source != Source::User
            && let Some(existing) = &existing
            && existing.source == Source::User
            && existing.url.as_deref() != Some(pr.url().as_str())
        {
            return Ok(json!({
                "ok": false,
                "error": "the user chose this session's pull request; ask them to change it",
                "pullRequest": existing.wire(),
            }));
        }
        // Linking works offline; details fill in once the provider answers.
        let (details, warning) = match service.pull_request(&pr).await {
            Ok(details) => (Some(details), None),
            Err(error) => (None, Some(error.to_string())),
        };
        let mut link = Link::new(pr.url(), source, details);
        if let Some(existing) = existing
            && existing.url == link.url
        {
            link.seen = existing.seen;
            link.unresolved = existing.unresolved;
        }
        let wire = link.wire();
        service.links.set(&id, link)?;
        self.pull_request_changed(&id).await;
        Ok(json!({"ok": true, "pullRequest": wire, "warning": warning}))
    }

    pub(super) async fn pull_request_changed(&self, id: &str) {
        let Some(row) = self.rows.read().unwrap().get(id).cloned() else {
            return;
        };
        let row = self.enrich(row);
        if self.listed(&row)
            && let Err(error) = self
                .hub
                .publish_wait(Event::new("sessions.snapshot", "brain", row))
                .await
        {
            eprintln!("pull request snapshot was not published: {error}");
        }
    }
}
