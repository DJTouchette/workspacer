//! The agent commands: `run`, `ps`, `logs`, `send`, `wait`, `approve`,
//! `deny`, `answer`, `stop` and `resume`. Design: `docs/background-agents-cli.md`.
//! Each is a call or two on the hub's bus; what a launch, a message or an
//! approval may do is decided there.
use super::{
    CommandLine, background,
    had::{Before, Had, ids},
    print_json,
    target::{self, Kind, Target, exit, stop},
    transcript::{self, Printer},
    watch::{Outcome, State, Turn, Watch, last_reply, worst},
};
use crate::client::Client;
use anyhow::Result;
use clap::{Args, ValueEnum};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    path::PathBuf,
    time::{Duration, Instant},
};
use workspacer_kernel::{
    CodexAccess, chat_item::is_beside, linked::Reach, methods, search_text::Words,
};

/// Characters of an id shown, as many as tell the listed sessions apart.
const SHORT: usize = 8;
/// The fewest an id prefix may have.
const SHORTEST: usize = 4;
/// How long `stop` waits to see an agent end.
const STOP_BUDGET: Duration = Duration::from_secs(15);
/// The largest prompt read from stdin.
const MAX_PROMPT: u64 = 1 << 20;

#[derive(Args, Debug)]
pub struct RunArgs {
    /// What to do. Read from stdin when left out; a lone `-` appends stdin
    #[arg(value_name = "PROMPT")]
    pub prompt: Vec<String>,
    /// A name to call it by (default: named after its first exchange)
    #[arg(long, short)]
    pub name: Option<String>,
    /// The directory to work in, on the hub's machine (default: this one)
    #[arg(long, short = 'C', value_name = "DIR")]
    pub cwd: Option<PathBuf>,
    /// Work in a new git worktree and branch. Fails if there can be none
    #[arg(long)]
    pub worktree: bool,
    /// What the worktree's branch starts from: a branch, tag or commit, or
    /// HEAD for what the directory has checked out (default: the newest
    /// default branch when the directory is on it)
    #[arg(long, value_name = "BRANCH", requires = "worktree")]
    pub base: Option<String>,
    /// claude, codex, antigravity, copilot, opencode, pi, or acp:ID (default:
    /// claude, or an installed one where it is not)
    #[arg(long)]
    pub provider: Option<String>,
    /// The model (default: the hub's configured one)
    #[arg(long, short)]
    pub model: Option<String>,
    /// The effort level, in the provider's own words
    #[arg(long)]
    pub effort: Option<String>,
    /// The account profile, by name or id
    #[arg(long)]
    pub profile: Option<String>,
    /// What it may do without asking (default: the hub's configured mode)
    #[arg(long, value_enum)]
    pub permission_mode: Option<PermissionMode>,
    /// Wait for it to finish and print its reply
    #[arg(long, conflicts_with = "follow")]
    pub wait: bool,
    /// Print its transcript until it finishes
    #[arg(long, short)]
    pub follow: bool,
    /// Stop waiting after this long (90s, 10m, 2h); the agent carries on
    #[arg(long, value_name = "TIME", value_parser = duration)]
    pub timeout: Option<Duration>,
    /// Fail when no hub is running, instead of starting one
    #[arg(long)]
    pub no_start: bool,
    /// Where a lost hub identity stops one from starting, make a new one:
    /// everything paired with the old one must pair again
    #[arg(long,action=clap::ArgAction::Set,num_args=0..=1,default_missing_value="true",require_equals=true,value_parser=super::compat::boolean)]
    pub allow_new_token: Option<bool>,
}
#[derive(Args, Debug)]
pub struct LogsArgs {
    /// Id, unique id prefix, or name
    pub agent: String,
    /// Keep printing until it finishes its turn
    #[arg(long, short)]
    pub follow: bool,
    /// Only its last reply
    #[arg(long, conflicts_with_all = ["follow", "tail"])]
    pub last: bool,
    /// Only the last N entries
    #[arg(long, short = 'n', value_name = "N")]
    pub tail: Option<u32>,
    /// What its tools printed, too
    #[arg(long)]
    pub full: bool,
}
#[derive(Args, Debug)]
pub struct SearchArgs {
    /// Every word must be in the message. Words in quotes stay together:
    /// 'the "flaky test"'
    #[arg(required = true, value_name = "WORD")]
    pub words: Vec<String>,
    /// How many matches to print
    #[arg(long, short = 'n', value_name = "N", default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=100))]
    pub limit: u32,
}
#[derive(Args, Debug)]
pub struct SendArgs {
    /// Id, unique id prefix, or name
    pub agent: String,
    /// The message. Read from stdin when left out; a lone `-` appends stdin
    #[arg(value_name = "TEXT")]
    pub text: Vec<String>,
    /// Interrupt what it is doing first
    #[arg(long)]
    pub now: bool,
    /// Wait for it to finish and print its reply
    #[arg(long)]
    pub wait: bool,
    /// Stop waiting after this long (90s, 10m, 2h); the agent carries on
    #[arg(long, value_name = "TIME", value_parser = duration, requires = "wait")]
    pub timeout: Option<Duration>,
}
#[derive(Args, Debug)]
pub struct ResumeArgs {
    /// Id, unique id prefix, or name
    pub agent: String,
    /// What to tell it. Left out, it waits for its next message; a lone `-`
    /// reads it from stdin
    #[arg(value_name = "TEXT")]
    pub text: Vec<String>,
    /// Wait for it to finish and print its reply
    #[arg(long, requires = "text")]
    pub wait: bool,
    /// Stop waiting after this long (90s, 10m, 2h); the agent carries on
    #[arg(long, value_name = "TIME", value_parser = duration, requires = "wait")]
    pub timeout: Option<Duration>,
}
#[derive(Args, Debug)]
pub struct WaitArgs {
    /// Ids, unique id prefixes, or names
    #[arg(required = true, value_name = "AGENT")]
    pub agents: Vec<String>,
    /// Stop waiting after this long (90s, 10m, 2h); the agents carry on
    #[arg(long, value_name = "TIME", value_parser = duration)]
    pub timeout: Option<Duration>,
}
#[derive(Args, Debug)]
pub struct ApproveArgs {
    /// Id, unique id prefix, or name
    pub agent: String,
    /// Also grant an "always allow" choice the request offers, by number
    #[arg(long, value_name = "N", num_args = 0..=1, require_equals = true, default_missing_value = "1")]
    pub always: Option<usize>,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionMode {
    /// Ask before acting
    #[value(alias = "default")]
    Ask,
    /// Edit files freely, ask for the rest
    #[value(alias = "acceptEdits")]
    AcceptEdits,
    /// Plan only, change nothing
    Plan,
    /// Let the provider judge what needs asking
    Auto,
    /// Codex: read and run what changes nothing, ask for the rest
    ReadOnly,
    /// Codex: never ask; change files in the agent's own folder (and the temp
    /// folder), refuse the rest
    #[value(alias = "workspace")]
    OwnFolder,
    /// Never ask
    #[value(alias = "bypassPermissions", alias = "yolo")]
    FullAccess,
}
impl PermissionMode {
    fn name(self) -> String {
        self.to_possible_value()
            .map(|value| value.get_name().to_owned())
            .unwrap_or_default()
    }
    /// How `launch.spawn` is told. Codex, Copilot, OpenCode and Pi lack the
    /// middle ones, and only Codex has the sandboxed two.
    fn apply(self, provider: &str, params: &mut Value) -> Result<()> {
        let sandboxed = matches!(self, Self::ReadOnly | Self::OwnFolder);
        let (has, instead) = match provider {
            "codex" => (
                sandboxed || matches!(self, Self::Ask | Self::FullAccess),
                "read-only, own-folder, ask or full-access",
            ),
            "copilot" | "opencode" | "pi" => (
                matches!(self, Self::Ask | Self::FullAccess),
                "ask or full-access",
            ),
            _ => (!sandboxed, "ask or another mode it has"),
        };
        if !has {
            return Err(stop(
                exit::USAGE,
                format!("{provider} has no {} mode; use {instead}", self.name()),
            ));
        }
        params["skipPermissions"] = (self == Self::FullAccess).into();
        params["permissionMode"] = match self {
            Self::Ask => "default",
            Self::AcceptEdits => "acceptEdits",
            Self::Plan => "plan",
            Self::Auto => "auto",
            Self::ReadOnly => CodexAccess::ReadOnly.as_str(),
            Self::OwnFolder => CodexAccess::Workspace.as_str(),
            Self::FullAccess => "bypassPermissions",
        }
        .into();
        Ok(())
    }
}
/// The recorded permission mode in the words `--permission-mode` takes.
fn permission(row: &Value) -> &str {
    let live = row["observedPermissionMode"].as_str();
    match live
        .or(row["settings"]["permissionMode"].as_str())
        .unwrap_or("")
    {
        "default" => "ask",
        "acceptEdits" => "accept-edits",
        "bypassPermissions" | "yolo" => "full-access",
        "workspace" => "own-folder",
        other => other,
    }
}

pub(super) fn duration(text: &str) -> std::result::Result<Duration, String> {
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let seconds = match unit {
        "s" | "" => 1,
        "m" => 60,
        "h" => 3600,
        _ => return Err("use a number with s, m or h, such as 90s or 10m".into()),
    };
    number
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(seconds))
        // A deadline an `Instant` can hold.
        .filter(|n| (1..=366 * 86_400).contains(n))
        .map(Duration::from_secs)
        .ok_or_else(|| "use a number with s, m or h, such as 90s or 10m".into())
}
fn deadline(timeout: Option<Duration>) -> Option<Instant> {
    timeout.map(|timeout| Instant::now() + timeout)
}

