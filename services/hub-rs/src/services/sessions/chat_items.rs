//! What the hub adds to a session's saved chat: a board an agent published, a
//! pull request or ticket that was made or attached, and an agent started from
//! the chat (`contracts/schemas/chat-item.schema.json`).
//!
//! [`ChatItems::put`] never waits and never fails: what was done is done,
//! whether or not the chat could be told. One worker hands the items to the
//! engine (`POST /sessions/:id/items`) in the order they came. The engine drops
//! repeats, so a writer says what happened each time it does.
//!
//! A session of another machine has its chat there: nothing is written for it.
use super::{
    service::segment,
    session_references::{Kind, Reference},
};
use crate::services::workspace::{
    pull_requests::{
        Service as PullRequests,
        remote::{Kind as Host, PrRef, parse_pull_request},
    },
    tickets::Service as Tickets,
};
use anyhow::Result;
use claudemon::daemon::embedded::{Command, CommandRejected, EmbeddedClient};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::mpsc, task::JoinHandle};
use workspacer_kernel::web_refs::{pull_request_id, ticket_at, ticket_id};

/// Items that wait for the engine. Past it they are dropped.
const QUEUE: usize = 512;
/// How long to wait before each further try: a session that only just started
/// may not be known yet.
const RETRIES: [Duration; 2] = [Duration::from_millis(250), Duration::from_secs(1)];

/// How long the hub's stop waits for what is queued.
const CLOSING: Duration = Duration::from_secs(2);

type Post = Box<dyn Fn(String, Value) -> BoxFuture<'static, Result<Value>> + Send>;
type Queued = (String, Value);

/// The way into the sessions' chats. The default one leads nowhere: a hub
/// without an engine.
#[derive(Default)]
pub(crate) struct ChatItems {
    queue: Option<mpsc::Sender<Queued>>,
    /// Until [`ChatItems::start`].
    waiting: Mutex<Option<(mpsc::Receiver<Queued>, Post)>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    /// Where the page of a ticket is that was named by its key alone.
    tickets: Option<Arc<Tickets>>,
    pull_requests: Option<Arc<PullRequests>>,
}

impl ChatItems {
    pub(crate) fn open(
        engine: Option<EmbeddedClient>,
        tickets: Option<Arc<Tickets>>,
        pull_requests: Option<Arc<PullRequests>>,
    ) -> Arc<Self> {
        let post = engine.map(|engine| -> Post {
            Box::new(move |path, payload| {
                let engine = engine.clone();
                Box::pin(async move {
                    engine
                        .request(Command::Request {
                            method: "POST".into(),
                            path,
                            payload: Some(payload),
                        })
                        .await
                })
            })
        });
        let (queue, waiting) = match post {
            Some(post) => {
                let (queue, waiting) = mpsc::channel(QUEUE);
                (Some(queue), Some((waiting, post)))
            }
            None => (None, None),
        };
        Arc::new(Self {
            queue,
            waiting: Mutex::new(waiting),
            worker: Default::default(),
            tickets,
            pull_requests,
        })
    }

    /// One that only keeps what is put, for a test to read.
    #[cfg(test)]
    pub(crate) fn kept(
        tickets: Option<Arc<Tickets>>,
        pull_requests: Option<Arc<PullRequests>>,
    ) -> (Arc<Self>, mpsc::Receiver<Queued>) {
        let (queue, kept) = mpsc::channel(QUEUE);
        let items = Self {
            queue: Some(queue),
            tickets,
            pull_requests,
            ..Default::default()
        };
        (Arc::new(items), kept)
    }

    pub(crate) fn start(&self) {
        let Some((waiting, post)) = self.waiting.lock().unwrap().take() else {
            return;
        };
        *self.worker.lock().unwrap() = Some(tokio::spawn(deliver(waiting, post)));
    }

    /// What waits still gets in, as far as that is quick.
    pub(crate) async fn close(&self) {
        let worker = self.worker.lock().unwrap().take();
        let (Some(queue), Some(mut worker)) = (&self.queue, worker) else {
            return;
        };
        // No session has this name: the worker ends at it.
        let all_in = async {
            let _ = queue.send((String::new(), Value::Null)).await;
            let _ = (&mut worker).await;
        };
        if tokio::time::timeout(CLOSING, all_in).await.is_err() {
            worker.abort();
        }
    }

