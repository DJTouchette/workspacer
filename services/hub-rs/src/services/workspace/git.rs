use crate::Registrar;
use crate::runtime::params::{lenient, parse};
use crate::services::{platform::paths, workspace::files::GIT_NO_EXEC};
use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use workspacer_kernel::{ProjectPath, methods};

pub(crate) mod branch_review;
pub(in crate::services::workspace) mod checkouts;
mod conflicts;
mod freshness;
mod lines;
mod undo;
pub(crate) use freshness::start;

/// Register one git method: the raw-parameter checks ([`admit`]), then the
/// typed parameters.
fn route<P, F, Fut>(registrar: &mut Registrar, method: &'static str, handler: F)
where
    P: DeserializeOwned + Send + 'static,
    F: Fn(P) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value>> + Send + 'static,
{
    registrar.handler(method, move |_, params: Value| {
        let call = admit(method, &params)
            .and_then(|()| parse::<P>(params))
            .map(&handler);
        async move { call?.await }
    });
}
pub(crate) fn install(registrar: &mut Registrar) {
    route(registrar, methods::GIT_STATUS, status);
    route(registrar, methods::GIT_LOG, log);
    route(registrar, methods::GIT_DIFF, diff);
    route(registrar, methods::GIT_NUMSTAT, numstat_files);
    route(registrar, methods::GIT_COMMIT_DIFF, commit_diff);
    route(
        registrar,
        methods::GIT_BRANCH_CHANGES,
        branch_review::changes,
    );
    route(registrar, methods::GIT_BRANCH_DIFF, branch_review::diff);
    route(registrar, methods::GIT_STAGE, |p| stage(p, true));
    route(registrar, methods::GIT_UNSTAGE, |p| stage(p, false));
    route(registrar, methods::GIT_COMMIT, commit);
    route(registrar, methods::GIT_PUSH, push);
    route(registrar, methods::GIT_PULL, pull);
    route(registrar, methods::GIT_FETCH, freshness::fetch);
    route(registrar, methods::WORKTREES_BASES, freshness::bases);
    route(registrar, methods::WORKTREES_LIST, checkouts::list);
    route(registrar, methods::WORKTREES_CHECK, checkouts::check);
    route(
        registrar,
        methods::GIT_UPDATE_DEFAULT,
        checkouts::update_default,
    );
    route(registrar, methods::GIT_DISCARD, discard);
    route(registrar, methods::GIT_APPLY_LINES, lines::apply);
    route(registrar, methods::GIT_UNDO_DISCARD, undo::undo_discard);
    route(registrar, methods::GIT_INIT, init);
}
struct Output {
    ok: bool,
    /// `None` when a signal ended it.
    code: Option<i32>,
    stdout: String,
    stderr: String,
    /// Why saved credentials were withheld from this remote command
    /// ([`run_remote`]), for its error.
    withheld: Option<Withheld>,
}
const DIFF_FAMILY: &[&str] = &[
    "diff",
    "show",
    "log",
    "format-patch",
    "diff-index",
    "diff-tree",
    "diff-files",
    "range-diff",
    "whatchanged",
];
fn command(cwd: &Path, args: &[String]) -> tokio::process::Command {
    let mut command = tokio::process::Command::new("git");
    command.current_dir(cwd);
    // The hub has no terminal: a credential git cannot find is an error,
    // never a prompt that waits out the timeout.
    command.env("GIT_TERMINAL_PROMPT", "0");
    // Nor a Git Credential Manager sign-in window for whatever host a
    // repository names.
    command.env("GCM_INTERACTIVE", "never");
    #[cfg(test)]
    let _ = TEST_GIT_ENV.try_with(|env| {
        for (name, value) in env {
            command.env(name, value);
        }
    });
    for pair in GIT_NO_EXEC {
        command.args(["-c", pair]);
    }
    let mut command_seen = false;
    let mut config_value = false;
    for arg in args {
        command.arg(arg);
        if command_seen {
            continue;
        }
        if config_value {
            config_value = false;
            continue;
        }
        if arg == "-c" {
            config_value = true;
            continue;
        }
        command_seen = true;
        if arg == "status" {
            // Open pages ask for it over and over: refreshing the index
            // would take the lock an agent's `git add` or commit needs.
            command.env("GIT_OPTIONAL_LOCKS", "0");
        }
        if DIFF_FAMILY.contains(&arg.as_str()) {
            command.arg("--no-ext-diff");
            // Clients read a file's name after `a/` and `b/`, whatever
            // `diff.noprefix` or `diff.mnemonicPrefix` say.
            command.args(["--src-prefix=a/", "--dst-prefix=b/"]);
        }
    }
    command
}
/// Config (`key=value`) that keeps git from running anything a checkout of
/// somebody else's code could supply: hooks (`core.hooksPath` may name a
/// folder in the checkout), submodules, and the user's own filter commands,
/// whose relative paths would resolve inside it.
/// Files a filter would have expanded (Git LFS) stay as they are stored.
pub(crate) async fn foreign_code_guard(cwd: &Path) -> Result<Vec<String>> {
    let mut pairs = vec![
        "core.hooksPath=/dev/null".to_owned(),
        "submodule.recurse=false".to_owned(),
    ];
    let listed = run_plain(
        cwd,
        &args(&[
            "config",
            "--null",
            "--name-only",
            "--get-regexp",
            r"^filter\..*\.(clean|smudge|process)$",
        ]),
        COMMAND_TIMEOUT,
    )
    .await?;
    if !listed.ok && !listed.stderr.trim().is_empty() {
        bail!("{}", read_error(&listed, "git config could not be read"));
    }
    for key in listed.stdout.split('\0').filter(|key| !key.is_empty()) {
        // `-c` splits at the first `=`.
        if key.contains(['=', '\n']) {
            bail!("git config sets {key:?}, which cannot be switched off");
        }
        pairs.push(format!("{key}="));
        if let Some((driver, _)) = key.rsplit_once('.') {
            pairs.push(format!("{driver}.required=false"));
        }
    }
    Ok(pairs)
}

const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
/// A pull request's commits may be many and the connection slow.
const FETCH_TIMEOUT: Duration = Duration::from_secs(300);
/// A commit runs the repository's hooks, which may lint, build or test.
/// Ends before the bus call's own budget (`protocol::provider_timeout`), so
/// the caller hears what happened.
const COMMIT_TIMEOUT: Duration = Duration::from_secs(590);
/// A push or a pull: the transfer, and the repository's hooks.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(290);
/// The most of a patch one answer carries, as JSON. An answer over a client's
/// frame limit (16 MB in the native app) would drop its whole connection, and
/// no client shows this much.
const PATCH_LIMIT: usize = 4 * 1024 * 1024;

async fn run(cwd: &Path, argv: &[String]) -> Result<Output> {
    run_within(cwd, argv, COMMAND_TIMEOUT).await
}

/// Where the git command is named, past any `-c key=value`.
fn subcommand(argv: &[String]) -> usize {
    let mut at = 0;
    while argv.get(at).is_some_and(|arg| arg == "-c") {
        at += 2;
    }
    at
}

/// In a review's worktree every command, a status poll included, runs under
/// [`foreign_code_guard`].
async fn run_within(cwd: &Path, argv: &[String], timeout: Duration) -> Result<Output> {
    run_plain(cwd, &guarded(cwd, argv).await?, timeout).await
}

/// [`run`] for a command that is given or answers a file's exact bytes: the
/// answer is stdout as git wrote it, and a failure is an error.
async fn run_bytes(cwd: &Path, argv: &[String], input: &[u8]) -> Result<Vec<u8>> {
    let mut command = command(cwd, &guarded(cwd, argv).await?);
    let output = crate::services::platform::owned_process::capture_input(
        &mut command,
        input,
        256 * 1024 * 1024,
        1024 * 1024,
        COMMAND_TIMEOUT,
    )
    .await?;
    // A `diff --no-index` that found a difference exits with 1.
    let differs = output.status.code() == Some(1) && argv.iter().any(|arg| arg == "--no-index");
    if !output.status.success() && !(differs && !output.stdout.is_empty()) {
        let name = &argv[subcommand(argv)];
        bail!(
            "{}",
            format_action_error(
                &String::from_utf8_lossy(&output.stderr),
                &format!("git {name} failed")
            )
        );
    }
    Ok(output.stdout)
}

/// `argv` as it may run in `cwd`.
async fn guarded(cwd: &Path, argv: &[String]) -> Result<Vec<String>> {
    if !super::worktrees::review_worktree(cwd) {
        return Ok(argv.to_vec());
    }
    let mut guarded = Vec::new();
    for pair in foreign_code_guard(cwd).await? {
        guarded.extend(["-c".to_owned(), pair]);
    }
    // Text conversion for a diff runs a command too.
    let at = subcommand(argv);
    guarded.extend_from_slice(argv);
    if argv
        .get(at)
        .is_some_and(|name| DIFF_FAMILY.contains(&name.as_str()))
    {
        guarded.insert(guarded.len() - argv.len() + at + 1, "--no-textconv".into());
    }
    Ok(guarded)
}

async fn run_plain(cwd: &Path, args: &[String], timeout: Duration) -> Result<Output> {
    let mut command = command(cwd, args);
    let output = crate::services::platform::owned_process::capture_limits(
        &mut command,
        256 * 1024 * 1024,
        1024 * 1024,
        timeout,
    )
    .await
    .map_err(|error| {
        if let Some(limit) =
            error.downcast_ref::<crate::services::platform::owned_process::OutputLimit>()
        {
            anyhow!("git output exceeded the size cap ({} bytes)", limit.0)
        } else if error.is::<std::io::Error>() && !cwd.is_dir() {
            // Which error a folder that is gone gives depends on the system.
            anyhow!("the folder {} no longer exists", cwd.display())
        } else if error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            anyhow!("could not run git (is it installed and on PATH?): {error}")
        } else {
            error
        }
    })?;
    Ok(Output {
        ok: output.status.success(),
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into(),
        stderr: String::from_utf8_lossy(&output.stderr).into(),
        withheld: None,
    })
}

