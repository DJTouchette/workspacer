//! Tickets from the user's issue trackers, as they signed in to them: Jira
//! (`tickets.jira` in config.yaml, see `jira`) and the issues of repositories
//! on GitHub (`tickets.github`, see `github`), GitLab and Gitea
//! (`tickets.gitlab`, `tickets.gitea`, see `forge`).
//! `tracker` is what they have in common, and how a key says which it is on.
//! Bus methods:
//!
//! - `tickets.providers` — each tracker's transport, site and sign-in state
//! - `tickets.mine {limit?}` — open tickets assigned to the user
//! - `tickets.search {query, limit?}` — for the composer's `#` menu: a key
//!   (`PROJ-12`, `owner/repo#12`), a number (`12`, tried in each configured project), title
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
mod forge;
mod forms;
mod github;
pub(crate) mod jira;
pub(crate) mod ledger;
pub(crate) mod markdown;
pub(crate) mod model;
pub(crate) mod proposals;
pub(crate) mod tracker;
pub(crate) mod write;

use crate::runtime::params::lenient;
use crate::services::workspace::{
    pull_requests::{credentials::Credentials, remote::Kind},
    servers,
};
use crate::{Caller, Registrar};
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use forge::Forge;
use forms::Answers;
use github::Github;
use jira::{Jira, Settings, Transport};
use ledger::Ledger;
use model::{List, Summary};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{future::Future, path::PathBuf, sync::Arc, time::Duration};
use tracker::{Query, TicketProvider, Tracker, TrackerId, with_tracker};
use workspacer_kernel::methods;
use write::Write;

/// Rows a list answers with when the caller does not say.
const DEFAULT_LIMIT: usize = 50;
/// How long reading the listed repositories may take in a test of a git server:
/// the client waits 90 seconds for the whole answer.
const REPOSITORIES_WITHIN: Duration = Duration::from_secs(40);

/// How long Jira may take to say whether it has a ticket.
const PAGE_WITHIN: Duration = Duration::from_secs(30);

/// The trackers whose tickets are the issues of repositories the user listed.
const REPOSITORIES: [TrackerId; 3] = [TrackerId::Gitlab, TrackerId::Gitea, TrackerId::Github];

pub(crate) struct Service {
    client: reqwest::Client,
    /// Sends writes (see [`write::client`]).
    writer: reqwest::Client,
    /// The changes made here.
    pub(crate) ledger: Ledger,
    config: Option<Arc<crate::services::shell::config::Config>>,
    home: Option<PathBuf>,
    /// GitHub's sign-in, shared with pull requests.
    credentials: Arc<Credentials>,
    /// Tests: fixed settings and transport instead of config and this
    /// machine's environment.
    fixed: Option<(Settings, Arc<Transport>)>,
}

/// Whether `url` is a page of `site`.
fn under(site: &str, url: &str) -> bool {
    url.strip_prefix(site)
        .is_some_and(|rest| rest.starts_with('/'))
}

