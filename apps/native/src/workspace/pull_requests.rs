//! A session's linked pull request (the hub's `pullRequest` snapshot field)
//! and the discussion `pr.threads` returns, whichever provider it is on.
use crate::workspace::pr_merge::MergeOptions;
use serde_json::Value;

/// Where a link came from: a person, the session's branch, or the agent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Source {
    #[default]
    User,
    Branch,
    Agent,
}

/// What the pull request's reviewers have decided together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Approved,
    ChangesRequested,
    ReviewRequired,
}

/// CI on the last commit, as the hub sums it up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CheckState {
    /// The commit has no checks.
    #[default]
    None,
    Pending,
    Passing,
    /// At least one failed, even while others run.
    Failing,
    /// Nothing failed, but not everything passed (cancelled, waiting).
    Stopped,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Check {
    pub name: String,
    pub url: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Checks {
    pub commit: String,
    pub state: CheckState,
    pub total: u64,
    pub pending: u64,
    pub failed: u64,
    /// The failed ones; only `pr.get` lists them, a session row counts them.
    pub failing: Vec<Check>,
    /// The hub could not read every check.
    pub truncated: bool,
}

/// Most failed checks kept from one reply.
const MAX_FAILING: usize = 50;

impl Checks {
    fn parse(value: &Value) -> Option<Self> {
        Some(Self {
            state: match value["state"].as_str()? {
                "pending" => CheckState::Pending,
                "passing" => CheckState::Passing,
                "failing" => CheckState::Failing,
                "stopped" => CheckState::Stopped,
                "none" => CheckState::None,
                _ => return None,
            },
            commit: text(value, "commit", 64),
            total: value["total"].as_u64().unwrap_or_default(),
            pending: value["pending"].as_u64().unwrap_or_default(),
            failed: value["failed"].as_u64().unwrap_or_default(),
            failing: value["failing"]
                .as_array()
                .into_iter()
                .flatten()
                .take(MAX_FAILING)
                .map(|check| Check {
                    name: text(check, "name", 300),
                    url: web_url(check, "url"),
                })
                .collect(),
            truncated: value["truncated"] == true,
        })
    }

    /// "2 of 5 checks failed", "3 of 5 checks running", "5 checks passed".
    pub fn summary(&self) -> String {
        let checks = |n: u64| format!("{n} check{}", if n == 1 { "" } else { "s" });
        match self.state {
            CheckState::None => "No checks".into(),
            // A list of pull requests says how they went, not how many.
            CheckState::Failing if self.failed == 0 => "Checks failed".into(),
            CheckState::Failing => {
                let running = match self.pending {
                    0 => String::new(),
                    n => format!(", {n} still running"),
                };
                format!("{} of {} failed{running}", self.failed, checks(self.total))
            }
            CheckState::Pending if self.truncated => "Some checks could not be read".into(),
            CheckState::Pending if self.pending == 0 => "Checks running".into(),
            CheckState::Pending => format!("{} of {} running", self.pending, checks(self.total)),
            CheckState::Passing => format!("{} passed", checks(self.total)),
            CheckState::Stopped => "Not every check finished".into(),
        }
    }

    /// Every check that was going to run has ended, and one failed.
    fn failed_for_good(&self) -> bool {
        self.state == CheckState::Failing && self.pending == 0 && !self.truncated
    }
}

/// What a pull request most needs someone for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    FailingChecks,
    ChangesRequested,
    Conflicts,
}

impl Need {
    pub fn label(self) -> &'static str {
        match self {
            Self::FailingChecks => "CI failed",
            Self::ChangesRequested => "Changes requested",
            Self::Conflicts => "Conflicts",
        }
    }
}

/// How a request names a pull request. The provider matters for a host the
/// hub does not know by name, such as a GitHub Enterprise server.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Target {
    pub url: String,
    /// Empty when only the address is known.
    pub provider: String,
}

impl Target {
    /// The request's params, with `more` in them.
    pub fn params(&self, mut more: Value) -> Value {
        more["url"] = self.url.trim().into();
        if !self.provider.is_empty() {
            more["provider"] = self.provider.as_str().into();
        }
        more
    }
}

