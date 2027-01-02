//! Which hosted repository a git remote or a pull request URL names.
//!
//! GitHub remotes are recognised on github.com, or on any host when the
//! project says it is GitHub (Enterprise). Azure DevOps remotes are recognised
//! in every spelling the service hands out: `dev.azure.com` (with or without
//! the `org@` user), the legacy `<org>.visualstudio.com` (with or without
//! `DefaultCollection`), and both SSH forms (`ssh.dev.azure.com:v3/…` and
//! `vs-ssh.visualstudio.com:v3/…`).
//!
//! GitLab and Gitea (Forgejo too) run anywhere. A remote is theirs on their
//! public hosts, when the project says so or when the user configured its host;
//! a pull request's address says so by itself
//! (`…/-/merge_requests/5`, `…/pulls/5`).
use serde::{Deserialize, Serialize};

/// Who hosts a repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// github.com, or GitHub Enterprise.
    Github,
    /// dev.azure.com, or its old `visualstudio.com` addresses.
    AzureDevops,
    /// gitlab.com, or a server of the user's.
    Gitlab,
    /// Gitea or Forgejo, which speaks the same API.
    Gitea,
}

impl Kind {
    /// Every kind there is.
    pub const ALL: [Kind; 4] = [Kind::Github, Kind::AzureDevops, Kind::Gitlab, Kind::Gitea];

    /// Its name in the configuration and on the wire.
    pub fn id(self) -> &'static str {
        match self {
            Kind::Github => "github",
            Kind::AzureDevops => "azure-devops",
            Kind::Gitlab => "gitlab",
            Kind::Gitea => "gitea",
        }
    }

    /// The kind with this [`Self::id`].
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.id() == id)
    }

    /// Its name as people read it.
    pub fn label(self) -> &'static str {
        match self {
            Kind::Github => "GitHub",
            Kind::AzureDevops => "Azure DevOps",
            Kind::Gitlab => "GitLab",
            Kind::Gitea => "Gitea",
        }
    }
}

/// A hosted repository. For GitHub `owner` is the user or organisation; for
/// Azure DevOps it is the organisation and `project` holds the project; for
/// GitLab it is the group with its subgroups (`group/sub`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Repo {
    /// Who hosts it.
    pub kind: Kind,
    /// `github.com`; with its port on GitLab and Gitea, and with `http://` in
    /// front when it is reached that way on this machine ([`base`]).
    pub host: String,
    /// The user, organisation or group.
    pub owner: String,
    /// Azure DevOps only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Without `.git`.
    pub name: String,
}

impl Repo {
    /// "owner/name", or "org/project/name" for Azure DevOps.
    pub fn display(&self) -> String {
        match &self.project {
            Some(project) => format!("{}/{}/{}", self.owner, project, self.name),
            None => format!("{}/{}", self.owner, self.name),
        }
    }

    /// The page of its pull request `number`.
    pub fn pull_request_url(&self, number: u64) -> String {
        match self.kind {
            Kind::Github => format!(
                "https://{}/{}/{}/pull/{number}",
                self.host, self.owner, self.name
            ),
            Kind::AzureDevops => format!(
                "https://{}/{}/{}/_git/{}/pullrequest/{number}",
                self.host,
                encode(&self.owner),
                encode(self.project.as_deref().unwrap_or_default()),
                encode(&self.name)
            ),
            Kind::Gitlab => format!("{}/-/merge_requests/{number}", self.page()),
            Kind::Gitea => format!("{}/pulls/{number}", self.page()),
        }
    }

    /// The repository's own page on GitLab or Gitea.
    pub fn page(&self) -> String {
        let owner: Vec<String> = self.owner.split('/').map(encode).collect();
        format!(
            "{}/{}/{}",
            base(&self.host),
            owner.join("/"),
            encode(&self.name)
        )
    }
}

