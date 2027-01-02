//! Claude Code's hooks, as claudemon uses them.
//!
//! Normal (stream) sessions use none. A terminal (PTY) session gets ours for
//! that launch alone, through `--settings` ([`launch_settings`]); the user's
//! own settings files are never given any. What an earlier version or
//! `claudemon init` left in them is stripped at host startup
//! ([`strip_legacy_at`]), or by `claudemon init --remove`.
//!
//! `claudemon init` without `--remove` still merges the hooks into the user's
//! `~/.claude/settings.json`, for a standalone daemon. It is deprecated.
//! Global hooks fire for every Claude process on the machine, stream sessions
//! included, and on Windows each one starts Git Bash plus curl.
//!
//! The hook schema Claude Code expects per event is:
//!
//! ```jsonc
//! "EventName": [
//!   { "matcher": "..." /* optional for tool events */,
//!     "hooks": [
//!       { "type": "command", "command": "..." }
//!     ]
//!   }
//! ]
//! ```
//!
//! We identify our own entries by a tagged command string so re-running
//! `init` doesn't append duplicates.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use anyhow::{Context, Result};
use directories::BaseDirs;
use serde_json::{json, Value};

use super::settings_file::{self, write_atomic, Node};
use crate::session::state::HookEventKind;

/// Hook events claudemon registers, derived from `HookEventKind::REGISTERABLE`.
///
/// This is the single source of truth: add/remove a variant from
/// `HookEventKind::REGISTERABLE` and this list updates automatically.
const HOOK_EVENTS: &[&str] = {
    // Build a &[&str] from the REGISTERABLE slice.  We can't call methods in
    // a const context without const fn, so we enumerate explicitly — but the
    // assignment is mechanically derived from `HookEventKind::REGISTERABLE`.
    //
    // NOTE: The length assertion below ensures this slice stays in sync.
    &[
        HookEventKind::SessionStart.as_str(),
        HookEventKind::SessionEnd.as_str(),
        HookEventKind::UserPromptSubmit.as_str(),
        HookEventKind::PreToolUse.as_str(),
        HookEventKind::PostToolUse.as_str(),
        HookEventKind::PermissionRequest.as_str(),
        HookEventKind::Notification.as_str(),
        HookEventKind::Stop.as_str(),
        HookEventKind::StopFailure.as_str(),
        HookEventKind::SubagentStart.as_str(),
        HookEventKind::SubagentStop.as_str(),
        HookEventKind::PreCompact.as_str(),
        HookEventKind::PostCompact.as_str(),
        HookEventKind::Elicitation.as_str(),
    ]
};

/// Marker we embed in our command so we can find (and update) our entries
/// without trampling user-added hooks.
const TAG: &str = "# claudemon-hook";

/// Marker for our statusLine forwarder, kept distinct from the hook tag so the
/// two are matched independently.
const STATUS_TAG: &str = "# claudemon-statusline";

/// Sibling key we stash the user's untouched statusLine command under when we
/// wrap it. Recovering their command by re-parsing our shell one-liner is
/// guesswork the moment either end of it changes, and the command is the only
/// copy they have — so the verbatim original travels with the entry and both
/// the overlay path and `strip_our_entries` read it back from there.
const STATUS_STASH_KEY: &str = "claudemonOriginalCommand";

/// The `stdin`-replay prefix shared by our forward and the pipe into the user's
/// own command, so the wrapper and the unwrapper can't drift apart.
const PIPE_INPUT: &str = "printf '%s' \"$i\" | ";

fn hook_command(hook_port: u16) -> String {
    format!(
        "curl -s -X POST http://127.0.0.1:{hook_port}/hook -H \"content-type: application/json\" -d @- {TAG}"
    )
}

/// Build the statusLine command claudemon installs. It reads Claude Code's
/// statusLine JSON from stdin once, forwards a copy to `/statusline`, then —
/// when the user already had a statusLine — pipes the same JSON to their
/// original command so their terminal line keeps rendering unchanged.
///
/// Runs in the same bash/sh Claude uses for hook commands (the hook command
/// relies on `-d @-` and `#` comments, so a shell is guaranteed). The trailing
/// `STATUS_TAG` comment both marks the entry as ours and is inert at runtime.
fn status_line_command(hook_port: u16, inner: Option<&str>) -> String {
    // `--max-time 2` so an unresponsive daemon can never stall the (frequently
    // re-run, latency-sensitive) status line; connection-refused already fails
    // fast when the daemon is simply down.
    let forward = format!(
        "{PIPE_INPUT}curl -s --max-time 2 -X POST http://127.0.0.1:{hook_port}/statusline -H \"content-type: application/json\" -d @- >/dev/null 2>&1"
    );
    match inner {
        Some(cmd) => format!("i=$(cat); {forward}; {PIPE_INPUT}{cmd} {STATUS_TAG}"),
        None => format!("i=$(cat); {forward} {STATUS_TAG}"),
    }
}

/// Build the whole `statusLine` entry we install: our wrapper command plus, when
/// we wrapped something, the user's original stashed verbatim beside it.
fn status_line_entry(hook_port: u16, inner: Option<&str>) -> Value {
    let mut entry = json!({
        "type": "command",
        "command": status_line_command(hook_port, inner),
    });
    if let (Some(inner), Some(obj)) = (inner, entry.as_object_mut()) {
        obj.insert(
            STATUS_STASH_KEY.to_string(),
            Value::String(inner.to_string()),
        );
    }
    entry
}

/// Whether `command` is a hook command an earlier version wrote. A tag alone is
/// not proof: someone may have built on our line. Every shape there was:
/// - `claudemon init`, on any port, the header first in single quotes, then
///   (for Windows) in double ones;
/// - the first Electron releases, always on port 7890: with a tag of their
///   own, then (for Windows) with none.
fn is_our_hook(command: &str) -> bool {
    const ELECTRON: [&str; 3] = [
        "curl -s -X POST http://localhost:7890/hook -H 'Content-Type: application/json' -d \"$(cat)\" # workspacer-managed",
        "curl -s -X POST http://localhost:7890/hook -H 'Content-Type: application/json' -d @- # workspacer-managed",
        "curl -s -X POST http://localhost:7890/hook -H \"Content-Type: application/json\" -d @-",
    ];
    if ELECTRON.contains(&command) {
        return true;
    }
    port_after(command, "curl -s -X POST http://127.0.0.1:").is_some_and(|(port, _)| {
        let ours = hook_command(port);
        command == ours || command == ours.replace('"', "'")
    })
}

/// The port number following `prefix` in `command`, and what comes after it.
fn port_after<'a>(command: &'a str, prefix: &str) -> Option<(u16, &'a str)> {
    let rest = command.strip_prefix(prefix)?;
    let end = rest.find(|c: char| !c.is_ascii_digit())?;
    Some((rest[..end].parse().ok()?, &rest[end..]))
}

/// What a settings doc's `statusLine` is to us.
#[derive(Debug, PartialEq, Eq)]
enum StatusLine {
    /// Not ours (or not there).
    Theirs,
    /// Our forwarder, with nothing of the user's in it.
    Bare,
    /// Our wrapper around this command of the user's.
    Around(String),
    /// It has our tag but is not what we write, so what in it is the user's
    /// cannot be told. Left alone.
    Unclear,
}

/// The wrapper has had one shape ([`status_line_command`]) since the first
/// version that wrote one; the stash came later, and has to agree.
fn status_line(entry: Option<&Value>) -> StatusLine {
    let Some((entry, command)) =
        entry.and_then(|entry| Some((entry, entry.get("command")?.as_str()?)))
    else {
        return StatusLine::Theirs;
    };
    if !command.contains(STATUS_TAG) {
        return StatusLine::Theirs;
    }
    let inner = || -> Option<Option<&str>> {
        let (port, _) = port_after(
            command,
            &format!("i=$(cat); {PIPE_INPUT}curl -s --max-time 2 -X POST http://127.0.0.1:"),
        )?;
        let bare = status_line_command(port, None);
        if command == bare {
            return Some(None);
        }
        let forward = bare.strip_suffix(STATUS_TAG)?.strip_suffix(' ')?;
        let inner = command
            .strip_prefix(forward)?
            .strip_prefix("; ")?
            .strip_prefix(PIPE_INPUT)?
            .strip_suffix(STATUS_TAG)?
            .strip_suffix(' ')?;
        (!inner.contains(STATUS_TAG)).then_some(Some(inner))
    };
    match (inner(), entry.get(STATUS_STASH_KEY)) {
        (Some(None), None) => StatusLine::Bare,
        (Some(Some(inner)), None) => StatusLine::Around(inner.to_string()),
        (Some(Some(inner)), Some(stash)) if stash == inner => StatusLine::Around(inner.to_string()),
        _ => StatusLine::Unclear,
    }
}

/// The user's own statusLine command, given whatever is in a settings doc's
/// `statusLine`: their command untouched when it isn't ours, the command we
/// wrapped when it is, and `None` when there was nothing to wrap or it cannot
/// be told ([`StatusLine::Unclear`], which callers check first).
fn inner_status_line(entry: Option<&Value>) -> Option<String> {
    match status_line(entry) {
        StatusLine::Theirs => entry?.get("command")?.as_str().map(str::to_string),
        StatusLine::Around(inner) => Some(inner),
        StatusLine::Bare | StatusLine::Unclear => None,
    }
}

fn settings_path() -> Result<PathBuf> {
    let base = BaseDirs::new().context("could not resolve home directory")?;
    Ok(base.home_dir().join(".claude").join("settings.json"))
}

