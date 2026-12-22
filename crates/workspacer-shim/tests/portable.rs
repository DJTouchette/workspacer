//! End-to-end checks of the real `wks-shim` binary that run on every
//! platform (Windows included), against the `test_agent` example.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use workspacer_shim::{decode_bytes, encode_bytes, to_line, FromShim, ShimInfo, Stream, ToShim};

#[cfg(unix)]
type Conn = std::os::unix::net::UnixStream;
#[cfg(windows)]
type Conn = std::net::TcpStream;

/// `cargo test` builds examples into the artifact directory, beside the
/// `wks-shim` binary (not beside this test, whose place varies by cargo
/// version).
fn agent() -> PathBuf {
    let artifacts = Path::new(env!("CARGO_BIN_EXE_wks-shim")).parent().unwrap();
    let path = artifacts
        .join("examples")
        .join(format!("test_agent{}", std::env::consts::EXE_SUFFIX));
    static BUILT: std::sync::Once = std::sync::Once::new();
    // A full `cargo test` builds it; `--test portable` alone does not.
    BUILT.call_once(|| {
        if !path.is_file() {
            let status = Command::new(env!("CARGO"))
                .args(["build", "--example", "test_agent", "--manifest-path"])
                .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
                .arg("--target-dir")
                .arg(artifacts.parent().unwrap())
                .status()
                .unwrap();
            assert!(status.success());
        }
    });
    assert!(path.is_file(), "no test agent at {}", path.display());
    path
}

struct Started {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    info: ShimInfo,
}

fn start(orphan_secs: u64, flags: &[&str]) -> Started {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    let socket = tmp.path().join("run").join("a.sock");
    let output = Command::new(env!("CARGO_BIN_EXE_wks-shim"))
        .arg("run")
        .arg("--dir")
        .arg(&dir)
        .arg("--socket")
        .arg(&socket)
        .arg("--orphan-secs")
        .arg(orphan_secs.to_string())
        .args(flags)
        .arg("--")
        .arg(agent())
        .arg("echo")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let ready = String::from_utf8(output.stdout).unwrap();
    assert!(ready.starts_with("ready "), "{ready}");
    let info: ShimInfo =
        serde_json::from_slice(&std::fs::read(dir.join(workspacer_shim::SHIM_FILE)).unwrap())
            .unwrap();
    assert_eq!(info.token.is_some(), cfg!(windows));
    Started {
        _tmp: tmp,
        dir,
        info,
    }
}

fn open(info: &ShimInfo) -> Conn {
    #[cfg(unix)]
    let stream = Conn::connect(&info.socket).unwrap();
    #[cfg(windows)]
    let stream = Conn::connect(info.socket.to_str().unwrap()).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    stream
}

struct Client {
    stream: Conn,
    lines: BufReader<Conn>,
    /// Stdout seen (replayed or live) and not yet matched.
    pending: String,
}

impl Client {
    fn connect(info: &ShimInfo, from: u64) -> Self {
        Self::connect_with(info, from, info.token.clone())
    }

    fn connect_with(info: &ShimInfo, from: u64, token: Option<String>) -> Self {
        let stream = open(info);
        let lines = BufReader::new(stream.try_clone().unwrap());
        let mut client = Self {
            stream,
            lines,
            pending: String::new(),
        };
        client.send(&ToShim::Hello {
            proto: workspacer_shim::PROTOCOL,
            from,
            token,
        });
        client
    }

    fn send(&mut self, message: &ToShim) {
        self.stream.write_all(&to_line(message)).unwrap();
    }

