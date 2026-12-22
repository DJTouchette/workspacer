//! Jira, through one of two transports:
//!
//! - **REST** with an API token, when `tickets.jira.site` is set and a token
//!   is found in `JIRA_API_TOKEN` or `tickets.jira.tokenFile`. Jira Cloud
//!   (`*.atlassian.net`) uses the v3 API with `email:token` Basic auth; Jira
//!   Server / Data Center uses v2 with the token as a Bearer personal access
//!   token (or Basic, when an email is given). Everything works, attachments
//!   included.
//! - **acli**, Atlassian's own CLI, as the user signed in with
//!   `acli jira auth login`, when no token is configured. It lists and shows
//!   tickets; it cannot download attachments, so those open in the browser.
//!
//! The token is read when needed, held only for the call, and sent only to
//! the configured site.
use super::{
    adf,
    model::{Attachment, Comment, List, StatusCategory, Summary, Ticket},
};
use crate::services::{platform::owned_process, shell::provider_utilities::tools::on_path};
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use serde_json::Value;
use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, LazyLock},
    time::Duration,
};

/// The fields a list row needs.
const SUMMARY_FIELDS: &str = "summary,status,issuetype,priority,assignee,updated";
/// And what the details page adds.
const DETAIL_FIELDS: &str = "summary,status,issuetype,priority,assignee,updated,reporter,created,labels,description,attachment,comment,parent,subtasks";
/// The largest attachment downloaded: it goes back base64-encoded (4/3
/// larger) in one JSON reply, which must stay under a remote client's 16 MiB
/// bus message limit.
pub(crate) const ATTACHMENT_LIMIT: u64 = 11 * 1024 * 1024;
const ACLI_TIMEOUT: Duration = Duration::from_secs(30);
/// An API call (not an attachment download), and how much of its answer is read.
const API_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a read may take in all, waits for a rate limit included: less
/// than the 30 seconds a bus call has.
const READ_BUDGET: Duration = Duration::from_secs(24);
const RESPONSE_LIMIT: usize = 8 * 1024 * 1024;
const ACLI_OUTPUT_LIMIT: usize = 8 * 1024 * 1024;
pub(crate) const MAX_LIMIT: usize = 100;
pub(crate) const INSTALL_HINT: &str = "Set tickets.jira.site and an API token (JIRA_API_TOKEN or tickets.jira.tokenFile), or install Atlassian's CLI (https://developer.atlassian.com/cloud/acli/) and run `acli jira auth login`";

pub(super) const NEEDS_TOKEN: &str = "Changing Jira needs an API token on the hub (JIRA_API_TOKEN or tickets.jira.tokenFile, with tickets.jira.site); the acli sign-in only reads";
pub(super) const BAD_TOKEN: &str = "Jira refused the API token; check tickets.jira.email and the token (JIRA_API_TOKEN or tickets.jira.tokenFile)";

/// `PROJ-123`: a project key (a letter, then letters, digits or `_`) and a
/// positive number. Keys are upper-cased before they are checked.
static KEY: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[A-Z][A-Z0-9_]{0,49}-[1-9][0-9]{0,9}$").unwrap());
static PROJECT: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[A-Z][A-Z0-9_]{0,49}$").unwrap());

/// A ticket key, normalised to upper case, or why it is not one.
pub(crate) fn key(raw: &str) -> Result<String> {
    let key = raw.trim().to_ascii_uppercase();
    if KEY.is_match(&key) {
        Ok(key)
    } else {
        bail!("`{}` is not a Jira key like PROJ-123", raw.trim())
    }
}

/// A project key, normalised to upper case, or why it is not one.
pub(crate) fn project(raw: &str) -> Result<String> {
    let project = raw.trim().to_ascii_uppercase();
    if PROJECT.is_match(&project) {
        Ok(project)
    } else {
        bail!("`{}` is not a Jira project key like PROJ", raw.trim())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Api {
    /// Jira Cloud: REST v3, documents in ADF.
    Cloud,
    /// Jira Server / Data Center: REST v2, wiki text.
    Server,
}

impl Api {
    pub(super) fn version(self) -> &'static str {
        match self {
            Api::Cloud => "3",
            Api::Server => "2",
        }
    }
}

/// `tickets.jira` in config.yaml.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Settings {
    /// `https://acme.atlassian.net`, or a Server's base URL (which may have
    /// a context path); no trailing slash.
    pub site: Option<String>,
    pub email: Option<String>,
    pub token_file: Option<PathBuf>,
    /// `cloud` or `server`; decided from the host when absent.
    pub api: Option<Api>,
    /// Replaces the "assigned to me" query.
    pub jql: Option<String>,
    /// Project keys that `#123` tries (`PROJ-123`) and searches stay in.
    pub projects: Vec<String>,
    /// Problems with the section, reported by `tickets.providers`.
    pub problems: Vec<String>,
}

