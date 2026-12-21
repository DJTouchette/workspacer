//! End-to-end checks of the real `wks-shim` binary against shell agents.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use workspacer_shim::{decode_bytes, encode_bytes, to_line, FromShim, ShimInfo, Stream, ToShim};

struct Started {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    socket: PathBuf,
    shim_pid: i32,
    child_pid: i32,
}

fn start(orphan_secs: u64, agent: &[&str]) -> Started {
    start_with(orphan_secs, &[], agent)
}

fn start_with(orphan_secs: u64, flags: &[&str], agent: &[&str]) -> Started {
    start_env(orphan_secs, flags, &[], agent)
}

fn start_env(orphan_secs: u64, flags: &[&str], env: &[(&str, &str)], agent: &[&str]) -> Started {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("state");
    let socket = tmp.path().join("run").join("a.sock");
    let output = Command::new(env!("CARGO_BIN_EXE_wks-shim"))
        .envs(env.iter().copied())
        .arg("run")
        .arg("--dir")
        .arg(&dir)
        .arg("--socket")
        .arg(&socket)
        .arg("--orphan-secs")
        .arg(orphan_secs.to_string())
        .args(flags)
        .arg("--")
        .args(agent)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let ready = String::from_utf8(output.stdout).unwrap();
    let mut words = ready.split_whitespace();
    assert_eq!(words.next(), Some("ready"));
    let shim_pid = words.next().unwrap().parse().unwrap();
    let child_pid = words.next().unwrap().parse().unwrap();
    let info: ShimInfo =
        serde_json::from_slice(&std::fs::read(dir.join(workspacer_shim::SHIM_FILE)).unwrap())
            .unwrap();
    assert_eq!(info.child_pid as i32, child_pid);
    assert_eq!(info.socket, socket);
    assert!(info.prewarm, "this shim honours the pre-warm mark");
    Started {
        _tmp: tmp,
        dir,
        socket,
        shim_pid,
        child_pid,
    }
}

struct Client {
    stream: UnixStream,
    lines: BufReader<UnixStream>,
}