    fn next(&mut self) -> Option<FromShim> {
        let mut line = String::new();
        match self.lines.read_line(&mut line) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(serde_json::from_str(&line).unwrap()),
        }
    }

    fn replay(&mut self) -> Vec<(Stream, Vec<u8>)> {
        assert!(matches!(self.next(), Some(FromShim::Welcome { .. })));
        let mut records = Vec::new();
        loop {
            match self.next().expect("replay ended early") {
                FromShim::Out { s, d, .. } => {
                    let data = decode_bytes(&d).unwrap();
                    if s == Stream::Stdout {
                        self.pending.push_str(&String::from_utf8_lossy(&data));
                    }
                    records.push((s, data));
                }
                FromShim::Live { .. } => return records,
                other => panic!("unexpected {other:?} during replay"),
            }
        }
    }

    /// The first whole stdout line containing `want`; what follows it stays
    /// pending.
    fn read_line_with(&mut self, want: &str) -> String {
        let mut start = 0;
        loop {
            while let Some(end) = self.pending[start..].find('\n').map(|at| start + at) {
                let line = &self.pending[start..end];
                if line.contains(want) {
                    let line = line.trim_end_matches('\r').to_string();
                    self.pending.drain(..=end);
                    return line;
                }
                start = end + 1;
            }
            match self
                .next()
                .unwrap_or_else(|| panic!("closed before {want:?}; saw {:?}", self.pending))
            {
                FromShim::Out {
                    s: Stream::Stdout,
                    d,
                    ..
                } => self
                    .pending
                    .push_str(&String::from_utf8_lossy(&decode_bytes(&d).unwrap())),
                FromShim::Out { .. } => {}
                other => panic!(
                    "unexpected {other:?} before {want:?}; saw {:?}",
                    self.pending
                ),
            }
        }
    }

    fn input(&mut self, text: &str) {
        self.send(&ToShim::In {
            d: encode_bytes(text.as_bytes()),
        });
    }

    fn exit(&mut self) -> (Option<i32>, Option<i32>) {
        loop {
            match self.next().expect("closed before the exit report") {
                FromShim::Exited { code, signal } => return (code, signal),
                FromShim::Out { .. } => {}
                other => panic!("unexpected {other:?}"),
            }
        }
    }
}

fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    done()
}

#[cfg(unix)]
fn alive(pid: u32) -> bool {
    // A zombie still answers kill(0); the shim reaps its own agent, and an
    // orphaned grandchild is reaped by init, so this settles quickly.
    let status = std::fs::read_to_string(format!("/proc/{pid}/stat"));
    match status {
        Ok(stat) => stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.trim_start().chars().next())
            .is_some_and(|state| state != 'Z' && state != 'X'),
        Err(_) if cfg!(target_os = "linux") => false,
        Err(_) => unsafe { libc::kill(pid as i32, 0) == 0 },
    }
}

#[cfg(windows)]
fn alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(handle, &mut code) != 0;
        CloseHandle(handle);
        ok && code == STILL_ACTIVE as u32
    }
}

#[test]
fn an_agent_is_driven_replayed_and_stopped() {
    let shim = start(600, &[]);
    let mut first = Client::connect(&shim.info, 0);
    first.replay();
    first.read_line_with("agent ready (tty: false)");
    first.input("hello\n");
    first.read_line_with("echo: hello");
    drop(first);

    // A later engine sees both directions again.
    let mut second = Client::connect(&shim.info, 0);
    let replay = second.replay();
    let text = |stream| {
        replay
            .iter()
            .filter(|(s, _)| *s == stream)
            .map(|(_, d)| String::from_utf8_lossy(d).into_owned())
            .collect::<String>()
    };
    assert!(text(Stream::Stdout).contains("echo: hello"));
    assert_eq!(text(Stream::Stdin), "hello\n");
    second.input("again\n");
    second.read_line_with("echo: again");

    second.send(&ToShim::Stop { grace_ms: 2000 });
    second.exit();
    assert!(wait_until(Duration::from_secs(10), || !shim.dir.exists()));
    // The shim removes its folder just before it exits, and on macOS an
    // exited process still answers kill(0) until it is reaped: wait for it.
    assert!(wait_until(Duration::from_secs(10), || !alive(
        shim.info.shim_pid
    )));
}