/// Trimmed stdout of a read-only git command run in `cwd`, or None when git
/// reports failure (not a repository, no such remote, detached HEAD...).
pub(crate) async fn read(cwd: &Path, values: &[&str]) -> Result<Option<String>> {
    let output = run(cwd, &args(values)).await?;
    Ok(output.ok.then(|| output.stdout.trim().to_owned()))
}

/// How the files in `dir/a` differ from those in `dir/b`, as a patch. Neither
/// needs to be in a repository.
pub(crate) async fn compare(dir: &Path) -> Result<String> {
    let argv = args(&[
        "-c",
        "core.autocrlf=false",
        // The user's own attributes and order would hide differences.
        "-c",
        "core.attributesFile=",
        "diff",
        "--no-index",
        "-O/dev/null",
        "--no-color",
        "--no-textconv",
        "--no-prefix",
        "--",
        "a",
        "b",
    ]);
    let output = run(dir, &argv).await?;
    // It exits with 1 when there are differences, as `diff` does.
    if !matches!(output.code, Some(0 | 1)) {
        bail!("{}", read_error(&output, "git could not compare the files"));
    }
    Ok(output.stdout)
}

#[cfg(test)]
tokio::task_local! {
    /// Extra environment for the git commands a test runs (a temporary
    /// `GIT_CONFIG_GLOBAL`), without touching the test process's own.
    pub(crate) static TEST_GIT_ENV: Vec<(String, String)>;
}

/// `key=value` for every credential helper in the system and the user's
/// global git config, in the order git reads them. [`GIT_NO_EXEC`] clears
/// `credential.helper`, which also drops the helpers `gh auth setup-git` and
/// Git Credential Manager install; a command that talks to a remote adds
/// these back after it ([`run_remote`]). URL-scoped helpers
/// (`credential.<url>.helper`) keep their scope, and an empty value still
/// resets the list as it does in git. The repository's own config
/// (`.git/config`, `config.worktree`) is never read here: a helper is a
/// command, and a cloned repository must not get to choose one.
async fn trusted_credential_helpers(cwd: &Path) -> Vec<String> {
    let mut pairs = Vec::new();
    for scope in ["--system", "--global"] {
        let argv = args(&[
            "config",
            scope,
            // Files the user's own config includes are the user's too.
            "--includes",
            "--null",
            "--get-regexp",
            r"^credential\.(.+\.)?helper$",
        ]);
        let Ok(output) = run(cwd, &argv).await else {
            continue;
        };
        if !output.ok {
            continue;
        }
        for entry in output.stdout.split('\0').filter(|e| !e.is_empty()) {
            let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
            // `-c` splits at the first `=`; a URL scope holding one cannot
            // be passed through, so it stays cleared.
            if !key.contains('=') && !value.contains('\n') {
                pairs.push(format!("{key}={value}"));
            }
        }
    }
    pairs
}

/// How git reaches an `ssh` remote: the command the system or the user's
/// global config names, else the environment's, else plain `ssh`, which fails
/// rather than ask (the hub has no terminal). [`GIT_NO_EXEC`] blanks
/// `core.sshCommand`, and git takes the blank for the command to run, so a
/// command that talks to a remote needs this. The repository's own config is
/// never read here, as for [`trusted_credential_helpers`].
/// `GIT_SSH_COMMAND` comes before all of these in git itself.
async fn trusted_ssh_command(cwd: &Path) -> String {
    // The nearer scope wins, as in git.
    for scope in ["--global", "--system"] {
        let argv = args(&["config", scope, "--includes", "--get", "core.sshCommand"]);
        if let Ok(output) = run(cwd, &argv).await
            && output.ok
            && !output.stdout.trim().is_empty()
        {
            return output.stdout.trim().to_owned();
        }
    }
    match std::env::var("GIT_SSH") {
        // A program's path, where the config's is read by a shell.
        Ok(program) if !program.is_empty() => format!("'{}'", program.replace('\'', r"'\''")),
        _ => "ssh -oBatchMode=yes".into(),
    }
}

/// Why the saved credential helpers were not used for a remote command.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Withheld {
    /// The repository's own config sets these keys.
    Keys(Vec<String>),
    /// The repository's own config could not be read.
    Unreadable,
}

/// A key in the repository's own config that changes how or where git
/// connects: TLS checks, CA files, `curloptResolve`, proxies, URL rewrites,
/// and includes (another file deciding any of those). With one set, a
/// helper's credential for a trusted host could be sent somewhere else (a
/// `curloptResolve` to a local server with `sslVerify` off), so
/// [`run_remote`] does not add the helpers back. Names are as `git config
/// --name-only` prints them: section and key lower-case. Also
/// `push.recurseSubmodules` (a submodule's push reads its own config, which
/// is not checked here, and inherits the `-c` helpers; [`publish_args`]
/// never recurses, which is what stops that, and this is a second line),
/// and every `credential.*` key but the helpers themselves (cleared by
/// [`GIT_NO_EXEC`]): `credential.protectProtocol=false`, for one, turns off
/// git's guard against a carriage return smuggled into a credential
/// request. A repository-local `credential.useHttpPath` (common for Azure
/// DevOps) therefore withholds the helpers too, and the error names it.
/// `submodule.*` is not a key: `git submodule add` / `init` always write
/// `submodule.<name>.url` and `.active`, and the push never recurses.
pub(crate) fn connection_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    key.starts_with("http.")
        || key.starts_with("url.")
        || key.starts_with("include.")
        || key.starts_with("includeif.")
        || (key.starts_with("remote.") && key.ends_with(".proxy"))
        || key == "push.recursesubmodules"
        || (key.starts_with("credential.") && !key.ends_with(".helper"))
}

/// The [`connection_key`]s the repository's own config (`.git/config`, the
/// files it includes, and `config.worktree` when
/// `extensions.worktreeConfig` is on) sets; [`Withheld::Unreadable`] when
/// that config cannot be read. None: nothing in it changes how git
/// connects.
async fn connection_overrides(cwd: &Path) -> Option<Withheld> {
    let mut scopes = vec!["--local"];
    match run(
        cwd,
        &args(&[
            "config",
            "--local",
            "--type=bool",
            "--get",
            "extensions.worktreeConfig",
        ]),
    )
    .await
    {
        Ok(output) if output.ok && output.stdout.trim() == "true" => scopes.push("--worktree"),
        // Exit 1: not set.
        Ok(output) if !output.ok && output.stderr.trim().is_empty() => {}
        Ok(output) if output.ok => {}
        _ => return Some(Withheld::Unreadable),
    }
    let mut keys = std::collections::BTreeSet::new();
    for scope in scopes {
        let argv = args(&["config", scope, "--includes", "--name-only", "--list"]);
        match run(cwd, &argv).await {
            Ok(output) if output.ok => keys.extend(
                output
                    .stdout
                    .lines()
                    .map(str::trim)
                    .filter(|key| connection_key(key))
                    .map(str::to_owned),
            ),
            _ => return Some(Withheld::Unreadable),
        }
    }
    (!keys.is_empty()).then(|| Withheld::Keys(keys.into_iter().collect()))
}

