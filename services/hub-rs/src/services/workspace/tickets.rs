//! Tickets from an issue tracker (Jira, for now), as the user signed in to
//! it. Settings live in config.yaml under `tickets.jira`; see `jira` for
//! how the hub reaches Jira. Bus methods:
//!
//! - `tickets.providers` — each tracker's transport, site and sign-in state
//! - `tickets.mine {limit?}` — open tickets assigned to the user
//! - `tickets.search {query, limit?}` — for the composer's `#` menu: a key
//!   (`PROJ-12`), a number (`12`, tried in each configured project), title
//!   words, or nothing (recent tickets)
//! - `tickets.get {key}` — one ticket with description, comments and
//!   attachments
//! - `tickets.attachment {id}` — an attachment's bytes as a data URL (at most
//!   11 MiB, to fit one bus message; only with an API token)
//!
//! What the forms need to know, read with an API token only:
//!
//! - `tickets.transitions {key}` — the moves the ticket's workflow offers
//! - `tickets.projects {query?}` — projects the user can create tickets in
//! - `tickets.issueTypes {project}`
//! - `tickets.createFields {project, issueType}` — what one type asks for
//!
//! And the changes, which only the server's owner may make (never an agent's
//! session token, a plugin or a shared device). Each answers with a
//! [`write::Outcome`]; `requestId` names the submit, so it is sent once:
//!
//! - `tickets.comment {key, body, requestId}`
//! - `tickets.transition {key, transitionId, fields?, requestId}`
//! - `tickets.create {project, issueType, title, description?, parent?,
//!   fields?, requestId}`
//!
//! An agent proposes a change instead, and the owner decides (see
//! [`proposals`]): `tickets.propose`, `tickets.ownProposals` and
//! `tickets.withdrawProposal` for the calling session;
//! `tickets.proposals`, `tickets.editProposal`, `tickets.approveProposal`,
//! `tickets.rejectProposal` and `tickets.resolveProposal` for the owner.
pub(crate) mod adf;
pub(crate) mod changes;
mod forms;
pub(crate) mod jira;
pub(crate) mod ledger;
pub(crate) mod markdown;
pub(crate) mod model;
pub(crate) mod proposals;
pub(crate) mod write;

use crate::runtime::params::lenient;
use crate::{Caller, Registrar};
use anyhow::{Result, anyhow};
use base64::Engine;
use forms::Answers;
use jira::{Jira, Query, Settings, Transport};
use ledger::Ledger;
use model::{List, Summary};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{future::Future, path::PathBuf, sync::Arc, time::Duration};
use workspacer_kernel::methods;
use write::Write;

/// Rows a list answers with when the caller does not say.
const DEFAULT_LIMIT: usize = 50;

pub(crate) struct Service {
    client: reqwest::Client,
    /// Sends writes (see [`write::client`]).
    writer: reqwest::Client,
    /// The changes made here.
    pub(crate) ledger: Ledger,
    config: Option<Arc<crate::services::shell::config::Config>>,
    home: Option<PathBuf>,
    /// Tests: fixed settings and transport instead of config and this
    /// machine's environment.
    fixed: Option<(Settings, Arc<Transport>)>,
}

