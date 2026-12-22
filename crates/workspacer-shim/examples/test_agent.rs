//! A tiny agent for the shim's portable tests (`cargo test` builds it).
//!
//! `test_agent echo`: prints `agent ready (tty: <bool>)`, then answers each
//! stdin line: `exit <n>` exits with n, `spawn` starts a sleeping child and
//! prints `child <pid>`, anything else comes back as `echo: <line>`.
//! `test_agent sleep`: sleeps for ten minutes.
//! With `TEST_AGENT_CLAUDE=<dir>` it stands in for a Claude CLI instead,
//! whatever its arguments: it answers `initialize`, and takes a moment to
//! exit once its stdin closes, as a CLI writing its transcript does. `alive`
//! is there while it runs, `starts` grows by a byte each time one starts, and
//! `overlapped` says that another was still at work then.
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
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(1500));
    let _ = std::fs::remove_file(alive);
}
