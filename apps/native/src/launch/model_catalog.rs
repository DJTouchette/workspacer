//! Model naming: which provider a model id belongs to, how it reads as a
//! product name, and the versions Claude's aliases resolve to (learned from
//! sessions and the hub catalog, saved beside the native settings).
use crate::kernel::Provider;

/// The provider whose brand a model id belongs to, when the id says so.
pub fn model_provider(id: &str) -> Option<Provider> {
    let lower = id.trim().to_ascii_lowercase();
    let base = split_window(&lower).0;
    if lower.starts_with("claude")
        || lower.contains("anthropic")
        || claude_parts(&base).is_some()
        || opus_plan_version(&base).is_some()
    {
        return Some(Provider::Claude);
    }
    let lower = lower.rsplit('/').next().unwrap_or(&lower);
    if lower.starts_with("gpt") || lower.contains("codex") {
        Some(Provider::Codex)
    } else if lower.starts_with("gemini") {
        Some(Provider::Antigravity)
    } else {
        None
    }
}

/// Claude model families; a bare family name is Claude Code's alias for its
/// newest version.
const CLAUDE_FAMILIES: [&str; 4] = ["opus", "sonnet", "haiku", "fable"];

/// Newest version per Claude family: `opus` → [5, 5].
pub type VersionTable = std::collections::BTreeMap<&'static str, Vec<u64>>;

/// Versions the Claude aliases resolve to, newest per family, never
/// hardcoded, so a new release shows its version as soon as anything says so.
/// Two sources, and an alias reads as the newer of the two:
/// - `seen`: live sessions' own reports ([`learn_alias_version`]), the
///   strongest signal. Saved ([`remember_alias_versions`]) so the next launch
///   shows them from its first frame.
/// - `guessed`: the hub catalog's guess from the newest model it has seen run
///   ([`guess_alias_version`]). Kept for this connection only: forgotten
///   ([`forget_alias_guesses`]) whenever the hub connection starts over, so a
///   wrong guess never outlives the hub that made it.
struct AliasVersions {
    seen: VersionTable,
    guessed: VersionTable,
    /// Bumped whenever what an alias reads as changes; see
    /// [`alias_versions_generation`].
    generation: u64,
    /// Where `seen` is saved; set once at startup, never under test.
    store: Option<std::path::PathBuf>,
}

impl AliasVersions {
    const fn new() -> Self {
        Self {
            seen: std::collections::BTreeMap::new(),
            guessed: std::collections::BTreeMap::new(),
            generation: 0,
            store: None,
        }
    }

    fn version(&self, family: &str) -> Option<Vec<u64>> {
        self.seen
            .get(family)
            .into_iter()
            .chain(self.guessed.get(family))
            .max()
            .cloned()
    }

    /// Keep `version` in its table when it is newer than what that table
    /// holds. True when the table changed.
    fn offer(&mut self, live: bool, family: &'static str, version: Vec<u64>) -> bool {
        let before = self.version(family);
        let table = if live {
            &mut self.seen
        } else {
            &mut self.guessed
        };
        if table.get(family).is_some_and(|current| version <= *current) {
            return false;
        }
        table.insert(family, version);
        if self.version(family) != before {
            self.generation += 1;
        }
        true
    }

    /// Drop every hub guess, bumping the generation when what an alias
    /// reads as changed.
    fn forget_guesses(&mut self) {
        let families: Vec<_> = self.guessed.keys().copied().collect();
        let before: Vec<_> = families.iter().map(|f| self.version(f)).collect();
        self.guessed.clear();
        if families
            .iter()
            .zip(before)
            .any(|(family, before)| self.version(family) != before)
        {
            self.generation += 1;
        }
    }
}

/// Per thread under test so parallel tests cannot see each other's sessions.
#[cfg(not(test))]
static ALIAS_VERSIONS: std::sync::RwLock<AliasVersions> =
    std::sync::RwLock::new(AliasVersions::new());
#[cfg(test)]
thread_local! {
    static ALIAS_VERSIONS: std::cell::RefCell<AliasVersions> =
        const { std::cell::RefCell::new(AliasVersions::new()) };
}

fn read_aliases<R>(read: impl FnOnce(&AliasVersions) -> R) -> R {
    #[cfg(not(test))]
    return read(&ALIAS_VERSIONS.read().unwrap_or_else(|e| e.into_inner()));
    #[cfg(test)]
    return ALIAS_VERSIONS.with(|v| read(&v.borrow()));
}

fn write_aliases<R>(write: impl FnOnce(&mut AliasVersions) -> R) -> R {
    #[cfg(not(test))]
    return write(&mut ALIAS_VERSIONS.write().unwrap_or_else(|e| e.into_inner()));
    #[cfg(test)]
    return ALIAS_VERSIONS.with(|v| write(&mut v.borrow_mut()));
}