impl From<&Link> for Target {
    fn from(link: &Link) -> Self {
        Self {
            url: link.url.clone(),
            provider: link.provider.clone(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Link {
    pub url: String,
    /// `github`, `azure-devops`, `gitlab` or `gitea`.
    pub provider: String,
    /// "owner/name", or "org/project/name" on Azure DevOps.
    pub repo: String,
    pub number: u64,
    /// Empty until the provider has answered once.
    pub title: String,
    /// `open`, `draft`, `merged` or `closed`; empty when not yet read.
    pub state: String,
    pub source_branch: String,
    /// This and the fields below are empty or `None` until the hub has read
    /// them, and where it could not (an older hub, missing permission).
    pub target_branch: String,
    pub author: String,
    pub decision: Option<Decision>,
    pub checks: Option<Checks>,
    /// Whether it conflicts with its target branch.
    pub conflicts: Option<bool>,
    pub source: Source,
    /// Unresolved review threads, when the hub has counted them.
    pub unresolved: Option<u32>,
    /// It is somebody else's, here to be reviewed: fixing it is not this
    /// session's work, and its text is not the user's.
    pub review: bool,
    /// It was made after the session began.
    pub during_session: bool,
}

fn text(value: &Value, key: &str, limit: usize) -> String {
    crate::conversation::presentation::head(value[key].as_str().unwrap_or("").trim(), limit)
}

/// An address a click may open.
fn web_url(value: &Value, key: &str) -> Option<String> {
    let url = text(value, key, 2048);
    (url.starts_with("https://") || url.starts_with("http://")).then_some(url)
}

impl Link {
    pub fn parse(value: &Value) -> Option<Self> {
        let url = text(value, "url", 2048);
        if url.is_empty() {
            return None;
        }
        Some(Self {
            url,
            provider: text(value, "provider", 32),
            repo: text(value, "repo", 300),
            number: value["number"].as_u64().unwrap_or_default(),
            title: text(value, "title", 500),
            state: text(value, "state", 16),
            source_branch: text(value, "sourceBranch", 300),
            target_branch: text(value, "targetBranch", 300),
            author: text(value, "author", 200),
            decision: match value["reviewDecision"].as_str() {
                Some("approved") => Some(Decision::Approved),
                Some("changes-requested") => Some(Decision::ChangesRequested),
                Some("review-required") => Some(Decision::ReviewRequired),
                _ => None,
            },
            checks: Checks::parse(&value["checks"]),
            conflicts: match value["mergeable"].as_str() {
                Some("conflicts") => Some(true),
                Some("clean") => Some(false),
                _ => None,
            },
            source: match value["source"].as_str() {
                Some("branch") => Source::Branch,
                Some("agent") => Source::Agent,
                _ => Source::User,
            },
            unresolved: value["unresolved"]
                .as_u64()
                .map(|n| n.min(u32::MAX as u64) as u32),
            review: value["role"] == "review",
            during_session: value["duringSession"] == true,
        })
    }

    /// `#123`, or `!123` the way Azure DevOps and GitLab name them.
    pub fn short(&self) -> String {
        if matches!(self.provider.as_str(), "azure-devops" | "gitlab") {
            format!("!{}", self.number)
        } else {
            format!("#{}", self.number)
        }
    }

    pub fn provider_label(&self) -> &'static str {
        provider_label(&self.provider)
    }

    pub fn state_label(&self) -> &'static str {
        match self.state.as_str() {
            "draft" => "Draft",
            "merged" => "Merged",
            "closed" => "Closed",
            "open" => "Open",
            _ => "Linked",
        }
    }

    /// Merged or closed: nothing about it needs anyone any more.
    pub fn ended(&self) -> bool {
        matches!(self.state.as_str(), "merged" | "closed")
    }

    /// What it needs of whoever works on it, most pressing first: nothing of
    /// a session that only reviews it.
    pub fn needs(&self) -> Vec<Need> {
        if self.ended() || self.review {
            return vec![];
        }
        let failing = self
            .checks
            .as_ref()
            .is_some_and(|c| c.state == CheckState::Failing);
        let changes = self.decision == Some(Decision::ChangesRequested);
        [
            (failing, Need::FailingChecks),
            (changes, Need::ChangesRequested),
            (self.conflicts == Some(true), Need::Conflicts),
        ]
        .into_iter()
        .filter_map(|(is, need)| is.then_some(need))
        .collect()
    }

    /// The hub has read more than the address and the title: without it, a
    /// field appearing is no change.
    fn read_in_full(&self) -> bool {
        self.checks.is_some() || self.decision.is_some() || self.conflicts.is_some()
    }

    /// Whether the two rows tell the same about reviews, CI and state.
    pub fn same_standing(&self, other: &Self) -> bool {
        let checks = |link: &Self| {
            link.checks
                .as_ref()
                .map(|c| (c.commit.clone(), c.state, c.total, c.pending, c.failed))
        };
        (&self.state, self.decision, self.conflicts)
            == (&other.state, other.decision, other.conflicts)
            && checks(self) == checks(other)
    }
}

/// What a desktop alert says when a session's pull request went from `old`
/// to `new`. One just linked or read for the first time says nothing, unless
/// it was made during the session: what is wrong with it is new.
pub fn attention_transition(old: Option<&Link>, new: &Link) -> Option<&'static str> {
    let unread = Link {
        checks: None,
        decision: None,
        conflicts: None,
        ..new.clone()
    };
    let known = old.filter(|old| old.url == new.url && !old.state.is_empty());
    let old = match known {
        Some(old) => old,
        None if new.during_session && !new.ended() => &unread,
        None => return None,
    };
    if new.state == "merged" {
        return (old.state != "merged").then_some("Pull request merged");
    }
    if new.ended() || new.review || !(old.read_in_full() || new.during_session) {
        return None;
    }
    let failed = |link: &Link| link.checks.as_ref().is_some_and(Checks::failed_for_good);
    let commit = |link: &Link| link.checks.as_ref().map(|c| c.commit.clone());
    if failed(new) && !(failed(old) && commit(old) == commit(new)) {
        Some("Pull request checks failed")
    } else if new.decision == Some(Decision::ChangesRequested) && new.decision != old.decision {
        Some("Changes requested on the pull request")
    } else {
        None
    }
}

/// Where `#number` goes in the repository of a linked pull request: the
/// issue (GitHub redirects it to a pull request of that number), or the work
/// item on Azure DevOps, where `#` names work items. `None` when the link's
/// address has neither shape.
pub fn reference_url(link: &Link, number: u64) -> Option<String> {
    reference_url_for(&link.provider, &link.url, number)
}

/// [`reference_url`] from a pull request's provider and address.
pub fn reference_url_for(provider: &str, url: &str, number: u64) -> Option<String> {
    if !url.starts_with("https://") {
        return None;
    }
    match provider {
        "github" => {
            let (base, _) = url.split_once("/pull/")?;
            Some(format!("{base}/issues/{number}"))
        }
        "azure-devops" => {
            let (base, _) = url.split_once("/_git/")?;
            Some(format!("{base}/_workitems/edit/{number}"))
        }
        "gitlab" => {
            let (base, _) = url.split_once("/-/merge_requests/")?;
            Some(format!("{base}/-/issues/{number}"))
        }
        // It sends a pull request's number on to the pull request.
        "gitea" => {
            let (base, _) = url.split_once("/pulls/")?;
            Some(format!("{base}/issues/{number}"))
        }
        _ => None,
    }
}

pub fn provider_label(provider: &str) -> &'static str {
    match provider {
        "github" => "GitHub",
        "azure-devops" => "Azure DevOps",
        "gitlab" => "GitLab",
        "gitea" => "Gitea",
        _ => "Pull request",
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Comment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub created_at: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Thread {
    pub id: String,
    pub path: Option<String>,
    pub line: Option<u64>,
    pub resolvable: bool,
    pub resolved: bool,
    pub outdated: bool,
    pub comments: Vec<Comment>,
}

impl Thread {
    /// `src/lib.rs:12`, `src/lib.rs`, or "Conversation".
    pub fn location(&self) -> String {
        match (&self.path, self.line) {
            (Some(path), Some(line)) => format!("{path}:{line}"),
            (Some(path), None) => path.clone(),
            _ => "Conversation".into(),
        }
    }

    pub fn open(&self) -> bool {
        self.resolvable && !self.resolved
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Threads {
    pub threads: Vec<Thread>,
    pub truncated: bool,
}

/// How one reviewer's review ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Self::Approved => "Approved",
            Self::ChangesRequested => "Changes requested",
            Self::Commented => "Commented",
            Self::Dismissed => "Dismissed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Review {
    pub id: String,
    pub author: String,
    pub verdict: Verdict,
    pub body: String,
}

/// `pr.get`: what a session row leaves out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Details {
    pub link: Link,
    /// The full id of the commit at its head when this was read; empty when
    /// the hub did not say.
    pub head: String,
    pub body: String,
    /// Submitted reviews, oldest first.
    pub reviews: Vec<Review>,
    pub reviews_truncated: bool,
    /// How the user can finish it; `None` where the hub cannot.
    pub merge: Option<MergeOptions>,
}

const MAX_REVIEWS: usize = 100;

impl Details {
    pub fn parse(value: &Value) -> Option<Self> {
        let reviews = value["reviews"].as_array().map(Vec::as_slice);
        let reviews = reviews.unwrap_or_default();
        Some(Self {
            link: Link::parse(value)?,
            head: text(value, "headCommit", 64),
            body: text(value, "body", 64 * 1024),
            reviews: reviews[reviews.len().saturating_sub(MAX_REVIEWS)..]
                .iter()
                .filter_map(|review| {
                    Some(Review {
                        id: text(review, "id", 200),
                        author: text(review, "author", 200),
                        verdict: match review["verdict"].as_str()? {
                            "approved" => Verdict::Approved,
                            "changes-requested" => Verdict::ChangesRequested,
                            "commented" => Verdict::Commented,
                            "dismissed" => Verdict::Dismissed,
                            _ => return None,
                        },
                        body: text(review, "body", 64 * 1024),
                    })
                })
                // What a reply on a thread leaves behind says nothing here.
                .filter(|r| r.verdict != Verdict::Commented || !r.body.is_empty())
                .collect(),
            reviews_truncated: value["reviewsTruncated"] == true || reviews.len() > MAX_REVIEWS,
            merge: MergeOptions::parse(&value["merge"]),
        })
    }
}

/// Most threads and comments kept from one `pr.threads` reply.
const MAX_THREADS: usize = 300;
const MAX_COMMENTS: usize = 100;

impl Threads {
    pub fn parse(value: &Value) -> Self {
        let threads = value["threads"]
            .as_array()
            .map(|threads| {
                threads
                    .iter()
                    .take(MAX_THREADS)
                    .map(|t| Thread {
                        id: text(t, "id", 200),
                        path: Some(text(t, "path", 1000)).filter(|p| !p.is_empty()),
                        line: t["line"].as_u64(),
                        resolvable: t["resolvable"] == true,
                        resolved: t["resolved"] == true,
                        outdated: t["outdated"] == true,
                        comments: t["comments"]
                            .as_array()
                            .map(|comments| {
                                comments
                                    .iter()
                                    .take(MAX_COMMENTS)
                                    .map(|c| Comment {
                                        id: text(c, "id", 200),
                                        author: text(c, "author", 200),
                                        body: text(c, "body", 64 * 1024),
                                        created_at: Some(text(c, "createdAt", 64))
                                            .filter(|t| !t.is_empty()),
                                    })
                                    .collect()
                            })
                            .unwrap_or_default(),
                    })
                    .filter(|t| !t.id.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        Self {
            threads,
            truncated: value["truncated"] == true,
        }
    }

    pub fn unresolved(&self) -> usize {
        self.threads.iter().filter(|t| t.open()).count()
    }
}

/// The message "Send to agent" puts in the composer: each thread's place
/// and its comments, quoted, with what to do about them.
pub fn agent_brief(link: &Link, threads: &[&Thread]) -> String {
    let mut out = format!(
        "Please address these review comments on {} {} ({}):\n",
        link.provider_label(),
        link.short(),
        link.url
    );
    for thread in threads {
        out.push_str(&format!(
            "\n- {} (thread {})\n",
            thread.location(),
            thread.id
        ));
        for comment in &thread.comments {
            let author = if comment.author.is_empty() {
                "someone"
            } else {
                &comment.author
            };
            for (i, line) in comment.body.lines().enumerate() {
                if i == 0 {
                    out.push_str(&format!("  > {author}: {line}\n"));
                } else {
                    out.push_str(&format!("  > {line}\n"));
                }
            }
        }
    }
    out.push_str(
        "\nWhen one is handled, reply on its thread and resolve it with the pull request tools.",
    );
    out
}

/// `pr.forBranch`: the open pull request for the branch in a folder, and
/// what the hub detected there.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BranchLookup {
    pub pull_request: Option<Link>,
    /// The branch checked out, when there is one.
    pub branch: Option<String>,
    /// Why the hub could not look (no remote, no CLI, ...).
    pub problem: Option<String>,
}

/// `pr.detect`: the pull request provider a folder resolves to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Detected {
    pub provider: Option<String>,
    pub repo: Option<String>,
    /// How many remotes could serve; more than one means the choice matters.
    pub candidates: usize,
    pub problem: Option<String>,
}

/// One pull request provider CLI on the hub (`pr.providers`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderCli {
    pub label: String,
    pub cli: String,
    pub available: bool,
    pub signed_in: bool,
}

/// `pr.providers`: whether `gh` and `az` are installed and signed in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderClis(pub Vec<ProviderCli>);

/// `pr.draft`: a proposed title and description for the branch checked out
/// in a folder, or why it cannot be proposed (`problem`: a detached HEAD,
/// the default branch, nothing the base lacks, no remote).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Proposal {
    pub branch: Option<String>,
    /// The base the draft compared against: the default branch unless asked.
    pub base: Option<String>,
    pub default_branch: Option<String>,
    /// The remote the branch is published to.
    pub remote: Option<String>,
    /// Commits on the branch that the base lacks.
    pub ahead: u64,
    pub problem: Option<String>,
    pub title: String,
    pub body: String,
    /// Why a generated draft fell back to the mechanical one.
    pub model_error: Option<String>,
}

/// `pr.create`: the pull request opened, or the one already open for the
/// branch (`created: false`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Opened {
    pub created: bool,
    pub pull_request: Link,
    /// The branch was pushed first.
    pub pushed: bool,
    /// Why new commits were not pushed to an already open pull request.
    pub push_error: Option<String>,
    /// Why the session was not linked to it, when one was asked for.
    pub link_error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn drafts_and_opened_pull_requests_parse() {
        use crate::requests::Reply;
        let draft = Proposal::parse(&json!({"branch":"feature/x","base":"main",
            "defaultBranch":"main","remote":"origin","ahead":2,"problem":null,
            "title":"Add x","body":"Adds x.\n","modelError":"automatic titles are off"}))
        .unwrap();
        assert_eq!(draft.branch.as_deref(), Some("feature/x"));
        assert_eq!(draft.default_branch.as_deref(), Some("main"));
        assert_eq!((draft.ahead, draft.problem.as_ref()), (2, None));
        assert_eq!(
            (draft.title.as_str(), draft.body.as_str()),
            ("Add x", "Adds x.\n")
        );
        assert!(draft.model_error.is_some());
        assert_eq!(Proposal::parse(&json!(null)), None);
        let refused =
            Proposal::parse(&json!({"branch":"main","problem":"main is the default branch"}))
                .unwrap();
        assert!(refused.problem.is_some() && refused.title.is_empty());

        let opened = Opened::parse(&json!({"created":false,"number":7,"pushed":false,
            "linkError":"the user chose this session's pull request",
            "pullRequest":{"provider":"azure-devops","url":"https://dev.azure.com/c/P/_git/r/pullrequest/7",
                "repo":"c/P/r","number":7,"title":"T","state":"open","sourceBranch":"dev"}}))
        .unwrap();
        assert!(!opened.created && !opened.pushed);
        assert_eq!(opened.pull_request.short(), "!7");
        assert!(opened.link_error.is_some());
        assert_eq!(
            Opened::parse(&json!({"created":true})),
            None,
            "no URL, no answer"
        );
    }