impl Client {
    fn connect(socket: &Path, from: u64) -> Self {
        let stream = UnixStream::connect(socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let lines = BufReader::new(stream.try_clone().unwrap());
        let mut client = Self { stream, lines };
        client.send(&ToShim::Hello {
            proto: workspacer_shim::PROTOCOL,
            from,
            token: None,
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

    /// Frames up to and including `Live`, after the welcome.
    fn replay(&mut self) -> Vec<(Stream, Vec<u8>)> {
        assert!(matches!(self.next(), Some(FromShim::Welcome { .. })));
        let mut records = Vec::new();
        loop {
            match self.next().expect("replay ended early") {
                FromShim::Out { s, d, .. } => records.push((s, decode_bytes(&d).unwrap())),
                FromShim::Live { .. } => return records,
                other => panic!("unexpected {other:?} during replay"),
            }
        }
    }

    /// Stdout bytes until `want` has been seen.
    fn read_stdout_until(&mut self, want: &str) -> String {
        let mut seen = String::new();
        while !seen.contains(want) {
            match self.next().expect("connection closed") {
                FromShim::Out {
                    s: Stream::Stdout,
                    d,
                    ..
                } => seen.push_str(&String::from_utf8(decode_bytes(&d).unwrap()).unwrap()),
                FromShim::Out { .. } => {}
                other => panic!("unexpected {other:?}"),
            }
        }
        seen
    }

    fn input(&mut self, text: &str) {
        self.send(&ToShim::In {
            d: encode_bytes(text.as_bytes()),
        });
    }
}

fn alive(pid: i32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.trim_start().chars().next())
            .is_some_and(|state| state != 'Z' && state != 'X'),
        // Not Linux, or gone.
        Err(_) => unsafe { libc::kill(pid, 0) == 0 },
    }
}

fn wait_until(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    done()
}

#[test]
fn the_agent_outlives_its_engine_and_a_new_engine_replays_both_directions() {
    let shim = start(60, &["cat"]);
    let mut first = Client::connect(&shim.socket, 0);
    assert!(first.replay().is_empty());
    first.input("one\n");
    first.read_stdout_until("one\n");
    // The engine goes away. The agent does not.
    drop(first);
    std::thread::sleep(Duration::from_millis(100));
    assert!(alive(shim.child_pid));

    let mut second = Client::connect(&shim.socket, 0);
    let replay = second.replay();
    assert_eq!(
        replay,
        vec![
            (Stream::Stdin, b"one\n".to_vec()),
            (Stream::Stdout, b"one\n".to_vec())
        ],
        "the journal holds what was sent and what came back, in order"
    );
    second.input("two\n");
    second.read_stdout_until("two\n");

    second.send(&ToShim::Stop { grace_ms: 2000 });
    assert!(matches!(
        second.next(),
        Some(FromShim::Exited { code: Some(0), .. })
    ));
    assert!(wait_until(Duration::from_secs(5), || !shim.dir.exists()
        && !shim.socket.exists()));
    assert!(wait_until(Duration::from_secs(5), || !alive(shim.shim_pid)));
}

#[test]
fn a_newer_engine_takes_over_the_connection() {
    let shim = start(60, &["cat"]);
    let mut old = Client::connect(&shim.socket, 0);
    old.replay();
    let mut new = Client::connect(&shim.socket, 0);
    new.replay();
    assert!(old.next().is_none(), "the older connection is closed");
    new.input("hi\n");
    new.read_stdout_until("hi\n");
    new.send(&ToShim::Stop { grace_ms: 2000 });
    assert!(matches!(new.next(), Some(FromShim::Exited { .. })));
}

#[test]
fn stop_takes_the_whole_process_group() {
    let shim = start(60, &["sh", "-c", "sleep 600 & echo $!; exec sleep 600"]);
    // The pid may land in the replay or arrive live, depending on timing.
    std::thread::sleep(Duration::from_millis(200));
    let mut client = Client::connect(&shim.socket, 0);
    let mut printed: String = client
        .replay()
        .into_iter()
        .filter(|(s, _)| *s == Stream::Stdout)
        .map(|(_, d)| String::from_utf8(d).unwrap())
        .collect();
    if !printed.contains('\n') {
        printed.push_str(&client.read_stdout_until("\n"));
    }
    let grandchild: i32 = printed.trim().parse().unwrap();
    assert!(alive(grandchild));
    // The agent ignores stdin EOF, so this needs SIGTERM.
    client.send(&ToShim::Stop { grace_ms: 100 });
    assert!(matches!(client.next(), Some(FromShim::Exited { .. })));
    assert!(wait_until(Duration::from_secs(5), || !alive(grandchild)));
    assert!(!alive(shim.child_pid));
}

#[test]
fn an_agent_that_exits_unattended_is_reported_to_the_next_engine() {
    let shim = start(60, &["sh", "-c", "echo bye; exit 3"]);
    assert!(wait_until(Duration::from_secs(5), || !alive(
        shim.child_pid
    )));
    let mut client = Client::connect(&shim.socket, 0);
    let replay = client.replay();
    assert_eq!(replay, vec![(Stream::Stdout, b"bye\n".to_vec())]);
    assert_eq!(
        client.next(),
        Some(FromShim::Exited {
            code: Some(3),
            signal: None
        })
    );
    // Released: the state goes.
    client.send(&ToShim::Stop { grace_ms: 0 });
    assert!(wait_until(Duration::from_secs(5), || !shim.dir.exists()));
}

#[test]
fn an_orphaned_shim_stops_its_agent_and_cleans_up() {
    let shim = start(1, &["cat"]);
    assert!(alive(shim.child_pid));
    assert!(wait_until(Duration::from_secs(10), || !alive(
        shim.child_pid
    )));
    assert!(wait_until(Duration::from_secs(5), || !shim.dir.exists()
        && !shim.socket.exists()));
}

/// An agent that writes `exit` beside its state when it winds down on its
/// own (stdin closed, or SIGTERM), as the Claude CLI appends to its
/// transcript.
fn graceful_agent(dir: &Path) -> Vec<String> {
    let mark = dir.join("graceful");
    vec![
        "sh".into(),
        "-c".into(),
        format!(
            "trap 'echo term >> {m}; exit 0' TERM; read line; echo eof >> {m}",
            m = mark.display()
        ),
    ]
}

#[test]
fn an_unadopted_prewarm_is_killed_outright_when_its_engine_goes() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = graceful_agent(tmp.path());
    let agent: Vec<&str> = agent.iter().map(String::as_str).collect();
    let shim = start(60, &agent);
    std::fs::write(shim.dir.join(workspacer_shim::PREWARM_FILE), b"").unwrap();
    let mut client = Client::connect(&shim.socket, 0);
    client.replay();
    // The engine goes away (a crash): nothing is sent, the connection drops.
    drop(client);
    assert!(wait_until(Duration::from_secs(5), || !alive(
        shim.child_pid
    )));
    assert!(wait_until(Duration::from_secs(5), || !shim.dir.exists()
        && !shim.socket.exists()));
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        !tmp.path().join("graceful").exists(),
        "killed, never wound down"
    );
}