impl Settings {
    pub(crate) fn read(config: &Value, home: Option<&Path>) -> Self {
        let section = &config["tickets"]["jira"];
        let mut settings = Settings::default();
        let text = |key: &str| {
            section[key]
                .as_str()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
        };
        if let Some(site) = text("site") {
            match site_url(&site) {
                Ok(site) => settings.site = Some(site),
                Err(error) => settings.problems.push(error.to_string()),
            }
        }
        settings.email = text("email");
        settings.token_file = text("tokenFile").map(|path| expand(&path, home));
        settings.api = match text("api").as_deref() {
            None => None,
            Some("cloud") => Some(Api::Cloud),
            Some("server" | "datacenter" | "data-center") => Some(Api::Server),
            Some(other) => {
                settings.problems.push(format!(
                    "tickets.jira.api must be cloud or server, not `{other}`"
                ));
                None
            }
        };
        settings.jql = text("jql");
        if settings.jql.as_ref().is_some_and(|jql| jql.len() > 2000) {
            settings.jql = None;
            settings
                .problems
                .push("tickets.jira.jql is longer than 2000 characters; using the default".into());
        }
        for project in section["projects"].as_array().into_iter().flatten() {
            let Some(project) = project.as_str().map(|p| p.trim().to_ascii_uppercase()) else {
                continue;
            };
            if PROJECT.is_match(&project) {
                if !settings.projects.contains(&project) {
                    settings.projects.push(project);
                }
            } else {
                settings
                    .problems
                    .push(format!("`{project}` is not a Jira project key"));
            }
        }
        settings
    }

    fn api(&self, site: &str) -> Api {
        self.api.unwrap_or_else(|| {
            let host = url::Url::parse(site)
                .ok()
                .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
                .unwrap_or_default();
            if host.ends_with(".atlassian.net") || host.ends_with(".jira.com") {
                Api::Cloud
            } else {
                Api::Server
            }
        })
    }

    /// The "assigned to me" query.
    pub(crate) fn mine(&self) -> String {
        self.jql.clone().unwrap_or_else(|| {
            format!(
                "assignee = currentUser() AND statusCategory != Done{} ORDER BY updated DESC",
                self.project_clause(" AND ")
            )
        })
    }

    fn project_clause(&self, join: &str) -> String {
        if self.projects.is_empty() {
            String::new()
        } else {
            let quoted: Vec<String> = self.projects.iter().map(|p| format!("\"{p}\"")).collect();
            format!("{join}project in ({})", quoted.join(", "))
        }
    }
}

/// The site as `scheme://host[:port][/path]`, https unless it is this
/// machine (a token is never sent in the clear to another host).
fn site_url(raw: &str) -> Result<String> {
    let with_scheme = if raw.contains("://") {
        raw.to_owned()
    } else {
        format!("https://{raw}")
    };
    let url = url::Url::parse(&with_scheme)
        .map_err(|_| anyhow!("tickets.jira.site `{raw}` is not a URL"))?;
    let host = url.host_str().unwrap_or_default();
    let local = matches!(host, "localhost" | "127.0.0.1" | "[::1]");
    if url.scheme() != "https" && !(url.scheme() == "http" && local) {
        bail!("tickets.jira.site must be an https URL");
    }
    if !url.username().is_empty() || url.password().is_some() || host.is_empty() {
        bail!("tickets.jira.site must be a plain https URL without credentials");
    }
    let mut site = format!("{}://{}", url.scheme(), host);
    if let Some(port) = url.port() {
        site.push_str(&format!(":{port}"));
    }
    site.push_str(url.path().trim_end_matches('/'));
    Ok(site)
}

fn expand(path: &str, home: Option<&Path>) -> PathBuf {
    match (path.strip_prefix("~/").or(path.strip_prefix("~\\")), home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ if path == "~" => home.map(Path::to_path_buf).unwrap_or_else(|| path.into()),
        _ => PathBuf::from(path),
    }
}

/// The API token: `JIRA_API_TOKEN`, else the token file.
pub(crate) fn token(settings: &Settings) -> Result<Option<String>> {
    if let Some(token) = std::env::var("JIRA_API_TOKEN")
        .ok()
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
    {
        return Ok(Some(token));
    }
    let Some(path) = &settings.token_file else {
        return Ok(None);
    };
    // The owner chose the path (bus callers cannot set it), so a symlink
    // (a dotfile manager's) is followed; the file read is bounded.
    let bytes = std::fs::canonicalize(path)
        .map_err(anyhow::Error::from)
        .and_then(|real| crate::services::workspace::files::bounded_bytes(&real, 16 * 1024))
        .map_err(|error| {
            anyhow!(
                "could not read tickets.jira.tokenFile {}: {error:#}",
                path.display()
            )
        })?;
    let token = String::from_utf8_lossy(&bytes).trim().to_owned();
    if token.is_empty() {
        bail!("tickets.jira.tokenFile {} is empty", path.display());
    }
    Ok(Some(token))
}

