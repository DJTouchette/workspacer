//! Pull requests and tickets by their web address: which one it names, the id a
//! chat keeps it under, and those a message mentions.
//!
//! Only addresses are looked for in a message. `PROJ-7` alone is also how
//! `UTF-8` is written, and `#12` may be anything.

use crate::remote::{parse_pull_request, Kind, PrRef};
use url::Url;

/// A ticket with a page of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TicketRef {
    /// Its server, with the port if it has one.
    pub host: String,
    /// As people write it: `PROJ-7`, `owner/repo#12`.
    pub key: String,
    /// Its page, without what a pasted address had behind it.
    pub url: String,
}

/// What an address in a message names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebRef {
    /// A pull or merge request.
    PullRequest(PrRef),
    /// An issue or ticket.
    Ticket(TicketRef),
}

impl WebRef {
    /// The id a chat keeps it under.
    pub fn id(&self) -> String {
        match self {
            Self::PullRequest(pr) => pull_request_id(pr),
            Self::Ticket(ticket) => ticket_id(&ticket.host, &ticket.key),
        }
    }
}

/// The id a chat keeps a pull request under: `github.com/owner/name#12`. Hosts
/// do not tell upper from lower case in names, so the id is in lower case.
pub fn pull_request_id(pr: &PrRef) -> String {
    let host = pr.repo.host.trim_start_matches("http://");
    format!("{host}/{}#{}", pr.repo.display(), pr.number).to_lowercase()
}

/// The id a chat keeps a ticket under: `acme.atlassian.net/PROJ-7`, or
/// `github.com/owner/name#12`.
pub fn ticket_id(host: &str, key: &str) -> String {
    let host = host.to_lowercase();
    match key.contains('#') {
        true => format!("{host}/{}", key.to_lowercase()),
        false => format!("{host}/{}", key.to_uppercase()),
    }
}