/// The words given, then stdin where a `-` asks for it or nothing was given.
fn prompt(words: &[String], what: &str) -> Result<String> {
    let given: Vec<&str> = words
        .iter()
        .map(String::as_str)
        .filter(|w| *w != "-")
        .collect();
    let mut text = given.join(" ");
    if given.is_empty() || given.len() != words.len() {
        use std::io::IsTerminal;
        if given.is_empty() && words.is_empty() && std::io::stdin().is_terminal() {
            return Err(stop(
                exit::USAGE,
                format!("no {what}: give it as an argument or on stdin"),
            ));
        }
        let mut bytes = Vec::new();
        std::io::stdin()
            .take(MAX_PROMPT + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_PROMPT {
            return Err(stop(
                exit::USAGE,
                format!("the {what} on stdin is larger than 1 MiB; put it in a file and name it"),
            ));
        }
        let read = String::from_utf8(bytes)
            .map_err(|_| stop(exit::USAGE, format!("the {what} on stdin is not text")))?;
        if !text.is_empty() && !read.trim().is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(read.trim_end());
    }
    if text.trim().is_empty() {
        return Err(stop(exit::USAGE, format!("the {what} is empty")));
    }
    Ok(text)
}

pub(super) async fn rows(client: &Client) -> Result<Vec<Value>> {
    match client.call(methods::SESSIONS_SNAPSHOTS, json!({})).await? {
        Value::Array(rows) => Ok(rows),
        _ => anyhow::bail!("the hub sent no list of sessions"),
    }
}
/// The shared sidebar document, which tells Paused from Ended. An older hub
/// has none; its stopped sessions read Ended.
pub(super) async fn open_set(client: &Client) -> Value {
    client
        .call(methods::SESSION_OPEN_GET, json!({}))
        .await
        .unwrap_or_default()
}
/// `listed`, and every session the list leaves out: archived ones, and ones
/// that ended long ago. Those say so in `archived` and have no live state.
pub(super) async fn with_older(client: &Client, listed: Vec<Value>) -> Result<Vec<Value>> {
    let (recent, archive) = tokio::join!(
        client.call(methods::SESSIONS_RECENT, json!({})),
        client.call(methods::SESSION_ARCHIVE_GET, json!({}))
    );
    let archived = archive.unwrap_or_default()["archived"].take();
    let Value::Array(recent) = recent? else {
        anyhow::bail!("the hub sent no list of older sessions");
    };
    Ok(add_older(listed, recent, &archived))
}
fn add_older(mut listed: Vec<Value>, recent: Vec<Value>, archived: &Value) -> Vec<Value> {
    let known: std::collections::BTreeSet<String> =
        listed.iter().map(|row| id_of(row).to_owned()).collect();
    for mut row in recent {
        if known.contains(id_of(&row)) {
            continue;
        }
        let put_away = row["archived"] == true || !archived[id_of(&row)].is_null();
        row["archived"] = put_away.into();
        row["label"] = row["name"].take();
        row["lastActivity"] = row["updatedAt"].clone();
        if row["mode"] == "unknown" {
            row["mode"] = "stopped".into();
        }
        listed.push(row);
    }
    listed
}
/// The state shown: an archived session is that, however it ended.
pub(super) fn says(state: State, row: &Value) -> &'static str {
    if state.over() && row["archived"] == true {
        "archived"
    } else {
        state.says(row)
    }
}
pub(super) fn id_of(row: &Value) -> &str {
    row["sessionId"].as_str().unwrap_or("")
}
pub(super) fn name_of(row: &Value) -> String {
    transcript::line(row["label"].as_str().unwrap_or(""), 40)
}
/// The least of `id` that no other listed session starts with.
pub(super) fn short<'a>(id: &'a str, rows: &[Value]) -> &'a str {
    (SHORT..id.len())
        .filter(|end| id.is_char_boundary(*end))
        .map(|end| &id[..end])
        .find(|start| {
            !rows
                .iter()
                .any(|row| id_of(row) != id && id_of(row).starts_with(start))
        })
        .unwrap_or(id)
}
/// The sessions called `name`, letter case ignored.
fn named<'a>(name: &str, rows: &'a [Value]) -> Vec<&'a Value> {
    let lower = name.trim().to_lowercase();
    rows.iter()
        .filter(|row| {
            !lower.is_empty()
                && row["label"]
                    .as_str()
                    .is_some_and(|label| label.trim().to_lowercase() == lower)
        })
        .collect()
}
/// When `row` was started, to tell the newest.
fn started(row: &Value) -> Option<i64> {
    ["startedAt", "started_at", "createdAt"]
        .iter()
        .find_map(|key| millis(&row[*key]))
}
/// The one session `reference` names: a full id, a unique prefix of one, or a
/// name. A name several have means the running one, else the paused one, and
/// of several like that the newest.
fn resolve(reference: &str, rows: &[Value], open: &Value) -> Result<Value> {
    let reference = reference.trim();
    if let Some(row) = rows
        .iter()
        .find(|row| id_of(row) == reference && !reference.is_empty())
    {
        return Ok(row.clone());
    }
    let lower = reference.to_lowercase();
    let mut found: Vec<&Value> = named(reference, rows)
        .into_iter()
        .max_by_key(|row| {
            let rank = match State::of(row, open) {
                State::Ended | State::Failed => 0,
                State::Paused => 1,
                _ => 2,
            };
            (rank, started(row))
        })
        .into_iter()
        .collect();
    // A name that is also the start of an id is settled as neither.
    if lower.len() >= SHORTEST {
        for row in rows.iter().filter(|row| id_of(row).starts_with(&lower)) {
            if !found.iter().any(|other| id_of(other) == id_of(row)) {
                found.push(row);
            }
        }
    }
    match found[..] {
        [row] => Ok(row.clone()),
        [] => Err(stop(
            exit::FAILED,
            format!("no agent called {reference:?}; `workspacer ps --all` lists them"),
        )),
        _ => {
            let list: Vec<String> = found
                .iter()
                .map(|row| {
                    format!(
                        "\n  {}  {:<14} {}",
                        short(id_of(row), rows),
                        State::of(row, open).says(row),
                        name_of(row)
                    )
                })
                .collect();
            Err(stop(
                exit::FAILED,
                format!("{reference:?} names more than one agent:{}", list.concat()),
            ))
        }
    }
}
/// A connection, and the session an argument names on it.
pub(super) struct Picked {
    pub client: Client,
    pub row: Value,
    /// Its id as shown.
    pub short: String,
}
pub(super) async fn pick(target: &Target, reference: &str) -> Result<Picked> {
    let client = target.connect().await?;
    let (rows, open) = tokio::join!(rows(&client), open_set(&client));
    let rows = rows?;
    let (row, rows) = match resolve(reference, &rows, &open) {
        Ok(row) => (row, rows),
        // Perhaps one the list leaves out.
        Err(error) => {
            let Ok(all) = with_older(&client, rows).await else {
                return Err(error);
            };
            (resolve(reference, &all, &open)?, all)
        }
    };
    let short = short(id_of(&row), &rows).to_owned();
    Ok(Picked { client, row, short })
}

/// What there is to say of an agent at work that gives no sign of it.
fn stuck(row: &Value, state: State, short: &str) -> Option<String> {
    if state != State::Working {
        return None;
    }
    if row["interruptUnanswered"].is_i64() {
        return Some(format!(
            "it has not answered the interrupt; `workspacer stop {short}` ends it, and a message resumes it"
        ));
    }
    let since = row["quietSince"].as_i64()?;
    let now = chrono::Utc::now().timestamp_millis();
    Some(workspacer_kernel::sidebar::status::quiet(since, now))
}

