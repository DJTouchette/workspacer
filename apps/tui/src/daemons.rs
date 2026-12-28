//! Optional owned Rust backend bootstrap. Bus mode starts `workspacer-rust`
//! when a loopback stack is missing; direct mode can start standalone
//! claudemon. Existing and remote services remain externally owned.

use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const CLAUDEMON_API_PORT: u16 = 7891;
const CLAUDEMON_HOOK_PORT: u16 = 7890;

/// Guard over the daemon this process started. Dropping it stops claudemon, so
/// a daemon we launched doesn't outlive the TUI. A pre-existing one isn't here.
pub struct Daemons {
    children: Vec<(&'static str, Child)>,
    rust_backend: Option<Child>,
    #[cfg(test)]
    exit_receipt: Option<std::sync::mpsc::Sender<std::io::Result<std::process::ExitStatus>>>,
}

impl Daemons {
    fn none() -> Self {
        Daemons {
            children: Vec::new(),
            rust_backend: None,
            #[cfg(test)]
            exit_receipt: None,
        }
    }
}

impl Drop for Daemons {
    fn drop(&mut self) {
        if let Some(mut backend) = self.rust_backend.take() {
            drop(backend.stdin.take());
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while matches!(backend.try_wait(), Ok(None)) && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            if matches!(backend.try_wait(), Ok(None)) {
                let _ = backend.kill();
            }
            let _status = backend.wait();
            #[cfg(test)]
            if let Some(receipt) = self.exit_receipt.take() {
                let _ = receipt.send(_status);
            }
        }
        for (name, child) in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
            eprintln!("[wks-tui] stopped {name}");
        }
    }
}

const HUB_BUS_PORT: u16 = 7895;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bootstrap {
    None,
    Direct,
    Rust,
}
fn bootstrap(bus_url: Option<&str>, enabled: bool) -> Bootstrap {
    match bus_url {
        _ if !enabled => Bootstrap::None,
        None => Bootstrap::Direct,
        Some(url) if is_loopback(url) => Bootstrap::Rust,
        Some(_) => Bootstrap::None,
    }
}
/// Only the returned guard owns new children. `enabled` is false for a hub
/// whose address was given: that one is somebody's to run, and an engine
/// started beside it would show none of its agents.
pub fn ensure(claudemon_url: &str, bus_url: Option<&str>, enabled: bool) -> Daemons {
    let mut daemons = Daemons::none();
    match bootstrap(bus_url, enabled) {
        Bootstrap::None => return daemons,
        Bootstrap::Rust => {
            let bus_url = bus_url.unwrap();
            ensure_rust_backend(&mut daemons, bus_url, claudemon_url);
            // Its engine is its own, on whichever port.
            if port_open(parse_bus_addr(bus_url).1) {
                return daemons;
            }
        }
        Bootstrap::Direct => (),
    }
    // This also supports the established direct fallback if the shared backend
    // could not start. It never launches the retired Go hub or brain.
    ensure_claudemon(&mut daemons, claudemon_url);
    daemons
}

/// A hub address as the bus is dialled: `http` and `https` are its web pages'
/// spelling of `ws` and `wss`, and one without a path means `/bus`.
pub fn bus_url(address: &str) -> String {
    let address = address.trim();
    let (scheme, rest) = address.split_once("://").unwrap_or(("ws", address));
    let scheme = match scheme {
        "http" => "ws",
        "https" => "wss",
        other => other,
    };
    let rest = rest.trim_end_matches('/');
    let path = if rest.contains('/') { "" } else { "/bus" };
    format!("{scheme}://{rest}{path}")
}

