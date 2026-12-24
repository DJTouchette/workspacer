//! The desktop app running on this machine: where its hub and engine listen
//! and the token they take. It keeps them in its own data folder, not in
//! `~/.config/workspacer` (that is `workspacer serve`'s), so a TUI that looked
//! only there was refused by the app's hub or started a second backend.
//!
//! The files are the native app's (`apps/native/src/shell/instance.rs`,
//! `apps/native/src/shell/data_dir.rs`).

use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The app's data folder, and what preview builds called it.
const DATA_FOLDERS: [&str; 2] = ["Workspacer Native", "Workspacer Native Rust Preview"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningApp {
    pub bus_url: String,
    pub claudemon_url: String,
    pub token: Option<String>,
}

pub fn find() -> Option<RunningApp> {
    let base = directories::BaseDirs::new()?;
    DATA_FOLDERS
        .iter()
        .find_map(|folder| find_in(&base.data_local_dir().join(folder)))
}

/// The app running from `directory`. Its window port and its hub must both
/// answer: a crashed run's files never send its token to whatever took the
/// hub port since.
fn find_in(directory: &Path) -> Option<RunningApp> {
    let config = directory.join("config");
    let window = port(directory.join("instance.json"), "port")?;
    let ports = config.join("running-ports.json");
    let (hub, engine) = (port(ports.clone(), "hub")?, port(ports, "engineApi")?);
    if ![window, hub].into_iter().all(answers) {
        return None;
    }
    Some(RunningApp {
        bus_url: format!("ws://127.0.0.1:{hub}/bus"),
        claudemon_url: format!("http://127.0.0.1:{engine}"),
        token: std::fs::read_to_string(config.join("remote-token"))
            .ok()
            .map(|token| token.trim().to_string())
            .filter(|token| !token.is_empty()),
    })
}

fn port(path: PathBuf, key: &str) -> Option<u16> {
    let record: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    u16::try_from(record[key].as_u64()?).ok()
}

fn answers(port: u16) -> bool {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    TcpStream::connect_timeout(&address, Duration::from_millis(500)).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn finds_the_app_by_its_own_files_only_while_it_runs() {
        let dir = std::env::temp_dir().join(format!("wks-tui-running-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("config")).unwrap();
        assert_eq!(find_in(&dir), None);
        let listen = || TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let (window, hub) = (listen(), listen());
        let (window_port, hub_port) = (
            window.local_addr().unwrap().port(),
            hub.local_addr().unwrap().port(),
        );
        std::fs::write(
            dir.join("instance.json"),
            format!(r#"{{"port":{window_port},"token":"w"}}"#),
        )
        .unwrap();
        std::fs::write(
            dir.join("config/running-ports.json"),
            format!(r#"{{"hub":{hub_port},"engineApi":4321}}"#),
        )
        .unwrap();
        std::fs::write(dir.join("config/remote-token"), "secret\n").unwrap();
        assert_eq!(
            find_in(&dir),
            Some(RunningApp {
                bus_url: format!("ws://127.0.0.1:{hub_port}/bus"),
                claudemon_url: "http://127.0.0.1:4321".into(),
                token: Some("secret".into()),
            })
        );
        drop(window);
        assert_eq!(find_in(&dir), None, "the app is gone; its files are not");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