/// Run a git command that talks to a remote (`push`, `ls-remote`): the
/// [`GIT_NO_EXEC`] guards, then the [`trusted_ssh_command`] put back, and the
/// [`trusted_credential_helpers`] too
/// unless the repository's own config changes how git connects
/// ([`connection_overrides`]; the helpers stay cleared then, and the error
/// says why), and the `ext::` transport (a URL that runs a command) refused
/// whatever the repository's config allows. `core.askPass` stays cleared,
/// and `GIT_TERMINAL_PROMPT=0` and `GCM_INTERACTIVE=never` (every git call)
/// mean a missing credential fails at once instead of waiting on a prompt.
/// A patch as `{ diff, truncated? }`, cut at [`PATCH_LIMIT`].
fn patch(mut text: String) -> Value {
    let Some(end) = patch_end(&text, PATCH_LIMIT) else {
        return json!({"diff":text});
    };
    text.truncate(end);
    json!({"diff":text,"truncated":true})
}

/// Where to cut `text` so it takes at most `limit` bytes as a JSON string:
/// after a whole line, or inside the first one when that alone is too long.
/// None when all of it fits.
fn patch_end(text: &str, limit: usize) -> Option<usize> {
    // At most six bytes for each.
    if text.len() <= limit / 6 {
        return None;
    }
    let (mut size, mut line) = (0, 0);
    for (at, c) in text.char_indices() {
        size += match c {
            '"' | '\\' | '\n' | '\r' | '\t' => 2,
            c if (c as u32) < 0x20 => 6,
            c => c.len_utf8(),
        };
        if size > limit {
            return Some(if line > 0 { line } else { at });
        }
        if c == '\n' {
            line = at + 1;
        }
    }
    None
}

async fn run_remote(cwd: &Path, argv: &[String]) -> Result<Output> {
    run_remote_within(cwd, argv, COMMAND_TIMEOUT).await
}

async fn run_remote_within(cwd: &Path, argv: &[String], timeout: Duration) -> Result<Output> {
    let mut full = args(&["-c", "protocol.ext.allow=never"]);
    full.push("-c".into());
    full.push(format!(
        "core.sshCommand={}",
        trusted_ssh_command(cwd).await
    ));
    let withheld = connection_overrides(cwd).await;
    if withheld.is_none() {
        for pair in trusted_credential_helpers(cwd).await {
            full.push("-c".into());
            full.push(pair);
        }
    }
    full.extend_from_slice(argv);
    let mut output = run_within(cwd, &full, timeout).await?;
    output.withheld = withheld;
    Ok(output)
}

/// A failed git command's message; for a remote command that failed on
/// authentication with the saved credentials withheld, led by why.
fn failure(output: &Output, fallback: &str) -> String {
    let message = format_action_error(&format!("{}\n{}", output.stderr, output.stdout), fallback);
    let lower = format!("{}\n{}", output.stderr, output.stdout).to_lowercase();
    let auth = [
        "authentication",
        "could not read username",
        "could not read password",
        "terminal prompts disabled",
        "401",
        "403",
        "credential",
        "permission denied",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    let why = match (&output.withheld, auth) {
        (Some(Withheld::Keys(keys)), true) => {
            let (them, one) = if keys.len() == 1 {
                ("it", keys[0].as_str())
            } else {
                ("them", "<key>")
            };
            format!(
                "Not using your saved Git credentials because this repository's config sets {}; remove {them} with `git config --unset {one}` or push from a terminal.",
                keys.join(", ")
            )
        }
        (Some(Withheld::Unreadable), true) => "Not using your saved Git credentials because this repository's config could not be read; push from a terminal.".to_owned(),
        _ => return message,
    };
    format!("{why}\n\n{message}")
}

/// The commit `branch` names on `remote` right now, asked of the remote
/// itself at its push URL (`git ls-remote`), not read from a
/// `refs/remotes/<remote>/<branch>` that may be stale. None when the remote
/// has no such branch; an error when the remote cannot be reached.
pub(crate) async fn remote_branch(
    cwd: &Path,
    remote: &str,
    branch: &str,
) -> Result<Option<String>> {
    refuse_option_names(remote, branch)?;
    let url = read(cwd, &["remote", "get-url", "--push", "--", remote])
        .await?
        .filter(|url| !url.is_empty() && !url.starts_with('-'))
        .ok_or_else(|| anyhow!("the remote {remote} has no usable push URL"))?;
    let reference = format!("refs/heads/{branch}");
    let argv = args(&[
        "ls-remote",
        "--upload-pack=git-upload-pack",
        "--heads",
        "--",
        &url,
        &reference,
    ]);
    let output = run_remote(cwd, &argv).await?;
    if !output.ok {
        bail!("{}", failure(&output, "git ls-remote failed"));
    }
    Ok(output.stdout.lines().find_map(|line| {
        let (sha, name) = line.split_once('\t')?;
        let sha = sha.trim();
        // A remote's answer: only an object name is taken from it.
        (name.trim() == reference && !sha.is_empty() && sha.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| sha.to_owned())
    }))
}

/// Fetch `reference` (a full ref name) from `url` into `destination`, a ref
/// of the hub's own, and answer the commit it names. Nothing else in the
/// repository moves: no branch, tag, remote-tracking ref or FETCH_HEAD, no
/// submodule, no hook, no housekeeping.
pub(crate) async fn fetch_commit(
    cwd: &Path,
    url: &str,
    reference: &str,
    destination: &str,
) -> Result<String> {
    if url.is_empty()
        || url.starts_with('-')
        || !reference.starts_with("refs/")
        || reference.contains([':', '*', '^', ' ', '\\', '\n'])
        || reference.contains("..")
    {
        bail!("refusing to fetch {reference:?} from {url:?}");
    }
    let refspec = format!("+{reference}:{destination}");
    let argv = args(&[
        "-c",
        "core.hooksPath=/dev/null",
        "fetch",
        "--quiet",
        "--no-tags",
        "--no-prune",
        "--no-write-fetch-head",
        "--no-auto-maintenance",
        "--recurse-submodules=no",
        "--upload-pack=git-upload-pack",
        "--",
        url,
        &refspec,
    ]);
    let output = run_remote_within(cwd, &argv, FETCH_TIMEOUT).await?;
    if !output.ok {
        bail!("{}", failure(&output, "git fetch failed"));
    }
    read(
        cwd,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{destination}^{{commit}}"),
        ],
    )
    .await?
    .filter(|commit| !commit.is_empty())
    .ok_or_else(|| anyhow!("what was fetched is not a commit"))
}

fn refuse_option_names(remote: &str, branch: &str) -> Result<()> {
    if remote.is_empty() || branch.is_empty() || remote.starts_with('-') || branch.starts_with('-')
    {
        bail!("refusing to push a name that reads as an option");
    }
    Ok(())
}

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|s| (*s).into()).collect()
}
/// Every git call resolves its work tree first; panes poll status often, and
/// a directory's work tree practically never changes within a few seconds.
const ROOT_TTL: Duration = Duration::from_secs(5);
type RootCache = std::collections::HashMap<PathBuf, (std::time::Instant, PathBuf)>;
static ROOTS: std::sync::LazyLock<std::sync::Mutex<RootCache>> =
    std::sync::LazyLock::new(Default::default);