/// The backend a package put in `directory`: the app's packages carry it as
/// the `workspacer` command alone. Elsewhere that name proves nothing.
fn backend_beside(directory: &Path) -> Option<PathBuf> {
    ["workspacer-rust", "workspacer"]
        .map(|name| directory.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)))
        .into_iter()
        .find(|path| path.is_file())
}
fn rust_backend_bin() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("WKS_RUST_BACKEND_BIN") {
        return Some(path.into());
    }
    let name = if cfg!(windows) {
        "workspacer-rust.exe"
    } else {
        "workspacer-rust"
    };
    std::env::current_exe()
        .ok()
        // Beside this program, not beside a link to it.
        .map(|exe| exe.canonicalize().unwrap_or(exe))
        .and_then(|exe| backend_beside(exe.parent()?))
        .or_else(|| {
            let path = repo_root()
                .join("services/hub-rs/target/release")
                .join(name);
            path.is_file().then_some(path)
        })
        .or_else(|| {
            std::env::split_paths(&std::env::var_os("PATH")?)
                .filter(|dir| !dir.as_os_str().is_empty())
                .map(|dir| dir.join(name))
                .find(|path| path.is_file())
        })
}
fn ensure_rust_backend(daemons: &mut Daemons, bus_url: &str, claudemon_url: &str) {
    let (address, port) = parse_bus_addr(bus_url);
    if port_open(port) || !is_loopback(claudemon_url) {
        return;
    }
    if port_open(CLAUDEMON_API_PORT) {
        eprintln!(
            "[wks-tui] claudemon is already owned by another process; start the shared Rust hub through that owner. Using direct mode until it is available."
        );
        return;
    }
    let Some(bin) = rust_backend_bin() else {
        eprintln!(
            "[wks-tui] Rust backend not found; run `make build-rust-backend` or set WKS_RUST_BACKEND_BIN"
        );
        return;
    };
    let host = address
        .rsplit_once(':')
        .map(|(host, _)| host.trim_matches(['[', ']']))
        .unwrap_or("127.0.0.1");
    let result = Command::new(&bin)
        .args([
            "--host",
            host,
            "--hub-port",
            &port.to_string(),
            "serve",
            "--quiet",
        ])
        .env("WORKSPACER_PARENT_PID", std::process::id().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match result {
        Ok(child) => {
            daemons.rust_backend = Some(child);
            wait_for_port(port, Duration::from_secs(10));
        }
        Err(error) => eprintln!("[wks-tui] could not start Rust backend: {error}"),
    }
}

fn ensure_claudemon(daemons: &mut Daemons, claudemon_url: &str) {
    // Remote, on a port this does not start one at, or already listening.
    if !is_loopback(claudemon_url)
        || engine_port(claudemon_url) != CLAUDEMON_API_PORT
        || port_open(CLAUDEMON_API_PORT)
    {
        return;
    }
    match claudemon_bin() {
        Some(bin) => match spawn(
            &bin,
            &[
                "serve",
                "--hook-port",
                &CLAUDEMON_HOOK_PORT.to_string(),
                "--api-port",
                &CLAUDEMON_API_PORT.to_string(),
            ],
        ) {
            Ok(child) => {
                eprintln!("[wks-tui] started claudemon ({})", bin.display());
                daemons.children.push(("claudemon", child));
                wait_for_port(CLAUDEMON_API_PORT, Duration::from_secs(5));
            }
            Err(e) => eprintln!("[wks-tui] could not start claudemon: {e}"),
        },
        None => eprintln!(
            "[wks-tui] claudemon not found — build it (cargo build --release in services/claudemon/) \
             or set WKS_CLAUDEMON_BIN. Staying in reconnect until it's reachable."
        ),
    }
}

/// The port of a claudemon address, which is plain HTTP.
fn engine_port(url: &str) -> u16 {
    let authority = url.split("://").nth(1).unwrap_or(url);
    let authority = authority.split('/').next().unwrap_or("");
    let port = authority.rsplit_once(':').map(|(_, port)| port.parse());
    port.and_then(Result::ok).unwrap_or(80)
}

/// True when `url` is a loopback bus we'd manage but it isn't usable — the
/// signal to fall back to claudemon-direct. Two ways to be unusable:
///   * nothing is listening (e.g. the hub binary isn't built), or
///   * something is listening but it rejects our token with 401 (e.g. the
///     desktop owns the hub with a token we don't have / a stale one).
///
/// Without the 401 check a token mismatch would leave the bus client retrying
/// forever with an empty agent list — so we probe auth and fall back instead.
/// A remote bus is the user's responsibility, so it's never reported
/// unreachable here (we respect it and let the client reconnect).
pub fn loopback_bus_unreachable(url: &str, token: Option<&str>) -> bool {
    if !is_loopback(url) {
        return false;
    }
    let (addr, port) = parse_bus_addr(url);
    if !port_open(port) {
        return true; // nothing listening
    }
    bus_auth_rejected(&addr, bus_path(url), token) // listening but 401s our token
}

/// The path component of a `ws://host:port/path` bus URL, defaulting to `/bus`.
fn bus_path(url: &str) -> &str {
    let after = url.split("://").nth(1).unwrap_or(url);
    match after.find('/') {
        Some(i) => &after[i..],
        None => "/bus",
    }
}

/// Probe whether the hub rejects this token with 401. The hub checks the token
/// before the WebSocket upgrade, so a plain HTTP GET (no Upgrade headers) gets a
/// 401 when auth fails and some other status (an upgrade error) when it passes —
/// either way, a non-401 means our token is accepted. Any I/O hiccup is treated
/// as "not rejected" so a flaky probe never spuriously drops us off the bus.
fn bus_auth_rejected(addr: &str, path: &str, token: Option<&str>) -> bool {
    use std::io::{Read, Write};
    let Ok(sock) = addr.parse::<SocketAddr>() else {
        return false;
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&sock, Duration::from_millis(300)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    // The token travels in a header, never the URL (see `bus::dial_request`).
    let authorization = match token {
        Some(t) if !t.is_empty() && !t.contains(['\r', '\n']) => {
            format!("Authorization: Bearer {t}\r\n")
        }
        _ => String::new(),
    };
    let req =
        format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\n{authorization}Connection: close\r\n\r\n");
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = [0u8; 64];
    let n = stream.read(&mut buf).unwrap_or(0);
    // Status line looks like "HTTP/1.1 401 Unauthorized".
    String::from_utf8_lossy(&buf[..n]).contains(" 401")
}

/// Extract `host:port` and the port from a `ws://host:port/path` bus URL,
/// defaulting the port to the hub's default when absent.
fn parse_bus_addr(url: &str) -> (String, u16) {
    let after = url.split("://").nth(1).unwrap_or(url);
    let authority = after.split('/').next().unwrap_or("");
    match authority.rsplit_once(':') {
        Some((host, port)) => {
            let p = port.parse().unwrap_or(HUB_BUS_PORT);
            (format!("{host}:{p}"), p)
        }
        None if !authority.is_empty() => (format!("{authority}:{HUB_BUS_PORT}"), HUB_BUS_PORT),
        None => (format!("127.0.0.1:{HUB_BUS_PORT}"), HUB_BUS_PORT),
    }
}

fn spawn(bin: &Path, args: &[&str]) -> std::io::Result<Child> {
    // Daemon output must not leak into the alternate-screen UI.
    Command::new(bin)
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .stdin(Stdio::null())
        .spawn()
}

/// Is anything accepting connections on this loopback port right now?
fn port_open(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok()
}

/// Block (briefly) until a port comes up, so the first request lands instead of
/// bouncing through reconnect backoff.
fn wait_for_port(port: u16, max: Duration) {
    let step = Duration::from_millis(100);
    let mut waited = Duration::ZERO;
    while waited < max {
        if port_open(port) {
            return;
        }
        std::thread::sleep(step);
        waited += step;
    }
}

/// Only manage a local daemon. A remote URL means someone else owns it.
fn is_loopback(url: &str) -> bool {
    let host = url
        .split("://")
        .nth(1)
        .unwrap_or(url)
        .split(['/', ':'])
        .next()
        .unwrap_or("");
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "")
}

// ── binary resolution ───────────────────────────────────────────────────────
//
// Env override wins; otherwise look in the in-repo build location relative to
// this crate. `CARGO_MANIFEST_DIR` is `<repo>/apps/tui`, so the repo root is two
// levels up — the common case when running via cargo or the in-tree binary.

fn repo_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap_or_else(|| Path::new("."))
}

