//! The user's own git servers (`gitServers` in config.yaml), which pull
//! requests and tickets both sign in to:
//!
//! ```yaml
//! gitServers:
//!   gitlab: {site: https://gitlab.acme.com, tokenFile: ~/.config/workspacer/gitlab-token}
//!   gitea:  {site: https://git.acme.com, tokenFile: ~/.config/workspacer/gitea-token}
//! ```
//!
//! A repository's remote says where it lives, and anyone can write one. A
//! token therefore goes only to the site it is configured for ([`token`]),
//! never to whatever host a remote or a pasted address names.
use super::pull_requests::remote::Kind;
use anyhow::{Result, anyhow, bail};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The kinds of server a user may run themselves and sign in to by token.
pub(crate) const KINDS: [Kind; 2] = [Kind::Gitlab, Kind::Gitea];

/// One configured server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Server {
    pub kind: Kind,
    /// As [`super::pull_requests::remote::Repo::host`] spells it.
    pub host: String,
    pub token_file: Option<PathBuf>,
}

/// `gitServers.<kind>`: the server, `None` when there is no such section (or
/// Settings cleared it, which leaves both fields blank), or what is wrong
/// with it.
pub(crate) fn read(config: &Value, kind: Kind, home: Option<&Path>) -> Result<Option<Server>> {
    let section = &config["gitServers"][kind.id()];
    if !section.is_object() {
        return Ok(None);
    }
    let text = |key: &str| {
        section[key]
            .as_str()
            .map(str::trim)
            .filter(|t| !t.is_empty())
    };
    let blank = |key: &str| section[key].as_str().is_some_and(|t| t.trim().is_empty());
    if blank("site") && blank("tokenFile") {
        return Ok(None);
    }
    let setting = format!("gitServers.{}.site", kind.id());
    let site = match (text("site"), kind) {
        (Some(site), _) => site,
        (None, Kind::Gitlab) => "https://gitlab.com",
        _ => bail!("{setting} is required"),
    };
    let site = site_url(site, &setting)?;
    let host = site.strip_prefix("https://").unwrap_or(&site).to_owned();
    if host.trim_start_matches("http://").contains('/') {
        bail!("{setting} must be the server's root; one under a path is not supported");
    }
    Ok(Some(Server {
        kind,
        host,
        token_file: text("tokenFile").map(|path| expand(path, home)),
    }))
}

/// The configured servers that can be read.
pub(crate) fn all(config: &Value, home: Option<&Path>) -> Vec<Server> {
    KINDS
        .into_iter()
        .filter_map(|kind| read(config, kind, home).ok().flatten())
        .collect()
}

/// The address a [`Server::host`] is reached at.
pub(crate) fn base(host: &str) -> String {
    if host.contains("://") {
        host.to_owned()
    } else {
        format!("https://{host}")
    }
}

/// The variable a server's token may come from instead of its file.
pub(crate) fn variable(kind: Kind) -> &'static str {
    match kind {
        Kind::Gitlab => "GITLAB_TOKEN",
        _ => "GITEA_TOKEN",
    }
}

/// How to sign in to a server of this kind.
pub(crate) fn hint(kind: Kind) -> String {
    format!(
        "Set the {} site and token file in the app's Settings → Integrations (gitServers.{} in config.yaml), or {} in the hub's environment",
        kind.label(),
        kind.id(),
        variable(kind)
    )
}

/// The token for the configured `server`.
pub(crate) fn token(server: &Server) -> Result<String> {
    let name = variable(server.kind);
    if let Some(token) = std::env::var(name)
        .ok()
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
    {
        return Ok(token);
    }
    let setting = format!("gitServers.{}.tokenFile", server.kind.id());
    match &server.token_file {
        Some(path) => token_file(path, &setting),
        None => bail!("{}", hint(server.kind)),
    }
}

/// The token in the file `setting` names. The owner chose the path (bus
/// callers cannot set it), so a symlink (a dotfile manager's) is followed;
/// the file read is bounded.
pub(crate) fn token_file(path: &Path, setting: &str) -> Result<String> {
    let bytes = std::fs::canonicalize(path)
        .map_err(anyhow::Error::from)
        .and_then(|real| super::files::bounded_bytes(&real, 16 * 1024))
        .map_err(|error| anyhow!("could not read {setting} {}: {error:#}", path.display()))?;
    let token = String::from_utf8_lossy(&bytes).trim().to_owned();
    if token.is_empty() {
        bail!("{setting} {} is empty", path.display());
    }
    Ok(token)
}