impl Service {
    pub(crate) fn new(
        config: Arc<crate::services::shell::config::Config>,
        home: Option<PathBuf>,
        config_dir: &std::path::Path,
    ) -> Self {
        Self {
            client: client(),
            writer: write::client(),
            ledger: Ledger::open(Some(config_dir.join("ticket-writes.json"))),
            config: Some(config),
            home,
            fixed: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_tests(settings: Settings, transport: Transport) -> Self {
        Self {
            client: client(),
            writer: write::client(),
            ledger: Ledger::open(None),
            config: None,
            home: None,
            fixed: Some((settings, Arc::new(transport))),
        }
    }

    /// Tests: a config to read the switches from.
    #[cfg(test)]
    pub(crate) fn set_config(&mut self, config: Arc<crate::services::shell::config::Config>) {
        self.config = Some(config);
    }

    fn settings(&self) -> Settings {
        if let Some((settings, _)) = &self.fixed {
            return settings.clone();
        }
        let config = self.config.as_ref().map(|c| c.get()).unwrap_or_default();
        Settings::read(&config, self.home.as_deref())
    }

    /// The settings and the transport they choose, read afresh each call so
    /// a changed config or token file applies at once.
    /// Choosing it reads the token file and looks for acli on PATH, off the
    /// async threads.
    async fn current(&self) -> Result<(Settings, Arc<Transport>)> {
        if let Some((settings, transport)) = &self.fixed {
            return Ok((settings.clone(), transport.clone()));
        }
        let settings = self.settings();
        tokio::task::spawn_blocking(move || {
            let transport = Arc::new(jira::transport(&settings)?);
            Ok((settings, transport))
        })
        .await?
    }

    /// `tickets.providers`. Never fails: problems are in the value.
    /// `canWrite` says whether the caller may change tickets here, and
    /// `writeProblem` why not.
    async fn providers(&self, caller: &Caller) -> Value {
        let current = self.current().await;
        let settings = match &current {
            Ok((settings, _)) => settings.clone(),
            Err(_) => self.settings(),
        };
        let mut value = json!({
            "id": "jira",
            "label": "Jira",
            "site": settings.site,
            "projects": settings.projects,
            "problems": settings.problems,
            "install": jira::INSTALL_HINT,
        });
        match current {
            Err(error) => {
                value["available"] = json!(false);
                value["signedIn"] = json!(false);
                value["error"] = json!(error.to_string());
            }
            Ok((settings, transport)) => {
                value["available"] = json!(true);
                value["transport"] = json!(transport.id());
                value["attachments"] = json!(matches!(*transport, Transport::Rest { .. }));
                let problem = if !write::owns(caller) {
                    Some("Only the server's owner can change tickets.")
                } else if matches!(*transport, Transport::Acli(_)) {
                    Some(jira::NEEDS_TOKEN)
                } else {
                    None
                };
                value["canWrite"] = json!(problem.is_none());
                if let Some(problem) = problem {
                    value["writeProblem"] = json!(problem);
                }
                match self.jira(&settings, &transport).whoami().await {
                    Ok(user) => {
                        value["signedIn"] = json!(true);
                        if !user.is_empty() {
                            value["user"] = json!(user);
                        }
                    }
                    Err(error) => {
                        value["signedIn"] = json!(false);
                        value["error"] = json!(error.to_string());
                    }
                }
            }
        }
        json!([value])
    }

    pub(crate) async fn mine(&self, limit: usize) -> Result<List> {
        let (settings, transport) = self.current().await?;
        let jira = self.jira(&settings, &transport);
        jira.search(&settings.mine(), limit).await
    }

    fn jira<'a>(&'a self, settings: &'a Settings, transport: &'a Transport) -> Jira<'a> {
        Jira {
            client: &self.client,
            settings,
            transport,
        }
    }

    pub(crate) async fn search(&self, query: &str, limit: usize) -> Result<List> {
        let limit = limit.clamp(1, jira::MAX_LIMIT);
        let (settings, transport) = self.current().await?;
        let jira = &self.jira(&settings, &transport);
        match Query::parse(query) {
            Query::Recent => jira.search(&jira::recent_jql(jira.settings), limit).await,
            Query::Number(number) if number.is_empty() => {
                jira.search(&jira::recent_jql(jira.settings), limit).await
            }
            Query::Key(key) => Ok(List {
                tickets: jira.find(&key).await?.into_iter().collect(),
                truncated: false,
            }),
            Query::Number(number) => {
                // The number in each configured project, then recent tickets
                // whose number starts with it.
                let exact = futures_util::future::join_all(
                    jira.settings
                        .projects
                        .iter()
                        .map(|project| jira.find_quietly(format!("{project}-{number}"))),
                )
                .await;
                let mut tickets: Vec<Summary> = exact.into_iter().flatten().collect();
                // Recent tickets only add to the exact hits: when they cannot
                // be read, the exact hits are still the answer.
                let recent = match jira
                    .search(&jira::recent_jql(jira.settings), jira::MAX_LIMIT)
                    .await
                {
                    Ok(recent) => recent,
                    Err(error) if tickets.is_empty() => return Err(error),
                    Err(_) => List::default(),
                };
                for ticket in recent.tickets {
                    let matches = ticket
                        .key
                        .rsplit('-')
                        .next()
                        .is_some_and(|n| n.starts_with(&number));
                    if matches && !tickets.iter().any(|t| t.key == ticket.key) {
                        tickets.push(ticket);
                    }
                }
                // Only the most recent tickets were looked through.
                let truncated = recent.truncated || tickets.len() > limit;
                tickets.truncate(limit);
                Ok(List { tickets, truncated })
            }
            Query::Text(words) => match jira::text_jql(jira.settings, &words) {
                Some(jql) => jira.search(&jql, limit).await,
                None => Ok(List::default()),
            },
        }
    }

    async fn get(&self, key: &str) -> Result<model::Ticket> {
        let key = jira::key(key)?;
        let (settings, transport) = self.current().await?;
        self.jira(&settings, &transport).get(&key).await
    }