/// First Claude Code release with `type: "http"` hooks (its CHANGELOG, 2.1.63).
/// Claude POSTs the event itself, so a hook costs no process; older CLIs get
/// the curl command. So does `SessionStart` on every one: the CLI skips an
/// HTTP hook there (seen on 2.1.354: "HTTP hooks are not supported for
/// SessionStart"). That event is what says a terminal agent is at its prompt,
/// so without it the session is not listed and its first message never typed.
pub const HTTP_HOOKS_SINCE: (u32, u32, u32) = (2, 1, 63);

fn hook_entry(hook_port: u16, http: bool) -> Value {
    if http {
        json!({ "type": "http", "url": format!("http://127.0.0.1:{hook_port}/hook") })
    } else {
        json!({ "type": "command", "command": hook_command(hook_port) })
    }
}

/// The user-level settings file a Claude child reads: its `CLAUDE_CONFIG_DIR`
/// (a profile, else the one it inherits from this process) or `~/.claude`.
pub fn user_settings_path(env: &HashMap<String, String>) -> Option<PathBuf> {
    let inherited = std::env::var("CLAUDE_CONFIG_DIR").ok();
    env.get("CLAUDE_CONFIG_DIR")
        .or(inherited.as_ref())
        .map(|dir| dir.trim())
        .filter(|dir| !dir.is_empty())
        .map(|dir| PathBuf::from(dir).join("settings.json"))
        .or_else(|| settings_path().ok())
}

/// Whether a Claude launch may clean the settings file its child reads. Off
/// until the process that owns the engine says so, which it does not when it
/// was started with `--no-claudemon-init` or `--no-claude-hooks`.
static CLEAN_AT_LAUNCH: AtomicBool = AtomicBool::new(false);

/// Allow or forbid launches to clean settings files ([`strip_legacy_for`]).
pub fn set_clean_at_launch(allowed: bool) {
    CLEAN_AT_LAUNCH.store(allowed, Ordering::Release);
}

/// What cleaning one settings file came to.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Cleaned {
    pub changed: bool,
    /// What looked like ours and was left because it is not what we wrote.
    pub left: Vec<&'static str>,
}

/// One lock per settings file (links resolved), holding whether this process
/// is done with it. Whoever comes second waits for the first, so a launch
/// never starts its child while the startup cleanup is still on the same file;
/// and one file that does not answer holds up no other.
#[doc(hidden)] // Public for tests, which hold it to stand in for a dead disk.
pub fn settings_file_lock(target: &Path) -> Arc<Mutex<bool>> {
    static FILES: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<bool>>>>> = OnceLock::new();
    let mut files = FILES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    files.entry(target.to_owned()).or_default().clone()
}

/// The file kept changing while we were at it. The next launch tries again.
#[derive(Debug, thiserror::Error)]
#[error("{} kept changing while it was being cleaned", .0.display())]
struct Contended(PathBuf);

/// Take the entries an earlier version merged into `path` back out, once per
/// file per process. Profile settings are symlinks to the primary file, so the
/// write goes to the link's target rather than replacing the link.
pub fn clean_settings(path: &Path) -> Result<Cleaned> {
    anyhow::ensure!(path.is_absolute(), "hook settings path must be absolute");
    let target = match fs::canonicalize(path) {
        Ok(target) => target,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Cleaned::default()),
        Err(err) => return Err(err).with_context(|| format!("resolving {}", path.display())),
    };
    let lock = settings_file_lock(&target);
    let mut done = lock.lock().unwrap_or_else(PoisonError::into_inner);
    if *done {
        return Ok(Cleaned::default());
    }
    let cleaned = strip_file(&target, &mut || {});
    *done = !matches!(&cleaned, Err(err) if err.is::<Contended>());
    cleaned
}

/// [`clean_settings`], logging what it left: whether anything was removed.
pub fn strip_legacy_at(path: &Path) -> Result<bool> {
    let cleaned = clean_settings(path)?;
    for left in cleaned.left {
        tracing::warn!(path = %path.display(), "Claude settings: {left}");
    }
    Ok(cleaned.changed)
}

/// How often a file that changes under us is read again before giving up.
const STRIP_ATTEMPTS: u32 = 5;

/// Remove the entries we wrote from the settings file at `target` (a resolved
/// path), handing a wrapped statusLine back. Everything else in it stays byte
/// for byte, a file with nothing of ours or that does not parse is not
/// written, and none is ever created. A file someone saves meanwhile is read
/// again, and left alone if that goes on. `before_check` is for tests.
fn strip_file(target: &Path, before_check: &mut dyn FnMut()) -> Result<Cleaned> {
    if let (Some(dir), Some(name)) = (target.parent(), target.file_name()) {
        settings_file::sweep_temporaries(dir, |of| name == of);
    }
    for attempt in 0..STRIP_ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let (text, stripped, left) = stripped_text(target)?;
        let Some(stripped) = stripped else {
            return Ok(Cleaned {
                changed: false,
                left,
            });
        };
        if settings_file::replace_if_unchanged(target, &text, &stripped, before_check)? {
            return Ok(Cleaned {
                changed: true,
                left,
            });
        }
    }
    Err(Contended(target.to_owned()).into())
}

/// The file at `target`, what [`strip_file`] would make of it (`None` when
/// there is nothing to remove), and what it would leave with a warning.
fn stripped_text(target: &Path) -> Result<(String, Option<String>, Vec<&'static str>)> {
    // Asked first: reading a pipe takes what it holds, or never returns.
    let meta = fs::metadata(target).with_context(|| format!("reading {}", target.display()))?;
    anyhow::ensure!(meta.is_file(), "{} is not a file", target.display());
    let text =
        fs::read_to_string(target).with_context(|| format!("reading {}", target.display()))?;
    let marks = [
        TAG,
        STATUS_TAG,
        "# workspacer-managed",
        "localhost:7890/hook",
    ];
    if !marks.iter().any(|mark| text.contains(mark)) {
        return Ok((text, None, Vec::new()));
    }
    let (stripped, left) =
        strip_text(&text).with_context(|| format!("parsing {}", target.display()))?;
    Ok((text, stripped, left))
}

/// [`strip_our_entries`] on the file's own text, cutting out our entries and
/// nothing else.
fn strip_text(text: &str) -> Result<(Option<String>, Vec<&'static str>)> {
    let doc = Node::parse(text)?;
    let (want, found) = strip_our_entries(doc.read(text)?);
    if !found.removed {
        return Ok((None, found.left));
    }
    let spans = |members: &[settings_file::Member]| -> Vec<_> {
        members.iter().map(|member| member.span.clone()).collect()
    };
    let mut cuts = Vec::new();
    let mut edits = Vec::new();

    if let Some(entry) = doc.get("statusLine") {
        match status_line(Some(&entry.read(text)?)) {
            StatusLine::Bare => {
                let gone: Vec<bool> = doc
                    .members()
                    .iter()
                    .map(|m| m.key == "statusLine")
                    .collect();
                cuts.extend(settings_file::remove_items(
                    &doc.span,
                    &spans(doc.members()),
                    &gone,
                ));
            }
            StatusLine::Around(inner) => {
                if let Some(command) = entry.get("command") {
                    edits.push((command.span.clone(), serde_json::to_string(&inner)?));
                }
                let gone: Vec<bool> = entry
                    .members()
                    .iter()
                    .map(|m| m.key == STATUS_STASH_KEY)
                    .collect();
                cuts.extend(settings_file::remove_items(
                    &entry.span,
                    &spans(entry.members()),
                    &gone,
                ));
            }
            StatusLine::Theirs | StatusLine::Unclear => {}
        }
    }

    if let Some(hooks) = doc.get("hooks") {
        let mut events_gone = Vec::new();
        for event in hooks.members() {
            let groups = event.value.items();
            let mut groups_gone = Vec::new();
            let mut inner_cuts = Vec::new();
            for group in groups {
                let Some(list) = group.get("hooks") else {
                    groups_gone.push(false);
                    continue;
                };
                let gone = list
                    .items()
                    .iter()
                    .map(|hook| Ok(is_our_entry(&hook.read(text)?)))
                    .collect::<Result<Vec<bool>>>()?;
                let all = !gone.is_empty() && gone.iter().all(|gone| *gone);
                groups_gone.push(all);
                if !all {
                    let items: Vec<_> = list.items().iter().map(|n| n.span.clone()).collect();
                    inner_cuts.extend(settings_file::remove_items(&list.span, &items, &gone));
                }
            }
            let all = !groups.is_empty() && groups_gone.iter().all(|gone| *gone);
            events_gone.push(all);
            if !all {
                let items: Vec<_> = groups.iter().map(|n| n.span.clone()).collect();
                cuts.extend(settings_file::remove_items(
                    &event.value.span,
                    &items,
                    &groups_gone,
                ));
                cuts.extend(inner_cuts);
            }
        }
        cuts.extend(settings_file::remove_items(
            &hooks.span,
            &spans(hooks.members()),
            &events_gone,
        ));
    }

    edits.extend(cuts.into_iter().map(|cut| (cut, String::new())));
    let stripped = settings_file::apply(text, edits);
    // The same removal done on the parsed document must agree.
    anyhow::ensure!(
        serde_json::from_str::<Value>(&stripped).is_ok_and(|doc| doc == want),
        "removing our entries did not come out right"
    );
    Ok((Some(stripped), found.left))
}

/// [`strip_legacy_at`] for the file a child with `env` reads, logging rather
/// than failing a launch. Nothing when the cleanup is turned off.
pub fn strip_legacy_for(env: &HashMap<String, String>) {
    if !CLEAN_AT_LAUNCH.load(Ordering::Acquire) {
        return;
    }
    let Some(path) = user_settings_path(env) else {
        return;
    };
    match strip_legacy_at(&path) {
        Ok(true) => tracing::info!(path = %path.display(), "stripped legacy claudemon hooks"),
        Ok(false) => {}
        Err(err) => tracing::warn!("could not strip legacy claudemon hooks: {err:#}"),
    }
}