async fn root(cwd: &Path) -> Result<PathBuf> {
    if let Some((at, root)) = ROOTS.lock().unwrap().get(cwd)
        && at.elapsed() < ROOT_TTL
    {
        return Ok(root.clone());
    }
    let result = run(cwd, &args(&["rev-parse", "--show-toplevel"])).await?;
    if !result.ok || result.stdout.trim().is_empty() {
        bail!("cwd is not inside a git work tree");
    }
    let root = paths::canonicalize(Path::new(result.stdout.trim()))?;
    let mut roots = ROOTS.lock().unwrap();
    roots.retain(|_, (at, _)| at.elapsed() < ROOT_TTL);
    if roots.len() < 256 {
        roots.insert(cwd.to_owned(), (std::time::Instant::now(), root.clone()));
    }
    Ok(root)
}
/// One at a time in a work tree: a file being discarded is out of its place for
/// a moment, and must not be read as deleted then. Work trees share a fixed
/// number of locks, so nothing is kept for each one ever seen.
async fn exclusive(root: &Path) -> tokio::sync::MutexGuard<'static, ()> {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
    static LOCKS: [tokio::sync::Mutex<()>; 64] = [const { tokio::sync::Mutex::const_new(()) }; 64];
    let hash = BuildHasherDefault::<DefaultHasher>::default().hash_one(root);
    LOCKS[hash as usize % LOCKS.len()].lock().await
}
/// `path` relative to `root`, contained in it. The folders on the way are
/// resolved, but a link in the last place is itself what git tracks: a
/// command on it must never reach the file it points to.
fn operand(root: &Path, path: &str) -> Result<String> {
    // Joined piece by piece, which drops a trailing separator (one would
    // follow the link).
    let anchored: PathBuf = root.join(path).components().collect();
    let canonical = match (anchored.parent(), anchored.file_name()) {
        (Some(folder), Some(name)) if is_link(&anchored) => paths::canonicalize(folder)?.join(name),
        _ => paths::canonicalize(&anchored)?,
    };
    if !paths::contained(&canonical, root) {
        bail!("path is outside the selected repository");
    }
    let relative = canonical.strip_prefix(root).unwrap_or(&canonical);
    Ok(if relative.as_os_str().is_empty() {
        canonical.to_string_lossy().into()
    } else {
        relative.to_string_lossy().into()
    })
}
/// `path` (an [`operand`]) as a pathspec for that one name. Plain, git reads
/// `a[1].txt` as a pattern that `a1.txt` fits too.
fn literal(path: &str) -> String {
    format!(":(literal){path}")
}
/// [`operand`] for `git diff --no-index`, which shows a link to a file as the
/// link, but looks inside a link to a folder, wherever that is.
fn new_file(root: &Path, path: &str) -> Result<String> {
    let file = operand(root, path)?;
    let full = root.join(&file);
    if is_link(&full) && full.is_dir() {
        bail!("a new link to a folder has no diff to show");
    }
    Ok(file)
}
fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}
fn read_error(output: &Output, fallback: &str) -> anyhow::Error {
    anyhow!(
        if output.stderr.trim().is_empty() {
            fallback
        } else {
            output.stderr.trim()
        }
        .to_owned()
    )
}

pub fn porcelain(text: &str) -> Vec<Value> {
    let tokens: Vec<_> = text.split('\0').collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let entry = tokens[i];
        i += 1;
        if entry.len() < 4 || !(1..=3).all(|offset| entry.is_char_boundary(offset)) {
            continue;
        }
        let staged = &entry[..1];
        let unstaged = &entry[1..2];
        let mut row = json!({"path":&entry[3..],"staged":staged,"unstaged":unstaged});
        if matches!(staged, "R" | "C") || matches!(unstaged, "R" | "C") {
            if let Some(original) = tokens.get(i).filter(|s| !s.is_empty()) {
                row["orig_path"] = json!(original);
            }
            i += 1;
        }
        out.push(row);
    }
    out
}
pub fn numstat(text: &str) -> Vec<Value> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\t');
            let added = fields.next()?.trim().parse::<i64>().ok();
            let deleted = fields.next()?.trim().parse::<i64>().ok();
            let raw = fields.next()?.trim_end_matches('\r');
            let mut path = raw.to_owned();
            if let (Some(start), Some(end)) = (raw.find('{'), raw.find('}'))
                && start < end
                && let Some((_, new)) = raw[start + 1..end].split_once(" => ")
            {
                path =
                    format!("{}{}{}", &raw[..start], new, &raw[end + 1..]).replacen("//", "/", 1);
            }
            if path == raw
                && let Some((_, new)) = raw.split_once(" => ")
            {
                path = new.into();
            }
            Some(json!({"path":path,"added":added,"deleted":deleted}))
        })
        .collect()
}

/// The local branch named by a `--branch` status header. None when HEAD is
/// detached or unborn, as `rev-parse --abbrev-ref HEAD` reports neither.
fn header_branch(header: &str) -> Option<String> {
    let rest = header.strip_prefix("## ")?;
    if rest.starts_with("No commits yet on ")
        || rest.starts_with("Initial commit on ")
        || rest.starts_with("HEAD (no branch)")
    {
        return None;
    }
    let name = rest.split_once("...").map_or(rest, |(name, _)| name);
    let name = name.split_once(" [").map_or(name, |(name, _)| name);
    (!name.is_empty() && name != "HEAD").then(|| name.to_owned())
}
fn branch_header(header: &str) -> (Value, u64, u64) {
    let mut upstream = Value::Null;
    let mut ahead = 0;
    let mut behind = 0;
    if header.starts_with("## ")
        && let Some((_, rest)) = header.split_once("...")
    {
        let (name, tracking) = rest.split_once(" [").unwrap_or((rest, ""));
        if tracking != "gone]" {
            if !name.is_empty() {
                upstream = json!(name);
            }
            for (keyword, number) in [("ahead ", &mut ahead), ("behind ", &mut behind)] {
                if let Some((_, suffix)) = tracking.split_once(keyword) {
                    *number = suffix
                        .chars()
                        .take_while(char::is_ascii_digit)
                        .collect::<String>()
                        .parse::<u64>()
                        .unwrap_or(0);
                }
            }
        }
    }
    (upstream, ahead, behind)
}
fn log_rows(text: &str) -> Vec<Value> {
    text.split('\n').filter_map(|line| {
        let fields:Vec<_>=line.split('\0').collect();
        if fields.len()<3 || fields[0].is_empty() {return None;}
        Some(json!({"hash":fields[0],"subject":fields[1],"authoredAt":fields[2].parse::<i64>().ok()?}))
    }).collect()
}

/// Check a git method's raw parameters before reading them. Decode consumed
/// fields as the legacy typed request did. In particular, an invalid path
/// must never turn a single-file stage into stage-all.
fn admit(method: &str, params: &Value) -> Result<()> {
    let strings: &[&str] = match method {
        "git.diff" => &["cwd", "path", "oldPath"],
        "git.stage" | "git.unstage" | "git.discard" => &["cwd", "path"],
        "git.applyLines" => &["cwd", "path", "oldPath", "action", "diff"],
        "git.undoDiscard" => &["cwd", "path", "undo"],
        "git.commitDiff" => &["cwd", "hash", "path"],
        "git.commit" => &["cwd", "message", "branch", "head"],
        "git.push" => &["cwd", "branch", "head"],
        "git.branchChanges" => &["cwd", "base"],
        "git.branchDiff" => &["cwd", "commit", "path", "oldPath"],
        "worktrees.bases" => &["cwd", "base"],
        "worktrees.check" => &["cwd", "project"],
        _ => &["cwd"],
    };
    let booleans: &[&str] = if method == "git.diff" {
        &["staged", "untracked"]
    } else if method == "git.numstat" {
        &["staged"]
    } else if method == "git.branchDiff" {
        &["untracked"]
    } else if method == "git.fetch" {
        &["refresh"]
    } else if method == "git.commit" {
        &["allowMarkers"]
    } else {
        &[]
    };
    for key in params.as_object().into_iter().flat_map(|map| map.keys()) {
        let folded: String = key
            .chars()
            .map(|c| match c {
                'ſ' => 's',
                'K' => 'k',
                _ => c.to_ascii_lowercase(),
            })
            .collect();
        if strings
            .iter()
            .chain(booleans)
            .copied()
            .chain((method == "git.log").then_some("limit"))
            .chain((method == "git.applyLines").then_some("lines"))
            .any(|canonical| key != canonical && folded == canonical.to_ascii_lowercase())
        {
            bail!("non-canonical {method} field {key:?}");
        }
    }
    for key in strings {
        if params
            .get(*key)
            .is_some_and(|v| !v.is_null() && !v.is_string())
        {
            bail!("{key} must be text");
        }
    }
    for key in booleans {
        if params
            .get(*key)
            .is_some_and(|v| !v.is_null() && !v.is_boolean())
        {
            bail!("{key} must be a boolean");
        }
    }
    if method == "git.log"
        && params
            .get("limit")
            .is_some_and(|v| !v.is_null() && v.as_i64().is_none())
    {
        bail!("limit must be an integer");
    }
    Ok(())
}