/// Runs acli with the given arguments; tests stand in for the binary.
pub(crate) trait Acli: Send + Sync {
    fn run<'a>(
        &'a self,
        args: Vec<String>,
    ) -> Pin<Box<dyn Future<Output = Result<String>> + Send + 'a>>;
}

/// The acli on the hub's PATH.
pub(crate) struct AcliBinary(pub PathBuf);

impl Acli for AcliBinary {
    fn run<'a>(
        &'a self,
        args: Vec<String>,
    ) -> Pin<Box<dyn Future<Output = Result<String>> + Send + 'a>> {
        Box::pin(async move {
            let mut command = tokio::process::Command::new(&self.0);
            #[cfg(windows)]
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            command.args(&args).stdin(std::process::Stdio::null());
            let output = owned_process::capture_limits(
                &mut command,
                ACLI_OUTPUT_LIMIT,
                64 * 1024,
                ACLI_TIMEOUT,
            )
            .await
            .context("could not run acli")?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let stdout = String::from_utf8_lossy(&output.stdout);
                let line = stderr
                    .lines()
                    .chain(stdout.lines())
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .unwrap_or("no error output");
                bail!("acli failed: {line}");
            }
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        })
    }
}

pub(crate) enum Transport {
    Rest {
        site: String,
        api: Api,
        /// The `Authorization` header value.
        auth: String,
    },
    Acli(Arc<dyn Acli>),
}

impl Transport {
    pub(crate) fn id(&self) -> &'static str {
        match self {
            Transport::Rest { .. } => "token",
            Transport::Acli(_) => "acli",
        }
    }
}

/// The transport the settings and this machine allow: the token when there
/// is one (it can fetch attachments), else acli.
pub(crate) fn transport(settings: &Settings) -> Result<Transport> {
    let token = token(settings)?;
    // A token alone (JIRA_API_TOKEN is shared with other Jira tools) says
    // nothing about where to send it: without a site, acli is next.
    if let (Some(token), Some(site)) = (&token, &settings.site) {
        let api = settings.api(site);
        let auth = match api {
            // Cloud API tokens are Basic `email:token`.
            Api::Cloud => {
                let email = settings.email.as_ref().ok_or_else(|| {
                    anyhow!(
                        "Jira Cloud API tokens need tickets.jira.email (the account the token belongs to)"
                    )
                })?;
                format!(
                    "Basic {}",
                    base64::engine::general_purpose::STANDARD.encode(format!("{email}:{token}"))
                )
            }
            // Server / Data Center personal access tokens are Bearer.
            Api::Server => format!("Bearer {token}"),
        };
        return Ok(Transport::Rest {
            site: site.clone(),
            api,
            auth,
        });
    }
    if let Some(acli) = on_path("acli") {
        return Ok(Transport::Acli(Arc::new(AcliBinary(acli))));
    }
    if token.is_some() {
        bail!(
            "A Jira API token is set but tickets.jira.site is not; add your site (e.g. https://acme.atlassian.net)"
        );
    }
    bail!(INSTALL_HINT)
}

pub(crate) struct Jira<'a> {
    pub client: &'a reqwest::Client,
    pub settings: &'a Settings,
    pub transport: &'a Transport,
}

/// One downloaded attachment.
pub(crate) struct Download {
    pub name: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

impl Jira<'_> {
    /// Who the transport is signed in as (REST), or that acli is signed in.
    pub(crate) async fn whoami(&self) -> Result<String> {
        match self.transport {
            Transport::Rest { .. } => {
                let me = self.rest("/myself", &[]).await?;
                Ok(person(&me))
            }
            Transport::Acli(acli) => {
                let out = acli.run(args(&["jira", "auth", "status"])).await?;
                Ok(out
                    .lines()
                    .map(str::trim)
                    .find(|l| l.contains('@') || l.to_ascii_lowercase().contains("email"))
                    .map(|l| l.rsplit(':').next().unwrap_or(l).trim().to_owned())
                    .unwrap_or_default())
            }
        }
    }