fn alias_version(family: &str) -> Option<Vec<u64>> {
    read_aliases(|v| v.version(family))
}

/// Changes whenever an alias's name changes ("Opus" → "Opus 5.5"), so a
/// list that cached names (the model menus) knows to rebuild them.
pub fn alias_versions_generation() -> u64 {
    read_aliases(|v| v.generation)
}

/// A bare alias's family and a versioned name's version when they agree:
/// (`opus[1m]`, `claude-opus-5-5`) → (`opus`, [5, 5]).
fn alias_resolution(alias: &str, resolved: &str) -> Option<(&'static str, Vec<u64>)> {
    let (family, alias_version) = claude_parts(&split_window(alias).0)?;
    let (resolved_family, version) = claude_parts(&split_window(resolved).0)?;
    (alias_version.is_empty() && !version.is_empty() && family == resolved_family)
        .then_some((family, version))
}

/// Record that `alias` (a bare family such as `opus` or `opus[1m]`) ran as
/// `resolved` (`claude-opus-5-5`, or the status line's "Opus 5.5 (1M
/// context)"). Keeps the newest version per family and saves it for the next
/// launch; anything that is not a bare alias resolving to a versioned model
/// of the same family is ignored.
pub fn learn_alias_version(alias: &str, resolved: &str) {
    let Some((family, version)) = alias_resolution(alias, resolved) else {
        return;
    };
    // Every merge of an alias session lands here and most repeat what is
    // known, so those only read.
    if read_aliases(|v| v.seen.get(family).is_some_and(|c| version <= *c)) {
        return;
    }
    let store = write_aliases(|v| {
        if !v.offer(true, family, version) {
            return None;
        }
        v.store.clone()
    });
    if let Some(path) = store
        && let Err(error) = persist_seen(&path)
    {
        eprintln!("Could not save model versions: {error}");
    }
}

/// Serializes saves within this process, so two writers never interleave
/// their read-merge-write of the file.
static SAVE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Save what this run has seen, merged with whatever the file holds now:
/// another app instance may have saved newer versions, which this run then
/// shows too. A snapshot taken before another save finished is harmless:
/// the merge keeps the newest version either way.
fn persist_seen(path: &std::path::Path) -> anyhow::Result<()> {
    let seen = read_aliases(|v| v.seen.clone());
    let merged = save_version_table(path, &seen)?;
    write_aliases(|v| {
        for (family, version) in merged {
            v.offer(true, family, version);
        }
    });
    Ok(())
}

/// Record the hub catalog's guess that `alias` means `label` ("Opus 5.5",
/// from the newest Opus the hub has seen an alias session run). A newer guess
/// beats an older report and the other way round; a guess is never saved.
pub fn guess_alias_version(alias: &str, label: &str) {
    if let Some((family, version)) = alias_resolution(alias, label) {
        write_aliases(|v| v.offer(false, family, version));
    }
}

/// Forget every hub guess. Called whenever the hub connection starts over,
/// so only the hub now connected names the aliases; bumps
/// [`alias_versions_generation`] when a name changes.
pub fn forget_alias_guesses() {
    if read_aliases(|v| !v.guessed.is_empty()) {
        write_aliases(AliasVersions::forget_guesses);
    }
}

/// The saved table, `{"opus": "5.5"}`; unknown families and malformed
/// versions are skipped. A missing file is an empty table.
pub fn load_version_table(path: &std::path::Path) -> anyhow::Result<VersionTable> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(VersionTable::new()),
        Err(e) => return Err(e.into()),
    };
    anyhow::ensure!(bytes.len() <= 64 * 1024, "Model versions file is too large");
    let raw: std::collections::BTreeMap<String, String> = serde_json::from_slice(&bytes)?;
    Ok(raw
        .iter()
        .filter_map(|(family, version)| {
            let family = CLAUDE_FAMILIES.iter().find(|f| **f == family.as_str())?;
            let version = trim_version(version_number(version.trim())?);
            Some((*family, version))
        })
        .collect())
}

/// Whether a load failed because the file could not be read at all, rather
/// than because it holds something this build cannot parse.
fn unreadable(error: &anyhow::Error) -> bool {
    error.downcast_ref::<std::io::Error>().is_some()
}

/// Move a file this build cannot parse (corrupt, or a newer format) aside as
/// `<name>.corrupt-<unix seconds>` instead of overwriting it.
fn set_aside(path: &std::path::Path) -> anyhow::Result<std::path::PathBuf> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".corrupt-{stamp}"));
    let aside = path.with_file_name(name);
    std::fs::rename(path, &aside)?;
    Ok(aside)
}

