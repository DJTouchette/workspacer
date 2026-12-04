//! A tiny agent for the shim's portable tests (`cargo test` builds it).
//!
//! `test_agent echo`: prints `agent ready (tty: <bool>)`, then answers each
//! stdin line: `exit <n>` exits with n, `spawn` starts a sleeping child and
//! prints `child <pid>`, anything else comes back as `echo: <line>`.
//! `test_agent sleep`: sleeps for ten minutes.
use std::io::{BufRead, IsTerminal, Write};

fn main() {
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
