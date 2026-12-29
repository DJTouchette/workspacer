//! References to pull requests and tickets: the composer's `#` menu (the
//! token being typed, what the hub found for it, the rows and what a row
//! inserts) and the ticket keys chat links (see
//! [`crate::conversation::path_detect`]).
//!
//! A ticket key (`PROJ-123`, `owner/repo#12`) only links when its project is
//! one the tracker named: configured in `tickets.<tracker>.projects`, or a
//! Jira project of a ticket the hub has listed. That keeps `UTF-8`, `SHA-256` and `ISO-8601` plain
//! text for everyone, and for users without Jira nothing links at all.
use super::tickets::{Category, Summary, TicketList};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    sync::{
        Arc, RwLock,
        atomic::{AtomicU64, Ordering},
    },
};

/// The most a `#` query can be; longer stops being a reference.
const MAX_QUERY: usize = 64;
/// Rows of each kind the menu shows.
pub const MENU_ROWS: usize = 8;

/// The `#` token the cursor ends: its byte offset (of the `#`) in the draft
/// and what follows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub start: usize,
    pub query: String,
}

/// The `#…` the cursor sits at the end of, when it starts a word: `#`, then
/// letters, digits, `-`, `_` or `.` up to the cursor. `a#1` (a URL
/// fragment), `##` (a heading) and code (`` `#x` ``) are not references.
pub fn token_at(draft: &str, cursor: usize) -> Option<Token> {
    let cursor = cursor.min(draft.len());
    if !draft.is_char_boundary(cursor) {
        return None;
    }
    let before = &draft[..cursor];
    let start = before.rfind('#')?;
    let query = &before[start + 1..];
    if query.len() > MAX_QUERY
        || !query
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return None;
    }
    let opens = before[..start]
        .chars()
        .next_back()
        .is_none_or(|c| c.is_whitespace() || matches!(c, '(' | '[' | '"' | '\''));
    if !opens || inside_code(&before[..start]) {
        return None;
    }
    Some(Token {
        start,
        query: query.to_owned(),
    })
}

/// An odd number of backticks before: the `#` (or `@`) is inside inline code.
pub(super) fn inside_code(before: &str) -> bool {
    before.matches('`').count() % 2 == 1
}

/// One pull request the hub's `pr.search` found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PullRequest {
    pub provider: String,
    pub url: String,
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub state: String,
    pub author: String,
}

/// `pr.search`'s answer: the folder's repository (if any) and its matches.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrMatches {
    /// "owner/name" of the repository searched; empty when the folder has
    /// none the hub recognises.
    pub repo: String,
    pub provider: String,
    pub pull_requests: Vec<PullRequest>,
}