/// Merge `table` into the file, newest version per family, and return what
/// the file now holds. A version another app instance saved is never lowered.
/// The file is replaced whole (a temp file unique to this writer, synced
/// before the rename), so a crash or a concurrent writer never leaves half of
/// one. A file that does not parse is set aside first, never overwritten.
pub fn save_version_table(
    path: &std::path::Path,
    table: &VersionTable,
) -> anyhow::Result<VersionTable> {
    use std::io::Write as _;
    static TEMP_SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let _guard = SAVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut merged = match load_version_table(path) {
        Ok(on_disk) => on_disk,
        Err(error) if unreadable(&error) => return Err(error),
        Err(error) => {
            let aside = set_aside(path)?;
            eprintln!(
                "Model versions file was unreadable ({error}); kept it as {}",
                aside.display()
            );
            VersionTable::new()
        }
    };
    for (family, version) in table {
        let slot = merged.entry(family).or_default();
        if version > slot {
            slot.clone_from(version);
        }
    }
    let raw: std::collections::BTreeMap<&str, String> = merged
        .iter()
        .map(|(family, version)| (*family, join_version(version)))
        .collect();
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(parent) = parent {
        std::fs::create_dir_all(parent)?;
    }
    let serial = TEMP_SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}-{serial}.tmp", std::process::id()));
    let temp = path.with_file_name(name);
    let written = (|| {
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(&serde_json::to_vec_pretty(&raw)?)?;
        file.sync_all()?;
        std::fs::rename(&temp, path)?;
        anyhow::Ok(())
    })();
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    // Make the rename itself durable, where a directory can be synced.
    #[cfg(unix)]
    if let Some(parent) = parent
        && let Ok(dir) = std::fs::File::open(parent)
    {
        let _ = dir.sync_all();
    }
    Ok(merged)
}

/// At startup: read the versions earlier runs saw from `path`, and save each
/// newer one there from now on. Newest still wins: a version this run already
/// learned is kept, and written back when the file was behind. A file this
/// build cannot parse is set aside (and reported) before anything is saved;
/// one that cannot be read at all is left alone, and nothing is saved there.
pub fn remember_alias_versions(path: std::path::PathBuf) -> anyhow::Result<()> {
    let (loaded, problem) = match load_version_table(&path) {
        Ok(table) => (table, None),
        Err(error) if unreadable(&error) => return Err(error),
        Err(error) => {
            let aside = set_aside(&path).map_err(|e| {
                anyhow::anyhow!(
                    "{} is unreadable ({error}) and could not be moved aside: {e}",
                    path.display()
                )
            })?;
            let problem = anyhow::anyhow!(
                "{} was unreadable ({error}); kept it as {} and started a new one",
                path.display(),
                aside.display()
            );
            (VersionTable::new(), Some(problem))
        }
    };
    let behind = write_aliases(|v| {
        v.store = Some(path.clone());
        for (family, version) in &loaded {
            v.offer(true, family, version.clone());
        }
        v.seen != loaded
    });
    if behind {
        persist_seen(&path)?;
    }
    problem.map_or(Ok(()), Err)
}

/// Where the saved versions live: beside `native-settings.json`.
pub fn alias_versions_path() -> Option<std::path::PathBuf> {
    Some(crate::shell::appearance::preference_path()?.with_file_name("native-model-versions.json"))
}

/// `200K`, `1M`: a context window as model names and pickers show it.
pub fn context_window_label(tokens: u64) -> String {
    if tokens >= 1_000_000 && tokens.is_multiple_of(1_000_000) {
        format!("{}M", tokens / 1_000_000)
    } else {
        format!("{}K", tokens / 1000)
    }
}

/// Split a context-window marker off a model id: `opus[1m]` → (`opus`,
/// `1M`), "Opus 4.8 (1M context)" → ("Opus 4.8", `1M`), "Opus 5.5 · 1M" →
/// ("Opus 5.5", `1M`). The window is empty when the id names none.
fn split_window(id: &str) -> (String, String) {
    let id = id.trim();
    let label = |w: &str| {
        let upper = w.trim().to_ascii_uppercase();
        let upper = upper.trim_end_matches("CONTEXT").trim();
        let valid = upper.len() > 1
            && upper.ends_with(['K', 'M'])
            && upper[..upper.len() - 1].bytes().all(|b| b.is_ascii_digit());
        valid.then(|| upper.to_owned())
    };
    if let Some((base, rest)) = id.split_once('[')
        && let Some(inner) = rest.strip_suffix(']')
        && let Some(window) = label(inner)
    {
        return (base.trim().to_owned(), window);
    }
    if let Some((base, rest)) = id.rsplit_once(" (")
        && let Some(inner) = rest.strip_suffix(')')
        && inner.to_ascii_lowercase().ends_with("context")
        && let Some(window) = label(inner)
    {
        return (base.trim().to_owned(), window);
    }
    if let Some((base, rest)) = id.rsplit_once(" · ")
        && let Some(window) = label(rest)
    {
        return (base.trim().to_owned(), window);
    }
    (id.to_owned(), String::new())
}