/// One pull request on a hosted repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrRef {
    /// Where it is to be merged.
    pub repo: Repo,
    /// As its page counts it.
    pub number: u64,
}

impl PrRef {
    /// Its page, without what a pasted address had behind it.
    pub fn url(&self) -> String {
        self.repo.pull_request_url(self.number)
    }

    /// A comment's id among everything said on this pull request. GitHub's
    /// ids are already unique, GitLab's and Gitea's on their server; Azure
    /// DevOps numbers each thread's comments from 1, so there the thread is
    /// part of the id.
    pub fn comment_key(&self, thread: &str, comment: &str) -> String {
        match self.repo.kind {
            Kind::Github | Kind::Gitlab | Kind::Gitea => comment.to_owned(),
            Kind::AzureDevops => format!("{thread}/{comment}"),
        }
    }

    /// The same, among every pull request this hub knows.
    pub fn global_comment_key(&self, thread: &str, comment: &str) -> String {
        let key = self.comment_key(thread, comment);
        match self.repo.kind {
            Kind::Github => key,
            Kind::AzureDevops | Kind::Gitlab | Kind::Gitea => {
                format!("{} {key}", self.url().to_lowercase())
            }
        }
    }
}

/// The kinds of server a user may run themselves and sign in to by token.
pub const KINDS: [Kind; 2] = [Kind::Gitlab, Kind::Gitea];

const AZURE_HOST: &str = "dev.azure.com";

/// The repository a remote URL names. `hint` is the project's configured
/// provider, or the kind of server configured at that host: it lets a GitHub
/// Enterprise host count as GitHub, and any other as GitLab or Gitea.
pub fn parse_remote(remote: &str, hint: Option<Kind>) -> Option<Repo> {
    let (host, segments) = split(remote)?;
    azure(&host, &segments, false)
        .or_else(|| github(&host, &segments, hint, false).map(|(repo, _)| repo))
        .or_else(|| hosted(remote, &host, &segments, hint))
}

/// The pull request a web URL names.
pub fn parse_pull_request(url: &str, hint: Option<Kind>) -> Option<PrRef> {
    let (host, segments) = split(url)?;
    if let Some(repo) = azure(&host, &segments, true) {
        let at = segments
            .iter()
            .position(|s| s.eq_ignore_ascii_case("pullrequest"))?;
        let number = segments.get(at + 1)?.parse().ok()?;
        return Some(PrRef { repo, number });
    }
    if let Some(pr) = hosted_pull_request(url, &host, &segments) {
        return Some(pr);
    }
    let (repo, rest) = github(&host, &segments, hint, true)?;
    match rest {
        [pull, number, ..] if pull == "pull" => Some(PrRef {
            repo,
            number: number.parse().ok()?,
        }),
        _ => None,
    }
}