#[test]
fn an_adopted_prewarm_outlives_its_engine_like_any_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = graceful_agent(tmp.path());
    let agent: Vec<&str> = agent.iter().map(String::as_str).collect();
    let shim = start(60, &agent);
    let marker = shim.dir.join(workspacer_shim::PREWARM_FILE);
    std::fs::write(&marker, b"").unwrap();
    let mut client = Client::connect(&shim.socket, 0);
    client.replay();
    // Adopted: the engine removes the mark.
    std::fs::remove_file(&marker).unwrap();
    drop(client);
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        alive(shim.child_pid),
        "an adopted agent survives its engine"
    );
    let mut second = Client::connect(&shim.socket, 0);
    second.replay();
    second.send(&ToShim::Stop { grace_ms: 2000 });
    assert!(matches!(second.next(), Some(FromShim::Exited { .. })));
    assert!(tmp.path().join("graceful").exists(), "wound down as usual");
}

#[test]
fn an_unadopted_prewarm_is_killed_at_the_orphan_timeout() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = graceful_agent(tmp.path());
    let agent: Vec<&str> = agent.iter().map(String::as_str).collect();
    let shim = start(1, &agent);
    std::fs::write(shim.dir.join(workspacer_shim::PREWARM_FILE), b"").unwrap();
    assert!(wait_until(Duration::from_secs(10), || !alive(
        shim.child_pid
    )));
    assert!(wait_until(Duration::from_secs(5), || !shim.dir.exists()));
    std::thread::sleep(Duration::from_millis(200));
    assert!(!tmp.path().join("graceful").exists());
}

/// An engine that dies after starting a pre-warm's shim but before it ever
/// connects leaves no connection to drop: the shim kills the marked agent
/// once the pre-warm window passes with no engine, long before the orphan
/// timeout. An unmarked agent is left to the orphan timeout as before.
#[test]
fn an_unadopted_prewarm_no_engine_ever_connected_to_is_killed_after_the_window() {
    let tmp = tempfile::tempdir().unwrap();
    let agent = graceful_agent(tmp.path());
    let agent: Vec<&str> = agent.iter().map(String::as_str).collect();
    let marked = start_with(600, &["--prewarm-secs", "1"], &agent);
    std::fs::write(marked.dir.join(workspacer_shim::PREWARM_FILE), b"").unwrap();
    let unmarked = start_with(600, &["--prewarm-secs", "1"], &["cat"]);
    let began = Instant::now();
    assert!(wait_until(Duration::from_secs(10), || !alive(
        marked.child_pid
    )));
    assert!(began.elapsed() < Duration::from_secs(10));
    assert!(wait_until(Duration::from_secs(5), || !marked.dir.exists()
        && !marked.socket.exists()));
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        !tmp.path().join("graceful").exists(),
        "killed, never wound down"
    );
    assert!(alive(unmarked.child_pid), "only a marked agent");
    let mut client = Client::connect(&unmarked.socket, 0);
    client.replay();
    client.send(&ToShim::Stop { grace_ms: 0 });
    assert!(matches!(client.next(), Some(FromShim::Exited { .. })));
}

