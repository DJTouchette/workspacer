//! A tiny agent for the shim's portable tests (`cargo test` builds it).
//!
//! `test_agent echo`: prints `agent ready (tty: <bool>)`, then answers each
//! stdin line: `exit <n>` exits with n, `spawn` starts a sleeping child and
//! prints `child <pid>`, `flood <n>` prints n lines of 79 digits, anything else comes back as `echo: <line>`.
//! `test_agent sleep`: sleeps for ten minutes.
//! With `TEST_AGENT_CLAUDE=<dir>` it stands in for a Claude CLI instead,
//! whatever its arguments: it answers `initialize`, and takes a moment to
//! exit once its stdin closes, as a CLI writing its transcript does. `alive`
//! is there while it runs, `starts` grows by a byte each time one starts, and
//! `overlapped` says that another was still at work then. `args` holds the
//! last start's arguments, one to a line, and `heard` the messages read. With
//! a `fail` file there it says so on stderr and exits with code 3 at once.
//! With a `write` file it fails only once it has read a message, which is in
//! its transcript by then (`write` names the file).
use std::io::{BufRead, IsTerminal, Write};

fn main() {
    if let Some(dir) = std::env::var_os("TEST_AGENT_CLAUDE") {
        return claude(std::path::Path::new(&dir));
    }
    match std::env::args().nth(1).as_deref() {
        Some("sleep") => std::thread::sleep(std::time::Duration::from_secs(600)),
        _ => echo(),
    }
}

fn echo() {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "agent ready (tty: {})", out.is_terminal());
    let _ = out.flush();
    let mut children = Vec::new();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let line = line.trim_end_matches('\r');
        if let Some(code) = line.strip_prefix("exit ") {
            std::process::exit(code.trim().parse().unwrap_or(1));
        } else if line == "spawn" {
            let exe = std::env::current_exe().expect("own path");
            let child = std::process::Command::new(exe)
                .arg("sleep")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("spawn a child");
            let _ = writeln!(out, "child {}", child.id());
            children.push(child);
        } else if let Some(lines) = line.strip_prefix("flood ") {
            for n in 0..lines.trim().parse().unwrap_or(0) {
                let _ = writeln!(out, "{n:079}");
            }
        } else {
            let _ = writeln!(out, "echo: {line}");
        }
        let _ = out.flush();
    }
}

fn claude(dir: &std::path::Path) {
    if std::env::args().any(|arg| arg == "--version") {
        println!("2.1.354 (Claude Code)");
        return;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::fs::write(dir.join("args"), args.join("\n")).expect("note the arguments");
    if dir.join("fail").exists() {
        eprintln!("loading\nerror: cannot start today\n    at the first step");
        std::process::exit(3);
    }
    // As a terminal agent: it runs its `SessionStart` hooks, of which it
    // knows only commands, then notes each line typed in `heard`.
    if let Some(at) = args.iter().position(|arg| arg == "--settings") {
        return terminal(dir, std::path::Path::new(&args[at + 1]));
    }
    let transcript = std::fs::read_to_string(dir.join("write")).ok();
    let alive = dir.join("alive");
    if alive.exists() {
        std::fs::write(dir.join("overlapped"), "").expect("note the overlap");
    }
    std::fs::write(&alive, "").expect("note the start");
    let starts = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("starts"));
    let _ = starts.and_then(|mut file| file.write_all(b"."));
    let mut out = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let Ok(asked) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if asked["request"]["subtype"] == "initialize" {
            let answer = serde_json::json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": asked["request_id"],
                    "response": {},
                },
            });
            let _ = writeln!(out, "{answer}");
            let _ = out.flush();
        } else if asked["type"] == "user" {
            if let Some(path) = &transcript {
                std::fs::write(path, format!("{asked}\n")).expect("write the transcript");
                let _ = std::fs::remove_file(&alive);
                std::process::exit(3);
            }
            std::fs::write(dir.join("heard"), line).expect("note the message");
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(1500));
    let _ = std::fs::remove_file(alive);
}

fn terminal(dir: &std::path::Path, settings: &std::path::Path) {
    let settings = std::fs::read(settings).expect("read the settings");
    let settings: serde_json::Value = serde_json::from_slice(&settings).expect("parse them");
    let event = serde_json::json!({
        "hook_event_name": "SessionStart",
        "session_id": std::env::var("TEST_AGENT_SESSION").expect("its session"),
        "cwd": dir,
        "source": "startup",
    });
    let groups = settings["hooks"]["SessionStart"].as_array();
    for group in groups.into_iter().flatten() {
        for hook in group["hooks"].as_array().into_iter().flatten() {
            let Some(command) = hook["command"]
                .as_str()
                .filter(|_| hook["type"] == "command")
            else {
                continue;
            };
            let mut shell = std::process::Command::new("sh")
                .args(["-c", command])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .spawn()
                .expect("run the hook");
            let stdin = shell.stdin.take();
            let _ = stdin.unwrap().write_all(event.to_string().as_bytes());
            let _ = shell.wait();
        }
    }
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        std::fs::write(dir.join("heard"), line).expect("note the line");
    }
}