/// Host (lowercase, without port or user) and decoded path segments of an
/// http(s), ssh or scp-style (`user@host:path`) URL.
fn split(raw: &str) -> Option<(String, Vec<String>)> {
    let raw = raw.trim();
    let normalized = if raw.contains("://") {
        raw.to_owned()
    } else {
        // scp-like: [user@]host:path, never a Windows drive or a local path.
        let (authority, path) = raw.split_once(':')?;
        if authority.is_empty() || authority.contains('/') || authority.len() == 1 {
            return None;
        }
        format!("ssh://{authority}/{}", path.trim_start_matches('/'))
    };
    let url = url::Url::parse(&normalized).ok()?;
    if !matches!(url.scheme(), "https" | "http" | "ssh" | "git") {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    let segments = url
        .path_segments()?
        .filter(|s| !s.is_empty())
        .map(decode)
        .collect();
    Some((host, segments))
}

fn azure(host: &str, segments: &[String], web: bool) -> Option<Repo> {
    let repo = |org: &str, project: &str, name: &str| {
        Some(Repo {
            kind: Kind::AzureDevops,
            host: AZURE_HOST.into(),
            owner: org.to_owned(),
            project: Some(project.to_owned()),
            name: name.trim_end_matches(".git").to_owned(),
        })
    };
    // ssh.dev.azure.com:v3/org/project/repo, org@vs-ssh.visualstudio.com:v3/…
    if !web && (host == "ssh.dev.azure.com" || host == "vs-ssh.visualstudio.com") {
        return match segments {
            [v3, org, project, name, ..] if v3 == "v3" => repo(org, project, name),
            _ => None,
        };
    }
    let (org, rest) = if host == AZURE_HOST {
        let (org, rest) = segments.split_first()?;
        (org.as_str(), rest)
    } else {
        let org = host.strip_suffix(".visualstudio.com")?;
        let rest = match segments {
            [collection, rest @ ..] if collection.eq_ignore_ascii_case("DefaultCollection") => rest,
            rest => rest,
        };
        (org, rest)
    };
    match rest {
        [project, git, name, ..] if git == "_git" => repo(org, project, name),
        // A repository named like its project: dev.azure.com/org/_git/repo.
        [git, name, ..] if git == "_git" => repo(org, name, name),
        _ => None,
    }
}

fn github<'a>(
    host: &str,
    segments: &'a [String],
    hint: Option<Kind>,
    web: bool,
) -> Option<(Repo, &'a [String])> {
    let known = host == "github.com" || host == "www.github.com" || host == "ssh.github.com";
    if !known && hint != Some(Kind::Github) {
        return None;
    }
    let [owner, name, rest @ ..] = segments else {
        return None;
    };
    if !web && !rest.is_empty() {
        return None;
    }
    let host = if known { "github.com" } else { host };
    Some((
        Repo {
            kind: Kind::Github,
            host: host.into(),
            owner: owner.clone(),
            project: None,
            name: name.trim_end_matches(".git").to_owned(),
        },
        rest,
    ))
}

/// The public servers of each kind.
fn public(host: &str) -> Option<Kind> {
    match host {
        "gitlab.com" | "www.gitlab.com" | "altssh.gitlab.com" => Some(Kind::Gitlab),
        "gitea.com" | "codeberg.org" => Some(Kind::Gitea),
        _ => None,
    }
}

/// Where the web pages of `url`'s server are: with the port of an http(s)
/// address. An ssh address does not say; its host alone is the best guess.
fn web_host(url: &str, host: &str) -> String {
    let host = match host {
        "www.gitlab.com" | "altssh.gitlab.com" => "gitlab.com",
        host => host,
    };
    let Ok(url) = url::Url::parse(url.trim()) else {
        return host.to_owned();
    };
    let port = match (url.scheme(), url.port()) {
        ("http" | "https", Some(port)) => format!(":{port}"),
        _ => String::new(),
    };
    if url.scheme() == "http" && local(host) {
        format!("http://{host}{port}")
    } else {
        format!("{host}{port}")
    }
}

/// `segments` as the path of a repository on a GitLab or Gitea server.
fn at_path(kind: Kind, host: String, segments: &[String]) -> Option<Repo> {
    let (name, owner) = segments.split_last()?;
    let deep = kind == Kind::Gitlab;
    // A segment that is not one name would address something else.
    let plain = |s: &String| !s.contains('/') && s != "." && s != "..";
    if owner.is_empty() || (owner.len() > 1 && !deep) || !segments.iter().all(plain) {
        return None;
    }
    Some(Repo {
        kind,
        host,
        owner: owner.join("/"),
        project: None,
        name: name.trim_end_matches(".git").to_owned(),
    })
}

/// A git remote on a GitLab or Gitea server.
fn hosted(remote: &str, host: &str, segments: &[String], hint: Option<Kind>) -> Option<Repo> {
    let kind = public(host).or(hint.filter(|kind| KINDS.contains(kind)))?;
    at_path(kind, web_host(remote, host), segments)
}

