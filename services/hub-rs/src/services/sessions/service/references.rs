//! Attaching tickets, pull requests and links to a session (see
//! `session_references`): `sessions.references {sessionId}`,
//! `sessions.attachReference {sessionId, kind?, key?, url?, title?, source?}`
//! and `sessions.detachReference {sessionId, kind, key, source?}`.
//! `sessions.setReferenceNotify {sessionId, key, notify}` mutes or unmutes a
//! ticket's updates to the session's agent; only the server's owner may, so
//! an agent cannot subscribe itself. A change republishes the session's
//! snapshot, whose `references` field carries the list.
use super::Sessions;
use super::handlers::{Target, session};
use crate::runtime::params::lenient;
use crate::services::sessions::chat_items;
use crate::services::sessions::row::SessionRow;
use crate::services::sessions::session_references::{
    Attached, Detached, Draft, Kind, SessionReferences, Source, admit,
};
use crate::services::workspace::{
    pull_requests::links::Source as LinkSource, tickets::write::owner,
};
use anyhow::{Result, anyhow, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};
use workspacer_kernel::{SessionId, methods};

/// `sessions.attachReference`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Attach {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    kind: Option<String>,
    #[serde(deserialize_with = "lenient")]
    key: Option<String>,
    #[serde(deserialize_with = "lenient")]
    url: Option<String>,
    #[serde(deserialize_with = "lenient")]
    title: Option<String>,
    #[serde(deserialize_with = "lenient")]
    source: Option<String>,
}

/// `sessions.detachReference`.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Detach {
    #[serde(deserialize_with = "lenient")]
    session_id: Option<SessionId>,
    #[serde(deserialize_with = "lenient")]
    kind: Option<String>,
    #[serde(deserialize_with = "lenient")]
    key: Option<String>,
    #[serde(deserialize_with = "lenient")]
    source: Option<String>,
}

/// `sessions.setReferenceNotify`. Read strictly: a mistyped `notify` is an
/// error, never a guess.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct SetNotify {
    session_id: SessionId,
    key: String,
    notify: bool,
}

impl Sessions {
    /// The references store and the local session a method names: a remote
    /// session's references are kept on its owning hub.
    fn references_session(
        &self,
        id: &Option<SessionId>,
    ) -> Result<(Arc<SessionReferences>, String)> {
        let store = self
            .references
            .clone()
            .ok_or_else(|| anyhow!("session references are not available on this hub"))?;
        let id = session(id)?.to_owned();
        if self.is_remote(&id) {
            bail!("attach to a remote session on its owning hub");
        }
        Ok((store, id))
    }

    /// `sessions.references`.
    pub(super) async fn references(self: Arc<Self>, params: Target) -> Result<Value> {
        let (store, id) = self.references_session(&params.session_id)?;
        Ok(json!({"sessionId": id, "references": store.shown(&store.get(&id))}))
    }

