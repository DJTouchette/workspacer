//! How a model id reads: which provider it belongs to, and the one name every
//! client shows for it. Which version a bare alias (`opus`) runs as is the
//! caller's to know (it is learned from sessions), so it is passed in.
use crate::Provider;

/// What version a bare alias's family is known to run as (`opus` → [5, 5]).
pub type AliasVersion<'a> = &'a dyn Fn(&str) -> Option<Vec<u64>>;

/// Claude model families; a bare family name is Claude Code's alias for its
/// newest version.
pub const CLAUDE_FAMILIES: [&str; 4] = ["opus", "sonnet", "haiku", "fable"];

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
pub fn split_window(id: &str) -> (String, String) {
    let id = id.trim();
    let label = |w: &str| {
        let upper = w.trim().to_ascii_uppercase();
        let upper = upper.trim_end_matches("CONTEXT").trim();
        let valid = upper.len() > 1
            && upper.ends_with(['K', 'M'])
            && upper[..upper.len() - 1].bytes().all(|b| b.is_ascii_digit());
        valid.then(|| upper.to_owned())
    };
    let bracket = || {
        let (base, rest) = id.split_once('[')?;
        Some((base, label(rest.strip_suffix(']')?)?))
    };
    let context = || {
        let (base, rest) = id.rsplit_once(" (")?;
        let inner = rest.strip_suffix(')')?;
        let named = inner.to_ascii_lowercase().ends_with("context");
        Some((base, named.then(|| label(inner)).flatten()?))
    };
    let dotted = || {
        let (base, rest) = id.rsplit_once(" · ")?;
        Some((base, label(rest)?))
    };
    match bracket().or_else(context).or_else(dotted) {
        Some((base, window)) => (base.trim().to_owned(), window),
        None => (id.to_owned(), String::new()),
    }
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
pub fn trim_version(mut version: Vec<u64>) -> Vec<u64> {
    while version.len() > 1 && version.last() == Some(&0) {
        version.pop();
    }
    version
}

/// `5`, `4.8` → its numbers; anything else → `None`.
pub fn version_number(word: &str) -> Option<Vec<u64>> {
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
pub fn claude_parts(id: &str) -> Option<(&'static str, Vec<u64>)> {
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

/// `[5, 5]` → `5.5`.
pub fn join_version(version: &[u64]) -> String {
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
fn base_display_name(base: &str, alias: AliasVersion) -> Option<String> {
    let words = model_words(base);
    let plan_version = opus_plan_version(base);
    let plan = plan_version.is_some();
    let parts = match plan_version {
        Some(version) => Some(("opus", version)),
        None => claude_parts(base),
    };
    if let Some((family, mut version)) = parts {
        if version.is_empty() {
            version = alias(family).unwrap_or_default();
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
///   ("Opus 5.5", see [`AliasVersion`]), else the family ("Opus").
/// - A context-window marker is kept as a suffix: `opus[1m]` and "Opus 5.5
///   (1M context)" → "Opus 5.5 · 1M".
/// - `gpt-5.6-sol` → "GPT-5.6 Sol"; `gemini-3-pro` → "Gemini 3 Pro".
/// - Anything else (`o3`, a custom id) is returned unchanged.
pub fn model_display_name(id: &str, alias: AliasVersion) -> String {
    let (base, window) = split_window(id);
    match base_display_name(&base, alias) {
        Some(name) if window.is_empty() => name,
        Some(name) => format!("{name} · {window}"),
        None => id.trim().to_owned(),
    }
}

/// Human model name for a session: a pinned selection as chosen; otherwise the
/// running model when it is the same line as the selection (so `opus` reads
/// "Opus 5.5"), else the fresher selection. A 1M window, chosen or reported,
/// reads "Opus 5.5 · 1M". Empty when neither names a model.
pub fn session_model_name(
    selected: &str,
    observed: &str,
    context_window: Option<u64>,
    alias: AliasVersion,
) -> String {
    let (selected, observed) = (selected.trim(), observed.trim());
    let same_line = selected.is_empty() || model_family(observed) == model_family(selected);
    let id = if !model_is_pinned(selected) && !observed.is_empty() && same_line {
        observed
    } else {
        selected
    };
    let name = model_display_name(id, alias);
    let wide = context_window
        .filter(|w| *w >= 1_000_000)
        .map(context_window_label)
        .or_else(|| {
            // A window the id itself does not carry, but the selection or the
            // report does.
            [selected, observed]
                .into_iter()
                .filter(|other| model_family(other) == model_family(id))
                .find_map(|other| {
                    model_display_name(other, alias)
                        .rsplit_once(" · ")
                        .map(|(_, w)| w.to_owned())
                })
        });
    match wide {
        Some(window) if !name.is_empty() && !name.contains(" · ") => format!("{name} · {window}"),
        _ => name,
    }
}