impl Service {
    pub(crate) fn new(
        config: Arc<crate::services::shell::config::Config>,
        home: Option<PathBuf>,
        config_dir: &std::path::Path,
        credentials: Arc<Credentials>,
    ) -> Self {
        Self {
            client: client(),
            writer: write::client(),
            ledger: Ledger::open(Some(config_dir.join("ticket-writes.json"))),
            config: Some(config),
            home,
            credentials,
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
            credentials: Arc::new(Credentials::fixed(Default::default())),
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

    fn forge(&self, on: TrackerId) -> forge::Settings {
        let config = self.config.as_ref().map(|c| c.get()).unwrap_or_default();
        self.forge_in(&config, on)
    }

    fn forge_in(&self, config: &Value, on: TrackerId) -> forge::Settings {
        let mut settings = forge::Settings::read(config, on, self.home.as_deref());
        // A key does not say which server it is on: the first has it.
        for first in REPOSITORIES.into_iter().take_while(|first| *first != on) {
            if settings.projects.is_empty() {
                break;
            }
            let others = forge::Settings::read(config, first, None);
            settings.projects.retain(|project| {
                let twice = others.lists(project).is_some();
                if twice {
                    settings.problems.push(format!(
                        "tickets.{}.projects: {project} is also in tickets.{}.projects, which it is read from",
                        on.id(),
                        first.id()
                    ));
                }
                !twice
            });
        }
        if settings.server.is_none() && settings.problems.is_empty() {
            settings.problems.push(forge::hint(on));
        }
        settings
    }

    /// The trackers the user set up. Jira may also be reached without any
    /// settings (acli), so it is left out only for somebody who uses another
    /// and shows no sign of using it.
    fn trackers(&self) -> Vec<TrackerId> {
        let mut found: Vec<TrackerId> = REPOSITORIES
            .into_iter()
            .filter(|on| !self.forge(*on).projects.is_empty())
            .collect();
        if found.is_empty() || self.fixed.is_some() || self.uses_jira() {
            found.insert(0, TrackerId::Jira);
        }
        found
    }

    fn uses_jira(&self) -> bool {
        self.settings() != Settings::default()
            || crate::services::shell::provider_utilities::tools::on_path("acli").is_some()
    }

    /// The tracker `subject` (a checked key or project) is on, and how it
    /// spells it.
    fn route(&self, subject: &str) -> Result<(TrackerId, String)> {
        if !subject.contains('/') {
            return Ok((TrackerId::Jira, subject.to_owned()));
        }
        let (project, number) = match subject.split_once('#') {
            Some((project, number)) => (project, format!("#{number}")),
            None => (subject, String::new()),
        };
        for on in REPOSITORIES {
            if let Some(known) = self.forge(on).lists(project) {
                return Ok((on, format!("{known}{number}")));
            }
        }
        bail!(
            "{project} is not one of the repositories whose issues are tickets here; the user can add it in Settings, or to tickets.github.projects (or tickets.gitlab, tickets.gitea) in config.yaml"
        )
    }

    /// The page of the ticket `key`, if it is known to be there. Linear's keys
    /// look like Jira's: where the settings do not list the project, Jira is
    /// asked for the ticket.
    pub(crate) async fn page(&self, key: &str) -> Option<String> {
        let (on, key) = self.route(&tracker::key(key).ok()?).ok()?;
        if on != TrackerId::Jira {
            return Some(on.page(&self.forge(on).site().ok()?, &key));
        }
        let settings = self.settings();
        let site = settings.site?;
        let (project, _) = key.rsplit_once('-')?;
        if !settings.projects.iter().any(|listed| listed == project) {
            let found = async {
                let tracker = self.tracker(on).await?;
                with_tracker!(&tracker, |t| t.find(&key).await)
            };
            let found = tokio::time::timeout(PAGE_WITHIN, found).await;
            match found {
                Ok(Ok(Some(_))) => {}
                Ok(Ok(None)) => return None,
                Ok(Err(error)) => {
                    tracing::debug!(%key, %error, "Jira could not say whether it has a ticket");
                    return None;
                }
                Err(_) => return None,
            }
        }
        Some(on.page(&site, &key))
    }

    /// The key of the ticket a session has attached, if its changes are read
    /// from `on`: its web address must be on the configured site, and only
    /// Jira's keys are known without one.
    pub(crate) fn watched(
        &self,
        on: TrackerId,
        site: Option<&str>,
        key: &str,
        url: Option<&str>,
    ) -> Option<String> {
        let on_site = |url: &str| site.is_none_or(|site| under(site, url));
        if on == TrackerId::Jira {
            return (!key.contains('/') && url.is_none_or(on_site)).then(|| key.to_owned());
        }
        let (found, key) = self.route(key).ok().filter(|_| key.contains('/'))?;
        (found == on && site.is_some() && url.is_some_and(on_site)).then_some(key)
    }

    /// For each ticket (key and web address) sessions have attached, whether
    /// its changes are read at all: links to other people's issues are
    /// attached too. Every session row asks, so the settings are read once.
    pub(crate) fn follows(&self, tickets: &[(String, Option<String>)]) -> Vec<bool> {
        let listed = |key: &str| key.contains('/');
        let forges = if tickets.iter().any(|(key, _)| listed(key)) {
            let config = self.config.as_ref().map(|c| c.get()).unwrap_or_default();
            REPOSITORIES
                .map(|on| self.forge_in(&config, on))
                .into_iter()
                .collect()
        } else {
            Vec::new()
        };
        tickets
            .iter()
            .map(|(key, url)| {
                // Jira's keys are taken without a look at its settings.
                if !listed(key) {
                    return true;
                }
                let project = key.split_once('#').map_or(key.as_str(), |(p, _)| p);
                let forge = forges.iter().find(|forge| forge.lists(project).is_some());
                let site = forge.and_then(|forge| forge.site().ok());
                site.zip(url.as_deref())
                    .is_some_and(|(site, url)| under(&site, url))
            })
            .collect()
    }

    /// `write`, checked and spelled as its tracker does.
    fn checked(&self, write: Write) -> Result<(TrackerId, Write)> {
        let mut write = write.checked()?;
        let (on, subject) = self.route(write.subject())?;
        match &mut write {
            Write::Comment { key, .. } | Write::Transition { key, .. } => *key = subject,
            Write::Create { project, .. } => *project = subject,
        }
        Ok((on, write))
    }

    /// A tracker as its settings say, read afresh each call so a changed
    /// config or token file applies at once. Reads the token file and may
    /// look for acli on PATH, off the async threads.
    async fn tracker(&self, on: TrackerId) -> Result<Tracker> {
        let client = self.client.clone();
        if let (TrackerId::Jira, Some((settings, transport))) = (on, &self.fixed) {
            return Ok(Tracker::Jira(Jira {
                client,
                settings: settings.clone(),
                transport: transport.clone(),
            }));
        }
        if on == TrackerId::Jira {
            let settings = self.settings();
            return tokio::task::spawn_blocking(move || {
                Ok(Tracker::Jira(Jira {
                    client,
                    transport: Arc::new(jira::transport(&settings)?),
                    settings,
                }))
            })
            .await?;
        }
        let settings = self.forge(on);
        if on == TrackerId::Github {
            let site = settings.site()?;
            let host = settings.server.context("no server")?.host;
            let auth = self.credentials.get(Kind::Github, &host).await?;
            return Ok(Tracker::Github(Github {
                client,
                credentials: self.credentials.clone(),
                host,
                site,
                projects: settings.projects,
                auth: std::sync::Mutex::new(auth),
            }));
        }
        tokio::task::spawn_blocking(move || {
            let site = settings.site()?;
            let server = settings.server.as_ref().context("no server")?;
            Ok(Tracker::Forge(Forge {
                client,
                on,
                site,
                token: servers::token(server)?,
                projects: settings.projects,
            }))
        })
        .await?
    }

    /// The tracker a ticket is on, and how it spells its key.
    async fn on(&self, key: &str) -> Result<(Tracker, String)> {
        let (on, key) = self.route(&tracker::key(key)?)?;
        Ok((self.tracker(on).await?, key))
    }

    /// The same for a project.
    async fn on_project(&self, project: &str) -> Result<(Tracker, String)> {
        let (on, project) = self.route(&tracker::project(project)?)?;
        Ok((self.tracker(on).await?, project))
    }

    /// `tickets.providers`: one entry per tracker. Never fails: problems are
    /// in the value. `canWrite` says whether the caller may change tickets
    /// here, and `writeProblem` why not.
    async fn providers(&self, caller: &Caller) -> Value {
        let trackers = self.trackers();
        let entries = trackers.iter().map(|on| self.provider(*on, caller));
        json!(futures_util::future::join_all(entries).await)
    }

    /// `tickets.providers {servers: true}`, for Settings' test button: the
    /// GitLab and Gitea servers that are set up, whether or not their issues
    /// are tickets, and GitHub when some of its are, with the listed
    /// repositories that cannot be read among the problems.
    async fn git_servers(&self, caller: &Caller) -> Result<Value> {
        if !write::owns(caller) {
            bail!("Only the server's owner can test its git servers.");
        }
        let config = self.config.as_ref().map(|c| c.get()).unwrap_or_default();
        let set_up = |on: &TrackerId| {
            let server = match on {
                TrackerId::Github => Ok(None),
                _ => servers::read(&config, forge::kind(*on), self.home.as_deref()),
            };
            let projects = config["tickets"][on.id()]["projects"].as_array();
            !matches!(server, Ok(None)) || projects.is_some_and(|p| !p.is_empty())
        };
        let entries = REPOSITORIES
            .into_iter()
            .filter(set_up)
            .map(|on| async move {
                let mut entry = self.provider(on, caller).await;
                if entry["signedIn"] == true
                    && let Ok(tracker) = self.tracker(on).await
                    && let Some(problems) = entry["problems"].as_array_mut()
                {
                    // One slow server must not cost the answer about the other.
                    let read = tokio::time::timeout(REPOSITORIES_WITHIN, async {
                        match &tracker {
                            Tracker::Jira(_) => Vec::new(),
                            Tracker::Forge(server) => server.unreadable().await,
                            Tracker::Github(github) => github.unreadable().await,
                        }
                    });
                    let unreadable = read.await.unwrap_or_else(|_| {
                        vec![format!(
                            "{} took too long to say which repositories it can read",
                            on.label()
                        )]
                    });
                    problems.extend(unreadable.into_iter().map(Value::from));
                }
                entry
            });
        Ok(json!(futures_util::future::join_all(entries).await))
    }

    async fn provider(&self, on: TrackerId, caller: &Caller) -> Value {
        let (site, projects, problems, install) = match on {
            TrackerId::Jira => {
                let settings = self.settings();
                (
                    settings.site,
                    settings.projects,
                    settings.problems,
                    jira::INSTALL_HINT.to_owned(),
                )
            }
            _ => {
                let settings = self.forge(on);
                (
                    settings.site().ok(),
                    settings.projects,
                    settings.problems,
                    forge::hint(on),
                )
            }
        };
        let mut value = json!({
            "id": on.id(),
            "label": on.label(),
            "site": site,
            "projects": projects,
            "problems": problems,
            "install": install,
        });
        let tracker = match self.tracker(on).await {
            Ok(tracker) => tracker,
            Err(error) => {
                value["available"] = json!(false);
                value["signedIn"] = json!(false);
                value["error"] = json!(error.to_string());
                return value;
            }
        };
        value["available"] = json!(true);
        let (transport, attachments) = match &tracker {
            Tracker::Jira(jira) => (
                jira.transport.id(),
                matches!(*jira.transport, Transport::Rest { .. }),
            ),
            Tracker::Forge(_) => ("token", false),
            Tracker::Github(_) => ("gh", false),
        };
        value["transport"] = json!(transport);
        value["attachments"] = json!(attachments);
        let problem = if !write::owns(caller) {
            Some("Only the server's owner can change tickets.".to_owned())
        } else {
            with_tracker!(&tracker, |t| t.writable())
                .err()
                .map(|error| error.to_string())
        };
        value["canWrite"] = json!(problem.is_none());
        if let Some(problem) = problem {
            value["writeProblem"] = json!(problem);
        }
        match with_tracker!(&tracker, |t| t.whoami().await) {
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
        value
    }

    /// The trackers [`Self::mine`] asks, as a ticket's `provider` names them.
    pub(crate) fn tracker_ids(&self) -> Vec<String> {
        let trackers = self.trackers().into_iter();
        trackers.map(|on| on.id().to_owned()).collect()
    }

    pub(crate) async fn mine(&self, limit: usize) -> Result<List> {
        self.gather(limit, None).await
    }

    pub(crate) async fn search(&self, query: &str, limit: usize) -> Result<List> {
        let limit = limit.clamp(1, jira::MAX_LIMIT);
        let query = Query::parse(query);
        if let Query::Key(key) = &query {
            let (tracker, key) = self.on(key).await?;
            return with_tracker!(&tracker, |t| t.look_up(&Query::Key(key), limit).await);
        }
        self.gather(limit, Some(&query)).await
    }

    /// What `query` finds (`None`: the user's own open tickets) on every
    /// tracker. One that cannot be asked does not hide the others' answers.
    async fn gather(&self, limit: usize, query: Option<&Query>) -> Result<List> {
        let trackers = self.trackers();
        let several = trackers.len() > 1;
        let reads = trackers.into_iter().map(|on| async move {
            let tracker = self.tracker(on).await?;
            with_tracker!(&tracker, |t| match query {
                None => t.mine(limit).await,
                Some(query) => t.look_up(query, limit).await,
            })
            .map_err(|error| match several {
                // It says so itself in most of its messages, not in all.
                true if !error.to_string().contains(on.label()) => {
                    error.context(format!("{} could not be asked", on.label()))
                }
                _ => error,
            })
        });
        let mut lists = Vec::new();
        let mut problems = Vec::new();
        for read in futures_util::future::join_all(reads).await {
            match read {
                Ok(list) => lists.push(list),
                Err(error) => problems.push(error),
            }
        }
        if lists.is_empty() && !problems.is_empty() {
            return Err(problems.remove(0));
        }
        if !several {
            return Ok(lists.pop().unwrap_or_default());
        }
        // A tracker that answered may still miss some of its repositories.
        let partly = lists.iter_mut().filter_map(|list| list.problem.take());
        let mut unread: Vec<String> = partly.collect();
        unread.extend(problems.iter().map(|error| format!("{error:#}")));
        let mut all = List {
            truncated: lists.iter().any(|list| list.truncated),
            problem: (!unread.is_empty()).then(|| unread.join("; ")),
            tickets: lists.into_iter().flat_map(|list| list.tickets).collect(),
        };
        // A number's exact hits stay before what only starts with it.
        let exact = |ticket: &Summary| match query {
            Some(Query::Number(number)) => {
                ticket.key.rsplit(['-', '#']).next() == Some(number.as_str())
            }
            _ => false,
        };
        newest_first(&mut all.tickets);
        all.tickets.sort_by_key(|ticket| !exact(ticket));
        all.truncated |= all.tickets.len() > limit;
        all.tickets.truncate(limit);
        Ok(all)
    }

    pub(crate) async fn get(&self, key: &str) -> Result<model::Ticket> {
        let (tracker, key) = self.on(key).await?;
        with_tracker!(&tracker, |t| t.get(&key).await)
    }

    async fn transitions(&self, key: &str) -> Result<Value> {
        let (tracker, key) = self.on(key).await?;
        with_tracker!(&tracker, |t| {
            t.writable()?;
            Ok(json!({
                "key": key,
                "url": t.page(&key),
                "transitions": t.moves(&key).await?,
            }))
        })
    }

    async fn projects(&self, query: &str) -> Result<Value> {
        let mut projects = Vec::new();
        let (mut truncated, mut failed) = (false, None);
        for on in self.trackers() {
            let read = async {
                let tracker = self.tracker(on).await?;
                with_tracker!(&tracker, |t| t.projects(query).await)
            };
            match read.await {
                Ok((found, more)) => {
                    projects.extend(found);
                    truncated |= more;
                }
                // Another tracker's projects can still be picked.
                Err(error) => failed = failed.or(Some(error)),
            }
        }
        match failed {
            Some(error) if projects.is_empty() => Err(error),
            _ => Ok(json!({"projects": projects, "truncated": truncated})),
        }
    }

    async fn issue_types(&self, project: &str) -> Result<Value> {
        let (tracker, project) = self.on_project(project).await?;
        let types = with_tracker!(&tracker, |t| t.issue_types(&project).await)?;
        Ok(json!({"project": project, "issueTypes": types}))
    }

    async fn create_fields(&self, project: &str, issue_type: &str) -> Result<Value> {
        let (tracker, project) = self.on_project(project).await?;
        let form = with_tracker!(&tracker, |t| t.create_form(&project, issue_type).await)?;
        Ok(json!(form))
    }

    async fn attachment(&self, id: &str) -> Result<Value> {
        // Only Jira's can be fetched; the others' open in the browser.
        let Tracker::Jira(jira) = self.tracker(TrackerId::Jira).await? else {
            bail!("this attachment opens in the browser");
        };
        let download = jira.attachment(id.trim()).await?;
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

/// The most recently changed first, whatever way each tracker writes times.
fn newest_first(tickets: &mut [Summary]) {
    tickets.sort_by_key(|ticket| std::cmp::Reverse(changes::time(&ticket.updated).unwrap_or(0)));
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        // Attachments can take a while; API calls have their own, shorter
        // limit (tracker::read).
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
    registrar.typed(methods::TICKETS_PROVIDERS, move |caller, p: Providers| {
        let service = providers.clone();
        async move {
            if p.servers == Some(true) {
                return service.git_servers(&caller).await;
            }
            Ok(service.providers(&caller).await)
        }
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

/// `tickets.providers { servers? }`: with it, the user's git servers.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Providers {
    #[serde(deserialize_with = "lenient")]
    servers: Option<bool>,
}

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
pub(crate) mod forge_tests;
#[cfg(test)]
mod github_tests;
#[cfg(test)]
mod proposal_tests;
#[cfg(test)]
pub(crate) mod tests;
#[cfg(test)]
mod write_tests;