/// The settings document a PTY Claude launch passes with `--settings`: the
/// launch's own `--settings` (a profile's, if any) with our hooks for every
/// registered event and the statusLine forwarder layered on. The forwarder
/// wraps the profile's statusLine, else the user's, so their line still renders.
/// Both say in their address that they are of `session_id`, whatever
/// conversation the agent goes on in (`SessionStore::session_in`).
fn launch_doc(
    base: Value,
    user: Option<&Value>,
    hook_port: u16,
    session_id: &str,
    http: bool,
) -> Value {
    let url = |path: &str| format!("http://127.0.0.1:{hook_port}/{path}");
    // An id that a shell would not take as it is stays out.
    let named = super::api::valid_session_id(session_id);
    let own = |path: &str| match named {
        true => format!("{}?terminal={session_id}", url(path)),
        false => url(path),
    };
    let in_shell = |command: &str, path: &str| {
        Value::String(command.replacen(&url(path), &format!("\"{}\"", own(path)), 1))
    };
    let (mut doc, _) = strip_our_entries(base);
    if !doc.is_object() {
        doc = json!({});
    }
    let obj = doc.as_object_mut().expect("checked above");
    if !obj.contains_key("statusLine") {
        if let Some(line) = user.and_then(|user| user.get("statusLine")) {
            obj.insert("statusLine".into(), line.clone());
        }
    }
    let hooks = obj.entry("hooks").or_insert_with(|| json!({}));
    if !hooks.is_object() {
        *hooks = json!({});
    }
    let hooks = hooks.as_object_mut().expect("checked above");
    for event in HOOK_EVENTS {
        let groups = hooks
            .entry((*event).to_string())
            .or_insert_with(|| json!([]));
        if !groups.is_array() {
            *groups = json!([]);
        }
        let http = http && *event != HookEventKind::SessionStart.as_str();
        let mut entry = hook_entry(hook_port, http);
        if http {
            entry["url"] = json!(own("hook"));
        } else {
            entry["command"] = in_shell(&hook_command(hook_port), "hook");
        }
        if *event == HookEventKind::Elicitation.as_str() {
            // The router holds this hook open until the user answers the
            // card (`daemon::hook::ELICITATION_HOLD`); say how long the CLI
            // may wait rather than lean on its default.
            entry["timeout"] = json!(ELICITATION_HOOK_TIMEOUT_SECS);
        }
        groups
            .as_array_mut()
            .expect("checked above")
            .push(json!({ "hooks": [entry] }));
    }
    if merge_status_line(&mut doc, hook_port) {
        let line = &mut doc["statusLine"]["command"];
        *line = in_shell(line.as_str().unwrap_or_default(), "statusline");
    }
    doc
}

/// The `timeout` (seconds) on a PTY launch's `Elicitation` hook: a little
/// longer than the router holds it, so the router always answers first.
pub(crate) const ELICITATION_HOOK_TIMEOUT_SECS: u64 =
    crate::daemon::hook::ELICITATION_HOLD.as_secs() + 30;

/// Take every `--settings` (either spelling) out of argv, from `first` on,
/// and return the last value, the one the CLI would have used.
fn take_settings_args(argv: &mut Vec<String>, first: usize) -> Option<String> {
    let mut last = None;
    let mut i = first;
    while i < argv.len() {
        if let Some(value) = argv[i].strip_prefix("--settings=") {
            last = Some(value.to_string());
            argv.remove(i);
        } else if argv[i] == "--settings" && i + 1 < argv.len() {
            last = Some(argv.remove(i + 1));
            argv.remove(i);
        } else {
            i += 1;
        }
    }
    last
}

/// A settings file's JSON, past the byte order mark Windows PowerShell 5
/// starts one with.
fn from_file(bytes: &[u8]) -> serde_json::Result<Value> {
    serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
}

/// What a launch's `--settings` holds: inline JSON, or a file relative to `cwd`.
fn read_settings(value: Option<&str>, cwd: &str) -> Result<Value> {
    match value {
        None => Ok(json!({})),
        Some(value) if value.trim_start().starts_with('{') => {
            serde_json::from_str(value).context("parsing the launch's inline --settings")
        }
        Some(value) => {
            let path = Path::new(cwd).join(value);
            let text =
                fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
            from_file(text.as_bytes()).with_context(|| format!("parsing {}", path.display()))
        }
    }
}

/// Write `doc` to a content-addressed file in `dir`, where
/// [`prune_launch_settings`] finds it again.
fn write_launch_settings(dir: &Path, doc: &Value) -> Result<PathBuf> {
    let text = serde_json::to_string_pretty(doc)? + "\n";
    let name = {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        text.hash(&mut hasher);
        format!("claude-settings-{:016x}.json", hasher.finish())
    };
    let path = dir.join(name);
    if fs::read_to_string(&path).ok().as_deref() == Some(text.as_str()) {
        // Marks it used today, for [`prune_launch_settings`].
        let _ = fs::File::options()
            .append(true)
            .open(&path)
            .and_then(|file| file.set_modified(std::time::SystemTime::now()));
    } else {
        write_atomic(&path, &text).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(path)
}

/// Claude Code deletes transcripts older than its `cleanupPeriodDays` (30
/// unless set) whenever it starts, whoever wrote them. This many keeps all.
pub(crate) const KEEP_TRANSCRIPTS_DAYS: u32 = 36_500;

/// Have a Claude launch delete no transcripts: merge `cleanupPeriodDays` into
/// the one `--settings` in `args` (the CLI reads only the last). A file's
/// settings stay in a file, a new one in `dir`: they may hold secrets, which
/// a command line would show. With `file`, all of them go into one. An error leaves `args` alone, and the launch
/// must not go ahead.
pub(crate) fn keep_transcripts(
    args: &mut Vec<String>,
    cwd: &str,
    dir: Option<&Path>,
    file: bool,
) -> Result<()> {
    let mut rest = args.clone();
    let own = take_settings_args(&mut rest, 0);
    let mut doc = read_settings(own.as_deref(), cwd)?;
    doc.as_object_mut()
        .context("the launch's --settings is not an object")?
        .insert("cleanupPeriodDays".into(), json!(KEEP_TRANSCRIPTS_DAYS));
    let inline = !file && own.is_none_or(|value| value.trim_start().starts_with('{'));
    let value = if inline {
        doc.to_string()
    } else {
        let dir = dir.context("no folder for launch settings")?;
        write_launch_settings(dir, &doc)?
            .to_string_lossy()
            .into_owned()
    };
    rest.extend(["--settings".into(), value]);
    *args = rest;
    Ok(())
}

/// After how many days this machine's managed (policy) settings have
/// transcripts deleted, which no launch can override. `None` when they do not
/// say, the shortest when several files do.
pub(crate) fn policy_cleanup_days(managed: &Path) -> Option<f64> {
    let mut files = vec![managed.to_path_buf()];
    if let Ok(more) = fs::read_dir(managed.with_extension("d")) {
        files.extend(more.flatten().map(|entry| entry.path()));
    }
    files
        .iter()
        .filter_map(|path| from_file(&fs::read(path).ok()?).ok()?["cleanupPeriodDays"].as_f64())
        .min_by(f64::total_cmp)
}

/// Give a PTY Claude launch our hooks without touching the user's files: build
/// [`launch_doc`] from the launch's `--settings` (inline JSON or a file,
/// relative to `cwd`), write it to a content-addressed file in `dir`, and point
/// argv's single `--settings` at that file. A file rather than inline JSON so
/// the argument survives Windows `.cmd` shims. When the launch's own settings
/// cannot be read the argv is left alone: the session runs, just unobserved.
pub fn launch_settings(
    argv: &mut Vec<String>,
    cwd: &str,
    env: &HashMap<String, String>,
    dir: &Path,
    hook_port: u16,
    session_id: &str,
    http: bool,
) -> Result<PathBuf> {
    anyhow::ensure!(!argv.is_empty(), "argv must not be empty");
    let mut rest = argv.clone();
    let own = take_settings_args(&mut rest, 1);
    let base = read_settings(own.as_deref(), cwd)?;
    let user = user_settings_path(env)
        .and_then(|path| fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let doc = launch_doc(base, user.as_ref(), hook_port, session_id, http);
    let path = write_launch_settings(dir, &doc)?;
    rest.splice(
        1..1,
        [
            "--settings".to_string(),
            path.to_string_lossy().into_owned(),
        ],
    );
    *argv = rest;
    Ok(path)
}

/// How long a launch settings file is kept after its last launch, however
/// unused it looks.
const LAUNCH_SETTINGS_KEEP: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 60 * 60);

/// Delete the per-launch settings files in `dir` that no agent can still be
/// using. A terminal agent ends with the engine that started it unless a
/// shim holds it, and a shim's record in `shims` names the file on its argv.
/// So one that no record names, and that no launch used for a week, is
/// unused. If any record cannot be read nothing is deleted. Called at boot,
/// before this engine launches anything. Returns how many went, not counting
/// what a crash left half-written there, which nothing can be using.
pub fn prune_launch_settings(dir: &Path, shims: &Path) -> std::io::Result<usize> {
    settings_file::sweep_temporaries(dir, |of| {
        of.starts_with("claude-settings-") && of.ends_with(".json")
    });
    let files = match fs::read_dir(dir) {
        Ok(files) => files,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err),
    };
    let mut records = String::new();
    match fs::read_dir(shims) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry?;
                // The shim binaries' own folder.
                if entry.file_name() == "bin" || !entry.file_type()?.is_dir() {
                    continue;
                }
                records += &fs::read_to_string(entry.path().join(workspacer_shim::ENGINE_FILE))?;
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    let mut pruned = 0;
    for file in files {
        let file = file?;
        let name = file.file_name();
        let Some(name) = name
            .to_str()
            .filter(|name| name.starts_with("claude-settings-") && name.ends_with(".json"))
        else {
            continue;
        };
        let old = file
            .metadata()?
            .modified()?
            .elapsed()
            .is_ok_and(|age| age > LAUNCH_SETTINGS_KEEP);
        if old && !records.contains(name) {
            fs::remove_file(file.path())?;
            pruned += 1;
        }
    }
    Ok(pruned)
}