/// What `row` waits for, as lines to show.
pub(super) fn wanted(row: &Value) -> String {
    if let (State::NeedsSite, Some(site)) = (
        State::of(row, &Value::Null),
        row["browserAsk"]["site"].as_str(),
    ) {
        return format!(
            "  Open {} in its browser? Answer in the desktop app\n",
            transcript::line(site, 200)
        );
    }
    let Some(questions) = row["pendingQuestions"].as_array() else {
        let pending = &row["pendingApproval"];
        let name = pending["toolName"].as_str().unwrap_or("a tool");
        return format!("  {}\n", transcript::tool(name, &pending["toolInput"]));
    };
    let mut out = String::new();
    for question in questions {
        let asked = question["question"]
            .as_str()
            .or(question["header"].as_str())
            .unwrap_or("");
        out.push_str(&format!("  {}\n", transcript::line(asked, 400)));
        for (at, option) in question["options"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let label = option["label"].as_str().or(option.as_str()).unwrap_or("");
            out.push_str(&format!(
                "    {}. {}\n",
                at + 1,
                transcript::line(label, 200)
            ));
        }
    }
    out
}
/// [`wanted`], and the commands that settle it. `printed`: its transcript is
/// on the screen above, a waiting plan with it.
fn request(row: &Value, short: &str, printed: bool) -> String {
    let mut out = wanted(row);
    if State::of(row, &Value::Null) == State::NeedsSite && row["browserAsk"]["site"].is_string() {
        return out;
    }
    if let Some(questions) = row["pendingQuestions"].as_array() {
        let each = vec!["ANSWER"; questions.len().max(1)].join(" ");
        out.push_str(&format!("  workspacer answer {short} {each}\n"));
        return out;
    }
    let pending = &row["pendingApproval"];
    let plan = transcript::plan(
        pending["toolName"].as_str().unwrap_or(""),
        &pending["toolInput"],
    );
    if plan.is_some() && !printed {
        out.push_str(&format!("  workspacer logs {short}   to read it\n"));
    }
    let reason = if plan.is_some() {
        "WHAT TO CHANGE"
    } else {
        "REASON"
    };
    out.push_str(&format!(
        "  workspacer approve {short}   or   workspacer deny {short} {reason}\n"
    ));
    for (at, option) in pending["alwaysOptions"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        out.push_str(&format!(
            "  workspacer approve {short} --always={}   {}\n",
            at + 1,
            transcript::line(option["label"].as_str().unwrap_or(""), 200)
        ));
    }
    out
}
fn say(err: &mut dyn Write, outcome: &Outcome, short: &str) -> Result<()> {
    match outcome {
        Outcome::Finished => {}
        Outcome::Failed(why) => writeln!(err, "{short} failed: {}", transcript::line(why, 400))?,
        Outcome::NeedsYou(row) => {
            let state = State::of(row, &Value::Null).words();
            write!(err, "{short} {state}:\n{}", request(row, short, false))?;
        }
        Outcome::TimedOut => writeln!(err, "{short} is still working; stopped waiting for it")?,
    }
    Ok(())
}
/// Wait for the turn and print its reply: the end of `run --wait` and
/// `send --wait`. `about` is what `--json` says of the session.
#[allow(clippy::too_many_arguments)]
async fn finish(
    args: &CommandLine,
    target: &Target,
    mut turn: Turn,
    short: &str,
    deadline: Option<Instant>,
    mut about: Value,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32> {
    let mut watch = Watch::open(target, None).await?;
    let outcome = turn.finish(&mut watch, deadline).await?;
    let text = match outcome {
        Outcome::Finished => turn.reply.take(),
        _ => None,
    };
    watch.close();
    if args.json {
        about["outcome"] = outcome.word().into();
        about["reply"] = json!(text);
        match &outcome {
            Outcome::Failed(why) => about["error"] = json!(why),
            Outcome::NeedsYou(row) => {
                for key in ["pendingApproval", "pendingQuestions", "pendingRequestId"] {
                    about[key] = row[key].clone();
                }
            }
            _ => {}
        }
        print_json(out, &about)?;
    } else if let Some(text) = &text {
        writeln!(out, "{}", transcript::clean(text).trim_end())?;
    }
    say(err, &outcome, short)?;
    Ok(outcome.code())
}

pub(super) async fn run(
    args: &CommandLine,
    run: &RunArgs,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32> {
    if run.timeout.is_some() && !run.wait && !run.follow {
        return Err(stop(exit::USAGE, "--timeout goes with --wait or --follow"));
    }
    let message = prompt(&run.prompt, "prompt")?;
    let Asked {
        target,
        turn,
        short,
        about,
        began,
    } = launch(args, run, &message, err).await?;
    let deadline = run.timeout.map(|timeout| began + timeout);
    if run.follow {
        return follow(args, &target, turn, &short, None, false, deadline, out, err).await;
    }
    if run.wait {
        return finish(args, &target, turn, &short, deadline, about, out, err).await;
    }
    if args.json {
        print_json(out, &about)?;
    } else {
        writeln!(out, "{short}")?;
    }
    Ok(0)
}
/// A message an agent was given, and the turn that answers it.
pub(super) struct Asked {
    pub target: Target,
    pub turn: Turn,
    /// The agent's id as shown.
    pub short: String,
    /// What `--json` says of the session.
    pub about: Value,
    /// When there was a hub to ask: a time limit counts from here.
    pub began: Instant,
}
/// Start an agent on `message`: every launch from the command line or from
/// `workspacer mcp`. `err` is told what the user should know of it.
pub(super) async fn launch<W: Write + ?Sized>(
    args: &CommandLine,
    run: &RunArgs,
    message: &str,
    err: &mut W,
) -> Result<Asked> {
    let message_uuid = uuid::Uuid::new_v4().to_string();
    let given = run.provider.as_deref();
    let (given, acp) = match given.and_then(|given| given.split_once(':')) {
        Some(("acp", id)) if !id.is_empty() => (Some("acp"), Some(id)),
        _ => (given, None),
    };
    // Proposed here, so a launch whose answer is lost can still be named.
    let id = uuid::Uuid::new_v4().to_string();
    let mut params = json!({
        "provider":given,"transport":"stream","message":message,"sessionId":id,
        "messageUuid":message_uuid,
    });
    if let Some(acp) = acp {
        params["acpAgent"] = acp.into();
    }
    // Before a hub is started for nothing.
    if let (Some(mode), Some(given)) = (run.permission_mode, given) {
        mode.apply(given, &mut params)?;
    }
    for (key, value) in [("model", &run.model), ("effort", &run.effort)] {
        if let Some(value) = value {
            params[key] = json!(value);
        }
    }
    match run.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
        Some(name) => params["label"] = name.into(),
        None => params["autoTitle"] = true.into(),
    }
    if run.worktree {
        params["worktree"] = true.into();
        params["requireWorktree"] = true.into();
        if let Some(base) = &run.base {
            params["worktreeBase"] = json!(base);
        }
    }
    let target = match target::find(args).await? {
        Some(target) => target,
        None if run.no_start => target::require(args).await?,
        None => {
            // Before a hub is started for nothing.
            directory(run.cwd.as_ref(), true)?;
            writeln!(err, "No hub is running; starting one in the background…")?;
            let target = background::start_default(args, run.allow_new_token).await?;
            writeln!(
                err,
                "Background hub ready at {}. `workspacer shutdown` stops it",
                target.url
            )?;
            background::hint_link(&mut *err)?;
            target
        }
    };
    params["cwd"] = directory(run.cwd.as_ref(), target.local())?.into();
    if let Some(session) = &target.session {
        params["parentSessionId"] = session.as_str().into();
    }
    if target.kind == Kind::Desktop {
        writeln!(
            err,
            "Using the desktop app's hub: the agent pauses when the app quits"
        )?;
    }
    let began = Instant::now();
    let client = target.connect().await?;
    if let Some(profile) = &run.profile {
        params["profileId"] = find_profile(&client, profile).await?.into();
    }
    let provider = match given {
        Some(given) => given.to_owned(),
        None => crate::mcp::spawn::provider_for(&client, methods::LAUNCH_SPAWN, &params)
            .await
            .unwrap_or_else(|| "claude".into()),
    };
    params["provider"] = json!(provider);
    if let Some(mode) = run.permission_mode.filter(|_| given.is_none()) {
        mode.apply(&provider, &mut params)?;
    }
    let receipt = match crate::mcp::spawn::call(&client, methods::LAUNCH_SPAWN, params).await {
        Ok(receipt) => receipt,
        Err(error) if format!("{error:#}").contains("provider executable not found") => {
            return Err(stop(
                exit::FAILED,
                format!(
                    "the agent was not started: {provider} is not installed where the hub runs, or not on its PATH"
                ),
            ));
        }
        // The hub's answer never came: it may have acted.
        Err(error) if format!("{error:#}").contains("outcome is unknown") => {
            return Err(stop(
                exit::FAILED,
                format!(
                    "{error:#}. The agent may be running as {id}; look with `workspacer ps` before trying again"
                ),
            ));
        }
        Err(error) => return Err(error.context("the agent was not started")),
    };
    let id = crate::services::launch::receipt::SpawnReceipt::read(&receipt)
        .session()
        .unwrap_or(&id)
        .to_owned();
    let allocated = receipt["worktree"]["allocated"] == true;
    let based = run.base.is_none() || receipt["worktree"]["base"]["commit"].is_string();
    if run.worktree && !(allocated && based) {
        // A hub that does not know `requireWorktree`, or `worktreeBase`.
        let stopped = signal(&client, &id, "SIGTERM", None).await;
        let why = receipt["worktree"]["error"]
            .as_str()
            .unwrap_or(match allocated {
                true => "this hub is too old for --base",
                false => "no reason given",
            });
        return Err(stop(
            exit::FAILED,
            format!(
                "no worktree could be made ({why}), so the agent {}",
                if stopped.is_ok() {
                    "was stopped"
                } else {
                    "should not run, but could not be stopped; check it with `workspacer ps`"
                }
            ),
        ));
    }
    let (all, open) = tokio::join!(rows(&client), open_set(&client));
    let all = all.unwrap_or_default();
    let row = all
        .iter()
        .find(|row| id_of(row) == id)
        .cloned()
        .unwrap_or_default();
    client.close();
    let short = short(&id, &all).to_owned();
    let model = row["settings"]["model"].as_str().unwrap_or("default model");
    let cwd = receipt["worktree"]["executionCwd"]
        .as_str()
        .or(row["cwd"].as_str())
        .unwrap_or("");
    writeln!(
        err,
        "{short}  {provider} · {model} · {}{}",
        permission(&row),
        match receipt["worktree"]["branch"].as_str() {
            Some(branch) => format!(" · branch {branch}"),
            None => String::new(),
        }
    )?;
    if receipt["worktree"]["allocated"] == true {
        writeln!(err, "{cwd}")?;
        let base = &receipt["worktree"]["base"];
        if let Some(commit) = base["commit"].as_str() {
            let commit: String = commit.chars().take(7).collect();
            let from = match base["name"].as_str() {
                Some(name) => format!("{name} ({commit})"),
                None => commit,
            };
            writeln!(err, "Starting from {}", transcript::line(&from, 200))?;
        }
        if let Some(note) = base["note"].as_str() {
            writeln!(err, "Note: {}", transcript::line(note, 400))?;
        }
    }
    if let Some(name) = &run.name
        && let Some(other) = named(name, &all)
            .into_iter()
            .find(|row| id_of(row) != id && !State::of(row, &open).over())
    {
        writeln!(
            err,
            "{name:?} is also the name of {} ({}); the name now means this one",
            self::short(id_of(other), &all),
            State::of(other, &open).words()
        )?;
    }
    let failed = &receipt["worktree"]["setup"]["failed"];
    if failed.is_object() {
        writeln!(
            err,
            "The worktree's setup failed: {}",
            transcript::line(failed["error"].as_str().unwrap_or("see the hub's log"), 400)
        )?;
    }
    let about = json!({
        "sessionId":id,"shortId":short,"hub":target.url,"provider":provider,
        "model":row["settings"]["model"],"permissionMode":permission(&row),
        "cwd":cwd,"worktree":receipt["worktree"],"parentSessionId":target.session,
    });
    Ok(Asked {
        turn: Turn::new(&id).to(message, &message_uuid),
        target,
        short,
        about,
        began,
    })
}
/// Where the agent works, as the hub is told it.
fn directory(given: Option<&PathBuf>, local: bool) -> Result<String> {
    let path = match given {
        Some(path) if local => {
            let path = std::path::absolute(path)?;
            if !path.is_dir() {
                return Err(stop(
                    exit::USAGE,
                    format!("{} is not a directory", path.display()),
                ));
            }
            path
        }
        // Another machine's: only that hub can say whether it exists.
        Some(path) => path.clone(),
        None if local => std::env::current_dir()?,
        None => {
            return Err(stop(
                exit::USAGE,
                "the hub is on another machine: say which directory there with --cwd",
            ));
        }
    };
    path.into_os_string()
        .into_string()
        .map_err(|_| stop(exit::USAGE, "the directory's name is not Unicode"))
}
async fn find_profile(client: &Client, wanted: &str) -> Result<String> {
    let list = client.call(methods::PROFILES_LIST, json!({})).await?;
    let list = list
        .as_array()
        .or_else(|| list["profiles"].as_array())
        .cloned()
        .unwrap_or_default();
    let text = |row: &Value, key: &str| row[key].as_str().unwrap_or("").to_owned();
    let mut found = list.iter().filter(|row| {
        text(row, "id") == wanted || text(row, "name").to_lowercase() == wanted.to_lowercase()
    });
    match (found.next(), found.next()) {
        (Some(row), None) => Ok(text(row, "id")),
        (None, _) => {
            let names: Vec<String> = list.iter().map(|row| text(row, "name")).collect();
            Err(stop(
                exit::USAGE,
                if names.is_empty() {
                    format!("no profile {wanted:?}: the hub has none")
                } else {
                    format!("no profile {wanted:?}; the hub has {}", names.join(", "))
                },
            ))
        }
        _ => Err(stop(
            exit::USAGE,
            format!("more than one profile is called {wanted:?}; use its id"),
        )),
    }
}

/// A row's time, in milliseconds: it comes as a number or as text.
fn millis(at: &Value) -> Option<i64> {
    at.as_i64()
        .or_else(|| at.as_f64().map(|ms| ms as i64))
        .or_else(|| {
            chrono::DateTime::parse_from_rfc3339(at.as_str()?)
                .ok()
                .map(|at| at.timestamp_millis())
        })
}
/// Seconds since `row` last did something.
fn quiet_for(row: &Value) -> Option<i64> {
    let ms = millis(&row["lastActivity"])?;
    Some((chrono::Utc::now().timestamp_millis() - ms).max(0) / 1000)
}
pub(super) fn ago(seconds: i64) -> String {
    match seconds {
        ..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        3600..86_400 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86_400),
    }
}
/// The sessions `ps` lists: what needs you, then what works, then the rest;
/// the latest first. `all`: ended ones too.
pub(super) fn shown<'a>(listed: &'a [Value], open: &Value, all: bool) -> Vec<(&'a Value, State)> {
    let mut shown: Vec<(&Value, State)> = listed
        .iter()
        .map(|row| (row, State::of(row, open)))
        // A crashed one is over, but nobody has been told.
        .filter(|(row, state)| {
            all || !state.over() || state.left(row).is_some_and(|turn| turn.outcome.needs_you())
        })
        .collect();
    shown.sort_by_key(|(row, state)| {
        let rank = match state {
            _ if state.needs_you() => 0,
            _ if state.left(row).is_some_and(|turn| turn.outcome.needs_you()) => 0,
            State::Starting | State::Working => 1,
            State::Idle => 2,
            State::Paused => 3,
            _ => 4,
        };
        (rank, quiet_for(row).unwrap_or(i64::MAX))
    });
    shown
}
/// The machines that are linked to this hub. Their sessions are not in its
/// lists.
async fn linked(client: &Client) -> Vec<String> {
    let peers = client.call("federation.peers", json!({})).await;
    let peers = peers.ok().and_then(|peers| peers.as_array().cloned());
    let names = peers.into_iter().flatten().filter_map(|peer| {
        let name = transcript::line(peer["name"].as_str()?, 40);
        (!name.is_empty()).then_some(name)
    });
    names.collect()
}