    /// Add `item` to the chat of `session`, in a moment.
    pub(crate) fn put(&self, session: &str, item: Value) {
        // Not `hub:<name>/<id>` or `paired:<id>`.
        if segment(session).is_err() {
            return;
        }
        if let Some(queue) = &self.queue
            && queue.try_send((session.to_owned(), item)).is_err()
        {
            tracing::warn!(%session, "an item of a chat was dropped: too many wait");
        }
    }

    /// Say that `reference` was attached to `session`, which works in `cwd`. A
    /// plain link is no item, and neither is what has no page:
    /// the schema wants an address to open. So these are left out:
    /// - a pull request named by its key alone;
    /// - a Linear key, and a Jira key where no site is set up, or where its
    ///   project is not listed in the settings and Jira does not have the ticket
    ///   or cannot be asked;
    /// - `#12` outside a repository, or in one of Azure DevOps;
    /// - `owner/name#12` of a repository that is neither the folder's nor listed
    ///   in the settings: it may be on any server.
    pub(crate) fn attached(
        self: &Arc<Self>,
        session: &str,
        reference: &Reference,
        cwd: Option<&Path>,
        by: Value,
    ) {
        let title = reference.title.as_deref();
        match (reference.kind, reference.url.as_deref()) {
            (Kind::Ticket, Some(url)) => {
                if let Some(item) = ticket(url, Some(&reference.key), title, by) {
                    self.put(session, item);
                }
            }
            (Kind::PullRequest, Some(url)) => {
                // A server of the company's is known by the project's settings.
                let host = self.pull_requests.as_ref().zip(cwd);
                let host = host.and_then(|(prs, cwd)| prs.project_git(cwd).provider);
                if let Some(pr) = parse_pull_request(url, host) {
                    self.put(session, pull_request(&pr, title, "attached", by));
                }
            }
            (Kind::Ticket, None) if self.queue.is_some() => {
                let (items, session) = (self.clone(), session.to_owned());
                let (reference, cwd) = (reference.clone(), cwd.map(Path::to_path_buf));
                let attached_at = now();
                // Jira is asked for the ticket, or git for the folder's repository.
                tokio::spawn(async move {
                    let (key, title) = (&reference.key, reference.title.as_deref());
                    if let Some(url) = items.page(key, cwd).await
                        && let Some(mut item) = ticket(&url, Some(key), title, by)
                    {
                        item["timestamp"] = attached_at.into();
                        items.put(&session, item);
                    }
                });
            }
            _ => {}
        }
    }

    /// The page of the ticket `key`, as the settings and the repository in
    /// `cwd` have it. Only Jira may be asked over the network.
    async fn page(&self, key: &str, cwd: Option<PathBuf>) -> Option<String> {
        if let Some(tickets) = &self.tickets
            && let Some(page) = tickets.page(key).await
        {
            return Some(page);
        }
        let (project, number) = key.rsplit_once('#')?;
        let number: u64 = number.parse().ok()?;
        let found = self.pull_requests.as_ref()?.detect(&cwd?).await.ok()?;
        let repo = found.repo?;
        if !project.is_empty() && !project.eq_ignore_ascii_case(&repo.display()) {
            return None;
        }
        match repo.kind {
            Host::Github | Host::Gitea => Some(format!("{}/issues/{number}", repo.page())),
            Host::Gitlab => Some(format!("{}/-/issues/{number}", repo.page())),
            // Its work items are not the repository's.
            Host::AzureDevops => None,
        }
    }
}

async fn deliver(mut waiting: mpsc::Receiver<Queued>, post: Post) {
    while let Some((session, item)) = waiting.recv().await
        && !session.is_empty()
    {
        let path = format!("/sessions/{session}/items");
        let body = json!({"items": [item]});
        let mut waits = RETRIES.iter();
        while let Err(error) = post(path.clone(), body.clone()).await {
            let refused = error.downcast_ref::<CommandRejected>();
            // A bad item stays one.
            if refused.is_some_and(|refused| refused.status == 400) {
                tracing::warn!(%session, %error, "the engine refused an item of a chat");
                break;
            }
            let Some(wait) = waits.next() else {
                tracing::debug!(%session, %error, "a chat was not told what the hub did");
                break;
            };
            tokio::time::sleep(*wait).await;
        }
    }
}

