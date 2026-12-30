//! Which hub an agent command talks to, and with whose credential. The order
//! is documented in `docs/background-agents-cli.md`: a hub named on the
//! command line, the hub running this session, the hub on this machine, the
//! desktop app's hub.
use super::CommandLine;
use crate::{
    auth,
    client::Client,
    services::launch::session_facade::{ACCESS_FILE_ENV, HUB_URL_ENV, SESSION_ID_ENV},
};
use anyhow::Result;
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// The desktop app's data folders (`apps/native/src/shell/data_dir.rs`), the
/// current name first.
const DESKTOP_FOLDERS: &[&str] = &["Workspacer Native", "Workspacer Native Rust Preview"];
/// What the hub on this machine listens on unless told otherwise.
const DEFAULT_HOST: &str = "127.0.0.1";
const DEFAULT_PORT: u16 = 7895;

/// Exit codes of the agent commands, part of their contract.
pub(super) mod exit {
    pub const FAILED: i32 = 1;
    pub const USAGE: i32 = 2;
    pub const NO_HUB: i32 = 3;
    pub const NEEDS_YOU: i32 = 4;
    pub const TIMED_OUT: i32 = 124;
}

/// A failure with an exit code of its own.
#[derive(Debug)]
pub(super) struct Stop {
    pub code: i32,
    pub message: String,
}
impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Stop {}
pub(super) fn stop(code: i32, message: impl Into<String>) -> anyhow::Error {
    Stop {
        code,
        message: message.into(),
    }
    .into()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    /// Named with `--hub`, `--host` or `--hub-port`.
    Named,
    /// The hub running the session this command was started in.
    Session,
    /// `serve` on this machine.
    Machine,
    /// The desktop app's own hub: it stops its agents when the app quits.
    Desktop,
    /// The desktop app's hub, run by `workspacer service`: it outlives the app.
    Service,
}

#[derive(Debug, Clone)]
pub(super) struct Target {
    /// The bus address, `ws(s)://host:port/bus`.
    pub url: String,
    pub token: String,
    pub kind: Kind,
    /// The session this command runs in: whom a launch or a message is from.
    pub session: Option<String>,
}
impl Target {
    /// Whether the hub is on this machine, so a local path means the same
    /// directory there.
    pub fn local(&self) -> bool {
        self.kind != Kind::Named || loopback(&self.url)
    }
    pub async fn connect(&self) -> Result<Client> {
        match Client::connect_hub(&self.url, &self.token, "the hub", false).await {
            Ok((client, _)) => Ok(client),
            Err(error) => Err(stop(
                exit::NO_HUB,
                format!("cannot use the hub at {}: {error:#}", self.url),
            )),
        }
    }
}
pub(super) fn loopback(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|url| match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(name)) => name == "localhost",
        None => false,
    })
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Answer {
    Ready,
    /// Something answers there, but not to this credential.
    Refused,
    Down(String),
}
/// The web address of the hub whose bus is at `bus`, with no slash at its end.
pub(super) fn web(bus: &str) -> Option<String> {
    let mut url = url::Url::parse(bus).ok()?;
    let scheme = if url.scheme() == "wss" {
        "https"
    } else {
        "http"
    };
    // Both special schemes, so the change is always allowed.
    let _ = url.set_scheme(scheme);
    let path = url.path().trim_end_matches("/bus").to_owned();
    url.set_path(path.trim_end_matches('/'));
    Some(url.to_string().trim_end_matches('/').to_owned())
}
/// Ask a hub's `/health`, which counts its methods only for a credential it
/// accepts.
pub(super) async fn probe(bus: &str, token: &str) -> Answer {
    let Some(web) = web(bus) else {
        return Answer::Down("not a valid address".into());
    };
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5));
    if loopback(bus) {
        builder = builder.no_proxy();
    }
    let answer = async {
        let response = builder
            .build()?
            .get(format!("{web}/health"))
            .bearer_auth(token)
            .send()
            .await?;
        let status = response.status();
        anyhow::Ok((status, response.json::<Value>().await.unwrap_or_default()))
    };
    match answer.await {
        Ok((status, health)) if status.is_success() && health["status"] == "ok" => {
            if health["methods"].is_u64() {
                Answer::Ready
            } else {
                Answer::Refused
            }
        }
        Ok((reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN, _)) => {
            Answer::Refused
        }
        Ok((status, _)) => Answer::Down(format!("it does not answer like a hub (HTTP {status})")),
        Err(_) => Answer::Down("nothing answers there".into()),
    }
}