    /// `sessions.attachReference`. `user` when the caller is known to be the
    /// user, not a session's token or a device saying so.
    pub(super) async fn attach_reference(
        self: Arc<Self>,
        params: Attach,
        user: bool,
    ) -> Result<Value> {
        let source = Source::from_wire(params.source.as_deref())?;
        let (store, id) = self.references_session(&params.session_id)?;
        let reference = admit(
            Draft {
                kind: params.kind,
                key: params.key,
                url: params.url,
                title: params.title,
            },
            source,
            chrono::Utc::now().timestamp_millis(),
        )?;
        let reference = if source == Source::User && !user {
            reference.unconfirmed()
        } else {
            reference
        };
        let outcome = {
            let (store, id, reference) = (store.clone(), id.clone(), reference.clone());
            tokio::task::spawn_blocking(move || store.attach(&id, reference)).await??
        };
        // As it is kept: an earlier attach may have brought its address or title.
        let mut kept = store
            .get(&id)
            .into_iter()
            .find(|r| r.kind == reference.kind && r.key.eq_ignore_ascii_case(&reference.key))
            .unwrap_or_else(|| reference.clone());
        let by = chat_items::by(source == Source::Agent);
        let cwd = {
            let rows = self.rows.read().unwrap();
            let row = rows.get(&*id).map(SessionRow::new);
            row.and_then(|row| row.cwd().map(PathBuf::from))
        };
        // A pull request attached to a session with no linked one, or whose
        // linked one has ended, becomes its link too, so the hub watches it.
        if reference.kind == Kind::PullRequest
            && let (Some(url), Some(prs)) = (&reference.url, &self.pull_requests)
            && prs.links.get(&id).is_none_or(|link| link.ended())
        {
            let service = self.clone();
            let params = super::pull_requests::LinkPullRequest::new(
                &id,
                url,
                match source {
                    Source::User => LinkSource::User,
                    Source::Agent => LinkSource::Agent,
                },
            );
            let session = id.clone();
            tokio::spawn(async move {
                match service.link_named(&params).await {
                    // Its provider's title, which the agent or user seldom gives.
                    Ok((_, linked)) => {
                        kept.title = linked.and_then(|linked| linked.title).or(kept.title)
                    }
                    Err(error) => {
                        tracing::debug!(%error, "attached pull request was not linked")
                    }
                }
                let chat = &service.chat_items;
                chat.attached(&session, &kept, cwd.as_deref(), by);
            });
        } else {
            // The title of the one it is linked to is known already.
            if let Some(prs) = &self.pull_requests
                && let Some(linked) = prs.links.get(&id).and_then(|link| link.pull_request)
                && kept.url.as_deref() == Some(&linked.url)
            {
                kept.title = Some(linked.title);
            }
            self.chat_items.attached(&id, &kept, cwd.as_deref(), by);
        }
        if outcome != Attached::Unchanged {
            self.pull_request_changed(&id).await;
        }
        let references = store.get(&id);
        let stored = references
            .iter()
            .position(|r| r.kind == reference.kind && r.key.eq_ignore_ascii_case(&reference.key));
        let references = store.shown(&references);
        Ok(json!({
            "ok": true,
            "outcome": match outcome {
                Attached::Added => "added",
                Attached::Updated => "updated",
                Attached::Unchanged => "unchanged",
            },
            "reference": stored.map(|at| references[at].clone()),
            "references": references,
        }))
    }

    /// `sessions.detachReference`.
    pub(super) async fn detach_reference(self: Arc<Self>, params: Detach) -> Result<Value> {
        let source = Source::from_wire(params.source.as_deref())?;
        let (store, id) = self.references_session(&params.session_id)?;
        let kind = params
            .kind
            .as_deref()
            .and_then(Kind::from_wire)
            .ok_or_else(|| anyhow!("kind must be 'ticket', 'pullRequest' or 'link'"))?;
        let key = params
            .key
            .map(|k| k.trim().to_owned())
            .filter(|k| !k.is_empty())
            .ok_or_else(|| anyhow!("key is required"))?;
        let outcome = {
            let (store, id) = (store.clone(), id.clone());
            tokio::task::spawn_blocking(move || store.detach(&id, kind, &key, source)).await??
        };
        let removed = match outcome {
            Detached::Refused(error) => {
                return Ok(
                    json!({"ok": false, "error": error, "references": store.shown(&store.get(&id))}),
                );
            }
            Detached::Removed => true,
            Detached::Missing => false,
        };
        if removed {
            self.pull_request_changed(&id).await;
        }
        Ok(json!({"ok": true, "removed": removed, "references": store.shown(&store.get(&id))}))
    }

    /// `sessions.setReferenceNotify`.
    pub(super) async fn set_reference_notify(
        self: Arc<Self>,
        caller: crate::Caller,
        params: SetNotify,
    ) -> Result<Value> {
        owner(&caller, methods::SESSIONS_SET_REFERENCE_NOTIFY)?;
        let (store, id) = self.references_session(&Some(params.session_id))?;
        let changed = {
            let (store, id) = (store.clone(), id.clone());
            let (key, notify) = (params.key.trim().to_owned(), params.notify);
            tokio::task::spawn_blocking(move || store.set_notify(&id, &key, notify)).await??
        };
        if changed {
            self.pull_request_changed(&id).await;
        }
        Ok(json!({"ok": true, "references": store.shown(&store.get(&id))}))
    }
}