pub(super) async fn ps(args: &CommandLine, all: bool, out: &mut dyn Write) -> Result<i32> {
    let target = target::require(args).await?;
    let client = target.connect().await?;
    let (listed, open) = tokio::join!(rows(&client), open_set(&client));
    let listed = match (listed?, all) {
        (listed, true) => with_older(&client, listed).await?,
        (listed, false) => listed,
    };
    let linked = match args.json {
        true => Vec::new(),
        false => linked(&client).await,
    };
    client.close();
    let shown = shown(&listed, &open, all);
    if args.json {
        let rows = shown
            .iter()
            .map(|(row, state)| {
                let mut row = (*row).clone();
                let short = short(id_of(&row), &listed).to_owned();
                row["shortId"] = short.into();
                row["state"] = says(*state, &row).replace(' ', "-").into();
                row
            })
            .collect();
        print_json(out, &Value::Array(rows))?;
        return Ok(0);
    }
    let mut table = vec![
        [
            "ID",
            "STATE",
            "NAME",
            "PROVIDER",
            "PERMISSIONS",
            "ACTIVE",
            "DIRECTORY",
        ]
        .map(str::to_owned),
    ];
    let home = directories::UserDirs::new().map(|dirs| dirs.home_dir().display().to_string());
    for (row, state) in &shown {
        let cwd = transcript::clean(row["cwd"].as_str().unwrap_or(""));
        let cwd = match home.as_deref().and_then(|home| cwd.strip_prefix(home)) {
            Some(rest) if target.local() && (rest.is_empty() || rest.starts_with('/')) => {
                format!("~{rest}")
            }
            _ => cwd,
        };
        let dash = |text: String| if text.is_empty() { "-".into() } else { text };
        table.push([
            short(id_of(row), &listed).to_owned(),
            says(*state, row).to_owned(),
            dash(name_of(row)),
            dash(transcript::line(row["provider"].as_str().unwrap_or(""), 20)),
            dash(permission(row).to_owned()),
            quiet_for(row).map_or("-".into(), ago),
            cwd,
        ]);
    }
    let widths: Vec<usize> = (0..table[0].len())
        .map(|column| {
            table
                .iter()
                .map(|row| row[column].chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    for (at, row) in table.iter().enumerate() {
        let line: Vec<String> = row
            .iter()
            .zip(&widths)
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect();
        writeln!(out, "{}", line.join("  ").trim_end())?;
        let Some((row, state)) = at.checked_sub(1).map(|at| &shown[at]) else {
            continue;
        };
        if state.needs_you() {
            write!(out, "{}", request(row, short(id_of(row), &listed), false))?;
        } else if let Some(why) = state.left(row).and_then(|turn| turn.reason) {
            writeln!(out, "  {}", transcript::line(&why, 200))?;
        }
        if let Some(stuck) = stuck(row, *state, short(id_of(row), &listed)) {
            writeln!(out, "  {stuck}")?;
        }
        if row["queueHeld"].is_object()
            && let Some(held) = held(row)
        {
            writeln!(out, "  {held}")?;
        }
    }
    if !linked.is_empty() {
        writeln!(out, "Not listed: the sessions on {}.", linked.join(", "))?;
    }
    Ok(0)
}

/// The messages with these words, the best match first, and what was not
/// searched on `err`.
pub(super) async fn search(
    args: &CommandLine,
    search: &SearchArgs,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32> {
    let target = target::require(args).await?;
    let query = search.words.join(" ");
    let params = json!({"query": query, "limit": search.limit, "linked": true});
    let reply = super::admin::ask(&target, methods::SESSIONS_SEARCH, params).await?;
    if args.json {
        print_json(out, &reply)?;
        return Ok(0);
    }
    let text = |value: &Value| transcript::line(value.as_str().unwrap_or(""), 60);
    let hits = reply["results"].as_array().map_or(&[][..], Vec::as_slice);
    for hit in hits {
        let place = [&hit["hub"], &hit["title"]].map(text);
        let day = hit["timestamp"].as_str().and_then(|at| at.get(..10));
        let mut about = vec![text(&hit["session_id"])];
        about.extend(day.map(transcript::clean));
        about.push(text(&hit["kind"]));
        about.extend(place.into_iter().filter(|part| !part.is_empty()));
        if hit["agent_id"].is_string() {
            about.push(format!("subagent {}", text(&hit["agent_id"])));
        }
        if hit["more"] == true {
            about.push("more in this chat".into());
        }
        writeln!(out, "{}", about.join("  "))?;
        let said = hit["snippet"].as_str().unwrap_or("");
        writeln!(out, "    {}", transcript::line(said, 400))?;
    }
    let missing = Reach::of(&reply).missing("searched");
    if reply["truncated"] == true {
        writeln!(
            err,
            "There are more: -n lists up to 100, and more words find fewer."
        )?;
    } else if hits.is_empty() && Words::new(&query).is_enough() {
        writeln!(err, "Nothing found.")?;
    }
    if let Some(missing) = missing {
        writeln!(err, "{}", transcript::clean(&missing))?;
    }
    Ok(0)
}
pub(super) async fn logs(
    args: &CommandLine,
    logs: &LogsArgs,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32> {
    let target = target::require(args).await?;
    let picked = pick(&target, &logs.agent).await?;
    picked.client.close();
    let id = id_of(&picked.row).to_owned();
    if logs.follow {
        return follow(
            args,
            &target,
            Turn::new(&id),
            &picked.short,
            logs.tail,
            logs.full,
            None,
            out,
            err,
        )
        .await;
    }
    let mut watch = Watch::open(&target, None).await?;
    if logs.last {
        let text = last_reply(watch.conversation(&id, None).await?);
        let last = State::of(&picked.row, &Value::Null).left(&picked.row);
        let failed = last.filter(|turn| turn.outcome.fell_short());
        let failed = failed.map(|turn| transcript::line(turn.why(), 400));
        if args.json {
            let mut said = json!({"sessionId":id,"reply":text});
            if let Some(why) = failed {
                said["turnFailed"] = why.into();
            }
            print_json(out, &said)?;
            return Ok(0);
        }
        let failed = failed.map(|why| format!("{}'s last turn failed: {why}", picked.short));
        let Some(text) = text else {
            let none = || format!("{} has not replied to its last message", picked.short);
            return Err(stop(exit::FAILED, failed.unwrap_or_else(none)));
        };
        writeln!(out, "{}", transcript::clean(&text).trim_end())?;
        if let Some(failed) = failed {
            writeln!(err, "{failed}")?;
        }
        return Ok(0);
    }
    let read = watch.whole_conversation(&id).await?;
    watch.close();
    let items = tail(&read, logs.tail, args.json);
    if args.json {
        for item in items {
            print_json(out, item)?;
        }
        return Ok(0);
    }
    let mut printer = Printer::new(logs.full);
    let text = printer.print(items);
    write!(out, "{text}{}", printer.end())?;
    let state = State::of(&picked.row, &Value::Null);
    if state.needs_you() {
        write!(
            err,
            "{}:\n{}",
            state.words(),
            request(&picked.row, &picked.short, true)
        )?;
    }
    Ok(0)
}
/// The last `count` entries of `read`. Text shows nothing of one beside the
/// turns, as a file that changed, so unless `all` count, those do not.
fn tail(read: &Value, count: Option<u32>, all: bool) -> &[Value] {
    let items = read["items"].as_array().map_or(&[][..], Vec::as_slice);
    let Some(count) = count else { return items };
    let shown = |item: &Value| all || !is_beside(item["kind"].as_str().unwrap_or_default());
    let mut counted = (0..items.len()).rev().filter(|at| shown(&items[*at]));
    let start = match (count as usize).checked_sub(1) {
        Some(before) => counted.nth(before).unwrap_or(0),
        None => items.len(),
    };
    &items[start..]
}
/// How `read` goes on from the read before it.
#[derive(Debug, PartialEq)]
enum GoesOn {
    Here,
    /// From another start: some of what was said before may have another
    /// number now, or come again, also when `read` ends before that.
    Anew,
    /// The same, of an engine that gives entries no numbers: nobody can tell
    /// what of it is new.
    Unnumbered,
}
/// How `read` goes on from one that ended at `seen` in `epoch`. A new agent has
/// no transcript at first, so no epoch either: what comes after that is its
/// first entries.
fn goes_on(seen: Option<u64>, epoch: &Value, read: &Value) -> GoesOn {
    let Some(seen) = seen.filter(|seen| *seen > 0 && read["epoch"] != *epoch) else {
        return GoesOn::Here;
    };
    if read["item_ids"].is_array() {
        GoesOn::Anew
    } else if read["seq"].as_u64().unwrap_or(0) < seen {
        GoesOn::Unnumbered
    } else {
        GoesOn::Here
    }
}
/// Print the transcript as it is written, until the turn ends.
#[allow(clippy::too_many_arguments)]
async fn follow(
    args: &CommandLine,
    target: &Target,
    mut turn: Turn,
    short: &str,
    count: Option<u32>,
    full: bool,
    deadline: Option<Instant>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32> {
    let id = &turn.id.clone();
    let mut watch = Watch::open(target, Some(id)).await?;
    let mut printer = Printer::new(full);
    let mut seen: Option<u64> = None;
    let mut epoch = Value::Null;
    let mut had = Had::default();
    // Entries after `seen` already printed (`--json`), if they have no ids.
    let mut printed = 0;
    // The request already shown: someone may settle it anywhere.
    let mut asked = Value::Null;
    loop {
        // The state first: what the turn said is then certainly in the read.
        let outcome = turn.look(&mut watch).await?;
        let mut read = watch.conversation(id, seen).await?;
        if seen.is_none() {
            had.begin(&read);
        }
        if read["epoch"] != epoch {
            printed = 0;
        }
        match goes_on(seen, &epoch, &read) {
            GoesOn::Here => {}
            GoesOn::Anew => {
                read = watch.conversation(id, None).await?;
                had.begun_anew(&read);
            }
            // Nothing is repeated.
            GoesOn::Unnumbered => read["items"] = json!([]),
        }
        let count = count.filter(|_| seen.is_none() && printed == 0);
        let items = tail(&read, count, args.json);
        // Entries before those, which the count leaves out.
        let all = tail(&read, None, true);
        let left_out = all.len() - items.len();
        let id_of = |nth: usize| ids(&read).get(nth).and_then(Value::as_u64);
        for (nth, item) in all.iter().take(left_out).enumerate() {
            had.get(id_of(nth), item);
        }
        let numbered = (left_out..).map(id_of).zip(items);
        if args.json {
            // Whole entries only, and the last one may still be growing. The
            // place in the transcript stays before it, so it is read again.
            let whole = items.len() - usize::from(outcome.is_none() && !items.is_empty());
            for (id, item) in numbered.take(whole).skip(printed) {
                if had.get(id, item) != Before::All {
                    print_json(out, item)?;
                }
            }
            if whole == items.len() {
                seen = read["seq"].as_u64().or(seen);
                printed = 0;
            } else if let Some(next) = id_of(left_out + whole) {
                seen = Some(next - 1);
                printed = 0;
            } else {
                printed = printed.max(whole);
            }
        } else {
            let mut text = String::new();
            for (id, item) in numbered {
                match had.get(id, item) {
                    Before::Nothing => printer.item(&mut text, item),
                    Before::Part(before) => printer.go_on(&mut text, item, &before),
                    Before::All => {}
                }
            }
            write!(out, "{text}")?;
            seen = read["seq"].as_u64().or(seen);
        }
        epoch = read["epoch"].clone();
        out.flush()?;
        match outcome {
            Some(Outcome::NeedsYou(row)) => {
                if asked != row["pendingRequestId"] || asked.is_null() {
                    write!(out, "{}", if args.json { "" } else { printer.end() })?;
                    let state = State::of(&row, &Value::Null).words();
                    write!(err, "{short} {state}:\n{}", request(&row, short, true))?;
                    asked = match &row["pendingRequestId"] {
                        Value::Null => true.into(),
                        id => id.clone(),
                    };
                }
            }
            Some(outcome) => {
                write!(out, "{}", if args.json { "" } else { printer.end() })?;
                say(err, &outcome, short)?;
                watch.close();
                return Ok(outcome.code());
            }
            None => {}
        }
        if deadline.is_some_and(|at| Instant::now() >= at) {
            write!(out, "{}", if args.json { "" } else { printer.end() })?;
            say(err, &Outcome::TimedOut, short)?;
            return Ok(exit::TIMED_OUT);
        }
        watch.changed(deadline).await;
    }
}

pub(super) async fn send(
    args: &CommandLine,
    send: &SendArgs,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32> {
    let text = prompt(&send.text, "message")?;
    let target = target::require(args).await?;
    let picked = pick(&target, &send.agent).await?;
    let deadline = deadline(send.timeout);
    let Asked {
        target,
        turn,
        short,
        about,
        ..
    } = message(target, picked, &text, send.now, send.wait, err).await?;
    if send.wait {
        return finish(args, &target, turn, &short, deadline, about, out, err).await;
    }
    if args.json {
        print_json(out, &about)?;
    } else {
        writeln!(out, "Sent to {short}")?;
    }
    Ok(0)
}
/// Send `text` to the session `picked`. `now` interrupts it first; `wait`:
/// its answer will be waited for.
pub(super) async fn message<W: Write + ?Sized>(
    target: Target,
    picked: Picked,
    text: &str,
    now: bool,
    wait: bool,
    err: &mut W,
) -> Result<Asked> {
    let began = Instant::now();
    let Picked { client, row, short } = picked;
    let id = id_of(&row).to_owned();
    if target.session.as_deref() == Some(&id) {
        return Err(stop(exit::FAILED, "an agent cannot message itself"));
    }
    let before = if wait {
        client
            .call(
                methods::SESSIONS_CONVERSATION,
                json!({"sessionId":id,"limit":1}),
            )
            .await?
    } else {
        Value::Null
    };
    let uuid = uuid::Uuid::new_v4().to_string();
    let mut params = json!({"sessionId":id,"text":text,"messageUuid":uuid});
    match &target.session {
        Some(session) => params["fromSessionId"] = session.as_str().into(),
        // The user typed it, so it also wakes an agent their hub paused.
        None => params["resumePaused"] = true.into(),
    }
    if now {
        params["delivery"] = "now".into();
    }
    let sent = client
        .call_with_timeout(
            methods::SESSIONS_SEND_MESSAGE,
            params,
            crate::protocol::provider_timeout(
                methods::SESSIONS_SEND_MESSAGE,
                crate::protocol::CALL_BUDGET,
            ),
        )
        .await
        .map_err(|error| {
            let state = State::of(&row, &Value::Null);
            if matches!(state, State::Ended | State::Failed) {
                error.context(format!(
                    "{short} has ended and cannot be messaged; `workspacer resume {short}` starts it again"
                ))
            } else {
                error.context(format!("the message to {short} was not confirmed"))
            }
        })?;
    client.close();
    // A replaced session's messages go to its successor.
    let id = sent["sessionId"].as_str().unwrap_or(&id).to_owned();
    if sent["resumed"] == true {
        writeln!(err, "{short} was paused; resumed with this message")?;
    }
    let about = json!({"sessionId":id,"shortId":short,"resumed":sent["resumed"] == true});
    Ok(Asked {
        turn: Turn::new(&id).after(&before).to(text, &uuid),
        target,
        short,
        about,
        began,
    })
}

/// How long a resumed session may take to show as running.
const SHOWN_BUDGET: Duration = Duration::from_secs(10);

/// Start a paused or ended agent again: the same session, on the settings it
/// was launched with.
pub(super) async fn resume(
    args: &CommandLine,
    resume: &ResumeArgs,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32> {
    let text = match resume.text[..] {
        [] => None,
        _ => Some(prompt(&resume.text, "message")?),
    };
    let target = target::require(args).await?;
    let Picked { client, row, short } = pick(&target, &resume.agent).await?;
    let id = id_of(&row).to_owned();
    if !matches!(
        State::of(&row, &Value::Null),
        State::Paused | State::Ended | State::Failed
    ) {
        return Err(stop(
            exit::FAILED,
            format!("{short} is running; use `workspacer send {short}` to message it"),
        ));
    }
    let deadline = deadline(resume.timeout);
    let mut params = crate::services::sessions::service::resume_params(&id, &row);
    let mut turn = Turn::new(&id);
    if let Some(text) = &text {
        let uuid = uuid::Uuid::new_v4().to_string();
        params["message"] = text.as_str().into();
        params["messageUuid"] = uuid.as_str().into();
        let before = client
            .call(
                methods::SESSIONS_CONVERSATION,
                json!({"sessionId":id,"limit":1}),
            )
            .await?;
        turn = Turn::new(&id).after(&before).to(text, &uuid);
    }
    client
        .call_with_timeout(
            methods::LAUNCH_SPAWN,
            params,
            crate::protocol::provider_timeout(methods::LAUNCH_SPAWN, crate::protocol::CALL_BUDGET),
        )
        .await
        .map_err(|error| error.context(format!("{short} was not confirmed to have resumed")))?;
    shown_running(async || {
        client
            .call(methods::SESSIONS_SNAPSHOT, json!({"sessionId":id}))
            .await
    })
    .await;
    client.close();
    let about = json!({"sessionId":id,"shortId":short,"resumed":true});
    if resume.wait {
        return finish(args, &target, turn, &short, deadline, about, out, err).await;
    }
    if args.json {
        print_json(out, &about)?;
    } else {
        writeln!(out, "Resumed {short}")?;
    }
    Ok(0)
}

/// Read a resumed session's row until it no longer says stopped. The hub can
/// confirm the resume a moment before its row shows it, and by that row the
/// next command, or the wait for the answer, would take it for ended. One that
/// stopped again at once says so after `SHOWN_BUDGET`.
async fn shown_running(mut row: impl AsyncFnMut() -> Result<Value>) {
    let _ = tokio::time::timeout(SHOWN_BUDGET, async {
        while matches!(
            row().await.map(|row| State::of(&row, &Value::Null)),
            Ok(State::Paused | State::Ended | State::Failed)
        ) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
}

pub(super) async fn wait(
    args: &CommandLine,
    wait: &WaitArgs,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32> {
    let target = target::require(args).await?;
    let client = target.connect().await?;
    let (listed, open) = tokio::join!(rows(&client), open_set(&client));
    client.close();
    let listed = listed?;
    let deadline = deadline(wait.timeout);
    let mut turns: Vec<(Turn, String)> = Vec::new();
    for reference in &wait.agents {
        let row = resolve(reference, &listed, &open)?;
        let id = id_of(&row);
        if target.session.as_deref() == Some(id) {
            return Err(stop(exit::FAILED, "an agent cannot wait for itself"));
        }
        if !turns.iter().any(|(turn, _)| turn.id == id) {
            turns.push((Turn::new(id), short(id, &listed).to_owned()));
        }
    }
    let mut watch = Watch::open(&target, None).await?;
    let mut codes = Vec::new();
    let mut report = |turn: &Turn, short: &str, outcome: Outcome| -> Result<()> {
        if args.json {
            let mut line = json!({"sessionId":turn.id,"shortId":short,"outcome":outcome.word()});
            if let Outcome::Failed(why) = &outcome {
                line["error"] = json!(why);
            }
            print_json(out, &line)?;
        } else {
            writeln!(out, "{short}  {}", outcome.word().replace('-', " "))?;
        }
        out.flush()?;
        say(err, &outcome, short)?;
        codes.push(outcome.code());
        Ok(())
    };
    loop {
        let mut going = Vec::new();
        for (mut turn, short) in turns {
            match turn.look(&mut watch).await? {
                Some(outcome) => report(&turn, &short, outcome)?,
                None => going.push((turn, short)),
            }
        }
        turns = going;
        if turns.is_empty() {
            break;
        }
        if deadline.is_some_and(|at| Instant::now() >= at) {
            for (turn, short) in &turns {
                report(turn, short, Outcome::TimedOut)?;
            }
            break;
        }
        watch.changed(deadline).await;
    }
    watch.close();
    Ok(worst(codes))
}

/// The session `reference` names, with a request `wanted` can settle.
async fn pending(args: &CommandLine, reference: &str, wanted: State) -> Result<(Picked, Value)> {
    let target = target::require(args).await?;
    let picked = pick(&target, reference).await?;
    if target.session.as_deref() == Some(id_of(&picked.row)) {
        return Err(stop(
            exit::FAILED,
            "an agent cannot settle its own request; that is for the user or its parent",
        ));
    }
    let state = State::of(&picked.row, &Value::Null);
    if state != wanted {
        let hint = match state {
            State::NeedsAnswer => format!("; use `workspacer answer {}`", picked.short),
            State::NeedsApproval => {
                format!("; use `workspacer approve {0}` or `deny {0}`", picked.short)
            }
            _ => String::new(),
        };
        let what = if wanted == State::NeedsAnswer {
            "an answer"
        } else {
            "an approval"
        };
        return Err(stop(
            exit::FAILED,
            format!(
                "{} is not waiting for {what} (state: {}){hint}",
                picked.short,
                // As `ps` says it.
                State::of(&picked.row, &open_set(&picked.client).await).says(&picked.row)
            ),
        ));
    }
    let request = picked.row["pendingRequestId"].clone();
    Ok((picked, request))
}
/// Names the request it settles, so it can never land on a newer one.
fn addressed(row: &Value, request: &Value) -> Value {
    let mut params = json!({"sessionId":id_of(row)});
    if request.is_string() {
        params["requestId"] = request.clone();
    }
    params
}
async fn settle(
    args: &CommandLine,
    picked: &Picked,
    method: &str,
    params: Value,
    said: &str,
    out: &mut dyn Write,
) -> Result<i32> {
    let result = picked.client.call(method, params).await;
    picked.client.close();
    result?;
    if args.json {
        print_json(
            out,
            &json!({"ok":true,"sessionId":id_of(&picked.row),"shortId":picked.short}),
        )?;
    } else {
        writeln!(out, "{said}")?;
    }
    Ok(0)
}
fn asked_for(row: &Value) -> String {
    let pending = &row["pendingApproval"];
    transcript::tool(
        pending["toolName"].as_str().unwrap_or("the request"),
        &pending["toolInput"],
    )
}
pub(super) async fn approve(
    args: &CommandLine,
    approve: &ApproveArgs,
    out: &mut dyn Write,
) -> Result<i32> {
    let (picked, request) = pending(args, &approve.agent, State::NeedsApproval).await?;
    let mut params = addressed(&picked.row, &request);
    params["decision"] = "yes".into();
    let mut said = format!("Approved for {}: {}", picked.short, asked_for(&picked.row));
    if let Some(number) = approve.always {
        let options = &picked.row["pendingApproval"]["alwaysOptions"];
        let Some(option) = number.checked_sub(1).and_then(|at| options.get(at)) else {
            return Err(stop(
                exit::USAGE,
                match options.as_array().map_or(0, Vec::len) {
                    0 => "this request offers no \"always allow\" choice; approve it without --always".into(),
                    n => format!("this request offers {n} \"always allow\" choice(s); `workspacer ps` shows them"),
                },
            ));
        };
        params["alwaysOption"] = option["id"].clone();
        said.push_str(&format!(
            "\nFrom now on: {}",
            transcript::line(option["label"].as_str().unwrap_or(""), 200)
        ));
    }
    settle(args, &picked, methods::SESSIONS_APPROVE, params, &said, out).await
}
pub(super) async fn deny(
    args: &CommandLine,
    agent: &str,
    reason: &[String],
    out: &mut dyn Write,
) -> Result<i32> {
    let (picked, request) = pending(args, agent, State::NeedsApproval).await?;
    let mut params = addressed(&picked.row, &request);
    params["decision"] = "no".into();
    if !reason.is_empty() {
        params["reason"] = reason.join(" ").into();
    }
    let said = format!("Denied for {}: {}", picked.short, asked_for(&picked.row));
    settle(args, &picked, methods::SESSIONS_APPROVE, params, &said, out).await
}
/// One answer per question: a number picks that option, anything else is the
/// answer itself.
fn answers(questions: &[Value], given: &[String]) -> Result<Value> {
    if questions.len().max(1) != given.len() {
        return Err(stop(
            exit::USAGE,
            format!(
                "{} question(s) need {} answer(s), one argument each (quote an answer of several words); got {}",
                questions.len().max(1),
                questions.len().max(1),
                given.len()
            ),
        ));
    }
    let mut kinds = Vec::new();
    for (at, answer) in given.iter().enumerate() {
        let options = questions
            .get(at)
            .and_then(|question| question["options"].as_array())
            .map_or(0, Vec::len);
        kinds.push(match answer.parse::<usize>() {
            Ok(number) if options > 0 => {
                if !(1..=options).contains(&number) {
                    return Err(stop(
                        exit::USAGE,
                        format!(
                            "question {} has options 1 to {options}, not {number}",
                            at + 1
                        ),
                    ));
                }
                "option"
            }
            _ => "text",
        });
    }
    Ok(json!({"answers":given,"answerKinds":kinds}))
}
pub(super) async fn answer(
    args: &CommandLine,
    agent: &str,
    given: &[String],
    out: &mut dyn Write,
) -> Result<i32> {
    let (picked, request) = pending(args, agent, State::NeedsAnswer).await?;
    let questions = picked.row["pendingQuestions"].as_array().cloned();
    let mut params = addressed(&picked.row, &request);
    let answers = answers(&questions.unwrap_or_default(), given)?;
    for key in ["answers", "answerKinds"] {
        params[key] = answers[key].clone();
    }
    let said = format!("Answered {}", picked.short);
    settle(args, &picked, methods::SESSIONS_ANSWER, params, &said, out).await
}

async fn signal(client: &Client, id: &str, name: &str, request: Option<&str>) -> Result<Value> {
    let mut params = json!({"sessionId":id,"signal":name});
    if let Some(request) = request {
        params["requestId"] = request.into();
    }
    client.call(methods::SESSIONS_SIGNAL, params).await
}
pub(super) async fn stop_all<O: Write + ?Sized, E: Write + ?Sized>(
    args: &CommandLine,
    agents: &[String],
    interrupt: bool,
    mut out: &mut O,
    err: &mut E,
) -> Result<i32> {
    let target = target::require(args).await?;
    let client = target.connect().await?;
    let (listed, open) = tokio::join!(rows(&client), open_set(&client));
    let listed = listed?;
    // All of them are known before any is stopped.
    let picked = agents
        .iter()
        .map(|agent| resolve(agent, &listed, &open))
        .collect::<Result<Vec<_>>>()?;
    let mut code = 0;
    let mut report = Vec::new();
    for row in &picked {
        let id = id_of(row);
        let short = short(id, &listed);
        let state = State::of(row, &open);
        let result = if interrupt {
            if state.busy() && state != State::Starting {
                signal(&client, id, "SIGINT", None)
                    .await
                    .map(|_| match held(row) {
                        Some(held) => format!("interrupted, {held}"),
                        None => "interrupted".into(),
                    })
            } else {
                Ok("not working".into())
            }
        } else if state.over() {
            Ok("already ended".into())
        } else {
            // A paused one too: nothing runs, but any message would resume it.
            end(&client, id).await.map(|()| "stopped".into())
        };
        match result {
            Ok(done) if args.json => {
                report.push(json!({"sessionId":id,"shortId":short,"result":done}));
            }
            Ok(done) => writeln!(out, "{short}  {done}")?,
            Err(error) => {
                code = exit::FAILED;
                writeln!(err, "{short} could not be stopped: {error:#}")?;
            }
        }
    }
    client.close();
    if args.json {
        print_json(&mut out, &Value::Array(report))?;
    }
    Ok(code)
}
/// What a session's queue keeps back once its turn is cut short.
fn held(row: &Value) -> Option<String> {
    match row["queuedMessages"].as_array().map_or(0, Vec::len) {
        0 => None,
        1 => Some("1 message held".into()),
        n => Some(format!("{n} messages held")),
    }
}
/// End a session and see it end.
async fn end(client: &Client, id: &str) -> Result<()> {
    signal(client, id, "SIGTERM", None).await?;
    let deadline = Instant::now() + STOP_BUDGET;
    loop {
        let row = client
            .call(methods::SESSIONS_SNAPSHOT, json!({"sessionId":id}))
            .await?;
        if !row.is_object() || row["mode"] == "stopped" || row["status"] == "ended" {
            return Ok(());
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "it was told to stop but is still running"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// The sessions that would lose work if their hub stopped, as `ps` names them.
pub(super) async fn working(client: &Client) -> Result<Vec<String>> {
    let listed = rows(client).await?;
    Ok(listed
        .iter()
        .filter(|row| State::of(row, &Value::Null).busy())
        .map(|row| {
            let name = name_of(row);
            let short = short(id_of(row), &listed);
            if name.is_empty() {
                short.to_owned()
            } else {
                format!("{short} ({name})")
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_resumed_agent_is_waited_for_until_its_row_says_it_runs() {
        let mut rows = ["stopped", "stopped", "input", "responding"].iter();
        shown_running(async || Ok(json!({"sessionId":"a","mode":rows.next().unwrap()}))).await;
        assert_eq!(rows.next(), Some(&"responding"), "read until it ran");
        // One that never does, and a hub that is gone, hold nothing up for good.
        shown_running(async || Ok(json!({"mode":"stopped"}))).await;
        shown_running(async || anyhow::bail!("gone")).await;
    }

    #[test]
    fn the_last_entries_are_those_that_are_shown() {
        let mut items = vec![
            json!({"kind": "user_message", "text": "go"}),
            json!({"kind": "assistant_text", "text": "done"}),
        ];
        items.extend((0..50).map(|n| json!({"kind": "file", "path": format!("/w/{n}")})));
        let read = json!({ "items": items });
        assert_eq!(tail(&read, Some(1), false)[0]["text"], "done");
        assert_eq!(tail(&read, Some(2), false)[0]["text"], "go");
        assert_eq!(tail(&read, Some(9), false).len(), 52);
        assert_eq!(tail(&read, Some(20), true).len(), 20);
        assert_eq!(tail(&read, Some(0), false).len(), 0);
        assert_eq!(tail(&read, None, false).len(), 52);
    }

    fn row(id: &str, label: &str, mode: &str) -> Value {
        json!({"sessionId":id,"label":label,"mode":mode})
    }
    fn code(error: &anyhow::Error) -> i32 {
        error.downcast_ref::<target::Stop>().unwrap().code
    }
    #[test]
    fn a_waiting_plan_says_where_to_read_it_unless_it_was_just_printed() {
        let row = json!({"pendingApproval": {
            "toolName": "ExitPlanMode",
            "toolInput": {"plan": "# Add a parser\n\n1. Lexer\n2. Parser"},
        }});
        let asked = request(&row, "3f2a91c0", false);
        assert!(asked.contains("Plan: Add a parser"), "{asked}");
        assert!(asked.contains("workspacer logs 3f2a91c0"), "{asked}");
        assert!(asked.contains("WHAT TO CHANGE"), "{asked}");
        let followed = request(&row, "3f2a91c0", true);
        assert!(!followed.contains("workspacer logs"), "{followed}");
        let other =
            json!({"pendingApproval": {"toolName": "Bash", "toolInput": {"command": "ls"}}});
        let asked = request(&other, "3f2a91c0", false);
        assert!(
            !asked.contains("logs") && asked.contains("REASON"),
            "{asked}"
        );
    }

    #[test]
    fn a_transcript_that_begins_is_not_one_that_starts_over() {
        let mut read = json!({"seq":2,"epoch":7,"items":[{}, {}],"item_ids":[1, 2]});
        assert_eq!(goes_on(None, &Value::Null, &read), GoesOn::Here);
        // Read before the agent had a transcript.
        assert_eq!(goes_on(Some(0), &Value::Null, &read), GoesOn::Here);
        assert_eq!(goes_on(Some(1), &json!(7), &read), GoesOn::Here);
        // Whether it has come as far as the one before or not.
        for seen in [1, 9] {
            assert_eq!(goes_on(Some(seen), &json!(6), &read), GoesOn::Anew);
        }
        // A paused agent's transcript has no epoch until it runs again.
        assert_eq!(goes_on(Some(9), &Value::Null, &read), GoesOn::Anew);
        // An older engine.
        read["item_ids"] = Value::Null;
        assert_eq!(goes_on(Some(9), &json!(6), &read), GoesOn::Unnumbered);
        assert_eq!(goes_on(Some(1), &json!(6), &read), GoesOn::Here);
    }

    #[test]
    fn an_agent_is_named_by_id_unique_prefix_or_name_and_never_guessed() {
        let rows = [
            row("3f2a91c0-aaaa", "Login", "input"),
            row("3f2a91c0-bbbb", "Billing", "responding"),
            row("77777777-cccc", "login", "stopped"),
            row("beef0000-dddd", "3f2a", "input"),
        ];
        let find = |reference: &str| {
            resolve(reference, &rows, &Value::Null).map(|row| id_of(&row).to_owned())
        };
        assert_eq!(find("3f2a91c0-aaaa").unwrap(), "3f2a91c0-aaaa");
        assert_eq!(find("7777").unwrap(), "77777777-cccc");
        assert_eq!(find("BILLING").unwrap(), "3f2a91c0-bbbb");
        // One "login" has ended: the name means the other.
        assert_eq!(find("login").unwrap(), "3f2a91c0-aaaa");
        let ambiguous = find("3f2a91c0").unwrap_err();
        assert_eq!(code(&ambiguous), exit::FAILED);
        assert!(ambiguous.to_string().contains("3f2a91c0-a"), "{ambiguous}");
        // Several like that: the newest.
        let started = |id: &str, mode: &str, at: Value| {
            let mut row = row(id, "nightly", mode);
            row["startedAt"] = at;
            row
        };
        let reused = [
            started("aaaa0000", "stopped", json!(9_000)),
            started("bbbb0000", "stopped", json!("1970-01-01T00:00:05Z")),
            started("cccc0000", "input", json!(1_000)),
            started("dddd0000", "responding", json!(2_000)),
        ];
        let open = json!({"open":{"bbbb0000":1}});
        let newest = |rows: &[Value]| id_of(&resolve("nightly", rows, &open).unwrap()).to_owned();
        assert_eq!(newest(&reused), "dddd0000");
        assert_eq!(newest(&reused[..2]), "bbbb0000", "paused before ended");
        assert_eq!(newest(&reused[..1]), "aaaa0000");
        // A name that is also the start of ids.
        assert!(find("3f2a").is_err());
        for nothing in ["", "777", "nobody"] {
            assert!(find(nothing).unwrap_err().to_string().contains("no agent"));
        }
        assert_eq!(short("3f2a91c0-aaaa", &rows), "3f2a91c0-a");
        assert_eq!(short("77777777-cccc", &rows), "77777777");
    }
    #[test]
    fn a_site_and_a_silent_agent_are_said_in_the_list() {
        let site = json!({"mode":"responding","browserAsk":{"site":"https://a.test"}});
        assert_eq!(
            request(&site, "3f2a", false),
            "  Open https://a.test in its browser? Answer in the desktop app\n"
        );
        let since = chrono::Utc::now().timestamp_millis() - 6 * 60_000 - 1;
        let mut row = json!({"mode":"responding","quietSince":since});
        let said = |row: &Value| stuck(row, State::of(row, &Value::Null), "3f2a");
        assert_eq!(said(&row).unwrap(), "No activity for 6 min");
        row["interruptUnanswered"] = since.into();
        assert!(said(&row).unwrap().contains("workspacer stop 3f2a"));
        row["mode"] = "input".into();
        assert_eq!(said(&row), None);
    }
    #[test]
    fn the_whole_list_has_archived_sessions_too() {
        let recent = vec![
            json!({"sessionId":"a","name":"Live","mode":"input"}),
            json!({"sessionId":"b","name":"Put away","mode":"stopped","updatedAt":5}),
            json!({"sessionId":"c","name":"Long ago","mode":"unknown","archived":true}),
            json!({"sessionId":"d","name":"Ended","mode":"stopped","archived":false}),
        ];
        let listed = vec![row("a", "Live", "responding")];
        let rows = add_older(listed, recent, &json!({"b": 1}));
        let said: Vec<_> = rows
            .iter()
            .map(|row| (name_of(row), says(State::of(row, &Value::Null), row)))
            .collect();
        let expected = [
            ("Live", "working"),
            ("Put away", "archived"),
            ("Long ago", "archived"),
            ("Ended", "ended"),
        ];
        assert_eq!(said, expected.map(|(name, state)| (name.to_owned(), state)));
        assert_eq!(rows[1]["lastActivity"], 5);
    }
    #[test]
    fn a_permission_mode_the_provider_lacks_is_refused_not_approximated() {
        let mut params = json!({});
        PermissionMode::AcceptEdits
            .apply("claude", &mut params)
            .unwrap();
        assert_eq!(
            params,
            json!({"skipPermissions":false,"permissionMode":"acceptEdits"})
        );
        PermissionMode::FullAccess
            .apply("codex", &mut params)
            .unwrap();
        assert_eq!(params["skipPermissions"], true);
        let refused = PermissionMode::Plan
            .apply("codex", &mut params)
            .unwrap_err();
        assert_eq!(code(&refused), exit::USAGE);
        for provider in ["copilot", "opencode", "pi"] {
            assert!(PermissionMode::Plan.apply(provider, &mut params).is_err());
            PermissionMode::Ask.apply(provider, &mut params).unwrap();
        }
        // Codex's own two, which nothing else has.
        for (mode, wire) in [
            (PermissionMode::ReadOnly, "read-only"),
            (PermissionMode::OwnFolder, "workspace"),
        ] {
            mode.apply("codex", &mut params).unwrap();
            assert_eq!(
                params,
                json!({"skipPermissions":false,"permissionMode":wire})
            );
            assert!(mode.apply("claude", &mut params).is_err());
            assert_eq!(
                permission(&json!({"observedPermissionMode":wire})),
                mode.name()
            );
        }
    }
    #[test]
    fn a_number_picks_an_option_only_where_there_are_options() {
        let questions = [json!({"options":[{"label":"A"},{"label":"B"}]}), json!({})];
        let given = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            answers(&questions, &given(&["2", "3"])).unwrap()["answerKinds"],
            json!(["option", "text"])
        );
        assert_eq!(
            answers(&questions, &given(&["neither", "x"])).unwrap()["answerKinds"],
            json!(["text", "text"])
        );
        assert!(answers(&questions, &given(&["3", "x"])).is_err());
        assert!(answers(&questions, &given(&["1"])).is_err());
    }
    #[test]
    fn a_timeout_reads_seconds_minutes_and_hours() {
        assert_eq!(duration("90").unwrap().as_secs(), 90);
        assert_eq!(duration("90s").unwrap().as_secs(), 90);
        assert_eq!(duration("10m").unwrap().as_secs(), 600);
        assert_eq!(duration("2h").unwrap().as_secs(), 7200);
        for wrong in [
            "",
            "0",
            "m",
            "-1",
            "1d",
            "99999999999999999999h",
            "9999999h",
        ] {
            assert!(duration(wrong).is_err(), "{wrong}");
        }
    }
}