fn claudemon_bin() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("WKS_CLAUDEMON_BIN") {
        return Some(PathBuf::from(p));
    }
    let name = if cfg!(windows) {
        "claudemon.exe"
    } else {
        "claudemon"
    };
    let target = repo_root()
        .join("services")
        .join("claudemon")
        .join("target");
    for profile in ["release", "debug"] {
        let candidate = target.join(profile).join(name);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_package_may_carry_the_backend_as_the_workspacer_command() {
        let dir = std::env::temp_dir().join(format!("wks-tui-beside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(backend_beside(&dir), None);
        let name = |name: &str| dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(name("workspacer"), "").unwrap();
        assert_eq!(backend_beside(&dir), Some(name("workspacer")));
        std::fs::write(name("workspacer-rust"), "").unwrap();
        assert_eq!(backend_beside(&dir), Some(name("workspacer-rust")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rust_is_the_normal_local_bus_bootstrap_and_explicit_modes_keep_ownership() {
        assert_eq!(
            bootstrap(Some("ws://127.0.0.1:7895/bus"), true),
            Bootstrap::Rust
        );
        assert_eq!(
            bootstrap(Some("ws://localhost:9000/bus"), true),
            Bootstrap::Rust
        );
        assert_eq!(
            bootstrap(Some("wss://remote.example/bus"), true),
            Bootstrap::None
        );
        assert_eq!(bootstrap(None, true), Bootstrap::Direct);
        assert_eq!(
            bootstrap(Some("ws://127.0.0.1:7895/bus"), false),
            Bootstrap::None
        );
        assert_eq!(bootstrap(None, false), Bootstrap::None);
    }
    #[test]
    fn no_engine_is_started_beside_a_hub_or_at_a_port_nobody_asked_for() {
        let hub = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let hub = format!("ws://{}/bus", hub.local_addr().unwrap());
        // The hub's engine answers on some other port than the default.
        let daemons = ensure(super::super::DEFAULT_CLAUDEMON_URL, Some(&hub), true);
        assert!(daemons.children.is_empty() && daemons.rust_backend.is_none());
        let daemons = ensure("http://127.0.0.1:1", None, true);
        assert!(daemons.children.is_empty());
        assert_eq!(engine_port("http://127.0.0.1:7891"), 7891);
        assert_eq!(engine_port("http://localhost/x"), 80);
    }

    #[test]
    fn a_hub_address_may_leave_out_the_path_or_be_the_web_pages() {
        for (given, dialled) in [
            ("ws://den:7995", "ws://den:7995/bus"),
            ("wss://hub.example/", "wss://hub.example/bus"),
            ("https://hub.example", "wss://hub.example/bus"),
            ("http://127.0.0.1:7895/bus", "ws://127.0.0.1:7895/bus"),
            ("wss://hub.example/team/bus", "wss://hub.example/team/bus"),
            ("den:7995", "ws://den:7995/bus"),
        ] {
            assert_eq!(bus_url(given), dialled);
        }
    }

    #[cfg(unix)]
    #[test]
    fn rust_owner_closes_parent_pipe_before_resorting_to_kill() {
        let directory = std::env::temp_dir().join(format!(
            "wks-tui-owner-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&directory).unwrap();
        let marker = directory.join("closed");
        let child = Command::new("sh")
            .args(["-c", "cat >/dev/null; printf closed > \"$1\"", "fixture"])
            .arg(&marker)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut guard = Daemons::none();
        guard.rust_backend = Some(child);
        drop(guard);
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "closed");
        std::fs::remove_file(marker).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }
    #[test]
    fn parse_bus_addr_extracts_host_port() {
        assert_eq!(
            parse_bus_addr("ws://127.0.0.1:7895/bus"),
            ("127.0.0.1:7895".into(), 7895)
        );
        assert_eq!(
            parse_bus_addr("ws://localhost:9000/bus"),
            ("localhost:9000".into(), 9000)
        );
        // No port → hub default.
        assert_eq!(
            parse_bus_addr("ws://127.0.0.1/bus"),
            ("127.0.0.1:7895".into(), 7895)
        );
    }

    #[test]
    fn loopback_detects_local_bus_urls() {
        assert!(is_loopback("ws://127.0.0.1:7895/bus"));
        assert!(is_loopback("ws://localhost:7895/bus"));
        assert!(!is_loopback("ws://example.com:7895/bus"));
    }

    #[test]
    fn unreachable_loopback_bus_triggers_fallback() {
        // Port 1 on loopback isn't listening → fall back to direct.
        assert!(loopback_bus_unreachable("ws://127.0.0.1:1/bus", None));
        // A remote bus is never reported unreachable (respected, not managed).
        assert!(!loopback_bus_unreachable("ws://example.com:1/bus", None));
        // A token doesn't change the closed-port verdict.
        assert!(loopback_bus_unreachable(
            "ws://127.0.0.1:1/bus",
            Some("tok")
        ));
    }

    #[test]
    fn auth_probe_sends_the_token_as_a_header_never_in_the_url() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = vec![0u8; 1024];
            let n = stream.read(&mut request).unwrap();
            stream
                .write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
            String::from_utf8_lossy(&request[..n]).into_owned()
        });
        assert!(bus_auth_rejected(&addr, "/bus", Some("secret-token")));
        let request = server.join().unwrap();
        assert!(request.starts_with("GET /bus HTTP/1.1\r\n"), "{request}");
        assert!(request.contains("\r\nAuthorization: Bearer secret-token\r\n"));
        assert!(!request.contains("token="), "{request}");
    }

    #[test]
    fn bus_path_extracts_path_with_default() {
        assert_eq!(bus_path("ws://127.0.0.1:7895/bus"), "/bus");
        assert_eq!(bus_path("ws://127.0.0.1:7895/custom/path"), "/custom/path");
        assert_eq!(bus_path("ws://127.0.0.1:7895"), "/bus");
    }
}

#[cfg(test)]
#[path = "daemons_backend_smoke.rs"]
mod backend_smoke;