fn digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// Whether `key` is written like a ticket: `#12`, `PROJ-7`, `owner/repo#12`.
pub fn ticket_like(key: &str) -> bool {
    if let Some((before, number)) = key.rsplit_once('#') {
        return digits(number) && !before.contains(char::is_whitespace);
    }
    key.rsplit_once('-').is_some_and(|(project, number)| {
        digits(number)
            && project.starts_with(|c: char| c.is_ascii_alphabetic())
            && project
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// A ticket's key read from its URL: Jira `/browse/PROJ-7`, Linear
/// `/issue/ENG-12/…`, GitHub or GitLab `/owner/repo/issues/12`.
pub fn ticket_key(url: &Url) -> Option<String> {
    key_at(url).map(|(key, _)| key)
}

/// The key, and how many segments of the path name the ticket.
fn key_at(url: &Url) -> Option<(String, usize)> {
    let segments: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    for (at, segment) in segments.iter().enumerate() {
        let next = segments.get(at + 1);
        match *segment {
            "browse" | "issue" | "selectedIssue" => {
                if let Some(next) = next.filter(|k| ticket_like(k)) {
                    return Some((next.to_uppercase(), at + 2));
                }
            }
            "issues" | "work_items" => {
                let number = next.filter(|n| digits(n))?;
                let repo: Vec<&str> = segments[..at]
                    .iter()
                    .copied()
                    .filter(|s| *s != "-")
                    .collect();
                let key = match repo.len() {
                    0 => format!("#{number}"),
                    _ => format!("{}#{number}", repo.join("/")),
                };
                return Some((key, at + 2));
            }
            _ => {}
        }
    }
    None
}

/// The ticket that `url`, which somebody says is a ticket's, opens. `key`: how
/// they write it, where the address does not say.
pub fn ticket_at(url: &str, key: Option<&str>) -> Option<TicketRef> {
    let mut url = Url::parse(url.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    // Nobody's password is kept.
    url.set_username("").ok()?;
    url.set_password(None).ok()?;
    let host = url.host_str()?.trim_start_matches("www.").to_owned();
    let host = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    };
    let key = match key_at(&url) {
        Some((key, segments)) => {
            let path = url.path_segments()?.filter(|s| !s.is_empty());
            let path: Vec<&str> = path.take(segments).collect();
            let path = path.join("/");
            url.set_path(&path);
            url.set_query(None);
            url.set_fragment(None);
            key
        }
        None => key?.to_owned(),
    };
    Some(TicketRef {
        host,
        key,
        url: url.into(),
    })
}

/// The same for an address nobody says that of: only where it is known to be
/// one by its host or its shape. Other sites have `/issues/12` too.
fn mentioned_ticket(address: &str) -> Option<TicketRef> {
    let url = Url::parse(address).ok()?;
    let segments: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    let host = url.host_str()?.trim_start_matches("www.");
    let is_one = match &segments[..] {
        [_, "issue", key, ..] if host == "linear.app" => ticket_like(key),
        [_, _, "issues", number, ..] if is_public_forge(host) => digits(number),
        [_, _, .., "-", "issues" | "work_items", number] => digits(number),
        // Jira, which may be below a path of a company's own host.
        // A shop has `/browse/shoes-40`.
        [.., "browse", key] => {
            let is_jira = host.ends_with(".atlassian.net") || host.contains("jira");
            !key.contains('#')
                && ticket_like(key)
                && (is_jira || !key.contains(|c: char| c.is_ascii_lowercase()))
        }
        _ => false,
    };
    is_one.then(|| ticket_at(address, None)).flatten()
}

fn is_public_forge(host: &str) -> bool {
    matches!(
        host,
        "github.com" | "gitlab.com" | "gitea.com" | "codeberg.org"
    )
}

/// What an address in a message names, if it is a pull request or a ticket.
pub fn web_ref(address: &str) -> Option<WebRef> {
    // As bots write it, so that GitHub does not tell the other side.
    let direct = address.replacen("://redirect.github.com/", "://github.com/", 1);
    let address = direct.as_str();
    let pr = parse_pull_request(address, None).or_else(|| {
        // GitHub on a company's own server: nobody else writes `/pull/12`.
        let url = Url::parse(address).ok()?;
        let mut path = url.path_segments()?.skip(2);
        let is_github = path.next() == Some("pull") && path.next().is_some_and(digits);
        // An address with a port would lose it.
        let is_github = is_github && url.port().is_none();
        is_github.then(|| parse_pull_request(address, Some(Kind::Github)))?
    });
    if let Some(pr) = pr {
        return Some(WebRef::PullRequest(pr));
    }
    mentioned_ticket(address).map(WebRef::Ticket)
}

/// The pull requests and tickets whose addresses are in `text`, each once, in
/// its order, and no more than `most`.
pub fn mentioned(text: &str, most: usize) -> Vec<WebRef> {
    let mut found: Vec<WebRef> = Vec::new();
    for address in addresses(text) {
        if found.len() >= most {
            break;
        }
        let Some(named) = web_ref(address) else {
            continue;
        };
        let same = |other: &WebRef| {
            std::mem::discriminant(other) == std::mem::discriminant(&named)
                && other.id() == named.id()
        };
        if !found.iter().any(same) {
            found.push(named);
        }
    }
    found
}

/// The web addresses in `text`, without the punctuation around them.
pub fn addresses(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || loop {
        let at = rest.find("http")?;
        let from = &rest[at..];
        if !from.starts_with("https://") && !from.starts_with("http://") {
            rest = &from[4..];
            continue;
        }
        let end = from
            .find(|c: char| !(c.is_ascii_alphanumeric() || "-._~:/?#@!$&*+=%".contains(c)))
            .unwrap_or(from.len());
        rest = &from[end..];
        // What a sentence or markdown puts behind one.
        return Some(from[..end].trim_end_matches(|c| ".:?!*_~#&".contains(c)));
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(text: &str) -> Vec<String> {
        let found = mentioned(text, 100);
        found
            .iter()
            .map(|found| match found {
                WebRef::PullRequest(_) => format!("pr {}", found.id()),
                WebRef::Ticket(_) => format!("ticket {}", found.id()),
            })
            .collect()
    }

    #[test]
    fn a_message_mentions_by_address_alone() {
        for (text, expected) in [
            (
                "See https://github.com/O/r/pull/12.",
                "pr github.com/o/r#12",
            ),
            (
                "([#12](https://github.com/o/r/pull/12))",
                "pr github.com/o/r#12",
            ),
            ("**https://github.com/o/r/pull/12**", "pr github.com/o/r#12"),
            ("<https://github.com/o/r/pull/12>", "pr github.com/o/r#12"),
            ("`https://github.com/o/r/pull/12`", "pr github.com/o/r#12"),
            ("https://github.com/o/r/pull/12。次", "pr github.com/o/r#12"),
            (
                "https://github.com/o/r/pull/12/files#diff-1",
                "pr github.com/o/r#12",
            ),
            (
                "https://git.acme.com/a/b/c/-/merge_requests/5?x=1",
                "pr git.acme.com/a/b/c#5",
            ),
            (
                "https://github.acme.com/o/r/pull/12/files",
                "pr github.acme.com/o/r#12",
            ),
            (
                "https://redirect.github.com/o/r/pull/12",
                "pr github.com/o/r#12",
            ),
            (
                "https://issues.acme.com/browse/PROJ-7",
                "ticket issues.acme.com/PROJ-7",
            ),
            (
                "http://localhost:3000/dj/app/pulls/7",
                "pr localhost:3000/dj/app#7",
            ),
            (
                "https://dev.azure.com/c/My%20App/_git/web/pullrequest/7",
                "pr dev.azure.com/c/my app/web#7",
            ),
            (
                "https://github.com/o/r/issues/3#issuecomment-1",
                "ticket github.com/o/r#3",
            ),
            (
                "https://gitlab.com/a/b/c/-/issues/4",
                "ticket gitlab.com/a/b/c#4",
            ),
            (
                "https://acme.atlassian.net/browse/PROJ-7?x=1,",
                "ticket acme.atlassian.net/PROJ-7",
            ),
            (
                "https://jira.acme.com/jira/browse/proj-7",
                "ticket jira.acme.com/PROJ-7",
            ),
            (
                "https://linear.app/acme/issue/ENG-12/fix-it",
                "ticket linear.app/ENG-12",
            ),
        ] {
            assert_eq!(ids(text), [expected], "{text}");
        }
    }

    #[test]
    fn nothing_else_is_taken_for_one() {
        for text in [
            "PROJ-7, UTF-8, #12 and o/r#12",
            "https://github.com/o/r/pull/new/branch",
            "https://github.com/o/r/pulls and https://github.com/o/r/issues",
            "https://sentry.io/acme/app/issues/123",
            "https://example.com/issues/12",
            "https://example.com/issue/ENG-12",
            "https://example.com/browse/shoes",
            "https://example.com/browse/shoes-40/red",
            "https://example.com/browse/shoes-40",
            "https://example.com/o/r/pull/request",
            "http://localhost:3000/o/r/pull/12",
            "http http:// https:// httpshttps://",
            "github.com/o/r/pull/12",
        ] {
            assert_eq!(ids(text), [""; 0], "{text}");
        }
    }

    #[test]
    fn each_is_found_once_in_order_and_not_without_end() {
        let text = "https://github.com/o/r/pull/2 https://github.com/o/r/issues/2 \
                    https://github.com/O/R/pull/2/files https://github.com/o/r/pull/1";
        assert_eq!(
            ids(text),
            [
                "pr github.com/o/r#2",
                "ticket github.com/o/r#2",
                "pr github.com/o/r#1"
            ]
        );
        assert_eq!(mentioned(text, 1).len(), 1);
    }

    #[test]
    fn the_address_of_a_ticket_is_its_page_without_secrets() {
        let at = |url, key| ticket_at(url, key).map(|t| (t.host, t.key, t.url));
        let is = |host: &str, key: &str, url: &str| Some((host.into(), key.into(), url.into()));
        assert_eq!(
            at(
                "https://me:pw@acme.atlassian.net/browse/PROJ-7?token=x#y",
                None
            ),
            is(
                "acme.atlassian.net",
                "PROJ-7",
                "https://acme.atlassian.net/browse/PROJ-7"
            )
        );
        assert_eq!(
            at("https://github.com/O/r/issues/3/linked", Some("#3")),
            is("github.com", "O/r#3", "https://github.com/O/r/issues/3")
        );
        // A tracker this does not know is as its user says.
        assert_eq!(
            at("https://track.acme.com/t?id=9", Some("T-9")),
            is("track.acme.com", "T-9", "https://track.acme.com/t?id=9")
        );
        assert_eq!(at("https://track.acme.com/t?id=9", None), None);
        assert_eq!(at("file:///browse/PROJ-7", None), None);
    }
}
