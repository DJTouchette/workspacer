//! `workspacer mcp install` and `remove`: the entry for `workspacer mcp` in the
//! user's own Claude Code and Codex. Each client writes its own settings, so
//! only this entry changes and the file keeps its comments and other servers.
use super::{
    CommandLine, McpCommand,
    target::{self, exit, stop},
    transcript,
};
use crate::services::{
    launch::session_facade::{ACCESS_FILE_ENV, HUB_URL_ENV, SESSION_ID_ENV},
    platform::{owned_process, paths::plain_path},
    shell::provider_utilities::tools,
};
use anyhow::{Context as _, Result};
use serde_json::{Value, json};
use std::{io::Write, time::Duration};
use tokio::process::Command;

/// Not `workspacer`: that is what the hub calls its own server in every session
/// it starts, and Codex refuses to start with two kinds under one name.
const NAME: &str = "workspacer-agents";
/// How long a call may last. Without one Codex gives up after five minutes, and
/// Claude Code after the user's `MCP_TOOL_TIMEOUT`.
const CALL_SECONDS: u64 = 24 * 60 * 60;
/// Codex starts a server with almost no environment. These say whether it runs
/// in a session, where Workspacer's files are, and what a background hub needs
/// to find the user's agents and keys. Codex's settings hold these names only.
const PASSED: &[&str] = &[
    SESSION_ID_ENV,
    HUB_URL_ENV,
    "HUB_TOKEN",
    ACCESS_FILE_ENV,
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "SSH_AUTH_SOCK",
];
const CLIENT_BUDGET: Duration = Duration::from_secs(30);
const OUTPUT: usize = 256 * 1024;

#[derive(Clone, Copy)]
enum Client {
    Claude,
    Codex,
}
impl Client {
    fn command(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
        }
    }
    /// Its command, or `None` when it is not on the `PATH`.
    fn found(self) -> Option<Result<Command>> {
        let binary = tools::on_path(self.command())?;
        Some(tools::launcher(self.command(), &binary).map(|words| {
            let mut command = Command::new(&words[0]);
            // Not in a project, whose own settings could take part.
            command.args(&words[1..]).current_dir(std::env::temp_dir());
            command
        }))
    }
    async fn install(self, server: &[String]) -> Result<()> {
        let (program, arguments) = server.split_first().context("no program to install")?;
        match self {
            Self::Claude => {
                let entry = json!({"type":"stdio","command":program,"args":arguments,"timeout":CALL_SECONDS*1000});
                let entry = entry.to_string();
                let add = ["mcp", "add-json", "--scope", "user", NAME, &entry];
                let (mut added, mut said) = self.run(&add).await?;
                // It does not replace one that is there.
                let replaces = !added && said.contains("already exists");
                if replaces {
                    self.remove().await?;
                    let again = self.run(&add).await;
                    (added, said) =
                        again.context("the old entry is removed, and no new one added")?;
                }
                match (added, replaces) {
                    (true, _) => Ok(()),
                    (_, false) => anyhow::bail!("{}", brief(&said)),
                    (_, true) => anyhow::bail!(
                        "the old entry is removed, and no new one added: {}",
                        brief(&said)
                    ),
                }
            }
            Self::Codex => {
                let entry = json!({"command":program,"args":arguments,"env_vars":PASSED,"tool_timeout_sec":CALL_SECONDS});
                // Merged into one that is there: the tools the user allowed stay so.
                let mut command = self.found().context("codex is gone")??;
                command.arg("app-server");
                let hello = json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"workspacer","version":crate::version::current()}}});
                let wrote = move |row: Value| {
                    let id = row["id"].as_u64();
                    if let Some(why) = row["error"]["message"].as_str() {
                        anyhow::bail!("{}", transcript::line(why, 400));
                    }
                    Ok(match id {
                        Some(1) => (
                            vec![
                                json!({"method":"initialized"}),
                                json!({"id":2,"method":"config/value/write","params":{"keyPath":format!("mcp_servers.{NAME}"),"value":entry,"mergeStrategy":"upsert"}}),
                            ],
                            None,
                        ),
                        Some(2) => (vec![], Some(row["result"].clone())),
                        _ => (vec![], None),
                    })
                };
                owned_process::json_exchange(&mut command, &[hello], wrote, OUTPUT, CLIENT_BUDGET)
                    .await?;
                Ok(())
            }
        }
    }
    /// Whether there was one to remove.
    async fn remove(self) -> Result<bool> {
        let remove: &[&str] = match self {
            Self::Claude => &["mcp", "remove", "--scope", "user", NAME],
            Self::Codex => &["mcp", "remove", NAME],
        };
        let (done, said) = self.run(remove).await?;
        // Claude Code fails when there is none, Codex does not.
        if said.contains("No MCP server named") {
            return Ok(false);
        }
        anyhow::ensure!(done, "{}", brief(&said));
        Ok(true)
    }
    /// Whether it succeeded, and what it said.
    async fn run(self, arguments: &[&str]) -> Result<(bool, String)> {
        let mut command = self.found().context("its command is gone")??;
        let output = owned_process::capture(command.args(arguments), OUTPUT, CLIENT_BUDGET).await?;
        let said = [&output.stdout[..], &output.stderr[..]].concat();
        let said = String::from_utf8_lossy(&said).into_owned();
        Ok((output.status.success(), said))
    }
}
fn brief(said: &str) -> String {
    transcript::line(said, 1000)
}

/// What the clients are to start: this program, on the hub this command names.
fn server(args: &CommandLine) -> Result<Vec<String>> {
    if args.token.is_some() || args.tokens_file.is_some() {
        return Err(stop(
            exit::USAGE,
            "a credential is not stored in another program's settings; leave out --token and --tokens-file",
        ));
    }
    let mut words = Vec::new();
    for part in super::install::program()? {
        words.push(part.into_os_string());
    }
    if let Some(config) = &args.config_dir {
        words.extend(["--config-dir".into(), std::path::absolute(config)?.into()]);
    }
    if let Some(hub) = target::named(args)? {
        words.extend(["--hub".into(), hub.into()]);
    }
    words.push("mcp".into());
    words
        .into_iter()
        .map(|word| {
            word.into_string()
                .map(|word| plain_path(&word))
                .map_err(|_| stop(exit::FAILED, "this program's path is not Unicode"))
        })
        .collect()
}

pub(super) async fn run(
    args: &CommandLine,
    command: McpCommand,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32> {
    let install = command == McpCommand::Install;
    if target::in_session() {
        return Err(stop(
            exit::FAILED,
            "not available inside an agent's session: these settings are the user's",
        ));
    }
    let server = server(args)?;
    let (mut found, mut code) = (false, 0);
    for client in [Client::Claude, Client::Codex] {
        let name = client.name();
        if client.found().is_none() {
            writeln!(err, "{name}: not found on your PATH, skipped")?;
            continue;
        }
        found = true;
        let done = if install {
            client.install(&server).await.map(|()| "added")
        } else {
            let there = client.remove().await;
            there.map(|there| if there { "removed" } else { "not there" })
        };
        match done {
            Ok(done) => writeln!(out, "{name}: {done}")?,
            Err(error) => {
                code = exit::FAILED;
                writeln!(err, "{name}: {error:#}")?;
            }
        }
    }
    if !found {
        return Err(stop(
            exit::FAILED,
            "neither Claude Code nor Codex is on your PATH",
        ));
    }
    if install && code == 0 {
        writeln!(
            err,
            "Start a new Claude Code or Codex and ask, for example, \"have Codex review this\". `workspacer mcp remove` undoes this"
        )?;
    }
    Ok(code)
}