/// A site as `scheme://host[:port][/path]`, https unless it is this machine
/// (a token is never sent in the clear to another host).
pub(crate) fn site_url(raw: &str, setting: &str) -> Result<String> {
    let with_scheme = if raw.contains("://") {
        raw.to_owned()
    } else {
        format!("https://{raw}")
    };
    let url =
        url::Url::parse(&with_scheme).map_err(|_| anyhow!("{setting} `{raw}` is not a URL"))?;
    let host = url.host_str().unwrap_or_default();
    if url.scheme() != "https" && !(url.scheme() == "http" && local(host)) {
        bail!("{setting} must be an https URL");
    }
    if !url.username().is_empty() || url.password().is_some() || host.is_empty() {
        bail!("{setting} must be a plain https URL without credentials");
    }
    let mut site = format!("{}://{}", url.scheme(), host);
    if let Some(port) = url.port() {
        site.push_str(&format!(":{port}"));
    }
    site.push_str(url.path().trim_end_matches('/'));
    Ok(site)
}

pub(crate) fn local(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

pub(crate) fn expand(path: &str, home: Option<&Path>) -> PathBuf {
    match (path.strip_prefix("~/").or(path.strip_prefix("~\\")), home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ if path == "~" => home.map(Path::to_path_buf).unwrap_or_else(|| path.into()),
        _ => PathBuf::from(path),
    }
}

/// `text` for GitLab, which runs a line that starts with `/word` as a command
/// (`/close`, `/merge`, `/approve`) when it is posted. What is sent from here
/// is text: such a line is escaped, which reads the same. In a code block the
/// backslash shows; telling code from text the way GitLab does is not worth
/// a command that slips through.
pub(crate) fn plain(text: &str) -> String {
    text.split_inclusive(['\n', '\r'])
        .map(|line| {
            let rest = line.trim_start();
            let command = rest.strip_prefix('/').is_some_and(|rest| {
                let word = rest
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .unwrap_or(rest.len());
                word > 0 && !rest[word..].starts_with('/')
            });
            if command {
                format!("{}\\{rest}", &line[..line.len() - rest.len()])
            } else {
                line.to_owned()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn servers_are_read_with_their_problems() {
        let server = |section: Value, kind| {
            read(
                &json!({"gitServers": section}),
                kind,
                Some(Path::new("/home/dj")),
            )
        };
        assert_eq!(server(json!({}), Kind::Gitlab).unwrap(), None);
        let gitlab = server(json!({"gitlab": {"tokenFile": "~/t"}}), Kind::Gitlab)
            .unwrap()
            .unwrap();
        assert_eq!(gitlab.host, "gitlab.com");
        assert_eq!(gitlab.token_file, Some(PathBuf::from("/home/dj/t")));
        let gitea = |site: &str| server(json!({"gitea": {"site": site}}), Kind::Gitea);
        let host = |site| gitea(site).unwrap().unwrap().host;
        assert_eq!(host("https://Git.Acme.com:8443/"), "git.acme.com:8443");
        assert_eq!(host("http://localhost:3000"), "http://localhost:3000");
        assert_eq!(base("git.acme.com:8443"), "https://git.acme.com:8443");
        assert_eq!(base("http://localhost:3000"), "http://localhost:3000");
        for bad in [
            "http://git.acme.com",
            "https://me:pw@git.acme.com",
            "https://acme.com/git",
        ] {
            assert!(gitea(bad).is_err(), "{bad}");
        }
        assert!(server(json!({"gitea": {}}), Kind::Gitea).is_err());
        // As Settings clears one; a blank site alone is still gitlab.com.
        for kind in KINDS {
            let cleared = json!({kind.id(): {"site": "", "tokenFile": " "}});
            assert_eq!(server(cleared, kind).unwrap(), None);
        }
        let public = json!({"gitlab": {"site": "", "tokenFile": "~/t"}});
        let public = server(public, Kind::Gitlab).unwrap().unwrap();
        assert_eq!(public.host, "gitlab.com");
    }

    #[test]
    fn a_line_gitlab_would_run_is_escaped() {
        assert_eq!(plain("/close"), "\\/close");
        assert_eq!(
            plain("Done.\n  /Merge now\r\n/approve"),
            "Done.\n  \\/Merge now\r\n\\/approve"
        );
        assert_eq!(plain("```\n/close\n```"), "```\n\\/close\n```");
        for same in ["see /close", "/usr/bin/env", "/ alone", "// comment", ""] {
            assert_eq!(plain(same), same);
        }
    }
}