#[test]
fn an_exit_code_reaches_the_engine() {
    let shim = start(600, &[]);
    let mut client = Client::connect(&shim.info, 0);
    client.replay();
    client.read_line_with("agent ready");
    client.input("exit 7\n");
    assert_eq!(client.exit().0, Some(7));
    client.send(&ToShim::Stop { grace_ms: 0 });
    assert!(wait_until(Duration::from_secs(10), || !shim.dir.exists()));
}

#[test]
fn stop_takes_everything_the_agent_started() {
    let shim = start(600, &[]);
    let mut client = Client::connect(&shim.info, 0);
    client.replay();
    client.read_line_with("agent ready");
    client.input("spawn\n");
    let line = client.read_line_with("child ");
    let child: u32 = line
        .split_once("child ")
        .and_then(|(_, pid)| pid.trim().parse().ok())
        .unwrap_or_else(|| panic!("no child pid in {line:?}"));
    assert!(alive(child));
    client.send(&ToShim::Stop { grace_ms: 500 });
    client.exit();
    assert!(wait_until(Duration::from_secs(10), || !alive(child)));
    assert!(wait_until(Duration::from_secs(10), || !shim.dir.exists()));
}

#[test]
fn a_wrong_token_is_refused() {
    let shim = start(600, &[]);
    let mut intruder = Client::connect_with(&shim.info, 0, Some("not-the-token".into()));
    assert!(matches!(intruder.next(), Some(FromShim::Error { .. })));
    let mut client = Client::connect(&shim.info, 0);
    client.replay();
    client.send(&ToShim::Stop { grace_ms: 0 });
    client.exit();
}

#[test]
fn an_orphaned_shim_stops_its_agent_and_cleans_up() {
    let shim = start(1, &[]);
    assert!(wait_until(Duration::from_secs(20), || !shim.dir.exists()));
    assert!(wait_until(Duration::from_secs(5), || !alive(
        shim.info.child_pid
    )));
}

#[test]
fn a_terminal_agent_runs_on_a_terminal() {
    let shim = start(600, &["--pty", "100x30"]);
    let mut client = Client::connect(&shim.info, 0);
    client.replay();
    client.read_line_with("agent ready (tty: true)");
    client.send(&ToShim::Resize {
        cols: 120,
        rows: 40,
    });
    client.input("hello\r");
    client.read_line_with("echo: hello");
    client.send(&ToShim::Stop { grace_ms: 500 });
    client.exit();
    assert!(wait_until(Duration::from_secs(10), || !shim.dir.exists()));
}

/// A terminal's journal is cut back as it grows, and the shim still serves
/// it. (Windows replaces no file that is open: this is where that shows.)
#[test]
fn a_terminal_journal_is_trimmed() {
    let shim = start(600, &["--pty", "100x30"]);
    let mut client = Client::connect(&shim.info, 0);
    client.replay();
    client.read_line_with("agent ready");
    let mut trimmed = false;
    for round in 0..8 {
        client.input("flood 40000\r");
        client.input(&format!("round {round}\r"));
        client.read_line_with(&format!("echo: round {round}"));
        drop(client);
        client = Client::connect(&shim.info, 0);
        assert!(matches!(client.next(), Some(FromShim::Welcome { .. })));
        let first = client.next();
        while !matches!(client.next(), Some(FromShim::Live { .. })) {}
        if matches!(first, Some(FromShim::Out { at, .. }) if at > 0) {
            trimmed = true;
            break;
        }
    }
    let log = std::fs::read_to_string(shim.dir.join(workspacer_shim::LOG_FILE));
    assert!(trimmed, "{log:?}");
    let journal = shim.dir.join(workspacer_shim::JOURNAL_FILE);
    assert!(std::fs::metadata(journal).unwrap().len() < 16 << 20);
    client.input("still here\r");
    client.read_line_with("echo: still here");
    client.send(&ToShim::Stop { grace_ms: 500 });
    client.exit();
    assert!(wait_until(Duration::from_secs(10), || !shim.dir.exists()));
}