    pub(crate) async fn search(&self, jql: &str, limit: usize) -> Result<List> {
        let limit = limit.clamp(1, MAX_LIMIT);
        // Ask for one more than wanted to learn whether there were more.
        let wanted = (limit + 1).to_string();
        // Jira's own word on whether there were more, where it gives one.
        let mut more = false;
        let issues = match self.transport {
            Transport::Rest {
                api: Api::Cloud, ..
            } => {
                let value = self
                    .rest(
                        "/search/jql",
                        &[
                            ("jql", jql),
                            ("fields", SUMMARY_FIELDS),
                            ("maxResults", &wanted),
                        ],
                    )
                    .await?;
                more = value["isLast"] == false || value["nextPageToken"].is_string();
                value["issues"].as_array().cloned().unwrap_or_default()
            }
            Transport::Rest {
                api: Api::Server, ..
            } => {
                let value = self
                    .rest(
                        "/search",
                        &[
                            ("jql", jql),
                            ("fields", SUMMARY_FIELDS),
                            ("maxResults", &wanted),
                        ],
                    )
                    .await?;
                more = value["total"]
                    .as_u64()
                    .is_some_and(|total| total > limit as u64);
                value["issues"].as_array().cloned().unwrap_or_default()
            }
            Transport::Acli(acli) => {
                let out = acli
                    .run(args(&[
                        "jira",
                        "workitem",
                        "search",
                        "--jql",
                        jql,
                        "--fields",
                        &format!("key,{SUMMARY_FIELDS}"),
                        "--limit",
                        &wanted,
                        "--json",
                    ]))
                    .await?;
                list_items(&parse_json(&out)?, &["issues", "workItems", "values"])
            }
        };
        let mut tickets: Vec<Summary> = issues.iter().filter_map(|i| self.summary(i)).collect();
        let truncated = more || tickets.len() > limit;
        tickets.truncate(limit);
        Ok(List { tickets, truncated })
    }

    /// One ticket's row, or `None` when Jira has no such ticket (or the user
    /// cannot see it).
    pub(crate) async fn find(&self, key: &str) -> Result<Option<Summary>> {
        let found = match self.transport {
            Transport::Rest { .. } => {
                match self
                    .rest(&format!("/issue/{key}"), &[("fields", SUMMARY_FIELDS)])
                    .await
                {
                    Ok(value) => value,
                    Err(error) if is_missing(&error) => return Ok(None),
                    Err(error) => return Err(error),
                }
            }
            Transport::Acli(acli) => {
                match acli
                    .run(args(&[
                        "jira",
                        "workitem",
                        "view",
                        key,
                        "--fields",
                        &format!("key,{SUMMARY_FIELDS}"),
                        "--json",
                    ]))
                    .await
                {
                    Ok(out) => parse_json(&out)?,
                    Err(error) if is_missing(&error) => return Ok(None),
                    Err(error) => return Err(error),
                }
            }
        };
        Ok(self.summary(&found))
    }

    pub(crate) async fn get(&self, key: &str) -> Result<Ticket> {
        let value = match self.transport {
            Transport::Rest { .. } => self
                .rest(&format!("/issue/{key}"), &[("fields", DETAIL_FIELDS)])
                .await
                .map_err(|error| missing(error, key))?,
            Transport::Acli(acli) => {
                let out = acli
                    .run(args(&[
                        "jira", "workitem", "view", key, "--fields", "*all", "--json",
                    ]))
                    .await
                    .map_err(|error| missing(error, key))?;
                parse_json(&out)?
            }
        };
        let mut ticket = self
            .ticket(&value)
            .ok_or_else(|| anyhow!("Jira sent no ticket for {key}"))?;
        // acli's view may leave comments and attachments out: ask for them.
        if let Transport::Acli(acli) = self.transport {
            ticket.comments_unread = fields(&value).get("comment").is_none();
            if ticket.comments_unread
                && let Ok(out) = acli
                    .run(args(&[
                        "jira", "workitem", "comment", "list", "--key", key, "--limit", "100",
                        "--json",
                    ]))
                    .await
                && let Ok(value) = parse_json(&out)
            {
                ticket.comments_unread = false;
                ticket.comments = list_items(&value, &["comments", "values"])
                    .iter()
                    .map(comment)
                    .collect();
            }
            if fields(&value).get("attachment").is_none()
                && let Ok(out) = acli
                    .run(args(&[
                        "jira",
                        "workitem",
                        "attachment",
                        "list",
                        "--key",
                        key,
                        "--json",
                    ]))
                    .await
                && let Ok(value) = parse_json(&out)
            {
                ticket.attachments = list_items(&value, &["attachments", "values"])
                    .iter()
                    .map(|a| attachment(a, false))
                    .collect();
            }
        }
        Ok(ticket)
    }