/// Words of an id, without a provider prefix or a date/build stamp:
/// `us.anthropic.claude-opus-4-1-20250805-v1:0` → `claude opus 4 1`.
fn model_words(id: &str) -> Vec<String> {
    let lower = id.trim().to_ascii_lowercase();
    let lower = lower.rsplit('/').next().unwrap_or(&lower);
    let lower = lower
        .rsplit_once("anthropic.")
        .map_or(lower, |(_, rest)| rest);
    // Bedrock's `:0` revision is not part of the version.
    let lower = lower.split(':').next().unwrap_or(lower);
    lower
        .split(['-', ' ', '_', '@'])
        .filter(|w| !w.is_empty())
        .filter(|w| !(w.len() >= 6 && w.bytes().all(|b| b.is_ascii_digit())))
        .filter(|w| {
            !(w.len() >= 2 && w.starts_with('v') && w[1..].bytes().all(|b| b.is_ascii_digit()))
        })
        .map(str::to_owned)
        .collect()
}

/// Trailing zeros name the same version (`5.0` is `5`), as the hub's
/// comparison treats them.
fn trim_version(mut version: Vec<u64>) -> Vec<u64> {
    while version.len() > 1 && version.last() == Some(&0) {
        version.pop();
    }
    version
}

/// `5`, `4.8` → its numbers; anything else → `None`.
fn version_number(word: &str) -> Option<Vec<u64>> {
    word.split('.')
        .map(|n| {
            if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) {
                n.parse().ok()
            } else {
                None
            }
        })
        .collect()
}

/// A Claude id's family and version (empty for an alias): `claude-opus-5-5`
/// → (`opus`, [5, 5]), `claude-3-5-sonnet-20241022` → (`sonnet`, [3, 5]),
/// "Claude 3.5 Haiku" → (`haiku`, [3, 5]), "Opus 4.8" → (`opus`, [4, 8]),
/// `opus` → (`opus`, []). Only a real Claude id (`claude-…`, also behind a
/// Bedrock, Vertex or provider prefix) or a family name followed by nothing
/// but a version counts: `my-sonnet-finetune` is not Claude.
fn claude_parts(id: &str) -> Option<(&'static str, Vec<u64>)> {
    let words = model_words(id);
    let family_of = |w: &str| CLAUDE_FAMILIES.iter().find(|f| **f == w).copied();
    let family = match words.first().map(String::as_str) {
        Some("claude") => words.iter().find_map(|w| family_of(w))?,
        Some(first) => {
            let family = family_of(first)?;
            words[1..]
                .iter()
                .all(|w| version_number(w).is_some())
                .then_some(family)?
        }
        None => return None,
    };
    let version = words
        .iter()
        .filter_map(|w| version_number(w))
        .flatten()
        .collect();
    Some((family, trim_version(version)))
}

/// Claude Code's `opusplan` alias (Opus while planning, Sonnet after), as
/// the id or its display name ("Opus Plan 5.5"): its Opus version, empty for
/// the bare alias.
fn opus_plan_version(base: &str) -> Option<Vec<u64>> {
    let words = model_words(base);
    let rest = match words.as_slice() {
        [first, rest @ ..] if first == "opusplan" => rest,
        [first, second, rest @ ..] if first == "opus" && second == "plan" => rest,
        _ => return None,
    };
    let version: Option<Vec<Vec<u64>>> = rest.iter().map(|w| version_number(w)).collect();
    Some(trim_version(version?.concat()))
}

/// The words before a trailing date stamp: `… 2024 08 06` (YYYY-MM-DD) or
/// `… 05 20` (MM-DD) is dropped. The first word is always kept.
fn without_date_stamp<S: AsRef<str>>(words: &[S]) -> &[S] {
    let number = |w: &S, len: usize, max: u32| {
        let w = w.as_ref();
        w.len() == len
            && w.bytes().all(|b| b.is_ascii_digit())
            && w.parse::<u32>().is_ok_and(|n| (1..=max).contains(&n))
    };
    let month_day = |at: usize| number(&words[at], 2, 12) && number(&words[at + 1], 2, 31);
    let n = words.len();
    if n >= 4 && number(&words[n - 3], 4, 9999) && month_day(n - 2) {
        &words[..n - 3]
    } else if n >= 3 && month_day(n - 2) {
        &words[..n - 2]
    } else {
        words
    }
}

fn join_version(version: &[u64]) -> String {
    version
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(".")
}

/// The model line an id belongs to, for telling whether two reports name the
/// same model: `opus`, `opus[1m]`, `claude-opus-5-5` and "Opus 4.8 (1M
/// context)" are all `opus`; any other id compares as its lowercased base.
pub fn model_family(id: &str) -> String {
    let (base, _) = split_window(id);
    match claude_parts(&base) {
        Some((family, _)) => family.to_owned(),
        None => base.to_ascii_lowercase(),
    }
}