impl PrMatches {
    pub fn parse(value: &Value) -> Option<Self> {
        let text = |v: &Value, key: &str| v[key].as_str().unwrap_or_default().trim().to_owned();
        let detected = &value["detected"];
        Some(Self {
            repo: text(detected, "repo"),
            provider: text(detected, "provider"),
            pull_requests: value["pullRequests"]
                .as_array()?
                .iter()
                .filter_map(|pr| {
                    Some(PullRequest {
                        number: pr["number"].as_u64().filter(|n| *n > 0)?,
                        provider: text(pr, "provider"),
                        url: text(pr, "url"),
                        repo: text(pr, "repo"),
                        title: text(pr, "title"),
                        state: text(pr, "state"),
                        author: text(pr, "author"),
                    })
                })
                .collect(),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChoiceKind {
    PullRequest,
    Ticket,
    /// Another session (the `@` menu): the app's key for it, and the line the
    /// agent is sent about it.
    Session {
        key: String,
        note: String,
    },
}

/// One row of the `#` menu, or a session picked in the `@` menu.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub kind: ChoiceKind,
    /// `#12` or `PROJ-7`.
    pub label: String,
    pub title: String,
    /// The state or status, as the provider names it.
    pub status: String,
    /// Done, merged and closed read muted.
    pub finished: bool,
    /// What replaces the `#…` token in the draft.
    pub insert: String,
    /// Where the item lives on the web, when known (`https://…`).
    pub url: String,
}

impl Choice {
    pub fn pull_request(pr: &PullRequest) -> Self {
        Self {
            kind: ChoiceKind::PullRequest,
            label: format!("#{}", pr.number),
            title: pr.title.clone(),
            status: pr.state.clone(),
            finished: matches!(pr.state.as_str(), "merged" | "closed"),
            insert: format!("#{}", pr.number),
            url: pr.url.clone(),
        }
    }

    pub fn ticket(ticket: &Summary) -> Self {
        Self {
            kind: ChoiceKind::Ticket,
            label: ticket.key.clone(),
            title: ticket.title.clone(),
            status: ticket.status.clone(),
            finished: ticket.category == Category::Done,
            insert: ticket.key.clone(),
            url: ticket.url.clone(),
        }
    }

    pub fn session(offer: &super::session_mentions::Offer) -> Self {
        Self {
            kind: ChoiceKind::Session {
                key: offer.key.clone(),
                note: offer.note.clone(),
            },
            label: "Session".into(),
            title: offer.title.clone(),
            status: String::new(),
            finished: !offer.running,
            insert: offer.insert.clone(),
            url: String::new(),
        }
    }

    /// A stable id for the row's element and test selector.
    pub fn id(&self) -> String {
        match &self.kind {
            ChoiceKind::Session { key, .. } => format!("session-{key}"),
            ChoiceKind::PullRequest => format!("pr-{}", self.label.trim_start_matches('#')),
            ChoiceKind::Ticket => format!("ticket-{}", self.label),
        }
    }
}

/// The menu's rows: pull requests first when the query is a number (that is
/// what `#12` usually means), with the one numbered exactly that at the top,
/// tickets first otherwise; each kind capped.
pub fn choices(prs: Option<&PrMatches>, tickets: Option<&TicketList>, query: &str) -> Vec<Choice> {
    let exact: Option<u64> = query.parse().ok();
    let mut prs: Vec<&PullRequest> = prs
        .map(|m| m.pull_requests.iter().collect())
        .unwrap_or_default();
    // Stable: the hub's order otherwise.
    prs.sort_by_key(|pr| Some(pr.number) != exact);
    let prs: Vec<Choice> = prs
        .into_iter()
        .take(MENU_ROWS)
        .map(Choice::pull_request)
        .collect();
    let tickets: Vec<Choice> = tickets
        .map(|l| {
            l.tickets
                .iter()
                .take(MENU_ROWS)
                .map(Choice::ticket)
                .collect()
        })
        .unwrap_or_default();
    if is_number(query) || query.is_empty() {
        prs.into_iter().chain(tickets).collect()
    } else {
        tickets.into_iter().chain(prs).collect()
    }
}

/// `12`: a query that names a pull request by number.
pub fn is_number(query: &str) -> bool {
    !query.is_empty() && query.bytes().all(|b| b.is_ascii_digit())
}

fn is_ref_word_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-')
}

/// Whether `draft` still contains `token` (`#12`, `PROJ-7`) as a whole
/// reference rather than as a prefix of `#1203` or `PROJ-70`.
pub fn draft_contains_ref(draft: &str, token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    let mut from = 0;
    while let Some(rel) = draft[from..].find(token) {
        let start = from + rel;
        let end = start + token.len();
        let left_ok = draft[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !is_ref_word_char(c));
        let right_ok = draft[end..]
            .chars()
            .next()
            .is_none_or(|c| !is_ref_word_char(c));
        if left_ok && right_ok {
            return true;
        }
        from = end;
    }
    false
}

/// Remove every whole-reference occurrence of `token` from `draft`,
/// collapsing any double space left behind.
pub fn remove_ref_from_draft(draft: &str, token: &str) -> String {
    if token.is_empty() {
        return draft.to_owned();
    }
    let mut out = String::with_capacity(draft.len());
    let mut rest = draft;
    let mut removed = false;
    while let Some(pos) = rest.find(token) {
        let before = &rest[..pos];
        let after = &rest[pos + token.len()..];
        let prev = before
            .chars()
            .next_back()
            .or_else(|| out.chars().next_back());
        let left_ok = prev.is_none_or(|c| !is_ref_word_char(c));
        let right_ok = after.chars().next().is_none_or(|c| !is_ref_word_char(c));
        if left_ok && right_ok {
            out.push_str(before);
            // Collapse adjacent horizontal spaces around the removed token.
            let after_space = after.strip_prefix(' ');
            if let Some(tail) = after_space
                && (tail.is_empty() || tail.starts_with('\n'))
                && out.ends_with(' ')
            {
                out.pop();
                rest = tail;
            } else if let Some(tail) = after_space
                && (out.ends_with(' ') || out.is_empty() || out.ends_with('\n'))
            {
                rest = tail;
            } else if out.ends_with(' ') && (after.is_empty() || after.starts_with('\n')) {
                out.pop();
                rest = after;
            } else {
                rest = after;
            }
            removed = true;
        } else {
            out.push_str(&rest[..pos + token.len()]);
            rest = after;
        }
    }
    if !removed {
        return draft.to_owned();
    }
    out.push_str(rest);
    out
}

/// Where `#number` goes, from what `pr.search` found in the session's
/// folder: the pull request with that number, else the repository's issue
/// of that number (GitHub redirects it to a pull request), or the work item
/// on Azure DevOps.
pub fn reference_url(matches: &PrMatches, number: u64) -> Option<String> {
    if let Some(pr) = matches
        .pull_requests
        .iter()
        .find(|pr| pr.number == number && pr.url.starts_with("https://"))
    {
        return Some(pr.url.clone());
    }
    matches
        .pull_requests
        .iter()
        .find_map(|pr| {
            crate::workspace::pull_requests::reference_url_for(&pr.provider, &pr.url, number)
        })
        .or_else(|| github_reference(&matches.provider, &matches.repo, number))
}

/// `https://github.com/owner/name/issues/12`, for a GitHub repository known
/// only by its name.
pub fn github_reference(provider: &str, repo: &str, number: u64) -> Option<String> {
    let (owner, name) = repo.split_once('/')?;
    let part = |p: &str| {
        !p.is_empty()
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    (provider == "github" && part(owner) && part(name))
        .then(|| format!("https://github.com/{owner}/{name}/issues/{number}"))
}

/// Ticket projects whose keys link in chat. Process-wide: chat text is
/// linkified deep in Markdown rendering, which has no view to ask.
static PROJECTS: RwLock<Option<Arc<Known>>> = RwLock::new(None);
/// Counts changes to [`PROJECTS`]: text linkified before a change is
/// parsed again (its view's id carries this).
static EPOCH: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Known {
    /// `tickets.jira.projects`; when set, only these link.
    configured: BTreeSet<String>,
    /// `tickets.gitlab.projects` and `tickets.gitea.projects`, lower-cased.
    repositories: BTreeSet<String>,
    /// Projects of tickets the hub listed, while none are configured.
    seen: BTreeSet<String>,
}

impl Known {
    fn links(&self, project: &str) -> bool {
        if self.configured.is_empty() {
            self.seen.contains(project)
        } else {
            self.configured.contains(project)
        }
    }
}

/// How many times the linked projects have changed.
pub fn epoch() -> u64 {
    EPOCH.load(Ordering::Relaxed)
}

/// Change the known projects; returns whether which keys link changed.
fn change(edit: impl FnOnce(&mut Known)) -> bool {
    let mut held = PROJECTS.write().unwrap_or_else(|e| e.into_inner());
    let before = held.as_deref().cloned().unwrap_or_default();
    let mut next = before.clone();
    edit(&mut next);
    if next == before {
        return false;
    }
    *held = Some(Arc::new(next));
    EPOCH.fetch_add(1, Ordering::Relaxed);
    true
}

/// The tracker answered: its configured projects replace what was known,
/// and keys learned from an earlier tracker's tickets are forgotten. With
/// no tracker signed in, nothing links.
pub fn replace_projects<'a>(
    signed_in: bool,
    configured: impl IntoIterator<Item = &'a str>,
) -> bool {
    let (repositories, configured): (Vec<&str>, Vec<&str>) = configured
        .into_iter()
        .filter(|_| signed_in)
        .partition(|p| p.contains('/'));
    change(|known| {
        *known = Known {
            configured: configured
                .into_iter()
                .filter(|p| project_like(p))
                .map(str::to_owned)
                .collect(),
            repositories: repositories.iter().map(|p| p.to_lowercase()).collect(),
            seen: BTreeSet::new(),
        }
    })
}

/// Projects of tickets' keys (`PROJ` of `PROJ-7`) the hub listed. They
/// link only while the tracker has no projects configured.
pub fn remember_keys<'a>(keys: impl IntoIterator<Item = &'a str>) -> bool {
    let fresh: Vec<String> = keys
        .into_iter()
        // Repositories only link when they are configured.
        .filter(|k| !k.contains('/'))
        .filter_map(|k| k.rsplit_once('-').map(|(p, _)| p))
        .filter(|p| project_like(p))
        .map(str::to_owned)
        .collect();
    change(|known| known.seen.extend(fresh))
}

#[cfg(test)]
pub fn forget_projects() {
    *PROJECTS.write().unwrap_or_else(|e| e.into_inner()) = None;
}

fn project_like(project: &str) -> bool {
    (1..=50).contains(&project.len())
        && project.starts_with(|c: char| c.is_ascii_uppercase())
        && project
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// Whether `token` is a key of a project the tracker named: `PROJ-123`, or
/// `owner/repo#12`.
pub fn ticket_like(token: &str) -> bool {
    let repository = token.contains('/');
    let Some((project, number)) = token.rsplit_once(if repository { '#' } else { '-' }) else {
        return false;
    };
    if !(repository || project_like(project))
        || !(1..=10).contains(&number.len())
        || !number.bytes().all(|b| b.is_ascii_digit())
        || number.starts_with('0')
    {
        return false;
    }
    PROJECTS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|known| match repository {
            true => known.repositories.contains(&project.to_lowercase()),
            false => known.links(project),
        })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    /// Tests that change the known projects run one at a time.
    pub(crate) static PROJECTS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn tokens_start_a_word_and_end_at_the_cursor() {
        let at = |draft: &str| token_at(draft, draft.len()).map(|t| (t.start, t.query));
        assert_eq!(at("#"), Some((0, String::new())));
        assert_eq!(at("see #12"), Some((4, "12".into())));
        assert_eq!(at("fix (#PROJ-4"), Some((5, "PROJ-4".into())));
        assert_eq!(at("login #page"), Some((6, "page".into())));
        assert_eq!(at("a#1"), None, "a URL fragment");
        assert_eq!(at("#12 done"), None, "the word ended");
        assert_eq!(at("`#12"), None, "inside inline code");
        assert_eq!(at("##"), None, "a heading");
        assert_eq!(at("plain"), None);
        let draft = "see #12 and more";
        assert_eq!(token_at(draft, 7).map(|t| t.query), Some("12".into()));
        assert_eq!(token_at("é#", 1), None, "not a character boundary");
    }

    #[test]
    fn pr_search_replies_parse_and_rows_order_by_query() {
        let prs = PrMatches::parse(&json!({
            "detected": {"provider": "github", "repo": "o/r"},
            "pullRequests": [
                {"provider": "github", "url": "https://github.com/o/r/pull/12", "repo": "o/r",
                 "number": 12, "title": "Login page", "state": "merged", "author": "dj"},
                {"number": 0, "title": "bad"}
            ]
        }))
        .unwrap();
        assert_eq!(prs.repo, "o/r");
        assert_eq!(prs.pull_requests.len(), 1);
        let tickets = TicketList::parse(&json!({"tickets": [
            {"key": "PROJ-7", "title": "Login fails", "status": "Done", "statusCategory": "done"}
        ], "truncated": false}))
        .unwrap();
        let rows = choices(Some(&prs), Some(&tickets), "12");
        assert_eq!(rows[0].label, "#12");
        assert!(rows[0].finished);
        assert_eq!(rows[0].insert, "#12");
        let rows = choices(Some(&prs), Some(&tickets), "login");
        assert_eq!(rows[0].insert, "PROJ-7");
        assert_eq!(rows[0].id(), "ticket-PROJ-7");
        assert_eq!(rows[1].id(), "pr-12");
        assert!(choices(None, None, "").is_empty());
    }

    #[test]
    fn the_exact_number_leads_and_references_find_a_url() {
        let pr = |number: u64| {
            json!({"provider": "github", "url": format!("https://github.com/o/r/pull/{number}"),
                "repo": "o/r", "number": number, "title": "t", "state": "open"})
        };
        let prs = PrMatches::parse(&json!({
            "detected": {"provider": "github", "repo": "o/r"},
            "pullRequests": [pr(1203), pr(12), pr(120)]
        }))
        .unwrap();
        let rows = choices(Some(&prs), None, "12");
        let labels: Vec<_> = rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["#12", "#1203", "#120"]);
        assert_eq!(
            reference_url(&prs, 12).as_deref(),
            Some("https://github.com/o/r/pull/12")
        );
        assert_eq!(
            reference_url(&prs, 7).as_deref(),
            Some("https://github.com/o/r/issues/7")
        );
        let bare = PrMatches {
            repo: "o/r".into(),
            provider: "github".into(),
            pull_requests: Vec::new(),
        };
        assert_eq!(
            reference_url(&bare, 7).as_deref(),
            Some("https://github.com/o/r/issues/7")
        );
        assert_eq!(github_reference("github", "o/r?x", 7), None);
        assert_eq!(github_reference("azure-devops", "o/r", 7), None);
    }