    async fn transitions(&self, key: &str) -> Result<Value> {
        let key = jira::key(key)?;
        let (settings, transport) = self.current().await?;
        let jira = self.jira(&settings, &transport);
        let (_, site) = jira.token()?;
        Ok(json!({
            "key": key,
            "url": format!("{site}/browse/{key}"),
            "transitions": jira.moves(&key).await?,
        }))
    }

    async fn projects(&self, query: &str) -> Result<Value> {
        let (settings, transport) = self.current().await?;
        let (projects, truncated) = self.jira(&settings, &transport).projects(query).await?;
        Ok(json!({"projects": projects, "truncated": truncated}))
    }

    async fn issue_types(&self, project: &str) -> Result<Value> {
        let project = jira::project(project)?;
        let (settings, transport) = self.current().await?;
        let jira = self.jira(&settings, &transport);
        jira.token()?;
        let types = jira.issue_types(&project).await?;
        Ok(json!({"project": project, "issueTypes": types}))
    }

    async fn create_fields(&self, project: &str, issue_type: &str) -> Result<Value> {
        let project = jira::project(project)?;
        let (settings, transport) = self.current().await?;
        let jira = self.jira(&settings, &transport);
        Ok(json!(jira.create_form(&project, issue_type).await?))
    }

    async fn attachment(&self, id: &str) -> Result<Value> {
        let (settings, transport) = self.current().await?;
        let download = self
            .jira(&settings, &transport)
            .attachment(id.trim())
            .await?;
        let mime = if download.mime_type.is_empty() || !download.mime_type.is_ascii() {
            "application/octet-stream".to_owned()
        } else {
            download.mime_type.clone()
        };
        Ok(json!({
            "id": id.trim(),
            "name": download.name,
            "mimeType": mime,
            "size": download.bytes.len(),
            "dataUrl": format!(
                "data:{mime};base64,{}",
                base64::engine::general_purpose::STANDARD.encode(&download.bytes)
            ),
        }))
    }
}

impl Jira<'_> {
    /// A ticket that may not exist: errors are dropped (a configured
    /// project that has no such number is not a failure of the search).
    async fn find_quietly(&self, key: String) -> Option<Summary> {
        self.find(&key).await.ok().flatten()
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        // Attachments can take a while; API calls have their own, shorter
        // limit (jira::API_TIMEOUT).
        .timeout(Duration::from_secs(60))
        .user_agent("workspacer")
        .build()
        .expect("reqwest client with static settings")
}

/// Register one ticket method as a typed handler.
fn route<P, F, Fut>(
    registrar: &mut Registrar,
    method: &'static str,
    service: &Arc<Service>,
    handler: F,
) where
    P: DeserializeOwned + Send + 'static,
    F: Fn(Arc<Service>, P) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value>> + Send + 'static,
{
    let service = service.clone();
    registrar.typed(method, move |_, params| handler(service.clone(), params));
}

pub(crate) fn install(registrar: &mut Registrar, service: Arc<Service>) {
    let providers = service.clone();
    registrar.typed(methods::TICKETS_PROVIDERS, move |caller, _: NoParams| {
        let service = providers.clone();
        async move { Ok(service.providers(&caller).await) }
    });
    route(
        registrar,
        methods::TICKETS_MINE,
        &service,
        |s, p: Mine| async move { Ok(json!(s.mine(limit(p.limit)?).await?)) },
    );
    route(
        registrar,
        methods::TICKETS_SEARCH,
        &service,
        |s, p: Search| async move {
            let query = p.query.unwrap_or_default();
            if query.chars().count() > 200 {
                return Err(anyhow!("query is too long"));
            }
            Ok(json!(s.search(&query, limit(p.limit)?).await?))
        },
    );
    route(
        registrar,
        methods::TICKETS_GET,
        &service,
        |s, p: Get| async move { Ok(json!(s.get(required(&p.key, "key")?).await?)) },
    );
    route(
        registrar,
        methods::TICKETS_ATTACHMENT,
        &service,
        |s, p: AttachmentCall| async move { s.attachment(required(&p.id, "id")?).await },
    );
    route(
        registrar,
        methods::TICKETS_TRANSITIONS,
        &service,
        |s, p: Get| async move { s.transitions(required(&p.key, "key")?).await },
    );
    route(
        registrar,
        methods::TICKETS_PROJECTS,
        &service,
        |s, p: Projects| async move {
            let query = p.query.unwrap_or_default();
            if query.chars().count() > 100 {
                return Err(anyhow!("query is too long"));
            }
            s.projects(query.trim()).await
        },
    );
    route(
        registrar,
        methods::TICKETS_ISSUE_TYPES,
        &service,
        |s, p: IssueTypes| async move { s.issue_types(required(&p.project, "project")?).await },
    );
    route(
        registrar,
        methods::TICKETS_CREATE_FIELDS,
        &service,
        |s, p: CreateFields| async move {
            s.create_fields(
                required(&p.project, "project")?,
                required(&p.issue_type, "issueType")?,
            )
            .await
        },
    );
    change(
        registrar,
        methods::TICKETS_COMMENT,
        &service,
        |p: CommentCall| {
            (
                p.request_id,
                Write::Comment {
                    key: p.key,
                    body: p.body,
                },
            )
        },
    );
    change(
        registrar,
        methods::TICKETS_TRANSITION,
        &service,
        |p: TransitionCall| {
            let write = Write::Transition {
                key: p.key,
                transition_id: p.transition_id,
                fields: p.fields,
            };
            (p.request_id, write)
        },
    );
    change(
        registrar,
        methods::TICKETS_CREATE,
        &service,
        |p: CreateCall| {
            let write = Write::Create {
                project: p.project,
                issue_type: p.issue_type,
                title: p.title,
                description: p.description,
                parent: p.parent,
                fields: p.fields,
            };
            (p.request_id, write)
        },
    );
}