/// In-process dispatch by bus method name (tests). The bus registers each
/// typed handler directly (see [`install`]).
pub async fn call(method: &str, params: Value) -> Result<Value> {
    admit(method, &params)?;
    match method {
        methods::GIT_STATUS => status(parse(params)?).await,
        methods::GIT_LOG => log(parse(params)?).await,
        methods::GIT_DIFF => diff(parse(params)?).await,
        methods::GIT_NUMSTAT => numstat_files(parse(params)?).await,
        methods::GIT_COMMIT_DIFF => commit_diff(parse(params)?).await,
        methods::GIT_BRANCH_CHANGES => branch_review::changes(parse(params)?).await,
        methods::GIT_BRANCH_DIFF => branch_review::diff(parse(params)?).await,
        methods::GIT_DISCARD => discard(parse(params)?).await,
        methods::GIT_APPLY_LINES => lines::apply(parse(params)?).await,
        methods::GIT_UNDO_DISCARD => undo::undo_discard(parse(params)?).await,
        methods::GIT_INIT => init(parse(params)?).await,
        methods::GIT_STAGE => stage(parse(params)?, true).await,
        methods::GIT_UNSTAGE => stage(parse(params)?, false).await,
        methods::GIT_COMMIT => commit(parse(params)?).await,
        methods::GIT_PULL => pull(parse(params)?).await,
        methods::GIT_FETCH => freshness::fetch(parse(params)?).await,
        methods::WORKTREES_BASES => freshness::bases(parse(params)?).await,
        methods::WORKTREES_LIST => checkouts::list(parse(params)?).await,
        methods::WORKTREES_CHECK => checkouts::check(parse(params)?).await,
        methods::GIT_UPDATE_DEFAULT => checkouts::update_default(parse(params)?).await,
        methods::GIT_PUSH => push(parse(params)?).await,
        _ => bail!("unknown git operation"),
    }
}

/// `{ cwd }`: `git.status`, `git.pull`, `git.init`, `git.updateDefault`.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Repo {
    #[serde(deserialize_with = "lenient")]
    cwd: Option<ProjectPath>,
}
/// `git.log { cwd, limit? }`.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Log {
    #[serde(deserialize_with = "lenient")]
    cwd: Option<ProjectPath>,
    #[serde(deserialize_with = "lenient")]
    limit: Option<i64>,
}
/// `git.diff { cwd, path?, oldPath?, staged?, untracked? }`. `oldPath` is a
/// rename's other name (`orig_path` in `git.status`): with the new one alone
/// git reports the whole file as added.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Diff {
    #[serde(deserialize_with = "lenient")]
    cwd: Option<ProjectPath>,
    #[serde(deserialize_with = "lenient")]
    path: Option<String>,
    #[serde(deserialize_with = "lenient")]
    old_path: Option<String>,
    #[serde(deserialize_with = "lenient")]
    staged: Option<bool>,
    #[serde(deserialize_with = "lenient")]
    untracked: Option<bool>,
}
/// `git.numstat { cwd, staged? }`.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Numstat {
    #[serde(deserialize_with = "lenient")]
    cwd: Option<ProjectPath>,
    #[serde(deserialize_with = "lenient")]
    staged: Option<bool>,
}
/// `git.commitDiff { cwd, hash, path? }`.
#[derive(Deserialize, Default)]
#[serde(default)]
struct CommitDiff {
    #[serde(deserialize_with = "lenient")]
    cwd: Option<ProjectPath>,
    #[serde(deserialize_with = "lenient")]
    hash: Option<String>,
    #[serde(deserialize_with = "lenient")]
    path: Option<String>,
}
/// `{ cwd, path? }`: `git.stage`, `git.unstage`, `git.discard`.
#[derive(Deserialize, Default)]
#[serde(default)]
struct FileTarget {
    #[serde(deserialize_with = "lenient")]
    cwd: Option<ProjectPath>,
    #[serde(deserialize_with = "lenient")]
    path: Option<String>,
}
/// `git.push { cwd, branch?, head? }`: see [`as_shown`].
#[derive(Deserialize, Default)]
#[serde(default)]
struct Push {
    #[serde(deserialize_with = "lenient")]
    cwd: Option<ProjectPath>,
    #[serde(deserialize_with = "lenient")]
    branch: Option<String>,
    #[serde(deserialize_with = "lenient")]
    head: Option<String>,
}
/// `git.commit { cwd, message, allowMarkers?, branch?, head? }`: see
/// [`as_shown`].
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Commit {
    #[serde(deserialize_with = "lenient")]
    cwd: Option<ProjectPath>,
    #[serde(deserialize_with = "lenient")]
    message: Option<String>,
    /// The conflict markers in what is staged are meant to be there.
    #[serde(deserialize_with = "lenient")]
    allow_markers: Option<bool>,
    #[serde(deserialize_with = "lenient")]
    branch: Option<String>,
    #[serde(deserialize_with = "lenient")]
    head: Option<String>,
}

/// Refuses when the checkout is no longer on the `branch` and `head` that
/// `git.status` gave and the user decided on: an agent may have committed or
/// switched since. Without them nothing is checked.
async fn as_shown(root: &Path, branch: Option<&str>, head: Option<&str>, not: &str) -> Result<()> {
    if let Some(expected) = branch {
        let now = freshness::checked_out(root).await?;
        if now.as_deref() != Some(expected) {
            let now = now.unwrap_or_else(|| "No branch".into());
            bail!("{now} is checked out now, not {expected}. {not} Look again, then retry.");
        }
    }
    if let Some(expected) = head {
        // Before the first commit HEAD reads as empty too, and a push of an
        // empty source deletes the branch.
        if expected.is_empty() {
            bail!("\"head\" names no commit. {not}");
        }
        let now = read(root, &["rev-parse", "--verify", "--quiet", "HEAD"])
            .await?
            .unwrap_or_default();
        if now != expected {
            bail!("The branch has moved since you looked. {not} Look again, then retry.");
        }
    }
    Ok(())
}

/// The requested directory, canonical, and the root of its repository.
async fn repository(cwd: &Option<ProjectPath>) -> Result<(PathBuf, PathBuf)> {
    let cwd = paths::canonicalize(Path::new(cwd.as_ref().map_or("", ProjectPath::as_str)))?;
    let root = root(&cwd).await?;
    Ok((cwd, root))
}

/// `git.status`: the branch, its upstream and default branch as last fetched
/// (`git.fetch`), and the files changed. A file a merge left unresolved says
/// what is left of it (`conflict`, see [`conflicts`]).
async fn status(params: Repo) -> Result<Value> {
    let (_, root) = repository(&params.cwd).await?;
    let argv = args(&[
        "status",
        "--porcelain",
        "-z",
        "--branch",
        "--untracked-files=all",
    ]);
    // HEAD's commit: a client that keys work on the branch's tip (Review's
    // pull request draft) notices a new commit even when the file list and
    // the ahead count look the same. None before the first commit.
    let (result, head) = tokio::try_join!(
        run(&root, &argv),
        read(&root, &["rev-parse", "--verify", "--quiet", "HEAD"])
    )?;
    if !result.ok {
        return Err(read_error(&result, "git status failed"));
    }
    let (header, body) = if result.stdout.starts_with("## ") {
        result
            .stdout
            .split_once('\0')
            .unwrap_or((&result.stdout, ""))
    } else {
        ("", result.stdout.as_str())
    };
    let (upstream, ahead, behind) = branch_header(header);
    let branch = header_branch(header);
    let head = head.filter(|hash| !hash.is_empty());
    let base = match &head {
        Some(_) => freshness::against_default(&root, branch.as_deref()).await?,
        None => Value::Null,
    };
    let mut files = porcelain(body);
    conflicts::mark(&root, &mut files);
    Ok(
        json!({"branch":branch,"files":files,"upstream":upstream,"ahead":ahead,"behind":behind,"base":base,"root":root,"head":head}),
    )
}

/// How many files of the checkout at `cwd` have changes no commit has.
pub(crate) async fn uncommitted(cwd: &Path) -> Result<usize> {
    let argv = args(&["status", "--porcelain", "-z", "--untracked-files=all"]);
    let result = run(cwd, &argv).await?;
    if !result.ok {
        return Err(read_error(&result, "git status failed"));
    }
    let files = porcelain(&result.stdout);
    // A file staged in part has a row for each side.
    let paths: std::collections::BTreeSet<_> =
        files.iter().filter_map(|f| f["path"].as_str()).collect();
    Ok(paths.len())
}

/// `git.log`: the newest commits (5 by default, at most 50).
async fn log(params: Log) -> Result<Value> {
    let (_, root) = repository(&params.cwd).await?;
    let limit = params
        .limit
        .filter(|n| *n > 0)
        .unwrap_or(5)
        .min(50)
        .to_string();
    let result = run(
        &root,
        &args(&["log", "-n", &limit, "--pretty=format:%h%x00%s%x00%at"]),
    )
    .await?;
    let commits: Vec<_> = if !result.ok {
        vec![]
    } else {
        log_rows(&result.stdout)
    };
    Ok(json!({"commits":commits}))
}

/// `git.diff`: the working tree's (or the index's) diff, of one path or the
/// whole tree, or an untracked file's whole content.
async fn diff(params: Diff) -> Result<Value> {
    let (_, root) = repository(&params.cwd).await?;
    let untracked = params.untracked.unwrap_or(false);
    let argv = diff_args(
        &root,
        params.path.as_deref().unwrap_or(""),
        params.old_path.as_deref(),
        params.staged.unwrap_or(false),
        untracked,
        &[],
    )?;
    let result = run(&root, &argv).await?;
    if !result.ok && !(untracked && !result.stdout.is_empty()) {
        return Err(read_error(&result, "git diff failed"));
    }
    Ok(patch(result.stdout))
}