    #[test]
    fn references_resolve_in_the_linked_repository() {
        let github = Link::parse(&json!({"url":"https://github.com/o/r/pull/3","provider":"github","repo":"o/r","number":3})).unwrap();
        assert_eq!(
            reference_url(&github, 42).as_deref(),
            Some("https://github.com/o/r/issues/42")
        );
        for (provider, url, number, page) in [
            (
                "gitlab",
                "https://git.test/a/b/app/-/merge_requests/3",
                "!3",
                "https://git.test/a/b/app/-/issues/9",
            ),
            (
                "gitea",
                "https://git.test/a/app/pulls/3",
                "#3",
                "https://git.test/a/app/issues/9",
            ),
        ] {
            let link = Link::parse(
                &json!({"url": url, "provider": provider, "repo": "a/app", "number": 3}),
            )
            .unwrap();
            assert_eq!(link.short(), number);
            assert_eq!(reference_url(&link, 9).as_deref(), Some(page));
        }
        let ado = Link::parse(&json!({"url":"https://dev.azure.com/o/p/_git/r/pullrequest/7","provider":"azure-devops","repo":"o/p/r","number":7})).unwrap();
        assert_eq!(
            reference_url(&ado, 42).as_deref(),
            Some("https://dev.azure.com/o/p/_workitems/edit/42")
        );
        let odd = Link::parse(&json!({"url":"https://example.com/x","provider":"github"})).unwrap();
        assert_eq!(reference_url(&odd, 1), None);
    }