#[test]
fn a_bad_prewarm_window_is_refused() {
    let output = Command::new(env!("CARGO_BIN_EXE_wks-shim"))
        .args([
            "run",
            "--dir",
            "/nonexistent/d",
            "--socket",
            "/nonexistent/s",
        ])
        .args(["--prewarm-secs", "soon", "--", "cat"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--prewarm-secs"));
}

#[test]
fn replay_can_resume_from_a_reported_offset() {
    let shim = start(60, &["cat"]);
    let mut client = Client::connect(&shim.socket, 0);
    client.replay();
    client.input("a\n");
    client.read_stdout_until("a\n");
    drop(client);

    let mut probe = Client::connect(&shim.socket, 0);
    assert!(matches!(probe.next(), Some(FromShim::Welcome { .. })));
    let mut offsets = Vec::new();
    loop {
        match probe.next().unwrap() {
            FromShim::Out { at, .. } => offsets.push(at),
            FromShim::Live { .. } => break,
            other => panic!("{other:?}"),
        }
    }
    drop(probe);
    let mut tail = Client::connect(&shim.socket, offsets[1]);
    assert_eq!(tail.replay(), vec![(Stream::Stdout, b"a\n".to_vec())]);
    tail.send(&ToShim::Stop { grace_ms: 2000 });
    assert!(matches!(tail.next(), Some(FromShim::Exited { .. })));
}

#[test]
fn a_mismatched_protocol_is_refused() {
    let shim = start(60, &["cat"]);
    let mut stream = UnixStream::connect(&shim.socket).unwrap();
    stream
        .write_all(&to_line(&ToShim::Hello {
            proto: 999,
            from: 0,
            token: None,
        }))
        .unwrap();
    let mut line = String::new();
    BufReader::new(&stream).read_line(&mut line).unwrap();
    assert!(matches!(
        serde_json::from_str(&line).unwrap(),
        FromShim::Error { .. }
    ));
    let mut client = Client::connect(&shim.socket, 0);
    client.replay();
    client.send(&ToShim::Stop { grace_ms: 2000 });
    assert!(matches!(client.next(), Some(FromShim::Exited { .. })));
}

#[test]
fn a_terminal_agent_gets_a_tty_input_and_window_changes() {
    let shim = start_with(
        60,
        &["--pty", "80x24"],
        &[
            "sh",
            "-c",
            "trap 'stty size' WINCH; [ -t 0 ] && echo tty; stty size; read x; echo got:$x; while :; do sleep 0.05; done",
        ],
    );
    let mut client = Client::connect(&shim.socket, 0);
    assert!(matches!(
        client.next(),
        Some(FromShim::Welcome {
            size: Some([80, 24]),
            ..
        })
    ));
    let mut seen = String::new();
    loop {
        match client.next().unwrap() {
            FromShim::Out { s, d, .. } => {
                assert_eq!(s, Stream::Stdout, "a terminal has one output stream");
                seen.push_str(&String::from_utf8(decode_bytes(&d).unwrap()).unwrap());
            }
            FromShim::Live { .. } => break,
            other => panic!("{other:?}"),
        }
    }
    if !seen.contains("24 80") {
        seen.push_str(&client.read_stdout_until("24 80"));
    }
    assert!(seen.contains("tty"), "stdin is a terminal: {seen:?}");
    client.input("hi\r");
    client.read_stdout_until("got:hi");
    client.send(&ToShim::Resize {
        cols: 100,
        rows: 30,
    });
    client.read_stdout_until("30 100");
    // The same size again still reaches the job: a redraw request.
    client.send(&ToShim::Resize {
        cols: 100,
        rows: 30,
    });
    let again = client.read_stdout_until("30 100");
    assert!(again.contains("30 100"));
    client.send(&ToShim::Stop { grace_ms: 100 });
    loop {
        match client.next() {
            Some(FromShim::Exited { .. }) => break,
            Some(FromShim::Out { .. }) => continue,
            other => panic!("{other:?}"),
        }
    }
    assert!(wait_until(Duration::from_secs(5), || !alive(
        shim.child_pid
    )));
}

#[test]
fn a_signal_reaches_a_terminal_agent() {
    let shim = start_with(
        60,
        &["--pty", "80x24"],
        &[
            "sh",
            "-c",
            "trap 'echo usr1' USR1; while :; do sleep 0.05; done",
        ],
    );
    let mut client = Client::connect(&shim.socket, 0);
    client.replay();
    std::thread::sleep(Duration::from_millis(200));
    client.send(&ToShim::Signal {
        signal: libc::SIGUSR1,
    });
    client.read_stdout_until("usr1");
    client.send(&ToShim::Signal {
        signal: libc::SIGKILL,
    });
    loop {
        match client.next() {
            Some(FromShim::Exited { signal, .. }) => {
                assert_eq!(signal, Some(libc::SIGKILL));
                break;
            }
            Some(FromShim::Out { .. }) => continue,
            other => panic!("{other:?}"),
        }
    }
    client.send(&ToShim::Stop { grace_ms: 0 });
    assert!(wait_until(Duration::from_secs(5), || !shim.dir.exists()));
}

/// A journal write that fails part way (a full disk) is cut back to the last
/// whole record, so what follows still replays as it was written, and a
/// lost stdout write is reported both in the welcome and in the frame that
/// ends the replay (a write can fail while a replay is being sent).
/// Relies on the debug-build `WKS_SHIM_TEST_FAIL_APPEND` hook, so it runs
/// only where the shim under test is a debug build.
#[cfg(debug_assertions)]
#[test]
fn a_journal_write_that_fails_part_way_is_cut_back_and_reported() {
    let shim = start_env(
        60,
        &[],
        &[("WKS_SHIM_TEST_FAIL_APPEND", "LOSEME")],
        &[
            "sh",
            "-c",
            "echo before; sleep 0.3; echo LOSEME; sleep 0.3; echo after; while :; do sleep 1; done",
        ],
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    let (welcome, records, live) = loop {
        let mut client = Client::connect(&shim.socket, 0);
        let welcome = client.next().expect("welcome");
        let mut records = Vec::new();
        let live = loop {
            match client.next().expect("replay ended early") {
                FromShim::Out { s, d, .. } => records.push((s, decode_bytes(&d).unwrap())),
                live @ FromShim::Live { .. } => break live,
                other => panic!("unexpected {other:?} during replay"),
            }
        };
        if records.iter().any(|(_, d)| d == b"after\n") || Instant::now() > deadline {
            client.send(&ToShim::Stop { grace_ms: 2000 });
            break (welcome, records, live);
        }
        drop(client);
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(
        records,
        vec![
            (Stream::Stdout, b"before\n".to_vec()),
            (Stream::Stdout, b"after\n".to_vec())
        ]
    );
    assert!(
        matches!(
            welcome,
            FromShim::Welcome {
                stdout_unjournaled: true,
                stdin_unjournaled: false,
                ..
            }
        ),
        "{welcome:?}"
    );
    assert!(
        matches!(
            live,
            FromShim::Live {
                stdout_unjournaled: true,
                stdin_unjournaled: false,
                ..
            }
        ),
        "{live:?}"
    );
}