    /// An attachment's bytes (REST only; never more than `ATTACHMENT_LIMIT`).
    pub(crate) async fn attachment(&self, id: &str) -> Result<Download> {
        if id.is_empty() || id.len() > 20 || !id.bytes().all(|b| b.is_ascii_digit()) {
            bail!("attachment id must be a number");
        }
        let Transport::Rest { site, api, auth } = self.transport else {
            bail!(
                "acli cannot download attachments; open it in Jira, or set a Jira API token to preview attachments here"
            );
        };
        let meta = self.rest(&format!("/attachment/{id}"), &[]).await?;
        let size = meta["size"].as_u64().unwrap_or_default();
        if size > ATTACHMENT_LIMIT {
            bail!(
                "the attachment is {} MiB; only files up to {} MiB open here",
                size / (1024 * 1024),
                ATTACHMENT_LIMIT / (1024 * 1024)
            );
        }
        // Never follow a URL Jira sends to another host with the token: Cloud
        // has a content endpoint on the site; Server's `content` link must be
        // on the site too.
        let content = match api {
            Api::Cloud => format!("{site}/rest/api/3/attachment/content/{id}"),
            Api::Server => {
                let link = meta["content"].as_str().unwrap_or_default();
                if !same_origin(site, link) {
                    bail!("Jira sent an attachment link outside {site}");
                }
                link.to_owned()
            }
        };
        let mut response = self
            .client
            .get(&content)
            .header("Authorization", auth)
            .send()
            .await
            .map_err(|error| anyhow!("Jira request failed: {error}"))?;
        let status = response.status();
        if !status.is_success() {
            bail!("Jira returned {status} for the attachment");
        }
        if response
            .content_length()
            .is_some_and(|len| len > ATTACHMENT_LIMIT)
        {
            bail!("the attachment is larger than Jira said");
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| anyhow!("Jira request failed: {error}"))?
        {
            if (bytes.len() + chunk.len()) as u64 > ATTACHMENT_LIMIT {
                bail!("the attachment is larger than Jira said");
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(Download {
            name: text(&meta, "filename"),
            mime_type: text(&meta, "mimeType"),
            bytes,
        })
    }

    /// One REST read under `/rest/api/<version>`. A 429 is waited out within
    /// [`READ_BUDGET`]; a longer wait is reported ([`Throttled`]).
    pub(super) async fn rest(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        let Transport::Rest { site, api, auth } = self.transport else {
            bail!(NEEDS_TOKEN);
        };
        let url = format!("{site}/rest/api/{}{path}", api.version());
        let started = tokio::time::Instant::now();
        let mut backoff = Duration::from_secs(1);
        let answer = loop {
            let left = READ_BUDGET.saturating_sub(started.elapsed());
            let request = self
                .client
                .get(&url)
                .query(query)
                .header("Authorization", auth)
                .header("Accept", "application/json")
                // The composer's menu waits on searches: fail well before an
                // attachment download would.
                .timeout(API_TIMEOUT.min(left));
            let answer = answer(request).await?;
            if answer.status != 429 {
                break answer;
            }
            let wait = answer.retry_after.unwrap_or(backoff);
            // Leave the next try time to answer.
            if started.elapsed() + wait > READ_BUDGET / 2 {
                return Err(anyhow!(Throttled(answer.retry_after)));
            }
            tokio::time::sleep(wait).await;
            backoff *= 2;
        };
        let body = answer.body;
        match answer.status.as_u16() {
            200..=299 => serde_json::from_str(&body)
                .map_err(|_| anyhow!("Jira returned a response that is not JSON")),
            401 => bail!(BAD_TOKEN),
            // Only Jira's own "no such issue" answer: a 404 page from a wrong
            // site or path is a configuration problem, not a missing ticket.
            404 if serde_json::from_str::<Value>(&body)
                .is_ok_and(|v| v["errorMessages"].is_array() || v["errors"].is_object()) =>
            {
                Err(anyhow!(NotFound(error_message(&body))))
            }
            400 => Err(anyhow!(BadRequest(error_message(&body)))),
            404 => {
                bail!("Jira returned 404 for {url}; check tickets.jira.site (and tickets.jira.api)")
            }
            _ => bail!("Jira returned {}: {}", answer.status, error_message(&body)),
        }
    }

    fn site_of(&self, issue: &Value) -> String {
        match self.transport {
            Transport::Rest { site, .. } => site.clone(),
            // acli knows its site; the issue's REST `self` link names it.
            Transport::Acli(_) => self.settings.site.clone().unwrap_or_else(|| {
                issue["self"]
                    .as_str()
                    .and_then(|link| link.split("/rest/").next())
                    .unwrap_or_default()
                    .to_owned()
            }),
        }
    }

    pub(super) fn summary(&self, issue: &Value) -> Option<Summary> {
        let key = key(issue["key"].as_str()?).ok()?;
        let site = self.site_of(issue);
        Some(summary(issue, key, &site))
    }

    fn ticket(&self, issue: &Value) -> Option<Ticket> {
        let summary = self.summary(issue)?;
        let site = summary
            .url
            .strip_suffix(&format!("/browse/{}", summary.key))
            .unwrap_or_default()
            .to_owned();
        let f = fields(issue);
        let downloadable = matches!(self.transport, Transport::Rest { .. });
        let comments_value = &f["comment"];
        let comments: Vec<Comment> = list_items(comments_value, &["comments"])
            .iter()
            .map(comment)
            .collect();
        let total = comments_value["total"].as_u64().unwrap_or(0) as usize;
        Some(Ticket {
            description: adf::body(&f["description"]),
            reporter: person(&f["reporter"]),
            created: text(f, "created"),
            labels: f["labels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|l| l.as_str().map(str::to_owned))
                .collect(),
            parent: f
                .get("parent")
                .filter(|p| p.is_object())
                .and_then(|p| summary_at(p, &site)),
            subtasks: f["subtasks"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| summary_at(s, &site))
                .collect(),
            comments_truncated: total > comments.len(),
            comments_unread: false,
            comments,
            attachments: f["attachment"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|a| attachment(a, downloadable))
                .collect(),
            summary,
        })
    }
}

/// One answer from Jira, read whole (up to [`RESPONSE_LIMIT`]).
pub(super) struct Answer {
    pub status: reqwest::StatusCode,
    /// The `Retry-After` header.
    pub retry_after: Option<Duration>,
    pub body: String,
}

/// Send a request and read its answer. The error keeps the `reqwest::Error`,
/// which says whether the request could have left this machine.
pub(super) async fn answer(request: reqwest::RequestBuilder) -> Result<Answer> {
    let failed = |error: reqwest::Error| {
        let message = format!("Jira request failed: {error}");
        anyhow::Error::new(error).context(message)
    };
    let mut response = request.send().await.map_err(failed)?;
    let status = response.status();
    let retry_after = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(retry_after);
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(failed)? {
        if bytes.len() + chunk.len() > RESPONSE_LIMIT {
            bail!(
                "Jira's answer is larger than {} MiB",
                RESPONSE_LIMIT / (1024 * 1024)
            );
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Answer {
        status,
        retry_after,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    })
}

/// `Retry-After`: seconds, or a date.
fn retry_after(value: &str) -> Option<Duration> {
    let value = value.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let at = chrono::DateTime::parse_from_rfc2822(value).ok()?;
    let wait = at.signed_duration_since(chrono::Utc::now());
    Some(wait.to_std().unwrap_or_default())
}

/// Jira is rate limiting this account; the wait it asked for, if it said.
#[derive(Debug)]
pub(super) struct Throttled(pub Option<Duration>);

impl std::fmt::Display for Throttled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Some(wait) => write!(
                f,
                "Jira is limiting requests; try again in {} seconds",
                wait.as_secs().max(1)
            ),
            None => write!(f, "Jira is limiting requests; try again in a minute"),
        }
    }
}

impl std::error::Error for Throttled {}

/// Jira refused the request itself: a search that names a ticket it does not
/// have, or that the user cannot see, is one.
#[derive(Debug)]
pub(super) struct BadRequest(String);

impl std::fmt::Display for BadRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Jira returned 400 Bad Request: {}", self.0)
    }
}

