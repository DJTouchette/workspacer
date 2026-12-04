//! Tickets from an issue tracker (Jira, for now), read as the user signed in
//! to it. Settings live in config.yaml under `tickets.jira`; see `jira` for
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
pub(crate) mod adf;
pub(crate) mod jira;
pub(crate) mod model;

use crate::Registrar;
use crate::runtime::params::lenient;
use anyhow::{Result, anyhow};
use base64::Engine;
use jira::{Jira, Query, Settings, Transport};
use model::{List, Summary};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{future::Future, path::PathBuf, sync::Arc, time::Duration};
use workspacer_kernel::methods;

/// Rows a list answers with when the caller does not say.
const DEFAULT_LIMIT: usize = 50;

pub(crate) struct Service {
    client: reqwest::Client,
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
    ) -> Self {
        Self {
            client: client(),
            config: Some(config),
            home,
            fixed: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_tests(settings: Settings, transport: Transport) -> Self {
        Self {
            client: client(),
            config: None,
            home: None,
            fixed: Some((settings, Arc::new(transport))),
        }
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
    async fn providers(&self) -> Value {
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
    route(
        registrar,
        methods::TICKETS_PROVIDERS,
        &service,
        |s, _: NoParams| async move { Ok(s.providers().await) },
    );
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
mod tests;