/// The command behind `git.diff`, with `extra` options. [`lines::apply`] runs
/// the same one to know what the user was looking at.
fn diff_args(
    root: &Path,
    path: &str,
    old: Option<&str>,
    staged: bool,
    untracked: bool,
    extra: &[&str],
) -> Result<Vec<String>> {
    let mut argv = args(&["-c", "core.quotepath=false", "diff", "--no-color"]);
    argv.extend(args(extra));
    if untracked {
        if path.is_empty() {
            bail!("untracked diff requires a path");
        }
        if path.ends_with(['/', '\\']) {
            bail!("untracked diff path is a directory");
        }
        argv.extend(args(&["--no-index", "--", "/dev/null"]));
        argv.push(new_file(root, path)?);
        return Ok(argv);
    }
    if staged {
        argv.push("--staged".into());
    }
    if !path.is_empty() {
        let old = old.filter(|old| !old.is_empty());
        if old.is_some() {
            argv.push("-M".into());
        }
        argv.push("--".into());
        for name in old.into_iter().chain([path]) {
            argv.push(literal(&operand(root, name)?));
        }
    }
    Ok(argv)
}

/// `git.numstat`: added and removed lines per file.
async fn numstat_files(params: Numstat) -> Result<Value> {
    let (_, root) = repository(&params.cwd).await?;
    let mut argv = args(&["-c", "core.quotepath=false", "diff", "--numstat"]);
    if params.staged.unwrap_or(false) {
        argv.push("--staged".into());
    }
    let result = run(&root, &argv).await?;
    if !result.ok {
        return Err(read_error(&result, "git diff failed"));
    }
    Ok(json!({"files":numstat(&result.stdout)}))
}

/// `git.commitDiff`: one commit's patch, of one path or all of it.
async fn commit_diff(params: CommitDiff) -> Result<Value> {
    let (_, root) = repository(&params.cwd).await?;
    let path = params.path.as_deref().unwrap_or("");
    let hash = params.hash.as_deref().unwrap_or("").trim();
    if !(4..=40).contains(&hash.len()) || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("not a commit hash");
    }
    let mut argv = args(&["show", "--format=", "--patch", hash]);
    if !path.is_empty() {
        argv.push("--".into());
        argv.push(literal(&operand(&root, path)?));
    }
    let result = run(&root, &argv).await?;
    if !result.ok {
        return Err(read_error(&result, "git show failed"));
    }
    Ok(patch(result.stdout))
}

/// `git.discard`: one file's unstaged changes, never a folder or the whole
/// tree: a tracked file returns to what the index holds (staged work is
/// kept), and an untracked file is deleted. Nothing else is touched. The
/// answer's `undo` is for `git.undoDiscard`; only a file too large to keep has
/// none. One that cannot be kept for any other reason is not discarded.
async fn discard(params: FileTarget) -> Result<Value> {
    let (_, root) = repository(&params.cwd).await?;
    let _alone = exclusive(&root).await;
    let path = params.path.as_deref().unwrap_or("");
    if path.is_empty() {
        bail!("discard requires a file path");
    }
    let target = operand(&root, path)?;
    let file = root.join(&target);
    if file.is_dir() && !is_link(&file) {
        bail!("discard takes one file, not a folder");
    }
    let Some(change) = unstaged(&root, &target).await? else {
        bail!("nothing to discard in {target}");
    };
    // Out of the way before anything replaces it: what is kept is then the
    // very file that went, whoever wrote to it last. Dropped early (an error,
    // a call given up) it goes back.
    let aside = undo::Aside::take(&file)?;
    let kept = match &aside {
        Some(aside) if undo::too_large(aside.path()) => Ok(None),
        Some(aside) => undo::keep(&root, aside.path()).await.map(Some),
        None => Ok(Some(undo::Before::Absent)),
    };
    let before = match kept {
        Ok(before) => before,
        Err(error) => {
            if let Some(aside) = aside {
                aside.put_back()?;
            }
            bail!("{target} was not discarded, because it could not be kept for an undo: {error}");
        }
    };
    let mut output = String::new();
    if change != '?' {
        let restore = args(&["restore", "--worktree", "--", &literal(&target)]);
        match act(&root, restore).await {
            Ok(done) => output = done["output"].as_str().unwrap_or("").into(),
            Err(error) => {
                if let Some(aside) = aside {
                    aside.put_back()?;
                }
                return Err(error);
            }
        }
    }
    let undo = match before {
        Some(before) if !undo::too_large(&file) => match undo::State::read(&file) {
            Ok(after) => Some(undo::remember(&root, &target, before, &after)),
            Err(error) => {
                // Says where the discarded file is when its place is taken.
                if let Some(aside) = aside {
                    aside.put_back()?;
                }
                return Err(error);
            }
        },
        _ => None,
    };
    if let Some(aside) = aside {
        aside.release();
    }
    let mut answer = json!({"ok":true,"output":output});
    if let Some(undo) = undo {
        answer["undo"] = json!(undo);
    }
    Ok(answer)
}

/// How the work tree's `target` differs from the index, as `git status` marks
/// it (`?` for a new file); None when it does not, or git ignores it.
async fn unstaged(root: &Path, target: &str) -> Result<Option<char>> {
    let mut argv = args(&["status", "--porcelain", "-z", "--untracked-files=all", "--"]);
    argv.push(literal(target));
    let status = run(root, &argv).await?;
    if !status.ok {
        return Err(read_error(&status, "git status failed"));
    }
    // Git names a file with `/` everywhere.
    let name = target.replace(std::path::MAIN_SEPARATOR, "/");
    Ok(porcelain(&status.stdout)
        .iter()
        .filter(|row| row["path"] == name.as_str())
        .filter_map(|row| row["unstaged"].as_str()?.chars().next())
        // Deleted in the index and written again, a file has a row for each.
        .find(|mark| *mark != ' '))
}

/// `git.stage` (`add`) or `git.unstage` (`unstage`): one path, or else the
/// requested directory. Staging a folder leaves out the files whose conflict
/// is not resolved, and names them (`skipped`): git takes staging such a file
/// for its resolution. Staging one by name is the caller's decision.
async fn stage(params: FileTarget, add: bool) -> Result<Value> {
    let (cwd, root) = repository(&params.cwd).await?;
    let path = params.path.as_deref().unwrap_or("");
    let target = if path.is_empty() {
        let relative = cwd
            .strip_prefix(&root)
            .map_err(|_| anyhow!("cwd is outside repository"))?;
        if relative.as_os_str().is_empty() {
            ".".into()
        } else {
            relative.to_string_lossy().into_owned()
        }
    } else {
        operand(&root, path)?
    };
    let mut argv = if add {
        args(&["add", "-A", "--"])
    } else {
        args(&["reset", "-q", "HEAD", "--"])
    };
    argv.push(literal(&target));
    if !add {
        return act(&root, argv).await;
    }
    let _alone = exclusive(&root).await;
    let mut skipped = conflicts::open(&root).await?;
    skipped.retain(|path| *path != target);
    if skipped.is_empty() {
        return act(&root, argv).await;
    }
    stage_others(&root, &target, &skipped).await?;
    Ok(json!({"ok":true,"skipped":skipped}))
}

/// Stage what changed under `target`, file by file, but for `skipped`. Newer
/// gits (2.56) stage every unmerged file in the folder `add -A` is given,
/// `:(exclude)` or not.
async fn stage_others(root: &Path, target: &str, skipped: &[String]) -> Result<()> {
    /// Well inside what Windows takes as one command line.
    const COMMAND_BYTES: usize = 16 * 1024;
    let mut argv = args(&["status", "--porcelain", "-z", "--untracked-files=all"]);
    argv.extend(["--no-renames".into(), "--".into(), literal(target)]);
    let status = run(root, &argv).await?;
    if !status.ok {
        return Err(read_error(&status, "git status failed"));
    }
    let files = porcelain(&status.stdout);
    let mut paths: std::collections::VecDeque<String> = files
        .iter()
        .filter(|row| row["unstaged"] != " ")
        .filter_map(|row| row["path"].as_str())
        .filter(|path| !skipped.iter().any(|skip| skip == path))
        .map(|path| format!(":(top,literal){path}"))
        .collect();
    while !paths.is_empty() {
        let mut argv = args(&["add", "-A", "--"]);
        let mut bytes = 0;
        while let Some(path) =
            paths.pop_front_if(|path| bytes == 0 || bytes + path.len() < COMMAND_BYTES)
        {
            bytes += path.len();
            argv.push(path);
        }
        act(root, argv).await?;
    }
    Ok(())
}