/// Whether an id names a concrete version rather than an alias that moves.
pub fn model_is_pinned(id: &str) -> bool {
    let (base, _) = split_window(id);
    match claude_parts(&base) {
        Some((_, version)) => !version.is_empty(),
        None => base.chars().any(|c| c.is_ascii_digit()),
    }
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
        .unwrap_or_default()
}

/// The pretty name without a window, or `None` for an id this does not know.
fn base_display_name(base: &str) -> Option<String> {
    let words = model_words(base);
    let plan_version = opus_plan_version(base);
    let plan = plan_version.is_some();
    let parts = match plan_version {
        Some(version) => Some(("opus", version)),
        None => claude_parts(base),
    };
    if let Some((family, mut version)) = parts {
        if version.is_empty() {
            version = alias_version(family).unwrap_or_default();
        }
        let family = if plan {
            "Opus Plan".into()
        } else {
            capitalize(family)
        };
        let name = format!("{family} {}", join_version(&version));
        return Some(name.trim().to_owned());
    }
    let lower = base.trim().to_ascii_lowercase();
    let lower = lower.rsplit('/').next().unwrap_or(&lower);
    if let Some(rest) = lower.strip_prefix("gpt-") {
        let words: Vec<&str> = rest.split(['-', ' ']).filter(|w| !w.is_empty()).collect();
        let mut words = without_date_stamp(&words).iter();
        let mut name = format!("GPT-{}", words.next()?);
        for word in words {
            name.push(' ');
            name.push_str(&capitalize(word));
        }
        return Some(name);
    }
    if lower.starts_with("gemini") {
        let words: Vec<String> = without_date_stamp(&words)
            .iter()
            .map(|w| capitalize(w))
            .collect();
        return Some(words.join(" "));
    }
    None
}