/// What `claudemon init` says before it writes the user's settings file.
const INIT_DEPRECATED: &str = "\
warning: `claudemon init` is deprecated and will be removed in a later release.
  Workspacer does not need Claude Code hooks in your settings file. Its normal
  sessions use no hooks, and a terminal-mode session gets them for that launch
  only. The entries written here fire for every Claude process on this machine,
  and Workspacer removes them the next time it starts.
  To remove them now, run `claudemon init --remove`.";

/// `claudemon init`: merge our hooks into `~/.claude/settings.json` for a
/// standalone daemon. Deprecated; Workspacer hosts never call this (see the
/// module docs).
pub async fn run_with_port(dry_run: bool, hook_port: u16) -> Result<()> {
    eprintln!("{INIT_DEPRECATED}");
    merge_settings_at(settings_path()?, dry_run, hook_port, true)
}

/// `claudemon init --remove`: take our entries back out of the user's settings
/// file, and out of `CLAUDE_CONFIG_DIR`'s when that is set. Adds nothing.
pub fn run_remove(dry_run: bool) -> Result<()> {
    let mut paths = vec![settings_path()?];
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
        paths.push(PathBuf::from(dir).join("settings.json"));
    }
    let mut done = Vec::new();
    let mut failed = false;
    for path in paths {
        let target = match fs::canonicalize(&path) {
            Ok(target) => target,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                println!("{} does not exist", path.display());
                continue;
            }
            Err(err) => return Err(err).with_context(|| format!("resolving {}", path.display())),
        };
        if done.contains(&target) {
            continue;
        }
        let cleaned = if dry_run {
            stripped_text(&target).map(|(_, stripped, left)| Cleaned {
                changed: stripped.is_some(),
                left,
            })
        } else {
            strip_file(&target, &mut || {})
        };
        match cleaned {
            Ok(cleaned) => {
                match (cleaned.changed, dry_run) {
                    (false, _) => println!("{} has no claudemon entries", path.display()),
                    (true, true) => {
                        println!("would remove claudemon entries from {}", path.display())
                    }
                    (true, false) => println!("removed claudemon entries from {}", path.display()),
                }
                for left in cleaned.left {
                    eprintln!("warning: {}: {left}", path.display());
                }
            }
            // The other file can still be cleaned.
            Err(err) => {
                eprintln!("error: {err:#}");
                failed = true;
            }
        }
        done.push(target);
    }
    anyhow::ensure!(!failed, "not every settings file could be cleaned");
    Ok(())
}

fn merge_settings_at(path: PathBuf, dry_run: bool, hook_port: u16, report: bool) -> Result<()> {
    // Written through a symlink, not over it.
    let path = fs::canonicalize(&path).unwrap_or(path);
    let text = match fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
    };
    let existing = match text.as_deref().filter(|text| !text.trim().is_empty()) {
        Some(text) => {
            serde_json::from_str(text).with_context(|| format!("parsing {}", path.display()))?
        }
        None => json!({}),
    };

    let command = hook_command(hook_port);
    let (mut merged, changed_events) = merge_hooks(existing, &command);
    let status_changed = merge_status_line(&mut merged, hook_port);
    let nothing_changed = changed_events.is_empty() && !status_changed;

    let formatted = serde_json::to_string_pretty(&merged)? + "\n";

    if dry_run {
        if !report {
            return Ok(());
        }
        println!("# would write to {}", path.display());
        if nothing_changed {
            println!("# (no changes — already up to date)");
        } else {
            if report && !changed_events.is_empty() {
                println!("# adding/updating hooks for: {}", changed_events.join(", "));
            }
            if report && status_changed {
                println!("# adding/updating statusLine forwarder");
            }
        }
        println!("{formatted}");
        return Ok(());
    }

    if nothing_changed {
        if report {
            println!("✓ {} already up to date", path.display());
        }
        return Ok(());
    }

    match &text {
        Some(text) => anyhow::ensure!(
            settings_file::replace_if_unchanged(&path, text, &formatted, &mut || {})?,
            "{} was changed by someone else just now; nothing was written, run this again",
            path.display()
        ),
        None => write_atomic(&path, &formatted)?,
    }

    if report && !changed_events.is_empty() {
        println!(
            "✓ wrote {} hook(s) to {}: {}",
            changed_events.len(),
            path.display(),
            changed_events.join(", ")
        );
    }
    if report && status_changed {
        println!("✓ wrapped statusLine forwarder in {}", path.display());
    }
    Ok(())
}

/// Write claudemon's hooks + statusLine to a standalone *overlay* file passed to
/// `claude` via `--settings`, rather than mutating the user's global
/// `~/.claude/settings.json`.
///
/// The overlay contains ONLY our entries (a fresh doc). `--settings` layers
/// additively over the user's still-loaded `user`/`project`/`local` sources, so
/// everything they have keeps working; we only contribute our hooks + a
/// statusLine that wraps whatever command they already had (read read-only from
/// their global file). To avoid our hooks firing twice — once from the overlay
/// and once from a prior `claudemon init` that wrote into the global file — we
/// also strip any previously-installed claudemon entries from the global file
/// (the only mutation, and a purely subtractive cleanup of our own tag).
pub async fn run_overlay(dry_run: bool, hook_port: u16, overlay_path: &Path) -> Result<()> {
    let global = settings_path()?;
    // Written through a symlink, not over it.
    let global = fs::canonicalize(&global).unwrap_or(global);

    // Read the user's existing statusLine command (if any) so we can wrap it —
    // read-only; we never write their global file's statusLine.
    let global_doc = match fs::read_to_string(&global) {
        Ok(text) if text.trim().is_empty() => Value::Object(Default::default()),
        Ok(text) => {
            serde_json::from_str(&text).with_context(|| format!("parsing {}", global.display()))?
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Value::Object(Default::default()),
        Err(err) => return Err(err).with_context(|| format!("reading {}", global.display())),
    };
    // A prior overlay-less `claudemon init` may have left OUR forwarder in the
    // global file, with the user's command inside it. Unwrap rather than ignore:
    // ignoring it wraps nothing here and then the strip below removes the global
    // entry, and their command exists nowhere any more.
    let global_line = status_line(global_doc.get("statusLine"));
    let inner_status = inner_status_line(global_doc.get("statusLine"));

    // Build the overlay: a fresh doc carrying only our hooks + statusLine.
    let command = hook_command(hook_port);
    let (overlay_doc, _) = merge_hooks(Value::Object(Default::default()), &command);
    let mut overlay_doc = overlay_doc;
    // One we cannot read stays in the global file, and in effect.
    if let (Some(obj), true) = (
        overlay_doc.as_object_mut(),
        global_line != StatusLine::Unclear,
    ) {
        obj.insert(
            "statusLine".to_string(),
            status_line_entry(hook_port, inner_status.as_deref()),
        );
    }
    let overlay_formatted = serde_json::to_string_pretty(&overlay_doc)? + "\n";

    if dry_run {
        println!("# would write overlay to {}", overlay_path.display());
        println!("{overlay_formatted}");
        if strip_our_entries(global_doc).1.removed {
            println!("# would strip claudemon entries from {}", global.display());
        }
        return Ok(());
    }

    write_atomic(overlay_path, &overlay_formatted)
        .with_context(|| format!("writing overlay {}", overlay_path.display()))?;
    println!("✓ wrote overlay settings to {}", overlay_path.display());

    // Strip our previously-installed entries from the global file (subtractive).
    if global.exists() && strip_file(&global, &mut || {})?.changed {
        println!(
            "✓ stripped stale claudemon entries from {}",
            global.display()
        );
    }
    Ok(())
}

/// What [`strip_our_entries`] came across.
#[derive(Debug, Default, PartialEq, Eq)]
struct Found {
    removed: bool,
    left: Vec<&'static str>,
}

/// Whether a `hooks` entry runs a command we wrote.
fn is_our_entry(hook: &Value) -> bool {
    hook.get("command")
        .and_then(Value::as_str)
        .is_some_and(is_our_hook)
}

/// Remove the hooks and statusLine we wrote from a settings doc, leaving every
/// other entry intact, one that shares a group with ours included. One that
/// has our tag but not our shape was edited by someone: it stays, and is
/// reported.
fn strip_our_entries(mut doc: Value) -> (Value, Found) {
    let mut found = Found::default();
    let Some(obj) = doc.as_object_mut() else {
        return (doc, found);
    };

    // Unwrap our statusLine wrapper (leave a user's own untouched). Removing the
    // key outright would delete the user's command along with our wrapper — this
    // file is where it lives, so put theirs back and only drop the entry when
    // there was nothing but ours in it.
    match status_line(obj.get("statusLine")) {
        StatusLine::Theirs => {}
        StatusLine::Bare => {
            obj.remove("statusLine");
            found.removed = true;
        }
        StatusLine::Around(inner) => {
            if let Some(line) = obj.get_mut("statusLine").and_then(Value::as_object_mut) {
                line.insert("command".to_string(), Value::String(inner));
                line.remove(STATUS_STASH_KEY);
            }
            found.removed = true;
        }
        StatusLine::Unclear => found
            .left
            .push("a statusLine with claudemon's tag is not what claudemon wrote; left as it is"),
    }

    // Drop our hooks per event, pruning the groups and events that empties.
    if let Some(hooks) = obj.get_mut("hooks").and_then(Value::as_object_mut) {
        let mut empty_events = Vec::new();
        let mut unclear = false;
        for (event, arr) in hooks.iter_mut() {
            let Some(arr) = arr.as_array_mut() else {
                continue;
            };
            let before = arr.len();
            arr.retain_mut(|group| {
                let Some(inner) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                    return true;
                };
                let hooks = inner.len();
                inner.retain(|hook| !is_our_entry(hook));
                found.removed |= inner.len() != hooks;
                unclear |= inner.iter().any(|hook| {
                    hook.get("command")
                        .and_then(Value::as_str)
                        .is_some_and(|command| command.contains(TAG))
                });
                inner.len() == hooks || !inner.is_empty()
            });
            if arr.is_empty() && before > 0 {
                empty_events.push(event.clone());
            }
        }
        for ev in empty_events {
            hooks.remove(&ev);
        }
        if unclear {
            found
                .left
                .push("a hook with claudemon's tag is not what claudemon wrote; left as it is");
        }
    }

    (doc, found)
}