/// `git.commit`. Refused while a conflict is unresolved, or when what is
/// staged still holds conflict markers.
async fn commit(params: Commit) -> Result<Value> {
    let (_, root) = repository(&params.cwd).await?;
    let message = params.message.as_deref().unwrap_or("");
    if message.trim().is_empty() {
        bail!("empty commit message");
    }
    as_shown(
        &root,
        params.branch.as_deref(),
        params.head.as_deref(),
        "Nothing was committed.",
    )
    .await?;
    if !params.allow_markers.unwrap_or(false) {
        conflicts::refuse_staged(&root).await?;
    }
    let argv = args(&["commit", "-m", message]);
    acted(run_within(&root, &argv, COMMIT_TIMEOUT).await?, &argv)
}

/// `git.init`: start tracking a folder that is in no repository yet. It adds
/// `.git` and nothing else: what goes in the first commit is the user's call.
async fn init(params: Repo) -> Result<Value> {
    let cwd = params.cwd.as_ref().map_or("", ProjectPath::as_str);
    let cwd = paths::canonicalize(Path::new(cwd))?;
    if let Ok(root) = root(&cwd).await {
        bail!("{} is already tracked by Git", root.display());
    }
    let home = claudemon::harness_bin::home_dir();
    let home = home.and_then(|home| paths::canonicalize(&home).ok());
    if cwd.parent().is_none() || home.as_deref() == Some(cwd.as_path()) {
        bail!(
            "Git would track everything in {}. Choose a project folder.",
            cwd.display()
        );
    }
    act(&cwd, args(&["init"])).await
}

/// `git.pull`: fast-forward only, never a merge commit, never an editor. It
/// signs in as a push does ([`run_remote`]), so like one it never runs an
/// `uploadpack` command from the repository's config and never fetches a
/// submodule (see [`publish_args`]).
async fn pull(params: Repo) -> Result<Value> {
    let (_, root) = repository(&params.cwd).await?;
    let argv = args(&[
        "pull",
        "--ff-only",
        "--recurse-submodules=no",
        "--upload-pack=git-upload-pack",
    ]);
    act_remote(&root, argv).await
}

/// `git.push`: the checked-out branch, published under its own name exactly
/// as `pr.create` publishes it ([`publish_branch`]: `git push [-u] <remote>
/// refs/heads/<b>:refs/heads/<b>`, never forced). Never the upstream's
/// merge ref: a branch made from `origin/main` tracks `refs/heads/main`,
/// and following that would push the branch onto main. `-u` unless the
/// upstream already names this branch, so after the push it tracks
/// `<remote>/<b>` (an agent's new worktree branch, or one made from
/// `origin/main`); the reply then names it as `tracking`. The remote is [`push_remote`]'s; a detached
/// HEAD is refused. With `head`, that very commit is pushed, whatever is
/// committed meanwhile.
async fn push(params: Push) -> Result<Value> {
    use crate::services::workspace::pull_requests::create::check_name;
    let (_, root) = repository(&params.cwd).await?;
    let branch = freshness::checked_out(&root)
        .await?
        .ok_or_else(|| anyhow!("HEAD is detached. Check out a branch, then push."))?;
    check_name(&branch, "the checked-out branch")?;
    as_shown(
        &root,
        params.branch.as_deref(),
        params.head.as_deref(),
        "Nothing was pushed.",
    )
    .await?;
    let remote = push_remote(&root, &branch).await?;
    if check_name(&remote, "remote").is_err() {
        bail!("refusing to push to the remote {remote:?}: not a usable remote name");
    }
    let merge = format!("refs/heads/{branch}");
    // Track `<remote>/<b>` unless the upstream already names this branch
    // (on any remote, so a `pushRemote` fork workflow keeps pulling from
    // its upstream): an upstream on `main` (a branch made from
    // `origin/main`) would keep Review counting against main after the
    // push, and `.` is no remote.
    let tracked = config_value(&root, &format!("branch.{branch}.remote"))
        .await?
        .is_some_and(|r| r != ".")
        && config_value(&root, &format!("branch.{branch}.merge"))
            .await?
            .as_ref()
            == Some(&merge);
    let mut tracks = !tracked;
    let mut reply = match params.head {
        None => publish_branch(&root, &remote, &branch, !tracked).await?,
        // `-u` takes a branch and not a commit, so the upstream is set after.
        Some(head) => {
            refuse_option_names(&remote, &branch)?;
            let argv = publish_commit_args(&remote, &head, &branch);
            let reply = act_remote(&root, argv).await?;
            if !tracked {
                // Pushed already: what fails here is no reason to say it was not.
                for (key, value) in [("remote", &remote), ("merge", &merge)] {
                    let key = format!("branch.{branch}.{key}");
                    let argv = args(&["config", "--replace-all", &key, value]);
                    tracks &= act(&root, argv).await.is_ok();
                }
            }
            reply
        }
    };
    if tracks {
        reply["tracking"] = json!(format!("{remote}/{branch}"));
    }
    Ok(reply)
}

/// One config value, None when unset or empty.
async fn config_value(root: &Path, key: &str) -> Result<Option<String>> {
    Ok(read(root, &["config", "--get", key])
        .await?
        .filter(|v| !v.is_empty()))
}

/// Where `git.push` sends `branch`: `branch.<b>.pushRemote`, then
/// `remote.pushDefault`, then the upstream's remote, then `origin`, then the
/// only remote. `.` (the repository itself, a local upstream) is never a
/// destination and is passed over.
async fn push_remote(root: &Path, branch: &str) -> Result<String> {
    for key in [
        format!("branch.{branch}.pushRemote"),
        "remote.pushDefault".to_owned(),
        format!("branch.{branch}.remote"),
    ] {
        if let Some(remote) = config_value(root, &key).await?.filter(|r| r != ".") {
            return Ok(remote);
        }
    }
    let remotes = read(root, &["remote"]).await?.unwrap_or_default();
    let remotes: Vec<&str> = remotes
        .lines()
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .collect();
    if remotes.contains(&"origin") {
        return Ok("origin".to_owned());
    }
    match remotes.as_slice() {
        [only] => Ok((*only).to_owned()),
        [] => bail!("This repository has no remote to push to. Add one, then push."),
        _ => bail!(
            "No upstream branch is configured and there is no origin. Set an upstream with git push --set-upstream, then retry."
        ),
    }
}

/// The argv that publishes exactly `branch` to `remote`, never forced: an
/// explicit `refs/heads/<branch>:refs/heads/<branch>` refspec, so neither
/// `push.default` (`matching`, `upstream`, ...) nor `remote.<name>.push` nor
/// an upstream tracking another branch can widen or redirect what is pushed.
/// `-u` records `<remote>/<branch>` as the upstream. Both names must already
/// be checked (`pull_requests::create::check_name`): neither may start with
/// `-`, and the refspec is built here, never taken from a caller.
pub(crate) fn publish_args(remote: &str, branch: &str, set_upstream: bool) -> Vec<String> {
    push_args(
        remote,
        &format!("refs/heads/{branch}"),
        branch,
        set_upstream,
    )
}

/// [`publish_args`] for one commit of the branch. `head` is what
/// [`as_shown`] found equal to HEAD, so never an option or another ref.
pub(crate) fn publish_commit_args(remote: &str, head: &str, branch: &str) -> Vec<String> {
    push_args(remote, head, branch, false)
}

fn push_args(remote: &str, source: &str, branch: &str, set_upstream: bool) -> Vec<String> {
    // `--receive-pack`: never a `remote.<name>.receivepack` command from
    // the repository's config. `--recurse-submodules=no`: never a
    // submodule's push, which would read the submodule's own config
    // (unchecked by [`connection_overrides`]) with the `-c` helpers
    // inherited, whatever `push.recurseSubmodules` says.
    let mut argv = args(&[
        "push",
        "--receive-pack=git-receive-pack",
        "--recurse-submodules=no",
    ]);
    if set_upstream {
        argv.push("-u".into());
    }
    argv.push(remote.to_owned());
    argv.push(format!("{source}:refs/heads/{branch}"));
    argv
}

/// Publish `branch` to `remote` (see [`publish_args`]) from the repository
/// holding `cwd`.
pub(crate) async fn publish_branch(
    cwd: &Path,
    remote: &str,
    branch: &str,
    set_upstream: bool,
) -> Result<Value> {
    refuse_option_names(remote, branch)?;
    act_remote(cwd, publish_args(remote, branch, set_upstream)).await
}