fn variable(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}
/// Whether this command was started in a session, whatever installation it is
/// told to use.
pub(super) fn in_session() -> bool {
    variable(SESSION_ID_ENV).is_some()
}
/// The session this command was started in. Naming another installation with
/// `--config-dir` steps out of it.
pub(super) fn current_session(args: &CommandLine) -> Option<String> {
    variable(SESSION_ID_ENV).filter(|_| args.config_dir.is_none())
}
/// `--token`, else `HUB_TOKEN`: a credential the caller chose for this call.
fn chosen_token(args: &CommandLine) -> Option<String> {
    args.token
        .clone()
        .filter(|token| !token.is_empty())
        .or_else(|| variable("HUB_TOKEN"))
}
/// The credential of session `id`, from the store its hub recorded it in.
fn session_token(id: &str) -> Option<String> {
    let label = format!("session:{id}");
    auth::load(&PathBuf::from(variable(ACCESS_FILE_ENV)?))
        .ok()?
        .into_iter()
        .rev()
        .find(|record| record.label == label && !record.expired(chrono::Utc::now()))
        .map(|record| record.token)
        .filter(|token| !token.is_empty())
}
/// The bus address the command line names, if it names one.
pub(super) fn named(args: &CommandLine) -> Result<Option<String>> {
    if let Some(hub) = &args.hub {
        return crate::federation::config::normalize_url(hub)
            .map(Some)
            .map_err(|error| stop(exit::USAGE, format!("--hub: {error:#}")));
    }
    let host = !args.host.is_empty() && args.host != DEFAULT_HOST;
    Ok((host || args.hub_port != DEFAULT_PORT)
        .then(|| format!("ws://{}/bus", args.authority(args.hub_port))))
}

/// The desktop app's data folder, by its current name.
pub(super) fn desktop_folder() -> Option<PathBuf> {
    let base = directories::BaseDirs::new()?;
    let folder = base.data_local_dir().join(DESKTOP_FOLDERS[0]);
    // As the app names it.
    Some(folder.canonicalize().unwrap_or(folder))
}
/// The desktop app's config folder, when the app has run on this machine.
pub(super) fn desktop_config() -> Option<PathBuf> {
    let base = directories::BaseDirs::new()?;
    DESKTOP_FOLDERS
        .iter()
        .map(|folder| base.data_local_dir().join(folder).join("config"))
        .find(|config| config.join("remote-token").is_file())
}
/// Where the open app's hub listens, which may be a stand-in for its own
/// `hub-port`. Believed only while the app's window port answers: a stand-in
/// is soon somebody else's, who must not be sent the credential.
fn running_port(config: &Path) -> Option<u16> {
    let port = |file: PathBuf, key: &str| {
        let record: serde_json::Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
        u16::try_from(record[key].as_u64()?).ok()
    };
    let window = port(config.parent()?.join("instance.json"), "port")?;
    std::net::TcpStream::connect_timeout(
        &(std::net::Ipv4Addr::LOCALHOST, window).into(),
        std::time::Duration::from_millis(500),
    )
    .ok()?;
    port(config.join("running-ports.json"), "hub")
}
/// The running desktop app's hub: the port and credential it recorded, if
/// they still answer.
pub(super) async fn desktop() -> Option<Target> {
    let config = desktop_config()?;
    let read = |name: &str| std::fs::read_to_string(config.join(name)).ok();
    let token = read("remote-token")?.trim().to_owned();
    let (url, kind) = match super::background::Recorded::read(&config) {
        Some(service) => (service.bus_url, Kind::Service),
        None => {
            let port = running_port(&config).or_else(|| read("hub-port")?.trim().parse().ok())?;
            (format!("ws://{DEFAULT_HOST}:{port}/bus"), Kind::Desktop)
        }
    };
    (probe(&url, &token).await == Answer::Ready).then_some(Target {
        url,
        token,
        kind,
        session: None,
    })
}
fn machine_url(args: &CommandLine) -> Result<String> {
    Ok(super::background::Recorded::read(&args.directory()?)
        .map(|hub| hub.bus_url)
        .unwrap_or_else(|| format!("ws://{DEFAULT_HOST}:{DEFAULT_PORT}/bus")))
}
/// `serve` on this machine: the background hub's recorded address, else the
/// standard port. `Err` holds why there is none.
pub(super) async fn machine(args: &CommandLine) -> Result<std::result::Result<Target, Answer>> {
    let url = machine_url(args)?;
    let token = args.credential()?;
    Ok(match probe(&url, &token).await {
        Answer::Ready => Ok(Target {
            url,
            token,
            kind: Kind::Machine,
            session: None,
        }),
        other => Err(other),
    })
}