/// The one name the app shows for a model, stable for the same model however
/// it is reported:
/// - Claude ids and status-line names → family and version: `claude-opus-5-5`,
///   `anthropic/claude-opus-5-5` and "Opus 5.5" all read "Opus 5.5";
///   `claude-3-5-sonnet-20241022` → "Sonnet 3.5".
/// - A bare alias (`opus`) → the version that alias was seen running as
///   ("Opus 5.5", see [`learn_alias_version`]), else the family ("Opus").
/// - A context-window marker is kept as a suffix: `opus[1m]` and "Opus 5.5
///   (1M context)" → "Opus 5.5 · 1M".
/// - `gpt-5.6-sol` → "GPT-5.6 Sol"; `gemini-3-pro` → "Gemini 3 Pro".
/// - Anything else (`o3`, a custom id) is returned unchanged.
pub fn model_display_name(id: &str) -> String {
    let (base, window) = split_window(id);
    match base_display_name(&base) {
        Some(name) if window.is_empty() => name,
        Some(name) => format!("{name} · {window}"),
        None => id.trim().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::session::Session;
    use serde_json::json;

    #[test]
    fn model_ids_name_their_provider() {
        assert_eq!(model_provider("claude-sonnet-4-6"), Some(Provider::Claude));
        assert_eq!(model_provider("opus"), Some(Provider::Claude));
        assert_eq!(
            model_provider("anthropic/claude-haiku-4-5"),
            Some(Provider::Claude)
        );
        assert_eq!(model_provider("gpt-5.6-luna"), Some(Provider::Codex));
        assert_eq!(model_provider("gpt-5-codex"), Some(Provider::Codex));
        assert_eq!(model_provider("llama-3"), None);
        assert_eq!(model_provider(""), None);
    }

    #[test]
    fn model_names_read_like_product_names() {
        for (id, name) in [
            ("claude-opus-5-5", "Opus 5.5"),
            ("claude-haiku-4-5-20251001", "Haiku 4.5"),
            ("claude-3-5-sonnet-20241022", "Sonnet 3.5"),
            ("anthropic/claude-sonnet-4-6", "Sonnet 4.6"),
            ("claude-sonnet-5-5", "Sonnet 5.5"),
            ("claude-haiku-5-5", "Haiku 5.5"),
            ("claude-fable-5-2", "Fable 5.2"),
            ("claude-opus-5-5[1m]", "Opus 5.5 · 1M"),
            ("us.anthropic.claude-opus-4-1-20250805-v1:0", "Opus 4.1"),
            ("claude-opus-4-1@20250805", "Opus 4.1"),
            // Claude Code's own status-line names read the same as the ids.
            ("Opus 5.5", "Opus 5.5"),
            ("Opus 4.8 (1M context)", "Opus 4.8 · 1M"),
            ("Claude 3.5 Haiku", "Haiku 3.5"),
            // An alias nothing has resolved yet names its family only.
            ("opus", "Opus"),
            ("opus[1m]", "Opus · 1M"),
            ("fable", "Fable"),
            ("opusplan", "Opus Plan"),
            ("gpt-5.6-sol", "GPT-5.6 Sol"),
            ("gpt-5.4", "GPT-5.4"),
            ("gpt-5.5-codex", "GPT-5.5 Codex"),
            ("gpt-5.4-mini", "GPT-5.4 Mini"),
            ("gemini-3-pro", "Gemini 3 Pro"),
            ("gemini-2.5-flash-lite", "Gemini 2.5 Flash Lite"),
            ("Gemini 3.8 Flash", "Gemini 3.8 Flash"),
            ("o3", "o3"),
            ("my-custom-model", "my-custom-model"),
            ("custom[1m]", "custom[1m]"),
            ("", ""),
        ] {
            assert_eq!(model_display_name(id), name, "{id}");
            // Formatting a formatted name changes nothing.
            assert_eq!(model_display_name(name), name, "{name}");
        }
    }

    #[test]
    fn aliases_read_as_the_version_a_session_saw_them_run_as() {
        assert_eq!(model_display_name("opus"), "Opus");
        // Only an alias resolving to the same family teaches anything.
        learn_alias_version("claude-opus-4-8", "claude-opus-5-5");
        learn_alias_version("opus", "claude-sonnet-5-5");
        learn_alias_version("opus", "opus");
        assert_eq!(model_display_name("opus"), "Opus");
        learn_alias_version("opus[1m]", "Opus 4.8 (1M context)");
        assert_eq!(model_display_name("opus"), "Opus 4.8");
        learn_alias_version("opus", "claude-opus-5-5");
        // Newest wins: a stale report of the old version does not undo it.
        learn_alias_version("opus", "claude-opus-4-8");
        for (id, name) in [
            ("opus", "Opus 5.5"),
            ("opus[1m]", "Opus 5.5 · 1M"),
            ("Opus", "Opus 5.5"),
            ("opusplan", "Opus Plan 5.5"),
            // Pinned ids keep their own version.
            ("claude-opus-4-8", "Opus 4.8"),
            ("sonnet", "Sonnet"),
        ] {
            assert_eq!(model_display_name(id), name, "{id}");
        }
        let mut session = Session::default();
        session.merge(&json!({"requestedSelection":{"model":"sonnet"},
            "statusLine":{"modelDisplay":"Sonnet 5.5"}}));
        assert_eq!(model_display_name("sonnet"), "Sonnet 5.5");
        // A session that has not reported yet already shows the version.
        let mut fresh = Session::default();
        fresh.merge(&json!({"requestedSelection":{"model":"sonnet"}}));
        assert_eq!(fresh.display_model(), "Sonnet 5.5");
    }

    fn version_file(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wks-model-versions-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("workspacer/native-model-versions.json")
    }

    #[test]
    fn saved_alias_versions_round_trip_and_skip_what_they_do_not_know() {
        let path = version_file("round-trip");
        assert!(load_version_table(&path).unwrap().is_empty());
        let table: VersionTable = [("opus", vec![5, 5]), ("haiku", vec![5])].into();
        save_version_table(&path, &table).unwrap();
        assert_eq!(load_version_table(&path).unwrap(), table);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains(r#""opus": "5.5""#), "{text}");
        std::fs::write(
            &path,
            r#"{"opus":"5.5","gpt":"5","sonnet":"latest","fable":"","haiku":"4.10"}"#,
        )
        .unwrap();
        let table = load_version_table(&path).unwrap();
        assert_eq!(table, [("opus", vec![5, 5]), ("haiku", vec![4, 10])].into());
        std::fs::write(&path, "not json").unwrap();
        assert!(load_version_table(&path).is_err());
        std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn aliases_read_as_the_saved_version_from_startup_and_only_move_forward() {
        let path = version_file("startup");
        save_version_table(
            &path,
            &[("opus", vec![5, 1]), ("sonnet", vec![5, 5])].into(),
        )
        .unwrap();
        assert_eq!(model_display_name("opus"), "Opus");
        let generation = alias_versions_generation();
        remember_alias_versions(path.clone()).unwrap();
        // Before any session has reported: the versions an earlier run saw.
        assert_eq!(model_display_name("opus"), "Opus 5.1");
        assert_eq!(model_display_name("sonnet[1m]"), "Sonnet 5.5 · 1M");
        assert_eq!(model_display_name("haiku"), "Haiku");
        assert!(alias_versions_generation() > generation);
        // A live report newer than the saved one wins, and is saved.
        let mut session = Session::default();
        session.merge(&json!({"requestedSelection":{"model":"opus"},
            "statusLine":{"modelDisplay":"Opus 5.5"}}));
        assert_eq!(model_display_name("opus"), "Opus 5.5");
        let saved = load_version_table(&path).unwrap();
        assert_eq!(saved.get("opus"), Some(&vec![5, 5]));
        assert_eq!(saved.get("sonnet"), Some(&vec![5, 5]));
        // A stale report of an older version does not downgrade either.
        let generation = alias_versions_generation();
        learn_alias_version("opus", "claude-opus-4-8");
        learn_alias_version("sonnet", "claude-sonnet-5-1");
        assert_eq!(model_display_name("opus"), "Opus 5.5");
        assert_eq!(model_display_name("sonnet"), "Sonnet 5.5");
        assert_eq!(alias_versions_generation(), generation);
        assert_eq!(load_version_table(&path).unwrap(), saved);
        // A hub guess is shown when newer but never saved.
        guess_alias_version("haiku", "Haiku 5");
        assert_eq!(model_display_name("haiku"), "Haiku 5");
        assert_eq!(load_version_table(&path).unwrap(), saved);
        // A file that fell behind what this run already knew is caught up.
        std::fs::write(&path, r#"{"opus":"4.8"}"#).unwrap();
        remember_alias_versions(path.clone()).unwrap();
        assert_eq!(load_version_table(&path).unwrap(), saved);
        std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn saving_merges_with_the_file_and_never_lowers_another_writers_version() {
        let path = version_file("merge");
        remember_alias_versions(path.clone()).unwrap();
        learn_alias_version("opus", "claude-opus-5-5");
        // Another app instance saves a newer Sonnet and a newer Opus.
        std::fs::write(&path, r#"{"opus":"6.1","sonnet":"6"}"#).unwrap();
        // This run's next save keeps both, and this run shows them too.
        learn_alias_version("haiku", "claude-haiku-5-2");
        assert_eq!(
            load_version_table(&path).unwrap(),
            [
                ("opus", vec![6, 1]),
                ("sonnet", vec![6]),
                ("haiku", vec![5, 2])
            ]
            .into()
        );
        assert_eq!(model_display_name("opus"), "Opus 6.1");
        assert_eq!(model_display_name("sonnet"), "Sonnet 6");
        // Writers in this process never lose each other's families, and no
        // temp file is left behind.
        let families = ["opus", "sonnet", "haiku", "fable"];
        std::thread::scope(|scope| {
            for (n, family) in families.iter().enumerate() {
                let path = &path;
                scope.spawn(move || {
                    let table: VersionTable = [(*family, vec![9, n as u64 + 1])].into();
                    save_version_table(path, &table).unwrap();
                });
            }
        });
        let table = load_version_table(&path).unwrap();
        for (n, family) in families.iter().enumerate() {
            assert_eq!(table.get(family), Some(&vec![9, n as u64 + 1]), "{family}");
        }
        let dir = path.parent().unwrap();
        let names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, ["native-model-versions.json"]);
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn an_unparsable_versions_file_is_kept_aside_not_overwritten() {
        for (name, content) in [
            ("corrupt", "not json"),
            // A newer format this build does not understand.
            ("newer", r#"{"opus":{"version":[5,5],"seen":"2026-11-01"}}"#),
        ] {
            let path = version_file(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, content).unwrap();
            let error = remember_alias_versions(path.clone())
                .unwrap_err()
                .to_string();
            assert!(error.contains("kept it as"), "{error}");
            let dir = path.parent().unwrap();
            let aside: Vec<_> = std::fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|p| p.to_string_lossy().contains(".corrupt-"))
                .collect();
            assert_eq!(aside.len(), 1, "{name}");
            assert_eq!(std::fs::read_to_string(&aside[0]).unwrap(), content);
            // Saving starts a fresh file beside the kept one.
            learn_alias_version("fable", "claude-fable-5");
            assert_eq!(
                load_version_table(&path).unwrap(),
                [("fable", vec![5])].into()
            );
            assert_eq!(std::fs::read_to_string(&aside[0]).unwrap(), content);
            std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
        }
    }

    #[test]
    fn a_versions_file_that_cannot_be_read_is_never_written() {
        let path = version_file("unreadable");
        // A directory where the file should be: reading fails outright.
        std::fs::create_dir_all(&path).unwrap();
        assert!(remember_alias_versions(path.clone()).is_err());
        learn_alias_version("opus", "claude-opus-5-5");
        assert!(path.is_dir());
        assert_eq!(std::fs::read_dir(&path).unwrap().count(), 0);
        std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn a_kept_runtime_report_does_not_teach_a_new_alias_selection() {
        let mut s = Session::default();
        s.merge(&json!({"requestedSelection":{"model":"claude-opus-4-1"},
            "statusLine":{"modelDisplay":"Opus 4.1"}}));
        assert_eq!(model_display_name("opus"), "Opus");
        // Switched to the alias: the hub repeats the old status line until
        // Claude reports again, so the alias learns nothing from it and the
        // session does not show the old pinned version.
        for _ in 0..2 {
            s.merge(&json!({"requestedSelection":{"model":"opus"},
                "statusLine":{"modelDisplay":"Opus 4.1"}}));
            assert_eq!(model_display_name("opus"), "Opus");
            assert_eq!(s.display_model(), "Opus");
        }
        // An update that carries no report teaches nothing either.
        s.merge(&json!({"label":"renamed"}));
        assert_eq!(model_display_name("opus"), "Opus");
        // The new report is learned.
        s.merge(&json!({"statusLine":{"modelDisplay":"Opus 5.5"}}));
        assert_eq!(model_display_name("opus"), "Opus 5.5");
        assert_eq!(s.display_model(), "Opus 5.5");
        // Switching back: the pinned model's own report shows again, and a
        // pinned report never teaches the alias.
        s.merge(&json!({"requestedSelection":{"model":"claude-opus-4-1"}}));
        s.merge(&json!({"statusLine":{"modelDisplay":"Opus 4.1"}}));
        assert_eq!(s.display_model(), "Opus 4.1");
        assert_eq!(model_display_name("opus"), "Opus 5.5");
    }

    #[test]
    fn only_real_claude_ids_and_aliases_read_as_claude() {
        for (id, name, provider) in [
            ("my-sonnet-finetune", "my-sonnet-finetune", None),
            ("sonnet-finetune", "sonnet-finetune", None),
            ("org/opus-distilled-7b", "org/opus-distilled-7b", None),
            ("opusplan", "Opus Plan", Some("claude")),
            ("opusplan[1m]", "Opus Plan · 1M", Some("claude")),
            ("haiku[1m]", "Haiku · 1M", Some("claude")),
            ("claude-opus-4-1@20250805", "Opus 4.1", Some("claude")),
            (
                "us.anthropic.claude-opus-4-1-20250805-v1:0",
                "Opus 4.1",
                Some("claude"),
            ),
            ("Claude 3.5 Haiku", "Haiku 3.5", Some("claude")),
            ("Opus 4.8 (1M context)", "Opus 4.8 · 1M", Some("claude")),
            (
                "gemini-2.5-flash-preview-05-20",
                "Gemini 2.5 Flash Preview",
                Some("antigravity"),
            ),
            ("gpt-4o-2024-08-06", "GPT-4o", Some("codex")),
            ("gpt-4o-mini-2024-07-18", "GPT-4o Mini", Some("codex")),
        ] {
            assert_eq!(model_display_name(id), name, "{id}");
            assert_eq!(model_display_name(name), name, "{name}");
            assert_eq!(
                model_provider(id).as_ref().map(Provider::as_str),
                provider,
                "{id}"
            );
            assert_eq!(
                model_provider(name).as_ref().map(Provider::as_str),
                provider,
                "{name}"
            );
        }
        assert_eq!(model_family("my-sonnet-finetune"), "my-sonnet-finetune");
        assert_ne!(model_family("my-sonnet-finetune"), model_family("sonnet"));
        // Not an alias, so it never learns or is shown as one.
        learn_alias_version("my-sonnet-finetune", "claude-sonnet-5-5");
        learn_alias_version("sonnet", "my-sonnet-5-finetune");
        assert_eq!(model_display_name("sonnet"), "Sonnet");
    }

    #[test]
    fn trailing_zero_versions_are_the_same_version() {
        assert_eq!(model_display_name("Sonnet 6.0"), "Sonnet 6");
        assert_eq!(model_display_name("claude-sonnet-6-0"), "Sonnet 6");
        learn_alias_version("sonnet", "Sonnet 6.0");
        assert_eq!(model_display_name("sonnet"), "Sonnet 6");
        let generation = alias_versions_generation();
        learn_alias_version("sonnet", "claude-sonnet-6");
        guess_alias_version("sonnet", "Sonnet 6.0.0");
        assert_eq!(alias_versions_generation(), generation);
        let path = version_file("zeros");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"opus":"5.0"}"#).unwrap();
        assert_eq!(
            load_version_table(&path).unwrap(),
            [("opus", vec![5])].into()
        );
        std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap()).unwrap();
    }

    #[test]
    fn model_helpers_compare_lines_and_windows() {
        assert_eq!(model_family("opus[1m]"), "opus");
        assert_eq!(model_family("Opus 4.8 (1M context)"), "opus");
        assert_eq!(model_family("claude-opus-5-5"), "opus");
        assert_eq!(model_family("gpt-5.5-codex"), "gpt-5.5-codex");
        assert!(model_is_pinned("claude-opus-5-5"));
        assert!(!model_is_pinned("opus[1m]"));
        assert!(model_is_pinned("gpt-5.4"));
        assert!(!model_is_pinned(""));
        assert_eq!(context_window_label(1_000_000), "1M");
        assert_eq!(context_window_label(200_000), "200K");
        assert_eq!(model_provider("opus[1m]"), Some(Provider::Claude));
        assert_eq!(model_provider("Claude 3.5 Haiku"), Some(Provider::Claude));
        assert_eq!(model_provider("gpt-5.5-codex"), Some(Provider::Codex));
        assert_eq!(model_provider("gemini-3-pro"), Some(Provider::Antigravity));
        assert_eq!(model_provider("o3"), None);
    }
}