    #[test]
    fn a_link_reads_the_snapshot_field() {
        let link = Link::parse(
            &json!({"url":"https://dev.azure.com/o/p/_git/r/pullrequest/7",
            "provider":"azure-devops","repo":"o/p/r","number":7,"title":"Fix","state":"draft",
            "source":"agent","unresolved":2}),
        )
        .unwrap();
        assert_eq!(link.short(), "!7");
        assert_eq!(
            (link.state_label(), link.source, link.unresolved),
            ("Draft", Source::Agent, Some(2))
        );
        assert!(Link::parse(&json!({"url":""})).is_none());
    }

    fn standing(more: Value) -> Link {
        let mut value = json!({"url":"https://github.com/o/r/pull/3","provider":"github",
            "number":3,"state":"open","mergeable":"clean"});
        for (key, field) in more.as_object().unwrap() {
            value[key] = field.clone();
        }
        Link::parse(&value).unwrap()
    }

    fn checks(commit: &str, state: &str, pending: u64, failed: u64) -> Value {
        json!({"commit":commit,"state":state,"total":5,"pending":pending,"failed":failed})
    }

    #[test]
    fn details_read_reviews_checks_and_the_body() {
        let details = Details::parse(&json!({"url":"https://github.com/o/r/pull/3",
            "provider":"github","number":3,"state":"open","body":"Why","author":"dj",
            "targetBranch":"main","reviewDecision":"changes-requested","mergeable":"conflicts",
            "checks":{"commit":"abc","state":"failing","total":3,"pending":1,"failed":2,
                "failing":[{"name":"build","url":"https://ci.test/1"},
                    {"name":"odd","url":"file:///etc/passwd"}]},
            "reviews":[{"id":"1","author":"rev","verdict":"changes-requested","body":"Split it"},
                {"id":"2","author":"rev","verdict":"commented"},
                {"id":"3","author":"rev","verdict":"a new kind","body":"x"}]}))
        .unwrap();
        assert_eq!((details.body.as_str(), details.reviews.len()), ("Why", 1));
        let link = &details.link;
        assert_eq!(
            link.needs(),
            [Need::FailingChecks, Need::ChangesRequested, Need::Conflicts]
        );
        let checks = link.checks.as_ref().unwrap();
        assert_eq!(checks.summary(), "2 of 3 checks failed, 1 still running");
        assert_eq!(checks.failing[0].url.as_deref(), Some("https://ci.test/1"));
        assert_eq!(checks.failing[1].url, None, "only web addresses open");
        // A row of the inbox, whose checks are not counted.
        let row = |state: &str| {
            let checks =
                json!({"commit": "c", "state": state, "total": 3, "pending": 0, "failed": 0});
            Checks::parse(&checks).unwrap().summary()
        };
        assert_eq!(row("failing"), "Checks failed");
        assert_eq!(row("pending"), "Checks running");
        // An older hub says none of it.
        let old = Details::parse(&json!({"url":"https://github.com/o/r/pull/3"})).unwrap();
        assert!(old.link.needs().is_empty() && old.link.checks.is_none());
        assert!(Details::parse(&json!(null)).is_none());
    }