/// Who did it: the chat's own agent, or the user.
pub(crate) fn by(agent: bool) -> Value {
    json!({"who": if agent { "agent" } else { "user" }})
}

/// The agent of another session did it.
pub(crate) fn by_agent_of(session: &str) -> Value {
    json!({"who": "agent", "session": session})
}

/// One line of `text`. `None` for a blank one: an unknown field is left out.
fn line(text: &str, limit: usize) -> Option<String> {
    let words: Vec<_> = text.split_whitespace().collect();
    let line: String = words.join(" ").chars().take(limit).collect();
    (!line.is_empty()).then_some(line)
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// What every item has, and `fields`.
fn item(kind: &str, id: &str, open: &str, target: &str, by: Value, fields: Value) -> Value {
    let mut item = json!({
        "kind": kind, "id": id, "link": {"open": open, "target": target},
        "by": by, "via": "hub", "timestamp": now(),
    });
    if let (Some(item), Value::Object(fields)) = (item.as_object_mut(), fields) {
        item.extend(fields.into_iter().filter(|(_, value)| !value.is_null()));
    }
    item
}

pub(crate) fn board(id: &str, title: &str, summary: &str, revision: u64) -> Value {
    let fields = json!({
        "title": line(title, 300).unwrap_or_default(), "summary": line(summary, 400),
        "revision": revision,
    });
    item("board", id, "board", id, by(true), fields)
}

/// `action`: `created` or `attached`.
pub(crate) fn pull_request(pr: &PrRef, title: Option<&str>, action: &str, by: Value) -> Value {
    let fields = json!({
        "repo": pr.repo.display(), "number": pr.number,
        "title": title.and_then(|text| line(text, 300)), "action": action,
    });
    item(
        "pull_request",
        &pull_request_id(pr),
        "url",
        &pr.url(),
        by,
        fields,
    )
}

fn ticket(url: &str, key: Option<&str>, title: Option<&str>, by: Value) -> Option<Value> {
    let found = ticket_at(url, key)?;
    let fields = json!({
        "key": found.key, "title": title.and_then(|text| line(text, 300)), "action": "attached",
    });
    let id = ticket_id(&found.host, &found.key);
    Some(item("ticket", &id, "url", &found.url, by, fields))
}

/// Session `id` was started from the chat. Without a `label` it goes by the
/// first words of its task, as its worktree does, or by its provider.
pub(crate) fn agent(id: &str, label: &str, task: &str, provider: &str, by: Value) -> Value {
    let label = line(label, 120)
        .or_else(|| first_words(task))
        .or_else(|| line(provider, 120))
        .unwrap_or_else(|| "agent".into());
    let fields = json!({"label": label, "provider": provider});
    item("agent", id, "session", id, by, fields)
}

fn first_words(task: &str) -> Option<String> {
    let said = task
        .lines()
        .map(|line| line.trim_matches(|c: char| !c.is_alphanumeric()))
        .find(|line| !line.is_empty())?;
    let words: Vec<_> = said.split_whitespace().take(8).collect();
    line(&words.join(" "), 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::{
        sessions::session_references::{Draft, Source, admit},
        workspace::{pull_requests::links::Links, tickets::jira},
    };
    use anyhow::anyhow;

    fn reference(draft: Draft) -> Reference {
        admit(draft, Source::User, 0).unwrap()
    }
    fn read(kept: &mut mpsc::Receiver<Queued>) -> Value {
        let (session, mut item) = kept.try_recv().expect("an item was put");
        assert_eq!(session, "s");
        let at = item.as_object_mut().unwrap().remove("timestamp").unwrap();
        assert!(chrono::DateTime::parse_from_rfc3339(at.as_str().unwrap()).is_ok());
        item
    }

    #[test]
    fn items_are_as_the_schema_has_them() {
        let (items, mut kept) = ChatItems::kept(None, None);
        items.put("s", board("b1", "Load\n test", " ", 2));
        assert_eq!(
            read(&mut kept),
            json!({"kind": "board", "id": "b1", "title": "Load test", "revision": 2,
                "link": {"open": "board", "target": "b1"}, "by": {"who": "agent"}, "via": "hub"})
        );
        let pr = parse_pull_request("https://github.com/O/r/pull/12/files", None).unwrap();
        items.put("s", pull_request(&pr, Some("Carts"), "created", by(true)));
        assert_eq!(
            read(&mut kept),
            json!({"kind": "pull_request", "id": "github.com/o/r#12", "repo": "O/r", "number": 12,
                "title": "Carts", "action": "created", "by": {"who": "agent"}, "via": "hub",
                "link": {"open": "url", "target": "https://github.com/O/r/pull/12"}})
        );
        items.put("s", agent("kid", "", "", "codex", by_agent_of("boss")));
        assert_eq!(
            read(&mut kept),
            json!({"kind": "agent", "id": "kid", "label": "codex", "provider": "codex",
                "by": {"who": "agent", "session": "boss"}, "via": "hub",
                "link": {"open": "session", "target": "kid"}})
        );
        let long = board("b", &"t".repeat(500), &"s".repeat(500), 1);
        assert_eq!(long["title"].as_str().unwrap().len(), 300);
        assert_eq!(long["summary"].as_str().unwrap().len(), 400);
    }

    #[test]
    fn an_agent_is_named_by_its_label_or_its_task() {
        let named = |label, task| agent("a", label, task, "claude", by(true))["label"].clone();
        assert_eq!(named(" Login\nfix ", "x"), "Login fix");
        assert_eq!(
            named(
                "",
                "\n## Fix the login bug: users can't sign in after a reset\nmore"
            ),
            "Fix the login bug: users can't sign in"
        );
        assert_eq!(named("", "修复登录"), "修复登录");
        assert_eq!(named("", "---"), "claude");
        assert_eq!(named(&"l".repeat(200), "").as_str().unwrap().len(), 120);
    }

    #[tokio::test]
    async fn what_was_attached_is_an_item_where_it_has_a_page() {
        let (items, mut kept) = ChatItems::kept(None, None);
        let url = |url: &str, title: Option<&str>| {
            reference(Draft {
                url: Some(url.into()),
                title: title.map(Into::into),
                ..Default::default()
            })
        };
        let ticket = url("https://acme.atlassian.net/browse/PROJ-7?x=1", Some("Fix"));
        items.attached("s", &ticket, None, by(false));
        assert_eq!(
            read(&mut kept),
            json!({"kind": "ticket", "id": "acme.atlassian.net/PROJ-7", "key": "PROJ-7",
                "title": "Fix", "action": "attached", "by": {"who": "user"}, "via": "hub",
                "link": {"open": "url", "target": "https://acme.atlassian.net/browse/PROJ-7"}})
        );
        let pr = url("https://github.com/o/r/pull/9", None);
        items.attached("s", &pr, None, by(true));
        let item = read(&mut kept);
        assert_eq!(item["id"], "github.com/o/r#9");
        assert_eq!(item["action"], "attached");
        assert!(item.get("title").is_none(), "{item}");

        // A link, a pull request of a host nobody knows, and another machine's.
        items.attached("s", &url("https://docs.test/a", None), None, by(false));
        let unknown = Reference {
            url: Some("https://git.corp.test/o/r/pull/9".into()),
            ..pr.clone()
        };
        items.attached("s", &unknown, None, by(false));
        for session in ["hub:studio/s", "paired:s", "", ".."] {
            items.attached(session, &pr, None, by(false));
        }
        assert!(kept.try_recv().is_err());
    }

    /// A Jira with a project `OPS`, and `PROJ`, for which it is not asked.
    struct HasOps;

    impl jira::Acli for HasOps {
        fn run<'a>(
            &'a self,
            args: Vec<String>,
        ) -> std::pin::Pin<Box<dyn Future<Output = anyhow::Result<String>> + Send + 'a>> {
            Box::pin(async move {
                match args[3].as_str() {
                    key @ "OPS-3" => Ok(json!({
                        "key": key, "self": "https://acme.atlassian.net/rest/api/3/issue/1",
                        "fields": {"summary": "Disk full", "status": {"name": "To Do"}},
                    })
                    .to_string()),
                    key @ "ENG-12" => {
                        anyhow::bail!("acli failed: work item {key} does not exist")
                    }
                    _ => anyhow::bail!("acli failed: not signed in"),
                }
            })
        }
    }

    #[tokio::test]
    async fn a_key_alone_is_looked_up_in_the_settings_and_the_repository() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        for args in [
            &["init", "-q"][..],
            &["remote", "add", "origin", "git@github.com:acme/shop.git"],
        ] {
            let git = std::process::Command::new("git")
                .args(args)
                .current_dir(repo)
                .status();
            assert!(git.unwrap().success());
        }
        // `ENG` is a team in Linear, whose keys look the same.
        let settings = jira::Settings {
            site: Some("https://acme.atlassian.net".into()),
            projects: vec!["PROJ".into()],
            ..Default::default()
        };
        let tickets = Tickets::for_tests(settings, jira::Transport::Acli(Arc::new(HasOps)));
        let links = Arc::new(Links::memory());
        let prs = Arc::new(PullRequests::for_tests("http://127.0.0.1:9", links));
        let (with_jira, _) = ChatItems::kept(Some(Arc::new(tickets)), Some(prs.clone()));
        let (without, _) = ChatItems::kept(None, Some(prs));
        let there = Some(repo.to_path_buf());
        for (items, key, cwd, page) in [
            (
                &with_jira,
                "proj-7",
                None,
                Some("https://acme.atlassian.net/browse/PROJ-7"),
            ),
            (
                &with_jira,
                "OPS-3",
                None,
                Some("https://acme.atlassian.net/browse/OPS-3"),
            ),
            (&with_jira, "ENG-12", there.clone(), None),
            (&with_jira, "DOWN-1", None, None),
            (&without, "PROJ-7", there.clone(), None),
            (
                &with_jira,
                "#12",
                there.clone(),
                Some("https://github.com/acme/shop/issues/12"),
            ),
            (
                &without,
                "Acme/shop#12",
                there.clone(),
                Some("https://github.com/acme/shop/issues/12"),
            ),
            (&without, "other/shop#12", there.clone(), None),
            (&without, "#12", None, None),
            (&without, "#x", there, None),
        ] {
            assert_eq!(items.page(key, cwd).await.as_deref(), page, "{key}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn items_go_in_order_and_a_late_session_is_tried_again() {
        let (said, mut heard) = mpsc::unbounded_channel();
        let tries = Arc::new(Mutex::new(std::collections::HashMap::new()));
        let post: Post = Box::new(move |path, body| {
            said.send((path.clone(), body["items"][0].clone())).unwrap();
            let mut tries = tries.lock().unwrap();
            let tries = tries.entry(path.clone()).or_insert(0);
            *tries += 1;
            let refused = |status| {
                Err(anyhow!(CommandRejected {
                    status,
                    message: "no".into()
                }))
            };
            let answer = match path.as_str() {
                "/sessions/late/items" if *tries < 2 => refused(404),
                "/sessions/gone/items" => refused(404),
                "/sessions/bad/items" => refused(400),
                _ => Ok(json!({"ok": true})),
            };
            Box::pin(async move { answer })
        });
        let (queue, waiting) = mpsc::channel(QUEUE);
        let items = ChatItems {
            queue: Some(queue),
            waiting: Mutex::new(Some((waiting, post))),
            ..Default::default()
        };
        items.start();
        for (at, session) in ["late", "gone", "bad", "fine"].into_iter().enumerate() {
            items.put(session, json!(at));
        }
        let mut order = Vec::new();
        while order.last() != Some(&3) {
            let (_, item) = heard.recv().await.unwrap();
            order.push(item.as_u64().unwrap());
        }
        assert_eq!(order, [0, 0, 1, 1, 1, 2, 3]);
        // What was said last is told before the hub stops.
        items.put("fine", json!(4));
        items.close().await;
        assert_eq!(heard.try_recv().unwrap().1, 4);
    }
}
