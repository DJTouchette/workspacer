//! Which token store `workspacer token` works on when nothing names one.
//!
//! A hub reads its own `tokens.json`. The desktop app keeps its under its data
//! folder and `workspacer serve` under the config directory, so a command that
//! always took the second wrote credentials no running hub knew. The store of
//! the hub that is running is used; when that cannot be told, the config
//! directory is, with a warning.
use super::CommandLine;
use serde_json::Value;
use std::{
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

/// The desktop app's data folders under the platform's local data directory
/// (`apps/native/src/shell/data_dir.rs`), the current name first.
const DESKTOP_FOLDERS: [&str; 2] = ["Workspacer Native", "Workspacer Native Rust Preview"];

/// The config directories a hub on this machine may have been started with:
/// the command line's own, then the desktop app's.
pub(super) fn candidates(own: PathBuf) -> Vec<PathBuf> {
    let mut found = vec![own];
    if let Some(base) = directories::BaseDirs::new() {
        found.extend(
            DESKTOP_FOLDERS
                .iter()
                .map(|name| base.data_local_dir().join(name).join("config"))
                .filter(|path| path.is_dir()),
        );
    }
    found
}

/// What answers `/health` at a port of this machine.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Answer {
    /// No hub.
    Nothing,
    /// A hub that does not know the credential.
    Stranger,
    /// A hub that takes it for its owner's.
    Owned,
}
async fn ask(client: &reqwest::Client, address: &str, token: &str) -> Answer {
    let request = client.get(format!("http://{address}/health"));
    let request = if token.is_empty() {
        request
    } else {
        request.bearer_auth(token)
    };
    let Ok(response) = request.send().await else {
        return Answer::Nothing;
    };
    match response.json::<Value>().await {
        Ok(health) if health["methods"].is_u64() => Answer::Owned,
        Ok(health) if health["status"] == "ok" => Answer::Stranger,
        _ => Answer::Nothing,
    }
}

/// The directory, of `candidates` (the command line's own first), whose hub
/// is running. Anything the user should know goes to `err`, never to the
/// command's output.
pub(super) async fn choose(
    args: &CommandLine,
    port: u16,
    candidates: &[PathBuf],
    err: &mut dyn Write,
) -> PathBuf {
    let own = candidates[0].clone();
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(2))
        .build()
    else {
        return own;
    };
    let mut running = Vec::new();
    let mut stranger = None;
    for directory in candidates {
        let token = std::fs::read_to_string(directory.join("remote-token")).unwrap_or_default();
        let mut ports = vec![port];
        // The desktop app writes down the port it listens on.
        if let Some(recorded) = std::fs::read_to_string(directory.join("hub-port"))
            .ok()
            .and_then(|port| port.trim().parse::<u16>().ok())
            .filter(|recorded| *recorded != port)
        {
            ports.insert(0, recorded);
        }
        for port in ports {
            let address = args.authority(port);
            match ask(&client, &address, token.trim()).await {
                Answer::Owned => {
                    running.push(directory.clone());
                    break;
                }
                Answer::Stranger => stranger = Some(address),
                Answer::Nothing => {}
            }
        }
    }
    let show = |path: &Path| path.join("tokens.json").display().to_string();
    let _ = match (running.first(), stranger) {
        (Some(first), _) if *first != own => {
            writeln!(err, "using the running hub's token store: {}", show(first))
        }
        (Some(_), _) if running.len() > 1 => writeln!(
            err,
            "note: another hub is running with its own token store; for that one, add --config-dir \"{}\"",
            running[1].display()
        ),
        (None, Some(address)) => writeln!(
            err,
            "warning: the hub running at {address} does not use {}, so it will not know these tokens; name its config directory with --config-dir",
            show(&own)
        ),
        (None, None) if candidates.len() > 1 => writeln!(
            err,
            "warning: no hub is running, so this used {}; the desktop app keeps its own store: for that one, add --config-dir \"{}\"",
            show(&own),
            candidates[1].display()
        ),
        _ => Ok(()),
    };
    running.into_iter().next().unwrap_or(own)
}

/// The store directory for a `workspacer token` command that names none.
pub(super) async fn locate(args: &CommandLine, err: &mut dyn Write) -> anyhow::Result<PathBuf> {
    let own = args.directory()?;
    let named = args.config_dir.is_some() || args.tokens_file.is_some();
    let mut port = args.hub_port;
    let mut here = args
        .authority(port)
        .parse::<std::net::SocketAddr>()
        .is_ok_and(|address| address.ip().is_loopback());
    if args.hub.is_some()
        && let Some(url) = super::target::named(args)?
    {
        // A hub reads its credentials from its own disk.
        anyhow::ensure!(
            named || super::target::loopback(&url),
            "the hub at {url} keeps its credentials on its own machine: run `workspacer token` there"
        );
        here = true;
        port = url::Url::parse(&url)?
            .port_or_known_default()
            .unwrap_or(port);
    }
    if named || !here {
        return Ok(own);
    }
    Ok(choose(args, port, &candidates(own), err).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    async fn hub(directory: &Path) -> (crate::Hub, u16) {
        std::fs::create_dir_all(directory).unwrap();
        std::fs::write(directory.join("remote-token"), "owner-token\n").unwrap();
        let mut options = crate::Options::default();
        options.listen = Some("127.0.0.1:0".parse().unwrap());
        options.token = "owner-token".into();
        let hub = crate::Hub::start(options).unwrap();
        let port = hub.ready().await.unwrap().unwrap().port();
        (hub, port)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_running_hubs_store_is_used_or_the_user_is_warned() {
        let root = tempfile::tempdir().unwrap();
        let (own, desktop) = (root.path().join("own"), root.path().join("desktop"));
        std::fs::create_dir_all(&own).unwrap();
        let (running, port) = hub(&desktop).await;
        let both = [own.clone(), desktop.clone()];
        let say = async |port: u16, candidates: &[PathBuf]| {
            let args = CommandLine::parse_from([
                "workspacer",
                "--hub-port",
                &port.to_string(),
                "token",
                "list",
            ]);
            let mut err = Vec::new();
            let chosen = choose(&args, port, candidates, &mut err).await;
            (chosen, String::from_utf8(err).unwrap())
        };
        // The desktop's hub, found by the port the app wrote down.
        std::fs::write(desktop.join("hub-port"), format!("{port}\n")).unwrap();
        let (chosen, said) = say(1, &both).await;
        assert_eq!(chosen, desktop);
        assert!(
            said.starts_with("using the running hub's token store"),
            "{said}"
        );
        // Its own hub: nothing to say.
        let (chosen, said) = say(port, std::slice::from_ref(&desktop)).await;
        assert_eq!((chosen, said.as_str()), (desktop.clone(), ""));
        // A hub that runs from somewhere else.
        let (chosen, said) = say(port, std::slice::from_ref(&own)).await;
        assert_eq!(chosen, own);
        assert!(said.contains("will not know these tokens"), "{said}");
        assert!(!said.contains("owner-token"), "{said}");
        tokio::task::spawn_blocking(move || running.shutdown())
            .await
            .unwrap()
            .unwrap();
        // None is running, and there are two stores to mean.
        let (chosen, said) = say(1, &both).await;
        assert_eq!(chosen, own);
        assert!(said.contains("no hub is running"), "{said}");
        assert_eq!(say(1, std::slice::from_ref(&own)).await.1, "");
    }
}