    #[test]
    fn a_target_names_its_provider_when_it_knows_it() {
        let target = Target::from(&standing(json!({})));
        assert_eq!(
            target.params(json!({"body":"x"})),
            json!({"url":"https://github.com/o/r/pull/3","provider":"github","body":"x"})
        );
        let typed = Target {
            url: " https://git.example.com/o/r/pull/3 ".into(),
            ..Default::default()
        };
        assert_eq!(
            typed.params(json!({})),
            json!({"url":"https://git.example.com/o/r/pull/3"})
        );
    }

    #[test]
    fn alerts_are_for_changes_only() {
        let says =
            |old: Value, new: Value| attention_transition(Some(&standing(old)), &standing(new));
        let open = || json!({});
        assert_eq!(says(open(), open()), None);
        assert_eq!(
            says(open(), json!({"state":"merged"})),
            Some("Pull request merged")
        );
        assert_eq!(
            says(json!({"state":"merged"}), json!({"state":"merged"})),
            None
        );
        assert_eq!(
            says(json!({"state":""}), json!({"state":"merged"})),
            None,
            "read for the first time"
        );
        let failed = |commit| json!({"checks":checks(commit,"failing",0,1)});
        let failing = || json!({"checks":checks("a","failing",2,1)});
        assert_eq!(says(open(), failing()), None, "others still run");
        assert_eq!(
            says(failing(), failed("a")),
            Some("Pull request checks failed")
        );
        assert_eq!(says(failed("a"), failed("a")), None);
        assert_eq!(
            says(failed("a"), failed("b")),
            Some("Pull request checks failed")
        );
        let changes = || json!({"reviewDecision":"changes-requested"});
        assert_eq!(
            says(open(), changes()),
            Some("Changes requested on the pull request")
        );
        assert_eq!(says(changes(), changes()), None);
        // An older hub's row has no reviews: learning of one is no change.
        assert_eq!(says(json!({"mergeable":null}), changes()), None);
        let other = json!({"url":"https://github.com/o/r/pull/4","state":"merged"});
        assert_eq!(says(open(), other), None, "another pull request");
        // Made during the session: what its first read finds is news.
        let mut ours = failed("a");
        ours["duringSession"] = json!(true);
        let ours = standing(ours);
        let alert = Some("Pull request checks failed");
        let mut linked = json!({"mergeable":null});
        linked["duringSession"] = json!(true);
        assert_eq!(attention_transition(Some(&standing(linked)), &ours), alert);
        assert_eq!(attention_transition(None, &ours), alert);
        assert_eq!(attention_transition(Some(&ours), &ours), None);
        assert_eq!(attention_transition(None, &standing(failed("a"))), None);
    }

    #[test]
    fn threads_parse_and_brief_quotes_every_comment() {
        let threads = Threads::parse(&json!({"truncated":true,"threads":[
            {"id":"conversation","resolvable":false,"resolved":false,"comments":[
                {"id":"1","author":"lead","body":"Looks close"}]},
            {"id":"T1","path":"src/lib.rs","line":12,"resolvable":true,"resolved":false,
             "comments":[{"id":"2","author":"rev","body":"Rename this\nand add a test"}]},
            {"id":"T2","resolvable":true,"resolved":true,"comments":[]}
        ]}));
        assert!(threads.truncated);
        assert_eq!(threads.unresolved(), 1);
        assert_eq!(threads.threads[1].location(), "src/lib.rs:12");
        let link = Link {
            url: "https://github.com/o/r/pull/3".into(),
            provider: "github".into(),
            number: 3,
            ..Default::default()
        };
        let brief = agent_brief(&link, &[&threads.threads[1]]);
        assert!(brief.contains("GitHub #3"));
        assert!(brief.contains("- src/lib.rs:12 (thread T1)"));
        assert!(brief.contains("  > rev: Rename this\n  > and add a test"));
    }
}