/// Register one change: the owner's alone (also gated for the whole bus by
/// `contracts/desktop-service-methods.json`), then made as [`Service::apply`]
/// says. `read` turns its parameters into the submit's id and the write.
fn change<P: DeserializeOwned + Send + 'static>(
    registrar: &mut Registrar,
    method: &'static str,
    service: &Arc<Service>,
    read: fn(P) -> (String, Write),
) {
    let service = service.clone();
    registrar.typed(method, move |caller, params: P| {
        let service = service.clone();
        async move {
            write::owner(&caller, method)?;
            let (request, write) = read(params);
            service.apply(&request, write).await
        }
    });
}

/// No parameters (anything sent is ignored).
#[derive(Deserialize)]
struct NoParams {}

/// `tickets.mine { limit? }`.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Mine {
    #[serde(deserialize_with = "lenient")]
    limit: Option<u64>,
}

/// `tickets.search { query?, limit? }`.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Search {
    #[serde(deserialize_with = "lenient")]
    query: Option<String>,
    #[serde(deserialize_with = "lenient")]
    limit: Option<u64>,
}

/// `tickets.get { key }`.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Get {
    #[serde(deserialize_with = "lenient")]
    key: Option<String>,
}

/// `tickets.attachment { id }`.
#[derive(Deserialize, Default)]
#[serde(default)]
struct AttachmentCall {
    #[serde(deserialize_with = "lenient")]
    id: Option<String>,
}

/// `tickets.projects { query? }`.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Projects {
    #[serde(deserialize_with = "lenient")]
    query: Option<String>,
}

/// `tickets.issueTypes { project }`.
#[derive(Deserialize, Default)]
#[serde(default)]
struct IssueTypes {
    #[serde(deserialize_with = "lenient")]
    project: Option<String>,
}

/// `tickets.createFields { project, issueType }`; `issueType` is an id or a
/// name.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct CreateFields {
    #[serde(deserialize_with = "lenient")]
    project: Option<String>,
    #[serde(deserialize_with = "lenient")]
    issue_type: Option<String>,
}

// The changes read strictly: a field of the wrong type is an error, never a
// change made without it.

/// `tickets.comment { key, body, requestId }`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CommentCall {
    key: String,
    body: String,
    request_id: String,
}

/// `tickets.transition { key, transitionId, fields?, requestId }`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TransitionCall {
    key: String,
    transition_id: String,
    #[serde(default)]
    fields: Answers,
    request_id: String,
}

/// `tickets.create { project, issueType, title, description?, parent?,
/// fields?, requestId }`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateCall {
    project: String,
    issue_type: String,
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    parent: Option<String>,
    #[serde(default)]
    fields: Answers,
    request_id: String,
}

fn limit(limit: Option<u64>) -> Result<usize> {
    match limit {
        None => Ok(DEFAULT_LIMIT),
        Some(n) if (1..=jira::MAX_LIMIT as u64).contains(&n) => Ok(n as usize),
        Some(_) => Err(anyhow!("limit must be 1-{}", jira::MAX_LIMIT)),
    }
}

fn required<'a>(value: &'a Option<String>, key: &str) -> Result<&'a str> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| anyhow!("{key} is required"))
}

#[cfg(test)]
mod proposal_tests;
#[cfg(test)]
pub(crate) mod tests;
#[cfg(test)]
mod write_tests;