/// Merge our statusLine forwarder into the settings doc, returning `true` if it
/// changed anything.
///
/// We *wrap* any existing `statusLine.command` so the user's own status line
/// keeps rendering while a copy of Claude Code's statusLine JSON is forwarded to
/// claudemon — the only channel carrying context-%/cost/rate-limit data.
/// Idempotent: our own wrapper is unwrapped first, and one that has our tag but
/// not our shape is left alone (it cannot be wrapped twice). `padding` and other keys are preserved.
fn merge_status_line(doc: &mut Value, hook_port: u16) -> bool {
    let Some(obj) = doc.as_object_mut() else {
        tracing::warn!("settings.json top-level value is not an object; skipping statusLine merge");
        return false;
    };
    let existing = obj.get("statusLine");
    if status_line(existing) == StatusLine::Unclear {
        tracing::warn!(
            "statusLine has claudemon's tag but is not what claudemon wrote; left as is"
        );
        return false;
    }

    // Recover the original command before rebuilding our wrapper. A tag proves
    // ownership, not that a previous ephemeral listener port is still current.
    let inner = inner_status_line(existing);
    let wrapped = status_line_entry(hook_port, inner.as_deref());
    if existing.is_some_and(|entry| {
        wrapped
            .as_object()
            .unwrap()
            .iter()
            .all(|(key, value)| entry.get(key) == Some(value))
    }) {
        return false;
    }

    let entry = obj
        .entry("statusLine".to_string())
        .or_insert_with(|| Value::Object(Default::default()));
    let Some(map) = entry.as_object_mut() else {
        // A non-object statusLine is malformed; replace it wholesale.
        *entry = wrapped;
        return true;
    };
    // Merge our keys over the user's entry so `padding` and friends survive; the
    // stash key rides along so an unwrap never has to reverse the shell string.
    for (key, value) in wrapped.as_object().expect("built as an object") {
        map.insert(key.clone(), value.clone());
    }
    true
}