/// The hub to use, or `None` when there is none on this machine and the
/// caller may start one.
pub(super) async fn find(args: &CommandLine) -> Result<Option<Target>> {
    let session = current_session(args);
    let named = named(args)?;
    // Inside a session the command acts as that session. The owner's
    // credential on this disk is not the agent's to use.
    let token = |session: &Option<String>| -> Result<String> {
        if let Some(token) = chosen_token(args) {
            return Ok(token);
        }
        match session {
            Some(id) => session_token(id).ok_or_else(|| {
                stop(
                    exit::NO_HUB,
                    "this agent's session has no credential for the hub that runs it; pass --token to use another",
                )
            }),
            None => args.credential(),
        }
    };
    let (url, kind) = match (named, &session) {
        (Some(url), _) => (url, Kind::Named),
        (None, Some(_)) => match variable(HUB_URL_ENV) {
            Some(url) => (url, Kind::Session),
            None => {
                return Err(stop(
                    exit::NO_HUB,
                    "this agent's session does not say which hub runs it; pass --hub",
                ));
            }
        },
        (None, None) => {
            let refused = match machine(args).await? {
                Ok(target) => return Ok(Some(target)),
                Err(answer) => answer == Answer::Refused,
            };
            // `--config-dir` names one installation: do not look past it.
            if args.config_dir.is_none()
                && let Some(desktop) = desktop().await
            {
                if let Some(gone) = super::background::Recorded::last(&args.directory()?) {
                    // Its agents are not the app's: an answer from the app
                    // must not read as one about them.
                    eprintln!(
                        "The background hub at {} is not answering, so this used the desktop app's hub, which has other agents. Start it again with `workspacer serve --detach`, or forget it with `workspacer shutdown`",
                        gone.bus_url
                    );
                }
                return Ok(Some(desktop));
            }
            if refused {
                return Err(stop(
                    exit::NO_HUB,
                    format!(
                        "a hub is running on this machine but refused the credential in {}; pass --token",
                        args.directory()?.display()
                    ),
                ));
            }
            return Ok(None);
        }
    };
    let token = token(&session)?;
    match probe(&url, &token).await {
        Answer::Ready => Ok(Some(Target {
            url,
            token,
            kind,
            session,
        })),
        Answer::Refused if token.is_empty() => Err(stop(
            exit::NO_HUB,
            format!("the hub at {url} needs a credential; pass --token or set HUB_TOKEN"),
        )),
        Answer::Refused => Err(stop(
            exit::NO_HUB,
            format!(
                "the hub at {url} refused the credential; pass its own with --token or HUB_TOKEN"
            ),
        )),
        Answer::Down(why) => Err(stop(exit::NO_HUB, format!("no hub at {url}: {why}"))),
    }
}
/// Where [`find`] looks, for a command that reports on a hub that may be down
/// or refuse the credential.
pub(super) async fn whereabouts(args: &CommandLine) -> Result<Target> {
    if let Ok(Some(target)) = find(args).await {
        return Ok(target);
    }
    let session = current_session(args);
    let (url, kind) = match (named(args)?, &session) {
        (Some(url), _) => (url, Kind::Named),
        (None, Some(_)) => (variable(HUB_URL_ENV).unwrap_or_default(), Kind::Session),
        (None, None) => (machine_url(args)?, Kind::Machine),
    };
    let token = match &session {
        Some(id) => chosen_token(args).or_else(|| session_token(id)),
        None => args.credential().ok(),
    };
    Ok(Target {
        url,
        token: token.unwrap_or_default(),
        kind,
        session,
    })
}
/// [`find`], for a command that needs a hub already running.
pub(super) async fn require(args: &CommandLine) -> Result<Target> {
    find(args).await?.ok_or_else(|| {
        stop(
            exit::NO_HUB,
            "no hub is running on this machine. Start one with `workspacer serve --detach`, or start an agent with `workspacer run`",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> CommandLine {
        CommandLine::try_parse_compatible_from([&["workspacer"], list].concat()).unwrap()
    }
    #[test]
    fn only_a_hub_named_on_the_command_line_counts_as_named() {
        assert_eq!(named(&args(&["ps"])).unwrap(), None);
        assert_eq!(
            named(&args(&["--hub-port", "9000", "ps"]))
                .unwrap()
                .unwrap(),
            "ws://127.0.0.1:9000/bus"
        );
        assert_eq!(
            named(&args(&["ps", "--host", "10.0.0.5"]))
                .unwrap()
                .unwrap(),
            "ws://10.0.0.5:7895/bus"
        );
        assert_eq!(
            named(&args(&["--hub", "https://box.example.ts.net", "ps"]))
                .unwrap()
                .unwrap(),
            "wss://box.example.ts.net/bus"
        );
        assert_eq!(
            named(&args(&["--hub", "ws://10.0.0.5:7895", "ps"]))
                .unwrap()
                .unwrap(),
            "ws://10.0.0.5:7895/bus"
        );
        let refused = named(&args(&["--hub", "box:7895", "ps"])).unwrap_err();
        assert_eq!(refused.downcast_ref::<Stop>().unwrap().code, exit::USAGE);
    }
    #[test]
    fn a_path_means_the_same_directory_only_on_this_machine() {
        let target = |url: &str| Target {
            url: url.into(),
            token: String::new(),
            kind: Kind::Named,
            session: None,
        };
        assert!(target("ws://127.0.0.1:9000/bus").local());
        assert!(target("ws://[::1]:9000/bus").local());
        assert!(!target("wss://box.example.ts.net/bus").local());
    }
    #[tokio::test]
    async fn a_probe_tells_a_wrong_credential_from_nothing_there() {
        let mut options = crate::Options::default();
        options.token = "owner".into();
        options.listen = Some("127.0.0.1:0".parse().unwrap());
        let hub = crate::Hub::start(options).unwrap();
        let address = hub.ready().await.unwrap().unwrap();
        let url = format!("ws://{address}/bus");
        assert_eq!(web(&url).unwrap(), format!("http://{address}"));
        assert_eq!(web("wss://box/hub/bus").unwrap(), "https://box/hub");
        assert_eq!(probe(&url, "owner").await, Answer::Ready);
        assert_eq!(probe(&url, "someone else").await, Answer::Refused);
        hub.shutdown().unwrap();
        assert!(matches!(probe(&url, "owner").await, Answer::Down(_)));
    }
}