impl std::error::Error for BadRequest {}

/// Jira said 404 (or acli said the ticket does not exist).
#[derive(Debug)]
struct NotFound(String);

impl std::fmt::Display for NotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Jira returned 404 Not Found: {}", self.0)
    }
}

impl std::error::Error for NotFound {}

pub(super) fn is_missing(error: &anyhow::Error) -> bool {
    if error.downcast_ref::<NotFound>().is_some() {
        return true;
    }
    // acli has no status codes: only its "work item … does not exist" (or
    // Jira's own "Issue does not exist") counts.
    let text = error.to_string().to_ascii_lowercase();
    text.starts_with("acli failed:")
        && (text.contains("issue does not exist")
            || (text.contains("work item") && text.contains("does not exist")))
}

pub(super) fn missing(error: anyhow::Error, key: &str) -> anyhow::Error {
    if is_missing(&error) {
        anyhow!("Jira has no ticket {key}, or you cannot see it")
    } else {
        error
    }
}

fn same_origin(site: &str, link: &str) -> bool {
    let (Ok(site), Ok(link)) = (url::Url::parse(site), url::Url::parse(link)) else {
        return false;
    };
    site.origin() == link.origin() && link.path().starts_with(site.path().trim_end_matches('/'))
}

pub(super) fn args(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| (*p).to_owned()).collect()
}

pub(super) fn parse_json(out: &str) -> Result<Value> {
    serde_json::from_str(out.trim()).map_err(|_| anyhow!("acli returned output that is not JSON"))
}

/// The array in `value` itself or under one of `keys`.
pub(super) fn list_items(value: &Value, keys: &[&str]) -> Vec<Value> {
    if let Some(items) = value.as_array() {
        return items.clone();
    }
    keys.iter()
        .find_map(|k| value[*k].as_array().cloned())
        .unwrap_or_default()
}