/// Run one changing git command, with a readable error when it fails.
async fn act(root: &Path, argv: Vec<String>) -> Result<Value> {
    acted(run(root, &argv).await?, &argv)
}

/// [`act`] for a command that talks to a remote ([`run_remote`]).
async fn act_remote(root: &Path, argv: Vec<String>) -> Result<Value> {
    acted(
        run_remote_within(root, &argv, TRANSFER_TIMEOUT).await?,
        &argv,
    )
}

fn acted(result: Output, argv: &[String]) -> Result<Value> {
    if !result.ok {
        bail!(
            "{}",
            failure(
                &result,
                &format!("git {} failed", argv[if argv[0] == "-c" { 2 } else { 0 }])
            )
        );
    }
    Ok(json!({"ok":true,"output":result.stdout}))
}
pub fn format_action_error(raw: &str, fallback: &str) -> String {
    let message = raw.trim();
    let message = if message.is_empty() {
        fallback
    } else {
        message
    };
    let lower = message.to_lowercase();
    for (needles, summary) in [
        (
            &[
                "you have unmerged paths",
                "fix conflicts",
                "conflict (",
                "merge conflict",
            ][..],
            "Merge conflicts need resolution before this git action can continue. Resolve the conflicted files, stage them, then retry.",
        ),
        (
            &["no changes added to commit", "nothing to commit"][..],
            "Nothing is staged to commit. Stage files in Review, then commit again.",
        ),
        (
            &["no upstream branch"][..],
            "No upstream branch is configured. Set an upstream with git push --set-upstream, then retry.",
        ),
        (
            &["not possible to fast-forward", "diverging branches"][..],
            "This branch and its upstream have both moved, so it cannot be fast-forwarded. Rebase or merge in a terminal, then retry.",
        ),
        (
            &[
                "non-fast-forward",
                "fetch first",
                "updates were rejected",
                "rejected",
            ][..],
            "Push was rejected because the remote has changes this branch does not have. Pull or rebase, resolve anything needed, then retry.",
        ),
    ] {
        if needles.iter().any(|s| lower.contains(s)) {
            return format!("{summary}\n\n{message}");
        }
    }
    message.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn status_header_names_the_branch_rev_parse_would() {
        for (header, branch) in [
            ("## master", Some("master")),
            (
                "## feat/x...origin/feat/x [ahead 1, behind 2]",
                Some("feat/x"),
            ),
            ("## m...origin/m [gone]", Some("m")),
            ("## m [ahead 3]", Some("m")),
            ("## HEAD (no branch)", None),
            ("## No commits yet on main", None),
            ("## Initial commit on main", None),
            ("M a.ts", None),
            ("", None),
        ] {
            assert_eq!(header_branch(header).as_deref(), branch, "{header}");
        }
    }
    #[test]
    fn branch_and_log_parsers_retain_legacy_vectors() {
        for (header, upstream, ahead, behind) in [
            ("## master", Value::Null, 0, 0),
            ("## master...origin/master", json!("origin/master"), 0, 0),
            (
                "## m...origin/m [ahead 1, behind 2]",
                json!("origin/m"),
                1,
                2,
            ),
            ("## m...origin/m [ahead 3]", json!("origin/m"), 3, 0),
            ("## m...origin/m [gone]", Value::Null, 0, 0),
            ("## HEAD (no branch)", Value::Null, 0, 0),
            ("## No commits yet on main", Value::Null, 0, 0),
            ("M a.ts", Value::Null, 0, 0),
        ] {
            assert_eq!(branch_header(header), (upstream, ahead, behind), "{header}");
        }
        assert_eq!(
            log_rows("abc123\0first subject\x001700000000\ndef456\0second\x001700000001\n"),
            vec![
                json!({"hash":"abc123","subject":"first subject","authoredAt":1700000000}),
                json!({"hash":"def456","subject":"second","authoredAt":1700000001})
            ]
        );
        assert!(log_rows("abc\0s\0notanumber\n\0empty hash\x001700000000\n").is_empty());
    }
    #[test]
    fn a_patch_is_cut_by_what_its_json_takes() {
        assert_eq!(patch_end("ab\ncd\n", 100), None);
        assert_eq!(patch_end("ab\ncd\n", 8), None);
        assert_eq!(patch_end("ab\ncd\n", 7), Some(3), "after a whole line");
        assert_eq!(patch_end("aé\u{1}bcdef", 9), Some(4), "inside the first");
        assert_eq!(patch_end("\"\"\"\"\"", 7), Some(3));
    }
    #[test]
    fn real_command_prefix_applies_to_the_diff_family() {
        for subcommand in DIFF_FAMILY.iter().copied().chain(["status", "rev-parse"]) {
            let incoming = args(&["-c", "core.quotepath=false", subcommand, "fixture-argument"]);
            let cmd = command(Path::new("fixture-cwd"), &incoming);
            let argv: Vec<_> = cmd
                .as_std()
                .get_args()
                .map(|s| s.to_str().unwrap())
                .collect();
            let prefix: Vec<_> = GIT_NO_EXEC.iter().flat_map(|pair| ["-c", *pair]).collect();
            assert_eq!(&argv[..prefix.len()], prefix);
            assert_eq!(
                &argv[prefix.len()..prefix.len() + 3],
                ["-c", "core.quotepath=false", subcommand]
            );
            let tail = &argv[prefix.len() + 3..];
            assert_eq!(
                tail,
                if DIFF_FAMILY.contains(&subcommand) {
                    &[
                        "--no-ext-diff",
                        "--src-prefix=a/",
                        "--dst-prefix=b/",
                        "fixture-argument",
                    ][..]
                } else {
                    &["fixture-argument"][..]
                }
            );
            assert_eq!(
                cmd.as_std().get_current_dir(),
                Some(Path::new("fixture-cwd"))
            );
        }
        // The old Go syntax sweep retires; this service has one constructor,
        // exercised above, and every operation delegates to its owned runner.
        // A Windows checkout may carry CRLF line endings.
        let source = include_str!("git.rs").replace("\r\n", "\n");
        let own = source.split("#[cfg(test)]\nmod tests").next().unwrap();
        assert_eq!(own.matches("Command::new(\"git\")").count(), 1);
        assert!(own.contains("let mut command = command(cwd, args);"));
    }
    #[tokio::test]
    async fn actual_status_suppresses_a_configured_monitor_without_running_it() {
        let root = tempfile::tempdir().unwrap();
        let control = tempfile::tempdir().unwrap();
        let empty = control.path().join("config");
        std::fs::write(&empty, "").unwrap();
        let template = control.path().join("template");
        std::fs::create_dir(&template).unwrap();
        let make = || {
            let mut command = std::process::Command::new("git");
            command
                .current_dir(root.path())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", &empty)
                .env("GIT_CONFIG_SYSTEM", &empty)
                .env_remove("GIT_CONFIG")
                .env_remove("GIT_CONFIG_PARAMETERS")
                .env_remove("GIT_CONFIG_COUNT")
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .env_remove("GIT_OBJECT_DIRECTORY")
                .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES");
            command
        };
        for argv in [
            vec!["init", "--quiet", "--template", template.to_str().unwrap()],
            vec!["config", "core.attributesFile", empty.to_str().unwrap()],
        ] {
            let output = make().args(argv).output().unwrap();
            assert!(output.status.success());
        }
        std::fs::write(root.path().join("tracked"), "fixture\n").unwrap();
        assert!(make().args(["add", "tracked"]).status().unwrap().success());
        let sentinel = root.path().join("monitor-must-not-exist");
        assert!(
            make()
                .args(["config", "core.fsmonitor", sentinel.to_str().unwrap()])
                .status()
                .unwrap()
                .success()
        );
        // The control attempts a nonexistent executable, never repository code.
        let attempted = make().args(["status", "--porcelain"]).output().unwrap();
        assert!(
            String::from_utf8_lossy(&attempted.stderr).contains("monitor-must-not-exist"),
            "monitor fixture was not exercised: {}",
            String::from_utf8_lossy(&attempted.stderr)
        );
        let guarded = run(root.path(), &args(&["status", "--porcelain"]))
            .await
            .unwrap();
        assert!(guarded.ok);
        assert!(guarded.stdout.contains("tracked"));
        assert!(
            !guarded.stderr.contains("monitor-must-not-exist"),
            "{}",
            guarded.stderr
        );
        assert!(
            crate::services::workspace::files::call(
                "fs.listEntries",
                json!({"path":root.path()}),
                root.path()
            )
            .is_ok()
        );
    }
}