    #[test]
    fn only_named_projects_make_keys() {
        let _guard = PROJECTS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        forget_projects();
        assert!(!ticket_like("PROJ-12"), "nothing named yet");
        // No projects configured: keys of listed tickets link.
        assert!(!replace_projects(true, []), "nothing changed");
        assert!(remember_keys(["WEB_2-9", "not a key"]));
        assert!(!remember_keys(["WEB_2-1"]), "nothing new");
        assert!(ticket_like("WEB_2-1"));
        // Configured projects replace what was learned, and only they link.
        assert!(replace_projects(true, ["PROJ", "not a project", ""]));
        assert!(ticket_like("PROJ-12"));
        assert!(!ticket_like("WEB_2-1"));
        assert!(remember_keys(["OTHER-3"]));
        assert!(!ticket_like("OTHER-3"), "not a configured project");
        assert!(!ticket_like("UTF-8"));
        assert!(!ticket_like("PROJ-012"));
        assert!(!ticket_like("PROJ-"));
        assert!(!ticket_like("proj-12"));
        // A repository links as listed, and leaves Jira's keys as they were.
        assert!(replace_projects(true, ["my-team/App"]));
        assert!(ticket_like("My-Team/app#12"));
        assert!(!ticket_like("my-team/app"));
        assert!(!ticket_like("my-team/app#0"));
        assert!(!ticket_like("other/app#12"));
        assert!(!remember_keys(["OTHER-A/app#12"]), "never learned");
        assert!(remember_keys(["OPS-3"]));
        assert!(ticket_like("OPS-4"));
        // Signed out, nothing links.
        assert!(replace_projects(false, ["PROJ", "my-team/app"]));
        assert!(!ticket_like("PROJ-12"));
        assert!(!ticket_like("my-team/app#12"));
        forget_projects();
    }

    #[test]
    fn draft_ref_presence_and_removal_respect_token_boundaries() {
        assert!(draft_contains_ref("Fix #12 ", "#12"));
        assert!(draft_contains_ref("Fix #12.", "#12"));
        assert!(!draft_contains_ref("Fix #1203 ", "#12"));
        assert!(draft_contains_ref("Check PROJ-7 and PROJ-70", "PROJ-7"));
        assert!(!draft_contains_ref("Check PROJ-70", "PROJ-7"));
        assert_eq!(
            remove_ref_from_draft("Fix PROJ-7 please", "PROJ-7"),
            "Fix please"
        );
        assert_eq!(remove_ref_from_draft("PROJ-7 ", "PROJ-7"), "");
        assert_eq!(remove_ref_from_draft("Fix #12 ", "#12"), "Fix");
        assert_eq!(
            remove_ref_from_draft("Fix #12 and #1203", "#12"),
            "Fix and #1203"
        );
    }
}