/// Jira's error text: `errorMessages`, else `errors`, else an excerpt.
pub(super) fn error_message(body: &str) -> String {
    let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let mut messages: Vec<String> = value["errorMessages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m.as_str().map(str::to_owned))
        .collect();
    if let Some(errors) = value["errors"].as_object() {
        messages.extend(
            errors
                .values()
                .filter_map(|m| m.as_str().map(str::to_owned)),
        );
    }
    if messages.is_empty() {
        body.chars().take(200).collect()
    } else {
        messages.join("; ")
    }
}

/// An issue's fields: under `fields` in Jira's REST shape, or the object
/// itself when a CLI flattens them.
pub(super) fn fields(issue: &Value) -> &Value {
    if issue["fields"].is_object() {
        &issue["fields"]
    } else {
        issue
    }
}

pub(super) fn text(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or_default().trim().to_owned()
}

/// A user field: an object with `displayName`, or plain text.
pub(super) fn person(value: &Value) -> String {
    match value {
        Value::String(name) => name.trim().to_owned(),
        Value::Object(_) => ["displayName", "name", "emailAddress"]
            .into_iter()
            .map(|k| text(value, k))
            .find(|t| !t.is_empty())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// A named field (`status`, `issuetype`, `priority`): `{name}` or text.
pub(super) fn named(value: &Value) -> String {
    match value {
        Value::String(name) => name.trim().to_owned(),
        _ => text(value, "name"),
    }
}

pub(super) fn category(status: &Value) -> StatusCategory {
    let key = status["statusCategory"]["key"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    match key.as_str() {
        "done" => StatusCategory::Done,
        "indeterminate" => StatusCategory::InProgress,
        "new" | "undefined" => StatusCategory::Todo,
        // A CLI's flattened status: guess from the name.
        _ => {
            let name = named(status).to_ascii_lowercase();
            if ["done", "closed", "resolved", "complete"]
                .iter()
                .any(|n| name.contains(n))
            {
                StatusCategory::Done
            } else if ["progress", "review", "doing", "testing"]
                .iter()
                .any(|n| name.contains(n))
            {
                StatusCategory::InProgress
            } else {
                StatusCategory::Todo
            }
        }
    }
}

fn summary(issue: &Value, key: String, site: &str) -> Summary {
    let f = fields(issue);
    Summary {
        provider: "jira".into(),
        url: if site.is_empty() {
            String::new()
        } else {
            format!("{site}/browse/{key}")
        },
        key,
        title: text(f, "summary"),
        status: named(&f["status"]),
        status_category: category(&f["status"]),
        issue_type: named(&f["issuetype"]),
        priority: named(&f["priority"]),
        assignee: person(&f["assignee"]),
        updated: text(f, "updated"),
    }
}

fn summary_at(issue: &Value, site: &str) -> Option<Summary> {
    let key = key(issue["key"].as_str()?).ok()?;
    Some(summary(issue, key, site))
}

pub(super) fn comment(value: &Value) -> Comment {
    Comment {
        id: match &value["id"] {
            Value::Number(n) => n.to_string(),
            other => other.as_str().unwrap_or_default().to_owned(),
        },
        author: person(&value["author"]),
        body: adf::body(&value["body"]),
        created: text(value, "created"),
    }
}

fn attachment(value: &Value, downloadable: bool) -> Attachment {
    let id = match &value["id"] {
        Value::Number(n) => n.to_string(),
        other => other.as_str().unwrap_or_default().to_owned(),
    };
    Attachment {
        downloadable: downloadable && !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()),
        id,
        name: [text(value, "filename"), text(value, "name")]
            .into_iter()
            .find(|n| !n.is_empty())
            .unwrap_or_else(|| "attachment".into()),
        mime_type: text(value, "mimeType"),
        size: value["size"].as_u64().unwrap_or_default(),
        author: person(&value["author"]),
        created: text(value, "created"),
        url: text(value, "content"),
    }
}

/// What `#…` in the composer looks for, as Jira understands it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Query {
    /// Nothing typed: my open tickets and what I looked at lately.
    Recent,
    /// `PROJ-123`.
    Key(String),
    /// `123`: that number in each configured project, and recent tickets
    /// whose number starts with it.
    Number(String),
    /// Words of a title.
    Text(String),
}

impl Query {
    pub(crate) fn parse(raw: &str) -> Self {
        let raw = raw.trim().trim_start_matches('#');
        if raw.is_empty() {
            Query::Recent
        } else if let Ok(key) = key(raw) {
            Query::Key(key)
        } else if raw.len() <= 10 && raw.bytes().all(|b| b.is_ascii_digit()) {
            Query::Number(raw.trim_start_matches('0').to_owned())
        } else {
            Query::Text(raw.chars().take(200).collect())
        }
    }
}

/// The JQL for recent tickets.
pub(crate) fn recent_jql(settings: &Settings) -> String {
    format!(
        "(assignee = currentUser() AND statusCategory != Done OR issuekey in issueHistory()){} ORDER BY updated DESC",
        settings.project_clause(" AND ")
    )
}

/// The JQL for title words: Lucene's special characters are dropped (they
/// would make Jira reject the query), and the last word matches as a prefix.
pub(crate) fn text_jql(settings: &Settings, words: &str) -> Option<String> {
    let cleaned: String = words
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == ' ' || c == '_' || c == '.' {
                c
            } else {
                ' '
            }
        })
        .collect();
    // AND, OR and NOT are operators to Jira's text search; lower case they
    // are plain words.
    let words: Vec<String> = cleaned
        .split_whitespace()
        .map(|w| match w {
            "AND" | "OR" | "NOT" => w.to_ascii_lowercase(),
            _ => w.to_owned(),
        })
        .collect();
    if words.is_empty() {
        return None;
    }
    let mut term = words.join(" ");
    if words.last().is_some_and(|w| w.len() >= 2) {
        term.push('*');
    }
    Some(format!(
        "summary ~ \"{term}\"{} ORDER BY updated DESC",
        settings.project_clause(" AND ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keys_are_upper_cased_and_checked() {
        assert_eq!(key(" proj-12 ").unwrap(), "PROJ-12");
        assert_eq!(key("A_B2-1").unwrap(), "A_B2-1");
        for bad in ["PROJ-0", "PROJ-", "1PROJ-2", "PROJ-12/../x", "PROJ 12", ""] {
            assert!(key(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn settings_read_and_report_problems() {
        let config = json!({"tickets": {"jira": {
            "site": "acme.atlassian.net/",
            "email": " me@acme.test ",
            "tokenFile": "~/.config/jira-token",
            "projects": ["proj", "ops", "bad key", "PROJ"],
            "api": "sideways",
        }}});
        let settings = Settings::read(&config, Some(Path::new("/home/me")));
        assert_eq!(settings.site.as_deref(), Some("https://acme.atlassian.net"));
        assert_eq!(settings.email.as_deref(), Some("me@acme.test"));
        assert_eq!(
            settings.token_file,
            Some(PathBuf::from("/home/me/.config/jira-token"))
        );
        assert_eq!(settings.projects, ["PROJ", "OPS"]);
        assert_eq!(settings.problems.len(), 2, "{:?}", settings.problems);
        assert_eq!(settings.api("https://acme.atlassian.net"), Api::Cloud);
        assert_eq!(settings.api("https://jira.corp.test/jira"), Api::Server);
        assert_eq!(
            settings.mine(),
            "assignee = currentUser() AND statusCategory != Done AND project in (\"PROJ\", \"OPS\") ORDER BY updated DESC"
        );
    }

    #[test]
    fn sites_must_be_https_unless_local() {
        assert_eq!(
            site_url("https://jira.corp.test:8443/jira/").unwrap(),
            "https://jira.corp.test:8443/jira"
        );
        assert_eq!(
            site_url("http://localhost:8080").unwrap(),
            "http://localhost:8080"
        );
        assert!(site_url("http://jira.corp.test").is_err());
        assert!(site_url("https://me:pw@jira.corp.test").is_err());
        assert!(site_url("ftp://jira.corp.test").is_err());
    }

    #[test]
    fn queries_classify_and_text_is_escaped() {
        assert_eq!(Query::parse("#"), Query::Recent);
        assert_eq!(Query::parse("#proj-7"), Query::Key("PROJ-7".into()));
        assert_eq!(Query::parse("042"), Query::Number("42".into()));
        assert_eq!(Query::parse("login bug"), Query::Text("login bug".into()));
        let settings = Settings::default();
        assert_eq!(
            text_jql(&settings, "fix \"login\" (oauth)").unwrap(),
            "summary ~ \"fix login oauth*\" ORDER BY updated DESC"
        );
        assert_eq!(text_jql(&settings, "\"()"), None);
    }

    #[test]
    fn server_attachment_links_stay_on_the_site() {
        assert!(same_origin(
            "https://jira.corp.test/jira",
            "https://jira.corp.test/jira/secure/attachment/1/a.png"
        ));
        assert!(!same_origin(
            "https://jira.corp.test/jira",
            "https://evil.test/jira/secure/attachment/1/a.png"
        ));
        assert!(!same_origin(
            "https://jira.corp.test/jira",
            "https://jira.corp.test/other/1"
        ));
    }

    #[test]
    fn flat_cli_shapes_map_like_rest() {
        let flat = json!({"key": "PROJ-3", "summary": "Flat", "status": "In Progress",
            "assignee": "Ada", "issuetype": "Bug"});
        let row = summary(&flat, "PROJ-3".into(), "https://acme.atlassian.net");
        assert_eq!(row.title, "Flat");
        assert_eq!(row.status, "In Progress");
        assert_eq!(row.status_category, StatusCategory::InProgress);
        assert_eq!(row.assignee, "Ada");
        assert_eq!(row.url, "https://acme.atlassian.net/browse/PROJ-3");
    }
}