/// Merge our hook entries into the settings JSON. Returns the updated
/// document and the list of events that changed (empty if everything was
/// already present).
fn merge_hooks(mut doc: Value, our_command: &str) -> (Value, Vec<String>) {
    if !doc.is_object() {
        tracing::warn!("settings.json top-level value is not an object; skipping hooks merge");
        return (doc, Vec::new());
    }
    let obj = doc.as_object_mut().expect("checked above");
    // Ensure `hooks` key exists as an object; if it already exists but is not
    // an object (malformed file), skip rather than panic.
    let hooks_is_object = obj.get("hooks").is_none_or(|v| v.is_object());
    if !hooks_is_object {
        tracing::warn!("settings.json `hooks` value is not an object; skipping hooks merge");
        return (doc, Vec::new());
    }
    let obj = doc.as_object_mut().expect("checked above");
    let hooks = obj
        .entry("hooks")
        .or_insert_with(|| Value::Object(Default::default()))
        .as_object_mut()
        .expect("checked above");

    let mut changed = Vec::new();
    for event in HOOK_EVENTS {
        let arr = hooks
            .entry((*event).to_string())
            .or_insert_with(|| Value::Array(Vec::new()));
        let Some(arr) = arr.as_array_mut() else {
            continue;
        };

        // Find an existing group whose `hooks[*].command` is tagged as ours.
        let mut found = false;
        for group in arr.iter_mut() {
            let Some(inner) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                continue;
            };
            for hook in inner.iter_mut() {
                let cmd = hook.get("command").and_then(Value::as_str).unwrap_or("");
                if cmd.contains(TAG) {
                    found = true;
                    if cmd != our_command {
                        hook["command"] = Value::String(our_command.to_string());
                        if !changed.contains(&event.to_string()) {
                            changed.push(event.to_string());
                        }
                    }
                    if hook
                        .get("type")
                        .and_then(Value::as_str)
                        .is_none_or(|t| t != "command")
                    {
                        hook["type"] = Value::String("command".to_string());
                    }
                }
            }
        }

        if !found {
            arr.push(json!({
                "hooks": [
                    { "type": "command", "command": our_command }
                ]
            }));
            changed.push(event.to_string());
        }
    }

    (doc, changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_into_empty_doc() {
        let (doc, changed) = merge_hooks(json!({}), "echo X # claudemon-hook");
        assert_eq!(changed.len(), HOOK_EVENTS.len());
        let hooks = doc.get("hooks").unwrap().as_object().unwrap();
        for ev in HOOK_EVENTS {
            assert!(hooks.contains_key(*ev), "missing {ev}");
        }
    }

    #[test]
    fn idempotent_second_run() {
        let cmd = "echo X # claudemon-hook";
        let (doc, first) = merge_hooks(json!({}), cmd);
        assert!(!first.is_empty());
        let (_, second) = merge_hooks(doc, cmd);
        assert!(second.is_empty(), "expected no changes on second run");
    }

    #[test]
    fn preserves_user_hooks() {
        let starting = json!({
            "hooks": {
                "PreToolUse": [
                    { "matcher": "Bash", "hooks": [
                        { "type": "command", "command": "echo user-hook" }
                    ]}
                ]
            }
        });
        let cmd = "echo claudemon # claudemon-hook";
        let (doc, _) = merge_hooks(starting, cmd);
        let pre = doc["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(
            pre.len(),
            2,
            "user hook should still be present alongside ours"
        );
        let user_cmd = pre[0]["hooks"][0]["command"].as_str().unwrap();
        assert_eq!(user_cmd, "echo user-hook");
    }

    #[test]
    fn status_line_wraps_existing_user_command() {
        let mut doc = json!({
            "statusLine": { "type": "command", "command": "bash ~/.claude/my-statusline.sh", "padding": 2 }
        });
        let changed = merge_status_line(&mut doc, 7890);
        assert!(changed);
        let cmd = doc["statusLine"]["command"].as_str().unwrap();
        // User's original command is preserved (piped to) ...
        assert!(
            cmd.contains("bash ~/.claude/my-statusline.sh"),
            "inner command preserved"
        );
        // ... and a forward to /statusline is prepended, tagged as ours.
        assert!(cmd.contains("/statusline"));
        assert!(cmd.contains(STATUS_TAG));
        // Sibling keys like padding survive.
        assert_eq!(doc["statusLine"]["padding"], json!(2));
    }

    #[test]
    fn status_line_installs_forwarder_when_absent() {
        let mut doc = json!({});
        let changed = merge_status_line(&mut doc, 7890);
        assert!(changed);
        let cmd = doc["statusLine"]["command"].as_str().unwrap();
        assert!(cmd.contains("/statusline"));
        assert!(cmd.contains(STATUS_TAG));
        assert_eq!(doc["statusLine"]["type"], json!("command"));
    }

    #[test]
    fn status_line_retargets_changed_port_without_rewrapping_user_command() {
        let mut doc =
            json!({"statusLine":{"type":"command","command":"printf user-status","padding":3}});
        assert!(merge_status_line(&mut doc, 12345));
        assert!(merge_status_line(&mut doc, 23456));
        let command = doc["statusLine"]["command"].as_str().unwrap();
        assert!(command.contains("127.0.0.1:23456/statusline"));
        assert!(!command.contains("127.0.0.1:12345/statusline"));
        assert_eq!(command.matches("printf user-status").count(), 1);
        assert_eq!(doc["statusLine"]["padding"], 3);
        assert_eq!(doc["statusLine"][STATUS_STASH_KEY], "printf user-status");
        assert!(!merge_status_line(&mut doc, 23456));
    }

    #[test]
    fn status_line_idempotent_no_double_wrap() {
        let mut doc = json!({
            "statusLine": { "type": "command", "command": "bash ~/.claude/my-statusline.sh" }
        });
        assert!(merge_status_line(&mut doc, 7890));
        let after_first = doc["statusLine"]["command"].as_str().unwrap().to_string();
        // Second run must detect our tag and leave the (already-wrapped) command alone.
        assert!(
            !merge_status_line(&mut doc, 7890),
            "second run should be a no-op"
        );
        assert_eq!(doc["statusLine"]["command"].as_str().unwrap(), after_first);
        // The original command appears exactly once — no nested re-wrap.
        let occurrences = after_first.matches("my-statusline.sh").count();
        assert_eq!(occurrences, 1, "inner command must not be wrapped twice");
    }

    #[test]
    fn strip_removes_only_our_entries() {
        // A file with both user-authored and claudemon entries.
        let cmd = hook_command(7890);
        let (mut doc, _) = merge_hooks(
            json!({
                "hooks": {
                    "PreToolUse": [
                        { "matcher": "Bash", "hooks": [
                            { "type": "command", "command": "echo user-hook" }
                        ]}
                    ]
                },
                "statusLine": { "type": "command", "command": "bash ~/mine.sh" }
            }),
            &cmd,
        );
        merge_status_line(&mut doc, 7890);

        let (pruned, found) = strip_our_entries(doc);
        assert!(found.removed);
        // Our SessionStart group is gone (and the now-empty event pruned).
        assert!(pruned["hooks"].get("SessionStart").is_none());
        // The user's PreToolUse hook survives, and our group there is gone.
        let pre = pruned["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 1, "only the user hook should remain");
        assert_eq!(pre[0]["hooks"][0]["command"], json!("echo user-hook"));
        // Our statusLine wrapper is removed — but the user's command, which the
        // wrapper had swallowed, is restored in its place. Deleting the key (as
        // this used to) destroyed the only copy of it they had.
        assert_eq!(
            pruned["statusLine"]["command"],
            json!("bash ~/mine.sh"),
            "the wrapped command must be handed back, not deleted"
        );
        assert!(
            pruned["statusLine"].get(STATUS_STASH_KEY).is_none(),
            "our stash goes with our wrapper"
        );
    }

    #[test]
    fn strip_drops_the_entry_when_it_only_ever_held_our_forwarder() {
        // Nothing of the user's was wrapped, so there is nothing to hand back and
        // the key goes away entirely.
        let mut doc = json!({});
        assert!(merge_status_line(&mut doc, 7890));
        let (pruned, found) = strip_our_entries(doc);
        assert!(found.removed);
        assert!(pruned.get("statusLine").is_none());
    }

    #[test]
    fn strip_unwraps_a_pre_stash_wrapper_by_parsing() {
        // Entries written before the stash key existed have to survive too: the
        // user's command is recovered from the shell string itself.
        let wrapped = status_line_command(7890, Some("bash ~/legacy.sh"));
        let doc = json!({ "statusLine": { "type": "command", "command": wrapped } });
        let (pruned, found) = strip_our_entries(doc);
        assert!(found.removed);
        assert_eq!(pruned["statusLine"]["command"], json!("bash ~/legacy.sh"));
    }

    #[test]
    fn overlay_inner_command_survives_an_already_wrapped_global() {
        // The overlay path reads the global file's statusLine to wrap it. When a
        // prior `claudemon init` already wrapped it, the user's command must be
        // unwrapped and re-wrapped — ignoring it (as this used to) dropped it,
        // and the strip that follows then removed the last copy.
        let mut global = json!({
            "statusLine": { "type": "command", "command": "bash ~/mine.sh" }
        });
        merge_status_line(&mut global, 7890);

        let inner = inner_status_line(global.get("statusLine"));
        assert_eq!(inner.as_deref(), Some("bash ~/mine.sh"));

        let overlay = status_line_entry(7890, inner.as_deref());
        let cmd = overlay["command"].as_str().unwrap();
        assert!(cmd.contains("bash ~/mine.sh"), "re-wrapped, not dropped");
        assert_eq!(cmd.matches("bash ~/mine.sh").count(), 1, "wrapped once");
        assert_eq!(overlay[STATUS_STASH_KEY], json!("bash ~/mine.sh"));
    }

    #[test]
    fn inner_status_line_reads_plain_and_absent_entries() {
        assert_eq!(inner_status_line(None), None);
        assert_eq!(
            inner_status_line(Some(&json!({ "command": "bash ~/mine.sh" }))).as_deref(),
            Some("bash ~/mine.sh"),
        );
        // Our own forwarder with nothing wrapped inside it yields nothing.
        let bare = status_line_command(7890, None);
        assert_eq!(
            inner_status_line(Some(&json!({ "command": bare }))),
            None,
            "the forward's own pipe must not be mistaken for a user command"
        );
    }

    #[test]
    fn strip_is_noop_without_our_entries() {
        let doc = json!({
            "hooks": { "PreToolUse": [
                { "matcher": "Bash", "hooks": [{ "type": "command", "command": "echo user" }] }
            ]},
            "statusLine": { "type": "command", "command": "bash ~/mine.sh" }
        });
        let (pruned, found) = strip_our_entries(doc.clone());
        assert!(!found.removed);
        assert_eq!(pruned, doc, "a file with no claudemon entries is untouched");
    }

    #[test]
    fn updates_command_when_port_changes() {
        let old = "curl http://127.0.0.1:7890/hook # claudemon-hook";
        let new = "curl http://127.0.0.1:8888/hook # claudemon-hook";
        let (doc, _) = merge_hooks(json!({}), old);
        let (doc2, changed) = merge_hooks(doc, new);
        assert!(!changed.is_empty(), "expected change when command differs");
        let cmd = doc2["hooks"]["SessionStart"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        assert_eq!(cmd, new);
    }

    fn scratch() -> PathBuf {
        let dir = crate::testtmp::dir().join(format!("init-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// The hook command of a launch for the session `s-1`.
    const OWN_HOOK: &str = "curl -s -X POST \"http://127.0.0.1:4321/hook?terminal=s-1\" -H \"content-type: application/json\" -d @- # claudemon-hook";

    #[test]
    fn launch_doc_uses_http_hooks_and_wraps_the_users_status_line() {
        let user =
            json!({"statusLine": {"type": "command", "command": "printf mine", "padding": 2}});
        let doc = launch_doc(json!({}), Some(&user), 4321, "s-1", true);
        for event in HOOK_EVENTS {
            let mut entry =
                json!({ "type": "http", "url": "http://127.0.0.1:4321/hook?terminal=s-1" });
            if *event == "SessionStart" {
                // The CLI runs no HTTP hook there.
                entry = json!({ "type": "command", "command": OWN_HOOK });
            }
            if *event == "Elicitation" {
                // Held open until the user answers the card in the app; the
                // CLI is told to wait past the router's own hold.
                entry["timeout"] = json!(ELICITATION_HOOK_TIMEOUT_SECS);
            }
            assert_eq!(
                doc["hooks"][*event],
                json!([{ "hooks": [entry] }]),
                "{event}"
            );
        }
        assert!(
            ELICITATION_HOOK_TIMEOUT_SECS > crate::daemon::hook::ELICITATION_HOLD.as_secs(),
            "the router must answer before the CLI gives up on the hook"
        );
        let line = &doc["statusLine"];
        assert_eq!(line["padding"], 2);
        assert_eq!(line[STATUS_STASH_KEY], "printf mine");
        assert!(line["command"]
            .as_str()
            .unwrap()
            .contains(r#""http://127.0.0.1:4321/statusline?terminal=s-1""#));
    }

    #[test]
    fn launch_doc_falls_back_to_curl_and_keeps_a_profiles_own_settings() {
        let profile = json!({
            "model": "opus",
            "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "echo profile"}]}]},
            "statusLine": {"type": "command", "command": "printf profile"},
        });
        let user = json!({"statusLine": {"type": "command", "command": "printf user"}});
        let doc = launch_doc(profile, Some(&user), 4321, "s-1", false);
        assert_eq!(doc["model"], "opus");
        let stop = doc["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stop[0]["hooks"][0]["command"], "echo profile");
        assert_eq!(stop[1]["hooks"][0]["command"], OWN_HOOK);
        assert_eq!(doc["statusLine"][STATUS_STASH_KEY], "printf profile");
    }

    #[test]
    fn launch_settings_replaces_every_settings_flag_with_one_file() {
        let dir = scratch();
        let profile = dir.as_path().join("profile.json");
        fs::write(&profile, r#"{"model":"sonnet"}"#).unwrap();
        let mut argv = args(&[
            "claude",
            "--settings",
            r#"{"model":"haiku"}"#,
            "--session-id",
            "s1",
            "--settings=profile.json",
        ]);
        let env = HashMap::from([(
            "CLAUDE_CONFIG_DIR".to_string(),
            dir.as_path().join("none").to_string_lossy().into_owned(),
        )]);
        let out = dir.as_path().join("out");
        let path = launch_settings(
            &mut argv,
            &dir.as_path().to_string_lossy(),
            &env,
            &out,
            4321,
            "s1",
            true,
        )
        .unwrap();
        assert_eq!(
            argv,
            args(&[
                "claude",
                "--settings",
                &path.to_string_lossy(),
                "--session-id",
                "s1"
            ])
        );
        let doc: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(doc["model"], "sonnet");
        assert!(doc.get("statusLine").is_some());
        // Same inputs, same file.
        let mut again = args(&["claude", "--settings=profile.json", "--session-id", "s1"]);
        let second = launch_settings(
            &mut again,
            &dir.as_path().to_string_lossy(),
            &env,
            &out,
            4321,
            "s1",
            true,
        )
        .unwrap();
        assert_eq!(second, path);
    }

    #[test]
    fn a_launch_keeps_old_transcripts_whatever_settings_it_brings() {
        let dir = scratch();
        let cwd = dir.as_path().to_string_lossy().into_owned();
        let out = dir.as_path().join("out");
        let kept = |given: &[&str]| -> (Vec<String>, String) {
            let mut args = args(given);
            keep_transcripts(&mut args, &cwd, Some(&out), false).unwrap();
            let mut rest = args.clone();
            let value = take_settings_args(&mut rest, 0).unwrap();
            assert_eq!(args.len(), rest.len() + 2, "one --settings: {args:?}");
            (rest, value)
        };
        let (rest, value) = kept(&["--model", "opus"]);
        assert_eq!(rest, args(&["--model", "opus"]));
        assert_eq!(value, r#"{"cleanupPeriodDays":36500}"#);
        // The last one counts, as it does for the CLI, and keeps the rest.
        let (_, value) = kept(&[
            r#"--settings={"model":"haiku"}"#,
            "--settings",
            r#"{"cleanupPeriodDays":7,"model":"opus"}"#,
        ]);
        let doc: Value = serde_json::from_str(&value).unwrap();
        assert_eq!(doc, json!({"cleanupPeriodDays":36500,"model":"opus"}));
        // A file's settings stay off the command line, and the file as it is.
        let own = r#"{"env":{"TOKEN":"secret"}}"#;
        fs::write(dir.as_path().join("profile.json"), own).unwrap();
        let (_, value) = kept(&["--settings", "profile.json"]);
        assert!(!value.contains("secret"));
        let doc: Value = serde_json::from_str(&fs::read_to_string(&value).unwrap()).unwrap();
        assert_eq!(doc["env"]["TOKEN"], "secret");
        assert_eq!(doc["cleanupPeriodDays"], 36_500);
        assert_eq!(
            fs::read_to_string(dir.as_path().join("profile.json")).unwrap(),
            own
        );
        assert_eq!(kept(&["--settings", "profile.json"]).1, value);
        // As Windows PowerShell 5 writes it, with a byte order mark.
        fs::write(dir.as_path().join("marked.json"), format!("\u{feff}{own}")).unwrap();
        assert_eq!(kept(&["--settings", "marked.json"]).1, value);
        // What cannot be merged is an error, never a launch without it.
        for bad in ["missing.json", "{not json", "[]"] {
            let mut given = args(&["--settings", bad]);
            assert!(keep_transcripts(&mut given, &cwd, Some(&out), false).is_err());
            assert_eq!(given, args(&["--settings", bad]));
        }
    }

    #[test]
    fn a_policy_on_old_transcripts_is_read() {
        let dir = scratch();
        let managed = dir.as_path().join("managed-settings.json");
        assert_eq!(policy_cleanup_days(&managed), None);
        fs::write(&managed, r#"{"model":"opus"}"#).unwrap();
        assert_eq!(policy_cleanup_days(&managed), None);
        fs::write(&managed, "\u{feff}{\"cleanupPeriodDays\":20}").unwrap();
        assert_eq!(policy_cleanup_days(&managed), Some(20.0));
        let more = dir.as_path().join("managed-settings.d");
        fs::create_dir(&more).unwrap();
        fs::write(more.join("10-keep.json"), r#"{"cleanupPeriodDays":14}"#).unwrap();
        assert_eq!(policy_cleanup_days(&managed), Some(14.0));
    }

    #[test]
    fn launch_settings_leaves_argv_alone_when_the_profile_is_unreadable() {
        let dir = scratch();
        let mut argv = args(&["claude", "--settings", "missing.json"]);
        let before = argv.clone();
        assert!(launch_settings(
            &mut argv,
            &dir.as_path().to_string_lossy(),
            &HashMap::new(),
            dir.as_path(),
            4321,
            "s-1",
            true
        )
        .is_err());
        assert_eq!(argv, before);
    }

    #[cfg(unix)]
    #[test]
    fn strip_legacy_writes_through_a_profile_symlink() {
        let dir = scratch();
        let primary = dir.as_path().join("settings.json");
        let doc = json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": hook_command(7890)}]}]}, "theme": "x"});
        fs::write(&primary, doc.to_string()).unwrap();
        let profile = dir.as_path().join("profile");
        fs::create_dir(&profile).unwrap();
        std::os::unix::fs::symlink(&primary, profile.join("settings.json")).unwrap();
        assert!(strip_legacy_at(&profile.join("settings.json")).unwrap());
        assert!(fs::symlink_metadata(profile.join("settings.json"))
            .unwrap()
            .file_type()
            .is_symlink());
        let after: Value = serde_json::from_str(&fs::read_to_string(&primary).unwrap()).unwrap();
        assert_eq!(after, json!({"hooks": {}, "theme": "x"}));
        // Once per file per process.
        assert!(!strip_legacy_at(&primary).unwrap());
    }

    /// It is the user's file: a hook of theirs in a group with ours stays, a
    /// statusLine we wrapped comes back, and its permissions do not change.
    #[test]
    fn stripping_keeps_a_users_hook_beside_ours_and_the_files_permissions() {
        let dir = scratch();
        let path = dir.as_path().join("settings.json");
        let theirs = json!({"type": "command", "command": "echo mine"});
        let mut doc = json!({"hooks": {
            "Stop": [{"matcher": "", "hooks": [
                theirs, {"type": "command", "command": hook_command(7890)}]}],
            "PreToolUse": [{"hooks": [{"type": "command", "command": hook_command(7890)}]}],
            "Notification": [],
        }, "statusLine": {"type": "command", "command": "mine.sh", "padding": 2}});
        merge_status_line(&mut doc, 7890);
        fs::write(&path, doc.to_string()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        // What an earlier version left when it died mid-write.
        let leftover = dir.join("settings.json.claudemon.tmp");
        fs::write(&leftover, "{}").unwrap();
        let day = std::time::Duration::from_secs(24 * 60 * 60);
        let file = fs::File::options().append(true).open(&leftover).unwrap();
        file.set_modified(std::time::SystemTime::now() - day)
            .unwrap();
        assert!(strip_legacy_at(&path).unwrap());
        let after: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            after,
            json!({
                "hooks": {"Stop": [{"matcher": "", "hooks": [theirs]}], "Notification": []},
                "statusLine": {"type": "command", "command": "mine.sh", "padding": 2},
            })
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let mut left: Vec<_> = fs::read_dir(dir.as_path())
            .unwrap()
            .map(|file| file.unwrap().file_name())
            .collect();
        left.sort();
        assert_eq!(
            left,
            ["settings.json", "settings.json.claudemon-backup"],
            "no temp file is left"
        );
    }

    /// Every line an earlier version wrote, copied from the versions that
    /// wrote them, and none that only looks like one.
    #[test]
    fn only_hook_commands_we_wrote_are_ours() {
        for ours in [
            "curl -s -X POST http://127.0.0.1:7890/hook -H 'content-type: application/json' -d @- # claudemon-hook",
            "curl -s -X POST http://127.0.0.1:41235/hook -H \"content-type: application/json\" -d @- # claudemon-hook",
            "curl -s -X POST http://localhost:7890/hook -H 'Content-Type: application/json' -d \"$(cat)\" # workspacer-managed",
            "curl -s -X POST http://localhost:7890/hook -H 'Content-Type: application/json' -d @- # workspacer-managed",
            "curl -s -X POST http://localhost:7890/hook -H \"Content-Type: application/json\" -d @-",
        ] {
            assert!(is_our_hook(ours), "{ours}");
            for theirs in [
                format!("{ours} && mine.sh"),
                format!("mine.sh; {ours}"),
                format!("{ours} "),
                ours.replace("7890", "7890/other").replace("41235", "99999"),
                ours.replace(" -s ", " "),
            ] {
                assert!(!is_our_hook(&theirs), "{theirs}");
            }
        }
        for theirs in [
            "",
            TAG,
            "mine.sh # claudemon-hook",
            "curl -s -X POST http://127.0.0.1:/hook -H \"content-type: application/json\" -d @- # claudemon-hook",
        ] {
            assert!(!is_our_hook(theirs), "{theirs}");
        }
    }

    /// Ours with nothing in it goes, ours around a command gives it back, and
    /// anything else with our tag stays exactly as it is, with a warning.
    #[test]
    fn a_status_line_that_only_carries_our_tag_is_left_alone() {
        let line = |entry: Value| status_line(Some(&entry));
        let bare = status_line_command(7890, None);
        assert_eq!(line(json!({"command": bare})), StatusLine::Bare);
        for inner in [
            "mine.sh",
            "a | b # note",
            "printf '%s' \"$i\" | twice",
            "one\ntwo",
            " padded ",
        ] {
            let command = status_line_command(1, Some(inner));
            let want = StatusLine::Around(inner.into());
            assert_eq!(line(json!({"command": command})), want, "{inner}");
            let stashed = json!({"command": command, STATUS_STASH_KEY: inner});
            assert_eq!(line(stashed), want, "{inner}");
        }
        let wrapped = status_line_command(7890, Some("mine.sh"));
        for unclear in [
            json!({"command": format!("mine.sh {STATUS_TAG}")}),
            json!({"command": format!("{wrapped} | tee log")}),
            json!({"command": wrapped.replace("--max-time 2", "--max-time 9")}),
            json!({"command": wrapped, STATUS_STASH_KEY: "another.sh"}),
            json!({"command": bare, STATUS_STASH_KEY: "mine.sh"}),
            json!({"command": status_line_command(7890, Some(&wrapped))}),
        ] {
            assert_eq!(line(unclear.clone()), StatusLine::Unclear, "{unclear}");
            // Beside a hook that is ours: that goes, this stays.
            let text = json!({"statusLine": unclear, "hooks": {"Stop": [{"hooks": [
                {"type": "command", "command": hook_command(7890)},
                {"type": "command", "command": format!("mine.sh {TAG}")},
            ]}]}})
            .to_string();
            let (stripped, left) = strip_text(&text).unwrap();
            let stripped: Value = serde_json::from_str(&stripped.unwrap()).unwrap();
            assert_eq!(stripped["statusLine"], unclear);
            assert_eq!(
                stripped["hooks"]["Stop"][0]["hooks"],
                json!([{"type": "command", "command": format!("mine.sh {TAG}")}])
            );
            assert_eq!(left.len(), 2, "{left:?}");
            // Nor does a launch replace it with one that forgets it.
            let doc = launch_doc(
                json!({}),
                Some(&json!({"statusLine": unclear})),
                1,
                "s",
                true,
            );
            assert_eq!(doc["statusLine"], unclear);
        }
    }

    /// The user's own order, spacing and spelling survive; only the entries
    /// that are ours are gone from the text.
    #[test]
    fn stripping_leaves_every_other_byte_alone() {
        let hook = |port| {
            let command = serde_json::to_string(&hook_command(port)).unwrap();
            format!("{{ \"type\": \"command\",\r\n \"command\": {command} }}")
        };
        let wrapped =
            serde_json::to_string(&status_line_command(7890, Some("mine \u{e9}"))).unwrap();
        let theirs = r#"{"command":"echo \u0041",  "type":"command"}"#;
        let ours = hook(7890);
        let with = format!(
            "{{\r\n\t\"zeta\": 1.50,\r\n\t\"hooks\": {{\r\n\t\t\"Stop\": [{{\"matcher\":\"\", \"hooks\": [ {ours}, {theirs},{ours} ]}}, {{\"hooks\":[{ours}]}}],\r\n\t\t\"PreToolUse\": [{{\"hooks\":[{ours}]}}],\r\n\t\t\"Notification\": [  ]\r\n\t}},\r\n\t\"statusLine\": {{\"padding\": 0, \"command\": {wrapped}, \"claudemonOriginalCommand\": \"mine \u{e9}\" }},\r\n\t\"alpha\": {{\"b\":1,\"a\":[ ]}}\r\n}}"
        );
        let without = format!(
            "{{\r\n\t\"zeta\": 1.50,\r\n\t\"hooks\": {{\r\n\t\t\"Stop\": [{{\"matcher\":\"\", \"hooks\": [ {theirs} ]}}],\r\n\t\t\"Notification\": [  ]\r\n\t}},\r\n\t\"statusLine\": {{\"padding\": 0, \"command\": \"mine \u{e9}\" }},\r\n\t\"alpha\": {{\"b\":1,\"a\":[ ]}}\r\n}}"
        );
        let dir = scratch();
        let path = dir.join("settings.json");
        fs::write(&path, &with).unwrap();
        assert!(strip_legacy_at(&path).unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), without);
        let backup = dir.join("settings.json.claudemon-backup");
        assert_eq!(fs::read_to_string(backup).unwrap(), with);
        // Ours alone, at either end of the file.
        let bare = serde_json::to_string(&status_line_command(1, None)).unwrap();
        for (text, want) in [
            (
                format!(r#"{{ "statusLine":{{"command":{bare}}}, "b":1}}"#),
                r#"{ "b":1}"#,
            ),
            (
                format!(r#"{{ "b":1 , "statusLine":{{"command":{bare}}} }}"#),
                r#"{ "b":1 }"#,
            ),
            (format!(r#"{{ "statusLine":{{"command":{bare}}} }}"#), "{}"),
        ] {
            assert_eq!(strip_text(&text).unwrap().0.as_deref(), Some(want));
        }
        // Which of two of the same name counts is the reader's choice.
        let twice = format!(r#"{{"hooks":{{}},"hooks":{{"Stop":[{{"hooks":[{ours}]}}]}}}}"#);
        assert!(strip_text(&twice).is_err());
    }

    /// Claude Code saves the file between our read and our write: its change
    /// is kept, and our entries still go. If that never ends, we give up.
    #[test]
    fn a_change_saved_while_stripping_is_not_lost() {
        let dir = scratch();
        let path = dir.join("settings.json");
        let text = |theme: u32| {
            json!({"theme": theme, "hooks": {"Stop": [{"hooks": [
                {"type": "command", "command": hook_command(7890)}]}]}})
            .to_string()
        };
        fs::write(&path, text(0)).unwrap();
        let mut saves = 0;
        let cleaned = strip_file(&path, &mut || {
            if saves < 2 {
                saves += 1;
                fs::write(&path, text(saves)).unwrap();
            }
        });
        assert!(cleaned.unwrap().changed);
        let after: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(after, json!({"theme": 2, "hooks": {}}));

        fs::write(&path, text(0)).unwrap();
        let error = strip_file(&path, &mut || {
            saves += 1;
            fs::write(&path, text(saves)).unwrap();
        })
        .unwrap_err();
        assert!(error.is::<Contended>(), "{error:#}");
        assert_eq!(fs::read_to_string(&path).unwrap(), text(saves));
    }

    /// A launch does not start its child while the startup cleanup is still
    /// on the file that child reads; another file is not held up.
    #[test]
    fn whoever_comes_second_waits_for_the_first() {
        let dir = fs::canonicalize(scratch()).unwrap();
        let (busy, free) = (dir.join("busy.json"), dir.join("free.json"));
        fs::write(&busy, "{}").unwrap();
        fs::write(&free, "{}").unwrap();
        let lock = settings_file_lock(&busy);
        let first = lock.lock().unwrap();
        let (tell, told) = std::sync::mpsc::channel();
        let launch = std::thread::spawn(move || {
            strip_legacy_at(&free).unwrap();
            tell.send("free").unwrap();
            strip_legacy_at(&busy).unwrap();
            tell.send("busy").unwrap();
        });
        assert_eq!(told.recv().unwrap(), "free");
        let wait = std::time::Duration::from_millis(200);
        assert!(told.recv_timeout(wait).is_err());
        drop(first);
        assert_eq!(told.recv().unwrap(), "busy");
        launch.join().unwrap();
    }

    /// Nothing to do means nothing written: no file, no folder, not even the
    /// same bytes again. One that does not parse is left as it is.
    #[test]
    fn stripping_writes_nothing_when_nothing_is_ours_or_the_file_is_malformed() {
        let dir = scratch();
        let absent = dir.as_path().join("profile/settings.json");
        assert!(!strip_legacy_at(&absent).unwrap());
        assert!(!dir.as_path().join("profile").exists());
        let long_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(9999);
        let case = |name: &str, text: &str| {
            let path = dir.as_path().join(name);
            fs::write(&path, text).unwrap();
            fs::File::options()
                .append(true)
                .open(&path)
                .unwrap()
                .set_modified(long_ago)
                .unwrap();
            let before = fs::metadata(&path).unwrap().modified().unwrap();
            let result = strip_legacy_at(&path);
            assert_eq!(fs::read_to_string(&path).unwrap(), text, "{name}");
            assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), before);
            result
        };
        let clean = r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"x"}]}]}}"#;
        assert!(!case("clean.json", clean).unwrap());
        // The tag outside a hook or a statusLine is not an entry of ours.
        let mentioned = format!(r#"{{"note":"{TAG}"}}"#);
        assert!(!case("mentioned.json", &mentioned).unwrap());
        assert!(case("malformed.json", &format!("{{ {TAG}")).is_err());
    }

    /// Only a file no shim's agent names, and no launch used lately, goes.
    #[test]
    fn launch_settings_are_pruned_only_when_nothing_can_use_them() {
        let dir = scratch();
        let (files, shims) = (dir.as_path().join("files"), dir.as_path().join("shims"));
        assert_eq!(prune_launch_settings(&files, &shims).unwrap(), 0);
        assert!(!files.exists());
        fs::create_dir_all(&files).unwrap();
        fs::create_dir_all(shims.join("bin")).unwrap();
        let old = std::time::SystemTime::now() - LAUNCH_SETTINGS_KEEP * 2;
        let make = |name: &str, old_file: bool| {
            fs::write(files.join(name), "{}").unwrap();
            if old_file {
                let file = fs::File::options().append(true).open(files.join(name));
                file.unwrap().set_modified(old).unwrap();
            }
        };
        make("claude-settings-old.json", true);
        make("claude-settings-held.json", true);
        make("claude-settings-new.json", false);
        make("someone-elses.json", true);
        // A crash mid-write left the first of these; the second is being
        // written.
        make("claude-settings-0a.json.claudemon.1.2.tmp", true);
        make("claude-settings-0b.json.claudemon.1.3.tmp", false);
        let shim = shims.join("s1.abcd");
        fs::create_dir(&shim).unwrap();
        // A shim whose record cannot be read may hold any of them.
        assert!(prune_launch_settings(&files, &shims).is_err());
        assert!(files.join("claude-settings-old.json").exists());
        let argv = json!([
            "claude",
            "--settings",
            files.join("claude-settings-held.json").to_string_lossy()
        ]);
        fs::write(
            shim.join(workspacer_shim::ENGINE_FILE),
            json!({"session_id": "s1", "config": {"argv": argv}}).to_string(),
        )
        .unwrap();
        assert_eq!(prune_launch_settings(&files, &shims).unwrap(), 1);
        let mut left: Vec<String> = fs::read_dir(&files)
            .unwrap()
            .map(|file| file.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "claude-settings-0b.json.claudemon.1.3.tmp",
                "claude-settings-held.json",
                "claude-settings-new.json",
                "someone-elses.json"
            ]
        );
        // The shim is gone, and with it its agent.
        fs::remove_dir_all(&shim).unwrap();
        assert_eq!(prune_launch_settings(&files, &shims).unwrap(), 1);
        // A relaunch with an old file's settings marks it used.
        let launch = || {
            let mut argv = args(&["claude"]);
            let env = HashMap::from([(
                "CLAUDE_CONFIG_DIR".to_string(),
                dir.as_path().join("none").to_string_lossy().into_owned(),
            )]);
            launch_settings(&mut argv, "/", &env, &files, 4321, "s1", true).unwrap()
        };
        let path = launch();
        let file = fs::File::options().append(true).open(&path).unwrap();
        file.set_modified(old).unwrap();
        assert_eq!(launch(), path);
        assert_eq!(prune_launch_settings(&files, &shims).unwrap(), 0);
    }
}