/// A pull request's page on a GitLab or Gitea server, known by its shape.
fn hosted_pull_request(url: &str, host: &str, segments: &[String]) -> Option<PrRef> {
    let at = |name: &str| segments.iter().position(|s| s == name);
    let (kind, path, number) = match (at("merge_requests"), at("pulls")) {
        (Some(at), _) if at >= 3 && segments[at - 1] == "-" => {
            (Kind::Gitlab, &segments[..at - 1], segments.get(at + 1)?)
        }
        (_, Some(2)) if !host.ends_with("github.com") => {
            (Kind::Gitea, &segments[..2], segments.get(3)?)
        }
        _ => return None,
    };
    Some(PrRef {
        repo: at_path(kind, web_host(url, host), path)?,
        number: number.parse().ok().filter(|n| *n > 0)?,
    })
}

fn decode(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = segment.get(i + 1..i + 3).filter(|_| bytes[i] == b'%');
        match hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The address a [`Repo::host`] is reached at.
pub fn base(host: &str) -> String {
    if host.contains("://") {
        host.to_owned()
    } else {
        format!("https://{host}")
    }
}

/// Whether `host` is this machine.
pub fn local(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

/// Percent-encodes a path segment (Azure DevOps project names carry spaces).
pub fn encode(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gh(owner: &str, name: &str) -> Repo {
        Repo {
            kind: Kind::Github,
            host: "github.com".into(),
            owner: owner.into(),
            project: None,
            name: name.into(),
        }
    }

    fn ado(org: &str, project: &str, name: &str) -> Repo {
        Repo {
            kind: Kind::AzureDevops,
            host: AZURE_HOST.into(),
            owner: org.into(),
            project: Some(project.into()),
            name: name.into(),
        }
    }

    #[test]
    fn github_remotes_in_every_spelling() {
        for remote in [
            "https://github.com/DJTouchette/workspacer.git",
            "https://github.com/DJTouchette/workspacer",
            "https://user:token@github.com/DJTouchette/workspacer/",
            "git@github.com:DJTouchette/workspacer.git",
            "ssh://git@ssh.github.com:443/DJTouchette/workspacer.git",
        ] {
            assert_eq!(
                parse_remote(remote, None),
                Some(gh("DJTouchette", "workspacer")),
                "{remote}"
            );
        }
    }

    #[test]
    fn enterprise_hosts_need_the_project_to_say_github() {
        let remote = "git@git.example.com:team/app.git";
        assert_eq!(parse_remote(remote, None), None);
        let repo = parse_remote(remote, Some(Kind::Github)).unwrap();
        assert_eq!(
            (repo.host.as_str(), repo.display()),
            ("git.example.com", "team/app".into())
        );
    }

    #[test]
    fn azure_remotes_in_every_spelling() {
        let expected = ado("contoso", "Fabrikam Fiber", "web-app");
        for remote in [
            "https://dev.azure.com/contoso/Fabrikam%20Fiber/_git/web-app",
            "https://contoso@dev.azure.com/contoso/Fabrikam%20Fiber/_git/web-app",
            "https://contoso.visualstudio.com/Fabrikam%20Fiber/_git/web-app",
            "https://contoso.visualstudio.com/DefaultCollection/Fabrikam%20Fiber/_git/web-app",
            "git@ssh.dev.azure.com:v3/contoso/Fabrikam%20Fiber/web-app",
            "contoso@vs-ssh.visualstudio.com:v3/contoso/Fabrikam%20Fiber/web-app",
        ] {
            assert_eq!(
                parse_remote(remote, None),
                Some(expected.clone()),
                "{remote}"
            );
        }
        assert_eq!(
            parse_remote("https://dev.azure.com/contoso/_git/tools", None),
            Some(ado("contoso", "tools", "tools"))
        );
    }

    #[test]
    fn local_paths_and_other_hosts_are_not_repositories() {
        for remote in [
            "C:\\work\\repo",
            "/home/me/repo",
            "../repo",
            "https://bitbucket.org/group/project.git",
        ] {
            assert_eq!(parse_remote(remote, None), None, "{remote}");
        }
    }

    #[test]
    fn pull_request_urls_round_trip() {
        let github = parse_pull_request(
            "https://github.com/DJTouchette/workspacer/pull/42/files",
            None,
        )
        .unwrap();
        assert_eq!(github.number, 42);
        assert_eq!(
            github.url(),
            "https://github.com/DJTouchette/workspacer/pull/42"
        );
        let azure = parse_pull_request(
            "https://contoso.visualstudio.com/Fabrikam%20Fiber/_git/web-app/pullrequest/7?_a=files",
            None,
        )
        .unwrap();
        assert_eq!(azure.repo, ado("contoso", "Fabrikam Fiber", "web-app"));
        assert_eq!(
            azure.url(),
            "https://dev.azure.com/contoso/Fabrikam%20Fiber/_git/web-app/pullrequest/7"
        );
        assert_eq!(parse_pull_request(&azure.url(), None), Some(azure));
        assert_eq!(
            parse_pull_request("https://github.com/DJTouchette/workspacer/issues/3", None),
            None
        );
    }

    #[test]
    fn gitlab_and_gitea_are_recognised_by_host_setting_or_address() {
        let named = |remote: &str, hint| {
            parse_remote(remote, hint).map(|r| (r.kind, r.host.clone(), r.display()))
        };
        let is = |kind, host: &str, path: &str| Some((kind, host.to_owned(), path.to_owned()));
        let app = is(Kind::Gitlab, "gitlab.com", "group/sub/app");
        assert_eq!(named("https://gitlab.com/group/sub/app.git", None), app);
        assert_eq!(named("git@gitlab.com:group/sub/app.git", None), app);
        assert_eq!(
            named("ssh://git@codeberg.org/dj/app.git", None),
            is(Kind::Gitea, "codeberg.org", "dj/app")
        );
        let own = "https://git.acme.com:8443/dj/app.git";
        assert_eq!(named(own, None), None);
        for kind in KINDS {
            assert_eq!(
                named(own, Some(kind)),
                is(kind, "git.acme.com:8443", "dj/app")
            );
        }
        // Gitea has no subgroups.
        assert_eq!(named("https://git.acme.com/a/b/c", Some(Kind::Gitea)), None);
        assert_eq!(
            named("http://localhost:3000/dj/app.git", Some(Kind::Gitea)),
            is(Kind::Gitea, "http://localhost:3000", "dj/app")
        );
        // A hint never renames a host that is known.
        assert_eq!(
            parse_remote("https://github.com/o/r", Some(Kind::Gitlab))
                .unwrap()
                .kind,
            Kind::Github
        );

        for hint in [None, Some(Kind::Github)] {
            let gitlab = parse_pull_request(
                "https://git.acme.com/group/sub/app/-/merge_requests/5/diffs?x=1#note_3",
                hint,
            )
            .unwrap();
            assert_eq!((gitlab.repo.kind, gitlab.number), (Kind::Gitlab, 5));
            assert_eq!(
                gitlab.url(),
                "https://git.acme.com/group/sub/app/-/merge_requests/5"
            );
            let gitea =
                parse_pull_request("http://localhost:3000/dj/app/pulls/7/files", hint).unwrap();
            assert_eq!((gitea.repo.kind, gitea.number), (Kind::Gitea, 7));
            assert_eq!(gitea.url(), "http://localhost:3000/dj/app/pulls/7");
        }
        for other in [
            "https://github.com/o/r/pulls/7",
            "https://git.acme.com/o/r/pulls",
            "https://git.acme.com/o/r/pulls/dj",
            "https://git.acme.com/o%2F..%2Fx/r/pulls/7",
            "https://git.acme.com/app/-/merge_requests/5",
        ] {
            assert_eq!(parse_pull_request(other, None), None, "{other}");
        }
    }
}
